//! One fresh runtime per call. No proxy, file, network or process bindings.
use crate::sandbox::{Sandbox, SandboxConfig};
use crate::{Result, ScriptError};
use serde_json::Value;

const MAX_BYTES: usize = 256 * 1024;

const ENTRY: &str = r#"
        (function(request, actions, perform) {
            "use strict";
            if (!request.action) {
                return JSON.stringify(Object.keys(actions).filter(k => typeof actions[k] === 'function'));
            }
            let state = request.state;
            const invoke = (op, collection, args) => {
                const response = perform(JSON.stringify({op, collection, ...args}));
                if (!response) throw Error('record operation rejected');
                return JSON.parse(response);
            };
            const db = Object.freeze({
                get: (collection, id) => invoke("get", collection, {id}),
                insert: (collection, id, data) => invoke("insert", collection, {id, data}),
                update: (collection, id, data) => invoke("update", collection, {id, data}),
                remove: (collection, id) => invoke("remove", collection, {id}),
                query: (collection, options = {}) => invoke("query", collection, {options}),
                aggregate: (collection, options = {}) => invoke("aggregate", collection, {options}),
                batch: entries => invoke("batch", "", {entries}),
            });
            const proposals = [];
            const propose = entry => {
                if (!request.write || proposals.length >= 8) throw Error('job not allowed');
                return proposals.push(entry) - 1;
            };
            const host = Object.freeze({
                event: request.event || null,
                jobs: Object.freeze({enqueue: (capability, input = {}) => propose({capability, input})}),
                events: Object.freeze({emit: (topic, payload = {}) => propose({topic, input:payload})}),
                db,
                revision: request.revision,
                context: Object.freeze(request.context),
                get: () => state,
                set: next => {
                    if (!request.write) throw Error('read only');
                    state = next;
                }
            });
            const output = actions[request.action](request.input, host);
            if (output == null || typeof output.then === 'function') throw Error('expected synchronous result');
            return JSON.stringify({output, state, proposals});
        })
        "#;

fn plugin_sandbox() -> Result<Sandbox> {
    Sandbox::new(SandboxConfig {
        timeout_ms: 250,
        max_memory: 16 * 1024 * 1024,
        ..Default::default()
    })
}

/// Parse the browser bundle before replacing an installed package. Declaring
/// without evaluating keeps React and browser-only code out of the server.
pub fn validate_plugin_view(source: &str) -> Result<()> {
    let invalid = || ScriptError::ExecutionFailed("invalid view.js".into());
    if source.len() > MAX_BYTES * 2 {
        return Err(invalid());
    }
    let sandbox = plugin_sandbox()?;
    let result = sandbox.context.with(|ctx| {
        rquickjs::Module::declare(ctx, "view.js", source)
            .map(|_| ())
            .map_err(|_| invalid())
    });
    sandbox.check_and_return_timeout_error().unwrap_or(result)
}

/// The script evaluates to a map of synchronous actions. A null action probes
/// exports during install. JS can propose a new snapshot but cannot commit it.
pub fn run_plugin(source: &str, request: &Value) -> Result<Value> {
    run_plugin_with_db(source, request, |_| String::new())
}

/// The callback only receives serialized record requests. The caller binds
/// its instance and transaction, and checks failures even if JS catches them.
pub fn run_plugin_with_db(
    source: &str,
    request: &Value,
    perform: impl Fn(String) -> String + 'static,
) -> Result<Value> {
    let args = request.to_string();
    let invalid = || ScriptError::ExecutionFailed("invalid or oversized plugin data".into());
    if source.len() > MAX_BYTES || args.len() > MAX_BYTES {
        return Err(invalid());
    }
    let sandbox = plugin_sandbox()?;
    let result = sandbox.context.with(|ctx| {
        sandbox.remove_dangerous_globals(&ctx)?;
        let failed =
            |_: rquickjs::Error| ScriptError::ExecutionFailed("plugin execution failed".into());
        let call: rquickjs::Function = ctx.eval(ENTRY).map_err(failed)?;
        let arg = ctx.json_parse(args).map_err(failed)?;
        let code = format!("'use strict'; (\n{source}\n)");
        let actions: rquickjs::Object = ctx.eval(code).map_err(failed)?;
        let db = rquickjs::Function::new(ctx.clone(), perform).map_err(failed)?;
        let out: String = call.call((arg, actions, db)).map_err(failed)?;
        if out.len() > MAX_BYTES {
            return Err(invalid());
        }
        serde_json::from_str(&out).map_err(|_| invalid())
    });
    sandbox.check_and_return_timeout_error().unwrap_or(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn plugin_member_is_frozen_and_independent_of_input() {
        let request =
            json!({"action":"mine","context":{"member":"verified"},"input":{"member":"other"}});
        assert_eq!(
            run_plugin(
                "{mine(i,h){return [h.context.member,Object.isFrozen(h.context)]}}",
                &request
            )
            .unwrap()["output"],
            json!(["verified", true])
        );
        assert!(run_plugin(
            "{mine(i,h){h.context.member=i.member;return h.context.member}}",
            &request
        )
        .is_err());
    }

    #[test]
    fn plugin_view_is_compiled_without_evaluation() {
        validate_plugin_view("throw Error('must not run');").unwrap();
        assert!(validate_plugin_view("Bifrost.mount((").is_err());
        assert!(validate_plugin_view(&" ".repeat(MAX_BYTES * 2 + 1)).is_err());
    }

    #[test]
    fn plugin_proposals_are_bounded_and_do_not_run_io() {
        let js = "{go(_,h){return [h.events.emit('foo',{x:1}),h.jobs.enqueue('get'),h.event]}}";
        assert!(run_plugin(js, &json!({"action":"go"})).is_err());
        let req = json!({"action":"go","write":true});
        let out = run_plugin(js, &req).unwrap();
        assert_eq!(out["output"], json!([0, 1, null]));
        assert_eq!(
            out["proposals"],
            json!([{"topic":"foo","input":{"x":1}},{"capability":"get","input":{}}])
        );
        assert!(run_plugin(
            "{go(_,h){for(let i=0;i<9;i++)h.jobs.enqueue('x');return {}}}",
            &req
        )
        .is_err());
    }

    #[test]
    fn plugin_is_bounded_and_fresh() {
        let req = json!({"action":"go","state":{},"input":{}});
        assert!(matches!(
            run_plugin("{go(){for(;;){}}}", &req),
            Err(ScriptError::Timeout(_))
        ));
        for js in [
            "{go(){throw Error()}}",
            "{go(i,h){h.set({})}}",
            "{go(){return 'X'.repeat(300000)}}",
            "{go(){return Array(50000000).fill(1)}}",
            "{async go(){return 1}}",
            "{go(){return undefined}}",
            "(",
        ] {
            assert!(run_plugin(js, &req).is_err(), "{js}");
        }
        assert!(run_plugin(&"x".repeat(MAX_BYTES + 1), &req).is_err());
        let js="{go(){const old = globalThis.leak; globalThis.leak=1; return [old,typeof file,typeof net,typeof request,typeof process,typeof fetch]}}";
        assert_eq!(run_plugin(js, &json!({})).unwrap(), json!(["go"]));
        for _ in 0..2 {
            assert_eq!(
                run_plugin(js, &req).unwrap()["output"],
                json!([
                    null,
                    "undefined",
                    "undefined",
                    "undefined",
                    "undefined",
                    "undefined"
                ])
            );
        }
    }
}
