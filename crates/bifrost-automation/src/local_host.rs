use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, Notify};
use tracing::{debug, info, warn};

use crate::config::{AutomationError, Result};
use crate::error::StructuredAutomationError;
use crate::policy::AutomationScope;
use crate::AutomationManager;

pub const LOCAL_AUTOMATION_HOST_SUBCOMMAND: &str = "__automation-host";
pub const LOCAL_HOST_PROTOCOL_VERSION: u32 = 1;
pub const LOCAL_AUTOMATION_HOST_IDLE_TTL: Duration = Duration::from_secs(15 * 60);
pub const LOCAL_AUTOMATION_HOST_IDLE_SECS_ENV: &str = "BIFROST_LOCAL_AUTOMATION_HOST_IDLE_SECS";
pub const LOCAL_AUTOMATION_IN_PROCESS_ENV: &str = "BIFROST_LOCAL_AUTOMATION_IN_PROCESS";

const PING_TIMEOUT: Duration = Duration::from_secs(2);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const SPAWN_READY_TIMEOUT: Duration = Duration::from_secs(5);
const STALE_LOCK_AGE: Duration = Duration::from_secs(10);
const MIN_REQUEST_TIMEOUT_MS: u64 = 30_000;
const MAX_REQUEST_TIMEOUT_MS: u64 = 180_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalAutomationHostEndpoint {
    pub protocol_version: u32,
    pub port: u16,
    pub token: String,
    pub pid: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalHostRequest {
    pub token: String,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op: Option<String>,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalHostResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_detail: Option<StructuredAutomationError>,
}

impl LocalHostResponse {
    pub fn ok(result: Value) -> Self {
        Self {
            ok: true,
            result: Some(result),
            error_kind: None,
            error: None,
            error_detail: None,
        }
    }

    pub fn err(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            result: None,
            error_kind: None,
            error: Some(message.into()),
            error_detail: None,
        }
    }

    pub fn from_automation_error(err: &AutomationError) -> Self {
        let structured = err.to_structured();
        let (kind, msg) = match err {
            AutomationError::PermissionDenied(m) => ("permission_denied", m.clone()),
            AutomationError::PolicyDenied(m) => ("policy_denied", m.clone()),
            AutomationError::Aborted(m) => ("aborted", m.clone()),
            AutomationError::Unsupported(m) => ("unsupported", m.clone()),
            AutomationError::InvalidArgument(m) => ("invalid_argument", m.clone()),
            AutomationError::BrowserCdp(m) => ("browser_cdp", m.clone()),
            AutomationError::ComputerUse(m) => ("computer_use", m.clone()),
            AutomationError::NotFound(m) => ("not_found", m.clone()),
            AutomationError::Io(e) => ("io", e.to_string()),
            AutomationError::Json(e) => ("json", e.to_string()),
            AutomationError::Structured(_) => ("structured", structured.message.clone()),
        };
        Self {
            ok: false,
            result: None,
            error_kind: Some(kind.to_string()),
            error: Some(msg),
            error_detail: Some(structured),
        }
    }

    fn into_automation_error(self, fallback_method: &str) -> AutomationError {
        if self.error_kind.as_deref() == Some("structured") {
            if let Some(detail) = self.error_detail {
                return AutomationError::from_structured(detail);
            }
        }
        if let Some(detail) = self.error_detail {
            if detail.details.is_some()
                || matches!(
                    detail.error_code.as_str(),
                    "REPL_RUNTIME_ERROR"
                        | "REPL_SYNTAX_ERROR"
                        | "REPL_TIMEOUT"
                        | "WAIT_TIMEOUT"
                        | "RESPONSE_TIMEOUT"
                        | "ELEMENT_OCCLUDED"
                        | "STALE_ELEMENT_REF"
                        | "AX_ACTION_FAILED"
                        | "AX_ACTION_UNSUPPORTED"
                        | "AX_ATTRIBUTE_UNSUPPORTED"
                        | "COOKIE_REJECTED"
                )
            {
                return AutomationError::from_structured(detail);
            }
        }
        let msg = self
            .error
            .unwrap_or_else(|| format!("local automation host '{fallback_method}' failed"));
        match self.error_kind.as_deref() {
            Some("permission_denied") => AutomationError::PermissionDenied(msg),
            Some("policy_denied") => AutomationError::PolicyDenied(msg),
            Some("aborted") => AutomationError::Aborted(msg),
            Some("unsupported") => AutomationError::Unsupported(msg),
            Some("invalid_argument") => AutomationError::InvalidArgument(msg),
            Some("browser_cdp") => AutomationError::BrowserCdp(msg),
            Some("computer_use") => AutomationError::ComputerUse(msg),
            Some("not_found") => AutomationError::NotFound(msg),
            Some("json") => AutomationError::InvalidArgument(format!("json error: {msg}")),
            _ => AutomationError::Io(std::io::Error::other(msg)),
        }
    }
}

pub fn local_automation_host_endpoint_path(data_dir: &Path) -> PathBuf {
    data_dir.join("run").join("local-automation-host.json")
}

pub fn local_automation_host_lock_path(data_dir: &Path) -> PathBuf {
    data_dir.join("run").join("local-automation-host.lock")
}

pub fn configured_idle_ttl(override_secs: Option<u64>) -> Duration {
    if let Some(secs) = override_secs {
        return Duration::from_secs(secs.max(1));
    }
    if let Ok(raw) = std::env::var(LOCAL_AUTOMATION_HOST_IDLE_SECS_ENV) {
        if let Ok(secs) = raw.trim().parse::<u64>() {
            if secs > 0 {
                return Duration::from_secs(secs);
            }
        }
    }
    LOCAL_AUTOMATION_HOST_IDLE_TTL
}

pub fn in_process_override_enabled() -> bool {
    std::env::var(LOCAL_AUTOMATION_IN_PROCESS_ENV)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

pub fn read_local_host_endpoint(data_dir: &Path) -> Option<LocalAutomationHostEndpoint> {
    let raw = fs::read_to_string(local_automation_host_endpoint_path(data_dir)).ok()?;
    let endpoint: LocalAutomationHostEndpoint = serde_json::from_str(&raw).ok()?;
    (endpoint.protocol_version == LOCAL_HOST_PROTOCOL_VERSION
        && endpoint.port > 0
        && !endpoint.token.trim().is_empty())
    .then_some(endpoint)
}

fn write_local_host_endpoint(
    data_dir: &Path,
    endpoint: &LocalAutomationHostEndpoint,
) -> Result<PathBuf> {
    let path = local_automation_host_endpoint_path(data_dir);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_file_name(format!(
        ".local-automation-host.{}.{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let raw = serde_json::to_string_pretty(endpoint)?;
    fs::write(&tmp, raw)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    if let Err(err) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(AutomationError::Io(err));
    }
    Ok(path)
}

fn remove_local_host_endpoint_if_owned(data_dir: &Path, token: &str) {
    let path = local_automation_host_endpoint_path(data_dir);
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(current) = serde_json::from_str::<LocalAutomationHostEndpoint>(&raw) {
            if current.token == token {
                let _ = fs::remove_file(&path);
            }
        }
    }
}

struct SpawnLockGuard {
    path: PathBuf,
}

impl Drop for SpawnLockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

async fn acquire_spawn_lock(data_dir: &Path, timeout: Duration) -> Result<SpawnLockGuard> {
    let lock_path = local_automation_host_lock_path(data_dir);
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let deadline = Instant::now() + timeout;
    loop {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(mut file) => {
                let _ = writeln!(file, "{}", std::process::id());
                return Ok(SpawnLockGuard { path: lock_path });
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                if let Ok(meta) = fs::metadata(&lock_path) {
                    if let Ok(modified) = meta.modified() {
                        if SystemTime::now()
                            .duration_since(modified)
                            .unwrap_or(Duration::ZERO)
                            >= STALE_LOCK_AGE
                        {
                            let _ = fs::remove_file(&lock_path);
                            continue;
                        }
                    }
                }
                if Instant::now() >= deadline {
                    return Err(AutomationError::Io(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "timed out waiting for local automation host startup lock",
                    )));
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(err) => return Err(AutomationError::Io(err)),
        }
    }
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn compute_client_timeout(method: &str, op: Option<&str>, params: &Value) -> Duration {
    if matches!(method, "ping" | "shutdown") {
        return PING_TIMEOUT;
    }
    if op == Some("batch") {
        return Duration::from_millis(MAX_REQUEST_TIMEOUT_MS);
    }
    let req_ms = params
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .map(|ms| ms.saturating_add(15_000))
        .unwrap_or(MIN_REQUEST_TIMEOUT_MS);
    Duration::from_millis(req_ms.clamp(MIN_REQUEST_TIMEOUT_MS, MAX_REQUEST_TIMEOUT_MS))
}

struct InFlightGuard {
    active: Arc<AtomicUsize>,
    last_activity_ms: Arc<AtomicU64>,
}

impl InFlightGuard {
    fn enter(active: Arc<AtomicUsize>, last_activity_ms: Arc<AtomicU64>) -> Self {
        active.fetch_add(1, Ordering::SeqCst);
        last_activity_ms.store(now_epoch_ms(), Ordering::SeqCst);
        Self {
            active,
            last_activity_ms,
        }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.last_activity_ms
            .store(now_epoch_ms(), Ordering::SeqCst);
        self.active.fetch_sub(1, Ordering::SeqCst);
    }
}

pub struct RunningLocalHost {
    pub endpoint: LocalAutomationHostEndpoint,
    shutdown: Arc<Notify>,
    join_handle: tokio::task::JoinHandle<()>,
}

impl RunningLocalHost {
    pub async fn shutdown(self) {
        self.shutdown.notify_waiters();
        let _ = self.join_handle.await;
    }
}

/// Starts a loopback-only local automation host bound to `127.0.0.1:0` that keeps a live
/// `AutomationManager` (QuickJS REPL VMs, browser AX snapshots/claimed tabs/pooled CDP sessions,
/// and computer AX snapshots/handles/screenshot frames) persistent across CLI invocations.
pub async fn start_local_automation_host(
    manager: Arc<AutomationManager>,
    idle_ttl: Duration,
) -> Result<RunningLocalHost> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let token = uuid::Uuid::new_v4().to_string();
    let endpoint = LocalAutomationHostEndpoint {
        protocol_version: LOCAL_HOST_PROTOCOL_VERSION,
        port,
        token: token.clone(),
        pid: std::process::id(),
    };
    let data_dir = manager.data_dir().to_path_buf();
    write_local_host_endpoint(&data_dir, &endpoint)?;
    info!(
        port,
        pid = endpoint.pid,
        idle_ttl_secs = idle_ttl.as_secs(),
        data_dir = %data_dir.display(),
        "started local automation host"
    );

    let shutdown = Arc::new(Notify::new());
    let shutdown_task = shutdown.clone();
    let active_requests = Arc::new(AtomicUsize::new(0));
    let last_activity_ms = Arc::new(AtomicU64::new(now_epoch_ms()));
    let (ready_tx, _ready_rx) = oneshot::channel::<()>();

    let join_handle = tokio::spawn(async move {
        let _ = ready_tx.send(());
        let tick = (idle_ttl / 2)
            .min(Duration::from_secs(5))
            .max(Duration::from_millis(50));
        let mut interval = tokio::time::interval(tick);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                _ = shutdown_task.notified() => {
                    debug!("local automation host received shutdown signal");
                    break;
                }
                _ = interval.tick() => {
                    if active_requests.load(Ordering::SeqCst) == 0 {
                        let last = last_activity_ms.load(Ordering::SeqCst);
                        let elapsed_ms = now_epoch_ms().saturating_sub(last);
                        if Duration::from_millis(elapsed_ms) >= idle_ttl {
                            info!(idle_ms = elapsed_ms, "local automation host idle TTL reached; shutting down");
                            break;
                        }
                    }
                }
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, _)) => {
                            let mgr = manager.clone();
                            let expected_token = token.clone();
                            let active = active_requests.clone();
                            let last_act = last_activity_ms.clone();
                            let notify_shutdown = shutdown_task.clone();
                            tokio::spawn(async move {
                                handle_connection(
                                    stream,
                                    mgr,
                                    &expected_token,
                                    active,
                                    last_act,
                                    notify_shutdown,
                                )
                                .await;
                            });
                        }
                        Err(err) => {
                            warn!(error = %err, "local automation host accept error");
                            tokio::time::sleep(Duration::from_millis(25)).await;
                        }
                    }
                }
            }
        }

        remove_local_host_endpoint_if_owned(&data_dir, &token);
        info!("local automation host stopped");
    });

    Ok(RunningLocalHost {
        endpoint,
        shutdown,
        join_handle,
    })
}

/// Runs the local automation host in the current process until idle timeout or shutdown RPC.
pub async fn run_local_automation_host(data_dir: PathBuf, idle_ttl: Duration) -> Result<()> {
    let manager = Arc::new(AutomationManager::new(data_dir, None));
    let running = start_local_automation_host(manager, idle_ttl).await?;
    let _ = running.join_handle.await;
    Ok(())
}

async fn handle_connection(
    stream: TcpStream,
    manager: Arc<AutomationManager>,
    expected_token: &str,
    active_requests: Arc<AtomicUsize>,
    last_activity_ms: Arc<AtomicU64>,
    shutdown: Arc<Notify>,
) {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    let read_res = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line)).await;
    let Ok(Ok(n)) = read_res else {
        return;
    };
    if n == 0 || line.trim().is_empty() {
        return;
    }

    let req: LocalHostRequest = match serde_json::from_str(line.trim()) {
        Ok(r) => r,
        Err(e) => {
            let _ = write_response(
                &mut write_half,
                &LocalHostResponse::err(format!("invalid request JSON: {e}")),
            )
            .await;
            return;
        }
    };

    if req.token != expected_token {
        let _ = write_response(&mut write_half, &LocalHostResponse::err("unauthorized")).await;
        return;
    }

    let _guard = InFlightGuard::enter(active_requests, last_activity_ms);
    let mut trigger_shutdown = false;

    let response = match req.method.as_str() {
        "ping" => LocalHostResponse::ok(json!({
            "pong": true,
            "pid": std::process::id(),
            "protocol_version": LOCAL_HOST_PROTOCOL_VERSION,
            "has_persistent_state": manager.has_persistent_state(),
        })),
        "shutdown" => {
            trigger_shutdown = true;
            LocalHostResponse::ok(json!({ "shutting_down": true }))
        }
        "repl_docs" => {
            let topic = req.params.get("topic").and_then(Value::as_str);
            LocalHostResponse::ok(manager.repl_docs(
                topic,
                AutomationScope::Control,
                AutomationScope::Control,
            ))
        }
        "repl" => {
            let is_close = req
                .params
                .get("close")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            match manager
                .execute_repl(
                    &req.params,
                    AutomationScope::Control,
                    AutomationScope::Control,
                )
                .await
            {
                Ok(val) => {
                    if is_close && !manager.has_persistent_state() {
                        trigger_shutdown = true;
                    }
                    LocalHostResponse::ok(val)
                }
                Err(e) => LocalHostResponse::from_automation_error(&e),
            }
        }
        "browser" => {
            let op = req.op.as_deref().unwrap_or_default();
            match manager
                .execute_browser(op, &req.params, AutomationScope::Control)
                .await
            {
                Ok(val) => LocalHostResponse::ok(val),
                Err(e) => LocalHostResponse::from_automation_error(&e),
            }
        }
        "computer" => {
            let op = req.op.unwrap_or_default();
            let params = req.params;
            let mgr = manager.clone();
            match tokio::task::spawn_blocking(move || {
                mgr.execute_computer(&op, &params, AutomationScope::Control)
            })
            .await
            {
                Ok(Ok(val)) => LocalHostResponse::ok(val),
                Ok(Err(e)) => LocalHostResponse::from_automation_error(&e),
                Err(e) => LocalHostResponse::err(format!("computer task failed: {e}")),
            }
        }
        other => LocalHostResponse::err(format!("unknown local automation host method '{other}'")),
    };

    let _ = write_response(&mut write_half, &response).await;
    drop(_guard);

    if trigger_shutdown {
        shutdown.notify_waiters();
    }
}

async fn write_response(
    write_half: &mut tokio::net::tcp::OwnedWriteHalf,
    response: &LocalHostResponse,
) -> std::io::Result<()> {
    let mut encoded = serde_json::to_string(response)
        .unwrap_or_else(|_| r#"{"ok":false,"error":"serialize error"}"#.to_string());
    encoded.push('\n');
    write_half.write_all(encoded.as_bytes()).await?;
    write_half.flush().await
}

#[derive(Clone, Debug)]
pub struct LocalAutomationHostClient {
    endpoint: LocalAutomationHostEndpoint,
}

impl LocalAutomationHostClient {
    pub fn from_endpoint(endpoint: LocalAutomationHostEndpoint) -> Self {
        Self { endpoint }
    }

    pub fn endpoint(&self) -> &LocalAutomationHostEndpoint {
        &self.endpoint
    }

    pub async fn connect_live(data_dir: &Path) -> Option<Self> {
        let endpoint = read_local_host_endpoint(data_dir)?;
        let client = Self::from_endpoint(endpoint);
        if client.ping().await {
            Some(client)
        } else {
            None
        }
    }

    /// Connects to an existing live local automation host in `data_dir`, or acquires a startup
    /// lock, invokes `spawn_host`, and waits until the new host is ready to serve requests.
    pub async fn connect_or_spawn<F>(data_dir: &Path, spawn_host: F) -> Result<Self>
    where
        F: FnOnce(&Path) -> Result<()>,
    {
        Self::connect_or_spawn_with_timeout(data_dir, SPAWN_READY_TIMEOUT, spawn_host).await
    }

    pub(crate) async fn connect_or_spawn_with_timeout<F>(
        data_dir: &Path,
        ready_timeout: Duration,
        spawn_host: F,
    ) -> Result<Self>
    where
        F: FnOnce(&Path) -> Result<()>,
    {
        if let Some(client) = Self::connect_live(data_dir).await {
            return Ok(client);
        }

        let _lock = acquire_spawn_lock(data_dir, ready_timeout).await?;
        if let Some(client) = Self::connect_live(data_dir).await {
            return Ok(client);
        }

        let _ = fs::remove_file(local_automation_host_endpoint_path(data_dir));
        spawn_host(data_dir)?;

        let deadline = Instant::now() + ready_timeout;
        while Instant::now() < deadline {
            if let Some(client) = Self::connect_live(data_dir).await {
                return Ok(client);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        Err(AutomationError::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "local automation host did not become ready in time",
        )))
    }

    pub async fn ping(&self) -> bool {
        self.call("ping", None, json!({})).await.is_ok()
    }

    pub async fn shutdown(&self) -> Result<Value> {
        self.call("shutdown", None, json!({})).await
    }

    pub async fn execute_repl(&self, params: &Value) -> Result<Value> {
        self.call("repl", None, params.clone()).await
    }

    pub async fn execute_browser(&self, op: &str, params: &Value) -> Result<Value> {
        self.call("browser", Some(op), params.clone()).await
    }

    pub async fn execute_computer(&self, op: &str, params: &Value) -> Result<Value> {
        self.call("computer", Some(op), params.clone()).await
    }

    pub async fn call(&self, method: &str, op: Option<&str>, params: Value) -> Result<Value> {
        let addr = format!("127.0.0.1:{}", self.endpoint.port);
        let timeout = compute_client_timeout(method, op, &params);
        let stream = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(&addr))
            .await
            .map_err(|_| {
                AutomationError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("local automation host connect timeout ({addr})"),
                ))
            })?
            .map_err(|e| {
                AutomationError::Io(std::io::Error::new(
                    e.kind(),
                    format!("local automation host unreachable ({addr}): {e}"),
                ))
            })?;

        let (read_half, mut write_half) = stream.into_split();
        let req = LocalHostRequest {
            token: self.endpoint.token.clone(),
            method: method.to_string(),
            op: op.map(str::to_string),
            params,
        };
        let mut line = serde_json::to_string(&req)?;
        line.push('\n');
        write_half.write_all(line.as_bytes()).await?;
        write_half.flush().await?;

        let mut reader = BufReader::new(read_half);
        let mut resp_line = String::new();
        tokio::time::timeout(timeout, reader.read_line(&mut resp_line))
            .await
            .map_err(|_| {
                AutomationError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!(
                        "local automation host '{method}' timed out after {}ms",
                        timeout.as_millis()
                    ),
                ))
            })??;

        if resp_line.trim().is_empty() {
            return Err(AutomationError::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "local automation host closed without response",
            )));
        }

        let parsed: LocalHostResponse = serde_json::from_str(resp_line.trim())?;
        if parsed.ok {
            Ok(parsed.result.unwrap_or(Value::Null))
        } else {
            Err(parsed.into_automation_error(method))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ax::{AxElement, AxRect, AxSnapshot};
    use crate::computer::{
        AppSummary, AxQueryOptions, ComputerBackend, MouseButton, ScreenshotOutput,
        ScrollDirection, WindowSummary,
    };
    use crate::keymap::KeyChord;
    use parking_lot::Mutex;
    use tempfile::tempdir;

    struct DummyComputerBackend {
        clicks: Mutex<Vec<String>>,
    }

    impl DummyComputerBackend {
        fn new() -> Self {
            Self {
                clicks: Mutex::new(Vec::new()),
            }
        }
    }

    impl ComputerBackend for DummyComputerBackend {
        fn list_apps(&self) -> Result<Vec<AppSummary>> {
            Ok(vec![])
        }
        fn list_windows(&self) -> Result<Vec<WindowSummary>> {
            Ok(vec![])
        }
        fn activate_app(&self, _app: &str) -> Result<()> {
            Ok(())
        }
        fn get_ax_tree(
            &self,
            app: Option<&str>,
            _pid: Option<u32>,
            _opts: AxQueryOptions,
        ) -> Result<AxSnapshot> {
            Ok(AxSnapshot {
                app: app.map(str::to_string),
                title: Some("Demo".to_string()),
                url: None,
                focused_element: Some(1),
                elements: vec![AxElement {
                    index: 1,
                    depth: 0,
                    role: "AXButton".to_string(),
                    subrole: None,
                    name: Some("OK".to_string()),
                    value: None,
                    placeholder: None,
                    description: None,
                    focused: true,
                    disabled: false,
                    selected: false,
                    expanded: None,
                    selected_text: None,
                    actions: vec!["AXPress".to_string()],
                    bounds: Some(AxRect {
                        x: 10.0,
                        y: 20.0,
                        width: 80.0,
                        height: 30.0,
                    }),
                    backend_id: None,
                    frame_id: None,
                }],
                ..Default::default()
            })
        }
        fn screenshot(
            &self,
            _window_id: Option<u64>,
            _max_width: u32,
            _blocked_window_ids: &[u64],
        ) -> Result<ScreenshotOutput> {
            Ok(ScreenshotOutput {
                mime_type: "image/jpeg".to_string(),
                data_base64: "AAAA".to_string(),
                width: Some(100),
                height: Some(100),
                ..Default::default()
            })
        }
        fn ax_press(&self, element_index: usize) -> Result<bool> {
            self.clicks.lock().push(format!("ax_press:{element_index}"));
            Ok(true)
        }
        fn click(&self, x: f64, y: f64, _button: MouseButton, _click_count: u32) -> Result<()> {
            self.clicks.lock().push(format!("click:{x},{y}"));
            Ok(())
        }
        fn type_text(&self, _text: &str) -> Result<()> {
            Ok(())
        }
        fn press_key(&self, _chord: &KeyChord) -> Result<()> {
            Ok(())
        }
        fn scroll(
            &self,
            _x: Option<f64>,
            _y: Option<f64>,
            _direction: ScrollDirection,
            _amount: i32,
        ) -> Result<()> {
            Ok(())
        }
        fn drag(&self, _fx: f64, _fy: f64, _tx: f64, _ty: f64) -> Result<()> {
            Ok(())
        }
        fn paste(&self, _text: &str) -> Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn local_host_persists_repl_computer_and_browser_state_and_closes_cleanly() {
        let dir = tempdir().unwrap();
        let backend = Arc::new(DummyComputerBackend::new());
        let mgr = Arc::new(AutomationManager::with_computer_backend(
            dir.path().to_path_buf(),
            None,
            backend.clone(),
        ));
        let host = start_local_automation_host(mgr, Duration::from_secs(30))
            .await
            .expect("start local host");

        let client = LocalAutomationHostClient::connect_live(dir.path())
            .await
            .expect("connect live host");
        assert_eq!(client.endpoint().port, host.endpoint.port);

        // Unauthorized token is rejected.
        let bad_client = LocalAutomationHostClient::from_endpoint(LocalAutomationHostEndpoint {
            token: "wrong-token".to_string(),
            ..host.endpoint.clone()
        });
        assert!(bad_client.call("ping", None, json!({})).await.is_err());

        // 1. REPL session persists globalThis & increments eval_count across separate client calls.
        let r1 = client
            .execute_repl(
                &json!({ "session_id": "s1", "code": "globalThis.counter = 41; counter" }),
            )
            .await
            .unwrap();
        assert_eq!(r1["value"], 41);
        assert_eq!(r1["eval_count"], 1);

        let r2 = client
            .execute_repl(&json!({ "session_id": "s1", "code": "globalThis.counter + 1" }))
            .await
            .unwrap();
        assert_eq!(r2["value"], 42);
        assert_eq!(r2["eval_count"], 2);

        // 2. Computer AX state persists across separate client calls so click --element-index works!
        let st = client
            .execute_computer("state", &json!({ "app": "Demo" }))
            .await
            .unwrap();
        assert_eq!(st["element_count"], 1);
        let clk = client
            .execute_computer("click", &json!({ "element_index": 1, "settle": false }))
            .await
            .unwrap();
        assert_eq!(clk["clicked"]["method"], "ax_press");
        assert_eq!(backend.clicks.lock().as_slice(), &["ax_press:1"]);

        // 3. Browser claim-tab & release-tab persist across separate client calls (with tab existence check)!
        let cdp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cdp_port = cdp_listener.local_addr().unwrap().port();
        let cdp_task = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            for _ in 0..4 {
                let Ok((mut sock, _)) = cdp_listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let body = r#"[{"id":"tab-42","type":"page","title":"T42","url":"https://example.com","webSocketDebuggerUrl":"ws://127.0.0.1:1/devtools/page/tab-42"}]"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        let mock_ep = format!("http://127.0.0.1:{cdp_port}");
        let claimed = client
            .execute_browser(
                "claim_tab",
                &json!({ "tab_id": "tab-42", "endpoint": mock_ep }),
            )
            .await
            .unwrap();
        assert_eq!(claimed["claimed"], true);
        let released = client
            .execute_browser("release_tab", &json!({ "tab_id": "tab-42" }))
            .await
            .unwrap();
        assert_eq!(released["was_claimed"], true);
        cdp_task.abort();

        // 4. repl_docs, error responses across all domains, invalid JSON / EOF frames, & unknown method.
        let docs = client
            .call("repl_docs", None, json!({ "topic": "browser" }))
            .await
            .unwrap();
        assert_eq!(docs["topic"], "browser");
        assert!(client
            .call("unknown_method", None, json!({}))
            .await
            .is_err());
        assert!(client.execute_repl(&json!({})).await.is_err());
        assert!(client
            .execute_browser("unknown_browser_op", &json!({}))
            .await
            .is_err());
        assert!(client
            .execute_computer("unknown_computer_op", &json!({}))
            .await
            .is_err());

        {
            let mut bad_json_stream =
                TcpStream::connect(format!("127.0.0.1:{}", host.endpoint.port))
                    .await
                    .unwrap();
            bad_json_stream.write_all(b"{not-json\n").await.unwrap();
            let mut resp = String::new();
            let mut rdr = BufReader::new(bad_json_stream);
            rdr.read_line(&mut resp).await.unwrap();
            assert!(resp.contains("invalid request JSON"));
        }
        {
            let eof_stream = TcpStream::connect(format!("127.0.0.1:{}", host.endpoint.port))
                .await
                .unwrap();
            drop(eof_stream);
        }

        // 5. Closing REPL session while computer AX state still exists keeps host alive until shutdown.
        let closed = client
            .execute_repl(&json!({ "session_id": "s1", "close": true }))
            .await
            .unwrap();
        assert_eq!(closed["closed"], true);
        assert_eq!(closed["session_id"], "s1");
        assert!(client.ping().await);

        let shut = client.shutdown().await.unwrap();
        assert_eq!(shut["shutting_down"], true);
        let _ = host.join_handle.await;
        assert!(!local_automation_host_endpoint_path(dir.path()).exists());
    }

    #[tokio::test]
    async fn local_host_auto_shuts_down_on_last_repl_close_and_idle_ttl() {
        // 1. Pure REPL session --close shuts down host immediately when no other state exists.
        let dir1 = tempdir().unwrap();
        let mgr1 = Arc::new(AutomationManager::new(dir1.path().to_path_buf(), None));
        let host1 = start_local_automation_host(mgr1, Duration::from_secs(60))
            .await
            .unwrap();
        let client1 = LocalAutomationHostClient::connect_live(dir1.path())
            .await
            .unwrap();
        let r1 = client1
            .execute_repl(&json!({ "session_id": "solo", "code": "1 + 1" }))
            .await
            .unwrap();
        assert_eq!(r1["value"], 2);
        let c1 = client1
            .execute_repl(&json!({ "session_id": "solo", "close": true }))
            .await
            .unwrap();
        assert_eq!(c1["closed"], true);
        assert_eq!(c1["session_id"], "solo");
        tokio::time::timeout(Duration::from_secs(2), host1.join_handle)
            .await
            .expect("host should exit promptly after closing last REPL session")
            .unwrap();
        assert!(!local_automation_host_endpoint_path(dir1.path()).exists());

        // 2. run_local_automation_host exits cleanly after idle TTL and cleans up endpoint file.
        let dir2 = tempdir().unwrap();
        tokio::time::timeout(
            Duration::from_secs(2),
            run_local_automation_host(dir2.path().to_path_buf(), Duration::from_millis(100)),
        )
        .await
        .expect("run_local_automation_host should exit after idle TTL")
        .unwrap();
        assert!(!local_automation_host_endpoint_path(dir2.path()).exists());
    }

    #[tokio::test]
    async fn local_host_handles_lock_contention_unreachable_eof_and_spawn_errors() {
        let lock_dir = tempdir().unwrap();
        let guard = acquire_spawn_lock(lock_dir.path(), Duration::from_millis(200))
            .await
            .expect("first lock succeeds");
        assert!(
            acquire_spawn_lock(lock_dir.path(), Duration::from_millis(80))
                .await
                .is_err()
        );
        drop(guard);
        let reacquired = acquire_spawn_lock(lock_dir.path(), Duration::from_millis(200))
            .await
            .expect("lock succeeds after drop");
        drop(reacquired);

        let eof_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let eof_port = eof_listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            if let Ok((stream, _)) = eof_listener.accept().await {
                drop(stream);
            }
        });
        let eof_client = LocalAutomationHostClient::from_endpoint(LocalAutomationHostEndpoint {
            protocol_version: LOCAL_HOST_PROTOCOL_VERSION,
            port: eof_port,
            token: "tok".to_string(),
            pid: 1,
        });
        assert!(eof_client.call("ping", None, json!({})).await.is_err());

        let dead_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_port = dead_listener.local_addr().unwrap().port();
        drop(dead_listener);
        let dead_client = LocalAutomationHostClient::from_endpoint(LocalAutomationHostEndpoint {
            protocol_version: LOCAL_HOST_PROTOCOL_VERSION,
            port: dead_port,
            token: "tok".to_string(),
            pid: 1,
        });
        assert!(!dead_client.ping().await);

        let fail_dir = tempdir().unwrap();
        let err = LocalAutomationHostClient::connect_or_spawn(fail_dir.path(), |_| {
            Err(AutomationError::Io(std::io::Error::other("spawn boom")))
        })
        .await
        .unwrap_err();
        assert!(err.to_string().contains("spawn boom"));

        // connect_or_spawn_with_timeout times out cleanly when spawned host never writes endpoint,
        // and fast-paths when a host is already live (both before and inside lock).
        let timeout_dir = tempdir().unwrap();
        let timeout_err = LocalAutomationHostClient::connect_or_spawn_with_timeout(
            timeout_dir.path(),
            Duration::from_millis(80),
            |_| Ok(()),
        )
        .await
        .unwrap_err();
        assert!(timeout_err.to_string().contains("did not become ready"));

        // connect_live returns None when endpoint points to a dead port.
        let dead_ep_dir = tempdir().unwrap();
        write_local_host_endpoint(
            dead_ep_dir.path(),
            &LocalAutomationHostEndpoint {
                protocol_version: LOCAL_HOST_PROTOCOL_VERSION,
                port: dead_port,
                token: "dead".to_string(),
                pid: 1,
            },
        )
        .unwrap();
        assert!(LocalAutomationHostClient::connect_live(dead_ep_dir.path())
            .await
            .is_none());

        // Fast path on already-running host does not invoke spawn callback.
        let live_dir = tempdir().unwrap();
        let live_mgr = Arc::new(AutomationManager::new(live_dir.path().to_path_buf(), None));
        let live_host = start_local_automation_host(live_mgr, Duration::from_secs(30))
            .await
            .unwrap();
        let reused = LocalAutomationHostClient::connect_or_spawn(live_dir.path(), |_| {
            panic!("should not spawn when host is already live")
        })
        .await
        .unwrap();
        assert_eq!(reused.endpoint().port, live_host.endpoint.port);
        live_host.shutdown().await;

        // Read timeout on unresponsive server surfaces TimedOut cleanly.
        let silent_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let silent_port = silent_listener.local_addr().unwrap().port();
        let silent_srv = tokio::spawn(async move {
            if let Ok((_stream, _)) = silent_listener.accept().await {
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
        let silent_client = LocalAutomationHostClient::from_endpoint(LocalAutomationHostEndpoint {
            protocol_version: LOCAL_HOST_PROTOCOL_VERSION,
            port: silent_port,
            token: "tok".to_string(),
            pid: 1,
        });
        let read_to = silent_client
            .call("ping", None, json!({}))
            .await
            .unwrap_err();
        assert!(read_to.to_string().contains("timed out"));
        silent_srv.abort();

        let prev_idle = std::env::var_os(LOCAL_AUTOMATION_HOST_IDLE_SECS_ENV);
        let prev_inproc = std::env::var_os(LOCAL_AUTOMATION_IN_PROCESS_ENV);
        std::env::set_var(LOCAL_AUTOMATION_HOST_IDLE_SECS_ENV, "77");
        std::env::set_var(LOCAL_AUTOMATION_IN_PROCESS_ENV, "1");
        assert_eq!(configured_idle_ttl(None), Duration::from_secs(77));
        assert!(in_process_override_enabled());
        match prev_idle {
            Some(v) => std::env::set_var(LOCAL_AUTOMATION_HOST_IDLE_SECS_ENV, v),
            None => std::env::remove_var(LOCAL_AUTOMATION_HOST_IDLE_SECS_ENV),
        }
        match prev_inproc {
            Some(v) => std::env::set_var(LOCAL_AUTOMATION_IN_PROCESS_ENV, v),
            None => std::env::remove_var(LOCAL_AUTOMATION_IN_PROCESS_ENV),
        }
    }

    #[test]
    fn error_codec_and_endpoint_helpers_roundtrip_all_variants() {
        let cases = [
            AutomationError::PermissionDenied("perm".into()),
            AutomationError::PolicyDenied("policy".into()),
            AutomationError::Aborted("abort".into()),
            AutomationError::Unsupported("unsup".into()),
            AutomationError::InvalidArgument("inv".into()),
            AutomationError::BrowserCdp("cdp".into()),
            AutomationError::ComputerUse("cua".into()),
            AutomationError::NotFound("nf".into()),
            AutomationError::Io(std::io::Error::other("ioe")),
        ];
        for err in cases {
            let encoded = LocalHostResponse::from_automation_error(&err);
            assert!(!encoded.ok);
            let decoded = encoded.into_automation_error("test");
            assert_eq!(decoded.to_string(), err.to_string());
        }
        assert!(LocalHostResponse::err("plain")
            .into_automation_error("x")
            .to_string()
            .contains("plain"));
        let _ = in_process_override_enabled();
        assert_eq!(configured_idle_ttl(None), LOCAL_AUTOMATION_HOST_IDLE_TTL);
    }

    #[tokio::test]
    async fn connect_or_spawn_handles_spawn_callback_and_timeout_helpers() {
        assert_eq!(
            compute_client_timeout("ping", None, &json!({})),
            PING_TIMEOUT
        );
        assert_eq!(
            compute_client_timeout("browser", Some("batch"), &json!({})),
            Duration::from_millis(MAX_REQUEST_TIMEOUT_MS)
        );
        assert_eq!(
            compute_client_timeout("repl", None, &json!({ "timeout_ms": 60_000 })),
            Duration::from_millis(75_000)
        );
        assert_eq!(configured_idle_ttl(Some(12)), Duration::from_secs(12));

        let dir = tempdir().unwrap();
        let dir_path = dir.path().to_path_buf();
        let handle_slot: Arc<Mutex<Option<RunningLocalHost>>> = Arc::new(Mutex::new(None));
        let handle_slot_spawn = handle_slot.clone();
        let rt_handle = tokio::runtime::Handle::current();

        let client = LocalAutomationHostClient::connect_or_spawn(dir.path(), move |spawn_dir| {
            let d = spawn_dir.to_path_buf();
            let slot = handle_slot_spawn.clone();
            rt_handle.spawn(async move {
                let mgr = Arc::new(AutomationManager::new(d, None));
                if let Ok(running) = start_local_automation_host(mgr, Duration::from_secs(30)).await
                {
                    *slot.lock() = Some(running);
                }
            });
            Ok(())
        })
        .await
        .expect("connect_or_spawn should wait for spawned host");
        assert!(client.ping().await);
        assert!(read_local_host_endpoint(&dir_path).is_some());

        let running = handle_slot.lock().take();
        if let Some(running) = running {
            running.shutdown().await;
        }
    }
}
