//! The interpreter lives in a pinned process. Browser sessions, tab leases,
//! approval state and the emergency switch stay with the original manager.
use super::*;
use crate::error::StructuredAutomationError;
use bifrost_sandbox::pool::{self, Host, Lease, Workload};
use std::io;

#[derive(Serialize, Deserialize)]
struct Eval {
    code: String,
    computer: AutomationScope,
    browser: AutomationScope,
    timeout_ms: u64,
}

type Outcome = std::result::Result<ReplEvalOutcome, Box<StructuredAutomationError>>;

#[derive(Serialize, Deserialize)]
struct Call {
    surface: String,
    op: String,
    args: String,
}

#[derive(Clone)]
struct Permissions {
    computer: AutomationScope,
    browser: AutomationScope,
    endpoint: Option<String>,
    session: String,
}

impl Permissions {
    async fn dispatch(&self, services: Arc<ReplHostServices>, call: &Call) -> Result<Value> {
        services.abort_switch.check()?;
        let mut args: Value = serde_json::from_str(&call.args)
            .map_err(|e| AutomationError::InvalidArgument(e.to_string()))?;
        let op = &call.op;
        if let Some(obj) = args.as_object_mut() {
            obj.insert("_session_id".into(), json!(self.session));
        }
        match call.surface.as_str() {
            "computer" => {
                let op = op.clone();
                let scope = self.computer;
                tokio::task::spawn_blocking(move || {
                    services.abort_switch.check()?;
                    services
                        .computer
                        .execute_command(&op, &args, scope, &services.reload_config())
                })
                .await
                .map_err(|e| AutomationError::ComputerUse(e.to_string()))?
            }
            "browser" => {
                inject_default_endpoint(&mut args, self.endpoint.as_deref());
                let cfg = services.reload_config();
                services
                    .browser
                    .execute_command(
                        op,
                        &args,
                        self.browser,
                        &cfg,
                        &services.data_dir,
                        services.proxy_port,
                    )
                    .await
            }
            "devtools" if op == "eval" && !self.browser.allows_control() => {
                Err(AutomationError::PolicyDenied(
                    "devtools.eval requires browser_use=control scope".into(),
                ))
            }
            "devtools" | "traffic" if self.browser.allows_observe() => {
                proxy_bridge::execute_proxy_api(&call.surface, op, &args, &services.data_dir).await
            }
            _ => Err(AutomationError::PolicyDenied(format!(
                "{}.{} requires browser scope",
                call.surface, op
            ))),
        }
    }
}

fn evaluate(
    lease: &mut Lease,
    req: &ReplEvalRequest,
    services: &Arc<ReplHostServices>,
    session: &str,
    handle: &TokioHandle,
    lifetime: std::sync::Weak<()>,
) -> io::Result<Outcome> {
    let permissions = Permissions {
        computer: req.computer_scope,
        browser: req.browser_scope,
        endpoint: req.default_endpoint.clone(),
        session: session.into(),
    };
    let eval = Eval {
        code: req.code.clone(),
        computer: req.computer_scope,
        browser: req.browser_scope,
        timeout_ms: req.timeout_ms,
    };
    let abort = services.abort_switch.clone();
    // Dropping this set cancels outstanding host futures, including losing
    // Promise.race branches, before another turn can change permissions.
    let mut tasks = tokio::task::JoinSet::new();
    lease.call(
        &eval,
        Duration::from_millis(req.timeout_ms),
        Some(Arc::new(move || {
            abort.is_aborted() || lifetime.strong_count() == 0
        })),
        |bytes, reply| {
            let call: Call = serde_json::from_slice(bytes)?;
            let services = services.clone();
            let permissions = permissions.clone();
            while tasks.try_join_next().is_some() {}
            if tasks.len() >= 64 {
                return Err(io::Error::other("too many REPL calls"));
            }
            tasks.spawn_on(
                async move {
                    let response = match permissions.dispatch(services, &call).await {
                        Ok(val) => val.to_string(),
                        Err(err) => automation_err_to_host_json_for(&call.surface, &call.op, &err),
                    };
                    tokio::task::spawn_blocking(move || reply.send(&response))
                        .await
                        .ok();
                },
                handle,
            );
            Ok(())
        },
    )
}

pub(super) fn session_loop(
    session: String,
    services: Arc<ReplHostServices>,
    handle: TokioHandle,
    mut rx: mpsc::Receiver<ReplEvalRequest>,
    ready: std::sync::mpsc::SyncSender<Result<()>>,
    lifetime: std::sync::Weak<()>,
) {
    // Start lazily: never wait for a process while holding the manager lock.
    let _ = ready.send(Ok(()));
    services.computer.clear_session_screenshot_frame(&session);
    let mut worker = None;
    while let Some(req) = handle.block_on(async {
        tokio::time::timeout(SESSION_IDLE_TTL, rx.recv())
            .await
            .ok()
            .flatten()
    }) {
        if lifetime.strong_count() == 0 {
            break;
        }
        let lease = match worker.as_mut() {
            Some(lease) => lease,
            None => match Lease::acquire(Workload::Repl, Duration::from_secs(1)) {
                Ok(lease) => worker.insert(lease),
                Err(e) => {
                    rx.close();
                    let _ = req.reply.send(Err(e.into()));
                    break;
                }
            },
        };
        let result = evaluate(lease, &req, &services, &session, &handle, lifetime.clone());
        let lost = result.is_err();
        let outcome = match result {
            Ok(r) => r.map_err(AutomationError::Structured),
            Err(_) if services.abort_switch.is_aborted() => {
                Err(AutomationError::Aborted("automation aborted".into()))
            }
            Err(e) if e.kind() == io::ErrorKind::TimedOut => Err(AutomationError::coded(
                "REPL_TIMEOUT",
                "timeout",
                "REPL worker exceeded deadline; session lost",
                "Start a fresh session.",
                true,
                None,
            )),
            Err(e) => Err(AutomationError::ComputerUse(format!(
                "REPL worker lost: {e}"
            ))),
        };
        if lost {
            rx.close();
        }
        let _ = req.reply.send(outcome);
        if lost {
            break;
        }
    }
    services.computer.clear_session_screenshot_frame(&session);
}

pub(super) fn install<'js>(
    ctx: &Ctx<'js>,
    host: Host,
    state: Rc<RefCell<EvalContextState>>,
    in_flight: Arc<AtomicUsize>,
    idle: Arc<Notify>,
) -> js::Result<()> {
    let globals = ctx.globals();
    let sync = host.clone();
    globals.set(
        "__bifrost_proxy_api",
        Function::new(
            ctx.clone(),
            move |surface: String, op: String, args: String| -> String {
                sync.blocking(Call { surface, op, args })
                    .unwrap_or_else(|_| host_err_json("execution_error", "host connection lost"))
            },
        )?,
    )?;
    globals.set(
        "__bifrost_proxy_api_async",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, surface: String, op: String, args: String| {
                let guard = InFlightGuard::enter(&in_flight, &idle);
                let cancel = state.borrow().eval_cancel.clone();
                let host = host.clone();
                Promise::wrap_future(&ctx, async move {
                    let _guard = guard;
                    tokio::select! {
                        biased;
                        _ = cancel.notified() => None,
                        result = host.call::<_,String>(Call{surface,op,args}) => result.ok(),
                    }
                })
            },
        )?,
    )?;
    ctx.eval::<(),_>(r#"
        for (const surface of ['browser', 'computer']) {
            for (const suffix of ['', '_async']) {
                const bridge = globalThis['__bifrost_proxy_api' + suffix];
                globalThis['__bifrost_' + surface + suffix] = (op, args) => bridge(surface, op, args);
            }
        }
    "#)
}

pub fn run_repl_worker() -> io::Result<()> {
    let os_mode = bifrost_sandbox::os_sandbox::OsIsolationMode::from_env()?;
    let pre_state = bifrost_sandbox::os_sandbox::apply_pre_runtime(os_mode)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let abort = AbortSwitch::new();
    let mut worker = None;
    pool::serve_with_pre_state(Some(pre_state), |data, host, _report| {
        let eval: Eval = serde_json::from_slice(data)?;
        let req = ReplEvalRequest {
            code: eval.code,
            computer_scope: eval.computer,
            browser_scope: eval.browser,
            timeout_ms: eval.timeout_ms,
            default_endpoint: None,
            reply: oneshot::channel().0,
        };
        let context = match worker.as_ref() {
            Some(context) => context,
            None => worker.insert(
                runtime
                    .block_on(init_repl_runtime(
                        "",
                        BindingHost::Parent(host.clone()),
                        &abort,
                        runtime.handle(),
                    ))
                    .map_err(io::Error::other)?,
            ),
        };
        let result: Outcome = runtime
            .block_on(execute_eval_in_context(context, &abort, &req))
            .map_err(|e| Box::new(e.to_structured()));
        Ok(serde_json::to_vec(&result)?)
    })
}
