use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write as StdWrite;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command as StdCommand;
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fs2::FileExt;
use parking_lot::RwLock;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{sleep, timeout};

use bifrost_agent::{PlanStep, PlanStepStatus};
use bifrost_core::EXTERNAL_CLI_WORKER_ENV;

mod concurrency_pool;
pub use concurrency_pool::{
    build_queue_waiting_progress_event, external_cli_chat_max_concurrency_hint,
    external_cli_pool_for_session, external_cli_pool_kind_for_session,
    external_cli_queue_priority_for_request, infer_queue_priority_from_session_key,
    parse_queue_waiting_event, set_external_cli_chat_max_concurrency,
    set_external_cli_queue_priority, sync_provider_chat_max_concurrency,
    ExternalCliConcurrencyPool, ExternalCliPoolKind, ExternalCliPoolPermit,
    ExternalCliPoolSnapshot, ExternalCliQueuePriority, ExternalCliQueueWaitingInfo,
    DEFAULT_EXTERNAL_CLI_MAX_QUEUE_SIZE, DEFAULT_EXTERNAL_CLI_OWNER_RESERVED_SLOTS,
    DEFAULT_EXTERNAL_CLI_QUEUE_NOTICE_DELAY_SECS, EXTERNAL_CLI_CANCELLED_WHILE_QUEUED_ERROR,
    EXTERNAL_CLI_GUIDE_SESSION_QUEUED_REASON,
};

mod local_sessions;
#[cfg(test)]
pub(crate) use local_sessions::local_session_test_env_lock;
pub use local_sessions::{
    discover_local_sessions, execute_local_session_resume_command, format_local_session_list,
    parse_external_cli_resume_slash_command, persist_local_session_selection,
    resolve_local_session, supports_external_cli_resume_slash, ExternalCliResumeSlashCommand,
    LocalExternalSession, LocalSessionSelectionContext,
};

/// Retired adapter names must never fall through to custom CLI execution.
pub fn validate_supported_adapter(adapter: &str) -> Result<(), String> {
    if let Some(runner_id) = adapter.strip_prefix("missing_runner:") {
        return Err(format!("Runner '{runner_id}' does not exist. Select and configure a supported Runner explicitly; no provider was selected automatically."));
    }
    let name = adapter.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    if matches!(
        name.as_str(),
        "chatgpt_web" | "gpt_web" | "chatgptweb" | "gptweb"
    ) {
        return Err("ChatGPT Web Runner has been removed and is no longer supported. Select and configure another Runner explicitly; existing sessions, credentials and browser profiles are preserved. No provider was selected automatically.".to_string());
    }
    Ok(())
}

const DEFAULT_RUNTIME: &str = "external_cli";
const DEFAULT_ADAPTER: &str = "codex";
pub const CODEX_FAST_SERVICE_TIER: &str = "fast";
pub const CODEX_STANDARD_SERVICE_TIER: &str = "default";
pub const TRAEX_ADAPTER: &str = "traex";
pub const DEFAULT_CODEX_RUNNER_ID: &str = "Codex";
pub const DEFAULT_TRAEX_RUNNER_ID: &str = "Traex";
pub const CLAUDE_CODE_ADAPTER: &str = "claude_code";
pub const DEFAULT_CLAUDE_CODE_RUNNER_ID: &str = "Claude-Code";
const LEGACY_CLAUDE_CODE_RUNNER_ID: &str = "Claude Code";
const LEGACY_TRAEX_RUNNER_ALIAS: &str = concat!("tre", "ex");
const CONFIG_FILENAME: &str = "im_gateway_external_cli_agent.json";
const CONFIG_VERSION: u32 = 2;
const WORKER_PROTOCOL_VERSION: u32 = 3;
const EXTERNAL_CLI_WORKER_BOOTSTRAP_PROTOCOL_ENV: &str =
    "BIFROST_EXTERNAL_CLI_WORKER_BOOTSTRAP_PROTOCOL";
const EXTERNAL_CLI_WORKER_BOOTSTRAP_RUNS_ROOT_ENV: &str =
    "BIFROST_EXTERNAL_CLI_WORKER_BOOTSTRAP_RUNS_ROOT";
const EXTERNAL_CLI_WORKER_BOOTSTRAP_REQUEST_PATH_ENV: &str =
    "BIFROST_EXTERNAL_CLI_WORKER_BOOTSTRAP_REQUEST_PATH";
#[cfg(test)]
const TEST_EXTERNAL_CLI_WORKER_EXECUTABLE_ENV: &str = "BIFROST_TEST_EXTERNAL_CLI_WORKER_EXECUTABLE";
#[cfg(test)]
const TEST_EXTERNAL_CLI_WORKER_FORCE_ENV_BOOTSTRAP_ENV: &str =
    "BIFROST_TEST_EXTERNAL_CLI_WORKER_FORCE_ENV_BOOTSTRAP";
#[cfg(test)]
const TEST_EXTERNAL_CLI_WORKER_STOP_OUTCOME_ENV: &str =
    "BIFROST_TEST_EXTERNAL_CLI_WORKER_STOP_OUTCOME";
#[cfg(test)]
const TEST_EXTERNAL_CLI_PARENT_STOP_WRITE_FAILURE_ENV: &str =
    "BIFROST_TEST_EXTERNAL_CLI_PARENT_STOP_WRITE_FAILURE";
const MAX_EXTERNAL_RUNNER_ATTACHMENTS_PER_MESSAGE: usize = 6;
const MAX_PENDING_EXTERNAL_GUIDES: usize = 32;
const WORKER_TRANSPORT_STOP_GRACE_MS: u64 = 1_500;
const WORKER_STOP_GRACE_MS: u64 = 3_000;
const WORKER_SESSION_LOCK_STRIPES: usize = 64;
const CLI_VERSION_DETECTION_TIMEOUT_SECS: u64 = 10;
const MAX_CAPTURED_STREAM_BYTES: usize = 4 * 1024;
// Worker stderr is useful for diagnosing startup and protocol failures, but it
// can include tool output. Keep the user-facing diagnostic short and bounded.
const MAX_CAPTURED_WORKER_STDERR_BYTES: usize = 4 * 1024;
const MAX_CAPTURED_EVENTS: usize = 512;
const MAX_PERSISTED_PROGRESS_TITLE_BYTES: usize = 128;
const MAX_PERSISTED_PROGRESS_RAW_STRING_BYTES: usize = 256;
const MAX_RETAINED_RUNS: usize = 64;
const MAX_RETAINED_RUN_BYTES: u64 = 256 * 1024 * 1024;
const EXTERNAL_CLI_RUN_LOCK_FILE: &str = ".active.lock";
const EXTERNAL_CLI_WORKER_MAX_FRAME_BYTES: usize = 1024 * 1024;
const EXTERNAL_CLI_TEE_BUFFER_BYTES: usize = 64 * 1024;
const EXTERNAL_CLI_WORKER_REQUEST_MAX_BYTES: u64 = 384 * 1024 * 1024;
const EXTERNAL_CLI_WORKER_RESULT_MAX_BYTES: u64 = 64 * 1024 * 1024;
const EXTERNAL_CLI_WORKER_LOG_MAX_BYTES: u64 = 10 * 1024 * 1024;
// Four External CLI jobs may run concurrently. Keep the two command streams
// below the shared 256 MiB retained-run budget even before pruning runs.
const EXTERNAL_CLI_COMMAND_LOG_MAX_BYTES: u64 = 32 * 1024 * 1024;
const EXTERNAL_CLI_WORKER_PROGRESS_CONTENT_BYTES: usize = 16 * 1024;
const EXTERNAL_CLI_WORKER_PROGRESS_TITLE_BYTES: usize = 1024;
const EXTERNAL_CLI_WORKER_HEARTBEAT_INTERVAL_SECS: u64 = 10;
const EXTERNAL_CLI_WORKER_HEARTBEAT_TIMEOUT_SECS: u64 = 45;
// Preserve cross-session parallelism from the legacy in-process runtime while
// keeping the isolated worker fan-out bounded. A single global slot lets one
// long-running agent block every unrelated IM conversation.
const DEFAULT_EXTERNAL_CLI_MAX_CONCURRENCY: usize = 4;
const DEFAULT_EXTERNAL_CLI_WORKER_MAX_CONCURRENCY: usize = 16;
pub const EXTERNAL_CLI_PROGRESS_CHANNEL_CAPACITY: usize = 256;
const CODEX_WEEKLY_WINDOW_MINUTES: u64 = 7 * 24 * 60;
#[cfg(unix)]
const PROCESS_KILL_GRACE_MS: u64 = 250;

static ACTIVE_RUNS: once_cell::sync::Lazy<dashmap::DashMap<String, u32>> =
    once_cell::sync::Lazy::new(dashmap::DashMap::new);
static ACTIVE_SESSIONS: once_cell::sync::Lazy<dashmap::DashMap<String, String>> =
    once_cell::sync::Lazy::new(dashmap::DashMap::new);
static ACTIVE_WORKER_SESSIONS: once_cell::sync::Lazy<
    dashmap::DashMap<String, ExternalCliWorkerControlHandle>,
> = once_cell::sync::Lazy::new(dashmap::DashMap::new);
#[cfg(test)]
static EXTERNAL_CLI_TEST_ENV_LOCK: once_cell::sync::Lazy<tokio::sync::Mutex<()>> =
    once_cell::sync::Lazy::new(|| tokio::sync::Mutex::new(()));
static QUEUED_WORKER_SESSIONS: once_cell::sync::Lazy<
    dashmap::DashMap<String, QueuedExternalCliWorkerControl>,
> = once_cell::sync::Lazy::new(dashmap::DashMap::new);

static ACTIVE_WORKERS: once_cell::sync::Lazy<
    dashmap::DashMap<u32, mpsc::UnboundedSender<oneshot::Sender<()>>>,
> = once_cell::sync::Lazy::new(dashmap::DashMap::new);
static WORKER_SESSION_LOCKS: once_cell::sync::Lazy<Vec<tokio::sync::Mutex<()>>> =
    once_cell::sync::Lazy::new(|| {
        (0..WORKER_SESSION_LOCK_STRIPES)
            .map(|_| tokio::sync::Mutex::new(()))
            .collect()
    });

#[derive(Clone)]
struct ExternalCliWorkerControlHandle {
    pid: u32,
    stop_tx: mpsc::UnboundedSender<oneshot::Sender<()>>,
    guide_tx: tokio::sync::mpsc::Sender<ExternalCliWorkerGuideRequest>,
    model_tx: tokio::sync::mpsc::Sender<ExternalCliWorkerModelUpdateRequest>,
}

#[derive(Clone)]
struct QueuedExternalCliWorkerControl {
    queue_id: String,
    cancel_tx: watch::Sender<bool>,
}

struct QueuedExternalCliWorkerGuard {
    session_key: Option<String>,
    queue_id: String,
}

impl Drop for QueuedExternalCliWorkerGuard {
    fn drop(&mut self) {
        let Some(session_key) = self.session_key.as_deref() else {
            return;
        };
        QUEUED_WORKER_SESSIONS.remove_if(session_key, |_, entry| entry.queue_id == self.queue_id);
    }
}

struct ActiveWorkerRegistration {
    pid: u32,
    session_key: Option<String>,
    stop_tx: mpsc::UnboundedSender<oneshot::Sender<()>>,
}

fn active_worker_is_owned(pid: u32, stop_tx: &mpsc::UnboundedSender<oneshot::Sender<()>>) -> bool {
    ACTIVE_WORKERS
        .get(&pid)
        .is_some_and(|current| current.same_channel(stop_tx))
}

fn remove_active_worker_if_owned(
    pid: u32,
    stop_tx: &mpsc::UnboundedSender<oneshot::Sender<()>>,
) -> bool {
    ACTIVE_WORKERS
        .remove_if(&pid, |_, current| current.same_channel(stop_tx))
        .is_some()
}

impl Drop for ActiveWorkerRegistration {
    fn drop(&mut self) {
        remove_active_worker_if_owned(self.pid, &self.stop_tx);
        if let Some(session_key) = self.session_key.as_deref() {
            ACTIVE_WORKER_SESSIONS.remove_if(session_key, |_, handle| {
                handle.pid == self.pid && handle.stop_tx.same_channel(&self.stop_tx)
            });
        }
    }
}

struct ExternalCliWorkerGuideRequest {
    guide_id: String,
    message: String,
    ack_tx: oneshot::Sender<ExternalCliGuideResult>,
}

struct ExternalCliWorkerModelUpdateRequest {
    update_id: String,
    model: Option<String>,
    ack_tx: oneshot::Sender<ExternalCliModelUpdateResult>,
}

#[cfg(test)]
pub(crate) async fn external_cli_test_env_lock() -> tokio::sync::MutexGuard<'static, ()> {
    EXTERNAL_CLI_TEST_ENV_LOCK.lock().await
}

#[cfg(test)]
pub(crate) struct TestActiveGuideSession {
    session_key: String,
    guide_tx: tokio::sync::mpsc::Sender<ExternalCliWorkerGuideRequest>,
    guide_rx: tokio::sync::mpsc::Receiver<ExternalCliWorkerGuideRequest>,
}

#[cfg(test)]
pub(crate) struct TestActiveModelSession {
    session_key: String,
    model_tx: tokio::sync::mpsc::Sender<ExternalCliWorkerModelUpdateRequest>,
    model_rx: tokio::sync::mpsc::Receiver<ExternalCliWorkerModelUpdateRequest>,
}

#[cfg(test)]
impl TestActiveModelSession {
    pub(crate) async fn respond_next(&mut self, accepted: bool) -> Result<Option<String>, String> {
        let request = self
            .model_rx
            .recv()
            .await
            .ok_or_else(|| "test model request channel closed".to_string())?;
        let model = request.model.clone();
        request
            .ack_tx
            .send(ExternalCliModelUpdateResult {
                update_id: request.update_id,
                model: request.model,
                accepted,
                thread_id: accepted.then(|| "test-thread".to_string()),
                reason: (!accepted).then(|| "test rejection".to_string()),
            })
            .map_err(|_| "test model response receiver closed".to_string())?;
        Ok(model)
    }
}

#[cfg(test)]
impl Drop for TestActiveModelSession {
    fn drop(&mut self) {
        ACTIVE_WORKER_SESSIONS.remove_if(&self.session_key, |_, handle| {
            handle.model_tx.same_channel(&self.model_tx)
        });
    }
}

#[cfg(test)]
pub(crate) fn install_test_active_model_session(session_key: &str) -> TestActiveModelSession {
    let (guide_tx, _guide_rx) = tokio::sync::mpsc::channel(1);
    let (model_tx, model_rx) = tokio::sync::mpsc::channel(1);
    let (stop_tx, _stop_rx) = tokio::sync::mpsc::unbounded_channel();
    ACTIVE_WORKER_SESSIONS.insert(
        session_key.to_string(),
        ExternalCliWorkerControlHandle {
            pid: 1,
            stop_tx,
            guide_tx,
            model_tx: model_tx.clone(),
        },
    );
    TestActiveModelSession {
        session_key: session_key.to_string(),
        model_tx,
        model_rx,
    }
}

#[cfg(test)]
impl TestActiveGuideSession {
    pub(crate) async fn respond_next(
        &mut self,
        accepted: bool,
    ) -> Result<(String, String), String> {
        let request = self
            .guide_rx
            .recv()
            .await
            .ok_or_else(|| "test guide request channel closed".to_string())?;
        let guide_id = request.guide_id.clone();
        let message = request.message.clone();
        request
            .ack_tx
            .send(ExternalCliGuideResult {
                guide_id: request.guide_id,
                accepted,
                thread_id: accepted.then(|| "test-thread".to_string()),
                turn_id: accepted.then(|| "test-turn".to_string()),
                reason: (!accepted).then(|| "test rejection".to_string()),
            })
            .map_err(|_| "test guide response receiver closed".to_string())?;
        Ok((guide_id, message))
    }
}

#[cfg(test)]
impl Drop for TestActiveGuideSession {
    fn drop(&mut self) {
        ACTIVE_WORKER_SESSIONS.remove_if(&self.session_key, |_, handle| {
            handle.guide_tx.same_channel(&self.guide_tx)
        });
    }
}

#[cfg(test)]
pub(crate) fn install_test_active_guide_session(session_key: &str) -> TestActiveGuideSession {
    let (guide_tx, guide_rx) = tokio::sync::mpsc::channel(1);
    let (model_tx, _model_rx) = tokio::sync::mpsc::channel(1);
    let (stop_tx, _stop_rx) = tokio::sync::mpsc::unbounded_channel();
    ACTIVE_WORKER_SESSIONS.insert(
        session_key.to_string(),
        ExternalCliWorkerControlHandle {
            pid: 1,
            stop_tx,
            guide_tx: guide_tx.clone(),
            model_tx,
        },
    );
    TestActiveGuideSession {
        session_key: session_key.to_string(),
        guide_tx,
        guide_rx,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCliGuideResult {
    pub guide_id: String,
    pub accepted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCliModelUpdateResult {
    pub update_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub accepted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[cfg(test)]
pub(crate) fn terminate_process_group(pid: u32) -> Result<(), String> {
    terminate_process(pid)
}

pub async fn request_worker_session_stop(session_key: &str) -> bool {
    let session_key = session_key.trim();
    if session_key.is_empty() {
        return false;
    }
    if let Some(queued) = QUEUED_WORKER_SESSIONS.get(session_key) {
        let _ = queued.cancel_tx.send(true);
        return true;
    }
    let Some((_, handle)) = ACTIVE_WORKER_SESSIONS.remove(session_key) else {
        return false;
    };
    let (ack_tx, mut ack_rx) = oneshot::channel();
    if handle.stop_tx.send(ack_tx).is_err() {
        tracing::warn!(
            session_key,
            pid = handle.pid,
            "external_cli worker: stop receiver is gone; skipping pid termination for stale worker entry"
        );
        return false;
    }
    match tokio::time::timeout(Duration::from_millis(WORKER_STOP_GRACE_MS), &mut ack_rx).await {
        Ok(Ok(())) | Ok(Err(_)) => return true,
        Err(_) => {}
    }
    if active_worker_is_owned(handle.pid, &handle.stop_tx) {
        let _ = terminate_process(handle.pid);
    }
    true
}

pub async fn stop_all_worker_sessions() -> usize {
    let keys = QUEUED_WORKER_SESSIONS
        .iter()
        .map(|entry| entry.key().clone())
        .chain(
            ACTIVE_WORKER_SESSIONS
                .iter()
                .map(|entry| entry.key().clone()),
        )
        .collect::<HashSet<_>>();
    stop_worker_sessions(keys).await
}

async fn stop_worker_sessions(keys: HashSet<String>) -> usize {
    let mut stopped = 0;
    for key in keys {
        if request_worker_session_stop(&key).await {
            stopped += 1;
        }
    }
    stopped
}
/// Gracefully stop every isolated external-runner worker before the service
/// runtime is torn down. This registry includes sessionless direct API runs,
/// which are intentionally absent from `ACTIVE_WORKER_SESSIONS`.
pub async fn shutdown_all_active_runs() {
    let queued_entries = QUEUED_WORKER_SESSIONS
        .iter()
        .map(|entry| entry.value().cancel_tx.clone())
        .collect::<Vec<_>>();
    for cancel_tx in queued_entries {
        let _ = cancel_tx.send(true);
    }
    let workers = ACTIVE_WORKERS
        .iter()
        .map(|entry| (*entry.key(), entry.value().clone()))
        .collect::<Vec<_>>();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(WORKER_STOP_GRACE_MS);
    let mut pending = Vec::with_capacity(workers.len());

    for (pid, stop_tx) in workers {
        let (ack_tx, ack_rx) = oneshot::channel();
        if stop_tx.send(ack_tx).is_ok() {
            pending.push((pid, stop_tx, ack_rx));
        } else if active_worker_is_owned(pid, &stop_tx) {
            let _ = terminate_process(pid);
            remove_active_worker_if_owned(pid, &stop_tx);
        }
    }

    for (pid, stop_tx, ack_rx) in pending {
        if !matches!(tokio::time::timeout_at(deadline, ack_rx).await, Ok(Ok(())))
            && active_worker_is_owned(pid, &stop_tx)
        {
            tracing::warn!(
                pid,
                "external_cli worker did not stop before service shutdown; terminating"
            );
            let _ = terminate_process(pid);
        }
        remove_active_worker_if_owned(pid, &stop_tx);
    }
    ACTIVE_WORKER_SESSIONS.clear();
    kill_all_active_runs();
}

/// Returns true when an isolated external CLI runner is currently active or
/// queued in the main process for `session_key`. Because both in-process runs
/// and auxiliary-worker brokered runs register in these maps, this provides a
/// cross-process busy check for Manager callback scheduling.
pub fn is_worker_session_active(session_key: &str) -> bool {
    let key = session_key.trim();
    if key.is_empty() {
        return false;
    }
    ACTIVE_WORKER_SESSIONS.contains_key(key) || QUEUED_WORKER_SESSIONS.contains_key(key)
}

/// Returns true when `session_key` is currently waiting in the concurrency queue
/// and has not yet spawned an active external runner process.
pub fn is_worker_session_queued_only(session_key: &str) -> bool {
    let key = session_key.trim();
    if key.is_empty() {
        return false;
    }
    QUEUED_WORKER_SESSIONS.contains_key(key) && !ACTIVE_WORKER_SESSIONS.contains_key(key)
}

#[cfg(test)]
pub(crate) fn test_mark_worker_session_queued(
    session_key: &str,
) -> tokio::sync::watch::Sender<bool> {
    let (cancel_tx, _cancel_rx) = watch::channel(false);
    QUEUED_WORKER_SESSIONS.insert(
        session_key.to_string(),
        QueuedExternalCliWorkerControl {
            queue_id: format!("test-{}", uuid::Uuid::new_v4()),
            cancel_tx: cancel_tx.clone(),
        },
    );
    cancel_tx
}

#[cfg(test)]
pub(crate) fn test_clear_worker_session_queued(session_key: &str) {
    QUEUED_WORKER_SESSIONS.remove(session_key);
}

#[cfg(test)]
pub(crate) struct TestLiveGuideGuard {
    session_key: String,
}

#[cfg(test)]
impl Drop for TestLiveGuideGuard {
    fn drop(&mut self) {
        ACTIVE_WORKER_SESSIONS.remove(&self.session_key);
    }
}

#[cfg(test)]
pub(crate) fn test_register_accepting_live_guide(
    session_key: &str,
) -> (TestLiveGuideGuard, tokio::sync::mpsc::Receiver<String>) {
    let (guide_tx, mut guide_rx) = tokio::sync::mpsc::channel(4);
    let (model_tx, _model_rx) = tokio::sync::mpsc::channel(1);
    let (stop_tx, _stop_rx) = tokio::sync::mpsc::unbounded_channel();
    let (seen_tx, seen_rx) = tokio::sync::mpsc::channel(4);
    ACTIVE_WORKER_SESSIONS.insert(
        session_key.to_string(),
        ExternalCliWorkerControlHandle {
            pid: 1,
            stop_tx,
            guide_tx,
            model_tx,
        },
    );
    tokio::spawn(async move {
        while let Some(req) = guide_rx.recv().await {
            let _ = seen_tx.send(req.message.clone()).await;
            let _ = req.ack_tx.send(ExternalCliGuideResult {
                guide_id: req.guide_id,
                accepted: true,
                thread_id: Some("thr_test_steer".to_string()),
                turn_id: Some("turn_test_steer".to_string()),
                reason: None,
            });
        }
    });
    (
        TestLiveGuideGuard {
            session_key: session_key.to_string(),
        },
        seen_rx,
    )
}

pub async fn request_worker_session_guide(
    session_key: &str,
    guide_id: String,
    message: String,
) -> Result<ExternalCliGuideResult, String> {
    let session_key = session_key.trim();
    if session_key.is_empty() {
        return Err("session_key cannot be empty".to_string());
    }
    if message.trim().is_empty() {
        return Err("guide message cannot be empty".to_string());
    }
    let Some(handle) = ACTIVE_WORKER_SESSIONS
        .get(session_key)
        .map(|entry| entry.clone())
    else {
        if QUEUED_WORKER_SESSIONS.contains_key(session_key) {
            return Ok(ExternalCliGuideResult {
                guide_id,
                accepted: false,
                thread_id: None,
                turn_id: None,
                reason: Some(EXTERNAL_CLI_GUIDE_SESSION_QUEUED_REASON.to_string()),
            });
        }
        return Err(format!(
            "no active external runner for session '{session_key}'"
        ));
    };
    let (ack_tx, ack_rx) = oneshot::channel();
    handle
        .guide_tx
        .try_send(ExternalCliWorkerGuideRequest {
            guide_id,
            message,
            ack_tx,
        })
        .map_err(|error| match error {
            tokio::sync::mpsc::error::TrySendError::Full(_) => format!(
                "external runner has too many pending guide requests for session '{session_key}'"
            ),
            tokio::sync::mpsc::error::TrySendError::Closed(_) => {
                format!("external runner control channel closed for session '{session_key}'")
            }
        })?;
    timeout(Duration::from_secs(20), ack_rx)
        .await
        .map_err(|_| format!("external runner guide timed out for session '{session_key}'"))?
        .map_err(|_| format!("external runner guide response closed for session '{session_key}'"))
}

pub async fn request_worker_session_model_update(
    session_key: &str,
    model: Option<String>,
) -> Result<ExternalCliModelUpdateResult, String> {
    let session_key = session_key.trim();
    if session_key.is_empty() {
        return Err("session_key cannot be empty".to_string());
    }
    let handle = ACTIVE_WORKER_SESSIONS
        .get(session_key)
        .map(|entry| entry.clone())
        .ok_or_else(|| format!("no active external runner for session '{session_key}'"))?;
    let update_id = uuid::Uuid::new_v4().to_string();
    let (ack_tx, ack_rx) = oneshot::channel();
    handle
        .model_tx
        .try_send(ExternalCliWorkerModelUpdateRequest {
            update_id,
            model,
            ack_tx,
        })
        .map_err(|error| match error {
            tokio::sync::mpsc::error::TrySendError::Full(_) => format!(
                "external runner has too many pending model updates for session '{session_key}'"
            ),
            tokio::sync::mpsc::error::TrySendError::Closed(_) => {
                format!("external runner model control channel closed for session '{session_key}'")
            }
        })?;
    timeout(Duration::from_secs(20), ack_rx)
        .await
        .map_err(|_| format!("external runner model update timed out for session '{session_key}'"))?
        .map_err(|_| {
            format!("external runner model update response closed for session '{session_key}'")
        })
}

/// Route a live model update to the process that owns the active
/// external-runner registry. The model is persisted separately by the IM
/// command handler; this request updates the already-running native session.
pub async fn request_managed_session_model_update(
    session_key: &str,
    model: Option<String>,
) -> Result<ExternalCliModelUpdateResult, String> {
    if session_key.trim().is_empty() {
        return Err("session_key cannot be empty".to_string());
    }
    if crate::worker_runtime::im_gateway::is_im_gateway_worker_process() {
        if !crate::worker_runtime::im_broker::client_configured() {
            return Err("IM Gateway worker Agent broker is not configured".to_string());
        }
        return crate::worker_runtime::im_broker::model_update_via_main_broker(session_key, model)
            .await;
    }
    request_worker_session_model_update(session_key, model).await
}

/// Route a live guide to the process that owns the active external-runner
/// registry. In isolated IM Gateway mode the handler lives in the auxiliary
/// worker while the runner lives in the main process, so a process-local
/// registry lookup is insufficient.
pub async fn request_managed_session_guide(
    session_key: &str,
    guide_id: String,
    message: String,
) -> Result<ExternalCliGuideResult, String> {
    if session_key.trim().is_empty() {
        return Err("session_key cannot be empty".to_string());
    }
    if crate::worker_runtime::im_gateway::is_im_gateway_worker_process() {
        if !crate::worker_runtime::im_broker::client_configured() {
            return Err("IM Gateway worker Agent broker is not configured".to_string());
        }
        return crate::worker_runtime::im_broker::guide_via_main_broker(
            session_key,
            guide_id,
            message,
        )
        .await;
    }
    let rejected_guide_id = guide_id.clone();
    match request_worker_session_guide(session_key, guide_id, message).await {
        Ok(result) => Ok(result),
        Err(reason) => Ok(ExternalCliGuideResult {
            guide_id: rejected_guide_id,
            accepted: false,
            thread_id: None,
            turn_id: None,
            reason: Some(reason),
        }),
    }
}

/// Persist IM attachments in the canonical session directory and render a
/// text-only live-guide payload that every steerable external runner can
/// consume. The runner receives absolute local paths instead of base64 image
/// data because the live guide transports currently expose text input only.
pub(crate) async fn prepare_live_guide_prompt(
    session_key: &str,
    guide_id: &str,
    message: &str,
    images: &[bifrost_agent::ChatImageInput],
    files: &[ExternalCliFileInput],
) -> Result<String, String> {
    let session_key = session_key.trim();
    if session_key.is_empty() {
        return Err("session_key cannot be empty".to_string());
    }
    let guide_id = guide_id.trim();
    if !matches!(
        Path::new(guide_id)
            .components()
            .collect::<Vec<_>>()
            .as_slice(),
        [std::path::Component::Normal(_)]
    ) {
        return Err("guide_id must be a safe path component".to_string());
    }

    let history_path = bifrost_agent::persistence::canonical_conversation_path(
        &bifrost_agent::config::agent_home_dir(),
        session_key,
    );
    let session_dir = history_path
        .parent()
        .ok_or_else(|| "canonical session history path has no parent".to_string())?;
    let session_stem = history_path
        .file_stem()
        .ok_or_else(|| "canonical session history path has no file stem".to_string())?;
    let attachment_base = session_dir.join("attachments").join(session_stem);
    let request = ExternalCliRunRequest {
        message: message.trim().to_string(),
        images: images
            .iter()
            .filter(|image| !image.data.trim().is_empty())
            .map(|image| ExternalCliImageInput {
                mime_type: image.mime_type.clone(),
                data: image.data.clone(),
                name: None,
            })
            .collect(),
        files: files.to_vec(),
        operation: default_operation(),
        params: serde_json::json!({
            "attachmentBaseDir": attachment_base.display().to_string(),
        }),
        provider_id: None,
        runner_id: None,
        session_key: Some(session_key.to_string()),
        runtime: default_runtime(),
        adapter: default_adapter(),
        work_dir: None,
        instructions: None,
        adapter_config: ExternalCliAdapterConfig::default(),
        allow_work_dirs: Vec::new(),
        inject_bifrost_tools: false,
        skill_paths: Vec::new(),
    };
    let guide_dir = Path::new(guide_id);
    let saved_images = save_image_attachments(guide_dir, &request).await?;
    let saved_files = save_file_attachments(guide_dir, &request).await?;
    build_prompt(&request, &saved_images, &saved_files).await
}

pub(crate) async fn request_local_managed_session_stop(
    runs_root: &Path,
    session_key: &str,
) -> bool {
    let worker_stopped = request_worker_session_stop(session_key).await;
    let legacy_stopped = request_session_stop(runs_root, session_key).await.is_ok();
    worker_stopped || legacy_stopped
}

/// Stop every supported runner implementation for an IM session in the
/// process that owns it. This covers isolated external CLI workers, the legacy
/// in-process protocol registry.
pub async fn request_managed_session_stop(
    runs_root: impl AsRef<Path>,
    session_key: &str,
) -> Result<bool, String> {
    let session_key = session_key.trim();
    if session_key.is_empty() {
        return Err("session_key cannot be empty".to_string());
    }
    if crate::worker_runtime::im_gateway::is_im_gateway_worker_process() {
        if !crate::worker_runtime::im_broker::client_configured() {
            return Err("IM Gateway worker Agent broker is not configured".to_string());
        }
        return crate::worker_runtime::im_broker::stop_via_main_broker(
            runs_root.as_ref(),
            session_key,
        )
        .await;
    }
    Ok(request_local_managed_session_stop(runs_root.as_ref(), session_key).await)
}

pub fn run_worker_stdio() -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("bifrost-external-runner-worker")
        .build()
        .map_err(|error| format!("build external runner worker runtime failed: {error}"))?;
    runtime.block_on(run_worker_stdio_async())
}

async fn run_worker_stdio_async() -> Result<(), String> {
    let mut stdin = std::io::BufReader::new(std::io::stdin());
    let request = match external_cli_worker_bootstrap_from_environment()? {
        Some(request) => request,
        None => read_external_cli_worker_stdin_bootstrap(&mut stdin)?,
    };
    if request.protocol_version != WORKER_PROTOCOL_VERSION {
        return Err(format!(
            "unsupported external runner worker protocol version {}",
            request.protocol_version
        ));
    }
    let request_path = validate_external_cli_worker_runtime_path(
        &request.request_path,
        &external_cli_worker_request_dir(),
    )?;
    let request_file = read_external_cli_worker_json::<ExternalCliWorkerRequestFile>(
        &request_path,
        EXTERNAL_CLI_WORKER_REQUEST_MAX_BYTES,
    );
    let _ = std::fs::remove_file(&request_path);
    let request_file = request_file?;
    let runs_root = request.runs_root.clone();
    let run_request = request_file.request;
    let (command_tx, command_rx) =
        tokio::sync::mpsc::channel::<ExternalCliWorkerCommand>(MAX_PENDING_EXTERNAL_GUIDES + 2);
    std::thread::spawn(move || {
        while let Ok(Some(line)) = crate::worker_runtime::read_limited_sync_line(
            &mut stdin,
            EXTERNAL_CLI_WORKER_MAX_FRAME_BYTES,
        ) {
            let Ok(command) = serde_json::from_str::<ExternalCliWorkerCommand>(&line) else {
                continue;
            };
            let should_stop = matches!(command, ExternalCliWorkerCommand::Stop);
            if command_tx.blocking_send(command).is_err() || should_stop {
                break;
            }
        }
    });
    let (event_tx, mut event_rx) = mpsc::channel::<ExternalCliWorkerEvent>(128);
    let event_writer = std::thread::spawn(move || {
        while let Some(event) = event_rx.blocking_recv() {
            if send_external_cli_worker_event(&event).is_err() {
                break;
            }
        }
    });
    let result =
        run_worker_request(PathBuf::from(runs_root), run_request, command_rx, event_tx).await;
    event_writer
        .join()
        .map_err(|_| "external runner worker event writer panicked".to_string())?;
    result
}

fn read_external_cli_worker_stdin_bootstrap(
    stdin: &mut impl std::io::BufRead,
) -> Result<Box<ExternalCliWorkerRunRequest>, String> {
    let Some(first_line) =
        crate::worker_runtime::read_limited_sync_line(stdin, EXTERNAL_CLI_WORKER_MAX_FRAME_BYTES)
            .map_err(|error| format!("read external runner worker command failed: {error}"))?
    else {
        return Err("external runner worker expected a run command".to_string());
    };
    let ExternalCliWorkerCommand::Run { request } = serde_json::from_str(&first_line)
        .map_err(|error| format!("parse external runner worker command failed: {error}"))?
    else {
        return Err("external runner worker first command must be run".to_string());
    };
    Ok(request)
}

fn external_cli_worker_bootstrap_from_environment(
) -> Result<Option<Box<ExternalCliWorkerRunRequest>>, String> {
    let protocol = std::env::var_os(EXTERNAL_CLI_WORKER_BOOTSTRAP_PROTOCOL_ENV);
    let runs_root = std::env::var_os(EXTERNAL_CLI_WORKER_BOOTSTRAP_RUNS_ROOT_ENV);
    let request_path = std::env::var_os(EXTERNAL_CLI_WORKER_BOOTSTRAP_REQUEST_PATH_ENV);
    if protocol.is_none() && runs_root.is_none() && request_path.is_none() {
        return Ok(None);
    }
    let protocol = protocol.ok_or_else(|| {
        format!("{EXTERNAL_CLI_WORKER_BOOTSTRAP_PROTOCOL_ENV} is required for external runner worker bootstrap")
    })?;
    let protocol = protocol
        .to_str()
        .ok_or_else(|| "external runner worker bootstrap protocol is not valid UTF-8".to_string())?
        .parse::<u32>()
        .map_err(|error| format!("parse external runner worker bootstrap protocol: {error}"))?;
    let runs_root = runs_root.ok_or_else(|| {
        format!("{EXTERNAL_CLI_WORKER_BOOTSTRAP_RUNS_ROOT_ENV} is required for external runner worker bootstrap")
    })?;
    let request_path = request_path.ok_or_else(|| {
        format!("{EXTERNAL_CLI_WORKER_BOOTSTRAP_REQUEST_PATH_ENV} is required for external runner worker bootstrap")
    })?;
    Ok(Some(Box::new(ExternalCliWorkerRunRequest {
        protocol_version: protocol,
        runs_root: PathBuf::from(runs_root).display().to_string(),
        request_path: PathBuf::from(request_path),
    })))
}

async fn run_worker_request(
    runs_root: PathBuf,
    run_request: ExternalCliRunRequest,
    mut command_rx: mpsc::Receiver<ExternalCliWorkerCommand>,
    event_tx: mpsc::Sender<ExternalCliWorkerEvent>,
) -> Result<(), String> {
    queue_external_cli_worker_event(
        &event_tx,
        ExternalCliWorkerEvent::Started {
            session_key: run_request.session_key.clone(),
            pid: std::process::id(),
        },
    )
    .await?;
    let session_key = run_request.session_key.clone().unwrap_or_default();
    let supports_live_guide = app_server::resolved_transport(&run_request)
        .is_ok_and(ExternalCliTransport::supports_live_guide);
    let supports_live_model = app_server::resolved_transport(&run_request)
        .is_ok_and(ExternalCliTransport::supports_live_model);
    let runtime = ExternalCliRuntime::new(runs_root.clone());
    let (progress_tx, mut progress_rx) = mpsc::channel(EXTERNAL_CLI_PROGRESS_CHANNEL_CAPACITY);
    let run = tokio::spawn(async move {
        runtime
            .run_in_current_process_with_progress(run_request, Some(progress_tx))
            .await
    });
    tokio::pin!(run);
    let mut heartbeat = tokio::time::interval(Duration::from_secs(
        EXTERNAL_CLI_WORKER_HEARTBEAT_INTERVAL_SECS,
    ));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut progress_open = true;
    let mut stop_requested = false;
    let mut stop_deadline = Box::pin(sleep(Duration::from_secs(365 * 24 * 60 * 60)));
    let mut command_open = true;
    let final_event = loop {
        tokio::select! {
            progress = progress_rx.recv(), if progress_open => {
                match progress {
                    Some(event) => {
                        let _ = event_tx.try_send(ExternalCliWorkerEvent::Progress {
                            event: compact_external_cli_worker_progress(event),
                        });
                    }
                    None => progress_open = false,
                }
            }
            _ = heartbeat.tick() => {
                let _ = event_tx.try_send(ExternalCliWorkerEvent::Heartbeat {
                    timestamp_ms: now_ms(),
                });
            }
            command = command_rx.recv(), if command_open => {
                if command.is_none() {
                    // The parent closes worker stdin after sending Stop. Disable
                    // this branch after EOF so the grace-period timer is not
                    // starved by an always-ready closed receiver.
                    command_open = false;
                }
                match command {
                    Some(ExternalCliWorkerCommand::Stop) | None => {
                        if stop_requested {
                            continue;
                        }
                        let native_stop_registered = request_native_worker_stop(
                            &runs_root, &session_key, &run,
                        ).await;
                        if native_stop_registered {
                            let grace = Duration::from_millis(WORKER_TRANSPORT_STOP_GRACE_MS);
                            stop_deadline.as_mut().reset(tokio::time::Instant::now() + grace);
                            stop_requested = true;
                        } else {
                            break abort_worker_run(&run);
                        }
                    }
                    Some(ExternalCliWorkerCommand::Guide { guide_id, message }) => {
                        let result = if supports_live_guide {
                            live_guide::request_session_guide(
                                &session_key,
                                guide_id,
                                message,
                            )
                            .await
                        } else {
                            ExternalCliGuideResult {
                                guide_id,
                                accepted: false,
                                thread_id: None,
                                turn_id: None,
                                reason: Some(
                                    "active runner uses exec transport and cannot steer the current turn"
                                        .to_string(),
                                ),
                            }
                        };
                        queue_external_cli_worker_event(
                            &event_tx,
                            ExternalCliWorkerEvent::GuideResult { result },
                        )
                        .await?;
                    }
                    Some(ExternalCliWorkerCommand::ModelUpdate { update_id, model }) => {
                        let result = if supports_live_model {
                            live_model::request_session_model_update(
                                &session_key,
                                update_id,
                                model,
                            )
                            .await
                        } else {
                            live_model::rejected_model_update(
                                update_id,
                                model,
                                None,
                                "active runner uses exec transport and cannot update its model"
                                    .to_string(),
                            )
                        };
                        queue_external_cli_worker_event(
                            &event_tx,
                            ExternalCliWorkerEvent::ModelUpdateResult { result },
                        )
                        .await?;
                    }
                    Some(ExternalCliWorkerCommand::Run { .. }) => {}
                }
            }
            result = &mut run => {
                break match result {
                    Ok(Ok(result)) => {
                        while let Ok(event) = progress_rx.try_recv() {
                            let _ = event_tx.try_send(ExternalCliWorkerEvent::Progress {
                                event: compact_external_cli_worker_progress(event),
                            });
                        }
                        let result_path = external_cli_worker_result_dir()
                            .join(format!("result-{}.json", uuid::Uuid::new_v4()));
                        write_external_cli_worker_result(&result_path, result)?;
                        ExternalCliWorkerEvent::Finished {
                            result: ExternalCliWorkerResultReference { result_path },
                        }
                    },
                    Ok(Err(error)) => ExternalCliWorkerEvent::Failed {
                        error: truncate_utf8_bytes(&error, EXTERNAL_CLI_WORKER_PROGRESS_CONTENT_BYTES),
                    },
                    Err(error) if error.is_cancelled() => ExternalCliWorkerEvent::Stopped,
                    Err(error) => ExternalCliWorkerEvent::Failed {
                        error: truncate_utf8_bytes(
                            &format!("external runner worker task failed: {error}"),
                            EXTERNAL_CLI_WORKER_PROGRESS_CONTENT_BYTES,
                        ),
                    },
                };
            }
            _ = &mut stop_deadline, if stop_requested => {
                break abort_worker_run(&run);
            }
        }
    };
    queue_external_cli_worker_event(&event_tx, final_event).await?;
    Ok(())
}
async fn request_native_worker_stop(
    runs_root: &Path,
    session_key: &str,
    run: &tokio::task::JoinHandle<Result<ExternalCliRunResult, String>>,
) -> bool {
    #[cfg(test)]
    if let Ok(outcome) = std::env::var(TEST_EXTERNAL_CLI_WORKER_STOP_OUTCOME_ENV) {
        return outcome == "accepted";
    }
    wait_for_worker_run_stop_attempt(run, || {
        request_registered_worker_run_stop(runs_root, session_key)
    })
    .await
}

async fn wait_for_worker_run_stop_attempt<F, Fut>(
    run: &tokio::task::JoinHandle<Result<ExternalCliRunResult, String>>,
    mut request_stop: F,
) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline =
        tokio::time::Instant::now() + Duration::from_millis(WORKER_TRANSPORT_STOP_GRACE_MS);
    loop {
        if request_stop().await {
            return true;
        }
        if run.is_finished() || tokio::time::Instant::now() >= deadline {
            return false;
        }
        sleep(Duration::from_millis(25)).await;
    }
}

fn abort_worker_run(
    run: &tokio::task::JoinHandle<Result<ExternalCliRunResult, String>>,
) -> ExternalCliWorkerEvent {
    kill_all_active_runs();
    run.abort();
    ExternalCliWorkerEvent::Stopped
}
async fn request_registered_worker_run_stop(runs_root: &Path, session_key: &str) -> bool {
    if !session_key.is_empty() && request_session_stop(runs_root, session_key).await.is_ok() {
        return true;
    }
    // Sessionless direct API runs fall back to the worker-local run registry.
    let run_ids = ACTIVE_RUNS
        .iter()
        .map(|entry| entry.key().clone())
        .collect::<Vec<_>>();
    if run_ids.is_empty() {
        return false;
    }
    for run_id in run_ids {
        let _ = request_run_stop(runs_root, &run_id).await;
    }
    true
}

mod app_server;
mod app_server_approval;
pub use app_server::{
    format_user_input_answer_guide, parse_user_input_request_event, AppServerUserInputOption,
    AppServerUserInputPrompt,
};
pub use app_server_approval::{
    AppServerApprovalDecision, AppServerApprovalHandler, AppServerApprovalRequest,
};
mod command_spec;
mod live_guide;
mod live_model;
pub(crate) mod managed_instructions;
mod stream_json;
use command_spec::build_command_spec;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCliRunRequest {
    pub message: String,
    #[serde(default)]
    pub images: Vec<ExternalCliImageInput>,
    #[serde(default)]
    pub files: Vec<ExternalCliFileInput>,
    #[serde(default = "default_operation")]
    pub operation: String,
    #[serde(default)]
    pub params: serde_json::Value,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub runner_id: Option<String>,
    #[serde(default)]
    pub session_key: Option<String>,
    #[serde(default = "default_runtime")]
    pub runtime: String,
    #[serde(default = "default_adapter")]
    pub adapter: String,
    #[serde(default)]
    pub work_dir: Option<PathBuf>,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub adapter_config: ExternalCliAdapterConfig,
    #[serde(default)]
    pub allow_work_dirs: Vec<String>,
    #[serde(default)]
    pub inject_bifrost_tools: bool,
    #[serde(default)]
    pub skill_paths: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCliImageInput {
    #[serde(default = "default_image_mime_type", alias = "mime_type")]
    pub mime_type: String,
    pub data: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

fn default_image_mime_type() -> String {
    "image/png".to_string()
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCliFileInput {
    #[serde(default = "default_file_mime_type", alias = "mime_type")]
    pub mime_type: String,
    pub data: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

fn default_file_mime_type() -> String {
    "application/octet-stream".to_string()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCliSavedImageAttachment {
    pub path: String,
    pub mime_type: String,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCliSavedFileAttachment {
    pub path: String,
    pub mime_type: String,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCliAdapterConfig {
    #[serde(default)]
    pub executable: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<ExternalCliTransport>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub profile_v2: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub sandbox: Option<String>,
    #[serde(default, alias = "approvalPolicy", alias = "approval-policy")]
    pub approval_policy: Option<String>,
    #[serde(default, alias = "permissionMode", alias = "permission-mode")]
    pub permission_mode: Option<String>,
    #[serde(default, alias = "reasoningEffort", alias = "reasoning-effort")]
    pub reasoning_effort: Option<String>,
    #[serde(default, alias = "reasoningSummary", alias = "reasoning-summary")]
    pub reasoning_summary: Option<String>,
    #[serde(default, alias = "dangerFullAccess", alias = "danger-full-access")]
    pub danger_full_access: Option<bool>,
    #[serde(
        default,
        alias = "dangerouslyBypassHookTrust",
        alias = "dangerously-bypass-hook-trust",
        alias = "bypassHookTrust",
        alias = "bypass-hook-trust"
    )]
    pub dangerously_bypass_hook_trust: Option<bool>,
    #[serde(default, alias = "strictConfig", alias = "strict-config")]
    pub strict_config: Option<bool>,
    #[serde(default, alias = "skipGitRepoCheck", alias = "skip-git-repo-check")]
    pub skip_git_repo_check: Option<bool>,
    #[serde(default, alias = "ignoreUserConfig", alias = "ignore-user-config")]
    pub ignore_user_config: Option<bool>,
    #[serde(default, alias = "ignoreRules", alias = "ignore-rules")]
    pub ignore_rules: Option<bool>,
    #[serde(default)]
    pub oss: Option<bool>,
    #[serde(default, alias = "localProvider", alias = "local-provider")]
    pub local_provider: Option<String>,
    #[serde(default, alias = "outputSchema", alias = "output-schema")]
    pub output_schema: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default, alias = "addDirs", alias = "add-dirs")]
    pub add_dirs: Vec<String>,
    #[serde(default, alias = "configOverrides", alias = "config-overrides")]
    pub config_overrides: Vec<String>,
    #[serde(default, alias = "enableFeatures", alias = "enable-features")]
    pub enable_features: Vec<String>,
    #[serde(default, alias = "disableFeatures", alias = "disable-features")]
    pub disable_features: Vec<String>,
    #[serde(default)]
    pub search: Option<bool>,
    #[serde(default)]
    pub ephemeral: Option<bool>,
    #[serde(
        default,
        rename = "timeoutSecs",
        alias = "timeout_secs",
        alias = "timeout-secs"
    )]
    pub timeout_secs: Option<u64>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalCliTransport {
    Exec,
    AppServer,
    StreamJson,
}

impl ExternalCliTransport {
    fn supports_live_guide(self) -> bool {
        matches!(self, Self::AppServer | Self::StreamJson)
    }

    fn supports_live_model(self) -> bool {
        matches!(self, Self::AppServer | Self::StreamJson)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ThreadDerivationCapability {
    pub fork_completed: bool,
    pub fork_active: bool,
    pub fork_at_turn: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalCliThreadDerivation {
    pub source_thread_id: String,
    pub last_turn_id: Option<String>,
}

pub fn apply_thread_derivation_to_run_request(
    request: &mut ExternalCliRunRequest,
    derivation: &ExternalCliThreadDerivation,
) {
    request.operation = "fork".to_string();
    request.params = serde_json::json!({
        "threadId": derivation.source_thread_id,
        "lastTurnId": derivation.last_turn_id,
    });
}

pub fn thread_derivation_capability(
    adapter: &str,
    transport: ExternalCliTransport,
) -> ThreadDerivationCapability {
    if transport != ExternalCliTransport::AppServer {
        return ThreadDerivationCapability::default();
    }
    match adapter.trim() {
        DEFAULT_ADAPTER => ThreadDerivationCapability {
            fork_completed: true,
            fork_active: true,
            fork_at_turn: true,
        },
        TRAEX_ADAPTER => ThreadDerivationCapability {
            fork_completed: true,
            fork_active: false,
            fork_at_turn: false,
        },
        // Claude Code is intentionally unavailable until its local protocol can
        // be verified. Keeping this branch explicit prevents resume from being
        // mistaken for a safe fork when support is added later.
        CLAUDE_CODE_ADAPTER => ThreadDerivationCapability::default(),
        _ => ThreadDerivationCapability::default(),
    }
}

pub fn thread_derivation_capability_for_request(
    request: &ExternalCliRunRequest,
) -> ThreadDerivationCapability {
    app_server::resolved_transport(request)
        .map(|transport| thread_derivation_capability(&request.adapter, transport))
        .unwrap_or_default()
}

pub fn resolved_transport_for_request(
    request: &ExternalCliRunRequest,
) -> Result<ExternalCliTransport, String> {
    app_server::resolved_transport(request)
}

pub fn resolved_transport_name_for_request(
    request: &ExternalCliRunRequest,
) -> Option<&'static str> {
    app_server::resolved_transport(request)
        .ok()
        .map(|transport| match transport {
            ExternalCliTransport::Exec => "exec",
            ExternalCliTransport::AppServer => "app_server",
            ExternalCliTransport::StreamJson => "stream_json",
        })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExternalCliResolvedModelConfig {
    pub model: Option<String>,
    pub model_provider: Option<String>,
    pub reasoning_effort: Option<String>,
    pub reasoning_summary: Option<String>,
    pub model_source: Option<String>,
    pub reasoning_source: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExternalCliModelSlashCommand {
    List,
    Show,
    Clear,
    Set(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExternalCliEffortSlashCommand {
    List,
    Show,
    Clear,
    Set(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalCliFastSlashCommand {
    Toggle,
    On,
    Off,
    Status,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCliModelInfo {
    pub slug: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_reasoning_level: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_reasoning_levels: Vec<ExternalCliReasoningLevelInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported_in_api: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_speed_tiers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub service_tiers: Vec<ExternalCliServiceTierInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_load: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCliReasoningLevelInfo {
    pub effort: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCliServiceTierInfo {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalCliDeliveryMode {
    NoIm,
    #[default]
    FinalReply,
    ProgressCard,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCliAgentSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_adapter")]
    pub adapter: String,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub adapter_config: ExternalCliAdapterConfig,
    #[serde(default)]
    pub inject_bifrost_tools: bool,
    #[serde(default)]
    pub skill_paths: Vec<String>,
    #[serde(default)]
    pub delivery_mode: ExternalCliDeliveryMode,
}

impl Default for ExternalCliAgentSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            adapter: DEFAULT_ADAPTER.to_string(),
            instructions: None,
            adapter_config: ExternalCliAdapterConfig::default(),
            inject_bifrost_tools: false,
            skill_paths: Vec::new(),
            delivery_mode: ExternalCliDeliveryMode::FinalReply,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCliChannelSettings {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub runner_id: Option<String>,
    #[serde(default)]
    pub delivery_mode: Option<ExternalCliDeliveryMode>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCliGatewayConfig {
    pub version: u32,
    #[serde(default = "default_runner_id")]
    pub default_runner_id: String,
    #[serde(default)]
    pub runners: BTreeMap<String, ExternalCliAgentSettings>,
    #[serde(default)]
    pub channels: BTreeMap<String, ExternalCliChannelSettings>,
}

impl Default for ExternalCliGatewayConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            default_runner_id: default_runner_id(),
            runners: default_external_cli_runners(),
            channels: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCliEffectiveConfig {
    pub provider_id: Option<String>,
    pub runner_id: String,
    pub settings: ExternalCliAgentSettings,
    pub sources: BTreeMap<String, String>,
}

pub struct ExternalCliConfigStore {
    file_path: PathBuf,
    data: RwLock<ExternalCliGatewayConfig>,
}

impl ExternalCliConfigStore {
    pub fn new(data_dir: &Path) -> Self {
        let file_path = data_dir.join("admin").join(CONFIG_FILENAME);
        let loaded = load_config_from_disk(&file_path);
        let data = normalized_gateway_config(loaded.clone().unwrap_or_default());
        if loaded.as_ref() != Some(&data) {
            if let Err(error) = save_config_to_disk(&file_path, &data) {
                tracing::warn!(
                    path = %file_path.display(),
                    %error,
                    "external_cli config: failed to persist normalized default runners"
                );
            }
        }
        Self {
            file_path,
            data: RwLock::new(data),
        }
    }

    pub fn load(&self) -> ExternalCliGatewayConfig {
        // The isolated IM worker is intentionally long-lived. Refresh from
        // the shared persisted config so Runner changes become visible to the
        // next task without restarting (and aborting) the worker. Invalid or
        // partially-written input keeps the last known-good in-memory value.
        if let Some(config) = load_config_from_disk(&self.file_path) {
            let config = normalized_gateway_config(config);
            let mut data = self.data.write();
            if *data != config {
                *data = config;
            }
        }
        self.data.read().clone()
    }

    pub fn save(&self, config: ExternalCliGatewayConfig) -> Result<(), String> {
        // Track explicit rows separately from defaults injected by normalization.
        // The existing alias migrations preserve explicitly supplied settings.
        let mut submitted = config.clone();
        submitted.runners = submitted
            .runners
            .into_iter()
            .map(|(id, settings)| (id.trim().to_string(), settings))
            .collect();
        migrate_legacy_traex_runner_id(&mut submitted);
        migrate_legacy_claude_code_runner_id(&mut submitted);
        let config = normalized_gateway_config(config);
        let mut data = self.data.write();
        // Compare with persisted state, not a stale worker cache: a migrated record
        // must never be restored as a retired Runner by a later stale save.
        let previous =
            normalized_gateway_config(load_config_from_disk(&self.file_path).unwrap_or_default());
        for (id, settings) in &previous.runners {
            if !submitted.runners.contains_key(id) {
                if let Err(retirement_error) = validate_supported_adapter(&settings.adapter) {
                    let replacement =
                        effective_config_for_provider_and_runner(&config, None, Some(id));
                    if validate_supported_adapter(&replacement.settings.adapter).is_ok() {
                        return Err(format!("{retirement_error} Removing Runner '{id}' would implicitly select a default Runner; explicitly migrate this record before deleting it."));
                    }
                }
            }
        }
        validate_retired_config_edits(&previous, &config)?;
        save_config_to_disk(&self.file_path, &config)?;
        *data = config;
        Ok(())
    }

    pub fn update_channel(
        &self,
        provider_id: &str,
        patch: ExternalCliChannelSettings,
    ) -> Result<ExternalCliEffectiveConfig, String> {
        let provider_id = provider_id.trim();
        if provider_id.is_empty() {
            return Err("provider_id cannot be empty".to_string());
        }
        let mut data = self.data.write();
        let previous = normalized_gateway_config(
            load_config_from_disk(&self.file_path).unwrap_or_else(|| data.clone()),
        );
        let mut next = previous.clone();
        let patch = normalized_channel_settings(patch);
        if is_empty_channel_settings(&patch) {
            next.channels.remove(provider_id);
        } else {
            next.channels.insert(provider_id.to_string(), patch);
        }
        validate_retired_config_edits(&previous, &next)?;
        save_config_to_disk(&self.file_path, &next)?;
        *data = next;
        Ok(effective_config_for_provider(&data, Some(provider_id)))
    }
}

// Unchanged legacy rows and bindings may round-trip so users can migrate one
// record at a time. New/changed retired rows and new retired bindings are denied.
fn validate_retired_config_edits(
    previous: &ExternalCliGatewayConfig,
    next: &ExternalCliGatewayConfig,
) -> Result<(), String> {
    for (id, settings) in &next.runners {
        if previous.runners.get(id) != Some(settings) {
            validate_supported_adapter(&settings.adapter)?;
        }
    }
    if next.default_runner_id != previous.default_runner_id {
        validate_supported_adapter(&effective_config_for_provider(next, None).settings.adapter)?;
    }
    for (provider, channel) in &next.channels {
        let old_runner = previous
            .channels
            .get(provider)
            .and_then(|item| item.runner_id.as_ref());
        if channel.runner_id.as_ref() != old_runner {
            validate_supported_adapter(
                &effective_config_for_provider(next, Some(provider))
                    .settings
                    .adapter,
            )?;
        }
    }
    Ok(())
}

pub fn effective_config_for_provider(
    config: &ExternalCliGatewayConfig,
    provider_id: Option<&str>,
) -> ExternalCliEffectiveConfig {
    effective_config_for_provider_and_runner(config, provider_id, None)
}

pub fn effective_config_for_provider_and_runner(
    config: &ExternalCliGatewayConfig,
    provider_id: Option<&str>,
    runner_id_override: Option<&str>,
) -> ExternalCliEffectiveConfig {
    let mut runner_id = config.default_runner_id.trim().to_string();
    if runner_id.is_empty() {
        runner_id = default_runner_id();
    }
    if let Some(runner_id_override) = runner_id_override
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        runner_id = runner_id_override.to_string();
    }
    if let Some(provider_id) = provider_id {
        if runner_id_override.is_none() {
            if let Some(channel) = config.channels.get(provider_id) {
                if let Some(channel_runner_id) = channel
                    .runner_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                {
                    runner_id = channel_runner_id.to_string();
                }
            }
        }
    }
    runner_id = canonical_external_cli_runner_id(config, &runner_id);
    let mut settings = config
        .runners
        .get(&runner_id)
        .cloned()
        .unwrap_or_else(|| missing_runner_settings(&runner_id));
    let mut sources = BTreeMap::new();
    sources.insert("runnerId".to_string(), "runner".to_string());
    sources.insert("enabled".to_string(), "runner".to_string());
    sources.insert("adapter".to_string(), "runner".to_string());
    sources.insert("instructions".to_string(), "runner".to_string());
    sources.insert("adapterConfig".to_string(), "runner".to_string());
    sources.insert("injectBifrostTools".to_string(), "runner".to_string());
    sources.insert("skillPaths".to_string(), "runner".to_string());
    sources.insert("deliveryMode".to_string(), "runner".to_string());
    if runner_id_override.is_some() {
        sources.insert("runnerId".to_string(), "agent".to_string());
    }

    if let Some(provider_id) = provider_id {
        if let Some(channel) = config.channels.get(provider_id) {
            if let Some(enabled) = channel.enabled {
                settings.enabled = enabled;
                sources.insert("enabled".to_string(), "channel".to_string());
            }
            if channel.runner_id.is_some() {
                sources.insert("runnerId".to_string(), "channel".to_string());
            }
            if let Some(delivery_mode) = channel.delivery_mode {
                settings.delivery_mode = delivery_mode;
                sources.insert("deliveryMode".to_string(), "channel".to_string());
            }
        }
    }

    ExternalCliEffectiveConfig {
        provider_id: provider_id.map(ToString::to_string),
        runner_id,
        settings: normalized_agent_settings(settings),
        sources,
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCliRunResult {
    pub run_id: String,
    pub session_key: Option<String>,
    pub runtime: String,
    pub adapter: String,
    pub status: ExternalCliRunStatus,
    pub exit_code: Option<i32>,
    pub response: String,
    /// Individual response messages for per-message IM delivery.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub responses: Vec<String>,
    pub started_at: u64,
    pub finished_at: u64,
    pub duration_ms: u64,
    pub artifacts: ExternalCliRunArtifacts,
    pub events: Vec<ExternalCliProgressEvent>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
}

impl ExternalCliRunResult {
    pub(crate) fn stopped(session_key: Option<String>, adapter: String) -> Self {
        let now = now_ms();
        Self {
            run_id: format!("stopped-{now}"),
            session_key,
            runtime: DEFAULT_RUNTIME.to_string(),
            adapter,
            status: ExternalCliRunStatus::Stopped,
            exit_code: None,
            response: "External runner worker was stopped by request.".to_string(),
            responses: vec!["External runner worker was stopped by request.".to_string()],
            started_at: now,
            finished_at: now,
            duration_ms: 0,
            artifacts: ExternalCliRunArtifacts {
                run_dir: String::new(),
                prompt: String::new(),
                command_snapshot: String::new(),
                stdout: String::new(),
                stderr: String::new(),
                normalized_events: String::new(),
                last_message: String::new(),
            },
            events: vec![ExternalCliProgressEvent {
                event_type: ExternalCliProgressEventType::RunFailed,
                content: "External runner worker was stopped by request.".to_string(),
                title: Some("Stopped".to_string()),
                raw: serde_json::json!({ "type": "worker_stopped" }),
            }],
            metadata: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalCliRunStatus {
    Succeeded,
    Failed,
    Stopped,
    TimedOut,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCliRunArtifacts {
    pub run_dir: String,
    pub prompt: String,
    pub command_snapshot: String,
    pub stdout: String,
    pub stderr: String,
    pub normalized_events: String,
    pub last_message: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCliProgressEvent {
    pub event_type: ExternalCliProgressEventType,
    pub content: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub raw: serde_json::Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalCliProgressEventType {
    RunStarted,
    Status,
    PlanUpdated,
    SubAgentUpdated,
    AssistantDelta,
    AssistantFinal,
    ToolStarted,
    ToolFinished,
    RunFinished,
    RunFailed,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCliRunDetail {
    pub run_id: String,
    pub snapshot: serde_json::Value,
    pub events: Vec<ExternalCliProgressEvent>,
    pub response: String,
    pub stdout: String,
    pub stderr: String,
    pub artifacts: ExternalCliRunArtifacts,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct CommandSnapshot {
    executable: String,
    arg_count: usize,
    arg_flags: Vec<String>,
    env_keys: Vec<String>,
    work_dir: Option<String>,
    runtime: String,
    adapter: String,
    param_keys: Vec<String>,
    model: Option<String>,
    reasoning_effort: Option<String>,
    timeout_secs: Option<u64>,
}

#[derive(Clone, Debug)]
struct CommandSpec {
    executable: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    work_dir: Option<PathBuf>,
    timeout_secs: Option<u64>,
}

#[derive(Clone, Debug)]
struct CommandOutput {
    status: ExternalCliRunStatus,
    exit_code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    events: Vec<ExternalCliProgressEvent>,
}

fn apply_command_environment(command: &mut Command, env: &BTreeMap<String, String>) {
    // Never inherit ambient plugin authority from the daemon. A short-lived
    // lease may be supplied explicitly in the current turn's environment.
    command.env_remove("BIFROST_PLUGIN_AGENT_TOKEN");
    if !has_explicit_path_environment(env) {
        if let Some(path) = bifrost_core::inherited_executable_path() {
            command.env("PATH", path);
        }
    }
    for (key, value) in env {
        command.env(key, value);
    }
    command.env_remove("BIFROST_PLUGIN_TOKEN");
    command
        .env_remove(crate::worker_runtime::im_broker::BROKER_TOKEN_ENV)
        .env_remove(crate::worker_runtime::im_broker::BROKER_ADDR_ENV)
        .env_remove("BIFROST_IM_INBOX_CAPABILITY");
}

fn has_explicit_path_environment(env: &BTreeMap<String, String>) -> bool {
    bifrost_core::has_explicit_path_env(env, cfg!(windows))
}

fn build_command_from_resolved(
    resolved: bifrost_core::ResolvedExecutable,
    args: &[String],
    env: &BTreeMap<String, String>,
    work_dir: Option<&Path>,
) -> Result<Command, String> {
    let mut command = match resolved {
        bifrost_core::ResolvedExecutable::Direct(path) => {
            let mut command = Command::new(path);
            command.args(args);
            command
        }
        bifrost_core::ResolvedExecutable::WindowsBatchShim(path) => {
            let invocation = bifrost_core::build_windows_batch_invocation(&path, args, None)?;
            let mut command = Command::new(&invocation.cmd_exe);
            command.args(invocation.flags);
            #[cfg(windows)]
            {
                command.raw_arg(&invocation.raw_command_line);
            }
            #[cfg(not(windows))]
            {
                command.arg(&invocation.raw_command_line);
            }
            command
        }
    };
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    if let Some(work_dir) = work_dir {
        command.current_dir(work_dir);
    } else if let Some(safe_default_dir) = fallback_work_dir_if_daemon_system_cwd() {
        command.current_dir(safe_default_dir);
    }
    apply_command_environment(&mut command, env);
    Ok(command)
}

fn fallback_work_dir_if_daemon_system_cwd() -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok();
    let resolved = bifrost_core::resolve_default_work_dir_opt(None)?;
    if cwd.as_deref() != Some(resolved.as_path()) {
        Some(resolved)
    } else {
        None
    }
}

pub(super) fn build_external_cli_command(
    executable: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
    work_dir: Option<&Path>,
) -> Result<Command, String> {
    let resolved = bifrost_core::resolve_executable_for_env(executable, env, work_dir);
    build_command_from_resolved(resolved, args, env, work_dir)
}

#[derive(Debug)]
enum CommandOutputError {
    Spawn(std::io::Error),
    Wait(std::io::Error),
    TimedOut,
}

struct ChildProcessTreeGuard {
    pid: u32,
    armed: bool,
}

impl ChildProcessTreeGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ChildProcessTreeGuard {
    fn drop(&mut self) {
        if self.armed && self.pid != 0 {
            let _ = terminate_process(self.pid);
        }
    }
}

async fn run_command_output_with_timeout(
    mut command: Command,
    timeout_duration: Duration,
) -> Result<std::process::Output, CommandOutputError> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);

    let mut child = command.spawn().map_err(CommandOutputError::Spawn)?;
    let pid = child.id().unwrap_or(0);
    // Declared after `child` so drop terminates the full process tree while
    // the root process (such as cmd.exe on Windows) is still alive.
    let mut tree_guard = ChildProcessTreeGuard { pid, armed: true };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let read_stdout = async move {
        let mut buf = Vec::new();
        if let Some(mut reader) = stdout {
            let _ = reader.read_to_end(&mut buf).await;
        }
        buf
    };
    let read_stderr = async move {
        let mut buf = Vec::new();
        if let Some(mut reader) = stderr {
            let _ = reader.read_to_end(&mut buf).await;
        }
        buf
    };
    let run = async {
        let (status, stdout, stderr) = tokio::join!(child.wait(), read_stdout, read_stderr);
        status.map(|status| std::process::Output {
            status,
            stdout,
            stderr,
        })
    };
    match timeout(timeout_duration, run).await {
        Ok(Ok(output)) => {
            tree_guard.disarm();
            Ok(output)
        }
        Ok(Err(error)) => {
            tree_guard.disarm();
            Err(CommandOutputError::Wait(error))
        }
        Err(_) => {
            if pid != 0 {
                let _ = terminate_process(pid);
            }
            let _ = child.kill().await;
            tree_guard.disarm();
            Err(CommandOutputError::TimedOut)
        }
    }
}

#[derive(Clone)]
pub struct ExternalCliRuntime {
    runs_root: PathBuf,
    #[cfg(test)]
    test_pool_override: Option<std::sync::Arc<ExternalCliConcurrencyPool>>,
    #[cfg(test)]
    test_queue_timeout_override: Option<Option<Duration>>,
    #[cfg(test)]
    test_force_worker_process: bool,
}

impl std::fmt::Debug for ExternalCliRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalCliRuntime")
            .field("runs_root", &self.runs_root)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExternalCliWorkerRunRequest {
    protocol_version: u32,
    runs_root: String,
    request_path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExternalCliWorkerRequestFile {
    request: ExternalCliRunRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExternalCliWorkerResultReference {
    result_path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ExternalCliWorkerCommand {
    Run {
        request: Box<ExternalCliWorkerRunRequest>,
    },
    Guide {
        guide_id: String,
        message: String,
    },
    ModelUpdate {
        update_id: String,
        model: Option<String>,
    },
    Stop,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ExternalCliWorkerEvent {
    Started {
        session_key: Option<String>,
        pid: u32,
    },
    Finished {
        result: ExternalCliWorkerResultReference,
    },
    Progress {
        event: ExternalCliProgressEvent,
    },
    Heartbeat {
        timestamp_ms: u64,
    },
    Failed {
        error: String,
    },
    GuideResult {
        result: ExternalCliGuideResult,
    },
    ModelUpdateResult {
        result: ExternalCliModelUpdateResult,
    },
    Stopped,
}

struct ExternalCliWorkerClient {
    executable: PathBuf,
}

struct ExternalCliWorkerRun {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    events: tokio::io::BufReader<tokio::process::ChildStdout>,
    stderr_capture: Option<tokio::task::JoinHandle<String>>,
    request_path: Option<PathBuf>,
    active_command_pid: Option<u32>,
}

impl ExternalCliWorkerClient {
    fn current_exe() -> Result<Self, String> {
        #[cfg(test)]
        if let Some(executable) = std::env::var_os(TEST_EXTERNAL_CLI_WORKER_EXECUTABLE_ENV) {
            let executable = executable.into();
            return Ok(Self { executable });
        }
        let executable = std::env::current_exe()
            .map_err(|error| format!("resolve current executable failed: {error}"))?;
        let executable = labeled_process_executable(&executable, "bifrost-runner");
        Ok(Self { executable })
    }

    async fn spawn(
        &self,
        runs_root: PathBuf,
        request: ExternalCliRunRequest,
    ) -> Result<ExternalCliWorkerRun, String> {
        let request_path = external_cli_worker_request_dir()
            .join(format!("request-{}.json", uuid::Uuid::new_v4()));
        write_external_cli_worker_json(
            &request_path,
            &ExternalCliWorkerRequestFile { request },
            EXTERNAL_CLI_WORKER_REQUEST_MAX_BYTES,
        )?;
        let mut child =
            match spawn_external_cli_worker_process(&self.executable, &runs_root, &request_path) {
                Ok(child) => child,
                Err(error) => {
                    let _ = std::fs::remove_file(&request_path);
                    return Err(error);
                }
            };
        let Some(mut stdin) = child.stdin.take() else {
            let _ = std::fs::remove_file(&request_path);
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err("external runner worker stdin unavailable".to_string());
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = std::fs::remove_file(&request_path);
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err("external runner worker stdout unavailable".to_string());
        };
        let Some(stderr) = child.stderr.take() else {
            let _ = std::fs::remove_file(&request_path);
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err("external runner worker stderr unavailable".to_string());
        };
        let stderr_log = external_cli_worker_stderr_file().ok();
        let stderr_capture = tokio::spawn(capture_external_cli_worker_stderr(stderr, stderr_log));
        if use_external_cli_worker_stdin_bootstrap() {
            if let Err(error) = write_external_cli_worker_command(
                &mut stdin,
                &ExternalCliWorkerCommand::Run {
                    request: Box::new(ExternalCliWorkerRunRequest {
                        protocol_version: WORKER_PROTOCOL_VERSION,
                        runs_root: runs_root.display().to_string(),
                        request_path: request_path.clone(),
                    }),
                },
            )
            .await
            {
                let _ = std::fs::remove_file(&request_path);
                let _ = child.start_kill();
                let _ = child.wait().await;
                return Err(error);
            }
        }
        Ok(ExternalCliWorkerRun {
            child,
            stdin,
            events: tokio::io::BufReader::new(stdout),
            stderr_capture: Some(stderr_capture),
            request_path: Some(request_path),
            active_command_pid: None,
        })
    }
}

fn use_external_cli_worker_stdin_bootstrap() -> bool {
    #[cfg(test)]
    {
        std::env::var_os(TEST_EXTERNAL_CLI_WORKER_EXECUTABLE_ENV).is_some()
            && std::env::var_os(TEST_EXTERNAL_CLI_WORKER_FORCE_ENV_BOOTSTRAP_ENV).is_none()
    }
    #[cfg(not(test))]
    {
        false
    }
}

fn labeled_process_executable(executable: &Path, alias_name: &str) -> PathBuf {
    let alias_dir = bifrost_storage::data_dir().join("runtime/process-aliases");
    match bifrost_core::process_alias_executable(executable, &alias_dir, alias_name) {
        Ok(alias) => alias,
        Err(error) => {
            tracing::warn!(
                executable = %executable.display(),
                alias_name = %alias_name,
                error = %error,
                "falling back to unlabeled bifrost runner executable"
            );
            executable.to_path_buf()
        }
    }
}

impl ExternalCliWorkerRun {
    fn child_id(&self) -> Option<u32> {
        self.child.id()
    }

    async fn request_stop(&mut self) -> Result<(), String> {
        #[cfg(test)]
        if std::env::var_os(TEST_EXTERNAL_CLI_PARENT_STOP_WRITE_FAILURE_ENV).is_some() {
            return Err("injected external runner worker stop write failure".to_string());
        }
        write_external_cli_worker_command(&mut self.stdin, &ExternalCliWorkerCommand::Stop).await
    }

    async fn request_guide(&mut self, guide_id: String, message: String) -> Result<(), String> {
        write_external_cli_worker_command(
            &mut self.stdin,
            &ExternalCliWorkerCommand::Guide { guide_id, message },
        )
        .await
    }

    async fn request_model_update(
        &mut self,
        update_id: String,
        model: Option<String>,
    ) -> Result<(), String> {
        write_external_cli_worker_command(
            &mut self.stdin,
            &ExternalCliWorkerCommand::ModelUpdate { update_id, model },
        )
        .await
    }

    async fn terminate(mut self) -> Result<(), String> {
        self.cleanup_request_file();
        let _ = self.request_stop().await;
        match tokio::time::timeout(
            Duration::from_millis(WORKER_STOP_GRACE_MS),
            self.child.wait(),
        )
        .await
        {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(error)) => Err(format!("wait external runner worker failed: {error}")),
            Err(_) => {
                self.terminate_active_command();
                if let Some(pid) = self.child.id() {
                    let _ = terminate_process(pid);
                }
                let _ = self.child.kill().await;
                Ok(())
            }
        }
    }

    async fn next_event(&mut self) -> Result<ExternalCliWorkerEvent, String> {
        let line = tokio::time::timeout(
            Duration::from_secs(EXTERNAL_CLI_WORKER_HEARTBEAT_TIMEOUT_SECS),
            crate::worker_runtime::read_limited_async_line(
                &mut self.events,
                EXTERNAL_CLI_WORKER_MAX_FRAME_BYTES,
            ),
        )
        .await
        .map_err(|_| {
            self.cleanup_request_file();
            format!(
                "external runner worker heartbeat timed out after {EXTERNAL_CLI_WORKER_HEARTBEAT_TIMEOUT_SECS} seconds"
            )
        })?
        .map_err(|error| {
            self.cleanup_request_file();
            format!("read external runner worker event failed: {error}")
        })?;
        let Some(line) = line else {
            self.cleanup_request_file();
            let status = self
                .child
                .wait()
                .await
                .map_err(|error| format!("wait external runner worker failed: {error}"))?;
            let stderr = self.take_captured_stderr().await;
            let diagnostic = format_external_cli_worker_stderr(&stderr);
            return Err(match diagnostic {
                Some(diagnostic) => format!(
                    "external runner worker exited before final event: {status}; worker stderr: {diagnostic}"
                ),
                None => format!("external runner worker exited before final event: {status}"),
            });
        };
        let event = serde_json::from_str::<ExternalCliWorkerEvent>(&line).map_err(|error| {
            format!("parse external runner worker event failed: {error}; line={line}")
        })?;
        match &event {
            ExternalCliWorkerEvent::Started { pid, .. } => {
                self.active_command_pid = Some(*pid);
                self.cleanup_request_file();
            }
            ExternalCliWorkerEvent::Finished { .. }
            | ExternalCliWorkerEvent::Failed { .. }
            | ExternalCliWorkerEvent::Stopped => {
                self.active_command_pid = None;
            }
            _ => {}
        }
        Ok(event)
    }

    fn terminate_active_command(&mut self) {
        if let Some(pid) = self.active_command_pid.take() {
            let _ = terminate_process(pid);
        }
    }

    fn cleanup_request_file(&mut self) {
        if let Some(path) = self.request_path.take() {
            let _ = std::fs::remove_file(path);
        }
    }

    async fn take_captured_stderr(&mut self) -> String {
        let Some(capture) = self.stderr_capture.take() else {
            return String::new();
        };
        match capture.await {
            Ok(stderr) => stderr,
            Err(error) => {
                tracing::warn!(error = %error, "external runner worker stderr capture task failed");
                String::new()
            }
        }
    }
}

impl Drop for ExternalCliWorkerRun {
    fn drop(&mut self) {
        self.cleanup_request_file();
        // The actual Codex/Claude/Traex command owns a process group distinct
        // from the wrapper worker. Reap it first when the protocol fails.
        self.terminate_active_command();
        if let Some(pid) = self.child.id() {
            let _ = terminate_process(pid);
        }
        let _ = self.child.start_kill();
        if let Some(capture) = self.stderr_capture.take() {
            capture.abort();
        }
    }
}

impl ExternalCliRuntime {
    pub fn new(runs_root: impl Into<PathBuf>) -> Self {
        Self {
            runs_root: runs_root.into(),
            #[cfg(test)]
            test_pool_override: None,
            #[cfg(test)]
            test_queue_timeout_override: None,
            #[cfg(test)]
            test_force_worker_process: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_test_pool(
        runs_root: impl Into<PathBuf>,
        pool: std::sync::Arc<ExternalCliConcurrencyPool>,
        queue_timeout: Option<Duration>,
    ) -> Self {
        Self {
            runs_root: runs_root.into(),
            test_pool_override: Some(pool),
            test_queue_timeout_override: Some(queue_timeout),
            test_force_worker_process: true,
        }
    }

    pub async fn run(
        &self,
        request: ExternalCliRunRequest,
    ) -> Result<ExternalCliRunResult, String> {
        self.run_with_progress(request, None).await
    }

    pub async fn run_with_progress(
        &self,
        request: ExternalCliRunRequest,
        progress_tx: Option<mpsc::Sender<ExternalCliProgressEvent>>,
    ) -> Result<ExternalCliRunResult, String> {
        self.run_with_progress_and_approval(request, progress_tx, None)
            .await
    }

    pub async fn run_with_progress_and_approval(
        &self,
        request: ExternalCliRunRequest,
        progress_tx: Option<mpsc::Sender<ExternalCliProgressEvent>>,
        approval_handler: Option<AppServerApprovalHandler>,
    ) -> Result<ExternalCliRunResult, String> {
        validate_supported_adapter(&request.adapter)?;
        if crate::worker_runtime::im_gateway::is_im_gateway_worker_process() {
            if !crate::worker_runtime::im_broker::client_configured() {
                return Err("IM Gateway worker Agent broker is not configured".to_string());
            }
            return crate::worker_runtime::im_broker::run_via_main_broker(
                self.runs_root.clone(),
                request,
                progress_tx,
            )
            .await;
        }
        let registry_id = uuid::Uuid::new_v4().to_string();
        let logical_job_id = request
            .session_key
            .clone()
            .unwrap_or_else(|| registry_id.clone());
        let worker_kind = crate::worker_runtime::WorkerKind::ExternalCli;
        let worker_key = format!("{}:{}", worker_kind.as_str(), registry_id);
        crate::worker_runtime::begin_worker_job(
            &worker_key,
            worker_kind,
            &registry_id,
            Some(&logical_job_id),
            &format!("external_cli.run:{}", request.adapter),
        );

        let (registry_progress_tx, mut registry_progress_rx) =
            mpsc::channel(EXTERNAL_CLI_PROGRESS_CHANNEL_CAPACITY);
        let registry_id_for_progress = registry_id.clone();
        let progress_forwarder = tokio::spawn(async move {
            while let Some(event) = registry_progress_rx.recv().await {
                let payload = serde_json::to_value(&event).unwrap_or_else(
                    |error| serde_json::json!({ "serializationError": error.to_string() }),
                );
                crate::worker_runtime::record_worker_job_event(
                    &registry_id_for_progress,
                    "progress",
                    payload,
                );
                if let Some(progress_tx) = progress_tx.as_ref() {
                    let _ = progress_tx.try_send(event);
                }
            }
        });

        let result = self
            .run_with_progress_inner(
                request,
                Some(registry_progress_tx),
                Some(&registry_id),
                approval_handler,
            )
            .await;
        let _ = progress_forwarder.await;
        match &result {
            Ok(run) => {
                register_external_cli_job_artifacts(&registry_id, &run.artifacts);
                match &run.status {
                    ExternalCliRunStatus::Succeeded => {
                        crate::worker_runtime::mark_worker_job_succeeded(&registry_id)
                    }
                    ExternalCliRunStatus::Stopped => {
                        crate::worker_runtime::mark_worker_job_cancelled(
                            &registry_id,
                            Some("external CLI run stopped".to_string()),
                        )
                    }
                    ExternalCliRunStatus::Failed | ExternalCliRunStatus::TimedOut => {
                        crate::worker_runtime::mark_worker_job_failed(
                            &registry_id,
                            run.response.clone(),
                        )
                    }
                }
            }
            Err(error) if error == "external CLI run cancelled while queued" => {
                crate::worker_runtime::mark_worker_job_cancelled(&registry_id, Some(error.clone()))
            }
            Err(error) => {
                crate::worker_runtime::mark_worker_job_failed(&registry_id, error.clone())
            }
        }
        result
    }

    async fn run_with_progress_inner(
        &self,
        request: ExternalCliRunRequest,
        progress_tx: Option<mpsc::Sender<ExternalCliProgressEvent>>,
        registry_id: Option<&str>,
        approval_handler: Option<AppServerApprovalHandler>,
    ) -> Result<ExternalCliRunResult, String> {
        #[cfg(test)]
        let force_worker_process = self.test_force_worker_process;
        #[cfg(not(test))]
        let force_worker_process = false;
        if !force_worker_process && should_run_external_cli_in_current_process() {
            if let Some(registry_id) = registry_id {
                crate::worker_runtime::mark_worker_job_running(registry_id);
            }
            return self
                .run_in_current_process_with_progress_and_approval(
                    request,
                    progress_tx,
                    approval_handler,
                )
                .await;
        }
        if crate::worker_runtime::global_worker_supervisor()
            .is_kind_suspended(crate::worker_runtime::WorkerKind::ExternalCli)
        {
            return Err(
                "external_cli workers are manually stopped; start the worker kind to resume"
                    .to_string(),
            );
        }
        concurrency_pool::apply_request_pool_concurrency_hint(&request);
        let session_lock_index = request
            .session_key
            .as_deref()
            .map(worker_session_lock_index);
        let queue_id = uuid::Uuid::new_v4().to_string();
        let control_key = request
            .session_key
            .clone()
            .or_else(|| registry_id.map(str::to_string));
        let (queue_cancel_tx, mut queue_cancel_rx) = watch::channel(false);
        let queue_guard = QueuedExternalCliWorkerGuard {
            session_key: control_key.clone(),
            queue_id: queue_id.clone(),
        };
        #[cfg(test)]
        let pool_override = self.test_pool_override.clone();
        #[cfg(test)]
        let pool = pool_override.as_ref().unwrap_or_else(|| {
            external_cli_pool_for_session(request.session_key.as_deref().unwrap_or_default())
        });
        #[cfg(not(test))]
        let pool =
            external_cli_pool_for_session(request.session_key.as_deref().unwrap_or_default());
        let priority = external_cli_queue_priority_for_request(&request);
        let acquire_start = {
            let _session_lock_guard = match session_lock_index {
                Some(index) => Some(WORKER_SESSION_LOCKS[index].lock().await),
                None => None,
            };
            // Preserve the historical same-session replacement behavior: stop the
            // prior worker (active or queued) before waiting for the concurrency
            // slot, otherwise a concurrency=1 replacement can queue behind the
            // very run it must stop. Release the striped lock immediately after
            // registering so queued turns never block unrelated sessions or
            // subsequent same-session replacements.
            if let Some(session_key) = request.session_key.as_deref() {
                let _ = request_worker_session_stop(session_key).await;
            }
            if let Some(session_key) = control_key.as_deref() {
                QUEUED_WORKER_SESSIONS.insert(
                    session_key.to_string(),
                    QueuedExternalCliWorkerControl {
                        queue_id,
                        cancel_tx: queue_cancel_tx,
                    },
                );
            }
            pool.try_acquire_or_enqueue(priority, control_key.clone())?
        };
        let _run_permit = match acquire_start {
            concurrency_pool::PoolAcquireStart::Acquired(permit) => permit,
            concurrency_pool::PoolAcquireStart::Queued(ticket) => {
                ticket
                    .wait(
                        &mut queue_cancel_rx,
                        {
                            #[cfg(test)]
                            {
                                self.test_queue_timeout_override
                                    .unwrap_or_else(concurrency_pool::external_cli_queue_timeout)
                            }
                            #[cfg(not(test))]
                            {
                                concurrency_pool::external_cli_queue_timeout()
                            }
                        },
                        concurrency_pool::external_cli_queue_notice_delay(),
                        progress_tx.as_ref(),
                    )
                    .await?
            }
        };
        let session_lock_guard = match session_lock_index {
            Some(index) => Some(WORKER_SESSION_LOCKS[index].lock().await),
            None => None,
        };
        if *queue_cancel_rx.borrow() {
            return Err(EXTERNAL_CLI_CANCELLED_WHILE_QUEUED_ERROR.to_string());
        }
        if let Some(registry_id) = registry_id {
            crate::worker_runtime::mark_worker_job_running(registry_id);
        }
        let worker_client = ExternalCliWorkerClient::current_exe()?;
        let mut worker = worker_client
            .spawn(self.runs_root.clone(), request.clone())
            .await?;
        let worker_pid = worker.child_id();
        let (stop_tx, stop_rx) = tokio::sync::mpsc::unbounded_channel();
        let (guide_tx, guide_rx) = tokio::sync::mpsc::channel::<ExternalCliWorkerGuideRequest>(
            MAX_PENDING_EXTERNAL_GUIDES,
        );
        let (model_tx, model_rx) = tokio::sync::mpsc::channel::<ExternalCliWorkerModelUpdateRequest>(
            MAX_PENDING_EXTERNAL_GUIDES,
        );
        if let Some(pid) = worker_pid {
            ACTIVE_WORKERS.insert(pid, stop_tx.clone());
        }
        if let (Some(session_key), Some(pid)) = (control_key.as_deref(), worker_pid) {
            let worker_stop_tx = stop_tx.clone();
            ACTIVE_WORKER_SESSIONS.insert(
                session_key.to_string(),
                ExternalCliWorkerControlHandle {
                    pid,
                    stop_tx: worker_stop_tx,
                    guide_tx,
                    model_tx,
                },
            );
        }
        let _worker_registration = worker_pid.map(|pid| ActiveWorkerRegistration {
            pid,
            session_key: control_key,
            stop_tx: stop_tx.clone(),
        });
        drop(queue_guard);
        if *queue_cancel_rx.borrow() {
            let _ = worker.request_stop().await;
            if let Some(pid) = worker_pid {
                let _ = terminate_process(pid);
            }
            return Err(EXTERNAL_CLI_CANCELLED_WHILE_QUEUED_ERROR.to_string());
        }
        drop(session_lock_guard);
        let mut stop_rx = stop_rx;
        let mut guide_rx = guide_rx;
        let mut model_rx = model_rx;
        let mut pending_guides = HashMap::<String, oneshot::Sender<ExternalCliGuideResult>>::new();
        let mut pending_model_updates = HashMap::<
            String,
            (
                Option<String>,
                oneshot::Sender<ExternalCliModelUpdateResult>,
            ),
        >::new();
        let mut pending_stop_acks = Vec::<oneshot::Sender<()>>::new();
        let mut stop_requested = false;
        let mut stop_deadline = Box::pin(sleep(Duration::from_secs(365 * 24 * 60 * 60)));
        let mut guide_open = true;
        let mut model_open = true;
        let stopped =
            || ExternalCliRunResult::stopped(request.session_key.clone(), request.adapter.clone());
        let result = loop {
            tokio::select! {
                Some(ack_tx) = stop_rx.recv() => {
                    pending_stop_acks.push(ack_tx);
                    if !stop_requested {
                        match worker.request_stop().await {
                            Ok(()) => {
                                let grace = Duration::from_millis(WORKER_STOP_GRACE_MS);
                                stop_deadline.as_mut().reset(tokio::time::Instant::now() + grace);
                                stop_requested = true;
                            }
                            Err(error) => {
                                tracing::warn!(%error, "external cli worker stop request failed");
                                let _ = worker.terminate().await;
                                break Ok(stopped());
                            }
                        }
                    }
                }
                guide = guide_rx.recv(), if guide_open => {
                    match guide {
                        Some(ExternalCliWorkerGuideRequest { guide_id, message, ack_tx }) => {
                            if stop_requested {
                                let _ = ack_tx.send(ExternalCliGuideResult {
                                    guide_id,
                                    accepted: false,
                                    thread_id: None,
                                    turn_id: None,
                                    reason: Some("external runner is stopping".to_string()),
                                });
                                continue;
                            }
                            if pending_guides.len() >= MAX_PENDING_EXTERNAL_GUIDES {
                                let _ = ack_tx.send(ExternalCliGuideResult {
                                    guide_id,
                                    accepted: false,
                                    thread_id: None,
                                    turn_id: None,
                                    reason: Some(format!(
                                        "too many pending guide requests (limit {MAX_PENDING_EXTERNAL_GUIDES})"
                                    )),
                                });
                                continue;
                            }
                            if pending_guides.contains_key(&guide_id) {
                                let _ = ack_tx.send(ExternalCliGuideResult {
                                    guide_id,
                                    accepted: false,
                                    thread_id: None,
                                    turn_id: None,
                                    reason: Some("duplicate guide id is already pending".to_string()),
                                });
                                continue;
                            }
                            if let Err(error) = worker.request_guide(guide_id.clone(), message).await {
                                let _ = ack_tx.send(ExternalCliGuideResult {
                                    guide_id,
                                    accepted: false,
                                    thread_id: None,
                                    turn_id: None,
                                    reason: Some(error),
                                });
                            } else {
                                pending_guides.insert(guide_id, ack_tx);
                            }
                        }
                        None => guide_open = false,
                    }
                }
                update = model_rx.recv(), if model_open => {
                    match update {
                        Some(ExternalCliWorkerModelUpdateRequest {
                            update_id,
                            model,
                            ack_tx,
                        }) => {
                            if stop_requested {
                                let _ = ack_tx.send(live_model::rejected_model_update(
                                    update_id,
                                    model,
                                    None,
                                    "external runner is stopping".to_string(),
                                ));
                                continue;
                            }
                            if pending_model_updates.len() >= MAX_PENDING_EXTERNAL_GUIDES {
                                let _ = ack_tx.send(live_model::rejected_model_update(
                                    update_id,
                                    model,
                                    None,
                                    format!(
                                        "too many pending model updates (limit {MAX_PENDING_EXTERNAL_GUIDES})"
                                    ),
                                ));
                                continue;
                            }
                            if pending_model_updates.contains_key(&update_id) {
                                let _ = ack_tx.send(live_model::rejected_model_update(
                                    update_id,
                                    model,
                                    None,
                                    "duplicate model update id is already pending".to_string(),
                                ));
                                continue;
                            }
                            if let Err(error) = worker
                                .request_model_update(update_id.clone(), model.clone())
                                .await
                            {
                                let _ = ack_tx.send(live_model::rejected_model_update(
                                    update_id,
                                    model,
                                    None,
                                    error,
                                ));
                            } else {
                                pending_model_updates.insert(update_id, (model, ack_tx));
                            }
                        }
                        None => model_open = false,
                    }
                }
                event = worker.next_event() => {
                    match event {
                        Err(_) if stop_requested => break Ok(stopped()),
                        Err(error) => break Err(error),
                        Ok(ExternalCliWorkerEvent::Started { .. }) => {}
                        Ok(ExternalCliWorkerEvent::Progress { event }) => {
                            if let Some(progress_tx) = progress_tx.as_ref() {
                                let _ = progress_tx.try_send(event);
                            }
                        }
                        Ok(ExternalCliWorkerEvent::Heartbeat { .. }) => {}
                        Ok(ExternalCliWorkerEvent::GuideResult { result }) => {
                            if let Some(ack_tx) = pending_guides.remove(&result.guide_id) {
                                let _ = ack_tx.send(result);
                            }
                        }
                        Ok(ExternalCliWorkerEvent::ModelUpdateResult { result }) => {
                            if let Some((_, ack_tx)) = pending_model_updates.remove(&result.update_id) {
                                let _ = ack_tx.send(result);
                            }
                        }
                        Ok(ExternalCliWorkerEvent::Finished { result }) => {
                            let result_path = match validate_external_cli_worker_runtime_path(
                                &result.result_path,
                                &external_cli_worker_result_dir(),
                            ) {
                                Ok(path) => path,
                                Err(error) => break Err(error),
                            };
                            let value = read_external_cli_worker_json::<ExternalCliRunResult>(
                                &result_path,
                                EXTERNAL_CLI_WORKER_RESULT_MAX_BYTES,
                            );
                            let _ = std::fs::remove_file(result_path);
                            break value;
                        }
                        Ok(ExternalCliWorkerEvent::Failed { error }) if stop_requested => {
                            tracing::debug!(%error, "external cli worker failed while stopping");
                            break Ok(stopped());
                        }
                        Ok(ExternalCliWorkerEvent::Failed { error }) => break Err(error),
                        Ok(ExternalCliWorkerEvent::Stopped) => {
                            break Ok(stopped());
                        }
                    }
                }
                _ = &mut stop_deadline, if stop_requested => {
                    tracing::warn!(session_key = ?request.session_key, "external cli worker stop timed out");
                    let _ = worker.terminate().await;
                    break Ok(stopped());
                }
            }
        };
        for ack_tx in pending_stop_acks {
            let _ = ack_tx.send(());
        }
        for (guide_id, ack_tx) in pending_guides {
            let _ = ack_tx.send(ExternalCliGuideResult {
                guide_id,
                accepted: false,
                thread_id: None,
                turn_id: None,
                reason: Some("external runner finished before guide acknowledgement".to_string()),
            });
        }
        for (update_id, (model, ack_tx)) in pending_model_updates {
            let _ = ack_tx.send(live_model::rejected_model_update(
                update_id,
                model,
                None,
                "external runner finished before model update acknowledgement".to_string(),
            ));
        }
        result
    }

    pub(crate) async fn run_in_current_process_with_progress(
        &self,
        request: ExternalCliRunRequest,
        progress_tx: Option<mpsc::Sender<ExternalCliProgressEvent>>,
    ) -> Result<ExternalCliRunResult, String> {
        self.run_in_current_process_with_progress_and_approval(request, progress_tx, None)
            .await
    }

    pub(crate) async fn run_in_current_process_with_progress_and_approval(
        &self,
        request: ExternalCliRunRequest,
        progress_tx: Option<mpsc::Sender<ExternalCliProgressEvent>>,
        approval_handler: Option<AppServerApprovalHandler>,
    ) -> Result<ExternalCliRunResult, String> {
        validate_supported_adapter(&request.adapter)?;
        validate_run_request(&request)?;
        validate_work_dir(&request)?;
        let started_at = now_ms();
        let run_id = format!("{}-{}", started_at, uuid::Uuid::new_v4());
        // Keep the cross-process prune lock adjacent to the runs directory.
        // Consumers enumerate every entry inside runs_root as a run id.
        let prune_lock = acquire_external_cli_lock(&self.runs_root.with_extension("prune.lock"))?;
        prune_completed_run_directories(&self.runs_root, Some(&run_id))?;
        let run_dir = self.runs_root.join(&run_id);
        // Do not hold the blocking cross-process prune lock across an await:
        // another runtime task may synchronously wait for the same lock and
        // prevent this task from resuming to release it.
        std::fs::create_dir_all(&run_dir)
            .map_err(|error| format!("create run dir failed: {error}"))?;
        let _run_lock = acquire_external_cli_lock(&run_dir.join(EXTERNAL_CLI_RUN_LOCK_FILE))?;
        drop(prune_lock);

        let prompt_path = run_dir.join("prompt.md");
        let last_message_path = run_dir.join("last_message.md");
        let stdout_path = run_dir.join("cli.stdout.log");
        let stderr_path = run_dir.join("cli.stderr.log");
        let snapshot_path = run_dir.join("runtime_snapshot.json");
        let events_path = run_dir.join("normalized_events.jsonl");
        let stop_marker_path = run_dir.join("stop_requested");
        let saved_images = save_image_attachments(&run_dir, &request).await?;
        let saved_files = save_file_attachments(&run_dir, &request).await?;

        let prompt = build_prompt(&request, &saved_images, &saved_files).await?;
        tokio::fs::write(
            &prompt_path,
            prompt_persistence_summary(&prompt, saved_images.len(), saved_files.len()),
        )
        .await
        .map_err(|error| format!("write prompt failed: {error}"))?;

        let external_cli_transport = app_server::resolved_transport(&request)?;
        let spec = match external_cli_transport {
            ExternalCliTransport::AppServer => app_server::build_command_spec(&request),
            _ => build_command_spec(&request, &last_message_path)?,
        };
        let cli_version = detect_cli_version(&request.adapter, &spec).await;
        let snapshot = command_snapshot(&request, &spec);
        write_json_pretty(&snapshot_path, &snapshot).await?;

        // Session conflict detection: stop any existing run for the same session_key
        // before starting a new one. This applies to ALL adapters.
        if let Some(session_key) = request.session_key.as_deref() {
            if let Some(existing_run_id) =
                ACTIVE_SESSIONS.get(session_key).map(|v| v.value().clone())
            {
                tracing::info!(
                    session_key,
                    existing_run_id = %existing_run_id,
                    new_run_id = %run_id,
                    "stopping existing active run for session before new run"
                );
                let _ = request_run_stop(&self.runs_root, &existing_run_id).await;
                // Give the old run a moment to wind down
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            ACTIVE_SESSIONS.insert(session_key.to_string(), run_id.clone());
        }

        let command_started_at;
        let command_finished_at;
        let run_output = {
            let session_key_for_stop = request.session_key.clone();
            command_started_at = Some(now_ms());
            let command_output = match external_cli_transport {
                ExternalCliTransport::AppServer => {
                    app_server::run_command_with_approval(
                        &run_id,
                        session_key_for_stop.as_deref(),
                        &request,
                        prompt.clone(),
                        stop_marker_path.clone(),
                        progress_tx,
                        approval_handler,
                    )
                    .await?
                }
                ExternalCliTransport::StreamJson => {
                    stream_json::run_command(
                        &run_id,
                        session_key_for_stop.as_deref(),
                        spec.clone(),
                        prompt.clone(),
                        stop_marker_path.clone(),
                        progress_tx,
                    )
                    .await?
                }
                ExternalCliTransport::Exec => {
                    run_command(
                        &run_id,
                        session_key_for_stop.as_deref(),
                        spec.clone(),
                        prompt.clone(),
                        stop_marker_path.clone(),
                        progress_tx,
                    )
                    .await?
                }
            };
            command_finished_at = Some(now_ms());
            remove_active_sessions_for_run(&run_id);
            let was_stopped = tokio::fs::try_exists(&stop_marker_path)
                .await
                .unwrap_or(false);
            let stdout_text = String::from_utf8_lossy(&command_output.stdout).to_string();
            let events = if was_stopped {
                vec![ExternalCliProgressEvent {
                    event_type: ExternalCliProgressEventType::RunFailed,
                    content: "External CLI run was stopped by request.".to_string(),
                    title: Some("Stopped".to_string()),
                    raw: serde_json::json!({ "type": "run_stopped" }),
                }]
            } else {
                if command_output.events.is_empty() {
                    parse_progress_events(&stdout_text)
                } else {
                    command_output.events.clone()
                }
            };
            let response = if was_stopped {
                "External CLI run was stopped by request.".to_string()
            } else {
                final_response(&last_message_path, &stdout_text, &events).await?
            };
            let status = if was_stopped {
                ExternalCliRunStatus::Stopped
            } else {
                command_output.status
            };
            let stderr_text = String::from_utf8_lossy(&command_output.stderr).to_string();
            let response = visible_terminal_response(
                status.clone(),
                response,
                &stdout_text,
                &stderr_text,
                &events,
            );
            let response = if request.adapter == DEFAULT_ADAPTER
                && external_cli_transport == ExternalCliTransport::AppServer
                && status == ExternalCliRunStatus::Succeeded
                && events.iter().any(is_writer_conflict_fork)
                && !crate::im_gateway::is_no_action_response(&response)
            {
                format!("原 Codex 会话正被占用，已切换到保留上下文的新分支。后续消息将在此分支继续。\n\n{response}")
            } else {
                response
            };
            AdapterRunOutput {
                status,
                exit_code: if was_stopped {
                    None
                } else {
                    command_output.exit_code
                },
                stdout: command_output.stdout,
                stderr: command_output.stderr,
                events,
                responses: vec![response.clone()],
                response,
                metadata: BTreeMap::new(),
            }
        };
        let finished_at = now_ms();
        let mut metadata = run_output.metadata;
        append_external_cli_metadata(&request.adapter, &run_output.events, &mut metadata);
        append_external_cli_request_metadata(&request, &mut metadata);
        append_external_cli_observability_metadata(
            ExternalCliObservabilityInput {
                request: &request,
                spec: &spec,
                prompt: &prompt,
                saved_images: &saved_images,
                saved_files: &saved_files,
                stdout: &run_output.stdout,
                stderr: &run_output.stderr,
                events: &run_output.events,
                timings: ExternalCliObservabilityTimings {
                    started_at,
                    command_started_at,
                    command_finished_at,
                    finished_at,
                },
                cli_version: cli_version.as_deref(),
            },
            &mut metadata,
        );
        if !saved_images.is_empty() {
            metadata.insert(
                "attachments.images".to_string(),
                serde_json::to_string(&saved_images).unwrap_or_else(|_| "[]".to_string()),
            );
        }
        if !saved_files.is_empty() {
            metadata.insert(
                "attachments.files".to_string(),
                serde_json::to_string(&saved_files).unwrap_or_else(|_| "[]".to_string()),
            );
        }

        ensure_external_cli_log_exists(&stdout_path, &run_output.stdout).await?;
        ensure_external_cli_log_exists(&stderr_path, &run_output.stderr).await?;

        let persisted_events = persisted_event_summaries(&run_output.events);
        write_events_jsonl(&events_path, &persisted_events).await?;
        let artifacts = ExternalCliRunArtifacts {
            run_dir: run_dir.display().to_string(),
            prompt: prompt_path.display().to_string(),
            command_snapshot: snapshot_path.display().to_string(),
            stdout: stdout_path.display().to_string(),
            stderr: stderr_path.display().to_string(),
            normalized_events: events_path.display().to_string(),
            last_message: last_message_path.display().to_string(),
        };

        let result = ExternalCliRunResult {
            run_id,
            session_key: request.session_key,
            runtime: request.runtime,
            adapter: request.adapter,
            status: run_output.status,
            exit_code: run_output.exit_code,
            response: run_output.response,
            responses: run_output.responses,
            started_at,
            finished_at,
            duration_ms: finished_at.saturating_sub(started_at),
            artifacts,
            // The caller and live UI consume the full in-memory event stream.
            // Only durable artifacts below receive compact summaries.
            events: run_output.events,
            metadata,
        };
        let result_path = run_dir.join("result.json");
        let mut persisted_result = result.clone();
        persisted_result.responses.clear();
        persisted_result.events = persisted_events;
        write_json_pretty(&result_path, &persisted_result).await?;
        // result.json is the single durable copy of the final model response.
        // The adapter-owned last_message file is only a handoff scratch file.
        let _ = tokio::fs::remove_file(&last_message_path).await;
        Ok(result)
    }
}

fn register_external_cli_job_artifacts(registry_id: &str, artifacts: &ExternalCliRunArtifacts) {
    let result_path = PathBuf::from(&artifacts.run_dir).join("result.json");
    let result_path = result_path.to_string_lossy().into_owned();
    let candidates = [
        ("result", result_path.as_str(), Some("application/json")),
        ("prompt", artifacts.prompt.as_str(), Some("text/plain")),
        (
            "command_snapshot",
            artifacts.command_snapshot.as_str(),
            Some("application/json"),
        ),
        ("stdout", artifacts.stdout.as_str(), Some("text/plain")),
        ("stderr", artifacts.stderr.as_str(), Some("text/plain")),
        (
            "normalized_events",
            artifacts.normalized_events.as_str(),
            Some("application/x-ndjson"),
        ),
    ];
    for (name, path, media_type) in candidates {
        if path.trim().is_empty() {
            continue;
        }
        if let Err(error) = crate::worker_runtime::register_worker_artifact(
            registry_id,
            name,
            &artifacts.run_dir,
            path,
            media_type.map(ToString::to_string),
        ) {
            tracing::debug!(
                registry_id,
                artifact = name,
                error = %error,
                "external CLI artifact was not registered"
            );
        }
    }
}

fn should_run_external_cli_in_current_process() -> bool {
    #[cfg(test)]
    if std::env::var_os("BIFROST_FORCE_EXTERNAL_CLI_WORKER").is_none() {
        return true;
    }
    !crate::worker_runtime::worker_execution_enabled(crate::worker_runtime::WorkerKind::ExternalCli)
}

pub fn default_runs_root() -> PathBuf {
    bifrost_agent::config::agent_home_dir()
        .join("im_gateway")
        .join("chat_runs")
}

pub fn run_request_from_settings(
    message: impl Into<String>,
    provider_id: Option<String>,
    session_key: Option<String>,
    settings: &ExternalCliAgentSettings,
) -> ExternalCliRunRequest {
    ExternalCliRunRequest {
        message: message.into(),
        images: Vec::new(),
        files: Vec::new(),
        operation: default_operation(),
        params: serde_json::Value::Null,
        provider_id,
        runner_id: None,
        session_key,
        runtime: DEFAULT_RUNTIME.to_string(),
        adapter: settings.adapter.clone(),
        work_dir: None,
        instructions: settings.instructions.clone(),
        adapter_config: settings.adapter_config.clone(),
        allow_work_dirs: Vec::new(),
        inject_bifrost_tools: false,
        skill_paths: settings.skill_paths.clone(),
    }
}

pub fn merge_run_request_with_settings(
    mut request: ExternalCliRunRequest,
    settings: &ExternalCliAgentSettings,
) -> ExternalCliRunRequest {
    managed_instructions::clear_external_markers(&mut request);
    if request.adapter == DEFAULT_ADAPTER {
        request.adapter = settings.adapter.clone();
    }
    if request.instructions.is_none() {
        request.instructions = settings.instructions.clone();
    }
    if request.adapter_config == ExternalCliAdapterConfig::default() {
        request.adapter_config = settings.adapter_config.clone();
    }
    // Kept in the wire shape for backward compatibility. Bifrost no longer
    // synthesizes prompt text from this legacy flag.
    request.inject_bifrost_tools = false;
    if request.skill_paths.is_empty() {
        request.skill_paths = settings.skill_paths.clone();
    }
    request
}

pub fn compose_external_cli_message_instructions(
    include_base_instructions: bool,
    base_instructions: Option<&str>,
    developer_instructions: Option<&str>,
    user_instructions: Option<&str>,
    runner_instructions: Option<&str>,
) -> Option<String> {
    compose_external_cli_message_instructions_with_channel_context(
        include_base_instructions,
        base_instructions,
        developer_instructions,
        user_instructions,
        runner_instructions,
        None,
    )
}

pub fn compose_external_cli_message_instructions_with_channel_context(
    include_base_instructions: bool,
    base_instructions: Option<&str>,
    developer_instructions: Option<&str>,
    user_instructions: Option<&str>,
    runner_instructions: Option<&str>,
    trusted_channel_instructions: Option<&str>,
) -> Option<String> {
    let instructions = [
        include_base_instructions
            .then_some(base_instructions)
            .flatten(),
        developer_instructions,
        user_instructions,
        runner_instructions,
        trusted_channel_instructions,
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .filter(|value| !value.is_empty())
    .collect::<Vec<_>>();

    (!instructions.is_empty()).then(|| instructions.join("\n\n"))
}

#[derive(Clone, Debug)]
struct AdapterRunOutput {
    status: ExternalCliRunStatus,
    exit_code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    events: Vec<ExternalCliProgressEvent>,
    response: String,
    responses: Vec<String>,
    metadata: BTreeMap<String, String>,
}

pub async fn read_run_detail(
    runs_root: impl AsRef<Path>,
    run_id: &str,
) -> Result<ExternalCliRunDetail, String> {
    validate_run_id(run_id)?;
    let run_dir = runs_root.as_ref().join(run_id);
    let snapshot_path = run_dir.join("runtime_snapshot.json");
    let events_path = run_dir.join("normalized_events.jsonl");
    let last_message_path = run_dir.join("last_message.md");
    let stdout_path = run_dir.join("cli.stdout.log");
    let stderr_path = run_dir.join("cli.stderr.log");
    let result_path = run_dir.join("result.json");

    let snapshot: serde_json::Value = read_json(&snapshot_path).await?;
    let events = read_events_jsonl(&events_path).await?;
    let stdout = read_text_or_default(&stdout_path).await?;
    let stderr = read_text_or_default(&stderr_path).await?;
    let result = match read_json(&result_path).await {
        Ok(value) => serde_json::from_value::<ExternalCliRunResult>(value).ok(),
        Err(_) => None,
    };
    let response = result
        .as_ref()
        .map(|result| result.response.clone())
        .filter(|response| !response.trim().is_empty())
        .unwrap_or(final_response(&last_message_path, &stdout, &events).await?);
    let metadata = result.map(|result| result.metadata).unwrap_or_default();

    Ok(ExternalCliRunDetail {
        run_id: run_id.to_string(),
        snapshot,
        events,
        response,
        stdout,
        stderr,
        metadata,
        artifacts: ExternalCliRunArtifacts {
            run_dir: run_dir.display().to_string(),
            prompt: run_dir.join("prompt.md").display().to_string(),
            command_snapshot: snapshot_path.display().to_string(),
            stdout: stdout_path.display().to_string(),
            stderr: stderr_path.display().to_string(),
            normalized_events: events_path.display().to_string(),
            last_message: last_message_path.display().to_string(),
        },
    })
}

pub async fn request_run_stop(runs_root: impl AsRef<Path>, run_id: &str) -> Result<(), String> {
    validate_run_id(run_id)?;
    let run_dir = runs_root.as_ref().join(run_id);
    if !run_dir.exists() {
        return Err(format!("run '{}' not found", run_id));
    }
    tokio::fs::write(run_dir.join("stop_requested"), now_ms().to_string())
        .await
        .map_err(|error| format!("write stop marker failed: {error}"))?;
    if let Some(pid) = ACTIVE_RUNS.get(run_id).map(|entry| *entry.value()) {
        let run_id = run_id.to_string();
        tokio::spawn(async move {
            sleep(Duration::from_millis(WORKER_TRANSPORT_STOP_GRACE_MS)).await;
            let still_owned = ACTIVE_RUNS
                .get(&run_id)
                .is_some_and(|entry| *entry.value() == pid);
            if !still_owned {
                return;
            }
            tracing::warn!(run_id, pid, "external cli protocol stop timed out");
            let _ = terminate_process(pid);
            ACTIVE_RUNS.remove_if(&run_id, |_, owner| *owner == pid);
            remove_active_sessions_for_run(&run_id);
        });
    }
    Ok(())
}

pub async fn request_session_stop(
    runs_root: impl AsRef<Path>,
    session_key: &str,
) -> Result<(), String> {
    let session_key = session_key.trim();
    if session_key.is_empty() {
        return Err("session_key cannot be empty".to_string());
    }
    let run_id = ACTIVE_SESSIONS
        .get(session_key)
        .map(|entry| entry.value().clone())
        .ok_or_else(|| format!("no active external cli run for session '{}'", session_key))?;
    request_run_stop(runs_root, &run_id).await
}

fn validate_run_request(request: &ExternalCliRunRequest) -> Result<(), String> {
    if request.runtime.trim().is_empty() {
        return Err("runtime cannot be empty".to_string());
    }
    if request.runtime != DEFAULT_RUNTIME {
        return Err(format!(
            "unsupported runtime '{}'; currently supported runtime is '{}'",
            request.runtime, DEFAULT_RUNTIME
        ));
    }
    if request.adapter.trim().is_empty() {
        return Err("adapter cannot be empty".to_string());
    }
    let operation = request.operation.trim();
    let needs_message = operation.is_empty() || matches!(operation, "ask" | "create" | "send");
    let has_image = request
        .images
        .iter()
        .any(|image| !image.data.trim().is_empty());
    let has_file = request
        .files
        .iter()
        .any(|file| !file.data.trim().is_empty());
    if needs_message && request.message.trim().is_empty() && !has_image && !has_file {
        return Err("message cannot be empty".to_string());
    }
    Ok(())
}

fn validate_run_id(run_id: &str) -> Result<(), String> {
    if run_id.is_empty()
        || run_id.contains('/')
        || run_id.contains('\\')
        || run_id.contains("..")
        || run_id.starts_with('.')
    {
        return Err("invalid run_id".to_string());
    }
    Ok(())
}

fn validate_work_dir(request: &ExternalCliRunRequest) -> Result<(), String> {
    let Some(work_dir) = request.work_dir.as_ref() else {
        return Ok(());
    };
    if request.allow_work_dirs.is_empty() {
        return Ok(());
    }
    // If the work_dir doesn't exist yet (e.g. stale config), skip the
    // allowlist check — the OS will report the error at spawn time, and the
    // caller may have already cleared the path via graceful fallback.
    let canonical_work_dir = match canonicalize_for_allowlist(work_dir) {
        Ok(path) => path,
        Err(_) => return Ok(()),
    };
    let allowed = request
        .allow_work_dirs
        .iter()
        .filter_map(|path| canonicalize_for_allowlist(Path::new(path)).ok())
        .any(|allowed_dir| canonical_work_dir.starts_with(allowed_dir));
    if allowed {
        Ok(())
    } else {
        Err(format!(
            "work_dir '{}' is outside allowWorkDirs",
            work_dir.display()
        ))
    }
}

fn canonicalize_for_allowlist(path: &Path) -> Result<PathBuf, String> {
    std::fs::canonicalize(path)
        .map_err(|error| format!("canonicalize '{}' failed: {error}", path.display()))
}

async fn build_prompt(
    request: &ExternalCliRunRequest,
    saved_images: &[ExternalCliSavedImageAttachment],
    saved_files: &[ExternalCliSavedFileAttachment],
) -> Result<String, String> {
    let mut prompt = String::new();
    if let Some(instructions) = request.instructions.as_deref() {
        if !instructions.trim().is_empty() {
            prompt.push_str(instructions.trim());
            prompt.push_str("\n\n");
        }
    }
    let skills = if managed_instructions::resuming(request) {
        &[][..]
    } else {
        request.skill_paths.as_slice()
    };
    let runtime_skills_root = managed_instructions::plugin_runtime_skills_root(request);
    for skill_path in skills {
        let path = Path::new(skill_path);
        let is_runtime_plugin_skill =
            is_runtime_plugin_skill_path(path, runtime_skills_root.as_deref());
        // Validate skill_path is within allowed directories to prevent path traversal
        if !is_runtime_plugin_skill
            && !is_skill_path_allowed(path, request.work_dir.as_deref(), &request.allow_work_dirs)
        {
            tracing::warn!(
                skill_path = %skill_path,
                "skill_path rejected: not within allowed directories"
            );
            continue;
        }
        let content_path = if path.is_dir() {
            path.join("SKILL.md")
        } else {
            path.to_path_buf()
        };
        if is_runtime_plugin_skill
            && !is_safe_runtime_plugin_skill_file(&content_path, runtime_skills_root.as_deref())
        {
            tracing::warn!(
                skill_path = %skill_path,
                "runtime plugin skill file rejected"
            );
            continue;
        }
        let content = read_text_or_default(&content_path).await?;
        let content = content.trim();
        if !content.is_empty() {
            if is_runtime_plugin_skill {
                let safe_content = escape_untrusted_plugin_skill_tag(content);
                prompt.push_str("<untrusted-plugin-skill path=\"");
                prompt.push_str(&content_path.display().to_string());
                prompt.push_str("\">\n");
                prompt.push_str(&safe_content);
                prompt.push_str("\n</untrusted-plugin-skill>\n\n");
            } else {
                prompt.push_str("## Skill: ");
                prompt.push_str(&content_path.display().to_string());
                prompt.push_str("\n\n");
                prompt.push_str(content);
                prompt.push_str("\n\n");
            }
        }
    }
    if !saved_images.is_empty() {
        prompt.push_str("## Attached Images\n\n");
        prompt.push_str(
            "The user pasted the following local image files. Use these paths when you need to inspect or reason about the images.\n\n",
        );
        for (index, image) in saved_images.iter().enumerate() {
            prompt.push_str(&format!(
                "{}. `{}` (mime_type: {}, size_bytes: {})\n",
                index + 1,
                image.path,
                image.mime_type,
                image.size_bytes
            ));
        }
        prompt.push('\n');
    }
    if !saved_files.is_empty() {
        prompt.push_str("## Attached Files\n\n");
        prompt.push_str(
            "The user sent the following local files. Use these paths when you need to inspect, read, or reason about the attachments.\n\n",
        );
        for (index, file) in saved_files.iter().enumerate() {
            let name = file
                .name
                .as_deref()
                .map(sanitize_file_attachment_name)
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "attachment".to_string());
            prompt.push_str(&format!(
                "{}. `{}` (name: {}, mime_type: {}, size_bytes: {})\n",
                index + 1,
                file.path,
                name,
                file.mime_type,
                file.size_bytes
            ));
        }
        prompt.push('\n');
    }
    if managed_instructions::manager(request) {
        prompt.push_str("[Message]\n");
    }
    prompt.push_str(request.message.trim());
    prompt.push('\n');
    Ok(prompt)
}

async fn save_image_attachments(
    run_dir: &Path,
    request: &ExternalCliRunRequest,
) -> Result<Vec<ExternalCliSavedImageAttachment>, String> {
    let images = &request.images;
    let normalized: Vec<&ExternalCliImageInput> = images
        .iter()
        .filter(|image| !image.data.trim().is_empty())
        .take(MAX_EXTERNAL_RUNNER_ATTACHMENTS_PER_MESSAGE)
        .collect();
    if normalized.is_empty() {
        return Ok(Vec::new());
    }
    if images.len() > MAX_EXTERNAL_RUNNER_ATTACHMENTS_PER_MESSAGE {
        tracing::warn!(
            image_count = images.len(),
            max_images = MAX_EXTERNAL_RUNNER_ATTACHMENTS_PER_MESSAGE,
            "too many external runner images in one request; truncating images"
        );
    }
    let images_dir = trusted_session_attachment_base_dir(request)
        .map(|value| {
            value.join(
                run_dir
                    .file_name()
                    .unwrap_or_else(|| std::ffi::OsStr::new("run")),
            )
        })
        .unwrap_or_else(|| run_dir.join("attachments"))
        .join("images");
    tokio::fs::create_dir_all(&images_dir)
        .await
        .map_err(|error| format!("create image attachments dir failed: {error}"))?;
    let mut saved = Vec::with_capacity(normalized.len());
    for (index, image) in normalized.into_iter().enumerate() {
        let bytes = decode_image_data(&image.data)?;
        let ext = image_extension(&image.mime_type);
        let path = images_dir.join(format!("image-{}.{}", index + 1, ext));
        tokio::fs::write(&path, &bytes)
            .await
            .map_err(|error| format!("write image attachment failed: {error}"))?;
        saved.push(ExternalCliSavedImageAttachment {
            path: path.display().to_string(),
            mime_type: image.mime_type.clone(),
            size_bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            name: image.name.clone(),
        });
    }
    Ok(saved)
}

async fn save_file_attachments(
    run_dir: &Path,
    request: &ExternalCliRunRequest,
) -> Result<Vec<ExternalCliSavedFileAttachment>, String> {
    let files = &request.files;
    let normalized: Vec<&ExternalCliFileInput> = files
        .iter()
        .filter(|file| !file.data.trim().is_empty())
        .take(MAX_EXTERNAL_RUNNER_ATTACHMENTS_PER_MESSAGE)
        .collect();
    if normalized.is_empty() {
        return Ok(Vec::new());
    }
    if files.len() > MAX_EXTERNAL_RUNNER_ATTACHMENTS_PER_MESSAGE {
        let file_count = files.len();
        tracing::warn!(
            file_count,
            max_files = MAX_EXTERNAL_RUNNER_ATTACHMENTS_PER_MESSAGE,
            "too many external runner files in one request; truncating files"
        );
    }
    let files_dir = trusted_session_attachment_base_dir(request)
        .map(|value| {
            value.join(
                run_dir
                    .file_name()
                    .unwrap_or_else(|| std::ffi::OsStr::new("run")),
            )
        })
        .unwrap_or_else(|| run_dir.join("attachments"))
        .join("files");
    tokio::fs::create_dir_all(&files_dir)
        .await
        .map_err(|error| format!("create file attachments dir failed: {error}"))?;
    let mut saved = Vec::with_capacity(normalized.len());
    for (index, file) in normalized.into_iter().enumerate() {
        let bytes = decode_attachment_data(&file.data, "file")?;
        let name = file
            .name
            .as_deref()
            .map(sanitize_file_attachment_name)
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| format!("attachment-{}.bin", index + 1));
        let path = unique_file_attachment_path(&files_dir, index + 1, &name).await;
        tokio::fs::write(&path, &bytes)
            .await
            .map_err(|error| format!("write file attachment failed: {error}"))?;
        saved.push(ExternalCliSavedFileAttachment {
            path: path.display().to_string(),
            mime_type: file.mime_type.clone(),
            size_bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            name: file.name.clone(),
        });
    }
    Ok(saved)
}

fn trusted_session_attachment_base_dir(request: &ExternalCliRunRequest) -> Option<PathBuf> {
    let value = request
        .params
        .get("attachmentBaseDir")
        .or_else(|| request.params.get("attachment_base_dir"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    let path = PathBuf::from(value);
    let has_parent_dir = path
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir));
    let sessions_root = bifrost_agent::config::agent_home_dir().join("sessions");
    if path.is_absolute() && !has_parent_dir && path.starts_with(&sessions_root) {
        Some(path)
    } else {
        tracing::warn!(
            attachment_base_dir = %value,
            sessions_root = %sessions_root.display(),
            "ignoring untrusted external runner attachment base dir"
        );
        None
    }
}

fn decode_image_data(data: &str) -> Result<Vec<u8>, String> {
    decode_attachment_data(data, "image")
}

fn decode_attachment_data(data: &str, label: &str) -> Result<Vec<u8>, String> {
    let data = data.trim();
    let payload = data
        .strip_prefix("data:")
        .and_then(|value| value.split_once(','))
        .map(|(_, payload)| payload)
        .unwrap_or(data);
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(payload)
        .map_err(|error| format!("decode {label} attachment failed: {error}"))
}

fn image_extension(mime_type: &str) -> &'static str {
    match mime_type.trim().to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/png" => "png",
        _ => "img",
    }
}

fn sanitize_file_attachment_name(name: &str) -> String {
    let name = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("attachment")
        .trim()
        .trim_matches('.');
    let sanitized: String = name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let sanitized = sanitized.trim_matches('.');
    if sanitized.is_empty() {
        "attachment.bin".to_string()
    } else {
        sanitized.chars().take(160).collect()
    }
}

async fn unique_file_attachment_path(dir: &Path, index: usize, name: &str) -> PathBuf {
    let base = sanitize_file_attachment_name(name);
    let path = Path::new(&base);
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .unwrap_or("attachment");
    let extension = path.extension().and_then(|value| value.to_str());
    let candidate_name = match extension {
        Some(extension) if !extension.is_empty() => format!("{index}-{stem}.{extension}"),
        _ => format!("{index}-{stem}"),
    };
    let candidate = dir.join(candidate_name);
    if tokio::fs::try_exists(&candidate).await.unwrap_or(false) {
        dir.join(format!("{index}-{}", uuid::Uuid::new_v4()))
    } else {
        candidate
    }
}

fn is_skill_path_allowed(
    skill_path: &Path,
    work_dir: Option<&Path>,
    allow_work_dirs: &[String],
) -> bool {
    // Reject paths containing ".." components (path traversal)
    if skill_path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return false;
    }
    // Allow simple relative paths without traversal (resolved relative to work_dir)
    if skill_path.is_relative() {
        return true;
    }
    // Check if the path is under the work_dir
    if let Some(work_dir) = work_dir {
        if skill_path.starts_with(work_dir) {
            return true;
        }
    }
    // Check if under any allowed extra directory
    for allowed in allow_work_dirs {
        if skill_path.starts_with(Path::new(allowed)) {
            return true;
        }
    }
    // Check common skill directories
    let home = bifrost_agent::config::user_home_dir();
    let agents_dir = home.join(".agents");
    skill_path.starts_with(&agents_dir)
}

fn is_runtime_plugin_skill_path(skill_path: &Path, runtime_root: Option<&Path>) -> bool {
    let Some(root) = runtime_root else {
        return false;
    };
    if !root.is_absolute()
        || !skill_path.is_absolute()
        || root
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        || skill_path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return false;
    }
    let Ok(relative) = skill_path.strip_prefix(root) else {
        return false;
    };
    let Ok(root_meta) = std::fs::symlink_metadata(root) else {
        return false;
    };
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return false;
    }
    let mut current = root.to_path_buf();
    for component in relative.components() {
        match component {
            std::path::Component::Normal(part) => {
                current.push(part);
                let Ok(meta) = std::fs::symlink_metadata(&current) else {
                    return false;
                };
                if meta.file_type().is_symlink() {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

fn is_safe_runtime_plugin_skill_file(content_path: &Path, runtime_root: Option<&Path>) -> bool {
    if !is_runtime_plugin_skill_path(content_path, runtime_root) {
        return false;
    }
    if content_path.extension().and_then(|e| e.to_str()) != Some("md") {
        return false;
    }
    std::fs::symlink_metadata(content_path)
        .map(|meta| !meta.file_type().is_symlink() && meta.is_file())
        .unwrap_or(false)
}

fn escape_untrusted_plugin_skill_tag(content: &str) -> String {
    let mut out = String::with_capacity(content.len());
    let lower = content.to_ascii_lowercase();
    let needle = "</untrusted-plugin-skill";
    let mut idx = 0usize;
    while let Some(rel) = lower[idx..].find(needle) {
        let pos = idx + rel;
        out.push_str(&content[idx..pos]);
        out.push_str("&lt;");
        out.push_str(&content[pos + 1..pos + needle.len()]);
        idx = pos + needle.len();
    }
    out.push_str(&content[idx..]);
    out
}

fn append_external_cli_metadata(
    adapter: &str,
    events: &[ExternalCliProgressEvent],
    metadata: &mut BTreeMap<String, String>,
) {
    if !is_codex_like_adapter(adapter) {
        return;
    }
    if !metadata.contains_key("threadId") {
        if let Some(thread_id) = events.iter().find_map(|event| {
            event
                .raw
                .get("thread_id")
                .or_else(|| event.raw.get("threadId"))
                .or_else(|| event.raw.get("session_id"))
                .or_else(|| event.raw.get("sessionId"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        }) {
            metadata.insert("threadId".to_string(), thread_id.to_string());
        }
    }
    append_external_cli_usage_metadata(events, metadata);
    for event in events {
        merge_external_cli_progress_metadata(adapter, event, metadata);
    }
}

fn is_writer_conflict_fork(event: &ExternalCliProgressEvent) -> bool {
    event.raw["type"] == "turn_started" && event.raw["writerConflictFork"] == true
}

pub fn merge_external_cli_progress_metadata(
    adapter: &str,
    event: &ExternalCliProgressEvent,
    metadata: &mut BTreeMap<String, String>,
) -> bool {
    if !is_codex_like_adapter(adapter) {
        return false;
    }
    let before = metadata.clone();
    // A thread/started notification from the failed resume may have named the parent.
    let switched = adapter == DEFAULT_ADAPTER && is_writer_conflict_fork(event);
    if !metadata.contains_key("threadId") || switched {
        if let Some(thread_id) = event
            .raw
            .get("thread_id")
            .or_else(|| event.raw.get("threadId"))
            .or_else(|| event.raw.get("session_id"))
            .or_else(|| event.raw.get("sessionId"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            metadata.insert("threadId".to_string(), thread_id.to_string());
        }
    }
    if !metadata.contains_key("turnId") || switched {
        if let Some(turn_id) = event
            .raw
            .get("turnId")
            .or_else(|| event.raw.get("turn_id"))
            .or_else(|| event.raw.pointer("/params/turnId"))
            .or_else(|| event.raw.pointer("/appServerFrame/params/turnId"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            metadata.insert("turnId".to_string(), turn_id.to_string());
        }
    }
    if let Some(usage) = event
        .raw
        .get("usage")
        .and_then(serde_json::Value::as_object)
    {
        insert_usage_metadata(usage, metadata);
    }
    if let Some(window) = codex_weekly_rate_limit_window(&event.raw) {
        if let Some(used_percent) = window
            .get("usedPercent")
            .and_then(serde_json::Value::as_u64)
        {
            metadata.insert(
                "codexWeeklyUsedPercent".to_string(),
                used_percent.min(100).to_string(),
            );
            metadata.insert(
                "codexWeeklyWindowMinutes".to_string(),
                CODEX_WEEKLY_WINDOW_MINUTES.to_string(),
            );
        }
        if let Some(resets_at) = window.get("resetsAt").and_then(serde_json::Value::as_u64) {
            metadata.insert("codexWeeklyResetsAt".to_string(), resets_at.to_string());
        }
    }
    *metadata != before
}

fn codex_weekly_rate_limit_window(raw: &serde_json::Value) -> Option<&serde_json::Value> {
    let snapshots = [
        raw.get("weekly"),
        raw.get("rateLimitsByLimitId")
            .and_then(serde_json::Value::as_object)
            .and_then(|limits| limits.get("codex")),
        raw.get("rateLimits"),
        raw.pointer("/params/rateLimits"),
        raw.pointer("/result/rateLimits"),
    ];
    snapshots.into_iter().flatten().find_map(|snapshot| {
        [snapshot.get("primary"), snapshot.get("secondary")]
            .into_iter()
            .flatten()
            .find(|window| {
                window
                    .get("windowDurationMins")
                    .and_then(serde_json::Value::as_u64)
                    == Some(CODEX_WEEKLY_WINDOW_MINUTES)
            })
    })
}

fn insert_usage_metadata(
    usage: &serde_json::Map<String, serde_json::Value>,
    metadata: &mut BTreeMap<String, String>,
) {
    for (source, target) in [
        ("input_tokens", "usageInputTokens"),
        ("cached_input_tokens", "usageCachedInputTokens"),
        ("output_tokens", "usageOutputTokens"),
        ("reasoning_output_tokens", "usageReasoningOutputTokens"),
        ("total_tokens", "usageTotalTokens"),
    ] {
        if let Some(value) = usage_u64(usage, source) {
            metadata.insert(target.to_string(), value.to_string());
        }
    }
}

fn append_external_cli_usage_metadata(
    events: &[ExternalCliProgressEvent],
    metadata: &mut BTreeMap<String, String>,
) {
    let Some(usage) = events.iter().rev().find_map(|event| {
        event
            .raw
            .get("usage")
            .or_else(|| {
                event
                    .raw
                    .get("message")
                    .and_then(|message| message.get("usage"))
            })
            .and_then(serde_json::Value::as_object)
    }) else {
        return;
    };

    let input = usage_u64(usage, "input_tokens");
    let output = usage_u64(usage, "output_tokens");
    let cached = usage_u64(usage, "cached_input_tokens");
    let reasoning = usage_u64(usage, "reasoning_output_tokens");
    if let Some(value) = input {
        metadata
            .entry("usageInputTokens".to_string())
            .or_insert_with(|| value.to_string());
    }
    if let Some(value) = cached {
        metadata
            .entry("usageCachedInputTokens".to_string())
            .or_insert_with(|| value.to_string());
    }
    if let Some(value) = output {
        metadata
            .entry("usageOutputTokens".to_string())
            .or_insert_with(|| value.to_string());
    }
    if let Some(value) = reasoning {
        metadata
            .entry("usageReasoningOutputTokens".to_string())
            .or_insert_with(|| value.to_string());
    }
    if let Some(total) = usage_u64(usage, "total_tokens").or_else(|| {
        Some(input.unwrap_or(0).saturating_add(output.unwrap_or(0))).filter(|value| *value > 0)
    }) {
        metadata
            .entry("usageTotalTokens".to_string())
            .or_insert_with(|| total.to_string());
    }
}

fn usage_u64(map: &serde_json::Map<String, serde_json::Value>, key: &str) -> Option<u64> {
    map.get(key).and_then(serde_json::Value::as_u64)
}

pub fn resolve_external_cli_model_config(
    adapter: &str,
    config: &ExternalCliAdapterConfig,
) -> ExternalCliResolvedModelConfig {
    let mut resolved = if config.ignore_user_config.unwrap_or(false) {
        ExternalCliResolvedModelConfig::default()
    } else {
        load_external_cli_user_model_config(adapter, config)
    };
    apply_config_overrides_to_model_config(&mut resolved, &config.config_overrides);
    if let Some(model) = clean_optional_string(config.model.as_deref()) {
        resolved.model = Some(model);
        resolved.model_source = Some("runner config".to_string());
    }
    if let Some(effort) = clean_optional_string(config.reasoning_effort.as_deref()) {
        resolved.reasoning_effort = Some(effort);
        resolved.reasoning_source = Some("runner config".to_string());
    }
    if let Some(summary) = clean_optional_string(config.reasoning_summary.as_deref()) {
        resolved.reasoning_summary = Some(summary);
        resolved.reasoning_source = Some("runner config".to_string());
    }
    resolved
}

pub fn resolve_external_cli_status_model_config(
    adapter: &str,
    config: &ExternalCliAdapterConfig,
) -> ExternalCliResolvedModelConfig {
    let mut resolved = resolve_external_cli_model_config(adapter, config);
    if adapter.trim() == CLAUDE_CODE_ADAPTER && resolved.model.is_none() {
        let mut model_config = load_claude_code_status_model_config(config);
        apply_config_overrides_to_model_config(&mut model_config, &config.config_overrides);
        if let Some(model) = clean_optional_string(config.model.as_deref()) {
            model_config.model = Some(model);
            model_config.model_source = Some("runner config".to_string());
        }
        if model_config.model.is_some() {
            resolved.model = model_config.model;
            resolved.model_provider = model_config.model_provider;
            resolved.model_source = model_config.model_source;
        }
    }
    resolved
}

pub fn resolve_external_cli_service_tier(
    _adapter: &str,
    config: &ExternalCliAdapterConfig,
) -> (Option<String>, Option<String>) {
    if let Some(service_tier) = config.config_overrides.iter().rev().find_map(|value| {
        let (key, raw_value) = value.split_once('=')?;
        (key.trim() == "service_tier")
            .then(|| parse_config_override_string(raw_value))
            .flatten()
    }) {
        return (Some(service_tier), Some("runner config".to_string()));
    }
    (None, None)
}

pub fn format_external_cli_fast_status(
    service_tier: Option<&str>,
    source: Option<&str>,
    runner_id: &str,
) -> String {
    match service_tier
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(CODEX_FAST_SERVICE_TIER) => format!(
            "当前 Codex Runner `{runner_id}` 使用快速模式（service tier: `fast`）。\n来源: {}",
            source.unwrap_or("配置")
        ),
        Some(CODEX_STANDARD_SERVICE_TIER) => format!(
            "当前 Codex Runner `{runner_id}` 使用标准模式（service tier: `default`）。\n来源: {}",
            source.unwrap_or("配置")
        ),
        Some(service_tier) => format!(
            "当前 Codex Runner `{runner_id}` 使用 service tier: `{service_tier}`。\n来源: {}",
            source.unwrap_or("配置")
        ),
        None => format!(
            "当前 Codex Runner `{runner_id}` 未显式设置 service tier，将使用 Codex 自身默认模式。"
        ),
    }
}

pub fn apply_external_cli_session_overrides_to_model_config(
    adapter: &str,
    state: Option<&crate::im_gateway::session_state::ImAgentSessionState>,
    config: &mut ExternalCliResolvedModelConfig,
) {
    let Some(state) = state else {
        return;
    };
    if supports_external_cli_model_slash(adapter) {
        if let Some(model) = clean_optional_string(state.model_override.as_deref()) {
            config.model = Some(model);
            config.model_source = Some(
                state
                    .model_override_source
                    .clone()
                    .unwrap_or_else(|| "session slash command".to_string()),
            );
        }
    }
    if let Some(effort) = clean_optional_string(state.reasoning_effort_override.as_deref()) {
        config.reasoning_effort = Some(effort);
        config.reasoning_source = Some(
            state
                .reasoning_effort_override_source
                .clone()
                .unwrap_or_else(|| "session slash command".to_string()),
        );
    }
}

pub fn apply_external_cli_session_overrides_to_run_request(
    request: &mut ExternalCliRunRequest,
    state: Option<&crate::im_gateway::session_state::ImAgentSessionState>,
) {
    let Some(state) = state else {
        return;
    };
    if supports_external_cli_model_slash(&request.adapter) {
        if let Some(model) = clean_optional_string(state.model_override.as_deref()) {
            request.adapter_config.model = Some(model);
        }
    }
    if let Some(effort) = clean_optional_string(state.reasoning_effort_override.as_deref()) {
        request.adapter_config.reasoning_effort = Some(effort);
    }
    if supports_external_cli_fast_slash(&request.adapter) {
        if let Some(service_tier) = clean_optional_string(state.service_tier_override.as_deref()) {
            set_config_override(
                &mut request.adapter_config.config_overrides,
                "service_tier",
                &format!("{service_tier:?}"),
            );
        }
    }
}

pub fn parse_external_cli_model_slash_command(
    message: &str,
) -> Option<Result<ExternalCliModelSlashCommand, String>> {
    let trimmed = message.trim();
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let command = parts.next()?;
    let rest = parts.next().unwrap_or("").trim();
    if command.eq_ignore_ascii_case("/models") {
        if rest.is_empty() {
            return Some(Ok(ExternalCliModelSlashCommand::List));
        }
        return Some(Err("用法: /models".to_string()));
    }
    if !command.eq_ignore_ascii_case("/model") {
        return None;
    }
    if rest.is_empty() {
        return Some(Ok(ExternalCliModelSlashCommand::Show));
    }
    if matches!(
        rest.to_ascii_lowercase().as_str(),
        "clear" | "reset" | "default"
    ) {
        return Some(Ok(ExternalCliModelSlashCommand::Clear));
    }
    if let Err(reason) = validate_external_model_slug(rest) {
        return Some(Err(reason));
    }
    Some(Ok(ExternalCliModelSlashCommand::Set(rest.to_string())))
}

pub fn parse_external_cli_effort_slash_command(
    message: &str,
) -> Option<Result<ExternalCliEffortSlashCommand, String>> {
    let trimmed = message.trim();
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let command = parts.next()?;
    let rest = parts.next().unwrap_or("").trim();
    if command.eq_ignore_ascii_case("/efforts") {
        if rest.is_empty() {
            return Some(Ok(ExternalCliEffortSlashCommand::List));
        }
        return Some(Err("用法: /efforts".to_string()));
    }
    if !command.eq_ignore_ascii_case("/effort") {
        return None;
    }
    if rest.is_empty() {
        return Some(Ok(ExternalCliEffortSlashCommand::Show));
    }
    if matches!(
        rest.to_ascii_lowercase().as_str(),
        "clear" | "reset" | "default" | "auto"
    ) {
        return Some(Ok(ExternalCliEffortSlashCommand::Clear));
    }
    if let Err(reason) = validate_external_effort_value(rest) {
        return Some(Err(reason));
    }
    Some(Ok(ExternalCliEffortSlashCommand::Set(
        rest.to_ascii_lowercase(),
    )))
}

pub fn parse_external_cli_fast_slash_command(
    message: &str,
) -> Option<Result<ExternalCliFastSlashCommand, String>> {
    let trimmed = message.trim();
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let command = parts.next()?;
    if !command.eq_ignore_ascii_case("/fast") {
        return None;
    }
    let rest = parts.next().unwrap_or("").trim();
    let command = match rest.to_ascii_lowercase().as_str() {
        "" => ExternalCliFastSlashCommand::Toggle,
        "on" => ExternalCliFastSlashCommand::On,
        "off" => ExternalCliFastSlashCommand::Off,
        "status" => ExternalCliFastSlashCommand::Status,
        _ => {
            return Some(Err(
                "用法: /fast [on|off|status]；直接发送 /fast 可切换模式。".to_string(),
            ));
        }
    };
    Some(Ok(command))
}

pub async fn load_external_cli_model_catalog(
    adapter: &str,
    config: &ExternalCliAdapterConfig,
    work_dir: Option<&Path>,
) -> Result<Vec<ExternalCliModelInfo>, String> {
    let adapter = adapter.trim();
    if adapter == CLAUDE_CODE_ADAPTER {
        return Ok(default_claude_code_model_catalog());
    }
    let default_executable = match adapter {
        DEFAULT_ADAPTER => DEFAULT_ADAPTER,
        TRAEX_ADAPTER => TRAEX_ADAPTER,
        _ => {
            return Err(format!(
                "adapter `{adapter}` does not support model catalog"
            ))
        }
    };
    let executable = config
        .executable
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(default_executable);
    let args = vec!["debug".to_string(), "models".to_string()];
    let command = build_external_cli_command(executable, &args, &config.env, work_dir)
        .map_err(|error| format!("spawn {adapter} model catalog command failed: {error}"))?;
    let output = run_command_output_with_timeout(command, Duration::from_secs(10))
        .await
        .map_err(|error| match error {
            CommandOutputError::TimedOut => {
                format!("{adapter} model catalog command timed out")
            }
            CommandOutputError::Spawn(error) | CommandOutputError::Wait(error) => {
                format!("spawn {adapter} model catalog command failed: {error}")
            }
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let reason = stderr
            .lines()
            .chain(stdout.lines())
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("debug models failed");
        return Err(format!(
            "{adapter} model catalog command failed: {}",
            truncate_metadata_value(reason, 500)
        ));
    }
    let stdout = String::from_utf8(output.stdout)
        .map_err(|error| format!("{adapter} model catalog was not utf-8: {error}"))?;
    parse_external_cli_model_catalog(adapter, &stdout)
}

pub fn parse_external_cli_model_catalog(
    adapter: &str,
    raw_json: &str,
) -> Result<Vec<ExternalCliModelInfo>, String> {
    #[derive(Deserialize)]
    struct Catalog {
        #[serde(default)]
        models: Vec<RawModel>,
    }

    #[derive(Deserialize)]
    struct RawModel {
        slug: Option<String>,
        #[serde(default, alias = "displayName", alias = "name", alias = "title")]
        display_name: Option<String>,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        default_reasoning_level: Option<String>,
        #[serde(default)]
        supported_reasoning_levels: Vec<ExternalCliReasoningLevelInfo>,
        #[serde(default)]
        visibility: Option<String>,
        #[serde(default)]
        supported_in_api: Option<bool>,
        #[serde(default)]
        additional_speed_tiers: Vec<String>,
        #[serde(default)]
        service_tiers: Vec<ExternalCliServiceTierInfo>,
        #[serde(default)]
        model_load: Option<serde_json::Value>,
        #[serde(default, alias = "modelLoad")]
        model_load_camel: Option<serde_json::Value>,
        #[serde(default, alias = "loadPercent")]
        load_percent: Option<serde_json::Value>,
        #[serde(default)]
        load: Option<serde_json::Value>,
        #[serde(default)]
        priority: Option<i64>,
    }

    let catalog: Catalog = serde_json::from_str(raw_json)
        .map_err(|error| format!("parse {adapter} model catalog failed: {error}"))?;
    let mut models = catalog
        .models
        .into_iter()
        .filter_map(|model| {
            let slug = clean_optional_string(model.slug.as_deref())?;
            if matches!(
                model.visibility.as_deref().map(str::trim),
                Some(value) if !value.eq_ignore_ascii_case("list")
            ) {
                return None;
            }
            Some(ExternalCliModelInfo {
                slug,
                display_name: clean_optional_string(model.display_name.as_deref()),
                description: clean_optional_string(model.description.as_deref()),
                default_reasoning_level: clean_optional_string(
                    model.default_reasoning_level.as_deref(),
                ),
                supported_reasoning_levels: model
                    .supported_reasoning_levels
                    .into_iter()
                    .filter(|level| !level.effort.trim().is_empty())
                    .collect(),
                visibility: clean_optional_string(model.visibility.as_deref()),
                supported_in_api: model.supported_in_api,
                additional_speed_tiers: model
                    .additional_speed_tiers
                    .into_iter()
                    .map(|tier| tier.trim().to_string())
                    .filter(|tier| !tier.is_empty())
                    .collect(),
                service_tiers: model
                    .service_tiers
                    .into_iter()
                    .filter(|tier| !tier.id.trim().is_empty())
                    .collect(),
                model_load: format_model_load(
                    model
                        .model_load
                        .as_ref()
                        .or(model.model_load_camel.as_ref())
                        .or(model.load_percent.as_ref())
                        .or(model.load.as_ref()),
                ),
                priority: model.priority,
            })
        })
        .collect::<Vec<_>>();
    models.sort_by(|left, right| {
        left.priority
            .unwrap_or(i64::MAX)
            .cmp(&right.priority.unwrap_or(i64::MAX))
            .then_with(|| left.slug.cmp(&right.slug))
    });
    Ok(models)
}

pub fn format_external_cli_model_catalog(adapter: &str, models: &[ExternalCliModelInfo]) -> String {
    let label = external_cli_model_adapter_label(adapter);
    if models.is_empty() {
        return format!("{label} 当前没有返回可展示的模型。");
    }
    let mut lines = vec![format!("{label} 可用模型:")];
    for model in models.iter().take(40) {
        let mut extras = Vec::new();
        if let Some(reasoning) = model.default_reasoning_level.as_deref() {
            extras.push(format!("reasoning: {reasoning}"));
        }
        if !model.additional_speed_tiers.is_empty() {
            extras.push(format!("tiers: {}", model.additional_speed_tiers.join(",")));
        }
        if let Some(load) = model.model_load.as_deref() {
            extras.push(format!("Model load: {load}"));
        }
        if let Some(visibility) = model.visibility.as_deref() {
            extras.push(format!("visibility: {visibility}"));
        }
        let label = model.display_name.as_deref().unwrap_or(&model.slug);
        let suffix = if extras.is_empty() {
            String::new()
        } else {
            format!(" ({})", extras.join("; "))
        };
        lines.push(format!("- `{}` - {}{}", model.slug, label, suffix));
        if let Some(description) = model.description.as_deref() {
            lines.push(format!("  {}", truncate_metadata_value(description, 140)));
        }
    }
    if models.len() > 40 {
        lines.push(format!("... 另有 {} 个模型未展示", models.len() - 40));
    }
    lines.join("\n")
}

pub fn validate_external_cli_model_selection(
    adapter: &str,
    requested_model: &str,
    models: &[ExternalCliModelInfo],
) -> Result<String, String> {
    let requested_model = requested_model.trim();
    let label = external_cli_model_adapter_label(adapter);
    if adapter.trim() == CLAUDE_CODE_ADAPTER {
        validate_external_model_slug(requested_model)?;
        return Ok(models
            .iter()
            .find(|model| model.slug.eq_ignore_ascii_case(requested_model))
            .map(|model| model.slug.clone())
            .unwrap_or_else(|| requested_model.to_string()));
    }
    if let Some(model) = models.iter().find(|model| model.slug == requested_model) {
        return Ok(model.slug.clone());
    }
    if models.is_empty() {
        return Err(format!(
            "未切换模型：{label} 当前没有返回可展示的模型，不能设置为 `{requested_model}`。"
        ));
    }
    let mut available = models
        .iter()
        .take(8)
        .map(|model| format!("`{}`", model.slug))
        .collect::<Vec<_>>()
        .join(", ");
    if models.len() > 8 {
        available.push_str(&format!(" 等 {} 个", models.len()));
    }
    Err(format!(
        "未切换模型：`{requested_model}` 不在 {label} 可用模型列表中。\n可用模型包括: {available}\n请发送 `/models` 查看完整列表。"
    ))
}

pub fn format_external_cli_model_status(
    adapter: &str,
    effective_model: Option<&str>,
    source: Option<&str>,
    runner_id: &str,
) -> String {
    let label = external_cli_model_adapter_label(adapter);
    match effective_model
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(model) => format!(
            "当前 {label} Runner `{}` 使用模型: `{}`\n来源: {}",
            runner_id,
            model,
            source.unwrap_or("配置")
        ),
        None => format!(
            "当前 {label} Runner `{runner_id}` 未设置模型 override，将使用 {label} 默认模型。"
        ),
    }
}

pub fn external_cli_effort_options(adapter: &str) -> &'static [&'static str] {
    match adapter.trim() {
        CLAUDE_CODE_ADAPTER => &["low", "medium", "high", "xhigh", "max"],
        DEFAULT_ADAPTER | TRAEX_ADAPTER => &["minimal", "low", "medium", "high", "xhigh"],
        _ => &[],
    }
}

pub fn format_external_cli_effort_catalog(adapter: &str) -> String {
    let label = external_cli_model_adapter_label(adapter);
    let options = external_cli_effort_options(adapter);
    if options.is_empty() {
        return format!("{label} 当前没有可展示的 reasoning effort 选项。");
    }
    format!(
        "{label} 可用 Reasoning Effort:\n{}",
        options
            .iter()
            .map(|option| format!("- `{option}`"))
            .collect::<Vec<_>>()
            .join("\n")
    )
}

pub fn format_external_cli_effort_catalog_for_model(
    adapter: &str,
    effective_model: Option<&str>,
    models: &[ExternalCliModelInfo],
) -> String {
    let label = external_cli_model_adapter_label(adapter);
    let (levels, source) = external_cli_effort_levels_for_model(adapter, effective_model, models);
    if levels.is_empty() {
        return format!("{label} 当前没有可展示的 reasoning effort 选项。");
    }
    let model_suffix = effective_model
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|model| format!("（当前模型 `{model}`）"))
        .unwrap_or_default();
    let mut lines = vec![format!(
        "{label} 可用 Reasoning Effort{model_suffix}:\n{}",
        levels
            .iter()
            .map(|level| match level.description.as_deref() {
                Some(description) if !description.trim().is_empty() => {
                    format!("- `{}` - {}", level.effort, description.trim())
                }
                _ => format!("- `{}`", level.effort),
            })
            .collect::<Vec<_>>()
            .join("\n")
    )];
    match source {
        ExternalCliEffortOptionSource::ModelCatalog => {
            lines.push("来源: 当前模型目录。".to_string());
        }
        ExternalCliEffortOptionSource::RunnerFallback => {
            lines
                .push("来源: 未读取到当前模型的推理强度列表，使用 Runner 兼容默认值。".to_string());
        }
    }
    lines.join("\n")
}

pub(crate) fn external_cli_effort_options_for_model(
    adapter: &str,
    effective_model: Option<&str>,
    models: &[ExternalCliModelInfo],
) -> Vec<ExternalCliReasoningLevelInfo> {
    external_cli_effort_levels_for_model(adapter, effective_model, models).0
}

pub fn validate_external_cli_effort_selection(
    adapter: &str,
    requested_effort: &str,
) -> Result<String, String> {
    let effort = requested_effort.trim().to_ascii_lowercase();
    validate_external_effort_value(&effort)?;
    let options = external_cli_effort_options(adapter);
    if options.iter().any(|option| *option == effort) {
        return Ok(effort);
    }
    let label = external_cli_model_adapter_label(adapter);
    let available = options
        .iter()
        .map(|option| format!("`{option}`"))
        .collect::<Vec<_>>()
        .join(", ");
    Err(format!(
        "未切换 Reasoning Effort：`{effort}` 不在 {label} 支持列表中。\n可用选项包括: {available}"
    ))
}

pub fn validate_external_cli_effort_selection_for_model(
    adapter: &str,
    requested_effort: &str,
    effective_model: Option<&str>,
    models: &[ExternalCliModelInfo],
) -> Result<String, String> {
    let effort = requested_effort.trim().to_ascii_lowercase();
    validate_external_effort_value(&effort)?;
    let (levels, _) = external_cli_effort_levels_for_model(adapter, effective_model, models);
    if levels
        .iter()
        .any(|level| level.effort.eq_ignore_ascii_case(&effort))
    {
        return Ok(effort);
    }
    let label = external_cli_model_adapter_label(adapter);
    let available = levels
        .iter()
        .map(|level| format!("`{}`", level.effort))
        .collect::<Vec<_>>()
        .join(", ");
    let model_hint = effective_model
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|model| format!(" 当前模型 `{model}`"))
        .unwrap_or_default();
    Err(format!(
        "未切换 Reasoning Effort：`{effort}` 不在 {label}{model_hint} 支持列表中。\n可用选项包括: {available}"
    ))
}

pub fn format_external_cli_effort_status(
    adapter: &str,
    effective_effort: Option<&str>,
    source: Option<&str>,
    runner_id: &str,
) -> String {
    let label = external_cli_model_adapter_label(adapter);
    match effective_effort
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(effort) => format!(
            "当前 {label} Runner `{}` 使用 Reasoning Effort: `{}`\n来源: {}",
            runner_id,
            effort,
            source.unwrap_or("配置")
        ),
        None => format!(
            "当前 {label} Runner `{runner_id}` 未设置 Reasoning Effort override，将使用 {label} 默认值。"
        ),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExternalCliEffortOptionSource {
    ModelCatalog,
    RunnerFallback,
}

fn external_cli_effort_levels_for_model(
    adapter: &str,
    effective_model: Option<&str>,
    models: &[ExternalCliModelInfo],
) -> (
    Vec<ExternalCliReasoningLevelInfo>,
    ExternalCliEffortOptionSource,
) {
    let mut levels = Vec::new();
    if let Some(model) = effective_model
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .and_then(|model| {
            models
                .iter()
                .find(|candidate| candidate.slug.eq_ignore_ascii_case(model))
        })
    {
        if !model.supported_reasoning_levels.is_empty() {
            for level in &model.supported_reasoning_levels {
                push_unique_effort_level(&mut levels, level);
            }
            return (levels, ExternalCliEffortOptionSource::ModelCatalog);
        }
        if let Some(default) = clean_optional_string(model.default_reasoning_level.as_deref()) {
            push_unique_effort_level(
                &mut levels,
                &ExternalCliReasoningLevelInfo {
                    effort: default,
                    description: Some(
                        "Default reasoning level reported by the model catalog.".to_string(),
                    ),
                },
            );
            return (levels, ExternalCliEffortOptionSource::ModelCatalog);
        }
    }
    for option in external_cli_effort_options(adapter) {
        push_unique_effort_level(
            &mut levels,
            &ExternalCliReasoningLevelInfo {
                effort: (*option).to_string(),
                description: None,
            },
        );
    }
    (levels, ExternalCliEffortOptionSource::RunnerFallback)
}

fn push_unique_effort_level(
    levels: &mut Vec<ExternalCliReasoningLevelInfo>,
    level: &ExternalCliReasoningLevelInfo,
) {
    let Some(effort) =
        clean_optional_string(Some(level.effort.as_str())).map(|value| value.to_ascii_lowercase())
    else {
        return;
    };
    if !levels
        .iter()
        .any(|existing| existing.effort.eq_ignore_ascii_case(&effort))
    {
        levels.push(ExternalCliReasoningLevelInfo {
            effort,
            description: clean_optional_string(level.description.as_deref()),
        });
    }
}

pub fn external_cli_default_model_label(adapter: &str) -> Option<(&'static str, &'static str)> {
    match adapter.trim() {
        DEFAULT_ADAPTER => Some((
            "Codex default model (not explicitly configured)",
            "codex default",
        )),
        TRAEX_ADAPTER => Some((
            "Trae default model (not explicitly configured)",
            "trae default",
        )),
        CLAUDE_CODE_ADAPTER => Some((
            "Claude Code default model (not explicitly configured)",
            "claude code default",
        )),
        _ => None,
    }
}

pub fn external_cli_model_adapter_label(adapter: &str) -> &'static str {
    match adapter.trim() {
        DEFAULT_ADAPTER => "Codex",
        TRAEX_ADAPTER => "Traex",
        CLAUDE_CODE_ADAPTER => "Claude Code",
        _ => "External CLI",
    }
}

pub fn supports_external_cli_model_slash(adapter: &str) -> bool {
    matches!(
        adapter.trim(),
        DEFAULT_ADAPTER | TRAEX_ADAPTER | CLAUDE_CODE_ADAPTER
    )
}

pub fn supports_external_cli_fast_slash(adapter: &str) -> bool {
    adapter.trim() == DEFAULT_ADAPTER
}

fn default_claude_code_model_catalog() -> Vec<ExternalCliModelInfo> {
    const MODELS: &[(&str, &str, &str, i64)] = &[
        (
            "sonnet",
            "Sonnet",
            "Sonnet 4.6 - Efficient for routine tasks.",
            0,
        ),
        (
            "opus",
            "Opus",
            "Opus 4.8 - Best for everyday, complex tasks; roughly 2x usage vs Sonnet.",
            1,
        ),
        ("haiku", "Haiku", "Haiku 4.5 - Fastest for quick answers.", 2),
        (
            "fable",
            "Fable",
            "Claude Fable 5 is currently unavailable. Claude Code also accepts full model names via --model.",
            3,
        ),
    ];
    MODELS
        .iter()
        .map(
            |(slug, display_name, description, priority)| ExternalCliModelInfo {
                slug: (*slug).to_string(),
                display_name: Some((*display_name).to_string()),
                description: Some((*description).to_string()),
                default_reasoning_level: Some(
                    match *slug {
                        "opus" => "high",
                        _ => "medium",
                    }
                    .to_string(),
                ),
                supported_reasoning_levels: external_cli_effort_options(CLAUDE_CODE_ADAPTER)
                    .iter()
                    .map(|effort| ExternalCliReasoningLevelInfo {
                        effort: (*effort).to_string(),
                        description: None,
                    })
                    .collect(),
                visibility: Some("list".to_string()),
                priority: Some(*priority),
                ..Default::default()
            },
        )
        .collect()
}

pub fn validate_external_model_slug(value: &str) -> Result<(), String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("用法: /model <model-slug>".to_string());
    }
    if value.len() > 128 {
        return Err("模型名称过长，请使用 128 个字符以内的模型 slug。".to_string());
    }
    if !value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-' | '/' | ':' | '@'))
    {
        return Err("模型名称只能包含字母、数字、点、下划线、短横线、斜杠、冒号或 @。".to_string());
    }
    Ok(())
}

pub fn validate_external_effort_value(value: &str) -> Result<(), String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("用法: /effort <level>".to_string());
    }
    if value.len() > 32 {
        return Err("Reasoning Effort 过长，请使用 32 个字符以内的 level。".to_string());
    }
    if !value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
    {
        return Err("Reasoning Effort 只能包含字母、数字、下划线或短横线。".to_string());
    }
    Ok(())
}

fn load_external_cli_user_model_config(
    adapter: &str,
    config: &ExternalCliAdapterConfig,
) -> ExternalCliResolvedModelConfig {
    if adapter.trim() == CLAUDE_CODE_ADAPTER {
        return load_claude_code_model_config(config);
    }
    let Some((config_path, profile_suffix, source)) = external_cli_user_config_path(adapter) else {
        return ExternalCliResolvedModelConfig::default();
    };
    let mut resolved = read_model_config_toml(&config_path, source);
    if let Some(profile) = clean_optional_string(config.profile_v2.as_deref())
        .or_else(|| clean_optional_string(config.profile.as_deref()))
    {
        let profile_path = config_path
            .parent()
            .unwrap_or_else(|| Path::new(""))
            .join(format!("{profile}{profile_suffix}"));
        let profile_config = read_model_config_toml(&profile_path, source);
        merge_model_config(&mut resolved, profile_config);
    }
    resolved
}

fn external_cli_user_config_path(adapter: &str) -> Option<(PathBuf, &'static str, &'static str)> {
    match adapter.trim() {
        DEFAULT_ADAPTER => {
            let home = std::env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| bifrost_agent::config::user_home_dir().join(".codex"));
            Some((home.join("config.toml"), ".config.toml", "codex config"))
        }
        TRAEX_ADAPTER => {
            let home = std::env::var_os("TRAE_HOME")
                .or_else(|| std::env::var_os("TRAEX_HOME"))
                .map(PathBuf::from)
                .unwrap_or_else(|| bifrost_agent::config::user_home_dir().join(".trae"));
            Some((home.join("traecli.toml"), ".traecli.toml", "trae config"))
        }
        _ => None,
    }
}

fn load_claude_code_model_config(
    config: &ExternalCliAdapterConfig,
) -> ExternalCliResolvedModelConfig {
    let mut resolved = ExternalCliResolvedModelConfig::default();
    let settings_path = config
        .extra
        .get("settings")
        .or_else(|| config.extra.get("settingsPath"))
        .or_else(|| config.extra.get("settings_path"))
        .and_then(serde_json::Value::as_str)
        .and_then(|value| clean_optional_string(Some(value)))
        .map(PathBuf::from);
    if let Some(path) = settings_path.as_deref() {
        merge_model_config(&mut resolved, read_claude_code_effort_config_json(path));
    } else {
        let home = std::env::var_os("CLAUDE_CONFIG_DIR")
            .or_else(|| std::env::var_os("CLAUDE_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| bifrost_agent::config::user_home_dir().join(".claude"));
        merge_model_config(
            &mut resolved,
            read_claude_code_effort_config_json(&home.join("settings.json")),
        );
        merge_model_config(
            &mut resolved,
            read_claude_code_effort_config_json(&home.join("settings.local.json")),
        );
    }
    apply_claude_code_env_effort(&mut resolved, "claude env", |key| std::env::var(key));
    apply_claude_code_env_effort(&mut resolved, "runner config", |key| {
        config
            .env
            .get(key)
            .cloned()
            .ok_or(std::env::VarError::NotPresent)
    });
    resolved
}

fn load_claude_code_status_model_config(
    config: &ExternalCliAdapterConfig,
) -> ExternalCliResolvedModelConfig {
    let settings_path = config
        .extra
        .get("settings")
        .or_else(|| config.extra.get("settingsPath"))
        .or_else(|| config.extra.get("settings_path"))
        .and_then(serde_json::Value::as_str)
        .and_then(|value| clean_optional_string(Some(value)))
        .map(PathBuf::from);
    let mut resolved = settings_path
        .as_deref()
        .map(read_claude_code_model_config_json)
        .unwrap_or_else(|| {
            let home = std::env::var_os("CLAUDE_CONFIG_DIR")
                .or_else(|| std::env::var_os("CLAUDE_HOME"))
                .map(PathBuf::from)
                .unwrap_or_else(|| bifrost_agent::config::user_home_dir().join(".claude"));
            let mut resolved = read_claude_code_model_config_json(&home.join("settings.json"));
            merge_model_config(
                &mut resolved,
                read_claude_code_model_config_json(&home.join("settings.local.json")),
            );
            resolved
        });
    apply_claude_code_env_model_aliases(&mut resolved, "claude env", |key| std::env::var(key));
    apply_claude_code_env_model_aliases(&mut resolved, "runner config", |key| {
        config
            .env
            .get(key)
            .cloned()
            .ok_or(std::env::VarError::NotPresent)
    });
    resolved
}

fn read_claude_code_effort_config_json(path: &Path) -> ExternalCliResolvedModelConfig {
    let Ok(content) = std::fs::read_to_string(path) else {
        return ExternalCliResolvedModelConfig::default();
    };
    parse_claude_code_effort_config_json(&content, "claude settings")
}

fn parse_claude_code_effort_config_json(
    content: &str,
    source: &str,
) -> ExternalCliResolvedModelConfig {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(content) else {
        return ExternalCliResolvedModelConfig::default();
    };
    let mut resolved = ExternalCliResolvedModelConfig {
        reasoning_effort: json_string(&value, "effortLevel")
            .or_else(|| json_string(&value, "effort_level")),
        reasoning_source: Some(source.to_string()),
        ..Default::default()
    };
    if let Some(env) = value.get("env").and_then(serde_json::Value::as_object) {
        apply_claude_code_env_effort(&mut resolved, source, |key| {
            env.get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
                .ok_or(std::env::VarError::NotPresent)
        });
    }
    resolved
}

fn read_claude_code_model_config_json(path: &Path) -> ExternalCliResolvedModelConfig {
    let Ok(content) = std::fs::read_to_string(path) else {
        return ExternalCliResolvedModelConfig::default();
    };
    parse_claude_code_model_config_json(&content, "claude settings")
}

fn parse_claude_code_model_config_json(
    content: &str,
    source: &str,
) -> ExternalCliResolvedModelConfig {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(content) else {
        return ExternalCliResolvedModelConfig::default();
    };
    let mut resolved = ExternalCliResolvedModelConfig {
        model: json_string(&value, "model"),
        model_source: Some(source.to_string()),
        ..Default::default()
    };
    if let Some(env) = value.get("env").and_then(serde_json::Value::as_object) {
        apply_claude_code_env_model_aliases(&mut resolved, source, |key| {
            env.get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
                .ok_or(std::env::VarError::NotPresent)
        });
    }
    resolved
}

fn apply_claude_code_env_model_aliases(
    resolved: &mut ExternalCliResolvedModelConfig,
    source: &str,
    get_env: impl Fn(&str) -> Result<String, std::env::VarError>,
) {
    if let Some(model) = clean_optional_string(get_env("ANTHROPIC_MODEL").ok().as_deref()) {
        resolved.model = Some(model);
        resolved.model_provider = None;
        resolved.model_source = Some(source.to_string());
        return;
    }
    let Some(model) = resolved.model.as_deref().map(str::trim) else {
        return;
    };
    let Some(key) = claude_code_model_alias_env_key(model) else {
        return;
    };
    if let Some(alias_model) = clean_optional_string(get_env(key).ok().as_deref()) {
        resolved.model_provider = Some(model.to_string());
        resolved.model = Some(alias_model);
        resolved.model_source = Some(source.to_string());
    }
}

fn claude_code_model_alias_env_key(alias: &str) -> Option<&'static str> {
    match alias.to_ascii_lowercase().as_str() {
        "opus" => Some("ANTHROPIC_DEFAULT_OPUS_MODEL"),
        "sonnet" => Some("ANTHROPIC_DEFAULT_SONNET_MODEL"),
        "haiku" => Some("ANTHROPIC_DEFAULT_HAIKU_MODEL"),
        _ => None,
    }
}

fn apply_claude_code_env_effort(
    resolved: &mut ExternalCliResolvedModelConfig,
    source: &str,
    get_env: impl Fn(&str) -> Result<String, std::env::VarError>,
) {
    for key in ["CLAUDE_CODE_EFFORT_LEVEL", "CLAUDE_EFFORT"] {
        if let Some(effort) = clean_optional_string(get_env(key).ok().as_deref()) {
            resolved.reasoning_effort = Some(effort);
            resolved.reasoning_source = Some(source.to_string());
            return;
        }
    }
}

fn read_model_config_toml(path: &Path, source: &str) -> ExternalCliResolvedModelConfig {
    let Ok(content) = std::fs::read_to_string(path) else {
        return ExternalCliResolvedModelConfig::default();
    };
    let Ok(value) = toml::from_str::<toml::Value>(&content) else {
        return ExternalCliResolvedModelConfig::default();
    };
    let model = toml_string(&value, "model");
    let model_provider = toml_string(&value, "model_provider");
    let reasoning_effort = toml_string(&value, "model_reasoning_effort")
        .or_else(|| toml_string(&value, "reasoning_effort"));
    let reasoning_summary = toml_string(&value, "model_reasoning_summary")
        .or_else(|| toml_string(&value, "reasoning_summary"));
    ExternalCliResolvedModelConfig {
        model,
        model_provider,
        reasoning_effort,
        reasoning_summary,
        model_source: Some(source.to_string()),
        reasoning_source: Some(source.to_string()),
    }
}

fn toml_string(value: &toml::Value, key: &str) -> Option<String> {
    clean_optional_string(value.get(key).and_then(toml::Value::as_str))
}

fn json_string(value: &serde_json::Value, key: &str) -> Option<String> {
    clean_optional_string(value.get(key).and_then(serde_json::Value::as_str))
}

fn format_model_load(value: Option<&serde_json::Value>) -> Option<String> {
    match value? {
        serde_json::Value::Number(number) => number.as_f64().map(|value| {
            let value = if value > 0.0 && value <= 1.0 {
                value * 100.0
            } else {
                value
            };
            if value.fract() == 0.0 {
                format!("{}%", value as i64)
            } else {
                format!("{value:.1}%")
            }
        }),
        serde_json::Value::String(value) => clean_optional_string(Some(value)).map(|value| {
            if value.ends_with('%') {
                value
            } else {
                format!("{value}%")
            }
        }),
        _ => None,
    }
}

fn merge_model_config(
    base: &mut ExternalCliResolvedModelConfig,
    overlay: ExternalCliResolvedModelConfig,
) {
    if overlay.model.is_some() {
        base.model = overlay.model;
        base.model_source = overlay.model_source.clone();
    }
    if overlay.model_provider.is_some() {
        base.model_provider = overlay.model_provider;
    }
    if overlay.reasoning_effort.is_some() {
        base.reasoning_effort = overlay.reasoning_effort;
        base.reasoning_source = overlay.reasoning_source.clone();
    }
    if overlay.reasoning_summary.is_some() {
        base.reasoning_summary = overlay.reasoning_summary;
        base.reasoning_source = overlay.reasoning_source;
    }
}

fn apply_config_overrides_to_model_config(
    resolved: &mut ExternalCliResolvedModelConfig,
    overrides: &[String],
) {
    for value in overrides {
        let Some((key, raw_value)) = value.split_once('=') else {
            continue;
        };
        let Some(parsed) = parse_config_override_string(raw_value) else {
            continue;
        };
        match key.trim() {
            "model" => {
                resolved.model = Some(parsed);
                resolved.model_source = Some("runner config".to_string());
            }
            "model_provider" => resolved.model_provider = Some(parsed),
            "model_reasoning_effort" | "reasoning_effort" => {
                resolved.reasoning_effort = Some(parsed);
                resolved.reasoning_source = Some("runner config".to_string());
            }
            "model_reasoning_summary" | "reasoning_summary" => {
                resolved.reasoning_summary = Some(parsed);
                resolved.reasoning_source = Some("runner config".to_string());
            }
            _ => {}
        }
    }
}

fn set_config_override(overrides: &mut Vec<String>, key: &str, raw_value: &str) {
    overrides.retain(|value| {
        value
            .split_once('=')
            .is_none_or(|(existing_key, _)| existing_key.trim() != key)
    });
    overrides.push(format!("{key}={raw_value}"));
}

fn parse_config_override_string(raw_value: &str) -> Option<String> {
    let trimmed = raw_value.trim();
    if trimmed.is_empty() {
        return None;
    }
    toml::from_str::<toml::Value>(&format!("value = {trimmed}"))
        .ok()
        .and_then(|value| {
            value
                .get("value")
                .and_then(toml::Value::as_str)
                .map(str::to_string)
        })
        .or_else(|| clean_optional_string(Some(trimmed.trim_matches('"'))))
}

fn clean_optional_string(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn append_external_cli_request_metadata(
    request: &ExternalCliRunRequest,
    metadata: &mut BTreeMap<String, String>,
) {
    let resolved = resolve_external_cli_model_config(&request.adapter, &request.adapter_config);
    if let Some(model) = resolved.model.as_deref() {
        metadata
            .entry("model".to_string())
            .or_insert_with(|| model.to_string());
        if let Some(provider) = resolved.model_provider.as_deref() {
            metadata
                .entry("modelProvider".to_string())
                .or_insert_with(|| provider.to_string());
        }
        metadata
            .entry("modelSource".to_string())
            .or_insert_with(|| {
                resolved
                    .model_source
                    .clone()
                    .unwrap_or_else(|| "runner config".to_string())
            });
        metadata
            .entry("modelLabel".to_string())
            .or_insert_with(|| model.to_string());
    } else if let Some((label, source)) = external_cli_default_model_label(&request.adapter) {
        metadata
            .entry("modelLabel".to_string())
            .or_insert_with(|| label.to_string());
        metadata
            .entry("modelSource".to_string())
            .or_insert_with(|| source.to_string());
    }
    if let Some(effort) = resolved.reasoning_effort.as_deref() {
        metadata
            .entry("modelReasoningEffort".to_string())
            .or_insert_with(|| effort.to_string());
    }
    if let Some(summary) = resolved.reasoning_summary.as_deref() {
        metadata
            .entry("modelReasoningSummary".to_string())
            .or_insert_with(|| summary.to_string());
    }
}

fn command_snapshot(request: &ExternalCliRunRequest, spec: &CommandSpec) -> CommandSnapshot {
    let resolved = resolve_external_cli_model_config(&request.adapter, &request.adapter_config);
    CommandSnapshot {
        executable: spec.executable.clone(),
        arg_count: spec.args.len(),
        arg_flags: persisted_arg_flags(&spec.args),
        env_keys: spec
            .env
            .keys()
            .filter(|k| k.as_str() != crate::im_gateway::owner_auth::OWNER_APPROVAL_TOKEN_ENV)
            .cloned()
            .collect(),
        work_dir: spec
            .work_dir
            .as_ref()
            .map(|path| path.display().to_string()),
        runtime: request.runtime.clone(),
        adapter: request.adapter.clone(),
        param_keys: request
            .params
            .as_object()
            .map(|params| params.keys().cloned().collect())
            .unwrap_or_default(),
        model: resolved.model,
        reasoning_effort: resolved.reasoning_effort,
        timeout_secs: spec.timeout_secs,
    }
}

fn persisted_arg_flags(args: &[String]) -> Vec<String> {
    args.iter()
        .filter(|arg| arg.starts_with('-'))
        .map(|arg| arg.split('=').next().unwrap_or(arg).to_string())
        .collect()
}

fn prompt_persistence_summary(prompt: &str, image_count: usize, file_count: usize) -> String {
    serde_json::json!({
        "_bifrost_compacted": true,
        "bytes": prompt.len(),
        "chars": prompt.chars().count(),
        "image_count": image_count,
        "file_count": file_count,
    })
    .to_string()
}

async fn detect_cli_version(adapter: &str, spec: &CommandSpec) -> Option<String> {
    if !is_codex_like_adapter(adapter) {
        return None;
    }
    let args = vec!["--version".to_string()];
    let command =
        build_external_cli_command(&spec.executable, &args, &spec.env, spec.work_dir.as_deref())
            .ok()?;
    let output = run_command_output_with_timeout(
        command,
        Duration::from_secs(CLI_VERSION_DETECTION_TIMEOUT_SECS),
    )
    .await
    .ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let value = stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    Some(truncate_metadata_value(value, 200))
}

struct ExternalCliObservabilityInput<'a> {
    request: &'a ExternalCliRunRequest,
    spec: &'a CommandSpec,
    prompt: &'a str,
    saved_images: &'a [ExternalCliSavedImageAttachment],
    saved_files: &'a [ExternalCliSavedFileAttachment],
    stdout: &'a [u8],
    stderr: &'a [u8],
    events: &'a [ExternalCliProgressEvent],
    timings: ExternalCliObservabilityTimings,
    cli_version: Option<&'a str>,
}

#[derive(Clone, Copy)]
struct ExternalCliObservabilityTimings {
    started_at: u64,
    command_started_at: Option<u64>,
    command_finished_at: Option<u64>,
    finished_at: u64,
}

fn append_external_cli_observability_metadata(
    input: ExternalCliObservabilityInput<'_>,
    metadata: &mut BTreeMap<String, String>,
) {
    let request = input.request;
    let spec = input.spec;
    let prompt = input.prompt;
    let saved_images = input.saved_images;
    let saved_files = input.saved_files;
    let stdout = input.stdout;
    let stderr = input.stderr;
    let events = input.events;
    let timings = input.timings;
    insert_metadata(metadata, "cli.executable", &spec.executable);
    insert_metadata_u64(metadata, "cli.argCount", spec.args.len() as u64);
    insert_metadata_json(metadata, "cli.argFlags", &persisted_arg_flags(&spec.args));
    if let Some(work_dir) = spec.work_dir.as_ref() {
        insert_metadata(metadata, "cli.workDir", &work_dir.display().to_string());
    }
    if let Some(timeout_secs) = spec.timeout_secs {
        insert_metadata_u64(metadata, "cli.timeoutSecs", timeout_secs);
    }
    if let Some(version) = input.cli_version {
        insert_metadata(metadata, "cli.version", version);
    }
    insert_metadata(metadata, "runner.adapter", &request.adapter);
    if let Some(runner_id) = request.runner_id.as_deref() {
        insert_metadata(metadata, "runner.id", runner_id);
    }
    insert_metadata_bool(
        metadata,
        "runner.injectBifrostTools",
        request.inject_bifrost_tools,
    );
    insert_metadata_u64(
        metadata,
        "runner.capacityRetryCount",
        capacity_retry_count(events),
    );
    insert_metadata_json(metadata, "config.addDirs", &request.adapter_config.add_dirs);
    insert_metadata_json(
        metadata,
        "config.enableFeatures",
        &request.adapter_config.enable_features,
    );
    insert_metadata_json(
        metadata,
        "config.disableFeatures",
        &request.adapter_config.disable_features,
    );
    if let Some(policy) = request.adapter_config.approval_policy.as_deref() {
        insert_metadata(metadata, "config.approvalPolicy", policy);
    }
    if let Some(sandbox) = request.adapter_config.sandbox.as_deref() {
        insert_metadata(metadata, "config.sandbox", sandbox);
    }
    if let Some(permission_mode) = request.adapter_config.permission_mode.as_deref() {
        insert_metadata(metadata, "config.permissionMode", permission_mode);
    }
    if let Some(danger_full_access) = request.adapter_config.danger_full_access {
        insert_metadata_bool(metadata, "config.dangerFullAccess", danger_full_access);
    }
    if let Some(search) = request.adapter_config.search {
        insert_metadata_bool(metadata, "config.search", search);
    }
    if let Some(ephemeral) = request.adapter_config.ephemeral {
        insert_metadata_bool(metadata, "config.ephemeral", ephemeral);
    }

    insert_metadata_u64(metadata, "prompt.bytes", prompt.len() as u64);
    insert_metadata_u64(metadata, "prompt.chars", prompt.chars().count() as u64);
    insert_metadata_u64(
        metadata,
        "prompt.estimatedTokens",
        estimate_tokens_from_chars(prompt.chars().count()),
    );
    insert_metadata_u64(
        metadata,
        "prompt.attachmentPathCount",
        (saved_images.len() + saved_files.len()) as u64,
    );
    insert_metadata_u64(
        metadata,
        "attachments.count",
        (saved_images.len() + saved_files.len()) as u64,
    );
    insert_metadata_u64(
        metadata,
        "attachments.totalBytes",
        saved_images
            .iter()
            .map(|image| image.size_bytes)
            .sum::<u64>()
            + saved_files.iter().map(|file| file.size_bytes).sum::<u64>(),
    );
    insert_metadata_u64(
        metadata,
        "attachments.imageCount",
        saved_images.len() as u64,
    );
    insert_metadata_u64(metadata, "attachments.fileCount", saved_files.len() as u64);
    insert_metadata_json(
        metadata,
        "attachments.summary",
        &saved_images
            .iter()
            .map(|image| {
                serde_json::json!({
                    "kind": "image",
                    "mimeType": image.mime_type,
                    "name": image.name,
                    "sizeBytes": image.size_bytes,
                    "path": image.path,
                })
            })
            .chain(saved_files.iter().map(|file| {
                serde_json::json!({
                    "kind": "file",
                    "mimeType": file.mime_type,
                    "name": file.name,
                    "sizeBytes": file.size_bytes,
                    "path": file.path,
                })
            }))
            .collect::<Vec<_>>(),
    );

    insert_metadata_u64(metadata, "io.stdoutBytes", stdout.len() as u64);
    insert_metadata_u64(metadata, "io.stderrBytes", stderr.len() as u64);
    insert_metadata_u64(metadata, "io.stdoutLines", line_count(stdout));
    insert_metadata_u64(metadata, "io.stderrLines", line_count(stderr));
    insert_metadata_bool(
        metadata,
        "io.stdoutTruncated",
        stdout.len() >= MAX_CAPTURED_STREAM_BYTES,
    );
    insert_metadata_bool(
        metadata,
        "io.stderrTruncated",
        stderr.len() >= MAX_CAPTURED_STREAM_BYTES,
    );

    if let Some(command_started_at) = timings.command_started_at {
        insert_metadata_u64(
            metadata,
            "timing.commandStartLatencyMs",
            command_started_at.saturating_sub(timings.started_at),
        );
    }
    if let (Some(command_started_at), Some(command_finished_at)) =
        (timings.command_started_at, timings.command_finished_at)
    {
        insert_metadata_u64(
            metadata,
            "timing.commandDurationMs",
            command_finished_at.saturating_sub(command_started_at),
        );
    }
    if let Some(first_event_at) = events
        .iter()
        .filter_map(|event| raw_u64(&event.raw, "observedAtMs"))
        .min()
    {
        insert_metadata_u64(
            metadata,
            "timing.firstEventLatencyMs",
            first_event_at.saturating_sub(timings.started_at),
        );
    }
    insert_metadata_u64(
        metadata,
        "timing.totalDurationMs",
        timings.finished_at.saturating_sub(timings.started_at),
    );

    if let Some(thread_id) = request
        .params
        .get("threadId")
        .and_then(serde_json::Value::as_str)
    {
        insert_metadata_bool(metadata, "resume.requested", true);
        insert_metadata(metadata, "resume.requestedThreadId", thread_id);
    } else {
        insert_metadata_bool(metadata, "resume.requested", false);
    }

    append_tool_observability_metadata(events, metadata);
    append_plan_observability_metadata(events, metadata);
    append_message_observability_metadata(events, metadata);
}

fn capacity_retry_count(events: &[ExternalCliProgressEvent]) -> u64 {
    events
        .iter()
        .filter(|event| {
            event.raw.get("type").and_then(serde_json::Value::as_str) == Some("capacity_retry")
        })
        .count() as u64
}

fn append_tool_observability_metadata(
    events: &[ExternalCliProgressEvent],
    metadata: &mut BTreeMap<String, String>,
) {
    let calls = events
        .iter()
        .filter(|event| event.event_type == ExternalCliProgressEventType::ToolFinished)
        .map(|event| {
            let success = raw_bool(&event.raw, "success")
                .or_else(|| status_success(&event.raw))
                .unwrap_or_else(|| !event.content.to_ascii_lowercase().contains("failed"));
            let output_bytes = event.content.len() as u64;
            serde_json::json!({
                "id": raw_tool_id(&event.raw),
                "name": raw_tool_name(&event.raw).unwrap_or_else(|| event.title.clone().unwrap_or_else(|| "tool".to_string())),
                "exitCode": raw_i64_path(&event.raw, &["item", "exit_code"]).or_else(|| raw_i64_path(&event.raw, &["exitCode"])),
                "success": success,
                "durationMs": raw_u64(&event.raw, "durationMs"),
                "outputBytes": output_bytes,
            })
        })
        .collect::<Vec<_>>();
    let failed_count = calls
        .iter()
        .filter(|call| call.get("success").and_then(serde_json::Value::as_bool) == Some(false))
        .count() as u64;
    let total_duration = calls
        .iter()
        .filter_map(|call| call.get("durationMs").and_then(serde_json::Value::as_u64))
        .sum::<u64>();
    let total_output_bytes = calls
        .iter()
        .filter_map(|call| call.get("outputBytes").and_then(serde_json::Value::as_u64))
        .sum::<u64>();

    insert_metadata_u64(metadata, "tools.count", calls.len() as u64);
    insert_metadata_u64(metadata, "tools.failedCount", failed_count);
    insert_metadata_u64(metadata, "tools.totalDurationMs", total_duration);
    insert_metadata_u64(metadata, "tools.outputBytes", total_output_bytes);
    insert_metadata_json(metadata, "tools.calls", &calls);
}

fn append_plan_observability_metadata(
    events: &[ExternalCliProgressEvent],
    metadata: &mut BTreeMap<String, String>,
) {
    let plan_updates = events
        .iter()
        .filter(|event| event.event_type == ExternalCliProgressEventType::PlanUpdated)
        .count() as u64;
    let latest_plan = events
        .iter()
        .rev()
        .find(|event| event.event_type == ExternalCliProgressEventType::PlanUpdated)
        .and_then(|event| event.raw.get("plan").or_else(|| event.raw.get("todos")))
        .and_then(serde_json::Value::as_array);
    insert_metadata_u64(metadata, "plan.updates", plan_updates);
    if let Some(plan) = latest_plan {
        let total = plan.len() as u64;
        let completed = plan_status_count(plan, "completed");
        let in_progress = plan_status_count(plan, "in_progress");
        let pending = total.saturating_sub(completed).saturating_sub(in_progress);
        insert_metadata_u64(metadata, "plan.total", total);
        insert_metadata_u64(metadata, "plan.completed", completed);
        insert_metadata_u64(metadata, "plan.inProgress", in_progress);
        insert_metadata_u64(metadata, "plan.pending", pending);
        insert_metadata_u64(
            metadata,
            "plan.completionPercent",
            completed
                .saturating_mul(100)
                .checked_div(total)
                .unwrap_or(0),
        );
    }
}

fn append_message_observability_metadata(
    events: &[ExternalCliProgressEvent],
    metadata: &mut BTreeMap<String, String>,
) {
    let assistant_chars = events
        .iter()
        .filter(|event| {
            matches!(
                event.event_type,
                ExternalCliProgressEventType::AssistantDelta
                    | ExternalCliProgressEventType::AssistantFinal
            )
        })
        .map(|event| event.content.chars().count() as u64)
        .sum();
    let reasoning_chars = events
        .iter()
        .filter(|event| {
            event
                .title
                .as_deref()
                .map(|title| title.to_ascii_lowercase().contains("reasoning"))
                .unwrap_or(false)
                || raw_string_path(&event.raw, &["type"])
                    .map(|event_type| event_type.contains("reasoning"))
                    .unwrap_or(false)
        })
        .map(|event| event.content.chars().count() as u64)
        .sum();
    insert_metadata_u64(metadata, "messages.assistantChars", assistant_chars);
    insert_metadata_u64(metadata, "messages.reasoningChars", reasoning_chars);
}

fn insert_metadata(metadata: &mut BTreeMap<String, String>, key: &str, value: &str) {
    if !value.trim().is_empty() {
        metadata.insert(key.to_string(), truncate_metadata_value(value, 2000));
    }
}

fn insert_metadata_u64(metadata: &mut BTreeMap<String, String>, key: &str, value: u64) {
    metadata.insert(key.to_string(), value.to_string());
}

fn insert_metadata_bool(metadata: &mut BTreeMap<String, String>, key: &str, value: bool) {
    metadata.insert(key.to_string(), value.to_string());
}

fn insert_metadata_json<T: Serialize>(
    metadata: &mut BTreeMap<String, String>,
    key: &str,
    value: &T,
) {
    if let Ok(serialized) = serde_json::to_string(value) {
        metadata.insert(key.to_string(), truncate_metadata_value(&serialized, 4000));
    }
}

fn truncate_metadata_value(value: &str, max_chars: usize) -> String {
    let mut output = String::new();
    for ch in value.chars().take(max_chars) {
        output.push(ch);
    }
    output
}

fn estimate_tokens_from_chars(chars: usize) -> u64 {
    chars.div_ceil(4) as u64
}

fn line_count(bytes: &[u8]) -> u64 {
    if bytes.is_empty() {
        return 0;
    }
    bytes.iter().filter(|byte| **byte == b'\n').count() as u64
}

fn raw_u64(raw: &serde_json::Value, key: &str) -> Option<u64> {
    raw.get(key).and_then(serde_json::Value::as_u64)
}

fn raw_bool(raw: &serde_json::Value, key: &str) -> Option<bool> {
    raw.get(key).and_then(serde_json::Value::as_bool)
}

fn raw_string_path(raw: &serde_json::Value, path: &[&str]) -> Option<String> {
    let mut current = raw;
    for segment in path {
        current = current.get(*segment)?;
    }
    current.as_str().map(str::to_string)
}

fn raw_i64_path(raw: &serde_json::Value, path: &[&str]) -> Option<i64> {
    let mut current = raw;
    for segment in path {
        current = current.get(*segment)?;
    }
    current.as_i64()
}

fn raw_tool_id(raw: &serde_json::Value) -> Option<String> {
    raw_string_path(raw, &["item", "id"])
        .or_else(|| raw_string_path(raw, &["item_id"]))
        .or_else(|| raw_string_path(raw, &["id"]))
}

fn raw_tool_name(raw: &serde_json::Value) -> Option<String> {
    raw_string_path(raw, &["item", "name"])
        .or_else(|| raw_string_path(raw, &["name"]))
        .or_else(|| raw_string_path(raw, &["item", "type"]))
        .or_else(|| raw_string_path(raw, &["tool"]))
}

fn status_success(raw: &serde_json::Value) -> Option<bool> {
    raw_string_path(raw, &["item", "status"])
        .or_else(|| raw_string_path(raw, &["status"]))
        .map(|status| matches!(status.as_str(), "completed" | "success" | "succeeded"))
}

fn plan_status_count(plan: &[serde_json::Value], status: &str) -> u64 {
    plan.iter()
        .filter(|step| {
            step.get("status")
                .and_then(serde_json::Value::as_str)
                .map(|value| value == status)
                .unwrap_or(false)
        })
        .count() as u64
}

struct ExecRunCleanup {
    run_id: String,
    pid: u32,
    armed: bool,
}

impl ExecRunCleanup {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ExecRunCleanup {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if self.pid != 0 {
            let _ = terminate_process(self.pid);
        }
        ACTIVE_RUNS.remove(&self.run_id);
        remove_active_sessions_for_run(&self.run_id);
    }
}

async fn run_command(
    run_id: &str,
    session_key: Option<&str>,
    spec: CommandSpec,
    prompt: String,
    stop_marker_path: PathBuf,
    progress_tx: Option<mpsc::Sender<ExternalCliProgressEvent>>,
) -> Result<CommandOutput, String> {
    let (stdout_path, stderr_path) = external_cli_log_paths(&stop_marker_path);
    let mut command = build_external_cli_command(
        &spec.executable,
        &spec.args,
        &spec.env,
        spec.work_dir.as_deref(),
    )
    .map_err(|error| format!("spawn external cli failed: {error}"))?;
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);

    let mut child = command
        .spawn()
        .map_err(|error| format!("spawn external cli failed: {error}"))?;
    let pid = child.id().unwrap_or(0);
    if pid != 0 {
        ACTIVE_RUNS.insert(run_id.to_string(), pid);
    }
    if let Some(session_key) = session_key {
        ACTIVE_SESSIONS.insert(session_key.to_string(), run_id.to_string());
    }
    // Declared after `child` so an early drop terminates the full process tree
    // before `kill_on_drop` terminates only the root wrapper process.
    let mut cleanup = ExecRunCleanup {
        run_id: run_id.to_string(),
        pid,
        armed: true,
    };
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(prompt.as_bytes())
            .await
            .map_err(|error| format!("write prompt to external cli failed: {error}"))?;
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "external cli stdout unavailable".to_string())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "external cli stderr unavailable".to_string())?;
    let (stdout, stdout_tee_task) =
        tee_external_cli_output(stdout, stdout_path.clone(), "stdout").await?;
    let (stderr, stderr_tee_task) =
        tee_external_cli_output(stderr, stderr_path.clone(), "stderr").await?;
    let stdout_task = tokio::spawn(read_stdout_events(stdout, progress_tx));
    let stderr_task = tokio::spawn(read_stderr_lines(stderr));

    let wait_result = {
        let mut wait_future = std::pin::pin!(child.wait());
        if let Some(timeout_secs) = spec.timeout_secs {
            tokio::select! {
                result = &mut wait_future => CommandWaitOutcome::Exited(result),
                _ = sleep(Duration::from_secs(timeout_secs)) => CommandWaitOutcome::TimedOut,
                _ = wait_for_stop_marker(stop_marker_path.clone()) => CommandWaitOutcome::Stopped,
            }
        } else {
            tokio::select! {
                result = &mut wait_future => CommandWaitOutcome::Exited(result),
                _ = wait_for_stop_marker(stop_marker_path.clone()) => CommandWaitOutcome::Stopped,
            }
        }
    };

    match wait_result {
        CommandWaitOutcome::Exited(Ok(exit_status)) => {
            let (stdout, events) = stdout_task
                .await
                .map_err(|error| format!("join external cli stdout task failed: {error}"))??;
            let stderr = stderr_task
                .await
                .map_err(|error| format!("join external cli stderr task failed: {error}"))??;
            join_external_cli_tee(stdout_tee_task, "stdout").await?;
            join_external_cli_tee(stderr_tee_task, "stderr").await?;
            let status = if exit_status.success() {
                ExternalCliRunStatus::Succeeded
            } else {
                ExternalCliRunStatus::Failed
            };
            ACTIVE_RUNS.remove(run_id);
            remove_active_sessions_for_run(run_id);
            cleanup.disarm();
            Ok(CommandOutput {
                status,
                exit_code: exit_status.code(),
                stdout,
                stderr,
                events,
            })
        }
        CommandWaitOutcome::Exited(Err(error)) => {
            ACTIVE_RUNS.remove(run_id);
            remove_active_sessions_for_run(run_id);
            cleanup.disarm();
            Err(format!("wait external cli failed: {error}"))
        }
        CommandWaitOutcome::TimedOut => {
            let result = collect_interrupted_command_output(
                run_id,
                pid,
                child,
                InterruptedCommandTasks {
                    stdout_task,
                    stderr_task,
                    stdout_tee_task,
                    stderr_tee_task,
                    stderr_path: stderr_path.clone(),
                },
                ExternalCliRunStatus::TimedOut,
                format!(
                    "external cli timed out after {} seconds\n",
                    spec.timeout_secs.unwrap_or_default()
                ),
            )
            .await;
            cleanup.disarm();
            result
        }
        CommandWaitOutcome::Stopped => {
            let result = collect_interrupted_command_output(
                run_id,
                pid,
                child,
                InterruptedCommandTasks {
                    stdout_task,
                    stderr_task,
                    stdout_tee_task,
                    stderr_tee_task,
                    stderr_path,
                },
                ExternalCliRunStatus::Stopped,
                "external cli stopped by request\n".to_string(),
            )
            .await;
            cleanup.disarm();
            result
        }
    }
}

struct InterruptedCommandTasks {
    stdout_task: ExternalCliStdoutTask,
    stderr_task: ExternalCliStderrTask,
    stdout_tee_task: ExternalCliTeeTask,
    stderr_tee_task: ExternalCliTeeTask,
    stderr_path: PathBuf,
}

async fn collect_interrupted_command_output(
    run_id: &str,
    pid: u32,
    mut child: tokio::process::Child,
    tasks: InterruptedCommandTasks,
    status: ExternalCliRunStatus,
    terminal_message: String,
) -> Result<CommandOutput, String> {
    let InterruptedCommandTasks {
        stdout_task,
        stderr_task,
        stdout_tee_task,
        stderr_tee_task,
        stderr_path,
    } = tasks;
    let stopped = matches!(status, ExternalCliRunStatus::Stopped);
    if pid != 0 {
        if let Err(error) = terminate_process(pid) {
            tracing::warn!(
                pid,
                stopped,
                error = %error,
                "failed to terminate external cli process group"
            );
        }
    }
    let _ = child.kill().await;
    let (stdout, events) = stdout_task
        .await
        .map_err(|error| format!("join external cli stdout task failed: {error}"))??;
    let mut stderr = stderr_task
        .await
        .map_err(|error| format!("join external cli stderr task failed: {error}"))??;
    join_external_cli_tee(stdout_tee_task, "stdout").await?;
    join_external_cli_tee(stderr_tee_task, "stderr").await?;
    append_external_cli_log(&stderr_path, terminal_message.as_bytes()).await?;
    stderr.extend_from_slice(terminal_message.as_bytes());
    ACTIVE_RUNS.remove(run_id);
    remove_active_sessions_for_run(run_id);
    Ok(CommandOutput {
        status,
        exit_code: None,
        stdout,
        stderr,
        events,
    })
}

enum CommandWaitOutcome {
    Exited(std::io::Result<std::process::ExitStatus>),
    TimedOut,
    Stopped,
}

type ExternalCliStdoutTask =
    tokio::task::JoinHandle<Result<(Vec<u8>, Vec<ExternalCliProgressEvent>), String>>;
type ExternalCliStderrTask = tokio::task::JoinHandle<Result<Vec<u8>, String>>;
type ExternalCliTeeTask = tokio::task::JoinHandle<Result<(), String>>;

fn external_cli_log_paths(stop_marker_path: &Path) -> (PathBuf, PathBuf) {
    let run_dir = stop_marker_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    (
        run_dir.join("cli.stdout.log"),
        run_dir.join("cli.stderr.log"),
    )
}

async fn tee_external_cli_output<R>(
    reader: R,
    path: PathBuf,
    label: &'static str,
) -> Result<(DuplexStream, ExternalCliTeeTask), String>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tee_external_cli_output_with_prefix(reader, path, label, &[]).await
}

async fn tee_external_cli_output_with_prefix<R>(
    mut reader: R,
    path: PathBuf,
    label: &'static str,
    prefix: &[u8],
) -> Result<(DuplexStream, ExternalCliTeeTask), String>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|error| format!("create {label} log dir {}: {error}", parent.display()))?;
    }
    let std_file = open_private_file(&path, true, false)?;
    let mut file = tokio::fs::File::from_std(std_file);
    let prefix = &prefix[..prefix
        .len()
        .min(EXTERNAL_CLI_COMMAND_LOG_MAX_BYTES as usize)];
    file.write_all(prefix)
        .await
        .map_err(|error| format!("write {label} header: {error}"))?;
    let persisted = prefix.len() as u64;
    let (mut forward, forwarded) = tokio::io::duplex(EXTERNAL_CLI_TEE_BUFFER_BYTES);
    let task = tokio::spawn(async move {
        let mut buffer = vec![0_u8; EXTERNAL_CLI_TEE_BUFFER_BYTES];
        let mut forwarding = true;
        let mut persisted = persisted;
        let mut quota_warned = false;
        loop {
            let read = reader
                .read(&mut buffer)
                .await
                .map_err(|error| format!("read external CLI {label}: {error}"))?;
            if read == 0 {
                break;
            }
            let remaining = EXTERNAL_CLI_COMMAND_LOG_MAX_BYTES.saturating_sub(persisted);
            let persist_len = usize::try_from(remaining.min(read as u64)).unwrap_or(read);
            if persist_len > 0 {
                file.write_all(&buffer[..persist_len])
                    .await
                    .map_err(|error| {
                        format!("write external CLI {label} log {}: {error}", path.display())
                    })?;
                persisted = persisted.saturating_add(persist_len as u64);
            }
            if persist_len < read && !quota_warned {
                quota_warned = true;
                tracing::warn!(
                    path = %path.display(),
                    max_bytes = EXTERNAL_CLI_COMMAND_LOG_MAX_BYTES,
                    "external CLI log quota reached; continuing to drain without persisting excess output"
                );
            }
            if forwarding && forward.write_all(&buffer[..read]).await.is_err() {
                forwarding = false;
            }
        }
        file.flush().await.map_err(|error| {
            format!("flush external CLI {label} log {}: {error}", path.display())
        })?;
        Ok(())
    });
    Ok((forwarded, task))
}

async fn join_external_cli_tee(task: ExternalCliTeeTask, label: &str) -> Result<(), String> {
    task.await
        .map_err(|error| format!("join external CLI {label} tee task failed: {error}"))?
}

fn open_private_file(path: &Path, truncate: bool, append: bool) -> Result<std::fs::File, String> {
    let mut options = std::fs::OpenOptions::new();
    options
        .write(true)
        .create(true)
        .truncate(truncate)
        .append(append);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .map_err(|error| format!("open private file {}: {error}", path.display()))
}

async fn append_external_cli_log(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let current = tokio::fs::metadata(path)
        .await
        .map(|m| m.len())
        .unwrap_or(0);
    let remaining = EXTERNAL_CLI_COMMAND_LOG_MAX_BYTES.saturating_sub(current);
    if remaining == 0 {
        return Ok(());
    }
    let write_len = usize::try_from(remaining.min(bytes.len() as u64)).unwrap_or(bytes.len());
    let std_file = open_private_file(path, false, true)?;
    let mut file = tokio::fs::File::from_std(std_file);
    file.write_all(&bytes[..write_len])
        .await
        .map_err(|error| format!("append external CLI log {}: {error}", path.display()))?;
    file.flush()
        .await
        .map_err(|error| format!("flush external CLI log {}: {error}", path.display()))
}

async fn ensure_external_cli_log_exists(path: &Path, fallback: &[u8]) -> Result<(), String> {
    if tokio::fs::try_exists(path).await.unwrap_or(false) {
        return Ok(());
    }
    let std_file = open_private_file(path, true, false)?;
    let mut file = tokio::fs::File::from_std(std_file);
    let write_len = fallback
        .len()
        .min(EXTERNAL_CLI_COMMAND_LOG_MAX_BYTES as usize);
    file.write_all(&fallback[..write_len])
        .await
        .map_err(|error| format!("write external CLI log {}: {error}", path.display()))?;
    file.flush()
        .await
        .map_err(|error| format!("flush external CLI log {}: {error}", path.display()))
}

async fn wait_for_stop_marker(path: PathBuf) {
    loop {
        if tokio::fs::try_exists(&path).await.unwrap_or(false) {
            return;
        }
        sleep(Duration::from_millis(200)).await;
    }
}

async fn read_stdout_events<R>(
    stdout: R,
    progress_tx: Option<mpsc::Sender<ExternalCliProgressEvent>>,
) -> Result<(Vec<u8>, Vec<ExternalCliProgressEvent>), String>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let mut lines = tokio::io::BufReader::new(stdout).lines();
    let mut bytes = Vec::new();
    let mut events = Vec::new();
    let mut parse_state = ExternalCliParseState::default();
    let mut tool_started_at: HashMap<String, u64> = HashMap::new();
    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|error| format!("read external cli stdout failed: {error}"))?
    {
        append_tail(&mut bytes, line.as_bytes(), MAX_CAPTURED_STREAM_BYTES);
        append_tail(&mut bytes, b"\n", MAX_CAPTURED_STREAM_BYTES);
        if let Some(event) = parse_progress_event_line_with_state(&line, &mut parse_state) {
            let observed_at = now_ms();
            for mut event in expand_subagent_progress_event(event) {
                enrich_progress_event_observation(&mut event, observed_at, &mut tool_started_at);
                if let Some(progress_tx) = progress_tx.as_ref() {
                    let _ = progress_tx.try_send(event.clone());
                }
                if events.len() == MAX_CAPTURED_EVENTS {
                    events.remove(0);
                }
                events.push(event);
            }
        }
    }
    Ok((bytes, events))
}

fn enrich_progress_event_observation(
    event: &mut ExternalCliProgressEvent,
    observed_at: u64,
    tool_started_at: &mut HashMap<String, u64>,
) {
    if let Some(object) = event.raw.as_object_mut() {
        object
            .entry("observedAtMs".to_string())
            .or_insert_with(|| serde_json::json!(observed_at));
    }
    let Some(item_id) = event
        .raw
        .get("subagent")
        .and_then(|subagent| subagent.get("id"))
        .or_else(|| event.raw.get("item").and_then(|item| item.get("id")))
        .or_else(|| event.raw.get("item_id"))
        .or_else(|| event.raw.get("id"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
    else {
        return;
    };
    match event.event_type {
        ExternalCliProgressEventType::ToolStarted => {
            tool_started_at.insert(item_id, observed_at);
        }
        ExternalCliProgressEventType::ToolFinished => {
            if let Some(started_at) = tool_started_at.remove(&item_id) {
                let duration_ms = observed_at.saturating_sub(started_at);
                if let Some(object) = event.raw.as_object_mut() {
                    object
                        .entry("durationMs".to_string())
                        .or_insert_with(|| serde_json::json!(duration_ms));
                }
            }
        }
        ExternalCliProgressEventType::SubAgentUpdated => {
            let terminal = event
                .raw
                .get("subagent")
                .and_then(|subagent| subagent.get("status"))
                .and_then(serde_json::Value::as_str)
                .is_some_and(|status| matches!(status, "completed" | "failed" | "interrupted"));
            if terminal {
                if let Some(started_at) = tool_started_at.remove(&item_id) {
                    if let Some(subagent) = event
                        .raw
                        .get_mut("subagent")
                        .and_then(serde_json::Value::as_object_mut)
                    {
                        subagent
                            .entry("startedAtMs".to_string())
                            .or_insert_with(|| serde_json::json!(started_at));
                        subagent.entry("durationMs".to_string()).or_insert_with(|| {
                            serde_json::json!(observed_at.saturating_sub(started_at))
                        });
                    }
                }
            } else {
                tool_started_at.entry(item_id).or_insert(observed_at);
            }
        }
        _ => {}
    }
}

async fn read_stderr_lines<R>(stderr: R) -> Result<Vec<u8>, String>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let mut lines = tokio::io::BufReader::new(stderr).lines();
    let mut bytes = Vec::new();
    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|error| format!("read external cli stderr failed: {error}"))?
    {
        append_tail(&mut bytes, line.as_bytes(), MAX_CAPTURED_STREAM_BYTES);
        append_tail(&mut bytes, b"\n", MAX_CAPTURED_STREAM_BYTES);
    }
    Ok(bytes)
}

fn append_tail(target: &mut Vec<u8>, next: &[u8], limit: usize) {
    if next.len() >= limit {
        target.clear();
        target.extend_from_slice(&next[next.len() - limit..]);
        return;
    }
    let excess = target
        .len()
        .saturating_add(next.len())
        .saturating_sub(limit);
    if excess > 0 {
        target.drain(..excess);
    }
    target.extend_from_slice(next);
}

fn persisted_event_summaries(events: &[ExternalCliProgressEvent]) -> Vec<ExternalCliProgressEvent> {
    events
        .iter()
        .filter(|event| {
            matches!(
                event.event_type,
                ExternalCliProgressEventType::RunStarted
                    | ExternalCliProgressEventType::ToolStarted
                    | ExternalCliProgressEventType::ToolFinished
                    | ExternalCliProgressEventType::RunFinished
                    | ExternalCliProgressEventType::RunFailed
            )
        })
        .rev()
        .take(128)
        .cloned()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(compact_persisted_progress_event)
        .collect()
}

fn compact_persisted_progress_event(
    mut event: ExternalCliProgressEvent,
) -> ExternalCliProgressEvent {
    // `content` carries model deltas, commands, parameters, stdout, stderr, or
    // results depending on the adapter. The live event remains untouched, but
    // none of that executor payload belongs in a durable run artifact.
    event.content.clear();
    event.title = event
        .title
        .as_deref()
        .map(|title| truncate_utf8_bytes(title, MAX_PERSISTED_PROGRESS_TITLE_BYTES));

    // Raw executor events may contain complete commands, arguments, results or
    // model deltas. They are useful to the live UI but are not durable history.
    // Keep only stable identifiers and status/timing fields needed to render a
    // compact historical tool row.
    event.raw = compacted_progress_raw(&event.raw);
    event
}

fn compacted_progress_raw(raw: &serde_json::Value) -> serde_json::Value {
    let mut summary = serde_json::Map::new();
    if let Some(raw_object) = raw.as_object() {
        for key in [
            "id",
            "call_id",
            "callId",
            "tool_call_id",
            "toolCallId",
            "tool_name",
            "toolName",
            "status",
            "success",
            "exit_code",
            "exitCode",
            "observedAtMs",
            "durationMs",
        ] {
            if let Some(value) = raw_object.get(key) {
                if let Some(value) = compacted_progress_scalar(value) {
                    summary.insert(key.to_string(), value);
                }
            }
        }
    }
    if !summary.contains_key("id") {
        if let Some(id) = raw_tool_id(raw) {
            summary.insert(
                "id".to_string(),
                serde_json::Value::String(truncate_utf8_bytes(
                    &id,
                    MAX_PERSISTED_PROGRESS_RAW_STRING_BYTES,
                )),
            );
        }
    }
    if !summary.contains_key("tool_name") && !summary.contains_key("toolName") {
        if let Some(name) = raw_tool_name(raw) {
            summary.insert(
                "tool_name".to_string(),
                serde_json::Value::String(truncate_utf8_bytes(
                    &name,
                    MAX_PERSISTED_PROGRESS_RAW_STRING_BYTES,
                )),
            );
        }
    }
    if !summary.contains_key("status") {
        if let Some(status) = raw_string_path(raw, &["item", "status"]) {
            summary.insert(
                "status".to_string(),
                serde_json::Value::String(truncate_utf8_bytes(
                    &status,
                    MAX_PERSISTED_PROGRESS_RAW_STRING_BYTES,
                )),
            );
        }
    }
    if !summary.contains_key("exit_code") && !summary.contains_key("exitCode") {
        if let Some(exit_code) = raw_i64_path(raw, &["item", "exit_code"]) {
            summary.insert("exit_code".to_string(), serde_json::json!(exit_code));
        }
    }
    summary.insert("_bifrost_compacted".to_string(), serde_json::json!(true));
    serde_json::Value::Object(summary)
}

fn compacted_progress_scalar(value: &serde_json::Value) -> Option<serde_json::Value> {
    match value {
        serde_json::Value::String(value) => Some(serde_json::Value::String(truncate_utf8_bytes(
            value,
            MAX_PERSISTED_PROGRESS_RAW_STRING_BYTES,
        ))),
        serde_json::Value::Bool(_) | serde_json::Value::Number(_) | serde_json::Value::Null => {
            Some(value.clone())
        }
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => None,
    }
}

fn truncate_utf8_bytes(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_string();
    }
    let mut boundary = max_bytes;
    while boundary > 0 && !value.is_char_boundary(boundary) {
        boundary -= 1;
    }
    value[..boundary].to_string()
}

fn prune_completed_run_directories(
    runs_root: &Path,
    active_run: Option<&str>,
) -> Result<(), String> {
    if !runs_root.exists() {
        return Ok(());
    }
    let mut runs = std::fs::read_dir(runs_root)
        .map_err(|error| format!("read external run root failed: {error}"))?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .filter(|entry| active_run != entry.file_name().to_str())
        .filter(|entry| !ACTIVE_RUNS.contains_key(entry.file_name().to_string_lossy().as_ref()))
        .filter_map(|entry| {
            let inactive_lock = lock_inactive_external_cli_run(&entry.path())?;
            let modified = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .unwrap_or(UNIX_EPOCH);
            let bytes = directory_size(&entry.path());
            Some((entry.path(), modified, bytes, inactive_lock))
        })
        .collect::<Vec<_>>();
    runs.sort_by_key(|(_, modified, _, _)| *modified);
    let mut total = runs.iter().map(|(_, _, bytes, _)| *bytes).sum::<u64>();
    while runs.len() > MAX_RETAINED_RUNS || total > MAX_RETAINED_RUN_BYTES {
        let (path, _, bytes, _inactive_lock) = runs.remove(0);
        std::fs::remove_dir_all(&path)
            .map_err(|error| format!("prune external run {} failed: {error}", path.display()))?;
        total = total.saturating_sub(bytes);
    }
    Ok(())
}

fn acquire_external_cli_lock(path: &Path) -> Result<std::fs::File, String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create external CLI lock directory failed: {error}"))?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .map_err(|error| format!("open external CLI lock {} failed: {error}", path.display()))?;
    FileExt::lock_exclusive(&file)
        .map_err(|error| format!("lock external CLI run {} failed: {error}", path.display()))?;
    Ok(file)
}

fn lock_inactive_external_cli_run(run_dir: &Path) -> Option<std::fs::File> {
    let lock_path = run_dir.join(EXTERNAL_CLI_RUN_LOCK_FILE);
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => return None,
    };
    FileExt::try_lock_exclusive(&file).ok()?;
    Some(file)
}

fn directory_size(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => directory_size(&entry.path()),
            Ok(kind) if kind.is_file() => entry.metadata().map(|value| value.len()).unwrap_or(0),
            _ => 0,
        })
        .sum()
}

fn remove_active_sessions_for_run(run_id: &str) {
    let session_keys: Vec<String> = ACTIVE_SESSIONS
        .iter()
        .filter_map(|entry| {
            if entry.value() == run_id {
                Some(entry.key().clone())
            } else {
                None
            }
        })
        .collect();
    for session_key in session_keys {
        remove_active_session_if_owned(&session_key, run_id);
    }
}

fn remove_active_session_if_owned(session_key: &str, run_id: &str) -> bool {
    ACTIVE_SESSIONS
        .remove_if(session_key, |_, owner| owner == run_id)
        .is_some()
}

fn compact_external_cli_worker_progress(
    mut event: ExternalCliProgressEvent,
) -> ExternalCliProgressEvent {
    event.content = truncate_utf8_bytes(&event.content, EXTERNAL_CLI_WORKER_PROGRESS_CONTENT_BYTES);
    event.title = event
        .title
        .as_deref()
        .map(|title| truncate_utf8_bytes(title, EXTERNAL_CLI_WORKER_PROGRESS_TITLE_BYTES));
    if serde_json::to_vec(&event.raw)
        .map(|bytes| bytes.len() > EXTERNAL_CLI_WORKER_PROGRESS_CONTENT_BYTES)
        .unwrap_or(true)
    {
        event.raw = compacted_progress_raw(&event.raw);
    }
    event
}

fn write_external_cli_worker_result(
    path: &Path,
    result: ExternalCliRunResult,
) -> Result<(), String> {
    let result = terminal_result_within_json_limit(result, EXTERNAL_CLI_WORKER_RESULT_MAX_BYTES);
    write_external_cli_worker_json(path, &result, EXTERNAL_CLI_WORKER_RESULT_MAX_BYTES)
}

pub(crate) fn terminal_result_within_json_limit(
    mut result: ExternalCliRunResult,
    max_bytes: u64,
) -> ExternalCliRunResult {
    let writer = LimitedExternalCliJsonWriter {
        inner: std::io::sink(),
        written: 0,
        max_bytes,
    };
    if serde_json::to_writer(writer, &result).is_err() {
        result.events.clear();
    }
    result
}

fn external_cli_worker_runtime_root() -> PathBuf {
    bifrost_storage::data_dir().join("runtime/external-cli-worker")
}

fn external_cli_worker_request_dir() -> PathBuf {
    external_cli_worker_runtime_root().join("requests")
}

fn external_cli_worker_result_dir() -> PathBuf {
    external_cli_worker_runtime_root().join("results")
}

struct LimitedExternalCliJsonWriter<W> {
    inner: W,
    written: u64,
    max_bytes: u64,
}

impl<W: StdWrite> StdWrite for LimitedExternalCliJsonWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.written.saturating_add(buf.len() as u64) > self.max_bytes {
            return Err(std::io::Error::new(
                std::io::ErrorKind::FileTooLarge,
                "external CLI worker JSON exceeds configured limit",
            ));
        }
        let written = self.inner.write(buf)?;
        self.written = self.written.saturating_add(written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn open_private_temp_file(path: &Path) -> Result<std::fs::File, String> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .map_err(|error| format!("create {}: {error}", path.display()))
}

fn write_external_cli_worker_json<T: Serialize>(
    path: &Path,
    value: &T,
    max_bytes: u64,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
    }
    let temp = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
    let file = open_private_temp_file(&temp)?;
    let mut writer = LimitedExternalCliJsonWriter {
        inner: file,
        written: 0,
        max_bytes,
    };
    if let Err(error) = serde_json::to_writer(&mut writer, value) {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("serialize {}: {error}", path.display()));
    }
    if let Err(error) = writer.flush() {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("flush {}: {error}", temp.display()));
    }
    drop(writer);
    if let Err(error) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(format!(
            "rename {} -> {}: {error}",
            temp.display(),
            path.display()
        ));
    }
    Ok(())
}

fn read_external_cli_worker_json<T: DeserializeOwned>(
    path: &Path,
    max_bytes: u64,
) -> Result<T, String> {
    let metadata =
        std::fs::metadata(path).map_err(|error| format!("stat {}: {error}", path.display()))?;
    if metadata.len() > max_bytes {
        return Err(format!(
            "external CLI worker file exceeds limit: {} > {max_bytes}",
            metadata.len()
        ));
    }
    let bytes = std::fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|error| format!("parse {}: {error}", path.display()))
}

fn validate_external_cli_worker_runtime_path(path: &Path, root: &Path) -> Result<PathBuf, String> {
    let root = std::fs::canonicalize(root)
        .map_err(|error| format!("canonicalize {}: {error}", root.display()))?;
    let path = std::fs::canonicalize(path)
        .map_err(|error| format!("canonicalize {}: {error}", path.display()))?;
    if !path.starts_with(&root) {
        return Err(format!(
            "external CLI worker path {} is outside {}",
            path.display(),
            root.display()
        ));
    }
    Ok(path)
}

fn worker_session_lock_index(session_key: &str) -> usize {
    let mut hasher = DefaultHasher::new();
    session_key.hash(&mut hasher);
    (hasher.finish() as usize) % WORKER_SESSION_LOCK_STRIPES
}
fn spawn_external_cli_worker_process(
    executable: &Path,
    runs_root: &Path,
    request_path: &Path,
) -> Result<tokio::process::Child, String> {
    let mut command = external_cli_worker_process_command(executable);
    command
        .env(
            EXTERNAL_CLI_WORKER_BOOTSTRAP_PROTOCOL_ENV,
            WORKER_PROTOCOL_VERSION.to_string(),
        )
        .env(EXTERNAL_CLI_WORKER_BOOTSTRAP_RUNS_ROOT_ENV, runs_root)
        .env(EXTERNAL_CLI_WORKER_BOOTSTRAP_REQUEST_PATH_ENV, request_path);
    command
        .spawn()
        .map_err(|error| format!("spawn external runner worker failed: {error}"))
}

fn external_cli_worker_stderr_file() -> Result<std::fs::File, String> {
    use std::fs::OpenOptions;

    let log_dir = external_cli_worker_runtime_root().join("logs");
    std::fs::create_dir_all(&log_dir)
        .map_err(|error| format!("create external CLI worker log dir: {error}"))?;
    let log_path = log_dir.join("external-cli-worker.log");
    if std::fs::metadata(&log_path)
        .map(|metadata| metadata.len() >= EXTERNAL_CLI_WORKER_LOG_MAX_BYTES)
        .unwrap_or(false)
    {
        let rotated = log_dir.join("external-cli-worker.log.1");
        let _ = std::fs::remove_file(&rotated);
        let _ = std::fs::rename(&log_path, rotated);
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|error| format!("open external CLI worker stderr log: {error}"))
}

fn external_cli_worker_process_command(executable: &Path) -> Command {
    let args = vec!["agent".to_string(), "external-runner-worker".to_string()];
    let env = BTreeMap::new();
    let executable_str = executable.to_string_lossy();
    let mut command = build_external_cli_command(&executable_str, &args, &env, None)
        .unwrap_or_else(|_| {
            let mut fallback = Command::new(executable);
            fallback.args(&args);
            apply_command_environment(&mut fallback, &env);
            fallback
        });
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env(EXTERNAL_CLI_WORKER_ENV, "1");
    #[cfg(unix)]
    command.process_group(0);
    command
}

async fn capture_external_cli_worker_stderr(
    mut stderr: tokio::process::ChildStderr,
    stderr_log: Option<std::fs::File>,
) -> String {
    let mut log = stderr_log.map(tokio::fs::File::from_std);
    let mut captured = Vec::new();
    let mut buffer = [0_u8; 4096];

    loop {
        let read = match stderr.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) => {
                tracing::warn!(error = %error, "read external runner worker stderr failed");
                break;
            }
        };
        if let Some(file) = log.as_mut() {
            if let Err(error) = file.write_all(&buffer[..read]).await {
                tracing::warn!(error = %error, "write external runner worker stderr log failed");
                log = None;
            }
        }
        append_capped_tail(
            &mut captured,
            &buffer[..read],
            MAX_CAPTURED_WORKER_STDERR_BYTES,
        );
    }
    if let Some(mut file) = log {
        if let Err(error) = file.flush().await {
            tracing::warn!(error = %error, "flush external runner worker stderr log failed");
        }
    }
    String::from_utf8_lossy(&captured).into_owned()
}

fn append_capped_tail(output: &mut Vec<u8>, chunk: &[u8], cap: usize) {
    if chunk.len() >= cap {
        output.clear();
        output.extend_from_slice(&chunk[chunk.len() - cap..]);
        return;
    }
    let overflow = output.len().saturating_add(chunk.len()).saturating_sub(cap);
    if overflow > 0 {
        output.drain(..overflow);
    }
    output.extend_from_slice(chunk);
}

fn format_external_cli_worker_stderr(stderr: &str) -> Option<String> {
    let compact = stderr.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.is_empty() {
        return None;
    }
    let mut end = compact.len().min(MAX_CAPTURED_WORKER_STDERR_BYTES);
    while end > 0 && !compact.is_char_boundary(end) {
        end -= 1;
    }
    let suffix = if end < compact.len() { "…" } else { "" };
    Some(format!("{}{}", &compact[..end], suffix))
}

async fn write_external_cli_worker_command(
    stdin: &mut tokio::process::ChildStdin,
    command: &ExternalCliWorkerCommand,
) -> Result<(), String> {
    let line = serde_json::to_string(command)
        .map_err(|error| format!("serialize external runner worker command failed: {error}"))?;
    if line.len() > EXTERNAL_CLI_WORKER_MAX_FRAME_BYTES {
        return Err(format!(
            "external runner worker command exceeds hard limit: {} > {} bytes",
            line.len(),
            EXTERNAL_CLI_WORKER_MAX_FRAME_BYTES
        ));
    }
    stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|error| format!("write external runner worker command failed: {error}"))?;
    stdin
        .write_all(b"\n")
        .await
        .map_err(|error| format!("write external runner worker command newline failed: {error}"))?;
    stdin
        .flush()
        .await
        .map_err(|error| format!("flush external runner worker command failed: {error}"))
}

fn send_external_cli_worker_event(event: &ExternalCliWorkerEvent) -> Result<(), String> {
    let line = serde_json::to_string(event)
        .map_err(|error| format!("serialize external runner worker event failed: {error}"))?;
    if line.len() > EXTERNAL_CLI_WORKER_MAX_FRAME_BYTES {
        return Err(format!(
            "external runner worker event exceeds hard limit: {} > {} bytes",
            line.len(),
            EXTERNAL_CLI_WORKER_MAX_FRAME_BYTES
        ));
    }
    let mut stdout = std::io::stdout().lock();
    stdout
        .write_all(line.as_bytes())
        .map_err(|error| format!("write external runner worker event failed: {error}"))?;
    stdout
        .write_all(b"\n")
        .map_err(|error| format!("write external runner worker event newline failed: {error}"))?;
    stdout
        .flush()
        .map_err(|error| format!("flush external runner worker event failed: {error}"))
}

async fn queue_external_cli_worker_event(
    tx: &mpsc::Sender<ExternalCliWorkerEvent>,
    event: ExternalCliWorkerEvent,
) -> Result<(), String> {
    tx.send(event)
        .await
        .map_err(|_| "external runner worker event writer closed".to_string())
}

/// 终止所有正在运行的 external CLI 子进程。在 Bifrost 进程退出时调用，
/// 防止使用 `process_group(0)` 启动的子进程组变成孤儿进程。
pub fn kill_all_active_runs() {
    let entries: Vec<(String, u32)> = ACTIVE_RUNS
        .iter()
        .map(|entry| (entry.key().clone(), *entry.value()))
        .collect();
    for (run_id, pid) in entries {
        tracing::info!(run_id, pid, "external_cli: killing active run on shutdown");
        if let Err(error) = terminate_process(pid) {
            tracing::warn!(run_id, pid, %error, "external_cli: failed to terminate on shutdown");
        }
        ACTIVE_RUNS.remove(&run_id);
    }
    ACTIVE_SESSIONS.clear();
}

fn terminate_process(pid: u32) -> Result<(), String> {
    if pid == 0 {
        return Err("refusing to terminate pid 0".to_string());
    }
    terminate_process_impl(pid)
}

#[cfg(unix)]
fn terminate_process_impl(pid: u32) -> Result<(), String> {
    use nix::errno::Errno;

    if pid > i32::MAX as u32 {
        return Err(format!("pid {pid} is too large to terminate"));
    }

    match signal_process_group_or_child(pid, nix::sys::signal::Signal::SIGTERM) {
        Ok(ProcessSignalOutcome::Signaled) => {
            schedule_process_group_force_kill(pid);
            Ok(())
        }
        Ok(ProcessSignalOutcome::NotFound) | Err(Errno::ESRCH) => {
            // Entire group is already gone — nothing to do, and do not schedule
            // a delayed SIGKILL that could hit a reused pid/process group.
            Ok(())
        }
        Err(error) => Err(format!("failed to terminate process group {pid}: {error}")),
    }
}

#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProcessSignalOutcome {
    Signaled,
    NotFound,
}

#[cfg(unix)]
fn signal_process_group_or_child(
    pid: u32,
    signal: nix::sys::signal::Signal,
) -> Result<ProcessSignalOutcome, nix::errno::Errno> {
    use nix::errno::Errno;
    use nix::sys::signal::kill;
    use nix::unistd::Pid;

    // We always spawn with process_group(0), so the child PID is the group leader.
    // Signal the process group first so shell-spawned children are covered.
    let group_pid = Pid::from_raw(-(pid as i32));
    match kill(group_pid, signal) {
        Ok(()) => Ok(ProcessSignalOutcome::Signaled),
        Err(Errno::ESRCH) => Ok(ProcessSignalOutcome::NotFound),
        Err(Errno::EPERM) => {
            let child_pid = Pid::from_raw(pid as i32);
            match kill(child_pid, signal) {
                Ok(()) => Ok(ProcessSignalOutcome::Signaled),
                Err(Errno::ESRCH) => Ok(ProcessSignalOutcome::NotFound),
                Err(error) => Err(error),
            }
        }
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn schedule_process_group_force_kill(pid: u32) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(PROCESS_KILL_GRACE_MS));
        match signal_process_group_or_child(pid, nix::sys::signal::Signal::SIGKILL) {
            Ok(ProcessSignalOutcome::Signaled | ProcessSignalOutcome::NotFound) => {}
            Err(error) => {
                tracing::warn!(
                    pid,
                    %error,
                    "failed to force-kill process group after SIGTERM grace"
                );
            }
        }
    });
}

#[cfg(windows)]
fn terminate_process_impl(pid: u32) -> Result<(), String> {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = StdCommand::new("taskkill")
        .arg("/PID")
        .arg(pid.to_string())
        .arg("/T")
        .arg("/F")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|error| format!("failed to invoke taskkill for pid {pid}: {error}"))?;
    if output.status.success()
        || taskkill_message_indicates_missing_process(&output.stdout, &output.stderr)
        || !windows_process_exists(pid)
    {
        Ok(())
    } else {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(format!(
            "taskkill /PID {pid} /T /F exited with status {}; stdout: {}; stderr: {}",
            output.status,
            stdout.trim(),
            stderr.trim()
        ))
    }
}

#[cfg(any(windows, test))]
fn taskkill_message_indicates_missing_process(stdout: &[u8], stderr: &[u8]) -> bool {
    let stdout = String::from_utf8_lossy(stdout);
    let stderr = String::from_utf8_lossy(stderr);
    let message = format!("{stdout}\n{stderr}").to_ascii_lowercase();
    message.contains("not found")
        || message.contains("no running instance of the task")
        || message.contains("cannot find the process")
}

#[cfg(windows)]
fn windows_process_exists(pid: u32) -> bool {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Ok(output) = StdCommand::new("tasklist")
        .arg("/FI")
        .arg(format!("PID eq {pid}"))
        .arg("/FO")
        .arg("CSV")
        .arg("/NH")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return true;
    };
    if !output.status.success() {
        return true;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout.contains(&format!("\"{pid}\""))
}

pub fn parse_progress_events(stdout: &str) -> Vec<ExternalCliProgressEvent> {
    let mut events = Vec::new();
    let mut state = ExternalCliParseState::default();
    for line in stdout.lines() {
        if let Some(event) = parse_progress_event_line_with_state(line, &mut state) {
            events.extend(expand_subagent_progress_event(event));
        }
    }
    events
}

pub(super) fn expand_subagent_progress_event(
    event: ExternalCliProgressEvent,
) -> Vec<ExternalCliProgressEvent> {
    if event.event_type != ExternalCliProgressEventType::SubAgentUpdated {
        return vec![event];
    }
    let Some(item) = event.raw.get("item") else {
        return vec![event];
    };
    let states = item
        .get("agentsStates")
        .or_else(|| item.get("agents_states"))
        .and_then(serde_json::Value::as_object);
    let receiver_ids = item
        .get("receiverThreadIds")
        .or_else(|| item.get("receiver_thread_ids"))
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .map(str::to_string)
        .collect::<Vec<_>>();
    let agent_ids = states
        .map(|states| states.keys().cloned().collect::<Vec<_>>())
        .filter(|ids| !ids.is_empty())
        .unwrap_or(receiver_ids);
    if agent_ids.len() <= 1 {
        return vec![event];
    }

    let base_subagent = event.raw.get("subagent").cloned().unwrap_or_default();
    let base_id = value_text(&base_subagent, &["id"])
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| format!("subagent-{}", now_ms()));
    let call_status = value_text(item, &["status"]);
    let item_completed =
        value_text(&event.raw, &["type"]).is_some_and(|event_type| event_type == "item.completed");

    agent_ids
        .into_iter()
        .map(|agent_id| {
            let state = states.and_then(|states| states.get(&agent_id));
            let status = normalize_codex_subagent_status(
                state
                    .and_then(|state| value_text(state, &["status"]))
                    .as_deref(),
                call_status.as_deref(),
                item_completed,
            );
            let detail = state
                .and_then(|state| value_text(state, &["message"]))
                .or_else(|| value_text(item, &["error", "result", "message"]));
            let mut expanded = event.clone();
            if let Some(subagent) = expanded
                .raw
                .get_mut("subagent")
                .and_then(serde_json::Value::as_object_mut)
            {
                subagent.insert(
                    "id".to_string(),
                    serde_json::json!(format!("{base_id}:{agent_id}")),
                );
                subagent.insert("agentId".to_string(), serde_json::json!(agent_id));
                subagent.insert("status".to_string(), serde_json::json!(status));
                subagent.insert("detail".to_string(), serde_json::json!(detail));
            }
            expanded
        })
        .collect()
}

#[derive(Default)]
struct ExternalCliParseState {
    claude_tools: BTreeMap<String, ClaudeCodeToolContext>,
}

#[derive(Clone, Debug, Default)]
struct ClaudeCodeToolContext {
    name: String,
    arguments: serde_json::Value,
    started_at_ms: u64,
}

fn parse_progress_event_line_with_state(
    line: &str,
    state: &mut ExternalCliParseState,
) -> Option<ExternalCliProgressEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let raw = serde_json::from_str::<serde_json::Value>(trimmed).ok()?;
    parse_progress_event(raw, state)
}

fn parse_progress_event(
    raw: serde_json::Value,
    state: &mut ExternalCliParseState,
) -> Option<ExternalCliProgressEvent> {
    let event_type = value_text(&raw, &["type", "event", "kind"])?;
    if let Some(event) = parse_codex_cli_event(&event_type, &raw) {
        return Some(event);
    }
    if let Some(event) = parse_claude_code_event(&event_type, &raw, state) {
        return Some(event);
    }
    if matches!(event_type.as_str(), "plan_updated" | "todo_list") {
        let steps = todo_list_steps_from_raw(&raw);
        if !steps.is_empty() {
            return Some(ExternalCliProgressEvent {
                event_type: ExternalCliProgressEventType::PlanUpdated,
                content: format!("plan updated ({} steps)", steps.len()),
                title: value_text(&raw, &["title", "name"]),
                raw,
            });
        }
    }
    let content = value_text(
        &raw,
        &[
            "content", "delta", "message", "text", "summary", "final", "status",
        ],
    )
    .unwrap_or_default();
    let title = value_text(&raw, &["title", "name", "tool_name"]);
    let normalized_type = match event_type.as_str() {
        "run_started" | "started" => ExternalCliProgressEventType::RunStarted,
        "status" | "status_changed" => ExternalCliProgressEventType::Status,
        "assistant_delta" | "agent_message_delta" | "message_delta" => {
            ExternalCliProgressEventType::AssistantDelta
        }
        "assistant_final" | "agent_message" | "message" => {
            ExternalCliProgressEventType::AssistantFinal
        }
        "tool_started" | "tool_call_started" => ExternalCliProgressEventType::ToolStarted,
        "tool_finished" | "tool_call_finished" => ExternalCliProgressEventType::ToolFinished,
        "run_finished" | "finished" | "done" => ExternalCliProgressEventType::RunFinished,
        "run_failed" | "failed" | "error" => ExternalCliProgressEventType::RunFailed,
        other if other.contains("delta") => ExternalCliProgressEventType::AssistantDelta,
        other if other.contains("final") => ExternalCliProgressEventType::AssistantFinal,
        _ => return None,
    };
    Some(ExternalCliProgressEvent {
        event_type: normalized_type,
        content,
        title,
        raw,
    })
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ExternalCliProgressStatusContext<'a> {
    runner_id: Option<&'a str>,
    model: Option<&'a str>,
    model_source: Option<&'a str>,
    reasoning_effort: Option<&'a str>,
    reasoning_summary: Option<&'a str>,
    work_dir: Option<&'a Path>,
}

impl<'a> ExternalCliProgressStatusContext<'a> {
    pub fn new(
        runner_id: Option<&'a str>,
        model: Option<&'a str>,
        model_source: Option<&'a str>,
        reasoning_effort: Option<&'a str>,
        reasoning_summary: Option<&'a str>,
        work_dir: Option<&'a Path>,
    ) -> Self {
        Self {
            runner_id,
            model,
            model_source,
            reasoning_effort,
            reasoning_summary,
            work_dir,
        }
    }
}

pub fn external_progress_to_agent_turn_event(
    session_key: &str,
    adapter: &str,
    context: ExternalCliProgressStatusContext<'_>,
    event: &ExternalCliProgressEvent,
) -> Option<bifrost_agent::AgentTurnProgressEvent> {
    match event.event_type {
        ExternalCliProgressEventType::RunStarted | ExternalCliProgressEventType::Status => {
            let mut status = bifrost_agent::ActiveTurnStatus::new(session_key);
            status.state = if event.content.trim().is_empty() {
                "running".to_string()
            } else {
                event.content.trim().to_string()
            };
            status.runner_type = Some(adapter.to_string());
            status.runner_id = context.runner_id.map(str::to_string);
            status.model = context.model.map(str::to_string);
            status.model_provider = context.model_source.map(str::to_string);
            status.model_reasoning_effort = context.reasoning_effort.map(str::to_string);
            status.model_reasoning_summary = context.reasoning_summary.map(str::to_string);
            status.work_dir = context.work_dir.map(|path| path.display().to_string());
            Some(bifrost_agent::AgentTurnProgressEvent::Status(Box::new(
                status,
            )))
        }
        ExternalCliProgressEventType::AssistantDelta => {
            Some(bifrost_agent::AgentTurnProgressEvent::AssistantDelta {
                content: event.content.clone(),
            })
        }
        ExternalCliProgressEventType::AssistantFinal => {
            Some(bifrost_agent::AgentTurnProgressEvent::AssistantFinal {
                content: event.content.clone(),
            })
        }
        ExternalCliProgressEventType::PlanUpdated => {
            let steps = external_progress_plan_steps(event);
            if steps.is_empty() {
                None
            } else {
                Some(bifrost_agent::AgentTurnProgressEvent::PlanUpdated {
                    steps,
                    title: event.title.clone(),
                })
            }
        }
        ExternalCliProgressEventType::SubAgentUpdated => external_progress_subagent(event)
            .map(|progress| bifrost_agent::AgentTurnProgressEvent::SubAgentUpdated { progress }),
        ExternalCliProgressEventType::ToolStarted => {
            Some(bifrost_agent::AgentTurnProgressEvent::ToolStarted {
                tool_name: event_title_or_default(event, "runner"),
                arguments: event.content.clone(),
            })
        }
        ExternalCliProgressEventType::ToolFinished => {
            Some(bifrost_agent::AgentTurnProgressEvent::ToolFinished {
                log: bifrost_agent::ToolCallLog {
                    tool_name: event_title_or_default(event, "runner"),
                    arguments: external_progress_arguments_text(event),
                    result: external_progress_result_text(event, context.work_dir),
                    success: event
                        .raw
                        .get("success")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(true),
                },
                duration_ms: event
                    .raw
                    .get("durationMs")
                    .or_else(|| event.raw.get("duration_ms"))
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0),
            })
        }
        ExternalCliProgressEventType::RunFinished => {
            Some(bifrost_agent::AgentTurnProgressEvent::TurnFinished {
                content: event.content.clone(),
            })
        }
        ExternalCliProgressEventType::RunFailed => {
            Some(bifrost_agent::AgentTurnProgressEvent::TurnFailed {
                error: event.content.clone(),
            })
        }
    }
}

pub fn external_progress_subagent(
    event: &ExternalCliProgressEvent,
) -> Option<bifrost_agent::SubAgentProgress> {
    let subagent = event.raw.get("subagent")?;
    let status = match value_text(subagent, &["status"])
        .unwrap_or_else(|| "unknown".to_string())
        .as_str()
    {
        "pending" | "pending_init" | "pendingInit" => bifrost_agent::SubAgentStatus::Pending,
        "running" => bifrost_agent::SubAgentStatus::Running,
        "completed" | "shutdown" => bifrost_agent::SubAgentStatus::Completed,
        "failed" | "errored" | "not_found" | "notFound" => bifrost_agent::SubAgentStatus::Failed,
        "interrupted" => bifrost_agent::SubAgentStatus::Interrupted,
        _ => bifrost_agent::SubAgentStatus::Unknown,
    };
    Some(bifrost_agent::SubAgentProgress {
        id: value_text(subagent, &["id"])
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| format!("subagent-{}", now_ms())),
        agent_id: value_text(subagent, &["agentId", "agent_id"]),
        label: value_text(subagent, &["label"]),
        task: value_text(subagent, &["task"]).unwrap_or_default(),
        phase: value_text(subagent, &["phase"]).unwrap_or_else(|| "working".to_string()),
        status,
        detail: value_text(subagent, &["detail"]),
        started_at_ms: subagent
            .get("startedAtMs")
            .or_else(|| subagent.get("started_at_ms"))
            .and_then(serde_json::Value::as_u64),
        updated_at_ms: subagent
            .get("updatedAtMs")
            .or_else(|| subagent.get("updated_at_ms"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or_else(now_ms),
        duration_ms: subagent
            .get("durationMs")
            .or_else(|| subagent.get("duration_ms"))
            .and_then(serde_json::Value::as_u64),
    })
}

fn external_progress_arguments_text(event: &ExternalCliProgressEvent) -> String {
    if let Some(text) = event
        .raw
        .get("arguments")
        .and_then(|value| {
            value
                .get("command")
                .and_then(serde_json::Value::as_str)
                .or_else(|| value.as_str())
        })
        .or_else(|| event.raw.get("args").and_then(serde_json::Value::as_str))
        .or_else(|| {
            event
                .raw
                .get("item")
                .and_then(|item| item.get("command"))
                .and_then(serde_json::Value::as_str)
        })
        .or_else(|| {
            event
                .raw
                .get("item")
                .and_then(|item| item.get("arguments"))
                .and_then(serde_json::Value::as_str)
        })
    {
        return text.to_string();
    }
    event
        .raw
        .get("arguments")
        .filter(|value| !value.is_null())
        .and_then(|value| serde_json::to_string(value).ok())
        .unwrap_or_default()
}

fn external_progress_result_text(
    event: &ExternalCliProgressEvent,
    work_dir: Option<&Path>,
) -> String {
    if external_progress_is_file_change(event, external_progress_item(event)) {
        if let Some(detail) =
            file_change_detail_from_value_with_work_dir(external_progress_item(event), work_dir)
        {
            return detail;
        }
    }
    if !event.content.trim().is_empty() {
        return event.content.clone();
    }
    external_progress_structured_detail(event, work_dir).unwrap_or_default()
}

fn external_progress_item(event: &ExternalCliProgressEvent) -> &serde_json::Value {
    event
        .raw
        .get("item")
        .or_else(|| event.raw.pointer("/params/item"))
        .unwrap_or(&event.raw)
}

fn external_progress_structured_detail(
    event: &ExternalCliProgressEvent,
    work_dir: Option<&Path>,
) -> Option<String> {
    let item = external_progress_item(event);
    if external_progress_is_file_change(event, item) {
        return file_change_detail_from_value_with_work_dir(item, work_dir)
            .or_else(|| serde_json::to_string_pretty(item).ok());
    }
    None
}

fn event_title_or_default(event: &ExternalCliProgressEvent, default: &str) -> String {
    let title = event
        .title
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            event
                .raw
                .get("tool_name")
                .or_else(|| event.raw.get("name"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
        .unwrap_or(default);
    if is_file_change_item_type(title) {
        "文件变更".to_string()
    } else {
        title.to_string()
    }
}

fn is_file_change_item_type(item_type: &str) -> bool {
    matches!(
        item_type,
        "fileChange"
            | "file_change"
            | "file_changes"
            | "file_diff"
            | "file_edit"
            | "file_edits"
            | "patch"
    )
}

fn external_progress_is_file_change(
    event: &ExternalCliProgressEvent,
    item: &serde_json::Value,
) -> bool {
    event.title.as_deref().is_some_and(is_file_change_item_type)
        || value_text_path(item, &["type"])
            .is_some_and(|item_type| is_file_change_item_type(&item_type))
        || value_text_path(&event.raw, &["tool_name"])
            .is_some_and(|tool_name| is_file_change_item_type(&tool_name))
}

fn codex_file_change_event(raw: &serde_json::Value, item_type: &str) -> ExternalCliProgressEvent {
    let content = raw
        .get("item")
        .and_then(file_change_detail_from_value)
        .unwrap_or_else(|| {
            raw.get("item")
                .and_then(|item| serde_json::to_string_pretty(item).ok())
                .unwrap_or_default()
        });
    let mut enriched_raw = raw.clone();
    if let Some(object) = enriched_raw.as_object_mut() {
        object
            .entry("tool_name".to_string())
            .or_insert_with(|| serde_json::json!("file_change"));
        object
            .entry("success".to_string())
            .or_insert_with(|| serde_json::json!(true));
    }
    ExternalCliProgressEvent {
        event_type: ExternalCliProgressEventType::ToolFinished,
        content,
        title: Some(if item_type == "patch" {
            "file_change".to_string()
        } else {
            item_type.to_string()
        }),
        raw: enriched_raw,
    }
}

fn file_change_detail_from_value(value: &serde_json::Value) -> Option<String> {
    file_change_detail_from_value_with_work_dir(value, None)
}

fn file_change_detail_from_value_with_work_dir(
    value: &serde_json::Value,
    work_dir: Option<&Path>,
) -> Option<String> {
    let mut lines = Vec::new();
    for key in ["text", "message", "summary", "content", "description"] {
        if let Some(text) = value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            lines.push(text.to_string());
        }
    }
    for key in ["file", "path", "file_path", "filePath", "filename", "name"] {
        if let Some(path) = value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|path| !path.is_empty())
        {
            let diff = ["diff", "patch"].iter().find_map(|key| {
                value
                    .get(*key)
                    .and_then(serde_json::Value::as_str)
                    .filter(|text| !text.trim().is_empty())
            });
            lines.push(format_file_change_path(
                path,
                file_change_action_label(value).as_deref(),
                diff,
                work_dir,
            ));
            break;
        }
    }
    for key in ["files", "changes", "edits"] {
        if let Some(items) = value.get(key).and_then(serde_json::Value::as_array) {
            append_file_change_items(&mut lines, key, items, work_dir);
        }
    }
    for key in ["diff", "patch"] {
        if let Some(text) = value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .filter(|text| !text.trim().is_empty())
        {
            lines.push(format!("{key}:"));
            lines.extend(text.lines().map(|line| format!("  {line}")));
        }
    }
    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}

fn append_file_change_items(
    lines: &mut Vec<String>,
    label: &str,
    items: &[serde_json::Value],
    work_dir: Option<&Path>,
) {
    if items.is_empty() {
        return;
    }
    lines.push(format!("{label}:"));
    for item in items {
        if let Some(path) = item.as_str().map(str::trim).filter(|path| !path.is_empty()) {
            lines.push(format!("- {path}"));
            continue;
        }
        if let Some(object) = item.as_object() {
            let path = ["path", "file_path", "filePath", "filename", "name"]
                .iter()
                .find_map(|key| {
                    object
                        .get(*key)
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                })
                .unwrap_or("[unknown file]");
            let diff = ["diff", "patch"].iter().find_map(|key| {
                object
                    .get(*key)
                    .and_then(serde_json::Value::as_str)
                    .filter(|value| !value.trim().is_empty())
            });
            lines.push(format!(
                "- {}",
                format_file_change_path(
                    path,
                    file_change_action_label(item).as_deref(),
                    diff,
                    work_dir,
                )
            ));
            if let Some(summary) = ["summary", "message", "description"]
                .iter()
                .find_map(|key| {
                    object
                        .get(*key)
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                })
            {
                lines.extend(summary.lines().map(|line| format!("  {line}")));
            }
            if let Some(diff) = ["diff", "patch"].iter().find_map(|key| {
                object
                    .get(*key)
                    .and_then(serde_json::Value::as_str)
                    .filter(|value| !value.trim().is_empty())
            }) {
                lines.extend(diff.lines().map(|line| format!("  {line}")));
            }
        }
    }
}

fn file_change_action_label(value: &serde_json::Value) -> Option<String> {
    let action = ["action", "operation"]
        .iter()
        .find_map(|key| value.get(*key).and_then(serde_json::Value::as_str))
        .or_else(|| value.get("kind").and_then(serde_json::Value::as_str))
        .or_else(|| {
            value
                .get("kind")
                .and_then(|kind| kind.get("type"))
                .and_then(serde_json::Value::as_str)
        })
        .or_else(|| value.get("status").and_then(serde_json::Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    Some(
        match action.to_ascii_lowercase().as_str() {
            "add" | "added" | "create" | "created" => "新增",
            "delete" | "deleted" | "remove" | "removed" => "删除",
            "update" | "updated" | "modify" | "modified" => "修改",
            "move" | "moved" | "rename" | "renamed" => "移动",
            _ => action,
        }
        .to_string(),
    )
}

fn format_file_change_path(
    path: &str,
    action: Option<&str>,
    diff: Option<&str>,
    work_dir: Option<&Path>,
) -> String {
    let mut details = Vec::new();
    if let Some(diff) = diff {
        let is_plain_file_content =
            matches!(action, Some("新增" | "删除")) && !looks_like_unified_diff(diff);
        let (added, deleted, modified) = if is_plain_file_content {
            (0, 0, 0)
        } else {
            unified_diff_line_stats(diff)
        };
        if modified > 0 {
            details.push(format!("修改 {modified} 行"));
        }
        if added > 0 {
            details.push(format!("新增 {added} 行"));
        }
        if deleted > 0 {
            details.push(format!("删除 {deleted} 行"));
        }
        if added == 0 && deleted == 0 && modified == 0 {
            let line_count = diff.lines().count();
            match action {
                Some("新增") if line_count > 0 => details.push(format!("新增 {line_count} 行")),
                Some("删除") if line_count > 0 => details.push(format!("删除 {line_count} 行")),
                _ => {}
            }
        }
    }
    if details.is_empty() {
        if let Some(action) = action {
            details.push(action.to_string());
        }
    }
    if details.is_empty() {
        format!("file: {}", display_file_change_path(path, work_dir))
    } else {
        format!(
            "file: {} ({})",
            display_file_change_path(path, work_dir),
            details.join(" · ")
        )
    }
}

fn display_file_change_path(path: &str, work_dir: Option<&Path>) -> String {
    let path = Path::new(path);
    work_dir
        .and_then(|root| path.strip_prefix(root).ok())
        .filter(|relative| !relative.as_os_str().is_empty())
        .unwrap_or(path)
        .display()
        .to_string()
}

fn looks_like_unified_diff(diff: &str) -> bool {
    diff.lines().any(|line| line.starts_with("@@"))
        || (diff.lines().any(|line| line.starts_with("--- "))
            && diff.lines().any(|line| line.starts_with("+++ ")))
}

fn unified_diff_line_stats(diff: &str) -> (usize, usize, usize) {
    let mut added = 0usize;
    let mut deleted = 0usize;
    let mut modified = 0usize;
    let mut block_added = 0usize;
    let mut block_deleted = 0usize;
    for line in diff.lines() {
        if line.starts_with("+++") || line.starts_with("---") {
            accumulate_diff_block_stats(
                &mut added,
                &mut deleted,
                &mut modified,
                &mut block_added,
                &mut block_deleted,
            );
            continue;
        }
        if line.starts_with('+') {
            block_added += 1;
        } else if line.starts_with('-') {
            block_deleted += 1;
        } else {
            accumulate_diff_block_stats(
                &mut added,
                &mut deleted,
                &mut modified,
                &mut block_added,
                &mut block_deleted,
            );
        }
    }
    accumulate_diff_block_stats(
        &mut added,
        &mut deleted,
        &mut modified,
        &mut block_added,
        &mut block_deleted,
    );
    (added, deleted, modified)
}

fn accumulate_diff_block_stats(
    added: &mut usize,
    deleted: &mut usize,
    modified: &mut usize,
    block_added: &mut usize,
    block_deleted: &mut usize,
) {
    let block_modified = (*block_added).min(*block_deleted);
    *modified += block_modified;
    *added += *block_added - block_modified;
    *deleted += *block_deleted - block_modified;
    *block_added = 0;
    *block_deleted = 0;
}

fn is_codex_like_adapter(adapter: &str) -> bool {
    matches!(
        adapter,
        DEFAULT_ADAPTER | TRAEX_ADAPTER | CLAUDE_CODE_ADAPTER
    )
}

fn parse_codex_cli_event(
    event_type: &str,
    raw: &serde_json::Value,
) -> Option<ExternalCliProgressEvent> {
    match event_type {
        "thread.started" => Some(ExternalCliProgressEvent {
            event_type: ExternalCliProgressEventType::RunStarted,
            content: value_text(raw, &["thread_id"])
                .unwrap_or_else(|| "thread started".to_string()),
            title: Some("Codex thread".to_string()),
            raw: raw.clone(),
        }),
        "turn.started" => Some(ExternalCliProgressEvent {
            event_type: ExternalCliProgressEventType::Status,
            content: "turn started".to_string(),
            title: Some("Codex turn".to_string()),
            raw: raw.clone(),
        }),
        "turn.completed" => Some(ExternalCliProgressEvent {
            event_type: ExternalCliProgressEventType::RunFinished,
            content: "turn completed".to_string(),
            title: Some("Codex turn".to_string()),
            raw: raw.clone(),
        }),
        "item.started" => {
            let item_type = value_text_path(raw, &["item", "type"])?;
            if item_type == "todo_list" {
                return codex_todo_list_event(raw);
            }
            if is_codex_collaboration_tool_item_type(&item_type) {
                return codex_collaboration_tool_event(raw, false);
            }
            if is_codex_subagent_activity_item_type(&item_type) {
                return None;
            }
            match item_type.as_str() {
                "command_execution" => Some(codex_command_execution_event(
                    raw,
                    ExternalCliProgressEventType::ToolStarted,
                )),
                "tool_call" => Some(ExternalCliProgressEvent {
                    event_type: ExternalCliProgressEventType::ToolStarted,
                    content: value_text_path(raw, &["item", "arguments"])
                        .or_else(|| value_text_path(raw, &["item", "command"]))
                        .unwrap_or_default(),
                    title: value_text_path(raw, &["item", "name"]).or(Some(item_type)),
                    raw: raw.clone(),
                }),
                _ => Some(ExternalCliProgressEvent {
                    event_type: ExternalCliProgressEventType::Status,
                    content: value_text_path(raw, &["item", "status"])
                        .unwrap_or_else(|| format!("{item_type} started")),
                    title: Some(item_type),
                    raw: raw.clone(),
                }),
            }
        }
        "item.updated" => {
            let item_type = value_text_path(raw, &["item", "type"])?;
            if item_type == "todo_list" {
                codex_todo_list_event(raw)
            } else {
                None
            }
        }
        "item.completed" => {
            let item_type = value_text_path(raw, &["item", "type"])?;
            if item_type == "todo_list" {
                return codex_todo_list_event(raw);
            }
            if is_codex_collaboration_tool_item_type(&item_type) {
                return codex_collaboration_tool_event(raw, true);
            }
            if is_codex_subagent_activity_item_type(&item_type) {
                return None;
            }
            if item_type == "command_execution" {
                return Some(codex_command_execution_event(
                    raw,
                    ExternalCliProgressEventType::ToolFinished,
                ));
            }
            if is_file_change_item_type(&item_type) {
                return Some(codex_file_change_event(raw, &item_type));
            }
            let content = value_text_path(raw, &["item", "text"])
                .or_else(|| value_text_path(raw, &["item", "message"]))
                .or_else(|| value_text_path(raw, &["item", "summary"]))
                .or_else(|| value_text_path(raw, &["item", "content"]))
                .or_else(|| value_text_path(raw, &["item", "title"]))
                .unwrap_or_default();
            let normalized_type = match item_type.as_str() {
                "agent_message" => ExternalCliProgressEventType::AssistantFinal,
                "reasoning" | "reasoning_summary" => ExternalCliProgressEventType::AssistantDelta,
                // Codex CLI currently emits non-fatal config warnings as
                // `item.completed` with `item.type=error`. The process exit
                // status remains the source of truth for run failure.
                "error" => ExternalCliProgressEventType::Status,
                "tool_call" | "tool_result" => ExternalCliProgressEventType::ToolFinished,
                _ => ExternalCliProgressEventType::Status,
            };
            Some(ExternalCliProgressEvent {
                event_type: normalized_type,
                content,
                title: Some(item_type),
                raw: raw.clone(),
            })
        }
        _ if codex_event_is_token_usage_refresh(event_type, raw) => {
            Some(ExternalCliProgressEvent {
                event_type: ExternalCliProgressEventType::Status,
                content: "token usage updated".to_string(),
                title: Some("token usage".to_string()),
                raw: raw.clone(),
            })
        }
        _ => None,
    }
}

fn is_codex_collaboration_tool_item_type(item_type: &str) -> bool {
    matches!(
        item_type,
        "collabAgentToolCall" | "collab_agent_tool_call" | "collaboration_tool_call"
    )
}

fn is_codex_subagent_activity_item_type(item_type: &str) -> bool {
    matches!(item_type, "subAgentActivity" | "sub_agent_activity")
}

fn codex_collaboration_tool_event(
    raw: &serde_json::Value,
    completed: bool,
) -> Option<ExternalCliProgressEvent> {
    let item = raw.get("item")?;
    let tool_name =
        value_text(item, &["tool", "name"]).unwrap_or_else(|| "collabAgentToolCall".to_string());
    let arguments = codex_collaboration_tool_arguments(item);
    let result = if completed {
        item.get("result")
            .or_else(|| item.get("error"))
            .or_else(|| item.get("message"))
            .map(json_value_text)
            .or_else(|| value_text(item, &["status"]))
            .unwrap_or_default()
    } else {
        claude_code_tool_arguments_text(&arguments)
    };
    let failed = value_text(item, &["status"]).is_some_and(|status| {
        matches!(
            status.trim().to_ascii_lowercase().as_str(),
            "failed" | "errored" | "error" | "interrupted" | "cancelled" | "canceled"
        )
    }) || item.get("error").is_some_and(|error| !error.is_null());
    let mut enriched_raw = raw.clone();
    if let Some(item) = enriched_raw
        .get_mut("item")
        .and_then(serde_json::Value::as_object_mut)
    {
        remove_codex_collaboration_internal_fields(item);
        if let Some(arguments) = item
            .get_mut("arguments")
            .and_then(serde_json::Value::as_object_mut)
        {
            remove_codex_collaboration_internal_fields(arguments);
        }
    }
    if let Some(object) = enriched_raw.as_object_mut() {
        object.insert("tool_name".to_string(), serde_json::json!(tool_name));
        object.insert(
            "tool_use_id".to_string(),
            item.get("id").cloned().unwrap_or(serde_json::Value::Null),
        );
        object.insert("arguments".to_string(), arguments);
        if completed {
            object.insert("success".to_string(), serde_json::json!(!failed));
        }
    }
    Some(ExternalCliProgressEvent {
        event_type: if completed {
            ExternalCliProgressEventType::ToolFinished
        } else {
            ExternalCliProgressEventType::ToolStarted
        },
        content: result,
        title: Some(tool_name),
        raw: enriched_raw,
    })
}

fn codex_collaboration_tool_arguments(item: &serde_json::Value) -> serde_json::Value {
    if let Some(arguments) = item.get("arguments").filter(|value| !value.is_null()) {
        let mut arguments = arguments.clone();
        if let Some(arguments) = arguments.as_object_mut() {
            remove_codex_collaboration_internal_fields(arguments);
        }
        return arguments;
    }
    let mut arguments = serde_json::Map::new();
    for key in ["prompt", "message", "input"] {
        if let Some(value) = item.get(key).filter(|value| !value.is_null()) {
            arguments.insert(key.to_string(), value.clone());
        }
    }
    serde_json::Value::Object(arguments)
}

fn remove_codex_collaboration_internal_fields(
    object: &mut serde_json::Map<String, serde_json::Value>,
) {
    for key in [
        "agentsStates",
        "agents_states",
        "senderThreadId",
        "sender_thread_id",
        "receiverThreadIds",
        "receiver_thread_ids",
    ] {
        object.remove(key);
    }
}

fn json_value_text(value: &serde_json::Value) -> String {
    value
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| value.to_string())
}

fn normalize_codex_subagent_status(
    agent_status: Option<&str>,
    call_status: Option<&str>,
    item_completed: bool,
) -> &'static str {
    match agent_status {
        Some("completed" | "shutdown") => return "completed",
        Some("errored" | "notFound" | "not_found") => return "failed",
        Some("interrupted") => return "interrupted",
        Some("running") => return "running",
        Some("pendingInit" | "pending_init") => return "pending",
        _ => {}
    }
    match call_status {
        Some("failed") => "failed",
        Some("completed") => "completed",
        Some("inProgress" | "in_progress") => "running",
        _ if item_completed => "completed",
        _ => "running",
    }
}

fn codex_event_is_token_usage_refresh(event_type: &str, raw: &serde_json::Value) -> bool {
    if raw
        .get("usage")
        .or_else(|| raw.get("message").and_then(|message| message.get("usage")))
        .is_none()
    {
        return false;
    }
    let normalized = event_type
        .trim()
        .to_ascii_lowercase()
        .replace(['-', '.', ' '], "_")
        .split('_')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    matches!(
        normalized.as_str(),
        "token_usage"
            | "token_usage_update"
            | "token_usage_updated"
            | "usage_update"
            | "usage_updated"
    )
}

fn codex_todo_list_event(raw: &serde_json::Value) -> Option<ExternalCliProgressEvent> {
    let steps = todo_list_steps_from_raw(raw);
    if steps.is_empty() {
        return None;
    }
    Some(ExternalCliProgressEvent {
        event_type: ExternalCliProgressEventType::PlanUpdated,
        content: format!("plan updated ({} steps)", steps.len()),
        title: None,
        raw: raw.clone(),
    })
}

pub fn external_progress_plan_steps(event: &ExternalCliProgressEvent) -> Vec<PlanStep> {
    todo_list_steps_from_raw(&event.raw)
}

fn todo_list_steps_from_raw(raw: &serde_json::Value) -> Vec<PlanStep> {
    raw.get("item")
        .and_then(|item| item.get("items"))
        .or_else(|| raw.get("items"))
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(todo_list_item_to_plan_step)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
}

fn todo_list_item_to_plan_step(item: &serde_json::Value) -> Option<PlanStep> {
    let step = item
        .get("text")
        .or_else(|| item.get("step"))
        .or_else(|| item.get("content"))
        .or_else(|| item.get("title"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())?
        .to_string();
    let status = if item
        .get("completed")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
    {
        PlanStepStatus::Completed
    } else {
        item.get("status")
            .and_then(serde_json::Value::as_str)
            .and_then(|status| status.parse::<PlanStepStatus>().ok())
            .unwrap_or(PlanStepStatus::Pending)
    };
    Some(PlanStep { step, status })
}

fn codex_command_execution_event(
    raw: &serde_json::Value,
    event_type: ExternalCliProgressEventType,
) -> ExternalCliProgressEvent {
    let command = value_text_path(raw, &["item", "command"]).unwrap_or_default();
    let output = value_text_path(raw, &["item", "aggregated_output"]).unwrap_or_default();
    let exit_code = raw
        .get("item")
        .and_then(|item| item.get("exit_code"))
        .and_then(serde_json::Value::as_i64);
    let mut enriched_raw = raw.clone();
    if let Some(object) = enriched_raw.as_object_mut() {
        object
            .entry("tool_name".to_string())
            .or_insert_with(|| serde_json::json!("exec_command"));
        object
            .entry("arguments".to_string())
            .or_insert_with(|| serde_json::json!({ "command": command }));
        if let Some(exit_code) = exit_code {
            object
                .entry("success".to_string())
                .or_insert_with(|| serde_json::json!(exit_code == 0));
        }
    }
    ExternalCliProgressEvent {
        content: match &event_type {
            ExternalCliProgressEventType::ToolStarted => command,
            ExternalCliProgressEventType::ToolFinished => output,
            _ => String::new(),
        },
        event_type,
        title: Some("exec_command".to_string()),
        raw: enriched_raw,
    }
}

fn parse_claude_code_event(
    event_type: &str,
    raw: &serde_json::Value,
    state: &mut ExternalCliParseState,
) -> Option<ExternalCliProgressEvent> {
    match event_type {
        "system" => {
            let subtype = value_text(raw, &["subtype"]).unwrap_or_default();
            let session_id = value_text(raw, &["session_id", "sessionId"]);
            if subtype == "init" || session_id.is_some() {
                Some(ExternalCliProgressEvent {
                    event_type: ExternalCliProgressEventType::RunStarted,
                    content: session_id.unwrap_or_else(|| "session started".to_string()),
                    title: Some("Claude Code session".to_string()),
                    raw: raw.clone(),
                })
            } else {
                Some(ExternalCliProgressEvent {
                    event_type: ExternalCliProgressEventType::Status,
                    content: subtype,
                    title: Some("Claude Code".to_string()),
                    raw: raw.clone(),
                })
            }
        }
        "assistant" => {
            if let Some(event) = claude_code_tool_use_event(raw, state) {
                return Some(event);
            }
            let content = claude_code_message_text(raw).unwrap_or_default();
            let event_type = if content.trim().is_empty() {
                ExternalCliProgressEventType::Status
            } else {
                ExternalCliProgressEventType::AssistantFinal
            };
            Some(ExternalCliProgressEvent {
                event_type,
                content,
                title: Some("Claude Code assistant".to_string()),
                raw: raw.clone(),
            })
        }
        "user" => claude_code_tool_result_event(raw, state),
        "result" => {
            let is_error = raw
                .get("is_error")
                .or_else(|| raw.get("isError"))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let content = value_text(raw, &["result", "error", "message"]).unwrap_or_default();
            Some(ExternalCliProgressEvent {
                event_type: if is_error {
                    ExternalCliProgressEventType::RunFailed
                } else {
                    ExternalCliProgressEventType::RunFinished
                },
                content,
                title: Some("Claude Code result".to_string()),
                raw: raw.clone(),
            })
        }
        _ => None,
    }
}

fn claude_code_tool_use_event(
    raw: &serde_json::Value,
    state: &mut ExternalCliParseState,
) -> Option<ExternalCliProgressEvent> {
    let tool_use = claude_code_message_content(raw).and_then(|content| {
        content
            .as_array()?
            .iter()
            .find(|part| part.get("type").and_then(serde_json::Value::as_str) == Some("tool_use"))
    })?;
    let tool_use_id = value_text(tool_use, &["id", "tool_use_id", "toolUseId"])?;
    let tool_name = value_text(tool_use, &["name"]).unwrap_or_else(|| "tool".to_string());
    let arguments = tool_use
        .get("input")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let started_at_ms = now_ms();
    state.claude_tools.insert(
        tool_use_id.clone(),
        ClaudeCodeToolContext {
            name: tool_name.clone(),
            arguments: arguments.clone(),
            started_at_ms,
        },
    );
    let mut enriched_raw = raw.clone();
    if let Some(object) = enriched_raw.as_object_mut() {
        object
            .entry("tool_name".to_string())
            .or_insert_with(|| serde_json::json!(tool_name));
        object
            .entry("tool_use_id".to_string())
            .or_insert_with(|| serde_json::json!(tool_use_id));
        object
            .entry("arguments".to_string())
            .or_insert(arguments.clone());
    }
    Some(ExternalCliProgressEvent {
        event_type: ExternalCliProgressEventType::ToolStarted,
        content: claude_code_tool_arguments_text(&arguments),
        title: Some(tool_name),
        raw: enriched_raw,
    })
}

fn claude_code_tool_result_event(
    raw: &serde_json::Value,
    state: &mut ExternalCliParseState,
) -> Option<ExternalCliProgressEvent> {
    let tool_result = claude_code_message_content(raw).and_then(|content| {
        content.as_array()?.iter().find(|part| {
            part.get("type").and_then(serde_json::Value::as_str) == Some("tool_result")
        })
    })?;
    let tool_use_id = value_text(tool_result, &["tool_use_id", "toolUseId"])?;
    let context = state.claude_tools.get(&tool_use_id).cloned();
    let tool_name = context
        .as_ref()
        .map(|ctx| ctx.name.clone())
        .unwrap_or_else(|| "tool".to_string());
    let arguments = context
        .as_ref()
        .map(|ctx| ctx.arguments.clone())
        .unwrap_or(serde_json::Value::Null);
    let content = value_text(tool_result, &["content"])
        .or_else(|| value_text_path(raw, &["tool_use_result", "stdout"]))
        .unwrap_or_default();
    let stderr = value_text_path(raw, &["tool_use_result", "stderr"]).unwrap_or_default();
    let result = if stderr.trim().is_empty() {
        content.clone()
    } else if content.trim().is_empty() {
        stderr.clone()
    } else {
        format!("{content}\n{stderr}")
    };
    let is_error = tool_result
        .get("is_error")
        .or_else(|| tool_result.get("isError"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let interrupted = raw
        .get("tool_use_result")
        .and_then(|value| value.get("interrupted"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let mut enriched_raw = raw.clone();
    if let Some(object) = enriched_raw.as_object_mut() {
        object
            .entry("tool_name".to_string())
            .or_insert_with(|| serde_json::json!(tool_name));
        object
            .entry("tool_use_id".to_string())
            .or_insert_with(|| serde_json::json!(tool_use_id));
        object
            .entry("arguments".to_string())
            .or_insert(arguments.clone());
        object
            .entry("success".to_string())
            .or_insert_with(|| serde_json::json!(!is_error && !interrupted));
        if let Some(context) = context.as_ref() {
            let duration_ms = raw
                .get("tool_use_result")
                .and_then(|value| {
                    value
                        .get("totalDurationMs")
                        .or_else(|| value.get("total_duration_ms"))
                        .or_else(|| value.get("durationMs"))
                        .or_else(|| value.get("duration_ms"))
                })
                .and_then(serde_json::Value::as_u64)
                .unwrap_or_else(|| now_ms().saturating_sub(context.started_at_ms));
            object
                .entry("durationMs".to_string())
                .or_insert_with(|| serde_json::json!(duration_ms));
        }
    }
    Some(ExternalCliProgressEvent {
        event_type: ExternalCliProgressEventType::ToolFinished,
        content: result,
        title: Some(tool_name),
        raw: enriched_raw,
    })
}

fn claude_code_message_content(raw: &serde_json::Value) -> Option<&serde_json::Value> {
    raw.get("message")
        .and_then(|message| message.get("content"))
        .or_else(|| raw.get("content"))
}

fn claude_code_tool_arguments_text(arguments: &serde_json::Value) -> String {
    if let Some(command) = arguments
        .get("command")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return command.to_string();
    }
    match arguments {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(text) => text.clone(),
        value => serde_json::to_string(value).unwrap_or_default(),
    }
}

fn claude_code_message_text(raw: &serde_json::Value) -> Option<String> {
    let content = claude_code_message_content(raw)?;
    if let Some(text) = content.as_str() {
        return Some(text.to_string());
    }
    let parts = content.as_array()?;
    let texts = parts
        .iter()
        .filter_map(|part| {
            part.get("text")
                .and_then(serde_json::Value::as_str)
                .or_else(|| part.as_str())
        })
        .map(str::to_string)
        .collect::<Vec<_>>();
    (!texts.is_empty()).then(|| texts.join("\n"))
}

fn value_text(raw: &serde_json::Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(value) = raw.get(*key) {
            if let Some(text) = value.as_str() {
                return Some(text.to_string());
            }
            if value.is_number() || value.is_boolean() {
                return Some(value.to_string());
            }
        }
    }
    None
}

fn value_text_path(raw: &serde_json::Value, path: &[&str]) -> Option<String> {
    let mut value = raw;
    for key in path {
        value = value.get(*key)?;
    }
    if let Some(text) = value.as_str() {
        return Some(text.to_string());
    }
    if value.is_number() || value.is_boolean() {
        return Some(value.to_string());
    }
    None
}

async fn final_response(
    last_message_path: &Path,
    stdout_text: &str,
    events: &[ExternalCliProgressEvent],
) -> Result<String, String> {
    let last_message = read_text_or_default(last_message_path).await?;
    let trimmed_last_message = last_message.trim();
    if !trimmed_last_message.is_empty() {
        return Ok(trimmed_last_message.to_string());
    }
    if let Some(event) = events.iter().rev().find(|event| {
        event.event_type == ExternalCliProgressEventType::AssistantFinal
            && !event.content.trim().is_empty()
    }) {
        return Ok(event.content.trim().to_string());
    }
    if let Some(event) = events.iter().rev().find(|event| {
        event.event_type == ExternalCliProgressEventType::RunFinished
            && !event.content.trim().is_empty()
    }) {
        return Ok(event.content.trim().to_string());
    }
    if let Some(event) = events.iter().rev().find(|event| {
        event.event_type == ExternalCliProgressEventType::RunFailed
            && !event.content.trim().is_empty()
    }) {
        return Ok(event.content.trim().to_string());
    }
    Ok(stdout_text.trim().to_string())
}

fn visible_terminal_response(
    status: ExternalCliRunStatus,
    response: String,
    stdout_text: &str,
    stderr_text: &str,
    events: &[ExternalCliProgressEvent],
) -> String {
    if status == ExternalCliRunStatus::Succeeded || !response.trim().is_empty() {
        return response;
    }
    if let Some(event) = events.iter().rev().find(|event| {
        event.event_type == ExternalCliProgressEventType::RunFailed
            && !event.content.trim().is_empty()
    }) {
        return event.content.trim().to_string();
    }
    let stderr = stderr_text.trim();
    if !stderr.is_empty() {
        return stderr.to_string();
    }
    let stdout = stdout_text.trim();
    if !stdout.is_empty() {
        return stdout.to_string();
    }
    match status {
        ExternalCliRunStatus::Failed => "External CLI run failed.".to_string(),
        ExternalCliRunStatus::Stopped => "External CLI run was stopped by request.".to_string(),
        ExternalCliRunStatus::TimedOut => "External CLI run timed out.".to_string(),
        ExternalCliRunStatus::Succeeded => response,
    }
}

async fn read_text_or_default(path: &Path) -> Result<String, String> {
    match tokio::fs::read_to_string(path).await {
        Ok(content) => Ok(content),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(format!("read {} failed: {error}", path.display())),
    }
}

async fn write_json_pretty<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| format!("serialize {} failed: {error}", path.display()))?;
    tokio::fs::write(path, bytes)
        .await
        .map_err(|error| format!("write {} failed: {error}", path.display()))
}

async fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, String> {
    let content = tokio::fs::read_to_string(path)
        .await
        .map_err(|error| format!("read {} failed: {error}", path.display()))?;
    serde_json::from_str(&content)
        .map_err(|error| format!("parse {} failed: {error}", path.display()))
}

async fn write_events_jsonl(
    path: &Path,
    events: &[ExternalCliProgressEvent],
) -> Result<(), String> {
    let mut content = String::new();
    for event in events {
        let line = serde_json::to_string(event)
            .map_err(|error| format!("serialize progress event failed: {error}"))?;
        content.push_str(&line);
        content.push('\n');
    }
    tokio::fs::write(path, content)
        .await
        .map_err(|error| format!("write {} failed: {error}", path.display()))
}

async fn read_events_jsonl(path: &Path) -> Result<Vec<ExternalCliProgressEvent>, String> {
    let content = read_text_or_default(path).await?;
    let mut events = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        events.push(
            serde_json::from_str(trimmed)
                .map_err(|error| format!("parse {} failed: {error}", path.display()))?,
        );
    }
    Ok(events)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn normalized_gateway_config(mut config: ExternalCliGatewayConfig) -> ExternalCliGatewayConfig {
    config.version = CONFIG_VERSION;
    config.default_runner_id = config.default_runner_id.trim().to_string();
    if config.default_runner_id.is_empty() {
        config.default_runner_id = default_runner_id();
    }
    if config.runners.is_empty() {
        config.runners = default_external_cli_runners();
    } else {
        config.runners = config
            .runners
            .into_iter()
            .filter_map(|(runner_id, settings)| {
                let runner_id = runner_id.trim().to_string();
                (!runner_id.is_empty()).then_some((runner_id, normalized_agent_settings(settings)))
            })
            .collect();
    }
    migrate_legacy_traex_runner_id(&mut config);
    migrate_legacy_claude_code_runner_id(&mut config);
    ensure_default_external_cli_runners(&mut config.runners);
    for settings in config.runners.values_mut() {
        settings.inject_bifrost_tools = false;
    }
    if !config.runners.contains_key(&config.default_runner_id) {
        let canonical_default_runner_id =
            canonical_external_cli_runner_id(&config, &config.default_runner_id);
        if config.runners.contains_key(&canonical_default_runner_id) {
            config.default_runner_id = canonical_default_runner_id;
        } else {
            config.runners.insert(
                config.default_runner_id.clone(),
                missing_runner_settings(&config.default_runner_id),
            );
        }
    }
    config.channels = config
        .channels
        .into_iter()
        .filter_map(|(provider_id, channel)| {
            let channel = normalized_channel_settings(channel);
            (!is_empty_channel_settings(&channel)).then_some((provider_id, channel))
        })
        .collect();
    config
}

fn default_external_cli_runners() -> BTreeMap<String, ExternalCliAgentSettings> {
    let mut runners = BTreeMap::new();
    ensure_default_external_cli_runners(&mut runners);
    runners
}

fn ensure_default_external_cli_runners(runners: &mut BTreeMap<String, ExternalCliAgentSettings>) {
    runners
        .entry(DEFAULT_CODEX_RUNNER_ID.to_string())
        .or_insert_with(|| default_runner_settings(DEFAULT_ADAPTER));
    runners
        .entry(DEFAULT_TRAEX_RUNNER_ID.to_string())
        .or_insert_with(|| default_runner_settings(TRAEX_ADAPTER));
    runners
        .entry(DEFAULT_CLAUDE_CODE_RUNNER_ID.to_string())
        .or_insert_with(|| default_runner_settings(CLAUDE_CODE_ADAPTER));
}

fn migrate_legacy_claude_code_runner_id(config: &mut ExternalCliGatewayConfig) {
    let legacy_runner_id = config
        .runners
        .keys()
        .find(|runner_id| {
            runner_id.eq_ignore_ascii_case(LEGACY_CLAUDE_CODE_RUNNER_ID)
                || runner_id.eq_ignore_ascii_case("claude-code")
                || runner_id.eq_ignore_ascii_case("claude_code")
                || runner_id.eq_ignore_ascii_case("claude")
        })
        .cloned();
    let Some(legacy_runner_id) = legacy_runner_id else {
        return;
    };
    let Some(legacy_settings) = config.runners.remove(&legacy_runner_id) else {
        return;
    };
    config
        .runners
        .entry(DEFAULT_CLAUDE_CODE_RUNNER_ID.to_string())
        .or_insert(legacy_settings);
    if config
        .default_runner_id
        .eq_ignore_ascii_case(&legacy_runner_id)
    {
        config.default_runner_id = DEFAULT_CLAUDE_CODE_RUNNER_ID.to_string();
    }
    for channel in config.channels.values_mut() {
        if channel
            .runner_id
            .as_deref()
            .is_some_and(|runner_id| runner_id.eq_ignore_ascii_case(&legacy_runner_id))
        {
            channel.runner_id = Some(DEFAULT_CLAUDE_CODE_RUNNER_ID.to_string());
        }
    }
}

fn migrate_legacy_traex_runner_id(config: &mut ExternalCliGatewayConfig) {
    let legacy_runner_id = config
        .runners
        .keys()
        .find(|runner_id| runner_id.eq_ignore_ascii_case(LEGACY_TRAEX_RUNNER_ALIAS))
        .cloned();
    let Some(legacy_runner_id) = legacy_runner_id else {
        return;
    };
    let Some(legacy_settings) = config.runners.remove(&legacy_runner_id) else {
        return;
    };
    config
        .runners
        .entry(DEFAULT_TRAEX_RUNNER_ID.to_string())
        .or_insert(legacy_settings);
    if config
        .default_runner_id
        .eq_ignore_ascii_case(LEGACY_TRAEX_RUNNER_ALIAS)
    {
        config.default_runner_id = DEFAULT_TRAEX_RUNNER_ID.to_string();
    }
    for channel in config.channels.values_mut() {
        if channel
            .runner_id
            .as_deref()
            .is_some_and(|runner_id| runner_id.eq_ignore_ascii_case(LEGACY_TRAEX_RUNNER_ALIAS))
        {
            channel.runner_id = Some(DEFAULT_TRAEX_RUNNER_ID.to_string());
        }
    }
}

fn default_runner_settings(adapter: &str) -> ExternalCliAgentSettings {
    ExternalCliAgentSettings {
        enabled: true,
        adapter: adapter.to_string(),
        ..ExternalCliAgentSettings::default()
    }
}

pub fn canonical_external_cli_runner_id(
    config: &ExternalCliGatewayConfig,
    runner_id: &str,
) -> String {
    let runner_id = runner_id.trim();
    if runner_id.eq_ignore_ascii_case(LEGACY_TRAEX_RUNNER_ALIAS)
        && config.runners.contains_key(DEFAULT_TRAEX_RUNNER_ID)
    {
        return DEFAULT_TRAEX_RUNNER_ID.to_string();
    }
    if config.runners.contains_key(runner_id) {
        return runner_id.to_string();
    }
    match runner_id.to_ascii_lowercase().as_str() {
        "codex" if config.runners.contains_key(DEFAULT_CODEX_RUNNER_ID) => {
            DEFAULT_CODEX_RUNNER_ID.to_string()
        }
        "traex" | "trae" if config.runners.contains_key(DEFAULT_TRAEX_RUNNER_ID) => {
            DEFAULT_TRAEX_RUNNER_ID.to_string()
        }
        "claude_code" | "claude-code" | "claude" | "claude code"
            if config.runners.contains_key(DEFAULT_CLAUDE_CODE_RUNNER_ID) =>
        {
            DEFAULT_CLAUDE_CODE_RUNNER_ID.to_string()
        }
        _ => runner_id.to_string(),
    }
}

fn missing_runner_settings(runner_id: &str) -> ExternalCliAgentSettings {
    ExternalCliAgentSettings {
        adapter: if validate_supported_adapter(runner_id).is_err() {
            runner_id.to_string()
        } else {
            format!("missing_runner:{runner_id}")
        },
        enabled: false,
        ..Default::default()
    }
}

fn normalized_agent_settings(mut settings: ExternalCliAgentSettings) -> ExternalCliAgentSettings {
    if settings.adapter.trim().is_empty() {
        settings.adapter = DEFAULT_ADAPTER.to_string();
    } else {
        settings.adapter = settings.adapter.trim().to_string();
    }
    settings.instructions = settings
        .instructions
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);
    settings.skill_paths = normalize_string_list(settings.skill_paths);
    settings
}

fn normalized_channel_settings(
    mut settings: ExternalCliChannelSettings,
) -> ExternalCliChannelSettings {
    settings.runner_id = settings
        .runner_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);
    settings
}

fn is_empty_channel_settings(settings: &ExternalCliChannelSettings) -> bool {
    settings.enabled.is_none() && settings.runner_id.is_none() && settings.delivery_mode.is_none()
}

fn normalize_string_list(values: Vec<String>) -> Vec<String> {
    values
        .into_iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect()
}

fn load_config_from_disk(path: &Path) -> Option<ExternalCliGatewayConfig> {
    let content = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<ExternalCliGatewayConfig>(&content).ok()
}

fn save_config_to_disk(path: &Path, config: &ExternalCliGatewayConfig) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("mkdir {} failed: {error}", parent.display()))?;
    }
    let content = serde_json::to_string_pretty(config)
        .map_err(|error| format!("serialize external cli config failed: {error}"))?;
    std::fs::write(path, content)
        .map_err(|error| format!("write {} failed: {error}", path.display()))
}

fn default_runtime() -> String {
    DEFAULT_RUNTIME.to_string()
}

fn default_adapter() -> String {
    DEFAULT_ADAPTER.to_string()
}

fn default_operation() -> String {
    "ask".to_string()
}

fn default_runner_id() -> String {
    DEFAULT_CODEX_RUNNER_ID.to_string()
}

#[cfg(test)]
mod tests;
