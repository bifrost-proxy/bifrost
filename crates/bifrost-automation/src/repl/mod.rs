pub mod docs;
#[cfg(test)]
mod tests;

pub use docs::render_repl_docs;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use parking_lot::{Mutex, RwLock};
use rquickjs::context::EvalOptions;
use rquickjs::{Context, Ctx, Error as QjsError, Function, Promise, Runtime, Value as JsValue};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::runtime::Handle as TokioHandle;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, warn};

use crate::browser::BrowserService;
use crate::computer::ComputerService;
use crate::config::{AutomationConfig, AutomationError, Result};
use crate::policy::{AbortSwitch, AutomationScope};

pub const MAX_SESSIONS: usize = 16;
pub const SESSION_IDLE_TTL: Duration = Duration::from_secs(15 * 60);
pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;
pub const MIN_TIMEOUT_MS: u64 = 100;
pub const MAX_TIMEOUT_MS: u64 = 120_000;
pub const MAX_IMAGES_PER_EVAL: usize = 8;
pub const MAX_LOGS_PER_EVAL: usize = 512;

const MEMORY_LIMIT_BYTES: usize = 32 * 1024 * 1024;
const MAX_STACK_SIZE_BYTES: usize = 1024 * 1024;
const MAX_LOG_LINE_CHARS: usize = 4_096;
const MAX_SESSION_ID_LEN: usize = 128;
const SLEEP_SLICE_MS: u64 = 50;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReplImage {
    pub mime_type: String,
    pub data_base64: String,
}

struct ReplHostServices {
    data_dir: PathBuf,
    proxy_port: Option<u16>,
    config: Arc<RwLock<AutomationConfig>>,
    abort_switch: AbortSwitch,
    computer: Arc<ComputerService>,
    browser: Arc<BrowserService>,
}

impl ReplHostServices {
    fn reload_config(&self) -> AutomationConfig {
        let loaded =
            AutomationConfig::load(&self.data_dir).unwrap_or_else(|_| self.config.read().clone());
        *self.config.write() = loaded.clone();
        loaded
    }
}

struct InterruptControl {
    deadline_epoch_ms: AtomicU64,
    timed_out: AtomicBool,
    aborted: AtomicBool,
    abort_switch: AbortSwitch,
}

impl InterruptControl {
    fn new(abort_switch: AbortSwitch) -> Self {
        Self {
            deadline_epoch_ms: AtomicU64::new(0),
            timed_out: AtomicBool::new(false),
            aborted: AtomicBool::new(false),
            abort_switch,
        }
    }

    fn arm(&self, deadline_epoch_ms: u64) {
        self.timed_out.store(false, Ordering::SeqCst);
        self.aborted.store(false, Ordering::SeqCst);
        self.deadline_epoch_ms
            .store(deadline_epoch_ms, Ordering::SeqCst);
    }

    fn disarm(&self) {
        self.deadline_epoch_ms.store(0, Ordering::SeqCst);
    }

    fn should_interrupt(&self) -> bool {
        if self.abort_switch.is_aborted() {
            self.aborted.store(true, Ordering::SeqCst);
            return true;
        }
        let deadline = self.deadline_epoch_ms.load(Ordering::Relaxed);
        if deadline > 0 && now_epoch_ms() >= deadline {
            self.timed_out.store(true, Ordering::SeqCst);
            return true;
        }
        false
    }
}

struct EvalContextState {
    computer_scope: AutomationScope,
    browser_scope: AutomationScope,
    default_endpoint: Option<String>,
    logs: Vec<String>,
    images: Vec<ReplImage>,
    deadline_epoch_ms: u64,
}

impl Default for EvalContextState {
    fn default() -> Self {
        Self {
            computer_scope: AutomationScope::None,
            browser_scope: AutomationScope::None,
            default_endpoint: None,
            logs: Vec::new(),
            images: Vec::new(),
            deadline_epoch_ms: 0,
        }
    }
}

struct ReplEvalRequest {
    code: String,
    computer_scope: AutomationScope,
    browser_scope: AutomationScope,
    timeout_ms: u64,
    default_endpoint: Option<String>,
    reply: oneshot::Sender<Result<ReplEvalOutcome>>,
}

struct ReplEvalOutcome {
    value: Value,
    logs: Vec<String>,
    images: Vec<ReplImage>,
    duration_ms: u64,
}

struct ReplSessionHandle {
    tx: mpsc::Sender<ReplEvalRequest>,
    last_used: Instant,
    eval_count: u64,
}

pub struct ReplManager {
    services: Arc<ReplHostServices>,
    sessions: Mutex<HashMap<String, ReplSessionHandle>>,
    idle_ttl: Duration,
}

impl ReplManager {
    pub fn new(
        data_dir: PathBuf,
        proxy_port: Option<u16>,
        config: Arc<RwLock<AutomationConfig>>,
        abort_switch: AbortSwitch,
        computer: Arc<ComputerService>,
        browser: Arc<BrowserService>,
    ) -> Self {
        Self {
            services: Arc::new(ReplHostServices {
                data_dir,
                proxy_port,
                config,
                abort_switch,
                computer,
                browser,
            }),
            sessions: Mutex::new(HashMap::new()),
            idle_ttl: SESSION_IDLE_TTL,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_idle_ttl(mut self, ttl: Duration) -> Self {
        self.idle_ttl = ttl;
        self
    }

    pub fn active_session_count(&self) -> usize {
        let mut sessions = self.sessions.lock();
        self.prune_locked(&mut sessions, Instant::now());
        sessions.len()
    }

    fn prune_locked(&self, sessions: &mut HashMap<String, ReplSessionHandle>, now: Instant) {
        sessions
            .retain(|_, h| !h.tx.is_closed() && now.duration_since(h.last_used) <= self.idle_ttl);
    }

    fn acquire_session(
        &self,
        session_id: &str,
        reset: bool,
        tokio_handle: TokioHandle,
    ) -> Result<(mpsc::Sender<ReplEvalRequest>, bool)> {
        let mut sessions = self.sessions.lock();
        let now = Instant::now();
        self.prune_locked(&mut sessions, now);

        if reset {
            sessions.remove(session_id);
        }

        if let Some(handle) = sessions.get_mut(session_id) {
            handle.last_used = now;
            let is_first = handle.eval_count == 0;
            return Ok((handle.tx.clone(), is_first));
        }

        if sessions.len() >= MAX_SESSIONS {
            if let Some(lru_key) = sessions
                .iter()
                .min_by_key(|(_, h)| h.last_used)
                .map(|(k, _)| k.clone())
            {
                debug!(evicted_session = %lru_key, "evicting LRU REPL session");
                sessions.remove(&lru_key);
            }
        }

        let tx =
            spawn_repl_session_thread(session_id.to_string(), self.services.clone(), tokio_handle)?;
        sessions.insert(
            session_id.to_string(),
            ReplSessionHandle {
                tx: tx.clone(),
                last_used: now,
                eval_count: 0,
            },
        );
        Ok((tx, true))
    }

    fn record_eval_completed(&self, session_id: &str) -> u64 {
        let mut sessions = self.sessions.lock();
        if let Some(handle) = sessions.get_mut(session_id) {
            handle.eval_count = handle.eval_count.saturating_add(1);
            handle.last_used = Instant::now();
            handle.eval_count
        } else {
            1
        }
    }

    pub async fn execute_repl(
        &self,
        args: &Value,
        computer_scope: AutomationScope,
        browser_scope: AutomationScope,
    ) -> Result<Value> {
        if computer_scope == AutomationScope::None && browser_scope == AutomationScope::None {
            return Err(AutomationError::PolicyDenied(
                "repl requires computer_use or browser_use scope".to_string(),
            ));
        }

        let session_id = sanitize_session_id(args.get("session_id").and_then(Value::as_str))?;
        let close = args.get("close").and_then(Value::as_bool).unwrap_or(false);
        let reset = args.get("reset").and_then(Value::as_bool).unwrap_or(false);
        let include_docs_opt = args.get("include_docs").and_then(Value::as_bool);
        let docs_topic = args
            .get("docs_topic")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let default_endpoint = args
            .get("endpoint")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let timeout_ms = args
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS);
        let code = args
            .get("code")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string);

        if close {
            self.sessions.lock().remove(&session_id);
            return Ok(json!({
                "session_id": session_id,
                "closed": true,
            }));
        }

        if code.is_none() && !reset && docs_topic.is_none() {
            return Err(AutomationError::InvalidArgument(
                "repl requires non-empty 'code' (or 'reset', 'close', or 'docs_topic')".to_string(),
            ));
        }

        let tokio_handle = TokioHandle::current();

        if let Some(code_str) = code {
            self.services.abort_switch.check()?;
            let (tx, is_first_call) = self.acquire_session(&session_id, reset, tokio_handle)?;
            let (reply_tx, reply_rx) = oneshot::channel();
            let req = ReplEvalRequest {
                code: code_str,
                computer_scope,
                browser_scope,
                timeout_ms,
                default_endpoint,
                reply: reply_tx,
            };
            tx.send(req).await.map_err(|_| {
                AutomationError::ComputerUse(format!("repl session '{session_id}' worker closed"))
            })?;
            let outcome = reply_rx.await.map_err(|_| {
                AutomationError::ComputerUse(format!(
                    "repl session '{session_id}' terminated unexpectedly"
                ))
            })??;
            let eval_count = self.record_eval_completed(&session_id);

            let want_docs = include_docs_opt.unwrap_or(is_first_call) || docs_topic.is_some();
            let mut resp = json!({
                "session_id": session_id,
                "eval_count": eval_count,
                "value": outcome.value,
                "logs": outcome.logs,
                "images": outcome.images,
                "duration_ms": outcome.duration_ms,
            });
            if want_docs {
                resp["api_docs"] = json!(render_repl_docs(
                    docs_topic.as_deref(),
                    computer_scope,
                    browser_scope
                ));
            }
            return Ok(resp);
        }

        // No code provided: handle `reset: true` and/or `docs_topic: Some(...)`.
        let is_first_call = if reset {
            let (_, first) = self.acquire_session(&session_id, true, tokio_handle)?;
            first
        } else {
            let sessions = self.sessions.lock();
            sessions
                .get(&session_id)
                .map(|h| h.eval_count == 0)
                .unwrap_or(true)
        };
        let eval_count = self
            .sessions
            .lock()
            .get(&session_id)
            .map(|h| h.eval_count)
            .unwrap_or(0);
        let want_docs = include_docs_opt.unwrap_or(is_first_call) || docs_topic.is_some();
        let mut resp = json!({
            "session_id": session_id,
            "eval_count": eval_count,
            "value": Value::Null,
            "logs": Vec::<String>::new(),
            "images": Vec::<ReplImage>::new(),
            "duration_ms": 0,
        });
        if reset {
            resp["reset"] = json!(true);
        }
        if want_docs {
            resp["api_docs"] = json!(render_repl_docs(
                docs_topic.as_deref(),
                computer_scope,
                browser_scope
            ));
        }
        Ok(resp)
    }
}

fn sanitize_session_id(raw: Option<&str>) -> Result<String> {
    let trimmed = raw.map(str::trim).unwrap_or("");
    if trimmed.is_empty() {
        return Ok("default".to_string());
    }
    if trimmed.len() > MAX_SESSION_ID_LEN {
        return Err(AutomationError::InvalidArgument(format!(
            "session_id exceeds maximum length of {MAX_SESSION_ID_LEN}"
        )));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(AutomationError::InvalidArgument(
            "session_id must not contain control characters".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

fn thread_name_for_session(session_id: &str) -> String {
    let suffix: String = session_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect();
    format!("bifrost-repl-{suffix}")
}

fn spawn_repl_session_thread(
    session_id: String,
    services: Arc<ReplHostServices>,
    tokio_handle: TokioHandle,
) -> Result<mpsc::Sender<ReplEvalRequest>> {
    let (tx, rx) = mpsc::channel::<ReplEvalRequest>(16);
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<()>>(1);
    let thread_name = thread_name_for_session(&session_id);

    std::thread::Builder::new()
        .name(thread_name)
        .spawn(move || {
            run_repl_worker_loop(session_id, services, tokio_handle, rx, ready_tx);
        })
        .map_err(|e| {
            AutomationError::ComputerUse(format!("failed to spawn repl worker thread: {e}"))
        })?;

    ready_rx.recv().map_err(|_| {
        AutomationError::ComputerUse("repl worker thread exited during initialization".to_string())
    })??;

    Ok(tx)
}

struct ReplWorkerRuntime {
    _runtime: Runtime,
    context: Context,
    eval_state: Rc<RefCell<EvalContextState>>,
    interrupt: Arc<InterruptControl>,
}

fn init_repl_runtime(
    services: &Arc<ReplHostServices>,
    tokio_handle: &TokioHandle,
) -> Result<ReplWorkerRuntime> {
    let runtime = Runtime::new()
        .map_err(|e| AutomationError::ComputerUse(format!("quickjs runtime init failed: {e}")))?;
    runtime.set_memory_limit(MEMORY_LIMIT_BYTES);
    runtime.set_max_stack_size(MAX_STACK_SIZE_BYTES);

    let interrupt = Arc::new(InterruptControl::new(services.abort_switch.clone()));
    let interrupt_cb = interrupt.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || interrupt_cb.should_interrupt())));

    let context = Context::full(&runtime)
        .map_err(|e| AutomationError::ComputerUse(format!("quickjs context init failed: {e}")))?;
    let eval_state = Rc::new(RefCell::new(EvalContextState::default()));
    context.with(|ctx| {
        install_host_bindings(
            &ctx,
            eval_state.clone(),
            services.clone(),
            tokio_handle.clone(),
            interrupt.clone(),
        )
    })?;
    Ok(ReplWorkerRuntime {
        _runtime: runtime,
        context,
        eval_state,
        interrupt,
    })
}

fn run_repl_worker_loop(
    session_id: String,
    services: Arc<ReplHostServices>,
    tokio_handle: TokioHandle,
    mut rx: mpsc::Receiver<ReplEvalRequest>,
    ready_tx: std::sync::mpsc::SyncSender<Result<()>>,
) {
    let worker = match init_repl_runtime(&services, &tokio_handle) {
        Ok(parts) => parts,
        Err(e) => {
            let _ = ready_tx.send(Err(e));
            return;
        }
    };

    let _ = ready_tx.send(Ok(()));
    debug!(session_id = %session_id, "REPL worker thread initialized");

    while let Some(req) = rx.blocking_recv() {
        let outcome = execute_eval_in_context(
            &worker.context,
            &worker.eval_state,
            &worker.interrupt,
            &services.abort_switch,
            &req,
        );
        let _ = req.reply.send(outcome);
    }

    debug!(session_id = %session_id, "REPL worker thread exiting");
}

fn install_host_bindings<'js>(
    ctx: &Ctx<'js>,
    eval_state: Rc<RefCell<EvalContextState>>,
    services: Arc<ReplHostServices>,
    tokio_handle: TokioHandle,
    interrupt: Arc<InterruptControl>,
) -> Result<()> {
    let globals = ctx.globals();

    // __bifrost_computer(op, argsJson)
    {
        let st = eval_state.clone();
        let svc = services.clone();
        let intr = interrupt.clone();
        let func = Function::new(
            ctx.clone(),
            move |op: String, args_json: String| -> String {
                if let Some(err_json) = check_interrupt_host_error(&intr) {
                    return err_json;
                }
                let args: Value = match serde_json::from_str(&args_json) {
                    Ok(v) => v,
                    Err(e) => {
                        return host_err_json(
                            "invalid_argument",
                            &format!("invalid computer args JSON: {e}"),
                        );
                    }
                };
                let scope = st.borrow().computer_scope;
                let cfg = svc.reload_config();
                match svc.computer.execute_command(&op, &args, scope, &cfg) {
                    Ok(val) => serde_json::to_string(&val).unwrap_or_else(|_| "null".to_string()),
                    Err(err) => automation_err_to_host_json(&err),
                }
            },
        )
        .map_err(|e| AutomationError::ComputerUse(format!("bind __bifrost_computer: {e}")))?;
        globals
            .set("__bifrost_computer", func)
            .map_err(|e| AutomationError::ComputerUse(format!("set __bifrost_computer: {e}")))?;
    }

    // __bifrost_browser(op, argsJson)
    {
        let st = eval_state.clone();
        let svc = services.clone();
        let handle = tokio_handle;
        let intr = interrupt.clone();
        let func = Function::new(
            ctx.clone(),
            move |op: String, args_json: String| -> String {
                if let Some(err_json) = check_interrupt_host_error(&intr) {
                    return err_json;
                }
                let mut args: Value = match serde_json::from_str(&args_json) {
                    Ok(v) => v,
                    Err(e) => {
                        return host_err_json(
                            "invalid_argument",
                            &format!("invalid browser args JSON: {e}"),
                        );
                    }
                };
                let (scope, default_ep, deadline_ms) = {
                    let s = st.borrow();
                    (
                        s.browser_scope,
                        s.default_endpoint.clone(),
                        s.deadline_epoch_ms,
                    )
                };
                if let Some(ep) = default_ep {
                    if let Some(obj) = args.as_object_mut() {
                        let has_ep = obj
                            .get("endpoint")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .is_some_and(|s| !s.is_empty());
                        if !has_ep {
                            obj.insert("endpoint".to_string(), json!(ep));
                        }
                    }
                }
                let cfg = svc.reload_config();
                let remaining_ms = deadline_ms.saturating_sub(now_epoch_ms()).max(50);
                let res = handle.block_on(async {
                    match tokio::time::timeout(
                        Duration::from_millis(remaining_ms),
                        svc.browser.execute_command(
                            &op,
                            &args,
                            scope,
                            &cfg,
                            &svc.data_dir,
                            svc.proxy_port,
                        ),
                    )
                    .await
                    {
                        Ok(r) => r,
                        Err(_) => {
                            intr.timed_out.store(true, Ordering::SeqCst);
                            Err(AutomationError::ComputerUse(
                                "repl browser call timed out".to_string(),
                            ))
                        }
                    }
                });
                match res {
                    Ok(val) => serde_json::to_string(&val).unwrap_or_else(|_| "null".to_string()),
                    Err(err) => automation_err_to_host_json(&err),
                }
            },
        )
        .map_err(|e| AutomationError::ComputerUse(format!("bind __bifrost_browser: {e}")))?;
        globals
            .set("__bifrost_browser", func)
            .map_err(|e| AutomationError::ComputerUse(format!("set __bifrost_browser: {e}")))?;
    }

    // __bifrost_sleep(ms)
    {
        let st = eval_state.clone();
        let intr = interrupt.clone();
        let func = Function::new(ctx.clone(), move |ms: f64| -> String {
            let requested = if ms.is_finite() && ms > 0.0 {
                (ms as u64).min(MAX_TIMEOUT_MS)
            } else {
                0
            };
            let target_end = now_epoch_ms().saturating_add(requested);
            let deadline = st.borrow().deadline_epoch_ms;
            loop {
                if intr.abort_switch.is_aborted() {
                    intr.aborted.store(true, Ordering::SeqCst);
                    return host_err_json("aborted", "automation aborted during sleep");
                }
                let now = now_epoch_ms();
                if deadline > 0 && now >= deadline {
                    intr.timed_out.store(true, Ordering::SeqCst);
                    return host_err_json("timeout", "repl execution timed out during sleep");
                }
                if now >= target_end {
                    return "null".to_string();
                }
                let mut wait = target_end.saturating_sub(now).min(SLEEP_SLICE_MS);
                if deadline > 0 {
                    wait = wait.min(deadline.saturating_sub(now).max(1));
                }
                std::thread::sleep(Duration::from_millis(wait));
            }
        })
        .map_err(|e| AutomationError::ComputerUse(format!("bind __bifrost_sleep: {e}")))?;
        globals
            .set("__bifrost_sleep", func)
            .map_err(|e| AutomationError::ComputerUse(format!("set __bifrost_sleep: {e}")))?;
    }

    // __bifrost_log(level, msg)
    {
        let st = eval_state.clone();
        let func = Function::new(ctx.clone(), move |level: String, msg: String| {
            let mut state = st.borrow_mut();
            if state.logs.len() >= MAX_LOGS_PER_EVAL {
                return;
            }
            let truncated = truncate_chars(&msg, MAX_LOG_LINE_CHARS);
            let formatted = match level.as_str() {
                "warn" => format!("[warn] {truncated}"),
                "error" => format!("[error] {truncated}"),
                _ => truncated,
            };
            state.logs.push(formatted);
        })
        .map_err(|e| AutomationError::ComputerUse(format!("bind __bifrost_log: {e}")))?;
        globals
            .set("__bifrost_log", func)
            .map_err(|e| AutomationError::ComputerUse(format!("set __bifrost_log: {e}")))?;
    }

    // __bifrost_emit_image(mime, b64)
    {
        let st = eval_state.clone();
        let func = Function::new(ctx.clone(), move |mime: String, b64: String| -> bool {
            let mut state = st.borrow_mut();
            if b64.trim().is_empty() || state.images.len() >= MAX_IMAGES_PER_EVAL {
                return false;
            }
            let mime_type = if mime.trim().is_empty() {
                "image/png".to_string()
            } else {
                mime.trim().to_string()
            };
            state.images.push(ReplImage {
                mime_type,
                data_base64: b64,
            });
            true
        })
        .map_err(|e| AutomationError::ComputerUse(format!("bind __bifrost_emit_image: {e}")))?;
        globals
            .set("__bifrost_emit_image", func)
            .map_err(|e| AutomationError::ComputerUse(format!("set __bifrost_emit_image: {e}")))?;
    }

    // __bifrost_help(topic)
    {
        let st = eval_state;
        let func = Function::new(ctx.clone(), move |topic: String| -> String {
            let state = st.borrow();
            render_repl_docs(
                Some(topic.as_str()),
                state.computer_scope,
                state.browser_scope,
            )
        })
        .map_err(|e| AutomationError::ComputerUse(format!("bind __bifrost_help: {e}")))?;
        globals
            .set("__bifrost_help", func)
            .map_err(|e| AutomationError::ComputerUse(format!("set __bifrost_help: {e}")))?;
    }

    ctx.eval::<(), _>(docs::BOOTSTRAP_JS).map_err(|e| {
        let detail = extract_js_exception(ctx)
            .map(|f| f.message)
            .unwrap_or_else(|| e.to_string());
        AutomationError::ComputerUse(format!("repl bootstrap failed: {detail}"))
    })?;

    Ok(())
}

struct JsEvalFailure {
    kind: Option<String>,
    message: String,
    is_syntax_error: bool,
}

fn execute_eval_in_context(
    context: &Context,
    eval_state: &Rc<RefCell<EvalContextState>>,
    interrupt: &Arc<InterruptControl>,
    abort_switch: &AbortSwitch,
    req: &ReplEvalRequest,
) -> Result<ReplEvalOutcome> {
    abort_switch.check()?;

    let started = Instant::now();
    let deadline_ms = now_epoch_ms().saturating_add(req.timeout_ms);

    {
        let mut st = eval_state.borrow_mut();
        st.computer_scope = req.computer_scope;
        st.browser_scope = req.browser_scope;
        st.default_endpoint = req.default_endpoint.clone();
        st.logs.clear();
        st.images.clear();
        st.deadline_epoch_ms = deadline_ms;
    }

    interrupt.arm(deadline_ms);
    let eval_res = context.with(|ctx| eval_user_code(&ctx, &req.code));
    interrupt.disarm();

    let (logs, mut images) = {
        let mut st = eval_state.borrow_mut();
        st.deadline_epoch_ms = 0;
        (std::mem::take(&mut st.logs), std::mem::take(&mut st.images))
    };

    if interrupt.aborted.load(Ordering::SeqCst) || abort_switch.is_aborted() {
        let reason = abort_switch
            .status()
            .reason
            .unwrap_or_else(|| "stopped by local user".to_string());
        return Err(AutomationError::Aborted(reason));
    }

    if interrupt.timed_out.load(Ordering::SeqCst) {
        return Err(AutomationError::ComputerUse(format!(
            "repl execution timed out after {}ms",
            req.timeout_ms
        )));
    }

    match eval_res {
        Ok(mut value) => {
            lift_screenshot_from_value(&mut value, &mut images);
            Ok(ReplEvalOutcome {
                value,
                logs,
                images,
                duration_ms: started.elapsed().as_millis() as u64,
            })
        }
        Err(failure) => {
            warn!(kind = ?failure.kind, error = %failure.message, "REPL eval failed");
            Err(map_js_failure_to_automation_error(failure))
        }
    }
}

fn eval_user_code<'js>(ctx: &Ctx<'js>, code: &str) -> std::result::Result<Value, JsEvalFailure> {
    let prepared = rewrite_top_level_lexical_declarations(code);
    let mut sync_opts = EvalOptions::default();
    sync_opts.strict = false;

    let first_attempt: std::result::Result<JsValue<'js>, QjsError> =
        ctx.eval_with_options(prepared.as_str(), sync_opts);

    let final_val = match first_attempt {
        Ok(val) => resolve_maybe_promise(ctx, val)?,
        Err(QjsError::Exception) => {
            let failure = extract_js_exception(ctx).unwrap_or(JsEvalFailure {
                kind: None,
                message: "JavaScript exception".to_string(),
                is_syntax_error: false,
            });
            if failure.is_syntax_error && code_contains_await(&prepared) {
                eval_top_level_await(ctx, &prepared).map_err(annotate_redeclaration_hint)?
            } else {
                return Err(annotate_redeclaration_hint(failure));
            }
        }
        Err(e) => {
            return Err(JsEvalFailure {
                kind: None,
                message: e.to_string(),
                is_syntax_error: false,
            });
        }
    };

    js_value_to_json(ctx, final_val)
}

fn annotate_redeclaration_hint(mut failure: JsEvalFailure) -> JsEvalFailure {
    if failure.is_syntax_error
        && failure
            .message
            .to_ascii_lowercase()
            .contains("redeclaration")
    {
        failure.message.push_str(
            " (Hint: persistent REPL sessions retain bindings across turns; reuse the existing binding, wrap temporary declarations in `{ ... }`, or pass `reset: true` to clear the session.)",
        );
    }
    failure
}

/// Rewrites top-level statement-starting `const`/`let` declarations to `var` so multi-turn
/// scripts in a persistent QuickJS REPL can redeclare names like `const tab = ...` across turns
/// (matching Node.js REPL / DevTools Console ergonomics) while preserving block-scoped
/// `const`/`let` inside `{ ... }`, functions, `for (let ...)`, strings, comments, and regexes.
pub(crate) fn rewrite_top_level_lexical_declarations(code: &str) -> String {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    let mut brace_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut template_brace_depths: Vec<usize> = Vec::new();
    let mut in_template = false;
    let mut at_stmt_start = true;
    let mut prev_non_ws: Option<u8> = None;

    while i < len {
        let b = bytes[i];

        if in_template {
            if b == b'\\' && i + 1 < len {
                let start = i;
                i += 2;
                while i < len && !code.is_char_boundary(i) {
                    i += 1;
                }
                out.push_str(&code[start..i]);
                continue;
            }
            if b == b'`' {
                out.push('`');
                i += 1;
                in_template = false;
                prev_non_ws = Some(b'`');
                continue;
            }
            if b == b'$' && i + 1 < len && bytes[i + 1] == b'{' {
                out.push_str("${");
                i += 2;
                template_brace_depths.push(brace_depth);
                brace_depth += 1;
                in_template = false;
                at_stmt_start = false;
                prev_non_ws = Some(b'{');
                continue;
            }
            let ch = code[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }

        // Single-line comment
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            let start = i;
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            out.push_str(&code[start..i]);
            continue;
        }
        // Block comment
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            if i + 1 < len {
                i += 2;
            } else {
                i = len;
            }
            out.push_str(&code[start..i]);
            continue;
        }
        // Quoted string literal
        if b == b'\'' || b == b'"' {
            let quote = b;
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    while i < len && !code.is_char_boundary(i) {
                        i += 1;
                    }
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                let ch = code[i..].chars().next().unwrap();
                i += ch.len_utf8();
            }
            out.push_str(&code[start..i]);
            at_stmt_start = false;
            prev_non_ws = Some(quote);
            continue;
        }
        // Template literal start
        if b == b'`' {
            out.push('`');
            i += 1;
            in_template = true;
            at_stmt_start = false;
            prev_non_ws = Some(b'`');
            continue;
        }
        // Single-line regex literal after expression-leading punctuation
        if b == b'/'
            && matches!(
                prev_non_ws,
                None | Some(
                    b'=' | b'('
                        | b','
                        | b':'
                        | b'['
                        | b'!'
                        | b'&'
                        | b'|'
                        | b'?'
                        | b'{'
                        | b'}'
                        | b';'
                        | b'\n'
                )
            )
        {
            if let Some(end_idx) = scan_single_line_regex(code, i) {
                out.push_str(&code[i..end_idx]);
                i = end_idx;
                at_stmt_start = false;
                prev_non_ws = Some(b'/');
                continue;
            }
        }

        // Whitespace
        if b.is_ascii_whitespace() {
            out.push(b as char);
            i += 1;
            if b == b'\n'
                && brace_depth == 0
                && paren_depth == 0
                && bracket_depth == 0
                && prev_non_ws != Some(b'.')
            {
                at_stmt_start = true;
            }
            continue;
        }

        // Delimiters & nesting
        match b {
            b'{' => {
                brace_depth += 1;
                at_stmt_start = false;
                prev_non_ws = Some(b);
                out.push('{');
                i += 1;
                continue;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                out.push('}');
                i += 1;
                if template_brace_depths.last().copied() == Some(brace_depth) {
                    template_brace_depths.pop();
                    in_template = true;
                } else if brace_depth == 0 && paren_depth == 0 && bracket_depth == 0 {
                    at_stmt_start = true;
                }
                prev_non_ws = Some(b);
                continue;
            }
            b'(' => {
                paren_depth += 1;
                at_stmt_start = false;
                prev_non_ws = Some(b);
                out.push('(');
                i += 1;
                continue;
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                at_stmt_start = false;
                prev_non_ws = Some(b);
                out.push(')');
                i += 1;
                continue;
            }
            b'[' => {
                bracket_depth += 1;
                at_stmt_start = false;
                prev_non_ws = Some(b);
                out.push('[');
                i += 1;
                continue;
            }
            b']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                at_stmt_start = false;
                prev_non_ws = Some(b);
                out.push(']');
                i += 1;
                continue;
            }
            b';' => {
                if brace_depth == 0 && paren_depth == 0 && bracket_depth == 0 {
                    at_stmt_start = true;
                }
                prev_non_ws = Some(b);
                out.push(';');
                i += 1;
                continue;
            }
            _ => {}
        }

        // Identifiers / keywords
        if is_js_ident_start_byte(b) {
            let start = i;
            let ch = code[i..].chars().next().unwrap();
            i += ch.len_utf8();
            while i < len {
                let next_ch = code[i..].chars().next().unwrap();
                if next_ch.is_ascii() {
                    if !is_js_ident_byte(bytes[i]) {
                        break;
                    }
                    i += 1;
                } else if next_ch.is_alphanumeric() {
                    i += next_ch.len_utf8();
                } else {
                    break;
                }
            }
            let ident = &code[start..i];
            let is_top_level = brace_depth == 0 && paren_depth == 0 && bracket_depth == 0;
            if is_top_level
                && at_stmt_start
                && prev_non_ws != Some(b'.')
                && (ident == "const" || ident == "let")
                && next_token_starts_binding(code, i)
            {
                out.push_str("var");
            } else {
                out.push_str(ident);
            }
            at_stmt_start = false;
            prev_non_ws = Some(b'a');
            continue;
        }

        let ch = code[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
        at_stmt_start = false;
        prev_non_ws = if ch.is_ascii() { Some(b) } else { Some(b'a') };
    }

    out
}

fn is_js_ident_start_byte(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$' || b >= 0x80
}

fn next_token_starts_binding(code: &str, mut idx: usize) -> bool {
    let bytes = code.as_bytes();
    let len = bytes.len();
    while idx < len {
        if bytes[idx].is_ascii_whitespace() {
            idx += 1;
        } else if bytes[idx] == b'/' && idx + 1 < len && bytes[idx + 1] == b'/' {
            idx += 2;
            while idx < len && bytes[idx] != b'\n' {
                idx += 1;
            }
        } else if bytes[idx] == b'/' && idx + 1 < len && bytes[idx + 1] == b'*' {
            idx += 2;
            while idx + 1 < len && !(bytes[idx] == b'*' && bytes[idx + 1] == b'/') {
                idx += 1;
            }
            idx = (idx + 2).min(len);
        } else {
            break;
        }
    }
    if idx >= len {
        return false;
    }
    let next = bytes[idx];
    next == b'{' || next == b'[' || is_js_ident_start_byte(next)
}

fn scan_single_line_regex(code: &str, start: usize) -> Option<usize> {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut i = start + 1;
    let mut in_class = false;
    while i < len {
        let b = bytes[i];
        if b == b'\n' || b == b'\r' {
            return None;
        }
        if b == b'\\' && i + 1 < len {
            i += 2;
            continue;
        }
        if b == b'[' {
            in_class = true;
            i += 1;
            continue;
        }
        if b == b']' {
            in_class = false;
            i += 1;
            continue;
        }
        if b == b'/' && !in_class {
            i += 1;
            while i < len && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            return Some(i);
        }
        let ch = code[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    None
}

fn eval_top_level_await<'js>(
    ctx: &Ctx<'js>,
    code: &str,
) -> std::result::Result<JsValue<'js>, JsEvalFailure> {
    let mut async_opts = EvalOptions::default();
    async_opts.strict = false;
    async_opts.promise = true;

    let promise: Promise<'js> = ctx
        .eval_with_options(code, async_opts)
        .map_err(|e| qjs_err_to_failure(ctx, e))?;

    let resolved: JsValue<'js> = promise.finish().map_err(|e| qjs_err_to_failure(ctx, e))?;

    // QuickJS JS_EVAL_FLAG_ASYNC resolves global scripts to `{ value: <completion> }`.
    if let Some(obj) = resolved.as_object() {
        if obj.contains_key("value").unwrap_or(false) {
            if let Ok(inner) = obj.get::<_, JsValue<'js>>("value") {
                return resolve_maybe_promise(ctx, inner);
            }
        }
    }

    resolve_maybe_promise(ctx, resolved)
}

fn resolve_maybe_promise<'js>(
    ctx: &Ctx<'js>,
    val: JsValue<'js>,
) -> std::result::Result<JsValue<'js>, JsEvalFailure> {
    if let Some(promise) = val.as_promise().cloned() {
        let resolved: JsValue<'js> = promise.finish().map_err(|e| qjs_err_to_failure(ctx, e))?;
        return Ok(resolved);
    }

    while ctx.execute_pending_job() {}
    Ok(val)
}

fn qjs_err_to_failure(ctx: &Ctx<'_>, err: QjsError) -> JsEvalFailure {
    match err {
        QjsError::Exception => extract_js_exception(ctx).unwrap_or(JsEvalFailure {
            kind: None,
            message: "JavaScript exception".to_string(),
            is_syntax_error: false,
        }),
        QjsError::WouldBlock => JsEvalFailure {
            kind: None,
            message: "promise remained pending without settling".to_string(),
            is_syntax_error: false,
        },
        other => JsEvalFailure {
            kind: None,
            message: other.to_string(),
            is_syntax_error: false,
        },
    }
}

fn extract_js_exception(ctx: &Ctx<'_>) -> Option<JsEvalFailure> {
    let exc = ctx.catch();
    if exc.is_undefined() || exc.is_null() {
        return None;
    }
    if let Some(obj) = exc.as_object() {
        let name = obj.get::<_, String>("name").ok().unwrap_or_default();
        let msg = obj.get::<_, String>("message").ok().unwrap_or_default();
        let code = obj.get::<_, String>("code").ok().filter(|s| !s.is_empty());
        let is_syntax_error = name == "SyntaxError";
        let message = if !name.is_empty() && !msg.is_empty() {
            format!("{name}: {msg}")
        } else if !msg.is_empty() {
            msg
        } else if let Ok(Some(json_str)) = ctx.json_stringify(exc.clone()) {
            json_str.to_string().unwrap_or_else(|_| format!("{exc:?}"))
        } else {
            format!("{exc:?}")
        };
        return Some(JsEvalFailure {
            kind: code,
            message,
            is_syntax_error,
        });
    }
    let message = exc
        .into_string()
        .and_then(|s| s.to_string().ok())
        .unwrap_or_else(|| "JavaScript exception".to_string());
    Some(JsEvalFailure {
        kind: None,
        message,
        is_syntax_error: false,
    })
}

fn js_value_to_json<'js>(
    ctx: &Ctx<'js>,
    val: JsValue<'js>,
) -> std::result::Result<Value, JsEvalFailure> {
    if val.is_undefined() || val.is_null() {
        return Ok(Value::Null);
    }
    if let Some(b) = val.as_bool() {
        return Ok(Value::Bool(b));
    }
    if let Some(i) = val.as_int() {
        return Ok(Value::Number(i.into()));
    }
    if let Some(f) = val.as_float() {
        return Ok(serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null));
    }
    if let Some(s) = val.as_string() {
        return s
            .to_string()
            .map(Value::String)
            .map_err(|e| qjs_err_to_failure(ctx, e));
    }
    match ctx.json_stringify(val.clone()) {
        Ok(Some(json_str)) => {
            let raw = json_str
                .to_string()
                .map_err(|e| qjs_err_to_failure(ctx, e))?;
            serde_json::from_str(&raw).map_err(|e| JsEvalFailure {
                kind: None,
                message: format!("serialize repl result failed: {e}"),
                is_syntax_error: false,
            })
        }
        Ok(None) => Ok(Value::Null),
        Err(_) => {
            // Circular object or BigInt: fall back to string representation.
            let _ = ctx.catch();
            Ok(Value::String(format!("{val:?}")))
        }
    }
}

fn code_contains_await(code: &str) -> bool {
    let bytes = code.as_bytes();
    let needle = b"await";
    if bytes.len() < needle.len() {
        return false;
    }
    for i in 0..=(bytes.len() - needle.len()) {
        if &bytes[i..i + needle.len()] == needle {
            let prev_ok = i == 0 || !is_js_ident_byte(bytes[i - 1]);
            let next_ok =
                i + needle.len() == bytes.len() || !is_js_ident_byte(bytes[i + needle.len()]);
            if prev_ok && next_ok {
                return true;
            }
        }
    }
    false
}

fn is_js_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn lift_screenshot_from_value(value: &mut Value, images: &mut Vec<ReplImage>) {
    let Some(obj) = value.as_object_mut() else {
        return;
    };

    if try_lift_image_object(obj, images) {
        return;
    }

    if let Some(nested) = obj.get_mut("screenshot").and_then(Value::as_object_mut) {
        try_lift_image_object(nested, images);
    }
}

fn try_lift_image_object(
    obj: &mut serde_json::Map<String, Value>,
    images: &mut Vec<ReplImage>,
) -> bool {
    let mime = obj
        .get("mime_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let b64 = obj
        .get("data_base64")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");

    if !mime.starts_with("image/") || b64.is_empty() {
        return false;
    }

    let mime_owned = mime.to_string();
    let b64_owned = b64.to_string();
    let b64_len = b64_owned.len();

    let already_emitted = images
        .iter()
        .any(|img| img.mime_type == mime_owned && img.data_base64 == b64_owned);
    if !already_emitted && images.len() < MAX_IMAGES_PER_EVAL {
        images.push(ReplImage {
            mime_type: mime_owned,
            data_base64: b64_owned,
        });
    }

    obj.remove("data_base64");
    obj.insert("lifted_to_images".to_string(), json!(true));
    obj.insert("omitted_data_base64_chars".to_string(), json!(b64_len));
    true
}

fn check_interrupt_host_error(intr: &InterruptControl) -> Option<String> {
    if intr.abort_switch.is_aborted() {
        intr.aborted.store(true, Ordering::SeqCst);
        return Some(host_err_json("aborted", "automation aborted"));
    }
    let deadline = intr.deadline_epoch_ms.load(Ordering::Relaxed);
    if deadline > 0 && now_epoch_ms() >= deadline {
        intr.timed_out.store(true, Ordering::SeqCst);
        return Some(host_err_json("timeout", "repl execution timed out"));
    }
    None
}

fn host_err_json(kind: &str, message: &str) -> String {
    json!({
        "__bifrost_err": message,
        "__bifrost_err_kind": kind,
    })
    .to_string()
}

fn automation_err_to_host_json(err: &AutomationError) -> String {
    let kind = match err {
        AutomationError::PolicyDenied(_) => "policy_denied",
        AutomationError::PermissionDenied(_) => "permission_denied",
        AutomationError::Aborted(_) => "aborted",
        AutomationError::InvalidArgument(_) => "invalid_argument",
        AutomationError::BrowserCdp(_) => "browser_cdp",
        AutomationError::Unsupported(_) => "unsupported",
        AutomationError::NotFound(_) => "not_found",
        AutomationError::ComputerUse(_) | AutomationError::Io(_) | AutomationError::Json(_) => {
            "execution_error"
        }
    };
    host_err_json(kind, &err.to_string())
}

fn map_js_failure_to_automation_error(failure: JsEvalFailure) -> AutomationError {
    match failure.kind.as_deref() {
        Some("policy_denied") => AutomationError::PolicyDenied(failure.message),
        Some("permission_denied") => AutomationError::PermissionDenied(failure.message),
        Some("aborted") => AutomationError::Aborted(failure.message),
        Some("invalid_argument") => AutomationError::InvalidArgument(failure.message),
        Some("browser_cdp") => AutomationError::BrowserCdp(failure.message),
        Some("unsupported") => AutomationError::Unsupported(failure.message),
        Some("not_found") => AutomationError::NotFound(failure.message),
        _ => AutomationError::ComputerUse(failure.message),
    }
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    let mut chars = input.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}...(truncated)")
    } else {
        collected
    }
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
