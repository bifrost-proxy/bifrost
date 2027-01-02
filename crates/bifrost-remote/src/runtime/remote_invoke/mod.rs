use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use futures_util::StreamExt;
use http_body_util::BodyExt;
use hyper::header::{ACCEPT, CONTENT_DISPOSITION, CONTENT_TYPE};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{body::Incoming, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::Notify;

pub type BoxBody = http_body_util::combinators::BoxBody<Bytes, hyper::Error>;

fn full_body(body: impl Into<Bytes>) -> BoxBody {
    http_body_util::Full::new(body.into())
        .map_err(|e| match e {})
        .boxed()
}

fn error_response(status: StatusCode, message: &str) -> Response<BoxBody> {
    let body = serde_json::json!({
        "error": message,
        "status": status.as_u16()
    });
    Response::builder()
        .status(status)
        .header("Content-Type", "application/json")
        .body(full_body(body.to_string()))
        .unwrap()
}
use crate::host::RemoteHostContext;
use crate::{Identity, RemoteInvokeConfig, RemoteInvokeWorker};

use bifrost_worker_runtime::{
    global_worker_supervisor, run_worker_stdio, worker_execution_enabled, ManagedWorker,
    ParentFrame, WorkerKind, WorkerSpawnSpec, WorkerStdioContext,
};

const REMOTE_INVOKE_WORKER_ENV: &str = "BIFROST_REMOTE_INVOKE_WORKER";
const REMOTE_RELAY_URL_ENV: &str = "BIFROST_REMOTE_RELAY_URL";
const REMOTE_SESSION_TOKEN_ENV: &str = "BIFROST_REMOTE_SESSION_TOKEN";
const REMOTE_HTTP_TOKEN_ENV: &str = "BIFROST_REMOTE_WORKER_HTTP_TOKEN";
const REMOTE_WORKER_KEY_PREFIX: &str = "remote_invoke:";
const CONTROLLER_RECONCILE_SECS: u64 = 10;
const MAX_PROXY_REQUEST_BYTES: usize = 16 * 1024 * 1024;
const MAX_PROXY_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

static CONTROLLER_STARTED: AtomicBool = AtomicBool::new(false);
static CONTROLLER_STOPPING: AtomicBool = AtomicBool::new(false);
static CONTROLLER_NOTIFY: OnceLock<Arc<Notify>> = OnceLock::new();
static DESIRED_STATE: OnceLock<parking_lot::RwLock<DesiredRemoteState>> = OnceLock::new();
static ACTIVE_CLIENTS: Lazy<parking_lot::RwLock<HashMap<String, Arc<RemoteWorkerClient>>>> =
    Lazy::new(|| parking_lot::RwLock::new(HashMap::new()));
static PRIMARY_RELAY: Lazy<parking_lot::RwLock<Option<String>>> =
    Lazy::new(|| parking_lot::RwLock::new(None));
static CONTROL_PLANE_WORKER: Lazy<parking_lot::RwLock<Option<Arc<RemoteInvokeWorker>>>> =
    Lazy::new(|| parking_lot::RwLock::new(None));

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteInvokeTarget {
    pub provider_id: String,
    pub relay_url: String,
    pub session_token: String,
    #[serde(default)]
    pub allow_missing_session_token: bool,
}

#[derive(Clone, Default)]
struct DesiredRemoteState {
    targets: Vec<RemoteInvokeTarget>,
    admin_host: String,
    admin_port: u16,
    host: Option<RemoteHostContext>,
    standby_requested: bool,
    reconciliation: Arc<Notify>,
}

impl DesiredRemoteState {
    fn deferred(&self) -> bool {
        matches!(&self.targets[..], [only] if only.allow_missing_session_token && only.session_token.is_empty())
    }

    fn needs_worker(&self) -> bool {
        !self.deferred() || self.standby_requested
    }
}

struct RemoteWorkerClient {
    worker: Arc<ManagedWorker>,
    http_port: u16,
    http_token: String,
    fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteEndpointResponse {
    port: u16,
}

pub fn is_remote_invoke_worker_process() -> bool {
    std::env::var(REMOTE_INVOKE_WORKER_ENV)
        .ok()
        .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
}

pub fn configure_runtime_targets(
    targets: Vec<RemoteInvokeTarget>,
    admin_host: String,
    admin_port: u16,
    host: RemoteHostContext,
    data_dir: Option<PathBuf>,
) {
    if !worker_execution_enabled(WorkerKind::RemoteInvoke) {
        stop_runtime_controller();
        *desired_state().write() = DesiredRemoteState::default();
        tokio::spawn(async {
            global_worker_supervisor()
                .stop_kind(WorkerKind::RemoteInvoke, Duration::from_secs(3))
                .await;
            super::remote_execution::stop_all_registered_executions(Duration::from_secs(3)).await;
        });
        return;
    }
    // Preserve the caller's priority order (internal before cloud) while
    // deduplicating relay URLs first-wins. Provider-id sorting changes which
    // target becomes PRIMARY_RELAY and can also leave duplicate URLs apart.
    let mut seen_relays = HashSet::new();
    let normalized = targets
        .into_iter()
        .filter_map(normalize_target)
        .filter(|target| seen_relays.insert(target.relay_url.clone()))
        .collect::<Vec<_>>();
    *CONTROL_PLANE_WORKER.write() = build_control_plane_worker(
        normalized.first(),
        &admin_host,
        admin_port,
        host.clone(),
        data_dir.clone(),
    );
    {
        let mut desired = desired_state().write();
        *PRIMARY_RELAY.write() = None;
        desired.reconciliation.notify_waiters();
        *desired = DesiredRemoteState {
            targets: normalized,
            admin_host,
            admin_port,
            host: Some(host),
            ..Default::default()
        };
    }
    CONTROLLER_STOPPING.store(false, Ordering::Release);
    controller_notify().notify_one();
    if CONTROLLER_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }

    tokio::spawn(async move {
        let notify = controller_notify();
        loop {
            if CONTROLLER_STOPPING.load(Ordering::Acquire) {
                break;
            }
            if let Err(error) = reconcile_runtime_targets().await {
                tracing::warn!(error = %error, "Remote Invoke worker reconciliation failed");
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(CONTROLLER_RECONCILE_SECS)) => {}
                _ = notify.notified() => {}
            }
        }
        CONTROLLER_STARTED.store(false, Ordering::Release);
    });
}

pub fn stop_runtime_controller() {
    CONTROLLER_STOPPING.store(true, Ordering::Release);
    controller_notify().notify_waiters();
    ACTIVE_CLIENTS.write().clear();
    *PRIMARY_RELAY.write() = None;
    *CONTROL_PLANE_WORKER.write() = None;
}

#[cfg(any(test, feature = "test-support"))]
pub struct ControlPlaneFallbackTestGuard;

#[cfg(any(test, feature = "test-support"))]
impl Drop for ControlPlaneFallbackTestGuard {
    fn drop(&mut self) {
        stop_runtime_controller();
        *desired_state().write() = DesiredRemoteState::default();
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn configure_control_plane_fallback_for_test(
    target: RemoteInvokeTarget,
    admin_port: u16,
    host: RemoteHostContext,
    data_dir: Option<PathBuf>,
) -> ControlPlaneFallbackTestGuard {
    stop_runtime_controller();
    *CONTROL_PLANE_WORKER.write() = build_control_plane_worker(
        Some(&target),
        "127.0.0.1",
        admin_port,
        host.clone(),
        data_dir.clone(),
    );
    *desired_state().write() = DesiredRemoteState {
        targets: vec![target],
        admin_host: "127.0.0.1".to_string(),
        admin_port,
        host: Some(host),
        ..Default::default()
    };
    ControlPlaneFallbackTestGuard
}

pub fn has_active_client() -> bool {
    !ACTIVE_CLIENTS.read().is_empty()
}

pub fn runtime_configured() -> bool {
    worker_execution_enabled(WorkerKind::RemoteInvoke) && !desired_state().read().targets.is_empty()
}

// Only the controller starts children. Subscribe under the state lock so
// simultaneous callers share one wakeup and cannot miss its completion.
pub async fn request_standby() {
    let ready = {
        let mut desired = desired_state().write();
        if !desired.deferred() || primary_client().is_some() {
            return;
        }
        let mut ready = Box::pin(desired.reconciliation.clone().notified_owned());
        ready.as_mut().enable();
        desired.standby_requested = true;
        controller_notify().notify_one();
        ready
    };
    // Never hold an admin request indefinitely if the child fails to start.
    let _ = tokio::time::timeout(Duration::from_secs(5), ready).await;
}

pub async fn admin_proxy_ready() -> bool {
    if !runtime_configured() {
        return false;
    }
    let Some(client) = primary_client() else {
        return false;
    };
    if client.worker.is_healthy().await {
        true
    } else {
        controller_notify().notify_waiters();
        false
    }
}

pub fn control_plane_worker() -> Option<Arc<RemoteInvokeWorker>> {
    CONTROL_PLANE_WORKER.read().clone()
}

fn build_control_plane_worker(
    target: Option<&RemoteInvokeTarget>,
    admin_host: &str,
    admin_port: u16,
    host: RemoteHostContext,
    data_dir: Option<PathBuf>,
) -> Option<Arc<RemoteInvokeWorker>> {
    let target = target?;
    let data_dir = data_dir.unwrap_or_else(bifrost_storage::data_dir);
    let identity = match Identity::load_or_create(&data_dir) {
        Ok(identity) => identity,
        Err(error) => {
            tracing::warn!(
                error = %error,
                data_dir = %data_dir.display(),
                "initialize Remote Invoke control-plane fallback failed"
            );
            return None;
        }
    };
    Some(RemoteInvokeWorker::new(
        RemoteInvokeConfig {
            relay_url: target.relay_url.clone(),
            ..Default::default()
        },
        identity,
        None,
        host,
        admin_host,
        admin_port,
    ))
}

pub async fn proxy_admin_request<B>(req: Request<B>, path: &str) -> Response<BoxBody>
where
    B: hyper::body::Body<Data = Bytes> + Unpin,
    B::Error: std::fmt::Display,
{
    let client = match primary_client() {
        Some(client) => client,
        None => {
            return error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "Remote invoke worker is not ready",
            )
        }
    };
    proxy_admin_request_with_client(req, path, client).await
}

// Only for the fixed plain HTTP loopback worker below. Reading native TLS
// roots synchronously on every poll can stall the proxy runtime on macOS.
// Never follow a redirect with the worker token.
fn loopback_worker_client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .tls_certs_only([])
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(120))
        .build()
}

async fn proxy_admin_request_with_client<B>(
    req: Request<B>,
    path: &str,
    client: Arc<RemoteWorkerClient>,
) -> Response<BoxBody>
where
    B: hyper::body::Body<Data = Bytes> + Unpin,
    B::Error: std::fmt::Display,
{
    if !client.worker.is_healthy().await {
        controller_notify().notify_waiters();
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "Remote invoke worker is unhealthy",
        );
    }

    let method = req.method().clone();
    // AdminRouter passes `path` after stripping the public /_bifrost prefix.
    // Preserve only the original query string when forwarding to the worker.
    let path_and_query = match req.uri().query() {
        Some(query) if !query.is_empty() => format!("{path}?{query}"),
        _ => path.to_string(),
    };
    let content_type = req.headers().get(CONTENT_TYPE).cloned();
    let accept = req.headers().get(ACCEPT).cloned();
    let body = match collect_request_body(req).await {
        Ok(body) => body,
        Err(error) => return error_response(StatusCode::PAYLOAD_TOO_LARGE, &error),
    };

    let url = format!("http://127.0.0.1:{}{}", client.http_port, path_and_query);
    let http = match loopback_worker_client() {
        Ok(client) => client,
        Err(error) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("create Remote Invoke worker HTTP client: {error}"),
            )
        }
    };
    let mut request = http
        .request(method, url)
        .header("x-bifrost-worker-token", &client.http_token)
        .body(body);
    if let Some(value) = content_type.and_then(|value| value.to_str().ok().map(str::to_string)) {
        request = request.header(CONTENT_TYPE.as_str(), value);
    }
    if let Some(value) = accept.and_then(|value| value.to_str().ok().map(str::to_string)) {
        request = request.header(ACCEPT.as_str(), value);
    }

    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => {
            controller_notify().notify_waiters();
            return error_response(
                StatusCode::BAD_GATEWAY,
                &format!("Remote Invoke worker request failed: {error}"),
            );
        }
    };
    let status = StatusCode::from_u16(response.status().as_u16())
        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let response_content_type = response.headers().get(CONTENT_TYPE).cloned();
    let response_content_disposition = response.headers().get(CONTENT_DISPOSITION).cloned();
    let bytes = match collect_response_body(response).await {
        Ok(bytes) => bytes,
        Err(error) => return error_response(StatusCode::BAD_GATEWAY, &error),
    };
    let mut builder = Response::builder().status(status);
    if let Some(value) = response_content_type {
        builder = builder.header(CONTENT_TYPE, value);
    }
    if let Some(value) = response_content_disposition {
        builder = builder.header(CONTENT_DISPOSITION, value);
    }
    builder.body(full_body(bytes)).unwrap_or_else(|_| {
        error_response(StatusCode::INTERNAL_SERVER_ERROR, "response build failed")
    })
}

async fn collect_request_body<B>(req: Request<B>) -> Result<Bytes, String>
where
    B: hyper::body::Body<Data = Bytes> + Unpin,
    B::Error: std::fmt::Display,
{
    let mut body = req.into_body();
    let mut output = BytesMut::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|error| format!("read Remote Invoke request body: {error}"))?;
        if let Some(data) = frame.data_ref() {
            if output.len().saturating_add(data.len()) > MAX_PROXY_REQUEST_BYTES {
                return Err(format!(
                    "Remote Invoke request body exceeds {MAX_PROXY_REQUEST_BYTES} bytes"
                ));
            }
            output.extend_from_slice(data);
        }
    }
    Ok(output.freeze())
}

async fn collect_response_body(response: reqwest::Response) -> Result<Bytes, String> {
    let mut stream = response.bytes_stream();
    let mut output = BytesMut::new();
    while let Some(chunk) = stream.next().await {
        let chunk =
            chunk.map_err(|error| format!("read Remote Invoke worker response: {error}"))?;
        if output.len().saturating_add(chunk.len()) > MAX_PROXY_RESPONSE_BYTES {
            return Err(format!(
                "Remote Invoke worker response exceeds {MAX_PROXY_RESPONSE_BYTES} bytes"
            ));
        }
        output.extend_from_slice(&chunk);
    }
    Ok(output.freeze())
}

fn primary_client() -> Option<Arc<RemoteWorkerClient>> {
    let primary = PRIMARY_RELAY.read().clone()?;
    ACTIVE_CLIENTS.read().get(&primary).cloned()
}

async fn reconcile_runtime_targets() -> Result<(), String> {
    let mut desired = desired_state().read().clone();
    if !desired.needs_worker() {
        // Reconcile an empty set to retire any child left over after logout.
        desired.targets.clear();
    }
    let desired_urls = desired
        .targets
        .iter()
        .map(|target| target.relay_url.clone())
        .collect::<HashSet<_>>();
    let stale_urls = ACTIVE_CLIENTS
        .read()
        .keys()
        .filter(|relay_url| !desired_urls.contains(*relay_url))
        .cloned()
        .collect::<Vec<_>>();
    let retiring_last_relay = desired_urls.is_empty() && !stale_urls.is_empty();
    for relay_url in stale_urls {
        let client = {
            let mut clients = ACTIVE_CLIENTS.write();
            clients.remove(&relay_url)
        };
        if let Some(client) = client {
            global_worker_supervisor()
                .unregister(client.worker.key(), Duration::from_secs(10))
                .await;
        }
    }

    // The main broker owns the pool. Retiring one of several relays must
    // leave executions for the other relays alone.
    if retiring_last_relay
        && Arc::ptr_eq(
            &desired.reconciliation,
            &desired_state().read().reconciliation,
        )
    {
        super::remote_execution::stop_all_registered_executions(Duration::from_secs(3)).await;
    }

    let host = desired
        .host
        .clone()
        .ok_or_else(|| "Remote Invoke main broker state is not configured".to_string())?;
    for target in &desired.targets {
        let fingerprint = target_fingerprint(target, &desired.admin_host, desired.admin_port)?;
        let existing = {
            let clients = ACTIVE_CLIENTS.read();
            clients.get(&target.relay_url).cloned()
        };
        let needs_restart = match existing.as_ref() {
            Some(client) => client.fingerprint != fingerprint || !client.worker.is_healthy().await,
            None => true,
        };
        if !needs_restart {
            continue;
        }
        if let Some(client) = existing {
            let removed = {
                let mut clients = ACTIVE_CLIENTS.write();
                clients.remove(&target.relay_url)
            };
            drop(removed);
            global_worker_supervisor()
                .stop(client.worker.key(), Duration::from_secs(10))
                .await;
        }
        match start_target_worker(
            target.clone(),
            &desired.admin_host,
            desired.admin_port,
            host.clone(),
        )
        .await
        {
            Ok(client) => {
                ACTIVE_CLIENTS
                    .write()
                    .insert(target.relay_url.clone(), Arc::new(client));
            }
            Err(error) => tracing::warn!(
                relay_url = %target.relay_url,
                provider_id = %target.provider_id,
                error = %error,
                "failed to start isolated Remote Invoke worker"
            ),
        }
    }

    let primary = desired
        .targets
        .iter()
        .find(|target| ACTIVE_CLIENTS.read().contains_key(&target.relay_url))
        .map(|target| target.relay_url.clone());
    let current = desired_state().read();
    if Arc::ptr_eq(&desired.reconciliation, &current.reconciliation)
        && current.standby_requested == desired.standby_requested
        && (primary.is_none() || !CONTROLLER_STOPPING.load(Ordering::Acquire))
    {
        *PRIMARY_RELAY.write() = primary;
        desired.reconciliation.notify_waiters();
    }
    Ok(())
}

async fn start_target_worker(
    target: RemoteInvokeTarget,
    admin_host: &str,
    admin_port: u16,
    host: RemoteHostContext,
) -> Result<RemoteWorkerClient, String> {
    let http_token = uuid::Uuid::new_v4().to_string();
    let fingerprint = target_fingerprint(&target, admin_host, admin_port)?;
    let broker =
        super::remote_broker::ensure_main_broker(host, admin_host.to_string(), admin_port).await?;
    let spec = spawn_spec(&target, admin_host, admin_port, &http_token, &broker)?;
    let worker = global_worker_supervisor().get_or_start(spec).await?;
    let value = worker
        .request(
            "remote.endpoint",
            serde_json::Value::Null,
            Some(Duration::from_secs(10)),
        )
        .await?;
    let endpoint: RemoteEndpointResponse = serde_json::from_value(value)
        .map_err(|error| format!("parse Remote Invoke worker endpoint: {error}"))?;
    Ok(RemoteWorkerClient {
        worker,
        http_port: endpoint.port,
        http_token,
        fingerprint,
    })
}

fn spawn_spec(
    target: &RemoteInvokeTarget,
    admin_host: &str,
    admin_port: u16,
    http_token: &str,
    broker: &super::remote_broker::BrokerEndpoint,
) -> Result<WorkerSpawnSpec, String> {
    let executable = std::env::current_exe()
        .map_err(|error| format!("resolve Remote Invoke worker executable: {error}"))?;
    let executable = labeled_worker_executable(&executable, "bifrost-remote-invoke-worker");
    let data_dir = bifrost_storage::data_dir();
    let mut spec = WorkerSpawnSpec::new(
        worker_key(&target.relay_url),
        WorkerKind::RemoteInvoke,
        executable,
        vec![
            "auxiliary-worker".to_string(),
            "--kind".to_string(),
            "remote_invoke".to_string(),
            "--data-dir".to_string(),
            data_dir.display().to_string(),
            "--admin-host".to_string(),
            admin_host.to_string(),
            "--admin-port".to_string(),
            admin_port.to_string(),
        ],
    );
    spec.env
        .insert(REMOTE_INVOKE_WORKER_ENV.to_string(), "1".to_string());
    spec.env
        .insert(REMOTE_RELAY_URL_ENV.to_string(), target.relay_url.clone());
    spec.env.insert(
        REMOTE_SESSION_TOKEN_ENV.to_string(),
        target.session_token.clone(),
    );
    spec.env
        .insert(REMOTE_HTTP_TOKEN_ENV.to_string(), http_token.to_string());
    super::remote_broker::configure_worker_env(&mut spec, broker, &target.relay_url);
    spec.max_concurrency = 16;
    spec.startup_timeout = Duration::from_secs(20);
    spec.request_timeout = Duration::from_secs(120);
    spec.queue_wait_timeout = Duration::from_secs(15);
    spec.heartbeat_timeout = Duration::from_secs(45);
    spec.stderr_path = Some(runtime_root().join(format!("{}.log", short_hash(&target.relay_url))));
    Ok(spec)
}

pub fn run_remote_invoke_worker_stdio_with_handler<H, Fut>(
    admin_host: &str,
    admin_port: u16,
    handler: H,
) -> Result<(), String>
where
    H: Fn(Request<Incoming>, Arc<RemoteInvokeWorker>, String) -> Fut
        + Send
        + Sync
        + Clone
        + 'static,
    Fut: std::future::Future<Output = Response<BoxBody>> + Send + 'static,
{
    std::env::set_var(REMOTE_INVOKE_WORKER_ENV, "1");
    let relay_url = std::env::var(REMOTE_RELAY_URL_ENV)
        .map_err(|_| format!("{REMOTE_RELAY_URL_ENV} is required"))?;
    let http_token = std::env::var(REMOTE_HTTP_TOKEN_ENV)
        .map_err(|_| format!("{REMOTE_HTTP_TOKEN_ENV} is required"))?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("bifrost-remote-invoke-worker")
        .build()
        .map_err(|error| format!("build Remote Invoke worker runtime: {error}"))?;
    runtime.block_on(async move {
        let identity = Identity::load_or_create(&bifrost_storage::data_dir())
            .map_err(|error| format!("initialize Remote Invoke identity: {error}"))?;
        let worker = RemoteInvokeWorker::new(
            RemoteInvokeConfig {
                relay_url,
                ..Default::default()
            },
            identity,
            None,
            RemoteHostContext::default(),
            admin_host,
            admin_port,
        );
        worker.start();
        let (http_port, http_task) =
            start_worker_http_server(worker.clone(), http_token, handler).await?;

        let result = run_worker_stdio(
            WorkerKind::RemoteInvoke,
            vec![
                "remote.endpoint".to_string(),
                "remote.runtime_status".to_string(),
            ],
            move |frame, context| {
                let worker = worker.clone();
                async move { handle_worker_frame(frame, context, worker, http_port).await }
            },
        )
        .await;
        http_task.abort();
        result
    })
}

async fn start_worker_http_server<H, Fut>(
    worker: Arc<RemoteInvokeWorker>,
    http_token: String,
    handler: H,
) -> Result<(u16, tokio::task::JoinHandle<()>), String>
where
    H: Fn(Request<Incoming>, Arc<RemoteInvokeWorker>, String) -> Fut
        + Send
        + Sync
        + Clone
        + 'static,
    Fut: std::future::Future<Output = Response<BoxBody>> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|error| format!("bind Remote Invoke worker HTTP server: {error}"))?;
    let port = listener
        .local_addr()
        .map_err(|error| format!("read Remote Invoke worker HTTP address: {error}"))?
        .port();
    let task = tokio::spawn(async move {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(value) => value,
                Err(error) => {
                    tracing::warn!(error = %error, "Remote Invoke worker HTTP accept failed");
                    break;
                }
            };
            let worker = worker.clone();
            let http_token = http_token.clone();
            let handler = handler.clone();
            tokio::spawn(async move {
                let service = service_fn(move |req: Request<Incoming>| {
                    let worker = worker.clone();
                    let http_token = http_token.clone();
                    let handler = handler.clone();
                    async move {
                        if req
                            .headers()
                            .get("x-bifrost-worker-token")
                            .and_then(|value| value.to_str().ok())
                            != Some(http_token.as_str())
                        {
                            return Ok::<_, hyper::Error>(error_response(
                                StatusCode::FORBIDDEN,
                                "invalid worker token",
                            ));
                        }
                        let path = req.uri().path().to_string();
                        Ok::<_, hyper::Error>(handler(req, worker, path).await)
                    }
                });
                let io = TokioIo::new(stream);
                if let Err(error) = http1::Builder::new().serve_connection(io, service).await {
                    tracing::debug!(error = %error, "Remote Invoke worker HTTP connection closed");
                }
            });
        }
    });
    Ok((port, task))
}

async fn handle_worker_frame(
    frame: ParentFrame,
    context: Arc<WorkerStdioContext>,
    worker: Arc<RemoteInvokeWorker>,
    http_port: u16,
) -> Result<(), String> {
    match frame {
        ParentFrame::Request { request } => {
            let request_id = request.request_id.clone();
            let result = match request.operation.as_str() {
                "remote.endpoint" => {
                    serde_json::to_value(RemoteEndpointResponse { port: http_port })
                        .map_err(|error| format!("serialize Remote Invoke endpoint: {error}"))
                }
                "remote.runtime_status" => Ok(serde_json::json!({
                    "state": format!("{:?}", worker.state()),
                    "relayUrl": worker.relay_client().base_url(),
                    "activeCallIds": worker.active_call_ids(),
                    "pendingPairings": worker.pending_pairings().len(),
                })),
                other => Err(format!(
                    "unsupported Remote Invoke worker operation '{other}'"
                )),
            };
            context.response(request_id, result).await;
        }
        ParentFrame::Cancel { .. } => {}
        ParentFrame::ConfigApply {
            request_id,
            generation,
            ..
        } => {
            context
                .response(
                    request_id,
                    Ok(serde_json::json!({
                        "generation": generation,
                        "restartRequired": true
                    })),
                )
                .await;
        }
        ParentFrame::Shutdown { .. } => worker.stop(),
        ParentFrame::Ping { .. } => {}
    }
    Ok(())
}

fn normalize_target(mut target: RemoteInvokeTarget) -> Option<RemoteInvokeTarget> {
    target.provider_id = target.provider_id.trim().to_string();
    target.relay_url = target.relay_url.trim().trim_end_matches('/').to_string();
    target.session_token = target.session_token.trim().to_string();
    if target.provider_id.is_empty()
        || target.relay_url.is_empty()
        || (target.session_token.is_empty() && !target.allow_missing_session_token)
    {
        None
    } else {
        Some(target)
    }
}

fn target_fingerprint(
    target: &RemoteInvokeTarget,
    admin_host: &str,
    admin_port: u16,
) -> Result<String, String> {
    let bytes = serde_json::to_vec(&(
        target,
        admin_host.trim(),
        admin_port,
        env!("CARGO_PKG_VERSION"),
    ))
    .map_err(|error| format!("serialize Remote Invoke worker fingerprint: {error}"))?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

fn worker_key(relay_url: &str) -> String {
    format!("{REMOTE_WORKER_KEY_PREFIX}{}", short_hash(relay_url))
}

fn short_hash(value: &str) -> String {
    blake3::hash(value.as_bytes()).to_hex()[..16].to_string()
}

fn desired_state() -> &'static parking_lot::RwLock<DesiredRemoteState> {
    DESIRED_STATE.get_or_init(|| parking_lot::RwLock::new(DesiredRemoteState::default()))
}

fn controller_notify() -> Arc<Notify> {
    CONTROLLER_NOTIFY
        .get_or_init(|| Arc::new(Notify::new()))
        .clone()
}

fn runtime_root() -> PathBuf {
    bifrost_storage::data_dir().join("runtime/remote-invoke-worker")
}

fn labeled_worker_executable(executable: &Path, alias_name: &str) -> PathBuf {
    let alias_dir = bifrost_storage::data_dir().join("runtime/process-aliases");
    bifrost_core::process_alias_executable(executable, &alias_dir, alias_name)
        .unwrap_or_else(|_| executable.to_path_buf())
}

#[cfg(test)]
mod tests;
