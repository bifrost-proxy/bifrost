use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use bifrost_core::Result as BifrostResult;
use dashmap::DashMap;
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, Mutex};

use crate::types::{AutomationScope, FileAccessScope, RemoteCommand};
use crate::{RemoteInvokeExecutor, RemoteInvokeResponse};

use bifrost_worker_runtime::{
    global_worker_supervisor, run_worker_stdio, ManagedWorker, ParentFrame, WorkerEvent,
    WorkerKind, WorkerSpawnSpec, WorkerStdioContext,
};

const REMOTE_EXECUTION_PARENT_ENV: &str = "BIFROST_REMOTE_INVOKE_WORKER";
const REMOTE_EXECUTION_CHUNK_BYTES: usize = 48 * 1024;
const REMOTE_EXECUTION_INPUT_CHUNK_BYTES: usize = 64 * 1024;
const REMOTE_EXECUTION_INPUT_QUEUE: usize = 32;
const REMOTE_EXECUTION_EVENT: &str = "remote_execution.stdout";
const WARM_WORKER_IDLE_TTL: Duration = Duration::from_secs(60);

const REMOTE_PARENT_SECRETS: [&str; 4] = [
    "BIFROST_REMOTE_SESSION_TOKEN",
    "BIFROST_REMOTE_WORKER_HTTP_TOKEN",
    super::remote_broker::BROKER_ADDR_ENV,
    super::remote_broker::BROKER_TOKEN_ENV,
];

// The handshake belongs to the auxiliary transport, not the shell launched
// under an explicit grant. Keep Manager, agent and mailbox restrictions.
pub(crate) fn private_shell_env() -> impl Iterator<Item = &'static str> {
    private_env_for_kind(
        std::env::var(bifrost_worker_runtime::WORKER_KIND_ENV)
            .ok()
            .as_deref(),
    )
}

fn private_env_for_kind(kind: Option<&str>) -> impl Iterator<Item = &'static str> + use<> {
    let transport = [WorkerKind::RemoteExecution, WorkerKind::RemoteInvoke]
        .iter()
        .any(|k| kind == Some(k.as_str()));
    REMOTE_PARENT_SECRETS
        .into_iter()
        .chain([
            bifrost_worker_runtime::WORKER_STARTUP_TOKEN_ENV,
            REMOTE_EXECUTION_PARENT_ENV,
        ])
        .chain(transport.then_some(bifrost_worker_runtime::WORKER_KIND_ENV))
}

struct WarmExecutionWorker {
    worker: Arc<ManagedWorker>,
    stderr_path: PathBuf,
    idle_reaper: tokio::task::JoinHandle<()>,
}

static ACTIVE_EXECUTION_WORKERS: Lazy<DashMap<String, Arc<ManagedWorker>>> =
    Lazy::new(DashMap::new);
static WARM_EXECUTION_WORKER: Lazy<parking_lot::Mutex<Option<WarmExecutionWorker>>> =
    Lazy::new(|| parking_lot::Mutex::new(None));
// Serialize registry transitions only. A stop invalidates cold starts that
// are still waiting for a child to finish its hello/ready handshake.
static EXECUTION_GENERATION: Mutex<u64> = Mutex::const_new(0);

fn execution_suspended() -> bool {
    let supervisor = global_worker_supervisor();
    supervisor.is_kind_suspended(WorkerKind::RemoteExecution)
        || supervisor.is_kind_suspended(WorkerKind::RemoteInvoke)
}

#[cfg(test)]
static TEST_REMOTE_EXECUTION_SPAWN_SPEC: Lazy<parking_lot::Mutex<Option<WorkerSpawnSpec>>> =
    Lazy::new(|| parking_lot::Mutex::new(None));
#[cfg(test)]
static TEST_WARM_WORKER_IDLE_TTL: Lazy<parking_lot::Mutex<Option<Duration>>> =
    Lazy::new(|| parking_lot::Mutex::new(None));

fn warm_worker_idle_ttl() -> Duration {
    #[cfg(test)]
    if let Some(ttl) = *TEST_WARM_WORKER_IDLE_TTL.lock() {
        return ttl;
    }
    WARM_WORKER_IDLE_TTL
}

async fn shutdown_worker_and_cleanup(
    worker: Arc<ManagedWorker>,
    stderr_path: Option<PathBuf>,
    grace: Duration,
) {
    let _ = worker.shutdown(grace).await;
    if let Some(path) = stderr_path {
        let _ = tokio::fs::remove_file(path).await;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RemoteExecutionEnvelope {
    command: RemoteCommand,
    #[serde(default)]
    grant_id: Option<String>,
    #[serde(default)]
    caller_fingerprint: Option<String>,
    #[serde(default)]
    ssh_fingerprint: Option<String>,
    #[serde(default)]
    file_access: FileAccessScope,
    #[serde(default)]
    computer_use: AutomationScope,
    #[serde(default)]
    browser_use: AutomationScope,
}

impl RemoteExecutionEnvelope {
    pub(crate) fn from_command(command: &RemoteCommand) -> Self {
        Self {
            command: command.clone(),
            grant_id: command.grant_id.clone(),
            caller_fingerprint: command.caller_fingerprint.clone(),
            ssh_fingerprint: command.ssh_fingerprint.clone(),
            file_access: command.file_access,
            computer_use: command.computer_use,
            browser_use: command.browser_use,
        }
    }

    pub(crate) fn into_command(mut self) -> RemoteCommand {
        self.command.grant_id = self.grant_id;
        self.command.caller_fingerprint = self.caller_fingerprint;
        self.command.ssh_fingerprint = self.ssh_fingerprint;
        self.command.file_access = self.file_access;
        self.command.computer_use = self.computer_use;
        self.command.browser_use = self.browser_use;
        self.command
    }

    pub(crate) fn grant_id(&self) -> Option<&str> {
        self.grant_id.as_deref()
    }

    pub(crate) fn caller_fingerprint(&self) -> Option<&str> {
        self.caller_fingerprint.as_deref()
    }

    pub(crate) fn ssh_fingerprint(&self) -> Option<&str> {
        self.ssh_fingerprint.as_deref()
    }

    pub(crate) fn file_access(&self) -> FileAccessScope {
        self.file_access
    }

    pub(crate) fn computer_use(&self) -> AutomationScope {
        self.computer_use
    }

    pub(crate) fn browser_use(&self) -> AutomationScope {
        self.browser_use
    }

    pub(crate) fn command_kind(&self) -> crate::types::CommandKind {
        self.command.kind
    }
}

#[derive(Default)]
struct RemoteExecutionRuntime {
    inputs: Mutex<HashMap<String, PreparedInput>>,
}

struct PreparedInput {
    sender: Option<mpsc::Sender<Vec<u8>>>,
    receiver: Option<mpsc::Receiver<Vec<u8>>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExecutionIdPayload {
    execution_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExecutionInputPayload {
    execution_id: String,
    data_base64: String,
}

struct WorkerShutdownGuard {
    worker: Option<Arc<ManagedWorker>>,
    worker_key: String,
    stderr_path: PathBuf,
}

impl WorkerShutdownGuard {
    fn new(worker: Arc<ManagedWorker>, stderr_path: PathBuf) -> Self {
        let worker_key = worker.key().to_string();
        ACTIVE_EXECUTION_WORKERS.insert(worker_key.clone(), worker.clone());
        Self {
            worker: Some(worker),
            worker_key,
            stderr_path,
        }
    }

    fn disarm(&mut self) {
        ACTIVE_EXECUTION_WORKERS.remove(&self.worker_key);
        self.worker = None;
    }
}

impl Drop for WorkerShutdownGuard {
    fn drop(&mut self) {
        ACTIVE_EXECUTION_WORKERS.remove(&self.worker_key);
        let Some(worker) = self.worker.take() else {
            return;
        };
        let stderr_path = self.stderr_path.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = worker.shutdown(Duration::from_secs(1)).await;
                let _ = tokio::fs::remove_file(stderr_path).await;
            });
        } else {
            let _ = std::fs::remove_file(stderr_path);
        }
    }
}

pub async fn cancel_registered_execution(
    worker_key: &str,
    request_id: &str,
    logical_job_id: &str,
) -> Result<bool, String> {
    let Some(worker) = ACTIVE_EXECUTION_WORKERS
        .get(worker_key)
        .map(|entry| entry.clone())
    else {
        return Ok(false);
    };
    worker.cancel_request(request_id, logical_job_id).await
}

#[cfg(any(test, feature = "test-support"))]
pub fn register_execution_worker_for_test(worker: Arc<ManagedWorker>) {
    ACTIVE_EXECUTION_WORKERS.insert(worker.key().to_string(), worker);
}

pub async fn stop_all_registered_executions(grace: Duration) -> usize {
    let workers = {
        let mut generation = EXECUTION_GENERATION.lock().await;
        *generation = generation.wrapping_add(1);
        let mut workers = ACTIVE_EXECUTION_WORKERS
            .iter()
            .map(|entry| (entry.value().clone(), None))
            .collect::<Vec<_>>();
        ACTIVE_EXECUTION_WORKERS.clear();
        if let Some(warm) = WARM_EXECUTION_WORKER.lock().take() {
            warm.idle_reaper.abort();
            workers.push((warm.worker, Some(warm.stderr_path)));
        }
        workers
    };
    let count = workers.len();
    for (worker, stderr_path) in workers {
        shutdown_worker_and_cleanup(worker, stderr_path, grace).await;
    }
    count
}

async fn acquire_execution_worker(
    execution_id: &str,
    admin_host: &str,
    admin_port: u16,
    timeout_ms: Option<u64>,
) -> Result<(Arc<ManagedWorker>, PathBuf, WorkerShutdownGuard), String> {
    let lifecycle = EXECUTION_GENERATION.lock().await;
    if execution_suspended() {
        if let Some(warm) = WARM_EXECUTION_WORKER.lock().take() {
            warm.idle_reaper.abort();
            tokio::spawn(shutdown_worker_and_cleanup(
                warm.worker,
                Some(warm.stderr_path),
                Duration::from_secs(1),
            ));
        }
        return Err("Remote Execution workers are suspended".to_string());
    }

    #[cfg(test)]
    let bypass_warm_pool = TEST_REMOTE_EXECUTION_SPAWN_SPEC.lock().is_some();
    #[cfg(not(test))]
    let bypass_warm_pool = false;

    let warm = WARM_EXECUTION_WORKER.lock().take();
    if let Some(warm) = warm {
        warm.idle_reaper.abort();
        if !bypass_warm_pool && warm.worker.is_healthy().await {
            let guard = WorkerShutdownGuard::new(warm.worker.clone(), warm.stderr_path.clone());
            return Ok((warm.worker, warm.stderr_path, guard));
        }
        tokio::spawn(shutdown_worker_and_cleanup(
            warm.worker,
            Some(warm.stderr_path),
            Duration::from_secs(1),
        ));
    }

    let generation = *lifecycle;
    drop(lifecycle);
    let spec = spawn_spec(execution_id, admin_host, admin_port, timeout_ms)?;
    let stderr_path = spec.stderr_path.clone().unwrap_or_else(|| {
        remote_execution_runtime_root().join(format!("{execution_id}.stderr.log"))
    });
    let worker = ManagedWorker::spawn(spec).await?;
    let lifecycle = EXECUTION_GENERATION.lock().await;
    if *lifecycle != generation || execution_suspended() {
        drop(lifecycle);
        shutdown_worker_and_cleanup(worker, Some(stderr_path), Duration::from_secs(1)).await;
        return Err("Remote Execution stopped during worker startup".to_string());
    }
    let guard = WorkerShutdownGuard::new(worker.clone(), stderr_path.clone());
    Ok((worker, stderr_path, guard))
}

async fn release_execution_worker(
    worker: Arc<ManagedWorker>,
    stderr_path: PathBuf,
    mut shutdown_guard: WorkerShutdownGuard,
) {
    let lifecycle = EXECUTION_GENERATION.lock().await;
    let slot_empty = WARM_EXECUTION_WORKER.lock().is_none();
    // A racing drain owns the worker once it has left the active registry.
    let can_park = ACTIVE_EXECUTION_WORKERS.contains_key(worker.key())
        && !execution_suspended()
        && slot_empty
        && worker.is_healthy().await;
    if can_park {
        shutdown_guard.disarm();
        let worker_key = worker.key().to_string();
        let ttl = warm_worker_idle_ttl();
        let idle_reaper = tokio::spawn(async move {
            tokio::time::sleep(ttl).await;
            let evicted = {
                let _reap_lifecycle = EXECUTION_GENERATION.lock().await;
                let mut slot = WARM_EXECUTION_WORKER.lock();
                if slot
                    .as_ref()
                    .is_some_and(|warm| warm.worker.key() == worker_key)
                {
                    slot.take()
                } else {
                    None
                }
            };
            if let Some(warm) = evicted {
                shutdown_worker_and_cleanup(
                    warm.worker,
                    Some(warm.stderr_path),
                    Duration::from_secs(3),
                )
                .await;
            }
        });
        *WARM_EXECUTION_WORKER.lock() = Some(WarmExecutionWorker {
            worker,
            stderr_path,
            idle_reaper,
        });
        drop(lifecycle);
        return;
    }
    drop(lifecycle);
    shutdown_worker_and_cleanup(worker, Some(stderr_path), Duration::from_secs(3)).await;
    shutdown_guard.disarm();
}

pub(crate) fn should_isolate_remote_execution() -> bool {
    super::remote_invoke::is_remote_invoke_worker_process()
        && bifrost_worker_runtime::worker_execution_enabled(WorkerKind::RemoteExecution)
}

pub(crate) async fn execute_remote_command<F, Fut>(
    command: &RemoteCommand,
    admin_host: &str,
    admin_port: u16,
    stdin_rx: Option<mpsc::Receiver<Vec<u8>>>,
    on_stdout: &mut F,
) -> Result<RemoteInvokeResponse, String>
where
    F: FnMut(Vec<u8>) -> Fut,
    Fut: Future<Output = BifrostResult<()>>,
{
    let execution_id = uuid::Uuid::new_v4().to_string();
    let (worker, stderr_path, shutdown_guard) =
        acquire_execution_worker(&execution_id, admin_host, admin_port, command.timeout_ms).await?;

    worker
        .request(
            "remote_execution.prepare",
            serde_json::json!({ "executionId": execution_id }),
            Some(Duration::from_secs(10)),
        )
        .await?;

    let input_worker = worker.clone();
    let input_execution_id = execution_id.clone();
    let mut input_task =
        tokio::spawn(
            async move { forward_stdin(input_worker, input_execution_id, stdin_rx).await },
        );
    let mut input_done = false;

    let timeout = Duration::from_millis(
        command
            .timeout_ms
            .unwrap_or(120_000)
            .clamp(1_000, 24 * 60 * 60 * 1_000)
            .saturating_add(30_000),
    );
    let envelope = serde_json::to_value(RemoteExecutionEnvelope::from_command(command))
        .map_err(|error| format!("serialize remote execution request: {error}"))?;
    let run_request_id = format!("remote-execution-{execution_id}");
    let mut events = worker.subscribe_request_events(run_request_id.clone(), 32);
    let run_value = {
        let run_future = worker.request_with_id(
            run_request_id.clone(),
            Some(execution_id.clone()),
            "remote_execution.run",
            envelope,
            Some(timeout),
        );
        tokio::pin!(run_future);

        loop {
            tokio::select! {
                result = &mut run_future => break result?,
                input_result = &mut input_task, if !input_done => {
                    input_done = true;
                    match input_result {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            let _ = worker.cancel_request(&run_request_id, &execution_id).await;
                            return Err(error);
                        }
                        Err(error) => {
                            let _ = worker.cancel_request(&run_request_id, &execution_id).await;
                            return Err(format!("remote execution stdin task failed: {error}"));
                        }
                    }
                }
                event = events.recv() => {
                    handle_stdout_event(event, &execution_id, on_stdout).await?;
                }
            }
        }
    };

    while let Ok(event) = events.try_recv() {
        handle_stdout_event(Some(event), &execution_id, on_stdout).await?;
    }
    worker.remove_request_event_sink(&run_request_id);
    if !input_done {
        input_task.abort();
        let _ = input_task.await;
    }

    let response: RemoteInvokeResponse = serde_json::from_value(run_value)
        .map_err(|error| format!("parse remote execution response: {error}"))?;
    release_execution_worker(worker, stderr_path, shutdown_guard).await;
    Ok(response)
}

async fn handle_stdout_event<F, Fut>(
    event: Option<WorkerEvent>,
    execution_id: &str,
    on_stdout: &mut F,
) -> Result<(), String>
where
    F: FnMut(Vec<u8>) -> Fut,
    Fut: Future<Output = BifrostResult<()>>,
{
    let event = event.ok_or_else(|| "remote execution event channel closed".to_string())?;
    if event.event != REMOTE_EXECUTION_EVENT || event.job_id.as_deref() != Some(execution_id) {
        return Ok(());
    }
    let encoded = event
        .payload
        .get("dataBase64")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "remote execution stdout event is missing dataBase64".to_string())?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|error| format!("decode remote execution stdout: {error}"))?;
    on_stdout(bytes).await.map_err(|error| error.to_string())
}

async fn forward_stdin(
    worker: Arc<ManagedWorker>,
    execution_id: String,
    mut stdin_rx: Option<mpsc::Receiver<Vec<u8>>>,
) -> Result<(), String> {
    if let Some(receiver) = stdin_rx.as_mut() {
        while let Some(chunk) = receiver.recv().await {
            for part in chunk.chunks(REMOTE_EXECUTION_INPUT_CHUNK_BYTES) {
                worker
                    .request(
                        "remote_execution.stdin",
                        serde_json::json!({
                            "executionId": execution_id,
                            "dataBase64": base64::engine::general_purpose::STANDARD.encode(part),
                        }),
                        Some(Duration::from_secs(10)),
                    )
                    .await?;
            }
        }
    }
    worker
        .request(
            "remote_execution.stdin_close",
            serde_json::json!({ "executionId": execution_id }),
            Some(Duration::from_secs(10)),
        )
        .await?;
    Ok(())
}

fn spawn_spec(
    execution_id: &str,
    _admin_host: &str,
    _admin_port: u16,
    timeout_ms: Option<u64>,
) -> Result<WorkerSpawnSpec, String> {
    #[cfg(test)]
    if let Some(spec) = TEST_REMOTE_EXECUTION_SPAWN_SPEC.lock().take() {
        return Ok(spec);
    }
    let executable = std::env::current_exe()
        .map_err(|error| format!("resolve Remote Execution worker executable: {error}"))?;
    let data_dir = bifrost_storage::data_dir();
    let mut spec = WorkerSpawnSpec::new(
        format!("remote_execution:{execution_id}"),
        WorkerKind::RemoteExecution,
        executable,
        vec![
            "auxiliary-worker".to_string(),
            "--kind".to_string(),
            "remote_execution".to_string(),
            "--data-dir".to_string(),
            data_dir.display().to_string(),
            "--admin-host".to_string(),
            "127.0.0.1".to_string(),
            "--admin-port".to_string(),
            "0".to_string(),
        ],
    );
    spec.env
        .insert(REMOTE_EXECUTION_PARENT_ENV.to_string(), "0".to_string());
    spec.env_remove
        .extend(REMOTE_PARENT_SECRETS.map(str::to_owned));
    spec.max_concurrency = 8;
    spec.max_queue_depth = 64;
    spec.startup_timeout = Duration::from_secs(15);
    spec.request_timeout = Duration::from_millis(
        timeout_ms
            .unwrap_or(120_000)
            .clamp(1_000, 24 * 60 * 60 * 1_000)
            .saturating_add(30_000),
    );
    spec.queue_wait_timeout = Duration::from_secs(10);
    spec.heartbeat_timeout = Duration::from_secs(45);
    spec.stderr_path =
        Some(remote_execution_runtime_root().join(format!("{execution_id}.stderr.log")));
    Ok(spec)
}

fn remote_execution_runtime_root() -> PathBuf {
    bifrost_storage::data_dir()
        .join("runtime")
        .join("workers")
        .join("remote-execution")
}

pub fn run_remote_execution_worker_stdio(
    _admin_host: &str,
    _admin_port: u16,
) -> Result<(), String> {
    // Shell execution workers never receive the Admin listener coordinates.
    // Non-shell commands are executed by the authorized main-process broker.
    let admin_host = "127.0.0.1".to_string();
    let admin_port = 0;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("bifrost-remote-execution-worker")
        .build()
        .map_err(|error| format!("build Remote Execution worker runtime: {error}"))?;
    runtime.block_on(async move {
        let state = Arc::new(RemoteExecutionRuntime::default());
        run_worker_stdio(
            WorkerKind::RemoteExecution,
            vec![
                "remote_execution.prepare".to_string(),
                "remote_execution.run".to_string(),
                "remote_execution.stdin".to_string(),
                "remote_execution.stdin_close".to_string(),
            ],
            move |frame, context| {
                let state = state.clone();
                let admin_host = admin_host.clone();
                async move {
                    handle_worker_frame(frame, context, state, &admin_host, admin_port).await
                }
            },
        )
        .await
    })
}

async fn handle_worker_frame(
    frame: ParentFrame,
    context: Arc<WorkerStdioContext>,
    state: Arc<RemoteExecutionRuntime>,
    admin_host: &str,
    admin_port: u16,
) -> Result<(), String> {
    match frame {
        ParentFrame::Request { request } => match request.operation.as_str() {
            "remote_execution.prepare" => {
                let payload: ExecutionIdPayload = serde_json::from_value(request.payload)
                    .map_err(|error| format!("parse execution prepare payload: {error}"))?;
                validate_execution_id(&payload.execution_id)?;
                let (sender, receiver) = mpsc::channel(REMOTE_EXECUTION_INPUT_QUEUE);
                state.inputs.lock().await.insert(
                    payload.execution_id,
                    PreparedInput {
                        sender: Some(sender),
                        receiver: Some(receiver),
                    },
                );
                context
                    .response(
                        request.request_id,
                        Ok(serde_json::json!({ "prepared": true })),
                    )
                    .await;
            }
            "remote_execution.stdin" => {
                let payload: ExecutionInputPayload = serde_json::from_value(request.payload)
                    .map_err(|error| format!("parse execution stdin payload: {error}"))?;
                validate_execution_id(&payload.execution_id)?;
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(payload.data_base64)
                    .map_err(|error| format!("decode execution stdin: {error}"))?;
                if bytes.len() > REMOTE_EXECUTION_INPUT_CHUNK_BYTES {
                    return Err("remote execution stdin chunk exceeds hard limit".to_string());
                }
                let sender = state
                    .inputs
                    .lock()
                    .await
                    .get(&payload.execution_id)
                    .and_then(|input| input.sender.clone())
                    .ok_or_else(|| "remote execution stdin is not prepared".to_string())?;
                tokio::time::timeout(Duration::from_secs(5), sender.send(bytes))
                    .await
                    .map_err(|_| "remote execution stdin queue timeout".to_string())?
                    .map_err(|_| "remote execution stdin is closed".to_string())?;
                context
                    .response(
                        request.request_id,
                        Ok(serde_json::json!({ "accepted": true })),
                    )
                    .await;
            }
            "remote_execution.stdin_close" => {
                let payload: ExecutionIdPayload = serde_json::from_value(request.payload)
                    .map_err(|error| format!("parse execution close payload: {error}"))?;
                validate_execution_id(&payload.execution_id)?;
                if let Some(input) = state.inputs.lock().await.get_mut(&payload.execution_id) {
                    input.sender = None;
                }
                context
                    .response(
                        request.request_id,
                        Ok(serde_json::json!({ "closed": true })),
                    )
                    .await;
            }
            "remote_execution.run" => {
                let execution_id = request
                    .job_id
                    .clone()
                    .ok_or_else(|| "remote execution run requires job id".to_string())?;
                validate_execution_id(&execution_id)?;
                let envelope: RemoteExecutionEnvelope = serde_json::from_value(request.payload)
                    .map_err(|error| format!("parse remote execution request: {error}"))?;
                let receiver = state
                    .inputs
                    .lock()
                    .await
                    .get_mut(&execution_id)
                    .and_then(|input| input.receiver.take())
                    .ok_or_else(|| "remote execution input is not prepared".to_string())?;
                let executor = RemoteInvokeExecutor::new(admin_host, admin_port);
                let event_context = context.clone();
                let event_request_id = request.request_id.clone();
                let event_execution_id = execution_id.clone();
                let result = executor
                    .execute_with_stdout_sink(&envelope.into_command(), Some(receiver), move |chunk| {
                        let context = event_context.clone();
                        let request_id = event_request_id.clone();
                        let execution_id = event_execution_id.clone();
                        async move {
                            for part in chunk.chunks(REMOTE_EXECUTION_CHUNK_BYTES) {
                                context
                                    .event(WorkerEvent {
                                        request_id: Some(request_id.clone()),
                                        job_id: Some(execution_id.clone()),
                                        event: REMOTE_EXECUTION_EVENT.to_string(),
                                        payload: serde_json::json!({
                                            "dataBase64": base64::engine::general_purpose::STANDARD.encode(part),
                                        }),
                                    })
                                    .await;
                            }
                            Ok(())
                        }
                    })
                    .await
                    .map_err(|error| error.to_string());
                state.inputs.lock().await.remove(&execution_id);
                context
                    .response(
                        request.request_id,
                        result.and_then(|response| {
                            serde_json::to_value(response).map_err(|error| {
                                format!("serialize remote execution response: {error}")
                            })
                        }),
                    )
                    .await;
            }
            other => return Err(format!("unsupported Remote Execution operation '{other}'")),
        },
        ParentFrame::Cancel { job_id, .. } => {
            if let Some(job_id) = job_id {
                state.inputs.lock().await.remove(&job_id);
            }
        }
        ParentFrame::Shutdown { .. } => {
            state.inputs.lock().await.clear();
        }
        ParentFrame::ConfigApply { request_id, .. } => {
            context
                .response(
                    request_id,
                    Err("Remote Execution worker has no mutable configuration".to_string()),
                )
                .await;
        }
        ParentFrame::Ping { .. } => {}
    }
    Ok(())
}

fn validate_execution_id(value: &str) -> Result<(), String> {
    if value.len() > 128
        || value.is_empty()
        || !value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
    {
        return Err("invalid remote execution id".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests;
