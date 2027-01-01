pub mod docs;
mod process;
mod proxy_bridge;
use bifrost_sandbox::pool::{self, Workload};
pub use process::run_repl_worker;
mod rewrite;
#[cfg(test)]
mod tests;

pub use docs::render_repl_docs;
#[cfg(test)]
pub(crate) use rewrite::rewrite_top_level_lexical_declarations;
#[cfg(not(test))]
use rewrite::rewrite_top_level_lexical_declarations;
use rewrite::{code_contains_await, code_has_top_level_await};

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bifrost_sandbox::js::{
    self, AsyncContext, Ctx, Error as QjsError, EvalOptions, Function, JobError, Promise,
    Value as JsValue,
};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::runtime::Handle as TokioHandle;
use tokio::sync::{mpsc, oneshot, Notify};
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
const ABORT_POLL_MS: u64 = 20;
const IDLE_DRAIN_TIMEOUT_MS: u64 = 50;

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

struct EvalCancellation {
    cancelled: AtomicBool,
    notify: Notify,
}

impl EvalCancellation {
    fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            notify: Notify::new(),
        }
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    async fn notified(&self) {
        if self.is_cancelled() {
            return;
        }
        let fut = self.notify.notified();
        tokio::pin!(fut);
        fut.as_mut().enable();
        if self.is_cancelled() {
            return;
        }
        fut.await;
    }
}

struct InFlightGuard {
    counter: Arc<AtomicUsize>,
    idle_notify: Arc<Notify>,
}

impl InFlightGuard {
    fn enter(counter: &Arc<AtomicUsize>, idle_notify: &Arc<Notify>) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self {
            counter: counter.clone(),
            idle_notify: idle_notify.clone(),
        }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.counter.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.idle_notify.notify_waiters();
        }
    }
}

struct EvalContextState {
    computer_scope: AutomationScope,
    browser_scope: AutomationScope,
    default_endpoint: Option<String>,
    logs: Vec<String>,
    dropped_logs: usize,
    images: Vec<ReplImage>,
    dropped_images: usize,
    deadline_epoch_ms: u64,
    eval_cancel: Arc<EvalCancellation>,
}

impl Default for EvalContextState {
    fn default() -> Self {
        Self {
            computer_scope: AutomationScope::None,
            browser_scope: AutomationScope::None,
            default_endpoint: None,
            logs: Vec::new(),
            dropped_logs: 0,
            images: Vec::new(),
            dropped_images: 0,
            deadline_epoch_ms: 0,
            eval_cancel: Arc::new(EvalCancellation::new()),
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

#[derive(Serialize, Deserialize)]
struct ReplEvalOutcome {
    value: Value,
    logs: Vec<String>,
    dropped_logs: usize,
    images: Vec<ReplImage>,
    dropped_images: usize,
    duration_ms: u64,
}

struct ReplSessionHandle {
    // Dropping the manager's handle also cancels an active isolated turn.
    _lifetime: Arc<()>,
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

        let lifetime = Arc::new(());
        let tx = spawn_repl_session_thread(
            session_id.to_string(),
            self.services.clone(),
            tokio_handle,
            Arc::downgrade(&lifetime),
        )?;
        sessions.insert(
            session_id.to_string(),
            ReplSessionHandle {
                _lifetime: lifetime,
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
            let (tx, _is_first_call) = self.acquire_session(&session_id, reset, tokio_handle)?;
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

            let want_docs = include_docs_opt.unwrap_or(false) || docs_topic.is_some();
            let mut resp = json!({
                "session_id": session_id,
                "eval_count": eval_count,
                "value": outcome.value,
                "logs": outcome.logs,
                "images": outcome.images,
                "duration_ms": outcome.duration_ms,
            });
            if outcome.dropped_logs > 0 {
                resp["logs_truncated"] = json!(true);
                resp["dropped_logs"] = json!(outcome.dropped_logs);
            }
            if outcome.dropped_images > 0 {
                resp["images_dropped"] = json!(outcome.dropped_images);
            }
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
        if reset {
            let _ = self.acquire_session(&session_id, true, tokio_handle)?;
        }
        let eval_count = self
            .sessions
            .lock()
            .get(&session_id)
            .map(|h| h.eval_count)
            .unwrap_or(0);
        let want_docs = include_docs_opt.unwrap_or(false) || docs_topic.is_some();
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
    lifetime: std::sync::Weak<()>,
) -> Result<mpsc::Sender<ReplEvalRequest>> {
    let (tx, rx) = mpsc::channel::<ReplEvalRequest>(16);
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<()>>(1);
    let thread_name = thread_name_for_session(&session_id);

    std::thread::Builder::new()
        .name(thread_name)
        .spawn(move || {
            if pool::isolated(Workload::Repl) {
                process::session_loop(session_id, services, tokio_handle, rx, ready_tx, lifetime);
            } else {
                run_repl_worker_loop(session_id, services, tokio_handle, rx, ready_tx);
            }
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
    context: AsyncContext,
    eval_state: Rc<RefCell<EvalContextState>>,
    interrupt: Arc<InterruptControl>,
    in_flight_async: Arc<AtomicUsize>,
    idle_notify: Arc<Notify>,
}

enum BindingHost {
    Local(Arc<ReplHostServices>),
    Parent(pool::Host),
}

async fn init_repl_runtime(
    session_id: &str,
    bindings: BindingHost,
    abort: &AbortSwitch,
    tokio_handle: &TokioHandle,
) -> Result<ReplWorkerRuntime> {
    let interrupt = Arc::new(InterruptControl::new(abort.clone()));
    let interrupt_cb = interrupt.clone();
    let context =
        bifrost_sandbox::async_session(MEMORY_LIMIT_BYTES, MAX_STACK_SIZE_BYTES, move || {
            interrupt_cb.should_interrupt()
        })
        .await
        .map_err(|e| AutomationError::ComputerUse(format!("quickjs session init failed: {e}")))?;
    let eval_state = Rc::new(RefCell::new(EvalContextState::default()));
    let in_flight_async = Arc::new(AtomicUsize::new(0));
    let idle_notify = Arc::new(Notify::new());

    context
        .with(|ctx| {
            install_host_bindings(
                &ctx,
                session_id.to_string(),
                eval_state.clone(),
                bindings,
                tokio_handle.clone(),
                interrupt.clone(),
                in_flight_async.clone(),
                idle_notify.clone(),
            )
        })
        .await?;

    Ok(ReplWorkerRuntime {
        context,
        eval_state,
        interrupt,
        in_flight_async,
        idle_notify,
    })
}

fn run_repl_worker_loop(
    session_id: String,
    services: Arc<ReplHostServices>,
    tokio_handle: TokioHandle,
    mut rx: mpsc::Receiver<ReplEvalRequest>,
    ready_tx: std::sync::mpsc::SyncSender<Result<()>>,
) {
    let local_rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            let _ = ready_tx.send(Err(AutomationError::ComputerUse(format!(
                "repl local tokio runtime init failed: {e}"
            ))));
            return;
        }
    };

    let local_set = tokio::task::LocalSet::new();
    local_set.block_on(&local_rt, async move {
        services
            .computer
            .clear_session_screenshot_frame(&session_id);
        let worker = match init_repl_runtime(
            &session_id,
            BindingHost::Local(services.clone()),
            &services.abort_switch,
            &tokio_handle,
        )
        .await
        {
            Ok(parts) => parts,
            Err(e) => {
                let _ = ready_tx.send(Err(e));
                return;
            }
        };

        let _ = ready_tx.send(Ok(()));
        debug!(session_id = %session_id, "REPL async worker thread initialized");

        while let Some(req) = rx.recv().await {
            let outcome = execute_eval_in_context(&worker, &services.abort_switch, &req).await;
            let _ = req.reply.send(outcome);
        }

        services
            .computer
            .clear_session_screenshot_frame(&session_id);
        debug!(session_id = %session_id, "REPL async worker thread exiting");
    });
}

fn inject_default_endpoint(args: &mut Value, default_ep: Option<&str>) {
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
}

async fn wait_for_abort(intr: &InterruptControl) {
    loop {
        if intr.abort_switch.is_aborted() {
            intr.aborted.store(true, Ordering::SeqCst);
            return;
        }
        tokio::time::sleep(Duration::from_millis(ABORT_POLL_MS)).await;
    }
}

async fn wait_for_deadline(deadline_ms: u64, intr: &InterruptControl) {
    if deadline_ms == 0 {
        std::future::pending::<()>().await;
    }
    let remaining = deadline_ms.saturating_sub(now_epoch_ms());
    if remaining > 0 {
        tokio::time::sleep(Duration::from_millis(remaining)).await;
    }
    intr.timed_out.store(true, Ordering::SeqCst);
}

fn inject_repl_session_id(args: &mut Value, session_id: &str) {
    if let Some(obj) = args.as_object_mut() {
        obj.entry("_session_id".to_string())
            .or_insert_with(|| json!(session_id));
    }
}

#[allow(clippy::too_many_arguments)]
fn install_host_bindings<'js>(
    ctx: &Ctx<'js>,
    session_id: String,
    eval_state: Rc<RefCell<EvalContextState>>,
    bindings: BindingHost,
    tokio_handle: TokioHandle,
    interrupt: Arc<InterruptControl>,
    in_flight_async: Arc<AtomicUsize>,
    idle_notify: Arc<Notify>,
) -> Result<()> {
    let globals = ctx.globals();

    match bindings {
        BindingHost::Parent(host) => process::install(
            ctx,
            host,
            eval_state.clone(),
            in_flight_async.clone(),
            idle_notify.clone(),
        )
        .map_err(|e| AutomationError::ComputerUse(format!("bind sandbox bridge: {e}")))?,
        BindingHost::Local(services) => install_local_bindings(
            ctx,
            session_id,
            eval_state.clone(),
            services,
            tokio_handle.clone(),
            interrupt.clone(),
            in_flight_async.clone(),
            idle_notify.clone(),
        )?,
    }
    // __bifrost_sleep(ms) - synchronous (backward compatible)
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

    // __bifrost_sleep_async(ms) -> Promise<Option<String>>
    {
        let st = eval_state.clone();
        let handle = tokio_handle.clone();
        let intr = interrupt.clone();
        let in_flight = in_flight_async.clone();
        let idle = idle_notify.clone();
        let func = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, ms: f64| -> js::Result<Promise<'js>> {
                if let Some(err_json) = check_interrupt_host_error(&intr) {
                    return Promise::wrap_future(&ctx, async move { Some(err_json) });
                }
                let requested = if ms.is_finite() && ms > 0.0 {
                    (ms as u64).min(MAX_TIMEOUT_MS)
                } else {
                    0
                };
                if requested == 0 {
                    return Promise::wrap_future(&ctx, async move { Some("null".to_string()) });
                }
                let (deadline_ms, eval_cancel) = {
                    let s = st.borrow();
                    (s.deadline_epoch_ms, s.eval_cancel.clone())
                };
                let guard = InFlightGuard::enter(&in_flight, &idle);
                let intr = intr.clone();
                let (tx, rx) = oneshot::channel::<Option<String>>();

                handle.spawn(async move {
                    let out = tokio::select! {
                        biased;
                        _ = eval_cancel.notified() => None,
                        _ = wait_for_abort(&intr) => {
                            Some(host_err_json("aborted", "automation aborted during sleep"))
                        }
                        _ = wait_for_deadline(deadline_ms, &intr) => {
                            Some(host_err_json("timeout", "repl execution timed out during sleep"))
                        }
                        _ = tokio::time::sleep(Duration::from_millis(requested)) => {
                            Some("null".to_string())
                        }
                    };
                    let _ = tx.send(out);
                });

                Promise::wrap_future(&ctx, async move {
                    let _guard = guard;
                    rx.await.ok().flatten()
                })
            },
        )
        .map_err(|e| AutomationError::ComputerUse(format!("bind __bifrost_sleep_async: {e}")))?;
        globals
            .set("__bifrost_sleep_async", func)
            .map_err(|e| AutomationError::ComputerUse(format!("set __bifrost_sleep_async: {e}")))?;
    }

    // __bifrost_log(level, msg)
    {
        let st = eval_state.clone();
        let func = Function::new(ctx.clone(), move |level: String, msg: String| {
            let mut state = st.borrow_mut();
            if state.logs.len() >= MAX_LOGS_PER_EVAL {
                state.dropped_logs = state.dropped_logs.saturating_add(1);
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
            if b64.trim().is_empty() {
                return false;
            }
            if state.images.len() >= MAX_IMAGES_PER_EVAL {
                state.dropped_images = state.dropped_images.saturating_add(1);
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

#[allow(clippy::too_many_arguments)]
fn install_local_bindings<'js>(
    ctx: &Ctx<'js>,
    session_id: String,
    eval_state: Rc<RefCell<EvalContextState>>,
    services: Arc<ReplHostServices>,
    tokio_handle: TokioHandle,
    interrupt: Arc<InterruptControl>,
    in_flight_async: Arc<AtomicUsize>,
    idle_notify: Arc<Notify>,
) -> Result<()> {
    let globals = ctx.globals();
    // __bifrost_computer(op, argsJson) - synchronous (backward compatible)
    {
        let st = eval_state.clone();
        let svc = services.clone();
        let intr = interrupt.clone();
        let sid = session_id.clone();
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
                            &format!("invalid computer args JSON: {e}"),
                        );
                    }
                };
                inject_repl_session_id(&mut args, &sid);
                let scope = st.borrow().computer_scope;
                let cfg = svc.reload_config();
                match svc.computer.execute_command(&op, &args, scope, &cfg) {
                    Ok(val) => serde_json::to_string(&val).unwrap_or_else(|_| "null".to_string()),
                    Err(err) => automation_err_to_host_json_for("computer", &op, &err),
                }
            },
        )
        .map_err(|e| AutomationError::ComputerUse(format!("bind __bifrost_computer: {e}")))?;
        globals
            .set("__bifrost_computer", func)
            .map_err(|e| AutomationError::ComputerUse(format!("set __bifrost_computer: {e}")))?;
    }

    // __bifrost_computer_async(op, argsJson) -> Promise<Option<String>>
    {
        let st = eval_state.clone();
        let svc = services.clone();
        let handle = tokio_handle.clone();
        let intr = interrupt.clone();
        let in_flight = in_flight_async.clone();
        let idle = idle_notify.clone();
        let sid = session_id.clone();
        let func = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, op: String, args_json: String| -> js::Result<Promise<'js>> {
                if let Some(err_json) = check_interrupt_host_error(&intr) {
                    return Promise::wrap_future(&ctx, async move { Some(err_json) });
                }
                let mut args: Value = match serde_json::from_str(&args_json) {
                    Ok(v) => v,
                    Err(e) => {
                        let msg = host_err_json(
                            "invalid_argument",
                            &format!("invalid computer args JSON: {e}"),
                        );
                        return Promise::wrap_future(&ctx, async move { Some(msg) });
                    }
                };
                inject_repl_session_id(&mut args, &sid);
                let (scope, deadline_ms, eval_cancel) = {
                    let s = st.borrow();
                    (s.computer_scope, s.deadline_epoch_ms, s.eval_cancel.clone())
                };
                let guard = InFlightGuard::enter(&in_flight, &idle);
                let svc = svc.clone();
                let intr = intr.clone();
                let (tx, rx) = oneshot::channel::<Option<String>>();

                handle.spawn(async move {
                    let cfg = svc.reload_config();
                    let remaining_ms = deadline_ms.saturating_sub(now_epoch_ms()).max(50);
                    let op_name = op.clone();
                    let mut blocking = tokio::task::spawn_blocking(move || {
                        svc.computer.execute_command(&op, &args, scope, &cfg)
                    });
                    let out = tokio::select! {
                        biased;
                        _ = eval_cancel.notified() => None,
                        _ = wait_for_abort(&intr) => {
                            Some(host_err_json("aborted", "automation aborted"))
                        }
                        res = &mut blocking => match res {
                            Ok(Ok(val)) => Some(serde_json::to_string(&val).unwrap_or_else(|_| "null".to_string())),
                            Ok(Err(err)) => Some(automation_err_to_host_json_for("computer", &op_name, &err)),
                            Err(join_err) => Some(host_err_json("execution_error", &format!("computer task failed: {join_err}"))),
                        },
                        _ = tokio::time::sleep(Duration::from_millis(remaining_ms)) => {
                            intr.timed_out.store(true, Ordering::SeqCst);
                            Some(host_err_json("timeout", "repl computer call timed out"))
                        }
                    };
                    let _ = tx.send(out);
                });

                Promise::wrap_future(&ctx, async move {
                    let _guard = guard;
                    rx.await.ok().flatten()
                })
            },
        )
        .map_err(|e| AutomationError::ComputerUse(format!("bind __bifrost_computer_async: {e}")))?;
        globals.set("__bifrost_computer_async", func).map_err(|e| {
            AutomationError::ComputerUse(format!("set __bifrost_computer_async: {e}"))
        })?;
    }

    // __bifrost_browser(op, argsJson) - synchronous (backward compatible)
    {
        let st = eval_state.clone();
        let svc = services.clone();
        let handle = tokio_handle.clone();
        let intr = interrupt.clone();
        let repl_sid = session_id.clone();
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
                inject_default_endpoint(&mut args, default_ep.as_deref());
                if let Some(obj) = args.as_object_mut() {
                    obj.entry("_session_id".to_string())
                        .or_insert_with(|| json!(repl_sid));
                }
                let cfg = svc.reload_config();
                let remaining_ms = deadline_ms.saturating_sub(now_epoch_ms()).max(50);

                // Dispatch on the shared Tokio runtime via std::sync::mpsc so calling
                // synchronous `browser.*` from inside the REPL's local Tokio thread never
                // invokes nested `Handle::block_on`.
                let (tx, rx) = std::sync::mpsc::sync_channel::<Result<Value>>(1);
                let svc_spawn = svc.clone();
                let intr_spawn = intr.clone();
                let op_for_err = op.clone();
                handle.spawn(async move {
                    let res = match tokio::time::timeout(
                        Duration::from_millis(remaining_ms),
                        svc_spawn.browser.execute_command(
                            &op,
                            &args,
                            scope,
                            &cfg,
                            &svc_spawn.data_dir,
                            svc_spawn.proxy_port,
                        ),
                    )
                    .await
                    {
                        Ok(r) => r,
                        Err(_) => {
                            intr_spawn.timed_out.store(true, Ordering::SeqCst);
                            Err(AutomationError::ComputerUse(
                                "repl browser call timed out".to_string(),
                            ))
                        }
                    };
                    let _ = tx.send(res);
                });

                let res = rx.recv().unwrap_or_else(|_| {
                    Err(AutomationError::ComputerUse(
                        "repl browser worker channel closed".to_string(),
                    ))
                });
                match res {
                    Ok(val) => serde_json::to_string(&val).unwrap_or_else(|_| "null".to_string()),
                    Err(err) => automation_err_to_host_json_for("browser", &op_for_err, &err),
                }
            },
        )
        .map_err(|e| AutomationError::ComputerUse(format!("bind __bifrost_browser: {e}")))?;
        globals
            .set("__bifrost_browser", func)
            .map_err(|e| AutomationError::ComputerUse(format!("set __bifrost_browser: {e}")))?;
    }

    // __bifrost_browser_async(op, argsJson) -> Promise<Option<String>>
    {
        let st = eval_state.clone();
        let svc = services.clone();
        let handle = tokio_handle.clone();
        let intr = interrupt.clone();
        let in_flight = in_flight_async.clone();
        let idle = idle_notify.clone();
        let repl_sid = session_id.clone();
        let func = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, op: String, args_json: String| -> js::Result<Promise<'js>> {
                if let Some(err_json) = check_interrupt_host_error(&intr) {
                    return Promise::wrap_future(&ctx, async move { Some(err_json) });
                }
                let mut args: Value = match serde_json::from_str(&args_json) {
                    Ok(v) => v,
                    Err(e) => {
                        let msg = host_err_json(
                            "invalid_argument",
                            &format!("invalid browser args JSON: {e}"),
                        );
                        return Promise::wrap_future(&ctx, async move { Some(msg) });
                    }
                };
                let (scope, default_ep, deadline_ms, eval_cancel) = {
                    let s = st.borrow();
                    (
                        s.browser_scope,
                        s.default_endpoint.clone(),
                        s.deadline_epoch_ms,
                        s.eval_cancel.clone(),
                    )
                };
                inject_default_endpoint(&mut args, default_ep.as_deref());
                if let Some(obj) = args.as_object_mut() {
                    obj.entry("_session_id".to_string())
                        .or_insert_with(|| json!(repl_sid));
                }
                let guard = InFlightGuard::enter(&in_flight, &idle);
                let svc = svc.clone();
                let intr = intr.clone();
                let (tx, rx) = oneshot::channel::<Option<String>>();

                handle.spawn(async move {
                    let cfg = svc.reload_config();
                    let remaining_ms = deadline_ms.saturating_sub(now_epoch_ms()).max(50);
                    let exec_fut = svc.browser.execute_command(
                        &op,
                        &args,
                        scope,
                        &cfg,
                        &svc.data_dir,
                        svc.proxy_port,
                    );
                    let out = tokio::select! {
                        biased;
                        _ = eval_cancel.notified() => None,
                        _ = wait_for_abort(&intr) => {
                            Some(host_err_json("aborted", "automation aborted"))
                        }
                        res = exec_fut => match res {
                            Ok(val) => Some(serde_json::to_string(&val).unwrap_or_else(|_| "null".to_string())),
                            Err(err) => Some(automation_err_to_host_json_for("browser", &op, &err)),
                        },
                        _ = tokio::time::sleep(Duration::from_millis(remaining_ms)) => {
                            intr.timed_out.store(true, Ordering::SeqCst);
                            Some(host_err_json("timeout", "repl browser call timed out"))
                        }
                    };
                    let _ = tx.send(out);
                });

                Promise::wrap_future(&ctx, async move {
                    let _guard = guard;
                    rx.await.ok().flatten()
                })
            },
        )
        .map_err(|e| AutomationError::ComputerUse(format!("bind __bifrost_browser_async: {e}")))?;
        globals.set("__bifrost_browser_async", func).map_err(|e| {
            AutomationError::ComputerUse(format!("set __bifrost_browser_async: {e}"))
        })?;
    }

    // __bifrost_proxy_api(surface, op, argsJson) - synchronous bridge to local Bifrost Admin API
    {
        let st = eval_state.clone();
        let svc = services.clone();
        let handle = tokio_handle.clone();
        let intr = interrupt.clone();
        let func = Function::new(
            ctx.clone(),
            move |surface: String, op: String, args_json: String| -> String {
                if let Some(err_json) = check_interrupt_host_error(&intr) {
                    return err_json;
                }
                let args: Value = match serde_json::from_str(&args_json) {
                    Ok(v) => v,
                    Err(e) => {
                        return host_err_json(
                            "invalid_argument",
                            &format!("invalid {surface}.{op} args JSON: {e}"),
                        );
                    }
                };
                let (browser_scope, deadline_ms) = {
                    let s = st.borrow();
                    (s.browser_scope, s.deadline_epoch_ms)
                };
                if surface == "devtools" && op == "eval" && !browser_scope.allows_control() {
                    return host_err_json(
                        "policy_denied",
                        "devtools.eval requires browser_use=control scope",
                    );
                }
                if !browser_scope.allows_observe() {
                    return host_err_json(
                        "policy_denied",
                        &format!("{surface}.{op} requires at least browser_use=observe scope"),
                    );
                }
                let remaining = Duration::from_millis(deadline_ms.saturating_sub(now_epoch_ms()));
                if remaining.is_zero() {
                    intr.timed_out.store(true, Ordering::SeqCst);
                    return host_err_json("timeout", "repl proxy API call timed out");
                }
                let data_dir = svc.data_dir.clone();
                let surface_c = surface.clone();
                let op_c = op.clone();
                let (tx, rx) = std::sync::mpsc::channel();
                handle.spawn(async move {
                    let res = match tokio::time::timeout(
                        remaining,
                        proxy_bridge::execute_proxy_api(&surface_c, &op_c, &args, &data_dir),
                    )
                    .await
                    {
                        Ok(r) => r,
                        Err(_) => Err(AutomationError::BrowserCdp(
                            "repl proxy API call timed out".to_string(),
                        )),
                    };
                    let _ = tx.send(res);
                });
                let res = rx.recv().unwrap_or_else(|_| {
                    Err(AutomationError::BrowserCdp(
                        "repl proxy worker channel closed".to_string(),
                    ))
                });
                match res {
                    Ok(val) => serde_json::to_string(&val).unwrap_or_else(|_| "null".to_string()),
                    Err(err) => automation_err_to_host_json_for(&surface, &op, &err),
                }
            },
        )
        .map_err(|e| AutomationError::ComputerUse(format!("bind __bifrost_proxy_api: {e}")))?;
        globals
            .set("__bifrost_proxy_api", func)
            .map_err(|e| AutomationError::ComputerUse(format!("set __bifrost_proxy_api: {e}")))?;
    }

    // __bifrost_proxy_api_async(surface, op, argsJson) -> Promise<Option<String>>
    {
        let st = eval_state.clone();
        let svc = services.clone();
        let handle = tokio_handle.clone();
        let intr = interrupt.clone();
        let in_flight = in_flight_async.clone();
        let idle = idle_notify.clone();
        let func = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  surface: String,
                  op: String,
                  args_json: String|
                  -> js::Result<Promise<'js>> {
                if let Some(err_json) = check_interrupt_host_error(&intr) {
                    return Promise::wrap_future(&ctx, async move { Some(err_json) });
                }
                let args: Value = match serde_json::from_str(&args_json) {
                    Ok(v) => v,
                    Err(e) => {
                        let msg = host_err_json(
                            "invalid_argument",
                            &format!("invalid {surface}.{op} args JSON: {e}"),
                        );
                        return Promise::wrap_future(&ctx, async move { Some(msg) });
                    }
                };
                let (browser_scope, deadline_ms) = {
                    let s = st.borrow();
                    (s.browser_scope, s.deadline_epoch_ms)
                };
                if surface == "devtools" && op == "eval" && !browser_scope.allows_control() {
                    let msg = host_err_json(
                        "policy_denied",
                        "devtools.eval requires browser_use=control scope",
                    );
                    return Promise::wrap_future(&ctx, async move { Some(msg) });
                }
                if !browser_scope.allows_observe() {
                    let msg = host_err_json(
                        "policy_denied",
                        &format!("{surface}.{op} requires at least browser_use=observe scope"),
                    );
                    return Promise::wrap_future(&ctx, async move { Some(msg) });
                }
                let remaining = Duration::from_millis(deadline_ms.saturating_sub(now_epoch_ms()));
                if remaining.is_zero() {
                    intr.timed_out.store(true, Ordering::SeqCst);
                    let msg = host_err_json("timeout", "repl proxy API call timed out");
                    return Promise::wrap_future(&ctx, async move { Some(msg) });
                }
                let data_dir = svc.data_dir.clone();
                let in_flight_c = in_flight.clone();
                let idle_c = idle.clone();
                in_flight_c.fetch_add(1, Ordering::SeqCst);
                let (tx, rx) = oneshot::channel();
                handle.spawn(async move {
                    let res = match tokio::time::timeout(
                        remaining,
                        proxy_bridge::execute_proxy_api(&surface, &op, &args, &data_dir),
                    )
                    .await
                    {
                        Ok(r) => r,
                        Err(_) => Err(AutomationError::BrowserCdp(
                            "repl proxy API call timed out".to_string(),
                        )),
                    };
                    let out = match res {
                        Ok(val) => {
                            serde_json::to_string(&val).unwrap_or_else(|_| "null".to_string())
                        }
                        Err(err) => automation_err_to_host_json_for(&surface, &op, &err),
                    };
                    let _ = tx.send(out);
                    if in_flight_c.fetch_sub(1, Ordering::SeqCst) == 1 {
                        idle_c.notify_waiters();
                    }
                });
                Promise::wrap_future(&ctx, async move { rx.await.ok() })
            },
        )
        .map_err(|e| {
            AutomationError::ComputerUse(format!("bind __bifrost_proxy_api_async: {e}"))
        })?;
        globals
            .set("__bifrost_proxy_api_async", func)
            .map_err(|e| {
                AutomationError::ComputerUse(format!("set __bifrost_proxy_api_async: {e}"))
            })?;
    }

    Ok(())
}

struct JsEvalFailure {
    kind: Option<String>,
    error_code: Option<String>,
    hint: Option<String>,
    details: Option<Value>,
    stack: Option<String>,
    message: String,
    is_syntax_error: bool,
}

impl JsEvalFailure {
    fn plain(message: impl Into<String>) -> Self {
        Self {
            kind: None,
            error_code: None,
            hint: None,
            details: None,
            stack: None,
            message: message.into(),
            is_syntax_error: false,
        }
    }

    fn aborted() -> Self {
        Self {
            kind: Some("aborted".to_string()),
            ..Self::plain("automation aborted")
        }
    }

    fn timed_out() -> Self {
        Self {
            kind: Some("timeout".to_string()),
            ..Self::plain("repl execution timed out")
        }
    }
}

fn attach_repl_diag_details(
    base: Option<Value>,
    stack: Option<&str>,
    logs: &[String],
    images_count: usize,
    duration_ms: u64,
) -> Option<Value> {
    let mut map = match base {
        Some(Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    };
    if let Some(st) = stack.map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("stack".to_string(), json!(st));
    }
    if !logs.is_empty() {
        const MAX_FAILURE_LOGS: usize = 10;
        let skip = logs.len().saturating_sub(MAX_FAILURE_LOGS);
        let tail: Vec<String> = logs[skip..]
            .iter()
            .map(|l| truncate_chars(l, 200))
            .collect();
        map.insert("logs".to_string(), json!(tail));
        if skip > 0 {
            map.insert("logs_omitted".to_string(), json!(skip));
        }
    }
    if images_count > 0 {
        map.insert("images_emitted".to_string(), json!(images_count));
    }
    map.insert("duration_ms".to_string(), json!(duration_ms));
    Some(Value::Object(map))
}

async fn execute_eval_in_context(
    worker: &ReplWorkerRuntime,
    abort_switch: &AbortSwitch,
    req: &ReplEvalRequest,
) -> Result<ReplEvalOutcome> {
    abort_switch.check()?;

    let started = Instant::now();
    let deadline_ms = now_epoch_ms().saturating_add(req.timeout_ms);
    let eval_cancel = Arc::new(EvalCancellation::new());

    {
        let mut st = worker.eval_state.borrow_mut();
        st.computer_scope = req.computer_scope;
        st.browser_scope = req.browser_scope;
        st.default_endpoint = req.default_endpoint.clone();
        st.logs.clear();
        st.dropped_logs = 0;
        st.images.clear();
        st.dropped_images = 0;
        st.deadline_epoch_ms = deadline_ms;
        st.eval_cancel = eval_cancel.clone();
    }

    worker.interrupt.arm(deadline_ms);

    let code = req.code.clone();
    let in_flight = worker.in_flight_async.clone();
    let idle_notify = worker.idle_notify.clone();
    let interrupt = worker.interrupt.clone();
    let cancel_for_eval = eval_cancel.clone();

    let raw_res = worker
        .context
        .async_with(async move |ctx| {
            eval_user_code(
                &ctx,
                &code,
                &in_flight,
                &idle_notify,
                &interrupt,
                &cancel_for_eval,
                deadline_ms,
            )
            .await
        })
        .await;

    // Cancel any leftover async host calls (e.g. losing branches of Promise.race or
    // timed-out awaits) and drain settled wrapper futures cleanly before the next turn.
    eval_cancel.cancel();
    worker.interrupt.disarm();
    let _ = tokio::time::timeout(
        Duration::from_millis(IDLE_DRAIN_TIMEOUT_MS),
        worker.context.runtime().idle(),
    )
    .await;

    let eval_res: JsEvalResult<Value> = match raw_res {
        Ok(res) => res,
        Err(job_err) => {
            let failure = worker
                .context
                .with(|ctx| job_error_to_failure(&ctx, job_err))
                .await;
            Err(Box::new(failure))
        }
    };

    let (logs, dropped_logs, mut images, dropped_images) = {
        let mut st = worker.eval_state.borrow_mut();
        st.deadline_epoch_ms = 0;
        (
            std::mem::take(&mut st.logs),
            st.dropped_logs,
            std::mem::take(&mut st.images),
            st.dropped_images,
        )
    };
    let duration_ms = started.elapsed().as_millis() as u64;

    if worker.interrupt.aborted.load(Ordering::SeqCst) || abort_switch.is_aborted() {
        let reason = abort_switch
            .status()
            .reason
            .unwrap_or_else(|| "stopped by local user".to_string());
        if logs.is_empty() && images.is_empty() {
            return Err(AutomationError::Aborted(reason));
        }
        return Err(AutomationError::coded(
            "ABORTED",
            "aborted",
            reason,
            "Reset the emergency kill-switch via `computer abort --reset` before retrying.",
            false,
            attach_repl_diag_details(None, None, &logs, images.len(), duration_ms),
        ));
    }

    if worker.interrupt.timed_out.load(Ordering::SeqCst) {
        return Err(AutomationError::coded(
            "REPL_TIMEOUT",
            "timeout",
            format!("repl execution timed out after {}ms", req.timeout_ms),
            "Reduce loop/wait work or pass a larger `timeout_ms` (up to 120000).",
            true,
            attach_repl_diag_details(None, None, &logs, images.len(), duration_ms),
        ));
    }

    match eval_res {
        Ok(mut value) => {
            lift_screenshot_from_value(&mut value, &mut images);
            Ok(ReplEvalOutcome {
                value,
                logs,
                dropped_logs,
                images,
                dropped_images,
                duration_ms,
            })
        }
        Err(failure) => {
            warn!(kind = ?failure.kind, error = %failure.message, "REPL eval failed");
            Err(map_js_failure_to_automation_error(
                *failure,
                &logs,
                images.len(),
                duration_ms,
            ))
        }
    }
}

type JsEvalResult<T> = std::result::Result<T, Box<JsEvalFailure>>;

async fn eval_user_code<'js>(
    ctx: &Ctx<'js>,
    code: &str,
    in_flight_async: &Arc<AtomicUsize>,
    idle_notify: &Arc<Notify>,
    interrupt: &Arc<InterruptControl>,
    eval_cancel: &Arc<EvalCancellation>,
    deadline_ms: u64,
) -> JsEvalResult<Value> {
    let prepared = rewrite_top_level_lexical_declarations(code);
    if code_has_top_level_await(&prepared) {
        let final_val = eval_top_level_await(
            ctx,
            &prepared,
            in_flight_async,
            idle_notify,
            interrupt,
            eval_cancel,
            deadline_ms,
        )
        .await
        .map_err(|f| Box::new(annotate_redeclaration_hint(*f)))?;
        return js_value_to_json(ctx, final_val);
    }
    let mut sync_opts = EvalOptions::default();
    sync_opts.strict = false;

    let first_attempt: std::result::Result<JsValue<'js>, QjsError> =
        ctx.eval_with_options(prepared.as_str(), sync_opts);

    let final_val = match first_attempt {
        Ok(val) => {
            resolve_maybe_promise(
                ctx,
                val,
                in_flight_async,
                idle_notify,
                interrupt,
                eval_cancel,
                deadline_ms,
            )
            .await?
        }
        Err(QjsError::Exception) => {
            let failure = extract_js_exception(ctx).unwrap_or(JsEvalFailure {
                kind: None,
                error_code: None,
                hint: None,
                details: None,
                stack: None,
                message: "JavaScript exception".to_string(),
                is_syntax_error: false,
            });
            if failure.is_syntax_error && code_contains_await(&prepared) {
                eval_top_level_await(
                    ctx,
                    &prepared,
                    in_flight_async,
                    idle_notify,
                    interrupt,
                    eval_cancel,
                    deadline_ms,
                )
                .await
                .map_err(|f| Box::new(annotate_redeclaration_hint(*f)))?
            } else {
                return Err(Box::new(annotate_redeclaration_hint(failure)));
            }
        }
        Err(e) => {
            return Err(Box::new(JsEvalFailure {
                kind: None,
                error_code: None,
                hint: None,
                details: None,
                stack: None,
                message: e.to_string(),
                is_syntax_error: false,
            }));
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
        let hint = "persistent REPL sessions retain bindings across turns; reuse the existing binding, wrap temporary declarations in `{ ... }`, or pass `reset: true` to clear the session.";
        failure.message.push_str(&format!(" (Hint: {hint})"));
        failure.hint = Some(hint.to_string());
    }
    failure
}

async fn eval_top_level_await<'js>(
    ctx: &Ctx<'js>,
    code: &str,
    in_flight_async: &Arc<AtomicUsize>,
    idle_notify: &Arc<Notify>,
    interrupt: &Arc<InterruptControl>,
    eval_cancel: &Arc<EvalCancellation>,
    deadline_ms: u64,
) -> JsEvalResult<JsValue<'js>> {
    let mut async_opts = EvalOptions::default();
    async_opts.strict = false;
    async_opts.promise = true;

    let promise: Promise<'js> = ctx
        .eval_with_options(code, async_opts)
        .map_err(|e| Box::new(qjs_err_to_failure(ctx, e)))?;

    let resolved = await_promise(
        ctx,
        promise,
        in_flight_async,
        idle_notify,
        interrupt,
        eval_cancel,
        deadline_ms,
    )
    .await?;

    // QuickJS JS_EVAL_FLAG_ASYNC resolves global scripts to `{ value: <completion> }`.
    let unwrapped = resolved
        .as_object()
        .filter(|obj| obj.contains_key("value").unwrap_or(false))
        .and_then(|obj| obj.get::<_, JsValue<'js>>("value").ok())
        .unwrap_or(resolved);

    resolve_maybe_promise(
        ctx,
        unwrapped,
        in_flight_async,
        idle_notify,
        interrupt,
        eval_cancel,
        deadline_ms,
    )
    .await
}

fn drain_js_jobs<'js>(ctx: &Ctx<'js>) -> JsEvalResult<()> {
    ctx.drain_jobs()
        .map_err(|job_err| Box::new(job_error_to_failure(ctx, job_err)))
}

async fn resolve_maybe_promise<'js>(
    ctx: &Ctx<'js>,
    val: JsValue<'js>,
    in_flight_async: &Arc<AtomicUsize>,
    idle_notify: &Arc<Notify>,
    interrupt: &Arc<InterruptControl>,
    eval_cancel: &Arc<EvalCancellation>,
    deadline_ms: u64,
) -> JsEvalResult<JsValue<'js>> {
    if let Some(promise) = val.as_promise().cloned() {
        return await_promise(
            ctx,
            promise,
            in_flight_async,
            idle_notify,
            interrupt,
            eval_cancel,
            deadline_ms,
        )
        .await;
    }

    drain_js_jobs(ctx)?;
    Ok(val)
}

async fn await_promise<'js>(
    ctx: &Ctx<'js>,
    promise: Promise<'js>,
    in_flight_async: &Arc<AtomicUsize>,
    idle_notify: &Arc<Notify>,
    interrupt: &Arc<InterruptControl>,
    eval_cancel: &Arc<EvalCancellation>,
    deadline_ms: u64,
) -> JsEvalResult<JsValue<'js>> {
    drain_js_jobs(ctx)?;
    if let Some(res) = promise.result::<JsValue<'js>>() {
        return res.map_err(|e| Box::new(qjs_err_to_failure(ctx, e)));
    }

    let mut promise_fut = promise.clone().into_future::<JsValue<'js>>();

    loop {
        if interrupt.abort_switch.is_aborted() {
            interrupt.aborted.store(true, Ordering::SeqCst);
            eval_cancel.cancel();
            return Err(Box::new(JsEvalFailure::aborted()));
        }
        if deadline_ms > 0 && now_epoch_ms() >= deadline_ms {
            interrupt.timed_out.store(true, Ordering::SeqCst);
            eval_cancel.cancel();
            return Err(Box::new(JsEvalFailure::timed_out()));
        }

        // If no host async ops are in flight, yield twice to let QuickJS flush any
        // newly-ready spawner futures and microtasks. If the promise is still pending
        // with zero in-flight host ops, fail fast rather than hanging until timeout.
        if in_flight_async.load(Ordering::SeqCst) == 0 {
            for _ in 0..4 {
                tokio::select! {
                    biased;
                    res = &mut promise_fut => {
                        return res.map_err(|e| Box::new(qjs_err_to_failure(ctx, e)));
                    }
                    _ = tokio::task::yield_now() => {}
                }
                drain_js_jobs(ctx)?;
                if in_flight_async.load(Ordering::SeqCst) > 0 {
                    break;
                }
            }
            if in_flight_async.load(Ordering::SeqCst) == 0 {
                return Err(Box::new(qjs_err_to_failure(ctx, QjsError::WouldBlock)));
            }
        }

        let notified = idle_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if in_flight_async.load(Ordering::SeqCst) == 0 {
            continue;
        }

        tokio::select! {
            biased;
            res = &mut promise_fut => {
                return res.map_err(|e| Box::new(qjs_err_to_failure(ctx, e)));
            }
            _ = wait_for_abort(interrupt) => {
                eval_cancel.cancel();
                return Err(Box::new(JsEvalFailure::aborted()));
            }
            _ = wait_for_deadline(deadline_ms, interrupt) => {
                eval_cancel.cancel();
                return Err(Box::new(JsEvalFailure::timed_out()));
            }
            _ = notified => {
                // In-flight async ops hit 0; loop to drain microtasks or detect stuck promise.
            }
        }
    }
}

fn job_error_to_failure(ctx: &Ctx<'_>, job_err: JobError) -> JsEvalFailure {
    let fallback = job_err.to_string();
    job_err
        .into_value(ctx)
        .map(|val| js_value_to_failure(ctx, val))
        .unwrap_or_else(|_| JsEvalFailure::plain(fallback))
}

fn qjs_err_to_failure(ctx: &Ctx<'_>, err: QjsError) -> JsEvalFailure {
    match err {
        QjsError::Exception => extract_js_exception(ctx).unwrap_or(JsEvalFailure {
            kind: None,
            error_code: None,
            hint: None,
            details: None,
            stack: None,
            message: "JavaScript exception".to_string(),
            is_syntax_error: false,
        }),
        QjsError::WouldBlock => JsEvalFailure {
            kind: None,
            error_code: Some("REPL_RUNTIME_ERROR".to_string()),
            hint: Some("Ensure async promises resolve before returning.".to_string()),
            details: None,
            stack: None,
            message: "promise remained pending without settling".to_string(),
            is_syntax_error: false,
        },
        other => JsEvalFailure {
            kind: None,
            error_code: None,
            hint: None,
            details: None,
            stack: None,
            message: other.to_string(),
            is_syntax_error: false,
        },
    }
}

fn filter_repl_stack(raw_stack: &str) -> Option<String> {
    let lines: Vec<&str> = raw_stack
        .lines()
        .map(str::trim)
        .filter(|l| {
            !l.is_empty()
                && !l.contains("unwrapHost")
                && !l.contains("computerCall")
                && !l.contains("browserCall")
        })
        .take(5)
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn extract_js_exception(ctx: &Ctx<'_>) -> Option<JsEvalFailure> {
    let exc = ctx.catch();
    if exc.is_undefined() || exc.is_null() {
        return None;
    }
    Some(js_value_to_failure(ctx, exc))
}

fn js_value_to_failure<'js>(ctx: &Ctx<'js>, exc: JsValue<'js>) -> JsEvalFailure {
    if let Some(obj) = exc.as_object() {
        let name = obj.get::<_, String>("name").ok().unwrap_or_default();
        let msg = obj.get::<_, String>("message").ok().unwrap_or_default();
        let code = obj.get::<_, String>("code").ok().filter(|s| !s.is_empty());
        let error_code = obj
            .get::<_, String>("error_code")
            .ok()
            .filter(|s| !s.is_empty());
        let hint = obj.get::<_, String>("hint").ok().filter(|s| !s.is_empty());
        let details = obj
            .get::<_, JsValue<'_>>("details")
            .ok()
            .filter(|v| !v.is_undefined() && !v.is_null())
            .and_then(|v| ctx.json_stringify(v).ok().flatten())
            .and_then(|s| s.to_string().ok())
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
        let stack = obj
            .get::<_, String>("stack")
            .ok()
            .and_then(|s| filter_repl_stack(&s));
        let is_syntax_error = name == "SyntaxError";
        let message = if !name.is_empty() && !msg.is_empty() {
            format!("{name}: {msg}")
        } else if !msg.is_empty() {
            msg
        } else if let Ok(Some(json_str)) = ctx.json_stringify(exc.clone()) {
            json_str
                .to_string()
                .unwrap_or_else(|_| "JavaScript exception".to_string())
        } else {
            "JavaScript exception".to_string()
        };
        return JsEvalFailure {
            kind: code,
            error_code,
            hint,
            details,
            stack,
            message,
            is_syntax_error,
        };
    }
    let message = exc
        .into_string()
        .and_then(|s| s.to_string().ok())
        .unwrap_or_else(|| "JavaScript exception".to_string());
    JsEvalFailure {
        kind: None,
        error_code: None,
        hint: None,
        details: None,
        stack: None,
        message,
        is_syntax_error: false,
    }
}

fn js_value_to_json<'js>(ctx: &Ctx<'js>, val: JsValue<'js>) -> JsEvalResult<Value> {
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
            .map_err(|e| Box::new(qjs_err_to_failure(ctx, e)));
    }
    match ctx.json_stringify(val.clone()) {
        Ok(Some(json_str)) => {
            let raw = json_str
                .to_string()
                .map_err(|e| Box::new(qjs_err_to_failure(ctx, e)))?;
            serde_json::from_str(&raw).map_err(|e| {
                Box::new(JsEvalFailure {
                    kind: None,
                    error_code: Some("JSON_ERROR".to_string()),
                    hint: Some("Return JSON-serializable values from the REPL script.".to_string()),
                    details: None,
                    stack: None,
                    message: format!("serialize repl result failed: {e}"),
                    is_syntax_error: false,
                })
            })
        }
        Ok(None) => Ok(Value::Null),
        Err(_) => {
            // Circular object or BigInt: fall back to JS String(val) rather than Rust Debug.
            let _ = ctx.catch();
            let js_str = ctx
                .globals()
                .get::<_, Function<'js>>("String")
                .and_then(|f| f.call::<_, String>((val,)))
                .unwrap_or_else(|_| "[Unserializable JS value]".to_string());
            Ok(Value::String(js_str))
        }
    }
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

pub(crate) fn repl_method_signature_hint(surface: &str, op: &str) -> Option<&'static str> {
    match (surface, op) {
        ("computer", "state") => Some("Expected: computer.state({ app?, pid?, window_id?, query?, interactive_only?, max_depth?, max_nodes?, disable_diff?, include_snapshot?, include_screenshot?, include_document_text? })"),
        ("computer", "screenshot") => Some("Expected: computer.screenshot({ app?, window_id?, display_index?, all_displays?, format?: 'jpeg'|'png', max_width?, region?: {x,y,width,height}|'x,y,w,h' })"),
        ("computer", "click") => Some("Expected: computer.click({ element_index?, snapshot_id?, x?, y?, target?, coordinate_space?: 'logical'|'image', button?: 'left'|'right'|'middle', click_count?, modifiers?, prefer_ax?, app? })"),
        ("computer", "scroll") => Some("Expected: computer.scroll({ direction?: 'up'|'down'|'left'|'right', amount?, unit?: 'line'|'pixel'|'page', pages?, element_index?, x?, y?, coordinate_space?: 'logical'|'image', app? })"),
        ("computer", "drag") => Some("Expected: computer.drag({ from_x, from_y, to_x, to_y } or { from: {x,y}, to: {x,y}, coordinate_space?: 'logical'|'image', steps?, duration_ms? })"),
        ("computer", "set_value") => Some("Expected: computer.setValue({ element_index, value, snapshot_id?, app? })"),
        ("computer", "press_key") => Some("Expected: computer.pressKey(key, { action?: 'press'|'down'|'up', duration_ms?, app? })"),
        ("browser", "state") => Some("Expected: browser.state({ tab_id?, query?, interactive_only?, max_depth?, max_nodes?, disable_diff?, include_snapshot?, include_screenshot? })"),
        ("browser", "screenshot") => Some("Expected: browser.screenshot({ tab_id?, full_page?, max_width?, region?: {x,y,width,height}|'x,y,w,h' })"),
        ("browser", "click") => Some("Expected: browser.click({ element_index?, selector?, x?, y?, target?, snapshot_id?, coordinate_space?: 'viewport'|'document'|'image', screenshot_id?, button?, click_count?, force?, tab_id? })"),
        ("browser", "hover") => Some("Expected: browser.hover({ element_index?, selector?, x?, y?, target?, snapshot_id?, coordinate_space?: 'viewport'|'document'|'image', screenshot_id?, force?, tab_id? })"),
        ("browser", "drag") => Some("Expected: browser.drag({ from: {index|selector|x,y}, to: {index|selector|x,y}, coordinate_space?: 'viewport'|'document'|'image', screenshot_id?, steps?, duration_ms?, tab_id? })"),
        ("browser", "scroll") => Some("Expected: browser.scroll({ direction?: 'up'|'down'|'left'|'right', amount?, element_index?, selector?, x?, y?, coordinate_space?: 'viewport'|'document'|'image', screenshot_id?, tab_id? })"),
        ("browser", "storage") => Some("Expected: browser.storage({ kind: 'local'|'session', action: 'get'|'set'|'remove'|'clear', key?, value?, tab_id? })"),
        ("browser", "cookies") => Some("Expected: browser.cookies({ action: 'get'|'set'|'clear', url?, domain?, name?, value?, all?, tab_id? })"),
        ("browser", "select_option") => Some("Expected: browser.selectOption({ element_index?|selector?, value|label|index|values|labels|indices, additive?, force?, tab_id? })"),
        ("browser", "handle_dialog") => Some("Expected: browser.handleDialog({ accept?: true|false, prompt_text?, tab_id? })"),
        _ => None,
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn automation_err_to_host_json(err: &AutomationError) -> String {
    automation_err_to_host_json_for("", "", err)
}

fn automation_err_to_host_json_for(surface: &str, op: &str, err: &AutomationError) -> String {
    let structured = err.to_structured();
    let kind = match err {
        AutomationError::PolicyDenied(_) => "policy_denied",
        AutomationError::PermissionDenied(_) => structured.kind.as_str(),
        AutomationError::Aborted(_) => "aborted",
        AutomationError::InvalidArgument(_) => "invalid_argument",
        AutomationError::BrowserCdp(_) => "browser_cdp",
        AutomationError::Unsupported(_) => "unsupported",
        AutomationError::NotFound(_) => structured.kind.as_str(),
        AutomationError::Structured(_) => structured.kind.as_str(),
        AutomationError::ComputerUse(_) | AutomationError::Io(_) | AutomationError::Json(_) => {
            "execution_error"
        }
    };
    let hint = if matches!(err, AutomationError::InvalidArgument(_)) {
        match (
            structured.hint.as_deref(),
            repl_method_signature_hint(surface, op),
        ) {
            (Some(h), Some(sig)) => Some(format!("{h} {sig}")),
            (None, Some(sig)) => Some(sig.to_string()),
            (Some(h), None) => Some(h.to_string()),
            (None, None) => None,
        }
    } else {
        structured.hint
    };
    json!({
        "__bifrost_err": structured.message,
        "__bifrost_err_kind": kind,
        "__bifrost_err_code": structured.error_code,
        "__bifrost_err_hint": hint,
        "__bifrost_err_retryable": structured.retryable,
        "__bifrost_err_details": structured.details,
    })
    .to_string()
}

fn map_js_failure_to_automation_error(
    failure: JsEvalFailure,
    logs: &[String],
    images_count: usize,
    duration_ms: u64,
) -> AutomationError {
    let details = attach_repl_diag_details(
        failure.details,
        failure.stack.as_deref(),
        logs,
        images_count,
        duration_ms,
    );
    if let Some(code) = failure.error_code {
        let kind = failure
            .kind
            .unwrap_or_else(|| "execution_error".to_string());
        let hint = failure.hint.unwrap_or_else(|| {
            "Inspect `details.logs` / `details.stack` or wrap host calls in `try/catch`."
                .to_string()
        });
        return AutomationError::coded(code, kind, failure.message, hint, false, details);
    }
    if failure.is_syntax_error {
        let hint = failure.hint.unwrap_or_else(|| {
            if failure
                .message
                .to_ascii_lowercase()
                .contains("return not in a function")
            {
                "Top-level `return` is invalid in QuickJS REPL; return a value via the final expression (for example `({ ok: true });`) or wrap in an IIFE."
                    .to_string()
            } else {
                "Fix the JavaScript syntax error and retry.".to_string()
            }
        });
        return AutomationError::coded(
            "REPL_SYNTAX_ERROR",
            "invalid_argument",
            failure.message,
            hint,
            false,
            details,
        );
    }
    match failure.kind.as_deref() {
        Some("policy_denied") => AutomationError::PolicyDenied(failure.message),
        Some("permission_denied") => AutomationError::PermissionDenied(failure.message),
        Some("aborted") => AutomationError::Aborted(failure.message),
        Some("invalid_argument") => AutomationError::InvalidArgument(failure.message),
        Some("browser_cdp") => AutomationError::BrowserCdp(failure.message),
        Some("unsupported") => AutomationError::Unsupported(failure.message),
        Some("not_found") => AutomationError::NotFound(failure.message),
        _ => {
            let default_hint = if failure.message.contains("TypeError: not a function") {
                "TypeError: not a function. Note that `browser.tabs()` returns `{ endpoint, tabs: [...] }` (use `.tabs`), `browser.state()` returns `{ ax_text, snapshot: { elements } }`, and `browser.openTab(url)` opens a tab. Inspect `details.stack` and `details.logs`."
            } else {
                "Inspect `details.stack` and `details.logs` to fix the script error."
            };
            AutomationError::coded(
                "REPL_RUNTIME_ERROR",
                "repl_runtime",
                failure.message,
                failure.hint.unwrap_or_else(|| default_hint.to_string()),
                false,
                details,
            )
        }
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
