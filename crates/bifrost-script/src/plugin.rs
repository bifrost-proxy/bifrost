//! One fresh runtime per call. No proxy, file, network or process bindings.
use crate::{Result, ScriptError};
use bifrost_sandbox::{js, Sandbox};
use serde_json::Value;
use std::time::Duration;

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

const TIMEOUT_MS: u64 = 250;
const HEAP_BYTES: usize = 16 * 1024 * 1024;

// One fresh heap and one deadline, including argument decoding, export
// discovery, JS execution, host callbacks, and serialization of the result.
fn with_plugin<T>(execute: impl FnOnce(js::Ctx<'_>) -> Result<T>) -> Result<T> {
    let sandbox = Sandbox::new(HEAP_BYTES, Duration::from_millis(TIMEOUT_MS))
        .map_err(|error| ScriptError::QuickJsError(error.to_string()))?;
    let result = sandbox.with(execute);
    // Short programs can finish after a blocking callback without ever
    // reaching another QuickJS interrupt poll. Never release a late proposal.
    if sandbox.expired() {
        Err(ScriptError::Timeout(TIMEOUT_MS))
    } else {
        result
    }
}

/// Parse the browser bundle before replacing an installed package. Declaring
/// without evaluating keeps React and browser-only code out of the server.
pub fn validate_plugin_view(source: &str) -> Result<()> {
    let invalid = || ScriptError::ExecutionFailed("invalid view.js".into());
    if source.len() > MAX_BYTES * 2 {
        return Err(invalid());
    }
    with_plugin(|ctx| {
        js::Module::declare(ctx, "view.js", source)
            .map(|_| ())
            .map_err(|_| invalid())
    })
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
    with_plugin(|ctx| {
        let failed = |_: js::Error| ScriptError::ExecutionFailed("plugin execution failed".into());
        let call: js::Function = ctx.eval(ENTRY).map_err(failed)?;
        let arg = ctx.json_parse(args).map_err(failed)?;
        let code = format!("'use strict'; (\n{source}\n)");
        let actions: js::Object = ctx.eval(code).map_err(failed)?;
        let db = js::Function::new(ctx.clone(), perform).map_err(failed)?;
        let out: String = call.call((arg, actions, db)).map_err(failed)?;
        if out.len() > MAX_BYTES {
            return Err(invalid());
        }
        serde_json::from_str(&out).map_err(|_| invalid())
    })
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
    fn probe_and_action_deadlines_are_independent_and_no_ambient_bindings_exist() {
        let req = json!({"action":"go"});
        let names = "{go(){return ['eval','Function','fetch','XMLHttpRequest','process','require','file','net','browser','computer','request','response','db'].filter(k=>k in globalThis)}}";
        for source in ["(()=>{while(true){}})()", "{get go(){for(;;){}}}"] {
            assert!(matches!(
                run_plugin(source, &json!({})),
                Err(ScriptError::Timeout(250))
            ));
            assert_eq!(run_plugin(names, &req).unwrap()["output"], json!([]));
        }
        assert!(matches!(
            run_plugin("{go(){return new ArrayBuffer(16777216)}}", &req),
            Err(ScriptError::ExecutionFailed(_))
        ));
        assert_eq!(run_plugin(names, &json!({})).unwrap(), json!(["go"]));
        assert!(run_plugin(names, &json!({"input":"a".repeat(MAX_BYTES)})).is_err());
        validate_plugin_view("for(;;){}").unwrap();
    }

    #[test]
    fn late_host_result_cannot_escape_as_a_success_or_a_script_error() {
        let req = json!({"action":"go","write":true});
        for response in ["true", ""] {
            let result = run_plugin_with_db(
                "{go(_,h){h.set({late:true});return h.db.get('a','b')}}",
                &req,
                move |_| {
                    std::thread::sleep(Duration::from_millis(TIMEOUT_MS + 30));
                    response.into()
                },
            );
            assert!(matches!(result, Err(ScriptError::Timeout(250))));
        }
        assert_eq!(run_plugin("{go(){return 42}}", &req).unwrap()["output"], 42);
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
