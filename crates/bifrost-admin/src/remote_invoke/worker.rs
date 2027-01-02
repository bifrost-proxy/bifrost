#[cfg(test)]
use std::collections::VecDeque;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use bifrost_core::{BifrostError, Result};
use bifrost_storage::{
    ensure_default_ssh_key_shell_policy, RemoteShellStore, DEFAULT_SSH_KEY_SHELL_POLICY_ID,
};
use bifrost_sync::SyncManagerHandle;
use chrono::{DateTime, Utc};
use parking_lot::{Mutex, RwLock};
use rand::RngExt;
use ring::agreement::{agree_ephemeral, EphemeralPrivateKey, UnparsedPublicKey, X25519};
use ring::digest::{digest, SHA256};
use ring::rand::SystemRandom;
use serde_json::{json, Value};
use tokio::sync::Notify;
use tracing::{debug, error, info, warn};

use super::call_history_store::{
    now_millis, sanitize_call_for_history, CallHistoryPage, CallHistoryStore,
};
use super::executor::RemoteInvokeExecutor;
use super::file_policy_store::{
    ensure_ssh_fingerprint_grant_full_ops as file_policy_ensure_ssh_grant_full_ops,
    full_file_ops as file_policy_full_ops, full_trust_file_roots,
    has_ssh_fingerprint_grant as file_policy_has_ssh_grant,
    rekey_ssh_fingerprint_grant as file_policy_rekey_ssh_grant,
    remove_grant_id_grant as file_policy_remove_grant_id_grant,
    upsert_ssh_fingerprint_grant as file_policy_upsert_ssh_grant,
};
use super::grant_crypto_store::{GrantCryptoStore, StoredGrantCryptoMaterial};
use super::grant_info_store::GrantInfoStore;
use super::grant_policy_store::{GrantPolicyStore, StoredGrantPolicy};
use super::identity::Identity;
use super::relay_client::RelayClient;
use super::session_ring;
use super::ssh_keys::{SshKeyMaterial, SshKeyRecord, SshKeyStore};
use super::stream_emit;
use super::types::{
    build_call_frame_aad_v3, build_registration_signature_payload,
    build_target_ephemeral_signature_payload, decrypt_call_payload_v3,
    decrypt_open_call_command_v3, derive_call_subkey_v3, encode_target_ephemeral_sig,
    encrypt_call_payload_v3, grant_mode_ttl_ms, pair_code_binding_context,
    scope_allows_command_with_automation, ssh_device_binding_context,
    verify_caller_ephemeral_sig_v2, verify_caller_ephemeral_sig_v2_with_max_age,
    verify_ssh_e2e_proof, AuthMethod, AutomationScope, CallInfo, CallStatus, CallSubkeyPurpose,
    CallerInfo, ClientCallExitRequest, ClientCallFrameRequest, ClientCallStreamFrameRequest,
    ClientHeartbeatRequest, ClientRegistrationChallengeRequest, ClientRegistrationRequest,
    CommandKind, CommandSummary, DiscoverySession, EncryptedEnvelope, EncryptedPayload,
    FileAccessScope, FrameDeliveryMode, FrameDirection, GrantDecision, GrantDecisionRequest,
    GrantInfo, GrantMode, GrantScope, GrantStatus, PairingRequest, PublishPairCodeRequest,
    RemoteCommand, RemoteInvokeConfig, SshConnectEvent, SshConnectResultRequest,
    SshConnectResultStatus, StreamFrame, UpdateGrantRequest, WorkerState, EPHEMERAL_SIG_MAX_AGE_MS,
};
use crate::state::SharedAdminState;

use super::audit_log::{worker_failed, worker_opened, worker_policy_denied, worker_undecodable};

const HEARTBEAT_INTERVAL_SECS: u64 = 25;
const SSE_IDLE_TIMEOUT_MULTIPLIER: u64 = 3;
const INITIAL_RECONNECT_DELAY_MS: u64 = 1000;
const MAX_CONCURRENT_FRAME_UPLOADS: usize = 4;

struct FrameEmitContext<'a> {
    relay_client: &'a RelayClient,
    grant_crypto: &'a GrantCryptoMaterial,
    call_id: &'a str,
    call_nonce: &'a str,
    instance_id: &'a str,
}

fn frame_upload_concurrency(mode: FrameDeliveryMode) -> usize {
    match mode {
        FrameDeliveryMode::FrameOnly => MAX_CONCURRENT_FRAME_UPLOADS,
        FrameDeliveryMode::StreamOnly | FrameDeliveryMode::Dual => 1,
    }
}

fn map_frame_upload_join(
    joined: std::result::Result<Result<()>, tokio::task::JoinError>,
) -> Result<()> {
    match joined {
        Ok(res) => res,
        Err(join_err) if join_err.is_cancelled() => Ok(()),
        Err(join_err) => Err(BifrostError::Network(format!(
            "frame upload task failed: {join_err}"
        ))),
    }
}

async fn drain_completed_frame_uploads(
    upload_tasks: &tokio::sync::Mutex<tokio::task::JoinSet<Result<()>>>,
) -> Result<()> {
    let mut tasks = upload_tasks.lock().await;
    while let Some(joined) = tasks.try_join_next() {
        if let Err(err) = map_frame_upload_join(joined) {
            tasks.abort_all();
            return Err(err);
        }
    }
    Ok(())
}

async fn finish_frame_uploads(
    upload_tasks: &tokio::sync::Mutex<tokio::task::JoinSet<Result<()>>>,
) -> Result<()> {
    let mut tasks = upload_tasks.lock().await;
    let mut first_err: Option<BifrostError> = None;
    while let Some(joined) = tasks.join_next().await {
        if let Err(err) = map_frame_upload_join(joined) {
            if first_err.is_none() {
                first_err = Some(err);
                tasks.abort_all();
            }
        }
    }
    match first_err {
        Some(err) => Err(err),
        None => Ok(()),
    }
}
const MAX_RECONNECT_DELAY_MS: u64 = 60000;
const PAIR_CODE_DIGITS: u32 = 6;
const PAIR_CODE_REFRESH_CHECK_SECS: u64 = 5;
const GRANT_CLEANUP_INTERVAL_SECS: u64 = 60;
const STALE_GRANT_RETENTION_MS: u64 = 2 * 24 * 60 * 60 * 1000;
const RECENT_SSH_GRANT_RECONCILE_GRACE_MS: u64 = 2 * 60 * 1000;
const PENDING_PAIRING_POLL_SECS: u64 = 5;
const ACTIVE_CALL_RECONCILE_INTERVAL_MS: u64 = 1000;
const EARLY_CALL_FRAME_TTL_MS: u64 = 10_000;
const EARLY_CALL_FRAME_REJECTION_TTL_MS: u64 = 30_000;
const MAX_EARLY_CALL_FRAME_CALLS: usize = 128;
const MAX_EARLY_CALL_FRAMES_PER_CALL: usize = 64;
const MAX_EARLY_CALL_FRAME_BYTES_PER_CALL: usize = 256 * 1024;
const MAX_EARLY_CALL_FRAME_BYTES_GLOBAL: usize = 8 * 1024 * 1024;
const OPEN_CALL_REPLAY_TTL_MS: u64 = 10 * 60 * 1000;
const OPEN_CALL_REPLAY_MAX_ENTRIES: usize = 16_384;
const SSH_PROOF_REPLAY_TTL_MS: u64 = 120_000;
const SSH_PROOF_REPLAY_MAX_ENTRIES: usize = 4_096;
const RECENT_PAIR_CODE_MAX_ENTRIES: usize = 8;

fn normalize_registration_session_token(token: Option<String>) -> Option<String> {
    token
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

// A read-only grant is not authorization to proxy arbitrary HTTP requests
// or export captured bodies/headers. No ambient loopback privilege here.
fn query_scope_allows(command: &RemoteCommand, grant: GrantScope, files: FileAccessScope) -> bool {
    use bifrost_command::operation::{query_operation, Operation};
    if command.kind != CommandKind::QueryReadonly {
        return true;
    }
    if let Some(query) = &command.query {
        // Preserve explicit host execution + file read grants for data access.
        // A basic pairing alone never grants content export.
        return match query_operation(query) {
            Operation::TrafficList | Operation::TrafficGet | Operation::Search => true,
            Operation::TrafficContent => {
                matches!(
                    grant,
                    GrantScope::RemoteShellExec | GrantScope::RemoteShellInteractive
                ) && matches!(files, FileAccessScope::Read | FileAccessScope::ReadWrite)
            }
            _ => false,
        };
    }
    command.command == "status"
}

fn log_call_open_execution(call_id: &str, grant_id: &str, command: &RemoteCommand) {
    worker_opened(
        call_id,
        command.kind,
        grant_id,
        command.args_json.as_deref().map_or(0, str::len),
        command.query.is_some(),
    );
}

#[cfg(test)]
#[path = "worker/logging_tests.rs"]
mod logging_tests;

struct TimestampedPairing {
    request: PairingRequest,
    received_at: u64,
    // Context-bound Ed25519 signature over caller_ephemeral_pub (v2 format).
    caller_ephemeral_sig: Option<String>,
    // Snapshot of the active pair_code at receipt time for signature binding.
    pair_code_snapshot: Option<String>,
}

/// Bounded TTL replay cache used to reject duplicate `call_id`, `open_call`
/// nonces, and SSH end-to-end connect proofs.
struct BoundedReplayCache {
    entries: HashMap<String, u64>,
    ttl_ms: u64,
    max_entries: usize,
}

impl BoundedReplayCache {
    fn new(ttl_ms: u64, max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            ttl_ms,
            max_entries,
        }
    }

    fn prune_expired(&mut self, now_ms: u64) {
        let ttl = self.ttl_ms;
        self.entries
            .retain(|_, seen_at| now_ms.saturating_sub(*seen_at) <= ttl);
    }

    fn contains_fresh(&mut self, key: &str, now_ms: u64) -> bool {
        self.prune_expired(now_ms);
        self.entries.contains_key(key)
    }

    fn record_all(&mut self, keys: &[String], now_ms: u64) -> Result<()> {
        self.prune_expired(now_ms);
        for key in keys {
            if self.entries.contains_key(key) {
                return Err(BifrostError::Config(
                    "replay detected: duplicate authenticated token/nonce".to_string(),
                ));
            }
        }
        if self.entries.len().saturating_add(keys.len()) > self.max_entries {
            return Err(BifrostError::Config(
                "replay cache saturated with unexpired entries; refusing request fail-closed"
                    .to_string(),
            ));
        }
        for key in keys {
            self.entries.insert(key.clone(), now_ms);
        }
        Ok(())
    }
}

/// Ordered per-call inbound (caller->client) stdin buffer.
/// Rejects seq == 0, duplicates, regressions, and frames beyond the bounded
/// reorder window, and only releases bytes in strict contiguous seq order
/// (1, 2, 3, ...) so a malicious relay cannot reorder or duplicate stdin.
struct InboundSeqBuffer {
    next_expected_seq: u64,
    pending: BTreeMap<u64, Vec<u8>>,
}

impl Default for InboundSeqBuffer {
    fn default() -> Self {
        Self {
            next_expected_seq: 1,
            pending: BTreeMap::new(),
        }
    }
}

impl InboundSeqBuffer {
    const MAX_REORDER_WINDOW: u64 = 64;

    fn push(&mut self, seq: u64, bytes: Vec<u8>) -> Result<Vec<Vec<u8>>> {
        if seq == 0 || seq < self.next_expected_seq {
            return Err(BifrostError::Config(format!(
                "rejecting replayed or invalid inbound stdin seq {seq} (expected >= {})",
                self.next_expected_seq
            )));
        }
        if seq
            >= self
                .next_expected_seq
                .saturating_add(Self::MAX_REORDER_WINDOW)
        {
            return Err(BifrostError::Config(format!(
                "rejecting out-of-window inbound stdin seq {seq} (expected < {})",
                self.next_expected_seq
                    .saturating_add(Self::MAX_REORDER_WINDOW)
            )));
        }
        if self.pending.contains_key(&seq) {
            return Err(BifrostError::Config(format!(
                "rejecting duplicate buffered inbound stdin seq {seq}"
            )));
        }
        self.pending.insert(seq, bytes);
        let mut ready = Vec::new();
        while let Some(chunk) = self.pending.remove(&self.next_expected_seq) {
            ready.push(chunk);
            self.next_expected_seq = self.next_expected_seq.saturating_add(1);
        }
        Ok(ready)
    }
}

struct ActiveCallControl {
    grant_id: String,
    caller_call_nonce: String,
    started_at: u64,
    cancelled: AtomicBool,
    call_info: Mutex<Option<CallInfo>>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    stdin_tx: Mutex<Option<tokio::sync::mpsc::Sender<Vec<u8>>>>,
    // Ordered anti-replay + contiguous delivery buffer for caller->client stdin frames.
    inbound_seq: Mutex<InboundSeqBuffer>,
}

struct PendingCallFrame {
    envelope: EncryptedEnvelope,
    received_at: u64,
}

#[derive(Default)]
struct PendingCallFrames {
    frames: Vec<PendingCallFrame>,
    buffered_bytes: usize,
    rejected_reason: Option<String>,
    last_updated_at: u64,
}

impl ActiveCallControl {
    fn new(grant_id: String, caller_call_nonce: String, started_at: u64) -> Self {
        Self {
            grant_id,
            caller_call_nonce,
            started_at,
            cancelled: AtomicBool::new(false),
            call_info: Mutex::new(None),
            task: Mutex::new(None),
            stdin_tx: Mutex::new(None),
            inbound_seq: Mutex::new(InboundSeqBuffer::default()),
        }
    }

    fn mark_cancelled(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    fn set_call_info(&self, call: CallInfo) {
        *self.call_info.lock() = Some(call);
    }

    fn update_call_result(&self, result: CallResult) -> Option<CallInfo> {
        let mut call = self.call_info.lock();
        let call = call.as_mut()?;
        if !should_apply_call_result(call.status, result.status) {
            return None;
        }
        call.status = result.status;
        call.exit_code = Some(result.exit_code);
        call.duration_ms = Some(result.duration_ms);
        call.ended_at = Some(now_millis());
        call.bytes_out = result.bytes_out;
        call.stdout_digest = result.stdout_digest;
        call.stderr_digest = result.stderr_digest;
        Some(call.clone())
    }

    fn mark_call_cancelled(&self, duration_ms: u64) -> Option<CallInfo> {
        let mut call = self.call_info.lock();
        let call = call.as_mut()?;
        call.status = CallStatus::Cancelled;
        call.exit_code = Some(130);
        call.duration_ms = Some(duration_ms);
        call.ended_at = Some(now_millis());
        Some(call.clone())
    }

    fn abort_task(&self) {
        if let Some(handle) = self.task.lock().take() {
            handle.abort();
        }
    }

    fn set_stdin_sender(&self, tx: tokio::sync::mpsc::Sender<Vec<u8>>) {
        *self.stdin_tx.lock() = Some(tx);
    }

    fn prepare_stdin_channel(&self) -> tokio::sync::mpsc::Receiver<Vec<u8>> {
        let (stdin_tx, stdin_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
        self.set_stdin_sender(stdin_tx);
        stdin_rx
    }

    /// Accepts an authenticated inbound stdin frame and returns any contiguous
    /// chunks ready for ordered delivery to the child process.
    fn push_inbound_stdin(&self, seq: u64, bytes: Vec<u8>) -> Result<Vec<Vec<u8>>> {
        self.inbound_seq.lock().push(seq, bytes)
    }

    async fn send_stdin(&self, bytes: Vec<u8>) -> Result<()> {
        let tx = self.stdin_tx.lock().clone();
        let Some(tx) = tx else {
            return Err(BifrostError::Config(
                "remote call is not accepting stdin".to_string(),
            ));
        };
        tx.send(bytes)
            .await
            .map_err(|_| BifrostError::Config("remote call stdin channel is closed".to_string()))
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    digest(&SHA256, bytes)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn caller_pubkey_fingerprint_from_b64(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let der = base64::engine::general_purpose::STANDARD
        .decode(trimmed.as_bytes())
        .ok()?;
    Some(sha256_hex(&der))
}

#[derive(Clone)]
struct GrantCryptoMaterial {
    shared_secret: Vec<u8>,
    caller_ephemeral_pub: String,
    client_ephemeral_pub: String,
    // Activated channel binding fingerprints mixed into HKDF v3 on both peers.
    caller_long_term_fp: String,
    // For SSH grants: ssh_key_fingerprint (known offline by both peers).
    // For PairCode grants: empty string (until all relays propagate target pubkey).
    peer_binding_fp: String,
}

#[derive(Debug, Clone)]
struct ShellGrantProvision {
    grant_scope: GrantScope,
    file_access: FileAccessScope,
    policy_binding: Option<Value>,
    shell_policy_set_version_snapshot: Option<u64>,
    interactive_allowed: Option<bool>,
    stdin_allowed: Option<bool>,
}

#[derive(Debug, serde::Deserialize)]
struct CallerInputFramePayload {
    #[serde(default)]
    data_b64: String,
    #[serde(default)]
    data: Option<String>,
}

/// User-supplied override for the file-access grant auto-seeded when an SSH
/// key is created. `None` + defaults means: full-computer roots and all file
/// ops. UI / HTTP API can narrow this.
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub struct SshKeySeedPolicy {
    /// Absolute paths. Empty -> resolver falls back to full-computer roots.
    pub roots: Vec<std::path::PathBuf>,
    /// Explicit ops. Empty -> resolver falls back to [`file_policy_full_ops`].
    pub ops: Vec<bifrost_core::file_access::FileOp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_overwrite: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_recursive_delete: Option<bool>,
}

impl SshKeySeedPolicy {
    /// `roots` if non-empty, else platform full-computer roots.
    pub fn resolved_roots(&self) -> Vec<std::path::PathBuf> {
        if !self.roots.is_empty() {
            return self.roots.clone();
        }
        full_trust_file_roots()
    }
}

pub struct RemoteInvokeWorker {
    config: RemoteInvokeConfig,
    identity: Identity,
    sync_manager: Option<SyncManagerHandle>,
    relay_client: Arc<RelayClient>,
    executor: Arc<RemoteInvokeExecutor>,
    state: Arc<RwLock<WorkerState>>,
    pending_pairings: Arc<RwLock<HashMap<String, TimestampedPairing>>>,
    active_calls: Arc<RwLock<HashMap<String, Arc<ActiveCallControl>>>>,
    early_call_frames: Arc<RwLock<HashMap<String, PendingCallFrames>>>,
    early_call_frame_saturated_until: Arc<AtomicU64>,
    call_history_store: Arc<CallHistoryStore>,
    local_grants: Arc<RwLock<HashMap<String, GrantInfo>>>,
    grant_crypto: Arc<RwLock<HashMap<String, GrantCryptoMaterial>>>,
    grant_crypto_store: Arc<GrantCryptoStore>,
    grant_policy_store: Arc<GrantPolicyStore>,
    grant_info_store: Arc<GrantInfoStore>,
    grant_policy: Arc<RwLock<HashMap<String, StoredGrantPolicy>>>,
    discovery_session: Arc<RwLock<Option<DiscoverySession>>>,
    recent_pair_codes: Arc<RwLock<Vec<(String, u64)>>>,
    seen_open_calls: Arc<Mutex<BoundedReplayCache>>,
    seen_ssh_proofs: Arc<Mutex<BoundedReplayCache>>,
    ssh_key_store: Arc<SshKeyStore>,
    shutdown: Arc<AtomicBool>,
    current_stream_id: Arc<RwLock<Option<String>>>,
    reconnect_notify: Arc<Notify>,
}

impl RemoteInvokeWorker {
    pub fn new(
        config: RemoteInvokeConfig,
        identity: Identity,
        sync_manager: Option<SyncManagerHandle>,
        state: SharedAdminState,
        admin_host: &str,
        admin_port: u16,
    ) -> Arc<Self> {
        let relay_client = Arc::new(RelayClient::new(
            &config.relay_url,
            &identity.instance_id,
            &identity.device_name,
            &identity.platform,
        ));
        let executor = if std::env::var("BIFROST_REMOTE_INVOKE_WORKER")
            .ok()
            .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        {
            Arc::new(RemoteInvokeExecutor::new(admin_host, admin_port))
        } else {
            Arc::new(RemoteInvokeExecutor::new_with_state(
                admin_host, admin_port, state,
            ))
        };
        let data_dir = bifrost_storage::data_dir();
        let ssh_key_store = Arc::new(SshKeyStore::new(&data_dir));
        let grant_crypto_store = Arc::new(GrantCryptoStore::new(&data_dir));
        let grant_policy_store = Arc::new(GrantPolicyStore::new(&data_dir));
        let grant_info_store = Arc::new(GrantInfoStore::new(&data_dir));
        let call_history_store = Arc::new(CallHistoryStore::new(&data_dir));
        let restored_grant_crypto =
            match grant_crypto_store.load_for_relay(&relay_client.base_url()) {
                Ok(restored) => restored
                    .into_iter()
                    .map(|(grant_id, material)| {
                        (
                            grant_id,
                            GrantCryptoMaterial {
                                shared_secret: material.shared_secret,
                                caller_ephemeral_pub: material.caller_ephemeral_pub,
                                client_ephemeral_pub: material.client_ephemeral_pub,
                                caller_long_term_fp: material.caller_long_term_fp,
                                peer_binding_fp: material.peer_binding_fp,
                            },
                        )
                    })
                    .collect(),
                Err(error) => {
                    warn!(error = %error, "load persisted grant crypto failed");
                    HashMap::new()
                }
            };
        let restored_grant_policy =
            match grant_policy_store.load_for_relay(&relay_client.base_url()) {
                Ok(restored) => restored,
                Err(error) => {
                    warn!(error = %error, "load persisted grant policy failed");
                    HashMap::new()
                }
            };
        let restored_grant_info = match grant_info_store.load_for_relay(&relay_client.base_url()) {
            Ok(mut restored) => {
                // Remove grants whose crypto material is missing (e.g. crypto files were deleted).
                // These orphaned grants cannot decrypt any incoming commands and will be revoked
                // on the relay during the next SSE reconciliation.
                let before = restored.len();
                restored.retain(|grant_id, _| restored_grant_crypto.contains_key(grant_id));
                let removed = before - restored.len();
                if removed > 0 {
                    warn!(
                        removed = removed,
                        remaining = restored.len(),
                        "removed orphaned grants with missing crypto material on startup"
                    );
                    if let Err(error) = grant_info_store.retain_only(
                        &relay_client.base_url(),
                        &restored.keys().cloned().collect(),
                    ) {
                        warn!(error = %error, "failed to persist orphaned grant cleanup");
                    }
                }
                if !restored.is_empty() {
                    info!(
                        count = restored.len(),
                        "restored persisted grant info from disk"
                    );
                }
                restored
            }
            Err(error) => {
                warn!(error = %error, "load persisted grant info failed");
                HashMap::new()
            }
        };
        Arc::new(Self {
            config,
            identity,
            sync_manager,
            relay_client,
            executor,
            state: Arc::new(RwLock::new(WorkerState::Disconnected)),
            pending_pairings: Arc::new(RwLock::new(HashMap::new())),
            active_calls: Arc::new(RwLock::new(HashMap::new())),
            early_call_frames: Arc::new(RwLock::new(HashMap::new())),
            early_call_frame_saturated_until: Arc::new(AtomicU64::new(0)),
            call_history_store,
            local_grants: Arc::new(RwLock::new(restored_grant_info)),
            grant_crypto: Arc::new(RwLock::new(restored_grant_crypto)),
            grant_crypto_store,
            grant_policy_store,
            grant_info_store,
            grant_policy: Arc::new(RwLock::new(restored_grant_policy)),
            discovery_session: Arc::new(RwLock::new(None)),
            recent_pair_codes: Arc::new(RwLock::new(Vec::new())),
            seen_open_calls: Arc::new(Mutex::new(BoundedReplayCache::new(
                OPEN_CALL_REPLAY_TTL_MS,
                OPEN_CALL_REPLAY_MAX_ENTRIES,
            ))),
            seen_ssh_proofs: Arc::new(Mutex::new(BoundedReplayCache::new(
                SSH_PROOF_REPLAY_TTL_MS,
                SSH_PROOF_REPLAY_MAX_ENTRIES,
            ))),
            ssh_key_store,
            shutdown: Arc::new(AtomicBool::new(false)),
            current_stream_id: Arc::new(RwLock::new(None)),
            reconnect_notify: Arc::new(Notify::new()),
        })
    }

    pub fn start(self: &Arc<Self>) {
        let worker = Arc::clone(self);
        tokio::spawn(async move {
            worker.run_loop().await;
        });
        info!("remote invoke worker started");
    }

    pub fn stop(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        for active_call in self.active_calls.read().values() {
            active_call.mark_cancelled();
            active_call.abort_task();
        }
        info!("remote invoke worker stop requested");
    }

    pub fn state(&self) -> WorkerState {
        *self.state.read()
    }

    pub fn discovery_session(&self) -> Option<DiscoverySession> {
        self.discovery_session.read().clone()
    }

    pub fn pending_pairings(&self) -> Vec<PairingRequest> {
        self.cleanup_expired_pairings();
        self.pending_pairings
            .read()
            .values()
            .map(|tp| tp.request.clone())
            .collect()
    }

    pub fn active_call_ids(&self) -> Vec<String> {
        self.active_calls.read().keys().cloned().collect()
    }

    #[cfg(test)]
    pub fn list_calls(&self) -> Vec<CallInfo> {
        self.list_calls_page(self.config.max_records as usize, None)
            .calls
    }

    pub(crate) fn list_calls_page(&self, limit: usize, before: Option<u64>) -> CallHistoryPage {
        match self.call_history_store.load_page_for_client(
            &self.relay_client.base_url(),
            &self.identity.instance_id,
            self.config.max_records as usize,
            self.config.retention_days,
            limit,
            before,
        ) {
            Ok(page) => page,
            Err(error) => {
                warn!(error = %error, "load remote invoke call history page failed");
                CallHistoryPage {
                    calls: Vec::new(),
                    next_cursor: None,
                }
            }
        }
    }

    pub fn get_call(&self, call_id: &str) -> Option<CallInfo> {
        match self.call_history_store.load_call_for_client(
            &self.relay_client.base_url(),
            &self.identity.instance_id,
            call_id,
            self.config.max_records as usize,
            self.config.retention_days,
        ) {
            Ok(call) => call,
            Err(error) => {
                warn!(error = %error, call_id = %call_id, "load remote invoke call history detail failed");
                None
            }
        }
    }

    pub fn clear_calls(&self) -> usize {
        match self
            .call_history_store
            .clear_for_client(&self.relay_client.base_url(), &self.identity.instance_id)
        {
            Ok(removed) => removed,
            Err(error) => {
                warn!(error = %error, "clear persisted remote invoke call history failed");
                0
            }
        }
    }

    pub fn relay_client(&self) -> &Arc<RelayClient> {
        &self.relay_client
    }

    pub fn executor(&self) -> &Arc<RemoteInvokeExecutor> {
        &self.executor
    }

    pub fn update_relay_url(&self, new_url: &str) {
        let old_url = self.relay_client.base_url();
        let new_normalized = new_url.trim_end_matches('/');
        if old_url == new_normalized {
            debug!(url = %new_normalized, "relay_url unchanged, skip reconnect");
            return;
        }
        info!(
            old_url = %old_url,
            new_url = %new_normalized,
            "relay_url changed, triggering reconnect"
        );
        self.relay_client.update_base_url(new_url);
        *self.discovery_session.write() = None;
        self.pending_pairings.write().clear();
        self.local_grants.write().clear();
        let restored_grant_crypto = match self.grant_crypto_store.load_for_relay(new_normalized) {
            Ok(restored) => restored
                .into_iter()
                .map(|(grant_id, material)| {
                    (
                        grant_id,
                        GrantCryptoMaterial {
                            shared_secret: material.shared_secret,
                            caller_ephemeral_pub: material.caller_ephemeral_pub,
                            client_ephemeral_pub: material.client_ephemeral_pub,
                            caller_long_term_fp: material.caller_long_term_fp,
                            peer_binding_fp: material.peer_binding_fp,
                        },
                    )
                })
                .collect(),
            Err(error) => {
                warn!(error = %error, relay_url = %new_normalized, "reload persisted grant crypto after relay switch failed");
                HashMap::new()
            }
        };
        *self.grant_crypto.write() = restored_grant_crypto.clone();
        let restored_grant_policy = match self.grant_policy_store.load_for_relay(new_normalized) {
            Ok(restored) => restored,
            Err(error) => {
                warn!(error = %error, relay_url = %new_normalized, "reload persisted grant policy after relay switch failed");
                HashMap::new()
            }
        };
        *self.grant_policy.write() = restored_grant_policy;
        let restored_grant_info = match self.grant_info_store.load_for_relay(new_normalized) {
            Ok(mut restored) => {
                let before = restored.len();
                restored.retain(|grant_id, _| restored_grant_crypto.contains_key(grant_id));
                let removed = before - restored.len();
                if removed > 0 {
                    warn!(
                        removed = removed,
                        remaining = restored.len(),
                        "removed orphaned grants with missing crypto material on relay switch"
                    );
                    if let Err(error) = self
                        .grant_info_store
                        .retain_only(new_normalized, &restored.keys().cloned().collect())
                    {
                        warn!(error = %error, "failed to persist orphaned grant cleanup on relay switch");
                    }
                }
                restored
            }
            Err(error) => {
                warn!(error = %error, relay_url = %new_normalized, "reload persisted grant info after relay switch failed");
                HashMap::new()
            }
        };
        *self.local_grants.write() = restored_grant_info;
        self.reconnect_notify.notify_waiters();
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    pub fn get_active_ssh_key(&self) -> Result<Option<SshKeyRecord>> {
        Ok(self.ssh_key_store.get_active_key()?.map(|key| key.record))
    }

    pub fn ensure_active_ssh_file_access_policy(&self) -> Result<Option<SshKeyRecord>> {
        let Some(record) = self.get_active_ssh_key()? else {
            return Ok(None);
        };
        if !file_policy_has_ssh_grant(&record.ssh_key_fingerprint) {
            self.seed_ssh_file_access_grant(&record, None);
        } else if let Err(error) =
            file_policy_ensure_ssh_grant_full_ops(&record.ssh_key_fingerprint)
        {
            warn!(
                fingerprint = %record.ssh_key_fingerprint,
                error = %error,
                "failed to migrate SSH key file-access grant to current full-op set"
            );
        }
        Ok(Some(record))
    }

    pub fn ensure_active_ssh_default_policies(&self) -> Result<Option<SshKeyRecord>> {
        let record = self.ensure_active_ssh_file_access_policy()?;
        if record.is_some() {
            ensure_default_ssh_key_shell_policy()?;
        }
        Ok(record)
    }

    pub fn export_active_ssh_key(&self) -> Result<Option<SshKeyMaterial>> {
        self.ssh_key_store.export_active_key_material()
    }

    pub fn create_ssh_key(
        &self,
        label: String,
        grant_mode: GrantMode,
        seed_policy: Option<SshKeySeedPolicy>,
    ) -> Result<SshKeyMaterial> {
        self.revoke_local_ssh_grants(None);
        let result = self
            .ssh_key_store
            .create_or_replace_key(label, grant_mode)?;
        self.seed_ssh_file_access_grant(&result.record, seed_policy);
        ensure_default_ssh_key_shell_policy()?;
        self.trigger_ssh_route_refresh();
        Ok(result)
    }

    pub fn update_ssh_key(
        &self,
        label: Option<String>,
        grant_mode: Option<GrantMode>,
    ) -> Result<Option<SshKeyRecord>> {
        let updated = self.ssh_key_store.update_active_key(label, grant_mode)?;
        if updated.is_some() {
            self.trigger_ssh_route_refresh();
        }
        Ok(updated)
    }

    pub fn reset_ssh_key(&self) -> Result<Option<SshKeyMaterial>> {
        let Some(active_key) = self.get_active_ssh_key()? else {
            return Ok(None);
        };

        self.revoke_local_ssh_grants(Some(&active_key.id));
        let reset = self
            .ssh_key_store
            .create_or_replace_key(active_key.label, GrantMode::Permanent)?;
        // Reuse the operator's previous SSH file policy across rotation.
        // If the old key never had an explicit policy, seed the default.
        let moved = file_policy_rekey_ssh_grant(
            &active_key.ssh_key_fingerprint,
            &reset.record.ssh_key_fingerprint,
            Some(format!("ssh-key:{}", reset.record.label)),
        )
        .unwrap_or_else(|err| {
            warn!(
                error = %err,
                "failed to migrate SSH key file-access policy during reset"
            );
            false
        });
        if !moved {
            self.seed_ssh_file_access_grant(&reset.record, None);
        } else if let Err(error) =
            file_policy_ensure_ssh_grant_full_ops(&reset.record.ssh_key_fingerprint)
        {
            warn!(
                fingerprint = %reset.record.ssh_key_fingerprint,
                error = %error,
                "failed to migrate reset SSH key file-access policy to current full-op set"
            );
        }
        ensure_default_ssh_key_shell_policy()?;
        self.trigger_ssh_route_refresh();
        Ok(Some(reset))
    }

    /// Best-effort: write a `[[grant]]` entry into `file-access.toml` keyed
    /// by the SSH fingerprint so the SSH-key flow is "full permissions by
    /// default" (matches the absence of a pair-code scope dialog). Failure
    /// is logged but non-fatal: the key is still created and can still be
    /// used via the hardcoded read-only cwd fallback.
    fn seed_ssh_file_access_grant(&self, record: &SshKeyRecord, policy: Option<SshKeySeedPolicy>) {
        let policy = policy.unwrap_or_default();
        let roots = policy.resolved_roots();
        let ops = if policy.ops.is_empty() {
            file_policy_full_ops()
        } else {
            policy.ops
        };
        let name = Some(format!("ssh-key:{}", record.label));
        if let Err(err) = file_policy_upsert_ssh_grant(
            &record.ssh_key_fingerprint,
            name,
            roots,
            ops,
            policy.allow_overwrite,
            policy.allow_recursive_delete,
        ) {
            warn!(
                fingerprint = %record.ssh_key_fingerprint,
                error = %err,
                "failed to seed SSH key file-access grant; falling back to manual config"
            );
        } else {
            info!(
                fingerprint = %record.ssh_key_fingerprint,
                "seeded SSH key file-access grant"
            );
        }
    }

    pub fn revoke_ssh_key(&self) -> Result<Option<SshKeyRecord>> {
        let revoked = self.ssh_key_store.revoke_active_key()?;
        if revoked.is_some() {
            self.revoke_local_ssh_grants(revoked.as_ref().map(|record| record.id.as_str()));
            self.trigger_ssh_route_refresh();
        }
        Ok(revoked)
    }

    pub async fn enter_discovery_mode(&self) -> Result<DiscoverySession> {
        let pair_code = generate_pair_code();
        let session_id = uuid::Uuid::new_v4().to_string();
        let now_ms = now_millis();
        let expires_at = now_ms + self.config.pair_code_ttl_secs * 1000;

        let req = PublishPairCodeRequest {
            client_instance_id: self.identity.instance_id.clone(),
            pair_code: pair_code.clone(),
            expires_at,
            ttl: Some(self.config.pair_code_ttl_secs),
            discovery_session_id: Some(session_id.clone()),
        };

        if let Err(e) = self.relay_client.publish_pair_code(&req).await {
            if is_relay_unauthorized(&e) {
                warn!("publish_pair_code unauthorized, re-registering with relay");
                self.register_with_relay().await?;
                self.relay_client.publish_pair_code(&req).await?;
            } else {
                return Err(e);
            }
        }

        let session = DiscoverySession {
            session_id,
            pair_code: pair_code.clone(),
            expires_at,
            created_at: now_ms,
        };

        self.remember_pair_code(&pair_code, now_ms);
        *self.discovery_session.write() = Some(session.clone());
        info!(
            session_id = %session.session_id,
            pair_code = %session.pair_code,
            "entered discovery mode"
        );
        Ok(session)
    }

    pub async fn exit_discovery_mode(&self) -> Result<()> {
        let session = self.discovery_session.read().clone();
        if let Some(s) = session {
            if let Err(e) = self
                .relay_client
                .close_discovery_session(&s.session_id)
                .await
            {
                if is_relay_unauthorized(&e) {
                    warn!("close_discovery_session unauthorized, re-registering with relay");
                    self.register_with_relay().await?;
                    self.relay_client
                        .close_discovery_session(&s.session_id)
                        .await?;
                } else {
                    return Err(e);
                }
            }
            *self.discovery_session.write() = None;
            info!(session_id = %s.session_id, "exited discovery mode");
        }
        Ok(())
    }

    pub async fn refresh_pair_code(&self) -> Result<Option<DiscoverySession>> {
        let current = self.discovery_session.read().clone();
        if current.is_none() {
            return Ok(None);
        }
        let old = current.unwrap();

        let pair_code = generate_pair_code();
        let now_ms = now_millis();
        let expires_at = now_ms + self.config.pair_code_ttl_secs * 1000;

        let req = PublishPairCodeRequest {
            client_instance_id: self.identity.instance_id.clone(),
            pair_code: pair_code.clone(),
            expires_at,
            ttl: Some(self.config.pair_code_ttl_secs),
            discovery_session_id: Some(old.session_id.clone()),
        };

        if let Err(e) = self.relay_client.publish_pair_code(&req).await {
            if is_relay_unauthorized(&e) {
                warn!("refresh publish_pair_code unauthorized, re-registering with relay");
                self.register_with_relay().await?;
                self.relay_client.publish_pair_code(&req).await?;
            } else {
                return Err(e);
            }
        }

        let session = DiscoverySession {
            session_id: old.session_id,
            pair_code: pair_code.clone(),
            expires_at,
            created_at: now_ms,
        };

        self.remember_pair_code(&pair_code, now_ms);
        *self.discovery_session.write() = Some(session.clone());
        info!(pair_code = %session.pair_code, "refreshed pair code");
        Ok(Some(session))
    }

    fn pair_code_retention_window_ms(&self) -> u64 {
        EPHEMERAL_SIG_MAX_AGE_MS.max(self.config.pair_code_ttl_secs.saturating_mul(1000))
    }

    fn remember_pair_code(&self, pair_code: &str, now_ms: u64) {
        let retention_ms = self.pair_code_retention_window_ms();
        let mut recent = self.recent_pair_codes.write();
        recent.retain(|(code, ts)| code != pair_code && now_ms.saturating_sub(*ts) <= retention_ms);
        recent.push((pair_code.to_string(), now_ms));
        if recent.len() > RECENT_PAIR_CODE_MAX_ENTRIES {
            let excess = recent.len() - RECENT_PAIR_CODE_MAX_ENTRIES;
            recent.drain(0..excess);
        }
    }

    fn active_pair_code_binding_contexts(
        &self,
        snapshot: Option<&str>,
        now_ms: u64,
    ) -> Vec<String> {
        let retention_ms = self.pair_code_retention_window_ms();
        let mut seen = HashSet::new();
        let mut contexts = Vec::new();
        let mut push_code = |code: &str| {
            let trimmed = code.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                contexts.push(pair_code_binding_context(trimmed));
            }
        };
        if let Some(code) = snapshot {
            push_code(code);
        }
        if let Some(session) = self.discovery_session.read().as_ref() {
            push_code(&session.pair_code);
        }
        for (code, ts) in self.recent_pair_codes.read().iter() {
            if now_ms.saturating_sub(*ts) <= retention_ms {
                push_code(code);
            }
        }
        contexts
    }

    fn sign_target_ephemeral_pub(
        &self,
        caller_long_term_fp: &str,
        caller_ephemeral_pub: &str,
        client_ephemeral_pub: &str,
        timestamp_ms: u64,
    ) -> Result<String> {
        let payload = build_target_ephemeral_signature_payload(
            &self.identity.instance_id,
            caller_long_term_fp,
            caller_ephemeral_pub,
            client_ephemeral_pub,
            timestamp_ms,
        );
        let sig_b64 = self
            .identity
            .sign_registration_payload(payload.as_bytes())?;
        Ok(encode_target_ephemeral_sig(timestamp_ms, &sig_b64))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn approve_pairing(
        &self,
        pairing_id: &str,
        grant_mode: GrantMode,
        requested_grant_scope: Option<GrantScope>,
        requested_file_access: Option<FileAccessScope>,
        requested_policy_binding: Option<Value>,
        requested_interactive_allowed: Option<bool>,
        requested_stdin_allowed: Option<bool>,
    ) -> Result<Value> {
        self.approve_pairing_with_automation(
            pairing_id,
            grant_mode,
            requested_grant_scope,
            requested_file_access,
            None,
            None,
            requested_policy_binding,
            requested_interactive_allowed,
            requested_stdin_allowed,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn approve_pairing_with_automation(
        &self,
        pairing_id: &str,
        grant_mode: GrantMode,
        requested_grant_scope: Option<GrantScope>,
        requested_file_access: Option<FileAccessScope>,
        requested_computer_use: Option<AutomationScope>,
        requested_browser_use: Option<AutomationScope>,
        requested_policy_binding: Option<Value>,
        requested_interactive_allowed: Option<bool>,
        requested_stdin_allowed: Option<bool>,
    ) -> Result<Value> {
        let found = {
            let pairings = self.pending_pairings.read();
            pairings.contains_key(pairing_id)
        };

        if !found {
            return Err(BifrostError::Network(format!(
                "pairing {} not found or expired",
                pairing_id
            )));
        }

        let caller_ephemeral_pub = {
            self.pending_pairings
                .read()
                .get(pairing_id)
                .and_then(|tp| tp.request.caller_ephemeral_pub.clone())
        }
        .ok_or_else(|| {
            BifrostError::Config(
                "pairing request is missing caller_ephemeral_pub required for encrypted remote commands"
                    .to_string(),
            )
        })?;
        // F-05 FAIL-CLOSED: pairing approval strictly requires BOTH a valid
        // caller long-term Ed25519 pubkey AND a context-bound v2 ephemeral
        // signature. Never fall back to an unauthenticated/unsigned handshake.
        let (top_caller_pubkey, info_caller_pubkey, caller_ephemeral_sig, pair_code_snapshot) = {
            self.pending_pairings
                .read()
                .get(pairing_id)
                .map(|tp| {
                    (
                        (!tp.request.caller_pubkey.trim().is_empty())
                            .then(|| tp.request.caller_pubkey.trim().to_string()),
                        tp.request
                            .caller_info
                            .caller_pubkey
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string),
                        tp.caller_ephemeral_sig
                            .clone()
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| tp.request.caller_info.caller_ephemeral_sig.clone()),
                        tp.pair_code_snapshot.clone(),
                    )
                })
                .unwrap_or_default()
        };
        if let (Some(top), Some(info)) =
            (top_caller_pubkey.as_deref(), info_caller_pubkey.as_deref())
        {
            if top != info {
                return Err(BifrostError::Config(
                    "pairing request has mismatched top-level and caller_info caller_pubkey; refusing tampered handshake"
                        .to_string(),
                ));
            }
        }
        let caller_long_term_pubkey =
            top_caller_pubkey.or(info_caller_pubkey).ok_or_else(|| {
                BifrostError::Config(
                    "pairing request is missing caller_pubkey; refusing unauthenticated handshake"
                        .to_string(),
                )
            })?;
        let caller_ephemeral_sig = caller_ephemeral_sig
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                BifrostError::Config(
                    "pairing request is missing caller_ephemeral_sig; refusing unauthenticated or downgraded handshake"
                        .to_string(),
                )
            })?;
        let now_auth = now_millis();
        let expected_contexts =
            self.active_pair_code_binding_contexts(pair_code_snapshot.as_deref(), now_auth);
        let verified_caller_fp = verify_caller_ephemeral_sig_v2_with_max_age(
            &caller_long_term_pubkey,
            &caller_ephemeral_pub,
            &caller_ephemeral_sig,
            &expected_contexts,
            now_auth,
            self.pair_code_retention_window_ms(),
        )?;
        let crypto_material = build_grant_crypto_material(
            &caller_ephemeral_pub,
            verified_caller_fp.clone(),
            String::new(),
        )?;
        let client_ephemeral_sig = self.sign_target_ephemeral_pub(
            &verified_caller_fp,
            &caller_ephemeral_pub,
            &crypto_material.client_ephemeral_pub,
            now_auth,
        )?;
        if shell_policy_binding_uses_default_ssh_key_policy(requested_policy_binding.as_ref()) {
            ensure_default_ssh_key_shell_policy()?;
        }
        let shell_grant = shell_grant_provision(
            requested_grant_scope,
            requested_file_access,
            requested_policy_binding,
            requested_interactive_allowed,
            requested_stdin_allowed,
        )
        .unwrap_or_else(|error| {
            warn!(error = %error, "load remote shell grant defaults failed, fallback to remote_query");
            let mut provision = default_query_grant_provision();
            provision.file_access = requested_file_access.unwrap_or_default();
            provision
        });

        let req = GrantDecisionRequest {
            pairing_id: pairing_id.to_string(),
            client_instance_id: self.identity.instance_id.clone(),
            decision: GrantDecision::Approve,
            grant_mode: Some(grant_mode),
            grant_scope: Some(shell_grant.grant_scope),
            file_access: Some(shell_grant.file_access),
            computer_use: requested_computer_use,
            browser_use: requested_browser_use,
            client_ephemeral_pub: Some(crypto_material.client_ephemeral_pub.clone()),
            client_long_term_pubkey: Some(self.identity.long_term_pubkey.clone()),
            client_ephemeral_sig: Some(client_ephemeral_sig),
        };

        let result = match self
            .relay_client
            .submit_grant_decision(pairing_id, &req)
            .await
        {
            Ok(result) => result,
            Err(error) if is_relay_stale_pairing_error(&error) => {
                self.pending_pairings.write().remove(pairing_id);
                return Err(pairing_not_found_or_expired_error(pairing_id));
            }
            Err(error) => return Err(error),
        };

        let (
            caller_fingerprint_from_pairing,
            caller_display_name_from_pairing,
            caller_label_from_pairing,
            caller_os_version_from_pairing,
            caller_arch_from_pairing,
        ) = self
            .pending_pairings
            .read()
            .get(pairing_id)
            .map(|tp| {
                (
                    tp.request.caller_info.fingerprint.clone(),
                    tp.request.caller_info.display_name.clone(),
                    tp.request.caller_info.label.clone(),
                    tp.request.caller_info.os_version.clone(),
                    tp.request.caller_info.arch.clone(),
                )
            })
            .unwrap_or_default();

        self.pending_pairings.write().remove(pairing_id);

        let now = now_millis();
        let grant_id = result
            .get("grant_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if !grant_id.is_empty() {
            let caller_fingerprint = caller_pubkey_fingerprint_from_b64(&caller_long_term_pubkey)
                .unwrap_or(caller_fingerprint_from_pairing);
            let client_instance_id = self.identity.instance_id.clone();
            let local_expires_at = grant_mode_ttl_ms(grant_mode).map(|ttl| now.saturating_add(ttl));
            let relay_expires_at = result.get("expires_at").and_then(|v| v.as_u64());
            let expires_at = min_narrower_expires_at(local_expires_at, relay_expires_at);

            let caller_display_name = result
                .get("caller_display_name")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or(caller_display_name_from_pairing);
            let caller_label = result
                .get("caller_info")
                .and_then(|ci| ci.get("label"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or(caller_label_from_pairing);
            let caller_os_version = result
                .get("caller_info")
                .and_then(|ci| ci.get("os_version"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or(caller_os_version_from_pairing);
            let caller_arch = result
                .get("caller_info")
                .and_then(|ci| ci.get("arch"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or(caller_arch_from_pairing);
            let computer_use = requested_computer_use.unwrap_or(AutomationScope::None);
            let browser_use = requested_browser_use.unwrap_or(AutomationScope::None);
            let grant_info = GrantInfo {
                grant_id: grant_id.clone(),
                client_instance_id,
                caller_fingerprint,
                caller_display_name,
                label: caller_label,
                grant_mode,
                grant_scope: shell_grant.grant_scope,
                file_access: shell_grant.file_access,
                computer_use,
                browser_use,
                auth_method: AuthMethod::PairCode,
                status: GrantStatus::Active,
                first_authorized_at: now,
                last_command_at: None,
                expires_at,
                last_used_at: None,
                max_calls: if grant_mode == GrantMode::Once {
                    Some(1)
                } else {
                    None
                },
                remaining_calls: if grant_mode == GrantMode::Once {
                    Some(1)
                } else {
                    None
                },
                use_count: 0,
                ssh_key_id: None,
                ssh_key_fingerprint: None,
                caller_ephemeral_pub: Some(crypto_material.caller_ephemeral_pub.clone()),
                client_ephemeral_pub: Some(crypto_material.client_ephemeral_pub.clone()),
                policy_binding: shell_grant.policy_binding.clone(),
                shell_policy_set_version_snapshot: shell_grant.shell_policy_set_version_snapshot,
                interactive_allowed: shell_grant.interactive_allowed,
                stdin_allowed: shell_grant.stdin_allowed,
                os_version: caller_os_version,
                arch: caller_arch,
            };
            // Persist authoritative local grant info and policy BEFORE exposing
            // grant_crypto so any racing `grant_created` SSE event observes the
            // local source of truth and cannot elevate permissions or TTL.
            self.local_grants
                .write()
                .insert(grant_id.clone(), grant_info.clone());
            self.persist_grant_info(&grant_id, &grant_info);
            self.persist_grant_policy(
                &grant_id,
                &StoredGrantPolicy {
                    grant_scope: shell_grant.grant_scope,
                    file_access: shell_grant.file_access,
                    computer_use,
                    browser_use,
                    policy_binding: shell_grant.policy_binding.clone(),
                    shell_policy_set_version_snapshot: shell_grant
                        .shell_policy_set_version_snapshot,
                    interactive_allowed: shell_grant.interactive_allowed,
                    stdin_allowed: shell_grant.stdin_allowed,
                },
            );
            self.grant_crypto
                .write()
                .insert(grant_id.clone(), crypto_material.clone());
            self.persist_grant_crypto(&grant_id, &crypto_material);
            debug!(grant_id = %grant_id, "inserted grant into local_grants from approve_pairing");
        }

        if let Some(ds) = self.discovery_session.read().as_ref() {
            if ds.expires_at <= now_millis() {
                *self.discovery_session.write() = None;
            }
        }

        info!(pairing_id = %pairing_id, "approved pairing");
        Ok(result)
    }

    pub async fn reject_pairing(&self, pairing_id: &str) -> Result<Value> {
        let found = {
            let pairings = self.pending_pairings.read();
            pairings.contains_key(pairing_id)
        };

        if !found {
            return Err(BifrostError::Network(format!(
                "pairing {} not found or expired",
                pairing_id
            )));
        }

        let req = GrantDecisionRequest {
            pairing_id: pairing_id.to_string(),
            client_instance_id: self.identity.instance_id.clone(),
            decision: GrantDecision::Reject,
            grant_mode: None,
            grant_scope: None,
            file_access: None,
            computer_use: None,
            browser_use: None,
            client_ephemeral_pub: None,
            client_long_term_pubkey: None,
            client_ephemeral_sig: None,
        };

        let result = match self
            .relay_client
            .submit_grant_decision(pairing_id, &req)
            .await
        {
            Ok(result) => result,
            Err(error) if is_relay_stale_pairing_error(&error) => {
                self.pending_pairings.write().remove(pairing_id);
                return Err(pairing_not_found_or_expired_error(pairing_id));
            }
            Err(error) => return Err(error),
        };
        self.pending_pairings.write().remove(pairing_id);
        info!(pairing_id = %pairing_id, "rejected pairing");
        Ok(result)
    }

    async fn run_loop(&self) {
        let mut reconnect_delay = INITIAL_RECONNECT_DELAY_MS;
        let mut missing_session_token_logged = false;

        loop {
            if self.shutdown.load(Ordering::SeqCst) {
                info!("remote invoke worker shutting down");
                *self.state.write() = WorkerState::Disconnected;
                return;
            }

            if self.registration_session_token().is_none() {
                *self.state.write() = WorkerState::Disconnected;
                if !missing_session_token_logged {
                    info!("remote invoke relay registration waiting for sync session token");
                    missing_session_token_logged = true;
                }
                self.sleep_with_shutdown_check(reconnect_delay).await;
                reconnect_delay = (reconnect_delay * 2).min(MAX_RECONNECT_DELAY_MS);
                continue;
            }

            missing_session_token_logged = false;
            *self.state.write() = WorkerState::Registering;

            match self.register_with_relay().await {
                Ok(_) => {
                    info!("registered with relay server");
                    reconnect_delay = INITIAL_RECONNECT_DELAY_MS;
                }
                Err(e) => {
                    error!(error = %e, "failed to register with relay");
                    *self.state.write() = WorkerState::Disconnected;
                    self.sleep_with_shutdown_check(reconnect_delay).await;
                    reconnect_delay = (reconnect_delay * 2).min(MAX_RECONNECT_DELAY_MS);
                    continue;
                }
            }

            *self.state.write() = WorkerState::Connecting;

            match self.run_sse_session().await {
                Ok(_) => {
                    info!("SSE session ended normally");
                    reconnect_delay = INITIAL_RECONNECT_DELAY_MS;
                }
                Err(e) => {
                    warn!(error = %e, "SSE session ended with error");
                }
            }

            if self.shutdown.load(Ordering::SeqCst) {
                return;
            }

            *self.state.write() = WorkerState::Reconnecting;
            info!(delay_ms = reconnect_delay, "reconnecting to relay");
            self.sleep_with_shutdown_check(reconnect_delay).await;
            reconnect_delay = (reconnect_delay * 2).min(MAX_RECONNECT_DELAY_MS);
        }
    }

    fn registration_session_token(&self) -> Option<String> {
        normalize_registration_session_token(
            self.sync_manager
                .as_ref()
                .and_then(|manager| manager.session_token_for_remote(&self.relay_client.base_url()))
                .or_else(|| std::env::var("BIFROST_REMOTE_SESSION_TOKEN").ok()),
        )
    }

    async fn register_with_relay(&self) -> Result<()> {
        let now = now_millis() / 1000;
        let user_auth_token = self.registration_session_token();
        let Some(user_auth_token) = user_auth_token else {
            return Err(BifrostError::Config(
                "remote invoke client registration requires a sync session token".to_string(),
            ));
        };
        let challenge = self
            .relay_client
            .request_registration_challenge(
                &ClientRegistrationChallengeRequest {
                    client_instance_id: self.identity.instance_id.clone(),
                },
                Some(user_auth_token.as_str()),
            )
            .await?;
        let payload = build_registration_signature_payload(
            &challenge.challenge_id,
            &challenge.challenge,
            &self.identity.instance_id,
            &self.identity.device_name,
            &self.identity.platform,
            env!("CARGO_PKG_VERSION"),
            &self.identity.long_term_pubkey,
            now,
        );
        let signature = self
            .identity
            .sign_registration_payload(payload.as_bytes())?;

        let req = ClientRegistrationRequest {
            challenge_id: challenge.challenge_id,
            client_instance_id: self.identity.instance_id.clone(),
            client_long_term_pubkey: self.identity.long_term_pubkey.clone(),
            device_name: self.identity.device_name.clone(),
            platform: self.identity.platform.clone(),
            bifrost_version: env!("CARGO_PKG_VERSION").to_string(),
            signature,
            timestamp: now,
            ssh_device_route: self.ssh_key_store.active_route().ok(),
        };

        let resp = self
            .relay_client
            .register(&req, Some(user_auth_token.as_str()))
            .await?;
        self.relay_client.set_auth_token(resp.client_auth_token);
        info!("relay auth token acquired, expires_at={}", resp.expires_at);
        Ok(())
    }

    async fn run_sse_session(&self) -> Result<()> {
        self.relay_client.ensure_secure_base_url()?;
        let idle_timeout = Duration::from_millis(
            self.config
                .sse_keepalive_ms
                .saturating_mul(SSE_IDLE_TIMEOUT_MULTIPLIER),
        );
        let stream_id = uuid::Uuid::new_v4().to_string();
        *self.current_stream_id.write() = Some(stream_id.clone());

        info!(stream_id = %stream_id, "connecting SSE stream");

        let response = self
            .relay_client
            .build_sse_request(&stream_id)
            .send()
            .await
            .map_err(|e| BifrostError::Network(format!("SSE connect failed: {}", e)))?;

        if !response.status().is_success() {
            return Err(BifrostError::Network(format!(
                "SSE connect returned status {}",
                response.status()
            )));
        }

        // A relay/TLB may close long-lived SSE streams periodically. Reconnect
        // must not reject active pairing offers that are still waiting for
        // local user approval; only prune entries that are already expired.
        self.cleanup_expired_pairings();

        match self.relay_client.fetch_active_grants().await {
            Ok(grants_data) => {
                let now = now_millis();
                let mut count = 0u32;
                let synced_transport = self.grant_crypto.read().clone();
                let synced_policy = self.grant_policy.read().clone();
                let mut relay_active_ids = HashSet::new();
                for item in &grants_data {
                    if let Some(gi) =
                        build_grant_info_from_grant_created(item, &self.identity.instance_id, now)
                    {
                        let gid = gi.grant_id.clone();
                        relay_active_ids.insert(gid.clone());
                        let mut gi = apply_stored_grant_policy(gi, synced_policy.get(&gid));
                        // F-09: Target local grant state is the single source of truth.
                        // Relay reconciliation may only narrow/revoke; it must never
                        // fabricate an unapproved grant, extend expires_at, or escalate
                        // grant_mode/scope/policies.
                        let existing_local = self.local_grants.read().get(&gid).cloned();
                        if let Some(existing) = existing_local.as_ref() {
                            preserve_existing_grant_runtime_state(&mut gi, existing);
                        } else if !synced_policy.contains_key(&gid) {
                            warn!(
                                grant_id = %gid,
                                "SECURITY: ignoring relay active grant missing local authorization record"
                            );
                            continue;
                        }
                        if !has_usable_grant_crypto(&synced_transport, &gi) {
                            if gi.auth_method == AuthMethod::SshPublickey {
                                warn!(
                                    grant_id = %gid,
                                    "active SSH relay grant is missing local encrypted transport context during SSE sync; keeping relay grant for ssh_connect reconciliation"
                                );
                                continue;
                            }
                            warn!(
                                grant_id = %gid,
                                "active relay grant is missing usable encrypted transport context locally; keeping relay grant"
                            );
                            continue;
                        }
                        self.persist_grant_info(&gid, &gi);
                        self.local_grants.write().insert(gid, gi);
                        count += 1;
                    }
                }

                let local_orphans: Vec<String> = {
                    let grants = self.local_grants.read();
                    grants
                        .iter()
                        .filter(|(id, info)| {
                            !relay_active_ids.contains(id.as_str())
                                && should_purge_relay_orphan_grant(info, now)
                        })
                        .map(|(id, _)| id.clone())
                        .collect()
                };
                if !local_orphans.is_empty() {
                    info!(
                        count = local_orphans.len(),
                        "purging local grants not present in relay active set (SSE reconciliation)"
                    );
                    for orphan_id in &local_orphans {
                        self.local_grants.write().remove(orphan_id);
                        self.remove_grant_crypto(orphan_id);
                        self.remove_grant_policy(orphan_id);
                        self.remove_grant_info(orphan_id);
                    }
                }

                if let Err(error) = self
                    .grant_info_store
                    .retain_only(&self.relay_client.base_url(), &relay_active_ids)
                {
                    warn!(error = %error, "retain_only grant info store failed during SSE reconciliation");
                }

                if count > 0 {
                    info!(
                        count = count,
                        "synced active grants from relay on SSE connect"
                    );
                }
            }
            Err(e) => {
                debug!(error = %e, "fetch_active_grants on SSE connect (non-fatal, relay may not support this endpoint)");
            }
        }

        *self.state.write() = WorkerState::Connected;
        info!(stream_id = %stream_id, "SSE stream connected");

        let heartbeat_interval = Duration::from_secs(HEARTBEAT_INTERVAL_SECS);
        let mut heartbeat_ticker = tokio::time::interval(heartbeat_interval);
        heartbeat_ticker.tick().await;

        let pair_code_check_interval = Duration::from_secs(PAIR_CODE_REFRESH_CHECK_SECS);
        let mut pair_code_ticker = tokio::time::interval(pair_code_check_interval);
        pair_code_ticker.tick().await;

        let grant_cleanup_interval = Duration::from_secs(GRANT_CLEANUP_INTERVAL_SECS);
        let mut grant_cleanup_ticker = tokio::time::interval(grant_cleanup_interval);
        grant_cleanup_ticker.tick().await;

        let pending_poll_interval = Duration::from_secs(PENDING_PAIRING_POLL_SECS);
        let mut pending_poll_ticker = tokio::time::interval(pending_poll_interval);
        pending_poll_ticker.tick().await;

        let active_call_reconcile_interval =
            Duration::from_millis(ACTIVE_CALL_RECONCILE_INTERVAL_MS);
        let mut active_call_reconcile_ticker =
            tokio::time::interval(active_call_reconcile_interval);
        active_call_reconcile_ticker.tick().await;

        let mut event_name = String::new();
        let mut data_buf = String::new();

        let mut stream = response.bytes_stream();
        use futures_util::StreamExt;

        let mut partial_line = String::new();
        let idle_deadline = tokio::time::sleep(idle_timeout);
        tokio::pin!(idle_deadline);

        loop {
            tokio::select! {
                _ = &mut idle_deadline => {
                    return Err(BifrostError::Network(format!(
                        "SSE stream idle timeout after {} ms; reconnecting (stream_id={stream_id})",
                        idle_timeout.as_millis()
                    )));
                }
                _ = heartbeat_ticker.tick() => {
                    if self.shutdown.load(Ordering::SeqCst) {
                        return Ok(());
                    }
                    if let Err(e) = self.send_heartbeat(&stream_id).await {
                        if is_relay_unauthorized(&e) {
                            warn!(error = %e, "heartbeat auth rejected, triggering reconnect");
                            return Err(e);
                        }
                        warn!(error = %e, "heartbeat failed");
                    }
                }
                _ = pair_code_ticker.tick() => {
                    self.maybe_refresh_pair_code().await;
                }
                _ = grant_cleanup_ticker.tick() => {
                    self.periodic_grant_cleanup();
                }
                _ = pending_poll_ticker.tick() => {
                    self.poll_pending_pairings_from_relay().await;
                }
                _ = active_call_reconcile_ticker.tick() => {
                    self.reconcile_active_calls_with_relay().await;
                }
                _ = self.reconnect_notify.notified() => {
                    info!("reconnect signal received during SSE session, disconnecting");
                    return Ok(());
                }
                chunk = stream.next() => {
                    match chunk {
                        Some(Ok(bytes)) => {
                            idle_deadline
                                .as_mut()
                                .reset(tokio::time::Instant::now() + idle_timeout);
                            let text = String::from_utf8_lossy(&bytes);
                            debug!(
                                bytes_len = bytes.len(),
                                "SSE chunk received"
                            );
                            partial_line.push_str(&text);

                            while let Some(newline_pos) = partial_line.find('\n') {
                                let line = partial_line[..newline_pos].trim_end_matches('\r').to_string();
                                partial_line = partial_line[newline_pos + 1..].to_string();

                                if line.is_empty() {
                                    if !event_name.is_empty() && !data_buf.is_empty() {
                                        self.dispatch_sse_event(&event_name, &data_buf).await;
                                    }
                                    event_name.clear();
                                    data_buf.clear();
                                } else if let Some(ev) = line.strip_prefix("event:") {
                                    event_name = ev.trim().to_string();
                                } else if let Some(d) = line.strip_prefix("data:") {
                                    if !data_buf.is_empty() {
                                        data_buf.push('\n');
                                    }
                                    data_buf.push_str(d.trim());
                                } else if line.starts_with(':') {
                                    debug!(comment = %line, "SSE comment");
                                }
                            }
                        }
                        Some(Err(e)) => {
                            return Err(BifrostError::Network(format!("SSE read error: {}", e)));
                        }
                        None => {
                            info!("SSE stream closed by server");
                            return Ok(());
                        }
                    }
                }
            }
        }
    }

    async fn send_heartbeat(&self, stream_id: &str) -> Result<()> {
        let active_ids = self.active_call_ids();
        // This is intentionally three-state: omitted means the local key store
        // could not be read, null means no active SSH key and the relay should
        // clear the route, and an object publishes the active key route.
        let ssh_device_route = match self.ssh_key_store.active_route() {
            Ok(route) => Some(route),
            Err(e) => {
                warn!(error = %e, "failed to read ssh active_route for heartbeat, omitting field");
                None
            }
        };
        let req = ClientHeartbeatRequest {
            client_instance_id: self.identity.instance_id.clone(),
            stream_id: stream_id.to_string(),
            active_call_ids: active_ids,
            ssh_device_route,
        };
        self.relay_client.heartbeat(&req).await?;
        debug!("heartbeat sent");
        Ok(())
    }

    fn cleanup_expired_pairings(&self) {
        let ttl_ms = self.config.pair_code_ttl_secs * 1000;
        let now = now_millis();
        let mut pairings = self.pending_pairings.write();
        let before = pairings.len();
        pairings.retain(|id, tp| {
            let alive = pairing_request_is_alive(tp, now, ttl_ms);
            if !alive {
                info!(
                    pairing_id = %id,
                    age_secs = (now - tp.received_at) / 1000,
                    expires_at = tp.request.expires_at,
                    "removing expired pairing request"
                );
            }
            alive
        });
        let removed = before - pairings.len();
        if removed > 0 {
            debug!(
                removed = removed,
                remaining = pairings.len(),
                "expired pairings cleanup done"
            );
        }
    }

    pub async fn poll_pending_pairings_from_relay(&self) {
        if self.discovery_session.read().is_none() {
            return;
        }

        let pairings = match self.relay_client.poll_pending_pairings().await {
            Ok(p) => p,
            Err(e) => {
                debug!(error = %e, "poll_pending_pairings_from_relay failed (non-fatal)");
                return;
            }
        };

        if pairings.is_empty() {
            return;
        }

        let now = now_millis();
        let mut added = 0u32;
        for p in pairings {
            let pairing_id = match p.get("pairing_id").and_then(|v| v.as_str()) {
                Some(id) => id.to_string(),
                None => continue,
            };

            if self.pending_pairings.read().contains_key(&pairing_id) {
                continue;
            }

            let caller_info = CallerInfo {
                fingerprint: p
                    .get("caller_fingerprint")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                caller_pubkey: p
                    .get("caller_pubkey")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                display_name: p
                    .get("caller_display_name")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                user_agent: p
                    .get("user_agent")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                source_ip: p
                    .get("source_ip")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                platform: p
                    .get("platform")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                hostname: p
                    .get("hostname")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                username: p
                    .get("username")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                label: p
                    .get("label")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                os_version: p
                    .get("os_version")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                arch: p
                    .get("arch")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                caller_ephemeral_sig: p
                    .get("caller_ephemeral_sig")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                ssh_auth_proof: None,
            };
            let caller_pubkey = p
                .get("caller_pubkey")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let caller_ephemeral_pub = p
                .get("caller_ephemeral_pub")
                .and_then(|v| v.as_str())
                .map(|value| value.to_string());
            let client_ephemeral_pub = p
                .get("client_ephemeral_pub")
                .and_then(|v| v.as_str())
                .map(|value| value.to_string());

            let request = PairingRequest {
                pairing_id: pairing_id.clone(),
                caller_info,
                command_summary: Default::default(),
                command: Default::default(),
                caller_pubkey,
                expires_at: p.get("expires_at").and_then(parse_relay_timestamp_millis),
                client_ephemeral_pub,
                caller_ephemeral_pub,
            };

            info!(
                pairing_id = %pairing_id,
                "discovered pending pairing via relay polling (SSE push may have been missed)"
            );

            let pair_code_snapshot = self
                .discovery_session
                .read()
                .as_ref()
                .map(|ds| ds.pair_code.clone());
            let timestamped = TimestampedPairing {
                request,
                received_at: now,
                caller_ephemeral_sig: p
                    .get("caller_ephemeral_sig")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                pair_code_snapshot,
            };
            self.pending_pairings
                .write()
                .insert(pairing_id, timestamped);
            added += 1;
        }

        if added > 0 {
            info!(
                added = added,
                "added pending pairings from relay poll fallback"
            );
        }
    }

    async fn reconcile_active_calls_with_relay(&self) {
        let call_ids: Vec<String> = self.active_calls.read().keys().cloned().collect();
        if call_ids.is_empty() {
            return;
        }

        for call_id in call_ids {
            let call = match self.relay_client.fetch_client_call(&call_id).await {
                Ok(call) => call,
                Err(error) => {
                    debug!(
                        error = %error,
                        call_id = %call_id,
                        "fetch_client_call failed during active call reconcile"
                    );
                    continue;
                }
            };

            let Some(status) = parse_call_status_from_relay(&call) else {
                debug!(
                    call_id = %call_id,
                    "fetch_client_call returned payload without status"
                );
                continue;
            };

            if status != CallStatus::Cancelled {
                continue;
            }

            info!(
                call_id = %call_id,
                "relay already marked active call cancelled, reconciling local state"
            );
            self.apply_cancelled_call(&call_id);
        }
    }

    pub fn list_grants_and_cleanup(&self) -> Vec<serde_json::Value> {
        self.restore_persisted_grants_for_current_relay();
        let now = now_millis();
        let mut grants = self.local_grants.write();
        let mut dead_ids = Vec::new();
        let mut live = Vec::new();
        let active_grant_ids: HashSet<String> = self
            .active_calls
            .read()
            .values()
            .map(|active| active.grant_id.clone())
            .collect();

        for (id, info) in grants.iter() {
            let can_remove = !active_grant_ids.contains(id);
            if can_remove && (is_grant_info_dead(info, now) || is_grant_info_stale(info, now)) {
                dead_ids.push(id.clone());
            } else if let Ok(mut val) = serde_json::to_value(info) {
                if let Some(obj) = val.as_object_mut() {
                    obj.insert(
                        "first_connected_at".to_string(),
                        json!(info.first_authorized_at),
                    );
                    obj.insert("created_at".to_string(), json!(info.first_authorized_at));
                }
                live.push(val);
            }
        }

        if !dead_ids.is_empty() {
            let count = dead_ids.len();
            for id in &dead_ids {
                grants.remove(id);
            }
            drop(grants);
            for id in &dead_ids {
                self.remove_grant_crypto(id);
                self.remove_grant_policy(id);
                self.remove_grant_info(id);
            }
            debug!(
                removed = count,
                remaining = self.local_grants.read().len(),
                "cleaned up expired/dead/stale grants from local_grants"
            );
        }

        live
    }

    fn restore_persisted_grants_for_current_relay(&self) {
        let relay_url = self.relay_client.base_url();
        let restored_crypto = match self.grant_crypto_store.load_for_relay(&relay_url) {
            Ok(restored) => restored,
            Err(error) => {
                warn!(error = %error, "reload persisted grant crypto failed before grant list");
                return;
            }
        };
        let mut usable_grant_ids = HashSet::new();
        {
            let mut local_crypto = self.grant_crypto.write();
            for (grant_id, material) in restored_crypto {
                usable_grant_ids.insert(grant_id.clone());
                local_crypto
                    .entry(grant_id)
                    .or_insert_with(|| GrantCryptoMaterial {
                        shared_secret: material.shared_secret,
                        caller_ephemeral_pub: material.caller_ephemeral_pub,
                        client_ephemeral_pub: material.client_ephemeral_pub,
                        caller_long_term_fp: material.caller_long_term_fp,
                        peer_binding_fp: material.peer_binding_fp,
                    });
            }
        }

        let restored_info = match self.grant_info_store.load_for_relay(&relay_url) {
            Ok(restored) => restored,
            Err(error) => {
                warn!(error = %error, "reload persisted grant info failed before grant list");
                return;
            }
        };
        if restored_info.is_empty() {
            return;
        }

        let stored_policy = self.grant_policy.read().clone();
        let mut restored_count = 0u32;
        let mut grants = self.local_grants.write();
        for (grant_id, mut info) in restored_info {
            if grants.contains_key(&grant_id) || !usable_grant_ids.contains(&grant_id) {
                continue;
            }
            info = apply_stored_grant_policy(info, stored_policy.get(&grant_id));
            grants.insert(grant_id, info);
            restored_count += 1;
        }
        if restored_count > 0 {
            debug!(
                count = restored_count,
                "restored missing local grants from persisted store before grant list"
            );
        }
    }

    fn periodic_grant_cleanup(&self) {
        let live = self.list_grants_and_cleanup();
        debug!(
            active_grants = live.len(),
            "periodic grant cleanup check done"
        );
    }

    pub async fn delete_grant(&self, grant_id: &str) -> Result<()> {
        let relay_result = self.relay_client.delete_grant(grant_id).await;
        self.local_grants.write().remove(grant_id);
        self.remove_grant_crypto(grant_id);
        self.remove_grant_policy(grant_id);
        self.remove_grant_info(grant_id);
        match relay_result {
            Ok(_) => {
                info!(grant_id = %grant_id, "grant deleted from local and relay");
            }
            Err(e) => {
                warn!(grant_id = %grant_id, error = %e, "grant deleted locally but failed to delete from relay");
            }
        }
        Ok(())
    }

    pub async fn update_grant(
        &self,
        grant_id: &str,
        requested_grant_scope: Option<GrantScope>,
        requested_file_access: Option<FileAccessScope>,
        requested_policy_binding: Option<Value>,
        requested_interactive_allowed: Option<bool>,
        requested_stdin_allowed: Option<bool>,
    ) -> Result<Value> {
        self.update_grant_with_automation(
            grant_id,
            requested_grant_scope,
            requested_file_access,
            None,
            None,
            requested_policy_binding,
            requested_interactive_allowed,
            requested_stdin_allowed,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_grant_with_automation(
        &self,
        grant_id: &str,
        requested_grant_scope: Option<GrantScope>,
        requested_file_access: Option<FileAccessScope>,
        requested_computer_use: Option<AutomationScope>,
        requested_browser_use: Option<AutomationScope>,
        requested_policy_binding: Option<Value>,
        requested_interactive_allowed: Option<bool>,
        requested_stdin_allowed: Option<bool>,
    ) -> Result<Value> {
        let existing = self
            .local_grants
            .read()
            .get(grant_id)
            .cloned()
            .ok_or_else(|| BifrostError::NotFound(format!("grant '{}' not found", grant_id)))?;

        if shell_policy_binding_uses_default_ssh_key_policy(requested_policy_binding.as_ref()) {
            ensure_default_ssh_key_shell_policy()?;
        }

        let updated_shell_grant = updated_shell_grant_provision(
            &existing,
            requested_grant_scope,
            requested_file_access,
            requested_policy_binding,
            requested_interactive_allowed,
            requested_stdin_allowed,
        )?;
        let computer_use = requested_computer_use.unwrap_or(existing.computer_use);
        let browser_use = requested_browser_use.unwrap_or(existing.browser_use);

        let req = UpdateGrantRequest {
            client_instance_id: self.identity.instance_id.clone(),
            grant_scope: Some(updated_shell_grant.grant_scope),
            file_access: Some(updated_shell_grant.file_access),
            computer_use: Some(computer_use),
            browser_use: Some(browser_use),
        };

        let result = self.relay_client.update_grant(grant_id, &req).await?;
        let mut updated_info = build_grant_info_from_grant_created(
            &result,
            &existing.client_instance_id,
            existing.first_authorized_at,
        )
        .unwrap_or_else(|| GrantInfo {
            grant_id: existing.grant_id.clone(),
            client_instance_id: existing.client_instance_id.clone(),
            caller_fingerprint: existing.caller_fingerprint.clone(),
            caller_display_name: existing.caller_display_name.clone(),
            label: existing.label.clone(),
            grant_mode: existing.grant_mode,
            grant_scope: updated_shell_grant.grant_scope,
            file_access: updated_shell_grant.file_access,
            computer_use,
            browser_use,
            auth_method: existing.auth_method,
            status: existing.status,
            first_authorized_at: existing.first_authorized_at,
            last_command_at: existing.last_command_at,
            expires_at: existing.expires_at,
            last_used_at: existing.last_used_at,
            max_calls: existing.max_calls,
            remaining_calls: existing.remaining_calls,
            use_count: existing.use_count,
            ssh_key_id: existing.ssh_key_id.clone(),
            ssh_key_fingerprint: existing.ssh_key_fingerprint.clone(),
            caller_ephemeral_pub: existing.caller_ephemeral_pub.clone(),
            client_ephemeral_pub: existing.client_ephemeral_pub.clone(),
            policy_binding: updated_shell_grant.policy_binding.clone(),
            shell_policy_set_version_snapshot: updated_shell_grant
                .shell_policy_set_version_snapshot,
            interactive_allowed: updated_shell_grant.interactive_allowed,
            stdin_allowed: updated_shell_grant.stdin_allowed,
            os_version: existing.os_version.clone(),
            arch: existing.arch.clone(),
        });
        // Preserve authoritative local runtime/expiration/mode state first,
        // then apply the explicitly user-requested local policy updates.
        preserve_existing_grant_runtime_state(&mut updated_info, &existing);
        updated_info.grant_scope = updated_shell_grant.grant_scope;
        updated_info.policy_binding = updated_shell_grant.policy_binding.clone();
        updated_info.file_access = updated_shell_grant.file_access;
        updated_info.computer_use = computer_use;
        updated_info.browser_use = browser_use;
        updated_info.shell_policy_set_version_snapshot =
            updated_shell_grant.shell_policy_set_version_snapshot;
        updated_info.interactive_allowed = updated_shell_grant.interactive_allowed;
        updated_info.stdin_allowed = updated_shell_grant.stdin_allowed;

        self.local_grants
            .write()
            .insert(grant_id.to_string(), updated_info.clone());
        // The isolated Remote Execution broker runs in the main process and
        // reloads GrantInfo from the shared store for every authorization.
        // Keep that authoritative view in sync with the worker's live grant;
        // persisting only StoredGrantPolicy leaves file_access/scope stale.
        self.persist_grant_info(grant_id, &updated_info);
        self.persist_grant_policy(
            grant_id,
            &StoredGrantPolicy {
                grant_scope: updated_shell_grant.grant_scope,
                file_access: updated_shell_grant.file_access,
                computer_use,
                browser_use,
                policy_binding: updated_shell_grant.policy_binding.clone(),
                shell_policy_set_version_snapshot: updated_shell_grant
                    .shell_policy_set_version_snapshot,
                interactive_allowed: updated_shell_grant.interactive_allowed,
                stdin_allowed: updated_shell_grant.stdin_allowed,
            },
        );
        info!(grant_id = %grant_id, "grant updated locally and on relay");
        serde_json::to_value(updated_info).map_err(|error| {
            BifrostError::Config(format!("serialize grant update result: {error}"))
        })
    }

    fn persist_grant_crypto(&self, grant_id: &str, material: &GrantCryptoMaterial) {
        let stored = StoredGrantCryptoMaterial {
            shared_secret: material.shared_secret.clone(),
            caller_ephemeral_pub: material.caller_ephemeral_pub.clone(),
            client_ephemeral_pub: material.client_ephemeral_pub.clone(),
            caller_long_term_fp: material.caller_long_term_fp.clone(),
            peer_binding_fp: material.peer_binding_fp.clone(),
        };
        if let Err(error) =
            self.grant_crypto_store
                .upsert(&self.relay_client.base_url(), grant_id, &stored)
        {
            warn!(error = %error, grant_id = %grant_id, "persist grant crypto failed");
        }
    }

    fn get_grant_crypto(&self, grant_id: &str) -> Option<GrantCryptoMaterial> {
        if let Some(material) = self.grant_crypto.read().get(grant_id).cloned() {
            return Some(material);
        }

        let restored = match self
            .grant_crypto_store
            .load_for_relay(&self.relay_client.base_url())
        {
            Ok(restored) => restored,
            Err(error) => {
                warn!(error = %error, grant_id = %grant_id, "reload grant crypto store failed");
                return None;
            }
        };
        let stored = restored.get(grant_id)?;
        let material = GrantCryptoMaterial {
            shared_secret: stored.shared_secret.clone(),
            caller_ephemeral_pub: stored.caller_ephemeral_pub.clone(),
            client_ephemeral_pub: stored.client_ephemeral_pub.clone(),
            caller_long_term_fp: stored.caller_long_term_fp.clone(),
            peer_binding_fp: stored.peer_binding_fp.clone(),
        };
        self.grant_crypto
            .write()
            .insert(grant_id.to_string(), material.clone());
        Some(material)
    }

    fn persist_grant_policy(&self, grant_id: &str, policy: &StoredGrantPolicy) {
        self.grant_policy
            .write()
            .insert(grant_id.to_string(), policy.clone());
        if let Err(error) =
            self.grant_policy_store
                .upsert(&self.relay_client.base_url(), grant_id, policy)
        {
            warn!(error = %error, grant_id = %grant_id, "persist grant policy failed");
        }
    }

    fn remove_grant_crypto(&self, grant_id: &str) {
        self.grant_crypto.write().remove(grant_id);
        if let Err(error) = self.grant_crypto_store.remove(grant_id) {
            warn!(error = %error, grant_id = %grant_id, "remove persisted grant crypto failed");
        }
    }

    fn remove_grant_policy(&self, grant_id: &str) {
        self.grant_policy.write().remove(grant_id);
        if let Err(error) = self.grant_policy_store.remove(grant_id) {
            warn!(error = %error, grant_id = %grant_id, "remove persisted grant policy failed");
        }
        match file_policy_remove_grant_id_grant(grant_id) {
            Ok(true) => {
                info!(grant_id = %grant_id, "removed per-grant file access policy");
            }
            Ok(false) => {}
            Err(error) => {
                warn!(error = %error, grant_id = %grant_id, "remove per-grant file access policy failed");
            }
        }
    }

    fn persist_grant_info(&self, grant_id: &str, info: &GrantInfo) {
        if let Err(error) =
            self.grant_info_store
                .upsert(&self.relay_client.base_url(), grant_id, info)
        {
            warn!(error = %error, grant_id = %grant_id, "persist grant info failed");
        }
    }

    fn remove_grant_info(&self, grant_id: &str) {
        if let Err(error) = self.grant_info_store.remove(grant_id) {
            warn!(error = %error, grant_id = %grant_id, "remove persisted grant info failed");
        }
    }

    async fn maybe_refresh_pair_code(&self) {
        self.cleanup_expired_pairings();

        let needs_refresh = {
            let session = self.discovery_session.read();
            match session.as_ref() {
                Some(ds) => ds.expires_at <= now_millis(),
                None => false,
            }
        };

        if needs_refresh {
            match self.refresh_pair_code().await {
                Ok(Some(new_session)) => {
                    info!(
                        pair_code = %new_session.pair_code,
                        expires_at = new_session.expires_at,
                        "auto-refreshed expired pair code"
                    );
                }
                Ok(None) => {}
                Err(e) => {
                    warn!(error = %e, "failed to auto-refresh pair code");
                }
            }
        }
    }

    async fn dispatch_sse_event(&self, event_name: &str, data: &str) {
        if event_name == "ping" {
            debug!(
                event = %event_name,
                data_len = data.len(),
                "dispatching SSE event"
            );
        } else {
            info!(
                event = %event_name,
                data_len = data.len(),
                "dispatching SSE event"
            );
        }

        match event_name {
            "client_hello_ack" => {
                info!("received client_hello_ack from relay");
            }
            "pairing_request" => match serde_json::from_str::<Value>(data) {
                Ok(v) => self.handle_pairing_request(v).await,
                Err(e) => warn!(error = %e, "failed to parse pairing_request"),
            },
            "grant_created" => match serde_json::from_str::<Value>(data) {
                Ok(v) => self.handle_grant_created(v).await,
                Err(e) => warn!(error = %e, "failed to parse grant_created"),
            },
            "call_open" => match serde_json::from_str::<Value>(data) {
                Ok(v) => self.handle_call_open(v).await,
                Err(e) => warn!(error = %e, "failed to parse call_open"),
            },
            "call_frame" => match serde_json::from_str::<Value>(data) {
                Ok(v) => self.handle_call_frame(v).await,
                Err(e) => warn!(error = %e, "failed to parse call_frame"),
            },
            "call_cancel" => match serde_json::from_str::<Value>(data) {
                Ok(v) => {
                    if let Some(call_id) = v.get("call_id").and_then(|c| c.as_str()) {
                        info!(call_id = %call_id, "call cancelled by caller");
                        self.apply_cancelled_call(call_id);
                    }
                }
                Err(e) => warn!(error = %e, "failed to parse call_cancel"),
            },
            "grant_revoked" => match serde_json::from_str::<Value>(data) {
                Ok(v) => {
                    if let Some(grant_id) = v.get("grant_id").and_then(|g| g.as_str()) {
                        info!(grant_id = %grant_id, "grant revoked, sending ack");
                        self.local_grants.write().remove(grant_id);
                        self.remove_grant_crypto(grant_id);
                        self.remove_grant_policy(grant_id);
                        self.remove_grant_info(grant_id);
                        let rc = Arc::clone(&self.relay_client);
                        let gid = grant_id.to_string();
                        tokio::spawn(async move {
                            if let Err(e) = rc.revoke_ack(&gid).await {
                                warn!(error = %e, grant_id = %gid, "revoke_ack failed");
                            }
                        });
                    }
                }
                Err(e) => warn!(error = %e, "failed to parse grant_revoked"),
            },
            "ssh_connect" => match serde_json::from_str::<SshConnectEvent>(data) {
                Ok(event) => self.handle_ssh_connect(event).await,
                Err(e) => warn!(error = %e, "failed to parse ssh_connect"),
            },
            "ping" => {
                debug!("ping from relay");
            }
            "replaced" => {
                info!("SSE stream replaced by newer connection");
                *self.state.write() = WorkerState::Disconnected;
            }
            _ => {
                debug!(event = %event_name, "unknown SSE event");
            }
        }
    }

    fn trigger_ssh_route_refresh(&self) {
        *self.state.write() = WorkerState::Reconnecting;
        self.reconnect_notify.notify_waiters();
    }

    fn revoke_local_ssh_grants(&self, ssh_key_id: Option<&str>) {
        let mut revoked_grant_ids = Vec::new();
        self.local_grants.write().retain(|grant_id, grant| {
            if grant.auth_method != AuthMethod::SshPublickey {
                return true;
            }

            let keep = match ssh_key_id {
                Some(id) => grant.ssh_key_id.as_deref() != Some(id),
                None => false,
            };
            if !keep {
                revoked_grant_ids.push(grant_id.clone());
            }
            keep
        });
        for grant_id in revoked_grant_ids {
            self.remove_grant_crypto(&grant_id);
            self.remove_grant_policy(&grant_id);
            self.remove_grant_info(&grant_id);
        }
    }

    async fn handle_grant_created(&self, data: Value) {
        let grant_info = match build_grant_info_from_grant_created(
            &data,
            &self.identity.instance_id,
            now_millis(),
        ) {
            Some(grant_info) => grant_info,
            None => {
                warn!("grant_created missing grant_id");
                return;
            }
        };
        let grant_id = grant_info.grant_id.clone();
        let mut grant_info = {
            let stored = self.grant_policy.read();
            apply_stored_grant_policy(grant_info, stored.get(&grant_id))
        };
        if grant_info.auth_method == AuthMethod::SshPublickey && grant_info.ssh_key_id.is_none() {
            if let Ok(Some(active_key)) = self.get_active_ssh_key() {
                if grant_info.ssh_key_fingerprint.as_deref()
                    == Some(active_key.ssh_key_fingerprint.as_str())
                {
                    grant_info.ssh_key_id = Some(active_key.id);
                }
            }
        }
        if let Some(existing) = self.local_grants.read().get(&grant_id) {
            preserve_existing_grant_runtime_state(&mut grant_info, existing);
        }
        if !has_usable_grant_crypto(&self.grant_crypto.read(), &grant_info) {
            // Race condition: the relay may send grant_created before
            // submit_grant_decision returns and approve_pairing stores local crypto.
            for _ in 0..10 {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                if let Some(existing) = self.local_grants.read().get(&grant_id) {
                    preserve_existing_grant_runtime_state(&mut grant_info, existing);
                }
                {
                    let stored = self.grant_policy.read();
                    grant_info = apply_stored_grant_policy(grant_info, stored.get(&grant_id));
                }
                if has_usable_grant_crypto(&self.grant_crypto.read(), &grant_info) {
                    info!(grant_id = %grant_id, "grant crypto arrived after bounded wait; accepting grant");
                    let merged = {
                        let mut grants = self.local_grants.write();
                        if let Some(existing) = grants.get(&grant_id) {
                            preserve_existing_grant_runtime_state(&mut grant_info, existing);
                        }
                        grants.insert(grant_id.clone(), grant_info.clone());
                        grant_info
                    };
                    self.persist_grant_info(&grant_id, &merged);
                    return;
                }
            }
            if grant_info.auth_method == AuthMethod::SshPublickey {
                warn!(
                    grant_id = %grant_id,
                    "SSH grant_created is missing local encrypted transport context; keeping relay grant for ssh_connect reconciliation"
                );
                return;
            }
            warn!(
                grant_id = %grant_id,
                "grant_created is missing usable encrypted transport context locally; keeping relay grant"
            );
            return;
        }
        let merged = {
            let mut grants = self.local_grants.write();
            if let Some(existing) = grants.get(&grant_id) {
                preserve_existing_grant_runtime_state(&mut grant_info, existing);
            }
            grants.insert(grant_id.clone(), grant_info.clone());
            grant_info
        };
        self.persist_grant_info(&grant_id, &merged);
        info!(grant_id = %grant_id, "synchronized approved grant from relay");
    }

    async fn handle_ssh_connect(&self, event: SshConnectEvent) {
        let result = self.build_ssh_connect_result(&event);
        if let Err(error) = self.relay_client.post_ssh_connect_result(&result).await {
            warn!(
                error = %error,
                connect_id = %event.connect_id,
                "failed to post ssh connect result"
            );
        }
    }

    fn build_ssh_connect_rejected(
        connect_id: &str,
        reason: impl Into<String>,
    ) -> SshConnectResultRequest {
        SshConnectResultRequest {
            connect_id: connect_id.to_string(),
            status: SshConnectResultStatus::Rejected,
            grant_id: None,
            expires_at: None,
            reason: Some(reason.into()),
            caller_fingerprint: None,
            ssh_key_fingerprint: None,
            grant_mode: None,
            grant_scope: None,
            file_access: None,
            caller_ephemeral_pub: None,
            client_ephemeral_pub: None,
            client_long_term_pubkey: None,
            client_ephemeral_sig: None,
        }
    }

    fn build_ssh_connect_result(&self, event: &SshConnectEvent) -> SshConnectResultRequest {
        // F-03: Never authorize based on `event.relay_verified` alone. Keep
        // `!event.relay_verified` as a fast reject, and ALWAYS verify the caller's
        // end-to-end SSH private key signature locally against our own ssh_key_store.
        if !event.relay_verified {
            return Self::build_ssh_connect_rejected(&event.connect_id, "relay_not_verified");
        }

        let active_key = match self.ssh_key_store.get_active_key() {
            Ok(Some(key)) => key,
            Ok(None) => {
                return Self::build_ssh_connect_rejected(&event.connect_id, "ssh_key_not_found");
            }
            Err(error) => {
                warn!(error = %error, "load active ssh key failed");
                return Self::build_ssh_connect_rejected(
                    &event.connect_id,
                    "ssh_key_store_unavailable",
                );
            }
        };

        if active_key.record.device_code != event.device_code {
            return Self::build_ssh_connect_rejected(&event.connect_id, "ssh_key_not_found");
        }

        if active_key.record.ssh_key_fingerprint != event.ssh_key_fingerprint {
            return Self::build_ssh_connect_rejected(
                &event.connect_id,
                "ssh_key_fingerprint_mismatch",
            );
        }

        let Some(caller_ephemeral_pub) = event
            .caller_ephemeral_pub
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        else {
            return Self::build_ssh_connect_rejected(
                &event.connect_id,
                "caller_ephemeral_pub is required for encrypted ssh remote commands",
            );
        };

        let top_caller_pubkey = event
            .caller_pubkey
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let info_caller_pubkey = event
            .caller_info
            .as_ref()
            .and_then(|info| info.caller_pubkey.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let (Some(top), Some(info)) = (top_caller_pubkey, info_caller_pubkey) {
            if top != info {
                warn!(
                    connect_id = %event.connect_id,
                    "SECURITY: rejecting ssh_connect with mismatched top-level and caller_info caller_pubkey"
                );
                return Self::build_ssh_connect_rejected(
                    &event.connect_id,
                    "caller_pubkey_mismatch",
                );
            }
        }
        let Some(caller_pubkey) = top_caller_pubkey.or(info_caller_pubkey) else {
            return Self::build_ssh_connect_rejected(
                &event.connect_id,
                "caller_pubkey_required_for_ssh_e2ee",
            );
        };

        let Some(ssh_auth_proof) = event.ssh_auth_proof.as_ref().or_else(|| {
            event
                .caller_info
                .as_ref()
                .and_then(|info| info.ssh_auth_proof.as_ref())
        }) else {
            warn!(
                connect_id = %event.connect_id,
                "SECURITY: rejecting ssh_connect without end-to-end ssh_auth_proof (relay_verified is not trusted)"
            );
            return Self::build_ssh_connect_rejected(&event.connect_id, "ssh_auth_proof_required");
        };

        let Some(caller_ephemeral_sig) = event
            .caller_ephemeral_sig
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                event
                    .caller_info
                    .as_ref()
                    .and_then(|info| info.caller_ephemeral_sig.as_deref())
                    .filter(|s| !s.trim().is_empty())
            })
        else {
            warn!(
                connect_id = %event.connect_id,
                "SECURITY: rejecting ssh_connect without caller_ephemeral_sig"
            );
            return Self::build_ssh_connect_rejected(
                &event.connect_id,
                "caller_ephemeral_sig_required",
            );
        };

        let now = now_millis();
        let replay_key = format!(
            "ssh:{}:{}",
            ssh_auth_proof.challenge_id, ssh_auth_proof.signature
        );
        if self.seen_ssh_proofs.lock().contains_fresh(&replay_key, now) {
            warn!(
                connect_id = %event.connect_id,
                "SECURITY: rejecting replayed ssh_auth_proof"
            );
            return Self::build_ssh_connect_rejected(&event.connect_id, "ssh_auth_proof_replayed");
        }

        if let Err(error) = verify_ssh_e2e_proof(
            &active_key.record.public_key_pem,
            &active_key.record.device_code,
            &active_key.record.ssh_key_fingerprint,
            caller_ephemeral_pub,
            caller_pubkey,
            ssh_auth_proof,
            now,
        ) {
            warn!(
                connect_id = %event.connect_id,
                error = %error,
                "SECURITY: end-to-end SSH signature verification failed on target"
            );
            return Self::build_ssh_connect_rejected(
                &event.connect_id,
                "ssh_e2e_signature_invalid",
            );
        }

        let ssh_context = ssh_device_binding_context(&active_key.record.device_code);
        let verified_caller_fp = match verify_caller_ephemeral_sig_v2(
            caller_pubkey,
            caller_ephemeral_pub,
            caller_ephemeral_sig,
            &[ssh_context],
            now,
        ) {
            Ok(fp) => fp,
            Err(error) => {
                warn!(
                    connect_id = %event.connect_id,
                    error = %error,
                    "SECURITY: caller_ephemeral_sig verification failed during ssh_connect"
                );
                return Self::build_ssh_connect_rejected(
                    &event.connect_id,
                    "caller_ephemeral_sig_invalid",
                );
            }
        };

        if let Err(error) = self.seen_ssh_proofs.lock().record_all(&[replay_key], now) {
            warn!(
                connect_id = %event.connect_id,
                error = %error,
                "SECURITY: failed to record ssh_auth_proof in replay cache"
            );
            return Self::build_ssh_connect_rejected(&event.connect_id, "ssh_auth_proof_replayed");
        }

        let crypto_material = match build_grant_crypto_material(
            caller_ephemeral_pub,
            verified_caller_fp.clone(),
            active_key.record.ssh_key_fingerprint.clone(),
        ) {
            Ok(material) => material,
            Err(error) => {
                warn!(error = %error, "build ssh connect encrypted transport failed");
                return Self::build_ssh_connect_rejected(
                    &event.connect_id,
                    "invalid_caller_ephemeral_pub",
                );
            }
        };

        let client_ephemeral_sig = match self.sign_target_ephemeral_pub(
            &verified_caller_fp,
            caller_ephemeral_pub,
            &crypto_material.client_ephemeral_pub,
            now,
        ) {
            Ok(sig) => sig,
            Err(error) => {
                warn!(error = %error, "sign target client_ephemeral_pub for ssh_connect failed");
                return Self::build_ssh_connect_rejected(
                    &event.connect_id,
                    "target_identity_sign_failed",
                );
            }
        };

        let grant_id = uuid::Uuid::new_v4().to_string();
        let grant_mode = GrantMode::Permanent;
        let expires_at = None;
        let caller_fingerprint = caller_pubkey_fingerprint_from_b64(caller_pubkey)
            .unwrap_or_else(|| active_key.record.ssh_key_fingerprint.clone());
        if let Err(error) = ensure_default_ssh_key_shell_policy() {
            warn!(error = %error, "seed default SSH-key shell policy failed before ssh connect");
        }
        let shell_grant = shell_grant_provision(
            Some(GrantScope::RemoteShellInteractive),
            Some(FileAccessScope::ReadWrite),
            Some(json!({
                "mode": "selected",
                "policy_ids": [DEFAULT_SSH_KEY_SHELL_POLICY_ID],
            })),
            Some(true),
            Some(true),
        )
        .unwrap_or_else(|error| {
            warn!(error = %error, "load remote shell grant defaults failed for ssh connect, fallback to remote_query");
            default_query_grant_provision()
        });

        let grant_info = GrantInfo {
            grant_id: grant_id.clone(),
            client_instance_id: self.identity.instance_id.clone(),
            caller_fingerprint: caller_fingerprint.clone(),
            caller_display_name: event
                .caller_info
                .as_ref()
                .and_then(|info| info.display_name.clone().or_else(|| info.hostname.clone())),
            label: event
                .caller_info
                .as_ref()
                .and_then(|info| info.label.clone()),
            grant_mode,
            grant_scope: shell_grant.grant_scope,
            file_access: shell_grant.file_access,
            computer_use: AutomationScope::None,
            browser_use: AutomationScope::None,
            auth_method: AuthMethod::SshPublickey,
            status: GrantStatus::Active,
            first_authorized_at: now,
            last_command_at: None,
            expires_at,
            last_used_at: Some(now),
            max_calls: None,
            remaining_calls: None,
            use_count: 0,
            ssh_key_id: Some(active_key.record.id.clone()),
            ssh_key_fingerprint: Some(active_key.record.ssh_key_fingerprint.clone()),
            caller_ephemeral_pub: Some(crypto_material.caller_ephemeral_pub.clone()),
            client_ephemeral_pub: Some(crypto_material.client_ephemeral_pub.clone()),
            policy_binding: shell_grant.policy_binding.clone(),
            shell_policy_set_version_snapshot: shell_grant.shell_policy_set_version_snapshot,
            interactive_allowed: shell_grant.interactive_allowed,
            stdin_allowed: shell_grant.stdin_allowed,
            os_version: event
                .caller_info
                .as_ref()
                .and_then(|info| info.os_version.clone()),
            arch: event
                .caller_info
                .as_ref()
                .and_then(|info| info.arch.clone()),
        };
        self.local_grants
            .write()
            .insert(grant_id.clone(), grant_info);
        if let Some(inserted) = self.local_grants.read().get(&grant_id).cloned() {
            self.persist_grant_info(&grant_id, &inserted);
        }
        self.persist_grant_policy(
            &grant_id,
            &StoredGrantPolicy {
                grant_scope: shell_grant.grant_scope,
                file_access: shell_grant.file_access,
                computer_use: AutomationScope::None,
                browser_use: AutomationScope::None,
                policy_binding: shell_grant.policy_binding.clone(),
                shell_policy_set_version_snapshot: shell_grant.shell_policy_set_version_snapshot,
                interactive_allowed: shell_grant.interactive_allowed,
                stdin_allowed: shell_grant.stdin_allowed,
            },
        );
        self.grant_crypto
            .write()
            .insert(grant_id.clone(), crypto_material.clone());
        self.persist_grant_crypto(&grant_id, &crypto_material);

        let sanitized_caller_info = event.caller_info.as_ref().map(|info| {
            let mut clean = info.clone();
            clean.ssh_auth_proof = None;
            clean.caller_ephemeral_sig = None;
            clean
        });
        if let Err(error) = self
            .ssh_key_store
            .mark_used(&event.device_code, sanitized_caller_info.as_ref())
        {
            warn!(error = %error, "update ssh key usage info failed");
        }

        SshConnectResultRequest {
            connect_id: event.connect_id.clone(),
            status: SshConnectResultStatus::Approved,
            grant_id: Some(grant_id),
            expires_at,
            reason: None,
            caller_fingerprint: Some(caller_fingerprint),
            ssh_key_fingerprint: Some(active_key.record.ssh_key_fingerprint),
            grant_mode: Some(grant_mode),
            grant_scope: Some(shell_grant.grant_scope),
            file_access: Some(shell_grant.file_access),
            caller_ephemeral_pub: Some(crypto_material.caller_ephemeral_pub),
            client_ephemeral_pub: Some(crypto_material.client_ephemeral_pub),
            client_long_term_pubkey: Some(self.identity.long_term_pubkey.clone()),
            client_ephemeral_sig: Some(client_ephemeral_sig),
        }
    }

    async fn handle_pairing_request(&self, data: Value) {
        let pairing_id = match data.get("pairing_id").and_then(|v| v.as_str()) {
            Some(id) => id.to_string(),
            None => {
                warn!("pairing_request missing pairing_id");
                return;
            }
        };

        let caller_info = if let Some(ci) = data.get("caller_info") {
            serde_json::from_value(ci.clone()).unwrap_or_default()
        } else {
            CallerInfo {
                fingerprint: data
                    .get("caller_fingerprint")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                caller_pubkey: data
                    .get("caller_pubkey")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                display_name: data
                    .get("caller_display_name")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                user_agent: data
                    .get("user_agent")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                source_ip: data
                    .get("source_ip")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                platform: data
                    .get("platform")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                hostname: data
                    .get("hostname")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                username: data
                    .get("username")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                label: data
                    .get("label")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                os_version: data
                    .get("os_version")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                arch: data
                    .get("arch")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                caller_ephemeral_sig: data
                    .get("caller_ephemeral_sig")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                ssh_auth_proof: None,
            }
        };

        let command_summary_val = data.get("command_summary").cloned().unwrap_or(Value::Null);
        let command_val = data.get("command").cloned().unwrap_or(Value::Null);
        let caller_pubkey = data
            .get("caller_pubkey")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let caller_ephemeral_pub = data
            .get("caller_ephemeral_pub")
            .and_then(|v| v.as_str())
            .map(|value| value.to_string());
        let client_ephemeral_pub = data
            .get("client_ephemeral_pub")
            .and_then(|v| v.as_str())
            .map(|value| value.to_string());

        let command_summary = serde_json::from_value(command_summary_val).unwrap_or_default();
        let command = serde_json::from_value(command_val).unwrap_or_default();

        let request = PairingRequest {
            pairing_id: pairing_id.clone(),
            caller_info,
            command_summary,
            command,
            caller_pubkey,
            expires_at: data
                .get("expires_at")
                .and_then(parse_relay_timestamp_millis),
            client_ephemeral_pub,
            caller_ephemeral_pub,
        };

        info!(
            pairing_id = %pairing_id,
            "received pairing request, awaiting user decision"
        );

        let pair_code_snapshot = self
            .discovery_session
            .read()
            .as_ref()
            .map(|ds| ds.pair_code.clone());
        let timestamped = TimestampedPairing {
            request,
            received_at: now_millis(),
            caller_ephemeral_sig: data
                .get("caller_ephemeral_sig")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            pair_code_snapshot,
        };
        self.pending_pairings
            .write()
            .insert(pairing_id, timestamped);
    }

    async fn handle_call_open(&self, data: Value) {
        debug!(
            call_id = data.get("call_id").and_then(|v| v.as_str()).unwrap_or(""),
            grant_id = data.get("grant_id").and_then(|v| v.as_str()).unwrap_or(""),
            command_kind = data
                .get("command_kind")
                .and_then(|v| v.as_str())
                .unwrap_or(""),
            "handle_call_open received"
        );
        let call_id = match data.get("call_id").and_then(|v| v.as_str()) {
            Some(id) => id.to_string(),
            None => {
                warn!("call_open missing call_id");
                return;
            }
        };
        let grant_id = data
            .get("grant_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        if grant_id.is_empty() {
            warn!(
                call_id = %call_id,
                "SECURITY: call_open rejected — empty grant_id"
            );
            self.send_call_exit(
                &call_id,
                -2,
                Some("empty grant_id".to_string()),
                None,
                None,
                0,
            )
            .await;
            return;
        }

        let command_kind = data
            .get("command_kind")
            .and_then(|value| serde_json::from_value(value.clone()).ok())
            .unwrap_or_default();

        // F-01 / F-07: Reject duplicate or in-flight outer call_id before
        // touching grant state so a malicious relay cannot force nonce reuse.
        let now_open = now_millis();
        if self.active_calls.read().contains_key(&call_id)
            || self
                .seen_open_calls
                .lock()
                .contains_fresh(&format!("cid:{call_id}"), now_open)
        {
            warn!(
                call_id = %call_id,
                grant_id = %grant_id,
                "SECURITY: rejecting replayed or duplicate call_id in call_open"
            );
            self.send_call_exit(
                &call_id,
                -2,
                Some("replayed call_id rejected".to_string()),
                None,
                None,
                0,
            )
            .await;
            return;
        }

        // F-09: Target local grant store is the ONLY source of truth. Never
        // recover or synthesize a grant from relay-supplied call_open fields.
        if !self.local_grants.read().contains_key(&grant_id) {
            self.restore_persisted_grants_for_current_relay();
        }
        if !self.local_grants.read().contains_key(&grant_id) {
            warn!(
                call_id = %call_id,
                grant_id = %grant_id,
                "SECURITY: call_open rejected — grant_id not present in local authoritative store"
            );
            self.send_call_exit(
                &call_id,
                -2,
                Some(format!(
                    "grant {} not found locally; re-authorization required",
                    grant_id
                )),
                None,
                None,
                0,
            )
            .await;
            return;
        }

        let grant_reject_reason: Option<String> = {
            let now = now_millis();
            let mut grants = self.local_grants.write();
            let result = validate_grant_for_call(&mut grants, &grant_id, now);
            // In isolated mode the main-process broker performs and persists
            // the authoritative consume transaction. Keep the local mutation
            // so this worker rejects a second one-shot call, but do not publish
            // Consumed before the in-flight call reaches the broker.
            if result.is_none() && !crate::worker_runtime::remote_broker::broker_client_configured()
            {
                if let Some(grant) = grants.get(&grant_id) {
                    self.persist_grant_info(&grant_id, grant);
                }
            }
            result
        };

        if let Some(reason) = grant_reject_reason {
            warn!(
                call_id = %call_id,
                grant_id = %grant_id,
                reason = %reason,
                "SECURITY: call_open rejected — {}", reason
            );
            self.send_call_exit(&call_id, -2, Some(reason), None, None, 0)
                .await;
            return;
        }

        info!(
            call_id = %call_id,
            grant_id = %grant_id,
            "grant validated for call_open"
        );

        let active_ssh_key_for_repair = self.get_active_ssh_key().ok().flatten();
        let mut repaired_grant_info: Option<GrantInfo> = None;
        let (grant_scope, file_access, computer_use, browser_use, caller_fp, ssh_fp) = {
            let mut grants = self.local_grants.write();
            grants
                .get_mut(&grant_id)
                .map(|grant| {
                    if repair_legacy_ssh_grant_identity(grant, active_ssh_key_for_repair.as_ref()) {
                        repaired_grant_info = Some(grant.clone());
                    }
                    (
                        grant.grant_scope,
                        grant.file_access,
                        grant.computer_use,
                        grant.browser_use,
                        Some(grant.caller_fingerprint.clone()),
                        grant.ssh_key_fingerprint.clone(),
                    )
                })
                .unwrap_or_default()
        };
        if let Some(repaired) = repaired_grant_info {
            if let Err(error) = self.ensure_active_ssh_file_access_policy() {
                warn!(
                    error = %error,
                    grant_id = %grant_id,
                    "repaired legacy SSH grant identity but failed to restore default file policy"
                );
            }
            self.persist_grant_info(&grant_id, &repaired);
        }

        if data.get("command").is_some() {
            warn!(
                call_id = %call_id,
                grant_id = %grant_id,
                "legacy plaintext command payload is no longer accepted"
            );
            self.send_call_exit(
                &call_id,
                -2,
                Some("plaintext command payload is no longer supported".to_string()),
                None,
                None,
                0,
            )
            .await;
            return;
        }

        if data.get("command_encrypted").is_none() {
            warn!(call_id = %call_id, "call_open missing command_encrypted field");
            self.send_call_exit(
                &call_id,
                -1,
                Some("missing command_encrypted field in call_open".to_string()),
                None,
                None,
                0,
            )
            .await;
            return;
        }

        if !scope_allows_command_with_automation(
            grant_scope,
            file_access,
            computer_use,
            browser_use,
            command_kind,
        ) {
            let reason = format!(
                "grant scope {:?} / file_access {:?} / computer_use {:?} / browser_use {:?} does not allow command kind {:?}",
                grant_scope, file_access, computer_use, browser_use, command_kind
            );
            warn!(
                call_id = %call_id,
                grant_id = %grant_id,
                %reason,
                "SECURITY: call_open rejected due to grant scope mismatch"
            );
            self.send_call_exit(&call_id, -2, Some(reason), None, None, 0)
                .await;
            return;
        }

        let encrypted_payload: EncryptedPayload = match data
            .get("command_encrypted")
            .cloned()
            .and_then(|value| serde_json::from_value(value).ok())
        {
            Some(payload) => payload,
            None => {
                self.send_call_exit(
                    &call_id,
                    -1,
                    Some("invalid command_encrypted payload in call_open".to_string()),
                    None,
                    None,
                    0,
                )
                .await;
                return;
            }
        };

        let decrypted_open = match self.decrypt_call_command(
            &grant_id,
            &call_id,
            command_kind,
            &encrypted_payload,
        ) {
            Ok(decrypted) => decrypted,
            Err(error) => {
                worker_undecodable(&call_id, &grant_id, command_kind);
                self.send_call_exit(&call_id, -2, Some(error.to_string()), None, None, 0)
                    .await;
                return;
            }
        };
        let mut command = decrypted_open.command;
        let caller_call_nonce = decrypted_open.caller_call_nonce;

        let grant_crypto = match self.get_grant_crypto(&grant_id) {
            Some(crypto) => crypto,
            None => {
                self.send_call_exit(
                    &call_id,
                    -2,
                    Some(
                        "missing grant shared secret for encrypted remote command stream; reconnect is required"
                            .to_string(),
                    ),
                    None,
                    None,
                    0,
                )
                .await;
                return;
            }
        };

        if command.kind != command_kind {
            let reason = format!(
                "decrypted command kind {:?} does not match transport kind {:?}",
                command.kind, command_kind
            );
            warn!(call_id = %call_id, grant_id = %grant_id, %reason, "SECURITY: command kind mismatch");
            self.send_encrypted_call_exit(
                &grant_crypto,
                &call_id,
                &caller_call_nonce,
                -2,
                Some(reason),
                0,
            )
            .await;
            return;
        }
        command.grant_id = Some(grant_id.clone());
        command.caller_fingerprint = caller_fp.clone();
        command.ssh_fingerprint = ssh_fp.clone();
        command.file_access = file_access;
        command.computer_use = computer_use;
        command.browser_use = browser_use;

        if let Some(query) = &command.query {
            if command_kind == CommandKind::QueryReadonly
                && query.capability() == bifrost_command::CommandCapability::Mutating
            {
                let reason = format!(
                    "query '{}' requires a mutating transport kind, but caller declared query.readonly",
                    query.command_id()
                );
                warn!(call_id = %call_id, grant_id = %grant_id, %reason, "SECURITY: mutating query kind mismatch");
                self.send_encrypted_call_exit(
                    &grant_crypto,
                    &call_id,
                    &caller_call_nonce,
                    -2,
                    Some(reason),
                    0,
                )
                .await;
                return;
            }
        }

        if !query_scope_allows(&command, grant_scope, file_access) {
            worker_policy_denied(&call_id, &grant_id, command_kind);
            self.send_encrypted_call_exit(
                &grant_crypto,
                &call_id,
                &caller_call_nonce,
                -2,
                Some("operation requires separate local authorization".into()),
                0,
            )
            .await;
            return;
        }
        if let Some(reason) = resolve_shell_command_policy_for_grant(
            &mut command,
            &self.local_grants,
            &grant_id,
            &self.executor,
        ) {
            worker_policy_denied(&call_id, &grant_id, command_kind);
            self.send_encrypted_call_exit(
                &grant_crypto,
                &call_id,
                &caller_call_nonce,
                -2,
                Some(reason),
                0,
            )
            .await;
            return;
        }

        let command_summary_for_call =
            build_call_command_summary(data.get("command_summary"), &command, command_kind);

        let (caller_fingerprint, caller_display_name) = {
            let grants = self.local_grants.read();
            grants
                .get(&grant_id)
                .map(|g| (g.caller_fingerprint.clone(), g.caller_display_name.clone()))
                .unwrap_or_default()
        };

        log_call_open_execution(&call_id, &grant_id, &command);

        // P0-2: enforce `max_active_calls`. Each in-flight call spawns a task
        // that holds a 64 MiB session ring plus per-stream buffers and a child
        // process; without a ceiling a misbehaving (or buggy) agent can open an
        // unbounded number of concurrent calls and exhaust the client host's
        // memory. Reject over-limit opens up front with a stable, programmatic
        // signal so callers can back off and retry.
        let max_active = self.config.max_active_calls as usize;
        if max_active > 0 {
            let active_now = self.active_calls.read().len();
            if active_now >= max_active {
                warn!(
                    call_id = %call_id,
                    grant_id = %grant_id,
                    active = active_now,
                    max_active_calls = max_active,
                    "rejecting call_open: max_active_calls exceeded"
                );
                self.send_encrypted_call_exit(
                    &grant_crypto,
                    &call_id,
                    &caller_call_nonce,
                    -2,
                    Some(format!(
                        "[remote.max_active_calls_exceeded] client is at its concurrency limit \
                         ({active_now}/{max_active} active calls); retry after an in-flight call \
                         finishes"
                    )),
                    0,
                )
                .await;
                return;
            }
        }

        let call_started_at = now_millis();
        let active_call = Arc::new(ActiveCallControl::new(
            grant_id.clone(),
            caller_call_nonce.clone(),
            call_started_at,
        ));
        let accepts_stdin = command_accepts_stdin(&command);
        let has_early_stdin = self.early_call_frames.read().contains_key(&call_id);
        if has_early_stdin && !accepts_stdin {
            self.early_call_frames.write().remove(&call_id);
            self.send_encrypted_call_exit(
                &grant_crypto,
                &call_id,
                &caller_call_nonce,
                -2,
                Some(
                    "[remote.stdin_not_allowed] caller sent stdin for a command that does not accept stdin"
                        .to_string(),
                ),
                0,
            )
            .await;
            return;
        }
        let stdin_rx = accepts_stdin.then(|| active_call.prepare_stdin_channel());
        self.active_calls
            .write()
            .insert(call_id.clone(), Arc::clone(&active_call));
        if accepts_stdin {
            if let Err(error) = self.flush_early_call_frames(&call_id, &active_call).await {
                self.active_calls.write().remove(&call_id);
                let message = format!("[remote.stdin_early_buffer_rejected] {error}");
                warn!(call_id = %call_id, error = %error, "rejecting call_open after early stdin buffering failed");
                self.send_encrypted_call_exit(
                    &grant_crypto,
                    &call_id,
                    &caller_call_nonce,
                    -2,
                    Some(message),
                    0,
                )
                .await;
                return;
            }
        }

        let mut call_info = CallInfo {
            call_id: call_id.clone(),
            grant_id: grant_id.clone(),
            pairing_id: None,
            client_instance_id: self.identity.instance_id.clone(),
            caller_fingerprint,
            auth_method: self
                .local_grants
                .read()
                .get(&grant_id)
                .map(|grant| grant.auth_method)
                .unwrap_or(AuthMethod::PairCode),
            command_kind,
            status: CallStatus::Streaming,
            command_summary: command_summary_for_call,
            command: RemoteCommand {
                kind: command.kind,
                command: command.command.clone(),
                args_json: command.args_json.clone(),
                query: command.query.clone(),
                policy_id: command.policy_id.clone(),
                exec_mode: command.exec_mode,
                argv: command.argv.clone(),
                shell: command.shell.clone(),
                command_text: command.command_text.clone(),
                cwd: command.cwd.clone(),
                env: command.env.clone(),
                stdin_mode: command.stdin_mode,
                timeout_ms: command.timeout_ms,
                login: command.login,
                pty: command.pty.clone(),
                output_mode: command.output_mode,
                stream_mode: None,
                grant_id: None,
                caller_fingerprint: None,
                ssh_fingerprint: None,
                file_access: Default::default(),
                computer_use: Default::default(),
                browser_use: Default::default(),
            },
            source_ip: None,
            caller_display_name,
            payload_digest: None,
            stdout_digest: None,
            stderr_digest: None,
            exit_code: None,
            started_at: call_started_at,
            ended_at: None,
            duration_ms: None,
            bytes_in: None,
            bytes_out: None,
            ssh_key_id: self
                .local_grants
                .read()
                .get(&grant_id)
                .and_then(|grant| grant.ssh_key_id.clone()),
            ssh_key_fingerprint: self
                .local_grants
                .read()
                .get(&grant_id)
                .and_then(|grant| grant.ssh_key_fingerprint.clone()),
            policy_id: command.policy_id.clone(),
            exec_mode: command.exec_mode,
            output_mode: command.output_mode,
            pty_enabled: command.pty.as_ref().map(|pty| pty.enabled),
        };
        sanitize_call_for_history(&mut call_info);
        active_call.set_call_info(call_info.clone());
        self.persist_call_history_entry(&call_info);

        let executor = Arc::clone(&self.executor);
        let relay_client = Arc::clone(&self.relay_client);
        let instance_id = self.identity.instance_id.clone();
        let active_calls = Arc::clone(&self.active_calls);
        let active_call_for_task = Arc::clone(&active_call);
        let call_history_store = Arc::clone(&self.call_history_store);
        let call_history_relay_url = self.relay_client.base_url();
        let call_history_client_instance_id = self.identity.instance_id.clone();
        let call_history_max_records = self.config.max_records as usize;
        let call_history_retention_days = self.config.retention_days;
        let cid = call_id.clone();
        let command_kind_for_stream = command.kind;
        let call_nonce_for_task = caller_call_nonce.clone();

        let task = tokio::spawn(async move {
            if active_call_for_task.is_cancelled() {
                info!(call_id = %cid, "skip execution because call was cancelled before start");
                active_calls.write().remove(&cid);
                return;
            }

            let start = std::time::Instant::now();
            let delivery_mode = command.stream_mode.unwrap_or(FrameDeliveryMode::Dual);
            let emit_legacy_frame = matches!(
                delivery_mode,
                FrameDeliveryMode::Dual | FrameDeliveryMode::FrameOnly
            );
            let emit_stream_frame = matches!(
                delivery_mode,
                FrameDeliveryMode::Dual | FrameDeliveryMode::StreamOnly
            );
            let upload_concurrency = frame_upload_concurrency(delivery_mode);
            let upload_semaphore = Arc::new(tokio::sync::Semaphore::new(upload_concurrency));
            let upload_tasks = Arc::new(tokio::sync::Mutex::new(
                tokio::task::JoinSet::<Result<()>>::new(),
            ));

            let mut next_seq = 1u64;
            // PR B: track absolute stdout byte offset so encrypted stream_frame
            // emission carries the real head.
            let mut next_stdout_offset: u64 = 0;
            // F-08: track exact emitted frame count and rolling SHA-256 over the
            // UTF-8 chunks encrypted into `/frame` so caller can verify strict
            // ordering and completeness against `exit_encrypted`.
            let mut emitted_stdout_hasher = ring::digest::Context::new(&SHA256);
            let mut emitted_stream_hasher = ring::digest::Context::new(&SHA256);
            // PR #4c-2: register a session in the global ring so tee/resume can work.
            let _session_registered = session_ring::register_session_str(&cid);

            let exec_result = Box::pin(executor.execute_with_stdout_sink(
                &command,
                stdin_rx,
                |chunk| {
                    let relay_client = Arc::clone(&relay_client);
                    let cid = cid.clone();
                    let call_nonce = call_nonce_for_task.clone();
                    let instance_id = instance_id.clone();
                    let grant_crypto = grant_crypto.clone();
                    let upload_semaphore = Arc::clone(&upload_semaphore);
                    let upload_tasks = Arc::clone(&upload_tasks);
                    let seq = next_seq;
                    next_seq += 1;
                    let offset_for_stream = next_stdout_offset;
                    next_stdout_offset = next_stdout_offset.saturating_add(chunk.len() as u64);
                    // PR #4c-2: mirror stdout bytes into the session ring in arrival order.
                    session_ring::tee_stdout_str(&cid, &chunk);
                    let chunk_utf8 = if emit_legacy_frame {
                        let utf8 = String::from_utf8_lossy(&chunk).into_owned();
                        emitted_stdout_hasher.update(utf8.as_bytes());
                        Some(utf8)
                    } else {
                        None
                    };
                    if emit_stream_frame {
                        emitted_stream_hasher.update(&chunk);
                    }

                    Box::pin(async move {
                        let upload_fut = async move {
                            let emit_ctx = FrameEmitContext {
                                relay_client: &relay_client,
                                grant_crypto: &grant_crypto,
                                call_id: &cid,
                                call_nonce: &call_nonce,
                                instance_id: &instance_id,
                            };
                            match delivery_mode {
                                FrameDeliveryMode::FrameOnly => {
                                    Self::post_encrypted_legacy_frame(
                                        &emit_ctx,
                                        seq,
                                        chunk_utf8.unwrap_or_default(),
                                    )
                                    .await
                                }
                                FrameDeliveryMode::StreamOnly => {
                                    Self::post_encrypted_stream_frame(
                                        &emit_ctx,
                                        seq,
                                        offset_for_stream,
                                        &chunk,
                                    )
                                    .await
                                }
                                FrameDeliveryMode::Dual => {
                                    let legacy_fut = Self::post_encrypted_legacy_frame(
                                        &emit_ctx,
                                        seq,
                                        chunk_utf8.unwrap_or_default(),
                                    );
                                    let stream_fut = Self::post_encrypted_stream_frame(
                                        &emit_ctx,
                                        seq,
                                        offset_for_stream,
                                        &chunk,
                                    );
                                    let (legacy_result, stream_result) =
                                        tokio::join!(legacy_fut, stream_fut);
                                    if let Err(err) = stream_result {
                                        tracing::debug!(
                                            call_id = %cid,
                                            ?err,
                                            "parallel encrypted stream_frame emit failed"
                                        );
                                    }
                                    legacy_result
                                }
                            }
                        };

                        if upload_concurrency <= 1 {
                            return upload_fut.await;
                        }
                        drain_completed_frame_uploads(&upload_tasks).await?;
                        let permit = upload_semaphore.acquire_owned().await.map_err(|_| {
                            BifrostError::Network("frame upload semaphore closed".to_string())
                        })?;
                        upload_tasks.lock().await.spawn(async move {
                            let _permit = permit;
                            upload_fut.await
                        });
                        Ok(())
                    })
                        as std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>>
                },
            ))
            .await;

            let result = match exec_result {
                Ok(response) => match finish_frame_uploads(&upload_tasks).await {
                    Ok(()) => Ok(response),
                    Err(err) => Err(err),
                },
                Err(err) => {
                    upload_tasks.lock().await.abort_all();
                    Err(err)
                }
            };
            let duration_ms = start.elapsed().as_millis() as u64;
            let total_frames = if emit_legacy_frame {
                next_seq.saturating_sub(1)
            } else {
                0
            };
            let emitted_stream_sha256: String = emitted_stream_hasher
                .finish()
                .as_ref()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            let emitted_stdout_sha256: String = if emit_legacy_frame {
                emitted_stdout_hasher
                    .finish()
                    .as_ref()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect()
            } else {
                emitted_stream_sha256.clone()
            };

            match result {
                Ok(response) => {
                    // PR #4c-2: finalize the session ring for successful exit.
                    session_ring::finalize_session_str(
                        &cid,
                        super::session_ring::SessionStatus::Done {
                            exit_code: response.exit_code,
                        },
                    );
                    if active_call_for_task.is_cancelled() {
                        info!(call_id = %cid, "skip completion update because call was cancelled");
                        active_calls.write().remove(&cid);
                        return;
                    }
                    let stderr_sha256 = response
                        .stderr_sha256_full
                        .clone()
                        .or_else(|| response.stderr.as_deref().map(|s| sha256_hex(s.as_bytes())));
                    let exit_encrypted = match Self::encrypt_call_exit(
                        &grant_crypto,
                        &cid,
                        &call_nonce_for_task,
                        response.exit_code,
                        Some(duration_ms),
                        response.stderr.clone(),
                        total_frames,
                        emitted_stdout_sha256.clone(),
                        stderr_sha256,
                    ) {
                        Ok(payload) => Some(payload),
                        Err(error) => {
                            // PR #4c-2: finalize the session ring for failure.
                            session_ring::finalize_session_str(
                                &cid,
                                super::session_ring::SessionStatus::Failed {
                                    code: error.to_string(),
                                },
                            );
                            error!(
                                error = %error,
                                call_id = %cid,
                                "failed to encrypt call exit payload"
                            );
                            None
                        }
                    };
                    // F-02: never leak plaintext stderr or stdout/stderr digests on the
                    // outer relay request; all authoritative result fields travel inside
                    // `exit_encrypted`.
                    let exit_req = ClientCallExitRequest {
                        call_id: cid.clone(),
                        client_instance_id: instance_id.clone(),
                        exit_code: response.exit_code,
                        duration_ms: Some(duration_ms),
                        stderr: None,
                        stdout_digest: None,
                        stderr_digest: None,
                        bytes_in: Some(0),
                        bytes_out: Some(next_stdout_offset),
                        exit_encrypted,
                    };

                    let exit_fut = async {
                        if let Err(e) = relay_client.post_call_exit(&cid, &exit_req).await {
                            error!(error = %e, call_id = %cid, "failed to post call exit");
                        }
                    };
                    if emit_stream_frame {
                        let done_frame = stream_emit::build_done_frame(
                            response.exit_code,
                            next_stdout_offset,
                            response.stderr_total_bytes.unwrap_or(0),
                            emitted_stream_sha256,
                            response
                                .stderr_sha256_full
                                .clone()
                                .unwrap_or_else(|| sha256_hex(b"")),
                            duration_ms,
                            None,
                            None,
                        );
                        let done_req = Self::encrypt_call_stream_done(
                            &grant_crypto,
                            &cid,
                            &call_nonce_for_task,
                            &done_frame,
                        )
                        .ok()
                        .and_then(|done_env| serde_json::to_string(&done_env).ok())
                        .map(|frame_json| ClientCallStreamFrameRequest {
                            call_id: cid.clone(),
                            client_instance_id: instance_id.clone(),
                            frame_json,
                        });
                        let done_fut = async {
                            if let Some(stream_req) = done_req {
                                let _ = relay_client
                                    .post_call_stream_frame(&cid, &stream_req)
                                    .await
                                    .inspect_err(|error| {
                                        debug!(
                                            call_id = %cid,
                                            ?error,
                                            "failed to post encrypted terminal stream_frame"
                                        );
                                    });
                            }
                        };
                        done_fut.await;
                        exit_fut.await;
                    } else {
                        exit_fut.await;
                    }

                    info!(
                        call_id = %cid,
                        exit_code = response.exit_code,
                        duration_ms = duration_ms,
                        "remote command execution completed"
                    );
                    if let Some(updated_call) =
                        active_call_for_task.update_call_result(CallResult {
                            status: if response.exit_code == 0 {
                                CallStatus::Completed
                            } else {
                                CallStatus::Failed
                            },
                            exit_code: response.exit_code,
                            duration_ms,
                            bytes_out: Some(next_stdout_offset),
                            stdout_digest: Some(emitted_stdout_sha256),
                            stderr_digest: response.stderr_digest.clone(),
                        })
                    {
                        persist_call_history_entry(
                            &call_history_store,
                            &call_history_relay_url,
                            &call_history_client_instance_id,
                            &updated_call,
                            call_history_max_records,
                            call_history_retention_days,
                        );
                    }
                }
                Err(e) => {
                    if active_call_for_task.is_cancelled() {
                        info!(call_id = %cid, "skip failure update because call was cancelled");
                        active_calls.write().remove(&cid);
                        return;
                    }
                    worker_failed(&cid, command_kind_for_stream, duration_ms);
                    session_ring::finalize_session_str(
                        &cid,
                        super::session_ring::SessionStatus::Failed {
                            code: e.to_string(),
                        },
                    );
                    let stderr = e.to_string();
                    let stderr_sha = sha256_hex(stderr.as_bytes());
                    let exit_encrypted = match Self::encrypt_call_exit(
                        &grant_crypto,
                        &cid,
                        &call_nonce_for_task,
                        -1,
                        Some(duration_ms),
                        Some(stderr.clone()),
                        total_frames,
                        emitted_stdout_sha256,
                        Some(stderr_sha),
                    ) {
                        Ok(payload) => Some(payload),
                        Err(error) => {
                            error!(
                                error = %error,
                                call_id = %cid,
                                "failed to encrypt error exit payload"
                            );
                            None
                        }
                    };

                    let exit_req = ClientCallExitRequest {
                        call_id: cid.clone(),
                        client_instance_id: instance_id,
                        exit_code: -1,
                        duration_ms: Some(duration_ms),
                        stderr: None,
                        stdout_digest: None,
                        stderr_digest: None,
                        bytes_in: Some(0),
                        bytes_out: Some(next_stdout_offset),
                        exit_encrypted,
                    };

                    if let Err(e2) = relay_client.post_call_exit(&cid, &exit_req).await {
                        error!(error = %e2, call_id = %cid, "failed to post error call exit");
                    }
                    if let Some(updated_call) =
                        active_call_for_task.update_call_result(CallResult {
                            status: CallStatus::Failed,
                            exit_code: -1,
                            duration_ms,
                            bytes_out: None,
                            stdout_digest: None,
                            stderr_digest: None,
                        })
                    {
                        persist_call_history_entry(
                            &call_history_store,
                            &call_history_relay_url,
                            &call_history_client_instance_id,
                            &updated_call,
                            call_history_max_records,
                            call_history_retention_days,
                        );
                    }
                }
            }

            active_calls.write().remove(&cid);
        });
        *active_call.task.lock() = Some(task);
    }

    async fn handle_call_frame(&self, data: Value) {
        let call_id = data
            .get("call_id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let envelope_json = data
            .get("envelope_json")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if call_id.is_empty() || envelope_json.is_empty() {
            warn!("call_frame missing call_id or envelope_json");
            return;
        }

        let envelope = match serde_json::from_str::<EncryptedEnvelope>(envelope_json) {
            Ok(envelope) => envelope,
            Err(error) => {
                warn!(call_id = %call_id, error = %error, "failed to parse caller input frame envelope");
                return;
            }
        };
        if envelope.direction != FrameDirection::CallerToClient {
            warn!(call_id = %call_id, direction = ?envelope.direction, "rejecting call_frame with invalid direction");
            return;
        }

        let Some(active_call) = self.active_calls.read().get(&call_id).cloned() else {
            self.buffer_early_call_frame(call_id, envelope);
            return;
        };

        self.forward_call_frame_to_active_call(&call_id, &active_call, envelope)
            .await;
    }

    fn buffer_early_call_frame(&self, call_id: String, envelope: EncryptedEnvelope) {
        let now = now_millis();
        let buffered_bytes = serde_json::to_vec(&envelope)
            .map(|encoded| encoded.len())
            .unwrap_or(usize::MAX);
        let mut frames_by_call = self.early_call_frames.write();
        for pending in frames_by_call.values_mut() {
            if pending.rejected_reason.is_none()
                && pending.frames.first().is_some_and(|frame| {
                    now.saturating_sub(frame.received_at) > EARLY_CALL_FRAME_TTL_MS
                })
            {
                pending.frames.clear();
                pending.buffered_bytes = 0;
                pending.rejected_reason =
                    Some("early stdin frames expired before call_open registration".to_string());
                pending.last_updated_at = now;
            }
        }
        frames_by_call.retain(|_, pending| {
            now.saturating_sub(pending.last_updated_at) <= EARLY_CALL_FRAME_REJECTION_TTL_MS
        });
        let global_buffered_bytes = frames_by_call
            .values()
            .map(|pending| pending.buffered_bytes)
            .sum::<usize>();
        if self.early_call_frame_saturated_until.load(Ordering::SeqCst) >= now {
            if let Some(pending) = frames_by_call.get_mut(&call_id) {
                pending.frames.clear();
                pending.buffered_bytes = 0;
                pending.rejected_reason =
                    Some("global early stdin buffer was saturated; retry the call".to_string());
                pending.last_updated_at = now;
            }
            warn!(call_id = %call_id, "rejecting early call_frame while global buffer circuit breaker is active");
            return;
        }
        if !frames_by_call.contains_key(&call_id)
            && frames_by_call.len() >= MAX_EARLY_CALL_FRAME_CALLS
        {
            self.early_call_frame_saturated_until.store(
                now.saturating_add(EARLY_CALL_FRAME_REJECTION_TTL_MS),
                Ordering::SeqCst,
            );
            warn!(
                call_id = %call_id,
                "activating early call_frame circuit breaker because pending call map is full"
            );
            return;
        }
        let pending = frames_by_call.entry(call_id.clone()).or_default();
        pending.last_updated_at = now;
        if pending.rejected_reason.is_some() {
            return;
        }
        if pending.frames.len() >= MAX_EARLY_CALL_FRAMES_PER_CALL
            || buffered_bytes > MAX_EARLY_CALL_FRAME_BYTES_PER_CALL
            || pending.buffered_bytes.saturating_add(buffered_bytes)
                > MAX_EARLY_CALL_FRAME_BYTES_PER_CALL
        {
            pending.frames.clear();
            pending.buffered_bytes = 0;
            pending.rejected_reason = Some(format!(
                "early stdin exceeded per-call limit ({MAX_EARLY_CALL_FRAMES_PER_CALL} frames / {MAX_EARLY_CALL_FRAME_BYTES_PER_CALL} bytes)"
            ));
            warn!(
                call_id = %call_id,
                "rejecting early call_frame sequence because per-call byte limit was exceeded"
            );
            return;
        }
        if global_buffered_bytes.saturating_add(buffered_bytes) > MAX_EARLY_CALL_FRAME_BYTES_GLOBAL
        {
            pending.frames.clear();
            pending.buffered_bytes = 0;
            pending.rejected_reason = Some(format!(
                "early stdin exceeded global byte limit ({MAX_EARLY_CALL_FRAME_BYTES_GLOBAL} bytes)"
            ));
            self.early_call_frame_saturated_until.store(
                now.saturating_add(EARLY_CALL_FRAME_REJECTION_TTL_MS),
                Ordering::SeqCst,
            );
            warn!(call_id = %call_id, "activating early call_frame circuit breaker because global byte limit was exceeded");
            return;
        }
        pending.frames.push(PendingCallFrame {
            envelope,
            received_at: now,
        });
        pending.buffered_bytes = pending.buffered_bytes.saturating_add(buffered_bytes);
        debug!(
            call_id = %call_id,
            pending_frames = pending.frames.len(),
            pending_bytes = pending.buffered_bytes,
            "buffered early call_frame until call_open creates active call"
        );
    }

    async fn flush_early_call_frames(
        &self,
        call_id: &str,
        active_call: &Arc<ActiveCallControl>,
    ) -> Result<()> {
        let now = now_millis();
        let pending = self.early_call_frames.write().remove(call_id);
        if pending.is_none() && self.early_call_frame_saturated_until.load(Ordering::SeqCst) >= now
        {
            return Err(BifrostError::Config(
                "global early stdin buffer was saturated; retry the call".to_string(),
            ));
        }
        let Some(pending) = pending else {
            return Ok(());
        };
        if let Some(reason) = pending.rejected_reason {
            return Err(BifrostError::Config(reason));
        }
        for frame in pending.frames {
            if now.saturating_sub(frame.received_at) > EARLY_CALL_FRAME_TTL_MS {
                return Err(BifrostError::Config(
                    "early stdin frames expired before call_open registration".to_string(),
                ));
            }
            self.forward_call_frame_to_active_call(call_id, active_call, frame.envelope)
                .await;
        }
        Ok(())
    }

    async fn forward_call_frame_to_active_call(
        &self,
        call_id: &str,
        active_call: &Arc<ActiveCallControl>,
        envelope: EncryptedEnvelope,
    ) {
        let Some(grant_crypto) = self.get_grant_crypto(&active_call.grant_id) else {
            warn!(call_id = %call_id, grant_id = %active_call.grant_id, "missing grant crypto for call_frame");
            return;
        };

        let subkey = match derive_call_subkey_v3(
            &grant_crypto.shared_secret,
            call_id,
            &active_call.caller_call_nonce,
            &grant_crypto.caller_ephemeral_pub,
            &grant_crypto.client_ephemeral_pub,
            &grant_crypto.caller_long_term_fp,
            &grant_crypto.peer_binding_fp,
            CallSubkeyPurpose::CallerToClientStdin,
        ) {
            Ok(key) => key,
            Err(error) => {
                warn!(call_id = %call_id, error = %error, "failed to derive v3 call_frame stdin subkey");
                return;
            }
        };
        let payload = EncryptedPayload {
            version: envelope.version,
            nonce: envelope.nonce,
            ciphertext: envelope.ciphertext,
            tag: envelope.tag,
            aad: envelope.aad,
        };
        let expected_aad = build_call_frame_aad_v3(
            call_id,
            envelope.seq,
            FrameDirection::CallerToClient,
            "stdin",
        );
        let frame = match decrypt_call_payload_v3::<CallerInputFramePayload>(
            &payload,
            &subkey,
            &expected_aad,
        ) {
            Ok(frame) => frame,
            Err(error) => {
                warn!(call_id = %call_id, seq = envelope.seq, error = %error, "failed to authenticate/decrypt v3 caller input frame");
                return;
            }
        };
        let bytes = if !frame.data_b64.is_empty() {
            match base64::engine::general_purpose::STANDARD.decode(frame.data_b64.as_bytes()) {
                Ok(bytes) => bytes,
                Err(error) => {
                    warn!(call_id = %call_id, error = %error, "failed to decode caller input frame data_b64");
                    return;
                }
            }
        } else {
            frame.data.unwrap_or_default().into_bytes()
        };
        let ready_chunks = match active_call.push_inbound_stdin(envelope.seq, bytes) {
            Ok(chunks) => chunks,
            Err(error) => {
                warn!(
                    call_id = %call_id,
                    seq = envelope.seq,
                    error = %error,
                    "rejecting replayed or out-of-order caller input frame"
                );
                return;
            }
        };
        for chunk in ready_chunks {
            if chunk.is_empty() {
                continue;
            }
            if let Err(error) = active_call.send_stdin(chunk).await {
                warn!(call_id = %call_id, error = %error, "failed to forward call_frame stdin");
            }
        }
    }

    fn decrypt_call_command(
        &self,
        grant_id: &str,
        call_id: &str,
        command_kind: CommandKind,
        payload: &EncryptedPayload,
    ) -> Result<super::types::DecryptedOpenCallV3> {
        let crypto = self.get_grant_crypto(grant_id).ok_or_else(|| {
            BifrostError::Config(
                "missing grant shared secret for encrypted remote command; reconnect is required"
                    .to_string(),
            )
        })?;

        let now = now_millis();
        // Fast replay pre-check before AEAD open.
        let raw_nonce_key = format!("nonce:{grant_id}:{}", payload.nonce.trim());
        let call_id_key = format!("cid:{call_id}");
        {
            let mut cache = self.seen_open_calls.lock();
            if cache.contains_fresh(&call_id_key, now) || cache.contains_fresh(&raw_nonce_key, now)
            {
                return Err(BifrostError::Config(
                    "replayed encrypted open_call command rejected".to_string(),
                ));
            }
        }

        let mut decrypted = decrypt_open_call_command_v3(
            payload,
            &crypto.shared_secret,
            &crypto.caller_ephemeral_pub,
            &crypto.client_ephemeral_pub,
            &self.identity.instance_id,
            command_kind,
            &crypto.caller_long_term_fp,
            &crypto.peer_binding_fp,
            now,
        )?;
        let canonical_nonce_b64 =
            base64::engine::general_purpose::STANDARD.encode(decrypted.nonce_bytes);
        let canonical_nonce_key = format!("nonce:{grant_id}:{canonical_nonce_b64}");
        let caller_nonce_key = format!("cnonce:{grant_id}:{}", decrypted.caller_call_nonce);
        // Record in replay cache ONLY after AEAD authentication succeeds so
        // unauthenticated packets cannot pollute the cache. Using canonical
        // base64 of the decoded 12-byte nonce blocks non-canonical encoding bypasses.
        self.seen_open_calls
            .lock()
            .record_all(&[call_id_key, canonical_nonce_key, caller_nonce_key], now)?;

        if decrypted.command.command.is_empty() {
            decrypted.command.command = decrypted.command.kind.as_str().to_string();
        }
        Ok(decrypted)
    }

    fn encrypt_call_frame(
        crypto: &GrantCryptoMaterial,
        call_id: &str,
        caller_call_nonce: &str,
        seq: u64,
        chunk: String,
    ) -> Result<EncryptedEnvelope> {
        let subkey = derive_call_subkey_v3(
            &crypto.shared_secret,
            call_id,
            caller_call_nonce,
            &crypto.caller_ephemeral_pub,
            &crypto.client_ephemeral_pub,
            &crypto.caller_long_term_fp,
            &crypto.peer_binding_fp,
            CallSubkeyPurpose::ClientToCallerStdout,
        )?;
        let aad = build_call_frame_aad_v3(call_id, seq, FrameDirection::ClientToCaller, "stdout");
        let payload =
            encrypt_call_payload_v3(&serde_json::json!({ "chunk": chunk }), &subkey, &aad)?;

        Ok(EncryptedEnvelope {
            version: payload.version,
            call_id: call_id.to_string(),
            seq,
            direction: FrameDirection::ClientToCaller,
            nonce: payload.nonce,
            ciphertext: payload.ciphertext,
            tag: payload.tag,
            aad: payload.aad,
        })
    }

    async fn post_encrypted_legacy_frame(
        ctx: &FrameEmitContext<'_>,
        seq: u64,
        chunk_utf8: String,
    ) -> Result<()> {
        let envelope = Self::encrypt_call_frame(
            ctx.grant_crypto,
            ctx.call_id,
            ctx.call_nonce,
            seq,
            chunk_utf8,
        )?;
        let envelope_json = serde_json::to_string(&envelope).unwrap_or_default();
        let frame_req = ClientCallFrameRequest {
            call_id: ctx.call_id.to_string(),
            client_instance_id: ctx.instance_id.to_string(),
            envelope_json,
        };
        ctx.relay_client
            .post_call_frame(ctx.call_id, &frame_req)
            .await
    }

    async fn post_encrypted_stream_frame(
        ctx: &FrameEmitContext<'_>,
        seq: u64,
        offset: u64,
        chunk: &[u8],
    ) -> Result<()> {
        // F-02: /stream-frame MUST be AEAD-encrypted under the dedicated
        // ClientToCallerStreamFrame v3 subkey — never transmit plaintext stdout.
        let stream_frame = stream_emit::build_stdout_frame(seq, offset, chunk);
        let env = Self::encrypt_call_stream_frame(
            ctx.grant_crypto,
            ctx.call_id,
            ctx.call_nonce,
            seq,
            &stream_frame,
        )?;
        let frame_json = serde_json::to_string(&env)
            .map_err(|e| BifrostError::Config(format!("serialize encrypted stream frame: {e}")))?;
        let stream_req = ClientCallStreamFrameRequest {
            call_id: ctx.call_id.to_string(),
            client_instance_id: ctx.instance_id.to_string(),
            frame_json,
        };
        ctx.relay_client
            .post_call_stream_frame(ctx.call_id, &stream_req)
            .await
    }

    fn encrypt_call_stream_frame(
        crypto: &GrantCryptoMaterial,
        call_id: &str,
        caller_call_nonce: &str,
        seq: u64,
        frame: &StreamFrame,
    ) -> Result<EncryptedEnvelope> {
        let subkey = derive_call_subkey_v3(
            &crypto.shared_secret,
            call_id,
            caller_call_nonce,
            &crypto.caller_ephemeral_pub,
            &crypto.client_ephemeral_pub,
            &crypto.caller_long_term_fp,
            &crypto.peer_binding_fp,
            CallSubkeyPurpose::ClientToCallerStreamFrame,
        )?;
        let aad =
            build_call_frame_aad_v3(call_id, seq, FrameDirection::ClientToCaller, "stream_frame");
        let payload = encrypt_call_payload_v3(frame, &subkey, &aad)?;
        Ok(EncryptedEnvelope {
            version: payload.version,
            call_id: call_id.to_string(),
            seq,
            direction: FrameDirection::ClientToCaller,
            nonce: payload.nonce,
            ciphertext: payload.ciphertext,
            tag: payload.tag,
            aad: payload.aad,
        })
    }

    fn encrypt_call_stream_done(
        crypto: &GrantCryptoMaterial,
        call_id: &str,
        caller_call_nonce: &str,
        done_frame: &StreamFrame,
    ) -> Result<EncryptedEnvelope> {
        let subkey = derive_call_subkey_v3(
            &crypto.shared_secret,
            call_id,
            caller_call_nonce,
            &crypto.caller_ephemeral_pub,
            &crypto.client_ephemeral_pub,
            &crypto.caller_long_term_fp,
            &crypto.peer_binding_fp,
            CallSubkeyPurpose::ClientToCallerStreamFrame,
        )?;
        let aad =
            build_call_frame_aad_v3(call_id, 0, FrameDirection::ClientToCaller, "stream_done");
        let payload = encrypt_call_payload_v3(done_frame, &subkey, &aad)?;
        Ok(EncryptedEnvelope {
            version: payload.version,
            call_id: call_id.to_string(),
            seq: 0,
            direction: FrameDirection::ClientToCaller,
            nonce: payload.nonce,
            ciphertext: payload.ciphertext,
            tag: payload.tag,
            aad: payload.aad,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn encrypt_call_exit(
        crypto: &GrantCryptoMaterial,
        call_id: &str,
        caller_call_nonce: &str,
        exit_code: i32,
        duration_ms: Option<u64>,
        stderr: Option<String>,
        total_frames: u64,
        stdout_sha256: String,
        stderr_sha256: Option<String>,
    ) -> Result<EncryptedPayload> {
        let subkey = derive_call_subkey_v3(
            &crypto.shared_secret,
            call_id,
            caller_call_nonce,
            &crypto.caller_ephemeral_pub,
            &crypto.client_ephemeral_pub,
            &crypto.caller_long_term_fp,
            &crypto.peer_binding_fp,
            CallSubkeyPurpose::ClientToCallerExit,
        )?;
        let aad = build_call_frame_aad_v3(call_id, 0, FrameDirection::ClientToCaller, "exit");
        encrypt_call_payload_v3(
            &serde_json::json!({
                "exit_code": exit_code,
                "duration_ms": duration_ms,
                "stderr": stderr,
                "total_frames": total_frames,
                "stdout_sha256": stdout_sha256,
                "stderr_sha256": stderr_sha256,
                "stdout_digest": stdout_sha256,
                "stderr_digest": stderr_sha256,
            }),
            &subkey,
            &aad,
        )
    }

    async fn send_encrypted_call_exit(
        &self,
        crypto: &GrantCryptoMaterial,
        call_id: &str,
        caller_call_nonce: &str,
        exit_code: i32,
        stderr: Option<String>,
        duration_ms: u64,
    ) {
        let stderr_sha256 = stderr.as_deref().map(|s| sha256_hex(s.as_bytes()));
        let exit_encrypted = Self::encrypt_call_exit(
            crypto,
            call_id,
            caller_call_nonce,
            exit_code,
            Some(duration_ms),
            stderr,
            0,
            sha256_hex(b""),
            stderr_sha256,
        )
        .ok();
        let req = ClientCallExitRequest {
            call_id: call_id.to_string(),
            client_instance_id: self.identity.instance_id.clone(),
            exit_code,
            duration_ms: Some(duration_ms),
            stderr: None,
            stdout_digest: None,
            stderr_digest: None,
            bytes_in: Some(0),
            bytes_out: Some(0),
            exit_encrypted,
        };
        if let Err(e) = self.relay_client.post_call_exit(call_id, &req).await {
            error!(error = %e, call_id = %call_id, "failed to send encrypted call exit");
        }
    }

    async fn send_call_exit(
        &self,
        call_id: &str,
        exit_code: i32,
        stderr: Option<String>,
        stdout_digest: Option<String>,
        stderr_digest: Option<String>,
        duration_ms: u64,
    ) {
        let req = ClientCallExitRequest {
            call_id: call_id.to_string(),
            client_instance_id: self.identity.instance_id.clone(),
            exit_code,
            duration_ms: Some(duration_ms),
            stderr,
            stdout_digest,
            stderr_digest,
            bytes_in: Some(0),
            bytes_out: Some(0),
            exit_encrypted: None,
        };

        if let Err(e) = self.relay_client.post_call_exit(call_id, &req).await {
            error!(error = %e, call_id = %call_id, "failed to send call exit");
        }
    }

    async fn sleep_with_shutdown_check(&self, delay_ms: u64) {
        let sleep_fut = tokio::time::sleep(Duration::from_millis(delay_ms));
        tokio::pin!(sleep_fut);

        tokio::select! {
            _ = &mut sleep_fut => {}
            _ = self.reconnect_notify.notified() => {
                info!("reconnect signal received, waking up immediately");
            }
        }
    }

    fn persist_call_history_entry(&self, call: &CallInfo) {
        persist_call_history_entry(
            &self.call_history_store,
            &self.relay_client.base_url(),
            &self.identity.instance_id,
            call,
            self.config.max_records as usize,
            self.config.retention_days,
        );
    }

    fn apply_cancelled_call(&self, call_id: &str) {
        let active_call = self.active_calls.write().remove(call_id);
        if let Some(active_call) = active_call {
            active_call.mark_cancelled();
            active_call.abort_task();
            let duration_ms = now_millis().saturating_sub(active_call.started_at);
            if let Some(updated_call) = active_call.mark_call_cancelled(duration_ms) {
                self.persist_call_history_entry(&updated_call);
            }
            info!(
                call_id = %call_id,
                grant_id = %active_call.grant_id,
                "remote call marked cancelled"
            );
        } else {
            match self.get_call(call_id) {
                Some(mut call) => {
                    call.status = CallStatus::Cancelled;
                    call.exit_code = Some(130);
                    call.duration_ms = Some(now_millis().saturating_sub(call.started_at));
                    call.ended_at = Some(now_millis());
                    self.persist_call_history_entry(&call);
                }
                None => {
                    debug!(call_id = %call_id, "cancel reconcile received before call history existed");
                }
            }
        }
    }
}

fn generate_pair_code() -> String {
    let mut rng = rand::rng();
    let code: u32 = rng.random_range(0..10u32.pow(PAIR_CODE_DIGITS));
    format!("{:0>width$}", code, width = PAIR_CODE_DIGITS as usize)
}

fn pairing_request_is_alive(pairing: &TimestampedPairing, now: u64, ttl_ms: u64) -> bool {
    match pairing.request.expires_at {
        Some(expires_at) if expires_at > 0 => now < expires_at,
        _ => now.saturating_sub(pairing.received_at) < ttl_ms,
    }
}

fn parse_relay_timestamp_millis(value: &Value) -> Option<u64> {
    if let Some(ms) = value.as_u64() {
        return Some(ms);
    }
    let timestamp = value.as_str()?;
    let parsed = DateTime::parse_from_rfc3339(timestamp).ok()?;
    Some(parsed.with_timezone(&Utc).timestamp_millis().max(0) as u64)
}

struct CallResult {
    status: CallStatus,
    exit_code: i32,
    duration_ms: u64,
    bytes_out: Option<u64>,
    stdout_digest: Option<String>,
    stderr_digest: Option<String>,
}

#[cfg(test)]
fn update_call_in_history(
    history: &RwLock<VecDeque<CallInfo>>,
    call_id: &str,
    result: CallResult,
) -> bool {
    let mut h = history.write();
    if let Some(call) = h.iter_mut().rev().find(|c| c.call_id == call_id) {
        if !should_apply_call_result(call.status, result.status) {
            return false;
        }
        call.status = result.status;
        call.exit_code = Some(result.exit_code);
        call.duration_ms = Some(result.duration_ms);
        call.ended_at = Some(now_millis());
        call.bytes_out = result.bytes_out;
        call.stdout_digest = result.stdout_digest;
        call.stderr_digest = result.stderr_digest;
        return true;
    }
    false
}

fn persist_call_history_entry(
    store: &CallHistoryStore,
    relay_url: &str,
    client_instance_id: &str,
    call: &CallInfo,
    max_records: usize,
    retention_days: u32,
) {
    if let Err(error) = store.upsert(
        relay_url,
        client_instance_id,
        call,
        max_records,
        retention_days,
    ) {
        warn!(error = %error, call_id = %call.call_id, "persist remote invoke call history failed");
    }
}

fn build_call_command_summary(
    summary_value: Option<&Value>,
    command: &RemoteCommand,
    command_kind: CommandKind,
) -> CommandSummary {
    let mut summary: CommandSummary = summary_value
        .and_then(|value| serde_json::from_value(value.clone()).ok())
        .unwrap_or_default();

    let preview = summary.command_preview.trim();
    let fallback = command.summary_label().trim();
    if preview.is_empty() || (preview == command_kind.as_str() && !fallback.is_empty()) {
        summary.command_preview = if fallback.is_empty() {
            command_kind.as_str().to_string()
        } else {
            fallback.to_string()
        };
    }

    let has_masked_args = summary
        .masked_args_json
        .as_deref()
        .map(str::trim)
        .is_some_and(|value| !value.is_empty());
    if !has_masked_args {
        summary.masked_args_json = command.summary_args_json();
    }

    summary
}

#[cfg(test)]
fn find_call_started_at(history: &RwLock<VecDeque<CallInfo>>, call_id: &str) -> Option<u64> {
    history
        .read()
        .iter()
        .rev()
        .find(|c| c.call_id == call_id)
        .map(|c| c.started_at)
}

fn parse_call_status_from_relay(call: &Value) -> Option<CallStatus> {
    call.get("status")
        .and_then(|status| status.as_str())
        .and_then(|status| serde_json::from_value(Value::String(status.to_string())).ok())
}

fn should_apply_call_result(current: CallStatus, next: CallStatus) -> bool {
    if current == CallStatus::Cancelled && next != CallStatus::Cancelled {
        return false;
    }

    if matches!(
        current,
        CallStatus::Completed | CallStatus::Failed | CallStatus::Timeout
    ) && next == CallStatus::Cancelled
    {
        return false;
    }

    true
}

fn is_relay_unauthorized(err: &BifrostError) -> bool {
    matches!(err, BifrostError::Network(msg) if msg.contains("unauthorized"))
}

fn is_relay_stale_pairing_error(err: &BifrostError) -> bool {
    matches!(
        err,
        BifrostError::Network(msg)
            if msg.contains("pairing_expired")
                || msg.contains("pairing_not_found")
                || msg.contains("pairing_not_pending")
                || msg.contains("not found or expired")
    )
}

fn pairing_not_found_or_expired_error(pairing_id: &str) -> BifrostError {
    BifrostError::Network(format!("pairing {} not found or expired", pairing_id))
}

fn is_grant_info_dead(info: &GrantInfo, now_ms: u64) -> bool {
    if matches!(
        info.status,
        GrantStatus::Expired | GrantStatus::Consumed | GrantStatus::Removed | GrantStatus::Revoked
    ) {
        return true;
    }
    if let Some(expires_at) = info.expires_at {
        if expires_at > 0 && expires_at < now_ms {
            return true;
        }
    }
    false
}

fn grant_activity_at(info: &GrantInfo) -> u64 {
    [
        Some(info.first_authorized_at),
        info.last_used_at,
        info.last_command_at,
    ]
    .into_iter()
    .flatten()
    .max()
    .unwrap_or(info.first_authorized_at)
}

fn is_grant_info_stale(info: &GrantInfo, now_ms: u64) -> bool {
    now_ms.saturating_sub(grant_activity_at(info)) > STALE_GRANT_RETENTION_MS
}

fn should_purge_relay_orphan_grant(info: &GrantInfo, now_ms: u64) -> bool {
    if info.auth_method == AuthMethod::SshPublickey
        && info.status == GrantStatus::Active
        && now_ms.saturating_sub(info.first_authorized_at) <= RECENT_SSH_GRANT_RECONCILE_GRACE_MS
    {
        return false;
    }
    true
}

fn validate_grant_for_call(
    grants: &mut HashMap<String, GrantInfo>,
    grant_id: &str,
    now: u64,
) -> Option<String> {
    match grants.get_mut(grant_id) {
        None => Some("grant not found in local_grants".to_string()),
        Some(grant) => {
            if is_grant_info_dead(grant, now) {
                Some(format!(
                    "grant is dead (status={:?}, expires_at={:?})",
                    grant.status, grant.expires_at
                ))
            } else if grant.status != GrantStatus::Active {
                Some(format!("grant status is {:?}, not Active", grant.status))
            } else if let Some(remaining) = grant.remaining_calls {
                if remaining == 0 {
                    grant.status = GrantStatus::Consumed;
                    Some("grant has no remaining calls".to_string())
                } else {
                    grant.remaining_calls = Some(remaining - 1);
                    if remaining - 1 == 0 {
                        grant.status = GrantStatus::Consumed;
                    }
                    grant.use_count += 1;
                    grant.last_command_at = Some(now);
                    grant.last_used_at = Some(now);
                    None
                }
            } else {
                grant.use_count += 1;
                grant.last_command_at = Some(now);
                grant.last_used_at = Some(now);
                None
            }
        }
    }
}

fn has_usable_grant_crypto(
    grant_crypto: &HashMap<String, GrantCryptoMaterial>,
    grant: &GrantInfo,
) -> bool {
    let Some(material) = grant_crypto.get(&grant.grant_id) else {
        return false;
    };

    if let Some(caller_ephemeral_pub) = &grant.caller_ephemeral_pub {
        if !caller_ephemeral_pub.is_empty()
            && material.caller_ephemeral_pub != *caller_ephemeral_pub
        {
            return false;
        }
    }

    if let Some(client_ephemeral_pub) = &grant.client_ephemeral_pub {
        if !client_ephemeral_pub.is_empty()
            && material.client_ephemeral_pub != *client_ephemeral_pub
        {
            return false;
        }
    }

    !material.shared_secret.is_empty()
}

fn default_query_grant_provision() -> ShellGrantProvision {
    ShellGrantProvision {
        grant_scope: GrantScope::RemoteQuery,
        file_access: FileAccessScope::None,
        policy_binding: None,
        shell_policy_set_version_snapshot: None,
        interactive_allowed: None,
        stdin_allowed: None,
    }
}

fn shell_grant_provision(
    requested_grant_scope: Option<GrantScope>,
    requested_file_access: Option<FileAccessScope>,
    requested_policy_binding: Option<Value>,
    requested_interactive_allowed: Option<bool>,
    requested_stdin_allowed: Option<bool>,
) -> Result<ShellGrantProvision> {
    let grant_scope = requested_grant_scope.unwrap_or(GrantScope::RemoteShellExec);
    // 层级模型：Shell 自动包含 File(read_write) + Query，File 包含 Query
    let file_access = requested_file_access.unwrap_or(match grant_scope {
        GrantScope::RemoteShellExec | GrantScope::RemoteShellInteractive => {
            FileAccessScope::ReadWrite
        }
        GrantScope::RemoteQuery => FileAccessScope::None,
        GrantScope::RemotePowerMgmt => FileAccessScope::None,
        GrantScope::RemoteImGateway => FileAccessScope::None,
    });

    let store = RemoteShellStore::new()?;
    let set = store.load()?;
    let has_enabled_policy = set.policies.iter().any(|policy| policy.enabled);
    if !has_enabled_policy {
        // 无 shell policy 降级为 query，file_access 也应按 query 层级决定
        let mut provision = default_query_grant_provision();
        provision.file_access = requested_file_access.unwrap_or(FileAccessScope::None);
        return Ok(provision);
    }

    if grant_scope == GrantScope::RemoteQuery {
        let mut provision = default_query_grant_provision();
        provision.file_access = file_access;
        return Ok(provision);
    }

    let policy_binding = normalize_shell_policy_binding(&set, requested_policy_binding)?;
    let interactive_allowed = requested_interactive_allowed.unwrap_or(false);
    if interactive_allowed && grant_scope != GrantScope::RemoteShellInteractive {
        return Err(BifrostError::Config(
            "interactive shell access requires grant_scope=remote_shell_interactive".to_string(),
        ));
    }

    Ok(ShellGrantProvision {
        grant_scope,
        file_access,
        policy_binding: Some(policy_binding),
        shell_policy_set_version_snapshot: Some(set.current_version()),
        interactive_allowed: Some(interactive_allowed),
        stdin_allowed: Some(requested_stdin_allowed.unwrap_or(false)),
    })
}

fn updated_shell_grant_provision(
    existing: &GrantInfo,
    requested_grant_scope: Option<GrantScope>,
    requested_file_access: Option<FileAccessScope>,
    requested_policy_binding: Option<Value>,
    requested_interactive_allowed: Option<bool>,
    requested_stdin_allowed: Option<bool>,
) -> Result<ShellGrantProvision> {
    let desired_scope = requested_grant_scope.unwrap_or(existing.grant_scope);
    // 层级模型：shell scope 自动包含 file read_write
    let file_access = requested_file_access.unwrap_or(match desired_scope {
        GrantScope::RemoteShellExec | GrantScope::RemoteShellInteractive => {
            FileAccessScope::ReadWrite
        }
        GrantScope::RemoteQuery => existing.file_access,
        GrantScope::RemotePowerMgmt => FileAccessScope::None,
        GrantScope::RemoteImGateway => FileAccessScope::None,
    });
    if desired_scope == GrantScope::RemoteQuery {
        let mut provision = default_query_grant_provision();
        provision.file_access = file_access;
        return Ok(provision);
    }

    let store = RemoteShellStore::new()?;
    let set = store.load()?;
    if !set.policies.iter().any(|policy| policy.enabled) {
        return Err(BifrostError::Config(
            "no enabled shell policy exists on this device".to_string(),
        ));
    }

    let desired_policy_binding =
        requested_policy_binding.or_else(|| existing.policy_binding.clone());
    let policy_binding = normalize_shell_policy_binding(&set, desired_policy_binding)?;
    let interactive_allowed = requested_interactive_allowed
        .or(existing.interactive_allowed)
        .unwrap_or(false);
    if interactive_allowed && desired_scope != GrantScope::RemoteShellInteractive {
        return Err(BifrostError::Config(
            "interactive shell access requires grant_scope=remote_shell_interactive".to_string(),
        ));
    }

    Ok(ShellGrantProvision {
        grant_scope: desired_scope,
        file_access,
        policy_binding: Some(policy_binding),
        shell_policy_set_version_snapshot: Some(set.current_version()),
        interactive_allowed: Some(interactive_allowed),
        stdin_allowed: Some(
            requested_stdin_allowed
                .or(existing.stdin_allowed)
                .unwrap_or(false),
        ),
    })
}

fn normalize_shell_policy_binding(
    set: &bifrost_storage::RemoteShellSet,
    binding: Option<Value>,
) -> Result<Value> {
    let enabled_policy_ids = set
        .policies
        .iter()
        .filter(|policy| policy.enabled)
        .map(|policy| policy.id.as_str())
        .collect::<Vec<_>>();

    if enabled_policy_ids.is_empty() {
        return Err(BifrostError::Config(
            "no enabled shell policy exists on this device".to_string(),
        ));
    }

    let Some(binding) = binding else {
        return Ok(json!({ "mode": "all" }));
    };

    let mode = binding
        .get("mode")
        .and_then(|value| value.as_str())
        .unwrap_or("all");
    if mode == "all" {
        return Ok(json!({ "mode": "all" }));
    }

    let Some(policy_ids) = binding.get("policy_ids").and_then(|value| value.as_array()) else {
        return Err(BifrostError::Config(
            "shell policy binding requires a non-empty policy_ids array".to_string(),
        ));
    };

    let normalized_policy_ids = policy_ids
        .iter()
        .filter_map(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();

    if normalized_policy_ids.is_empty() {
        return Err(BifrostError::Config(
            "shell policy binding requires at least one policy id".to_string(),
        ));
    }

    for policy_id in &normalized_policy_ids {
        if !enabled_policy_ids
            .iter()
            .any(|enabled| enabled == policy_id)
        {
            return Err(BifrostError::Config(format!(
                "shell policy '{}' is not enabled on this device",
                policy_id
            )));
        }
    }

    Ok(json!({
        "mode": "selected",
        "policy_ids": normalized_policy_ids,
    }))
}

fn shell_policy_binding_uses_default_ssh_key_policy(binding: Option<&Value>) -> bool {
    let Some(binding) = binding else {
        return false;
    };
    binding
        .get("policy_ids")
        .and_then(Value::as_array)
        .is_some_and(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .any(|policy_id| policy_id == DEFAULT_SSH_KEY_SHELL_POLICY_ID)
        })
}

fn command_accepts_stdin(command: &RemoteCommand) -> bool {
    command
        .stdin_mode
        .is_some_and(|mode| mode != super::types::StdinMode::None)
        || command.pty.as_ref().is_some_and(|pty| pty.enabled)
}

fn resolve_shell_command_policy_for_grant(
    command: &mut RemoteCommand,
    grants: &Arc<RwLock<HashMap<String, GrantInfo>>>,
    grant_id: &str,
    executor: &Arc<RemoteInvokeExecutor>,
) -> Option<String> {
    if command.kind != CommandKind::ShellExec {
        return None;
    }

    let grant = grants.read().get(grant_id).cloned()?;
    if grant.grant_scope == GrantScope::RemoteQuery {
        return Some("grant scope does not allow shell.exec".to_string());
    }
    if command
        .policy_id
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
    {
        return Some(
            "shell.exec caller must not specify policy_id; the target device selects policy"
                .to_string(),
        );
    }

    // A grant binds policy IDs. Re-evaluate their current rules on every call.
    match executor.select_policy_id_for_command(command, grant.policy_binding.as_ref()) {
        Ok(policy_id) => {
            command.policy_id = Some(policy_id);
            None
        }
        Err(error) => Some(error.to_string()),
    }
}

fn build_grant_crypto_material(
    caller_ephemeral_pub: &str,
    caller_long_term_fp: String,
    peer_binding_fp: String,
) -> Result<GrantCryptoMaterial> {
    let engine = base64::engine::general_purpose::STANDARD;
    let caller_public_key = engine.decode(caller_ephemeral_pub).map_err(|e| {
        BifrostError::Config(format!("invalid caller_ephemeral_pub encoding: {}", e))
    })?;
    if caller_public_key.len() != 32 {
        return Err(BifrostError::Config(format!(
            "invalid caller_ephemeral_pub length: {}",
            caller_public_key.len()
        )));
    }

    let rng = SystemRandom::new();
    let my_private = EphemeralPrivateKey::generate(&X25519, &rng)
        .map_err(|_| BifrostError::Config("generate client ephemeral key failed".to_string()))?;
    let my_public = my_private
        .compute_public_key()
        .map_err(|_| BifrostError::Config("compute client ephemeral pubkey failed".to_string()))?;
    let client_ephemeral_pub = engine.encode(my_public.as_ref());

    let peer = UnparsedPublicKey::new(&X25519, caller_public_key);
    let shared_secret = agree_ephemeral(my_private, &peer, |shared_secret| shared_secret.to_vec())
        .map_err(|_| BifrostError::Config("derive grant shared secret failed".to_string()))?;
    Ok(GrantCryptoMaterial {
        shared_secret,
        caller_ephemeral_pub: caller_ephemeral_pub.to_string(),
        client_ephemeral_pub,
        caller_long_term_fp,
        peer_binding_fp,
    })
}

fn build_grant_info_from_grant_created(
    data: &Value,
    client_instance_id: &str,
    authorized_at: u64,
) -> Option<GrantInfo> {
    let grant_id = data.get("grant_id").and_then(|v| v.as_str())?.to_string();
    let caller_fingerprint = data
        .get("caller_info")
        .and_then(|ci| ci.get("fingerprint"))
        .and_then(|v| v.as_str())
        .or_else(|| data.get("caller_fingerprint").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string();
    let caller_display_name = data
        .get("caller_info")
        .and_then(|ci| ci.get("display_name"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let grant_mode: GrantMode = data
        .get("grant_mode")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or(GrantMode::Once);
    let expires_at = data.get("expires_at").and_then(|v| v.as_u64());
    let auth_method = data
        .get("auth_method")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or(AuthMethod::PairCode);
    let ssh_key_id = data
        .get("ssh_key_id")
        .and_then(|v| v.as_str())
        .map(|value| value.to_string());
    let ssh_key_fingerprint = data
        .get("ssh_key_fingerprint")
        .and_then(|v| v.as_str())
        .map(|value| value.to_string());

    let grant_scope: GrantScope = data
        .get("grant_scope")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let file_access: FileAccessScope = data
        .get("file_access")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_else(|| FileAccessScope::default_for(grant_scope));
    let max_calls = data
        .get("max_calls")
        .and_then(|v| v.as_u64())
        .and_then(|v| u32::try_from(v).ok());
    let remaining_calls = data
        .get("remaining_calls")
        .and_then(|v| v.as_u64())
        .and_then(|v| u32::try_from(v).ok());

    Some(GrantInfo {
        grant_id,
        client_instance_id: client_instance_id.to_string(),
        caller_fingerprint,
        caller_display_name,
        label: data
            .get("caller_info")
            .and_then(|ci| ci.get("label"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| {
                data.get("label")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            }),
        grant_mode,
        grant_scope,
        file_access,
        computer_use: data
            .get("computer_use")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default(),
        browser_use: data
            .get("browser_use")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default(),
        auth_method,
        status: GrantStatus::Active,
        first_authorized_at: authorized_at,
        last_command_at: data.get("last_command_at").and_then(|v| v.as_u64()),
        expires_at,
        last_used_at: None,
        max_calls: max_calls.or(if grant_mode == GrantMode::Once {
            Some(1)
        } else {
            None
        }),
        remaining_calls: remaining_calls.or(if grant_mode == GrantMode::Once {
            Some(1)
        } else {
            None
        }),
        use_count: data.get("use_count").and_then(|v| v.as_u64()).unwrap_or(0),
        ssh_key_id,
        ssh_key_fingerprint,
        caller_ephemeral_pub: data
            .get("caller_ephemeral_pub")
            .and_then(|v| v.as_str())
            .map(|value| value.to_string()),
        client_ephemeral_pub: data
            .get("client_ephemeral_pub")
            .and_then(|v| v.as_str())
            .map(|value| value.to_string()),
        policy_binding: data.get("policy_binding").cloned(),
        shell_policy_set_version_snapshot: data
            .get("shell_policy_set_version_snapshot")
            .and_then(|v| v.as_u64()),
        interactive_allowed: data.get("interactive_allowed").and_then(|v| v.as_bool()),
        stdin_allowed: data.get("stdin_allowed").and_then(|v| v.as_bool()),
        os_version: data
            .get("caller_info")
            .and_then(|ci| ci.get("os_version"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| {
                data.get("os_version")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            }),
        arch: data
            .get("caller_info")
            .and_then(|ci| ci.get("arch"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| {
                data.get("arch")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            }),
    })
}

fn apply_stored_grant_policy(
    mut grant: GrantInfo,
    stored: Option<&StoredGrantPolicy>,
) -> GrantInfo {
    if let Some(stored) = stored {
        grant.grant_scope = stored.grant_scope;
        // Layered model migration: old persisted policies may lack file_access
        // (deserialized as None via #[serde(default)]). Route through the
        // single-source-of-truth helper so Shell* scopes auto-include file
        // read_write per the layered permission model.
        grant.file_access = if stored.file_access == FileAccessScope::None {
            FileAccessScope::default_for(stored.grant_scope)
        } else {
            stored.file_access
        };
        grant.computer_use = stored.computer_use;
        grant.browser_use = stored.browser_use;
        grant.policy_binding = stored.policy_binding.clone();
        grant.shell_policy_set_version_snapshot = stored.shell_policy_set_version_snapshot;
        grant.interactive_allowed = stored.interactive_allowed;
        grant.stdin_allowed = stored.stdin_allowed;
    }
    grant
}

fn max_optional_u64(left: Option<u64>, right: Option<u64>) -> Option<u64> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.max(right)),
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    }
}

/// Returns the strictly narrower (earlier) expiration timestamp between an
/// authoritative local expiration and a relay-reported expiration. `Some(ts)`
/// is always narrower than `None` (no expiration), so a compromised relay can
/// never turn a time-limited grant into a permanent one or extend its TTL.
fn min_narrower_expires_at(local: Option<u64>, relay: Option<u64>) -> Option<u64> {
    match (local, relay) {
        (Some(l), Some(r)) => Some(l.min(r)),
        (Some(l), None) => Some(l),
        (None, Some(r)) => Some(r),
        (None, None) => None,
    }
}

fn min_optional_u32(left: Option<u32>, right: Option<u32>) -> Option<u32> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    }
}

/// F-09: Target's local persisted grant state is authoritative. Relay updates
/// (`grant_created`, `fetch_active_grants`) may only narrow expiration/call
/// budgets or advance usage timestamps; they must NEVER extend `expires_at`,
/// upgrade `grant_mode`, escalate scopes/policies, alter pinned ephemeral keys,
/// or reactivate a non-active grant.
fn preserve_existing_grant_runtime_state(grant: &mut GrantInfo, existing: &GrantInfo) {
    grant.auth_method = existing.auth_method;
    grant.grant_mode = existing.grant_mode;
    grant.grant_scope = existing.grant_scope;
    grant.file_access = existing.file_access;
    grant.computer_use = existing.computer_use;
    grant.browser_use = existing.browser_use;
    grant.policy_binding = existing.policy_binding.clone();
    grant.shell_policy_set_version_snapshot = existing.shell_policy_set_version_snapshot;
    grant.interactive_allowed = existing.interactive_allowed;
    grant.stdin_allowed = existing.stdin_allowed;
    if !existing.caller_fingerprint.is_empty() {
        grant.caller_fingerprint = existing.caller_fingerprint.clone();
    }
    grant.first_authorized_at = existing.first_authorized_at;
    grant.expires_at = min_narrower_expires_at(existing.expires_at, grant.expires_at);
    grant.last_command_at = max_optional_u64(existing.last_command_at, grant.last_command_at);
    grant.last_used_at = max_optional_u64(existing.last_used_at, grant.last_used_at);
    grant.max_calls = min_optional_u32(existing.max_calls, grant.max_calls);
    grant.remaining_calls = min_optional_u32(existing.remaining_calls, grant.remaining_calls);
    grant.use_count = existing.use_count.max(grant.use_count);
    if existing.caller_ephemeral_pub.is_some() {
        grant.caller_ephemeral_pub = existing.caller_ephemeral_pub.clone();
    }
    if existing.client_ephemeral_pub.is_some() {
        grant.client_ephemeral_pub = existing.client_ephemeral_pub.clone();
    }
    if existing.ssh_key_id.is_some() {
        grant.ssh_key_id = existing.ssh_key_id.clone();
    }
    if existing.ssh_key_fingerprint.is_some() {
        grant.ssh_key_fingerprint = existing.ssh_key_fingerprint.clone();
    }
    if existing.status != GrantStatus::Active {
        grant.status = existing.status;
    }
}

fn repair_legacy_ssh_grant_identity(
    grant: &mut GrantInfo,
    active_ssh_key: Option<&SshKeyRecord>,
) -> bool {
    if grant.auth_method != AuthMethod::SshPublickey {
        return false;
    }
    let Some(active_ssh_key) = active_ssh_key else {
        return false;
    };
    let legacy_or_missing_fingerprint = grant
        .ssh_key_fingerprint
        .as_deref()
        .map(|fingerprint| fingerprint.is_empty() || fingerprint == grant.caller_fingerprint)
        .unwrap_or(true);
    if !legacy_or_missing_fingerprint
        || grant.ssh_key_fingerprint.as_deref() == Some(&active_ssh_key.ssh_key_fingerprint)
    {
        return false;
    }

    grant.ssh_key_id = Some(active_ssh_key.id.clone());
    grant.ssh_key_fingerprint = Some(active_ssh_key.ssh_key_fingerprint.clone());
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_invoke::file_policy_store::{
        load_raw_config, save_raw_config, GrantMatch, RawConfig, RawGrantPolicy,
    };
    use crate::remote_invoke::ssh_keys::SshKeyStatus;
    use crate::remote_invoke::types::{ShellExecMode, StdinMode};
    use crate::state::AdminState;
    use base64::Engine;
    use bifrost_command::{CanonicalQueryCommand, SearchArgs};
    use bifrost_core::file_access::FileOp;
    use bifrost_storage::{RemoteShellPolicy, RemoteShellSet, RemoteShellStore};
    use ring::agreement::EphemeralPrivateKey;
    use ring::rand::SystemRandom;
    use std::path::{Path, PathBuf};
    use tempfile::TempDir;

    #[test]
    fn test_normalize_registration_session_token_rejects_missing_or_empty() {
        assert_eq!(normalize_registration_session_token(None), None);
        assert_eq!(
            normalize_registration_session_token(Some("   \t\n".to_string())),
            None
        );
    }

    #[test]
    fn test_normalize_registration_session_token_trims_valid_token() {
        assert_eq!(
            normalize_registration_session_token(Some("  sync-token  ".to_string())),
            Some("sync-token".to_string())
        );
    }

    fn make_active_grant(grant_id: &str, mode: GrantMode) -> GrantInfo {
        GrantInfo {
            grant_id: grant_id.to_string(),
            client_instance_id: "test-instance".to_string(),
            caller_fingerprint: "test-fp".to_string(),
            caller_display_name: None,
            label: None,
            grant_mode: mode,
            grant_scope: GrantScope::RemoteQuery,
            file_access: Default::default(),
            computer_use: Default::default(),
            browser_use: Default::default(),
            auth_method: AuthMethod::PairCode,
            status: GrantStatus::Active,
            first_authorized_at: 1000,
            last_command_at: None,
            expires_at: None,
            last_used_at: None,
            max_calls: if mode == GrantMode::Once {
                Some(1)
            } else {
                None
            },
            remaining_calls: if mode == GrantMode::Once {
                Some(1)
            } else {
                None
            },
            use_count: 0,
            ssh_key_id: None,
            ssh_key_fingerprint: None,
            caller_ephemeral_pub: None,
            client_ephemeral_pub: None,
            policy_binding: None,
            shell_policy_set_version_snapshot: None,
            interactive_allowed: None,
            stdin_allowed: None,
            os_version: None,
            arch: None,
        }
    }

    fn make_active_ssh_key() -> SshKeyRecord {
        SshKeyRecord {
            id: "ssh-key-current".to_string(),
            device_code: "BF-TEST".to_string(),
            label: "mira".to_string(),
            public_key_pem: "pub".to_string(),
            ssh_key_fingerprint: "real-ssh-fingerprint".to_string(),
            grant_mode: GrantMode::Permanent,
            status: SshKeyStatus::Active,
            created_at: 1000,
            last_used_at: None,
            last_caller_info: None,
        }
    }

    #[tokio::test]
    async fn active_call_accepts_stdin_before_executor_start() {
        let active_call = ActiveCallControl::new(
            "grant-early-stdin".to_string(),
            "caller-nonce-early-stdin".to_string(),
            1000,
        );
        let mut stdin_rx = active_call.prepare_stdin_channel();

        active_call
            .send_stdin(b"early input\n".to_vec())
            .await
            .expect("pre-attached stdin sender should accept early bytes");

        let received = stdin_rx.recv().await.expect("stdin frame should be queued");
        assert_eq!(received, b"early input\n");
    }

    #[test]
    fn command_accepts_stdin_for_stdin_mode_or_pty() {
        let mut command = RemoteCommand {
            kind: CommandKind::ShellExec,
            command: "shell.exec".to_string(),
            args_json: None,
            query: None,
            policy_id: None,
            exec_mode: None,
            argv: None,
            shell: None,
            command_text: None,
            cwd: None,
            env: None,
            stdin_mode: None,
            timeout_ms: None,
            login: false,
            pty: None,
            output_mode: None,
            stream_mode: None,
            grant_id: None,
            caller_fingerprint: None,
            ssh_fingerprint: None,
            file_access: Default::default(),
            computer_use: Default::default(),
            browser_use: Default::default(),
        };

        assert!(!command_accepts_stdin(&command));
        command.stdin_mode = Some(StdinMode::Stream);
        assert!(command_accepts_stdin(&command));
        command.stdin_mode = Some(StdinMode::None);
        assert!(!command_accepts_stdin(&command));
        command.pty = Some(crate::remote_invoke::types::RemotePtyRequest {
            enabled: true,
            rows: None,
            cols: None,
        });
        assert!(command_accepts_stdin(&command));
    }

    #[test]
    fn repair_legacy_ssh_grant_identity_replaces_caller_fingerprint_with_active_key() {
        let active_key = make_active_ssh_key();
        let mut grant = make_active_grant("legacy-ssh-grant", GrantMode::Permanent);
        grant.auth_method = AuthMethod::SshPublickey;
        grant.caller_fingerprint = "caller-fp".to_string();
        grant.ssh_key_id = Some("legacy-key".to_string());
        grant.ssh_key_fingerprint = Some("caller-fp".to_string());

        assert!(repair_legacy_ssh_grant_identity(
            &mut grant,
            Some(&active_key)
        ));
        assert_eq!(grant.ssh_key_id.as_deref(), Some("ssh-key-current"));
        assert_eq!(
            grant.ssh_key_fingerprint.as_deref(),
            Some("real-ssh-fingerprint")
        );
    }

    #[test]
    fn repaired_legacy_ssh_grant_resolves_active_key_write_policy() {
        let active_key = make_active_ssh_key();
        let mut grant = make_active_grant("legacy-ssh-grant", GrantMode::Permanent);
        grant.auth_method = AuthMethod::SshPublickey;
        grant.caller_fingerprint = "caller-fp".to_string();
        grant.ssh_key_fingerprint = Some("caller-fp".to_string());

        let cfg = RawConfig {
            grants: vec![RawGrantPolicy {
                match_: GrantMatch {
                    grant_id: None,
                    caller_fingerprint: None,
                    ssh_fingerprint: Some(active_key.ssh_key_fingerprint.clone()),
                },
                grant_id: None,
                name: Some("ssh-key:mira".to_string()),
                roots: vec![PathBuf::from("/")],
                denies: Vec::new(),
                write_denies: Vec::new(),
                ops: file_policy_full_ops(),
                max_read_bytes: None,
                max_write_bytes: None,
                respect_gitignore: None,
                allow_overwrite: Some(true),
                allow_recursive_delete: Some(false),
                max_transfer_bytes: None,
                transfer_chunk_max_bytes: None,
            }],
            default: None,
        };
        let store = crate::remote_invoke::file_policy_store::FileAccessPolicyStore::from_raw(cfg);

        assert!(repair_legacy_ssh_grant_identity(
            &mut grant,
            Some(&active_key)
        ));
        let policy = store.resolve(
            &grant.grant_id,
            Some(&grant.caller_fingerprint),
            grant.ssh_key_fingerprint.as_deref(),
            Path::new("/home/testuser"),
        );
        assert!(
            policy
                .check(
                    Path::new("hello.txt"),
                    Path::new("/home/testuser"),
                    FileOp::Write
                )
                .is_ok(),
            "repaired SSH grant should inherit the active key write policy"
        );
    }

    #[test]
    fn repair_legacy_ssh_grant_identity_preserves_explicit_different_key() {
        let active_key = make_active_ssh_key();
        let mut grant = make_active_grant("other-ssh-grant", GrantMode::Permanent);
        grant.auth_method = AuthMethod::SshPublickey;
        grant.caller_fingerprint = "caller-fp".to_string();
        grant.ssh_key_fingerprint = Some("other-real-key".to_string());

        assert!(!repair_legacy_ssh_grant_identity(
            &mut grant,
            Some(&active_key)
        ));
        assert_eq!(grant.ssh_key_fingerprint.as_deref(), Some("other-real-key"));
    }

    fn setup_remote_shell_store(version: u64) -> (std::sync::MutexGuard<'static, ()>, TempDir) {
        let guard = crate::remote_invoke::remote_shell_test_guard();
        let dir = TempDir::new().expect("tempdir");
        let data_dir = dir.path().join("bifrost-data");
        std::fs::create_dir_all(&data_dir).expect("create data dir");
        bifrost_storage::set_data_dir(data_dir);
        let store = RemoteShellStore::new().expect("remote shell store");
        store
            .save(&RemoteShellSet {
                schema_version: 1,
                version,
                policies: vec![RemoteShellPolicy {
                    id: "echo-argv".to_string(),
                    name: "echo-argv".to_string(),
                    description: None,
                    enabled: true,
                    profile_id: None,
                    metadata: serde_json::json!({
                        "exec_mode": "argv_exec"
                    }),
                }],
                profiles: vec![],
            })
            .expect("save store");
        (guard, dir)
    }

    fn pwd_argv_program() -> &'static str {
        if cfg!(target_os = "windows") {
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
        } else {
            "/bin/pwd"
        }
    }

    fn echo_argv() -> Vec<String> {
        if cfg!(target_os = "windows") {
            vec![
                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".to_string(),
                "-NoProfile".to_string(),
                "-Command".to_string(),
                "[Console]::Write('hello')".to_string(),
            ]
        } else {
            vec!["/bin/echo".to_string(), "hello".to_string()]
        }
    }

    fn echo_argv_program() -> &'static str {
        if cfg!(target_os = "windows") {
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
        } else {
            "/bin/echo"
        }
    }

    #[test]
    fn remove_grant_policy_removes_exact_file_access_policy_but_keeps_fingerprint_policy() {
        let _guard = crate::remote_invoke::remote_shell_test_guard();
        let dir = TempDir::new().expect("tempdir");
        let data_dir = dir.path().join("bifrost-data");
        std::fs::create_dir_all(&data_dir).expect("create data dir");
        bifrost_storage::set_data_dir(data_dir.clone());

        save_raw_config(&RawConfig {
            grants: vec![
                RawGrantPolicy {
                    match_: GrantMatch {
                        grant_id: Some("grant-deleted".to_string()),
                        ..Default::default()
                    },
                    name: Some("exact-grant".to_string()),
                    roots: vec![data_dir.clone()],
                    ops: vec![FileOp::Read],
                    ..Default::default()
                },
                RawGrantPolicy {
                    match_: GrantMatch {
                        ssh_fingerprint: Some("ssh-fp".to_string()),
                        ..Default::default()
                    },
                    name: Some("ssh-default".to_string()),
                    roots: vec![data_dir],
                    ops: vec![FileOp::Read],
                    ..Default::default()
                },
            ],
            default: None,
        })
        .expect("save file access config");

        let worker = RemoteInvokeWorker::new(
            RemoteInvokeConfig::default(),
            Identity::load_or_create(dir.path()).expect("identity"),
            None,
            Arc::new(AdminState::new(0)),
            "127.0.0.1",
            0,
        );

        worker.remove_grant_policy("grant-deleted");

        let cfg = load_raw_config();
        assert_eq!(cfg.grants.len(), 1);
        assert_eq!(cfg.grants[0].name.as_deref(), Some("ssh-default"));
        assert_eq!(
            cfg.grants[0].match_.ssh_fingerprint.as_deref(),
            Some("ssh-fp")
        );
        assert!(cfg
            .grants
            .iter()
            .all(
                |policy| policy.match_.grant_id.as_deref() != Some("grant-deleted")
                    && policy.grant_id.as_deref() != Some("grant-deleted")
            ));
    }

    #[test]
    fn remote_invoke_worker_reads_call_history_only_on_demand() {
        let _guard = crate::remote_invoke::remote_shell_test_guard();
        let dir = TempDir::new().expect("tempdir");
        let data_dir = dir.path().join("bifrost-data");
        std::fs::create_dir_all(&data_dir).expect("create data dir");
        bifrost_storage::set_data_dir(data_dir.clone());

        let identity = Identity::load_or_create(dir.path()).expect("identity");
        let config = RemoteInvokeConfig::default();
        let store = CallHistoryStore::new(&data_dir);
        let mut persisted_call = make_call_info("persisted-call");
        persisted_call.started_at = now_millis();
        store
            .upsert(
                &config.relay_url,
                &identity.instance_id,
                &persisted_call,
                config.max_records as usize,
                config.retention_days,
            )
            .expect("persist call history");
        let log_path = store.client_log_path(&config.relay_url, &identity.instance_id);
        let before_metadata = std::fs::metadata(&log_path).expect("history log metadata");

        let worker = RemoteInvokeWorker::new(
            config,
            identity,
            None,
            Arc::new(AdminState::new(0)),
            "127.0.0.1",
            0,
        );

        let after_new_metadata = std::fs::metadata(&log_path).expect("history log metadata");
        assert_eq!(before_metadata.len(), after_new_metadata.len());

        let calls = worker.list_calls();

        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].call_id, "persisted-call");
    }

    #[test]
    fn test_validate_grant_rejects_missing_grant() {
        let mut grants = HashMap::new();
        let result = validate_grant_for_call(&mut grants, "nonexistent", 5000);
        assert!(result.is_some());
        assert!(result.unwrap().contains("not found"));
    }

    #[test]
    fn test_validate_grant_accepts_active_permanent() {
        let mut grants = HashMap::new();
        grants.insert(
            "g1".to_string(),
            make_active_grant("g1", GrantMode::Permanent),
        );
        let result = validate_grant_for_call(&mut grants, "g1", 5000);
        assert!(result.is_none());
        assert_eq!(grants["g1"].last_command_at, Some(5000));
        assert_eq!(grants["g1"].last_used_at, Some(5000));
    }

    #[test]
    fn test_validate_grant_accepts_once_and_consumes() {
        let mut grants = HashMap::new();
        grants.insert("g1".to_string(), make_active_grant("g1", GrantMode::Once));
        assert_eq!(grants["g1"].remaining_calls, Some(1));

        let result = validate_grant_for_call(&mut grants, "g1", 5000);
        assert!(result.is_none());
        assert_eq!(grants["g1"].remaining_calls, Some(0));
        assert_eq!(grants["g1"].status, GrantStatus::Consumed);
        assert_eq!(grants["g1"].last_command_at, Some(5000));
        assert_eq!(grants["g1"].last_used_at, Some(5000));
    }

    #[test]
    fn test_validate_grant_rejects_consumed_once() {
        let mut grants = HashMap::new();
        let mut grant = make_active_grant("g1", GrantMode::Once);
        grant.remaining_calls = Some(0);
        grant.status = GrantStatus::Active;
        grants.insert("g1".to_string(), grant);

        let result = validate_grant_for_call(&mut grants, "g1", 5000);
        assert!(result.is_some());
        assert!(result.unwrap().contains("no remaining calls"));
        assert_eq!(grants["g1"].status, GrantStatus::Consumed);
    }

    #[test]
    fn test_validate_grant_rejects_expired() {
        let mut grants = HashMap::new();
        let mut grant = make_active_grant("g1", GrantMode::ThirtyMinutes);
        grant.expires_at = Some(3000);
        grants.insert("g1".to_string(), grant);

        let result = validate_grant_for_call(&mut grants, "g1", 5000);
        assert!(result.is_some());
        assert!(result.unwrap().contains("dead"));
    }

    #[test]
    fn test_validate_grant_rejects_revoked() {
        let mut grants = HashMap::new();
        let mut grant = make_active_grant("g1", GrantMode::Permanent);
        grant.status = GrantStatus::Revoked;
        grants.insert("g1".to_string(), grant);

        let result = validate_grant_for_call(&mut grants, "g1", 5000);
        assert!(result.is_some());
        assert!(result.unwrap().contains("dead"));
    }

    #[test]
    fn test_validate_grant_accepts_not_yet_expired() {
        let mut grants = HashMap::new();
        let mut grant = make_active_grant("g1", GrantMode::OneHour);
        grant.expires_at = Some(10000);
        grants.insert("g1".to_string(), grant);

        let result = validate_grant_for_call(&mut grants, "g1", 5000);
        assert!(result.is_none());
    }

    #[test]
    fn test_is_grant_info_dead_expired_status() {
        let grant = GrantInfo {
            status: GrantStatus::Expired,
            ..make_active_grant("g", GrantMode::Permanent)
        };
        assert!(is_grant_info_dead(&grant, 0));
    }

    #[test]
    fn test_is_grant_info_dead_time_expired() {
        let mut grant = make_active_grant("g", GrantMode::ThirtyMinutes);
        grant.expires_at = Some(1000);
        assert!(is_grant_info_dead(&grant, 2000));
        assert!(!is_grant_info_dead(&grant, 500));
    }

    #[test]
    fn test_build_grant_info_from_grant_created_accepts_minimal_payload() {
        let payload = serde_json::json!({
            "grant_id": "grant-1",
            "caller_fingerprint": "caller-fp",
            "grant_mode": "permanent",
        });

        let grant = build_grant_info_from_grant_created(&payload, "client-a", 1234)
            .expect("grant should parse");

        assert_eq!(grant.grant_id, "grant-1");
        assert_eq!(grant.client_instance_id, "client-a");
        assert_eq!(grant.caller_fingerprint, "caller-fp");
        assert_eq!(grant.grant_mode, GrantMode::Permanent);
        assert_eq!(grant.first_authorized_at, 1234);
        assert_eq!(grant.max_calls, None);
        assert_eq!(grant.remaining_calls, None);
    }

    #[test]
    fn test_build_grant_info_from_grant_created_prefers_nested_caller_info() {
        let payload = serde_json::json!({
            "grant_id": "grant-2",
            "caller_fingerprint": "outer-fp",
            "caller_info": {
                "fingerprint": "nested-fp",
                "display_name": "caller-name"
            },
            "grant_mode": "once",
            "expires_at": 9999
        });

        let grant = build_grant_info_from_grant_created(&payload, "client-b", 5678)
            .expect("grant should parse");

        assert_eq!(grant.caller_fingerprint, "nested-fp");
        assert_eq!(grant.caller_display_name.as_deref(), Some("caller-name"));
        assert_eq!(grant.grant_mode, GrantMode::Once);
        assert_eq!(grant.expires_at, Some(9999));
        assert_eq!(grant.max_calls, Some(1));
        assert_eq!(grant.remaining_calls, Some(1));
    }

    #[test]
    fn test_build_grant_info_from_grant_created_preserves_relay_call_budget() {
        let payload = serde_json::json!({
            "grant_id": "grant-budget",
            "caller_fingerprint": "caller-fp",
            "grant_mode": "once",
            "max_calls": 1000,
            "remaining_calls": 997
        });

        let grant = build_grant_info_from_grant_created(&payload, "client-budget", 5678)
            .expect("grant should parse");

        assert_eq!(grant.grant_mode, GrantMode::Once);
        assert_eq!(grant.max_calls, Some(1000));
        assert_eq!(grant.remaining_calls, Some(997));
    }

    #[test]
    fn test_build_grant_info_from_grant_created_rejects_missing_grant_id() {
        let payload = serde_json::json!({
            "caller_fingerprint": "caller-fp",
            "grant_mode": "once"
        });

        assert!(build_grant_info_from_grant_created(&payload, "client-c", 42).is_none());
    }

    #[test]
    fn test_preserve_existing_grant_runtime_state_keeps_first_authorized_at_stable() {
        let mut existing = make_active_grant("grant-time", GrantMode::Permanent);
        existing.first_authorized_at = 1777557672411;
        existing.last_command_at = Some(1777557673000);
        existing.last_used_at = Some(1777557673000);
        existing.max_calls = Some(1);
        existing.remaining_calls = Some(0);
        existing.use_count = 3;

        let mut rebuilt = make_active_grant("grant-time", GrantMode::Permanent);
        rebuilt.first_authorized_at = 1777557672410;
        rebuilt.last_command_at = Some(1777557672999);
        rebuilt.last_used_at = None;
        rebuilt.max_calls = None;
        rebuilt.remaining_calls = Some(1);
        rebuilt.use_count = 1;

        preserve_existing_grant_runtime_state(&mut rebuilt, &existing);

        assert_eq!(rebuilt.first_authorized_at, existing.first_authorized_at);
        assert_eq!(rebuilt.last_command_at, existing.last_command_at);
        assert_eq!(rebuilt.last_used_at, existing.last_used_at);
        assert_eq!(rebuilt.max_calls, existing.max_calls);
        assert_eq!(rebuilt.remaining_calls, existing.remaining_calls);
        assert_eq!(rebuilt.use_count, existing.use_count);
    }

    #[test]
    fn test_preserve_existing_grant_runtime_state_keeps_transport_identity_when_sync_omits_it() {
        let mut existing = make_active_grant("grant-crypto", GrantMode::Permanent);
        existing.auth_method = AuthMethod::SshPublickey;
        existing.ssh_key_id = Some("ssh-key-current".to_string());
        existing.ssh_key_fingerprint = Some("ssh-fingerprint-current".to_string());
        existing.caller_ephemeral_pub = Some("caller-ephemeral-current".to_string());
        existing.client_ephemeral_pub = Some("client-ephemeral-current".to_string());

        let mut rebuilt = make_active_grant("grant-crypto", GrantMode::Permanent);
        rebuilt.auth_method = AuthMethod::PairCode;
        rebuilt.ssh_key_id = None;
        rebuilt.ssh_key_fingerprint = None;
        rebuilt.caller_ephemeral_pub = None;
        rebuilt.client_ephemeral_pub = None;

        preserve_existing_grant_runtime_state(&mut rebuilt, &existing);

        assert_eq!(rebuilt.auth_method, AuthMethod::SshPublickey);
        assert_eq!(rebuilt.ssh_key_id, existing.ssh_key_id);
        assert_eq!(rebuilt.ssh_key_fingerprint, existing.ssh_key_fingerprint);
        assert_eq!(rebuilt.caller_ephemeral_pub, existing.caller_ephemeral_pub);
        assert_eq!(rebuilt.client_ephemeral_pub, existing.client_ephemeral_pub);
    }

    #[test]
    fn test_preserve_existing_grant_runtime_state_keeps_ssh_key_grant_mode() {
        let mut existing = make_active_grant("grant-ssh-mode", GrantMode::Permanent);
        existing.auth_method = AuthMethod::SshPublickey;

        let mut rebuilt = make_active_grant("grant-ssh-mode", GrantMode::Once);
        rebuilt.auth_method = AuthMethod::PairCode;
        rebuilt.max_calls = Some(1000);
        rebuilt.remaining_calls = Some(997);

        preserve_existing_grant_runtime_state(&mut rebuilt, &existing);

        assert_eq!(rebuilt.auth_method, AuthMethod::SshPublickey);
        assert_eq!(rebuilt.grant_mode, GrantMode::Permanent);
        assert_eq!(rebuilt.max_calls, Some(1000));
        assert_eq!(rebuilt.remaining_calls, Some(997));
    }

    #[test]
    fn test_is_relay_stale_pairing_error_matches_expired_and_not_pending() {
        let expired = BifrostError::Network(
            "relay submit_grant_decision failed with status 410 Gone: pairing_expired".to_string(),
        );
        let not_pending = BifrostError::Network(
            "relay submit_grant_decision failed with status 400 Bad Request: pairing_not_pending"
                .to_string(),
        );
        let unrelated =
            BifrostError::Network("relay submit_grant_decision unauthorized".to_string());

        assert!(is_relay_stale_pairing_error(&expired));
        assert!(is_relay_stale_pairing_error(&not_pending));
        assert!(!is_relay_stale_pairing_error(&unrelated));
    }

    #[test]
    fn test_pairing_request_is_alive_prefers_relay_expires_at() {
        let pairing = TimestampedPairing {
            request: PairingRequest {
                pairing_id: "pairing-1".to_string(),
                caller_info: CallerInfo::default(),
                command_summary: CommandSummary::default(),
                command: RemoteCommand::default(),
                caller_pubkey: String::new(),
                expires_at: Some(3_000),
                client_ephemeral_pub: None,
                caller_ephemeral_pub: None,
            },
            received_at: 1_000,
            caller_ephemeral_sig: None,
            pair_code_snapshot: None,
        };

        assert!(!pairing_request_is_alive(&pairing, 3_500, 120_000));
        assert!(pairing_request_is_alive(&pairing, 2_500, 120_000));
    }

    #[test]
    fn test_parse_relay_timestamp_millis_accepts_rfc3339() {
        let millis =
            parse_relay_timestamp_millis(&Value::String("2026-04-23T10:20:30.123Z".to_string()));

        assert_eq!(millis, Some(1_776_939_630_123));
    }

    #[test]
    fn test_shell_grant_provision_promotes_to_remote_shell_exec_when_policy_exists() {
        let (_guard, _dir) = setup_remote_shell_store(7);

        let provision =
            shell_grant_provision(None, None, None, None, None).expect("shell grant provision");

        assert_eq!(provision.grant_scope, GrantScope::RemoteShellExec);
        // Shell scope 层级模型：默认自动带 file_access read_write
        assert_eq!(provision.file_access, FileAccessScope::ReadWrite);
        assert_eq!(provision.shell_policy_set_version_snapshot, Some(7));
        assert_eq!(
            provision
                .policy_binding
                .as_ref()
                .and_then(|value| value.get("mode"))
                .and_then(|value| value.as_str()),
            Some("all")
        );
    }

    #[test]
    fn test_shell_grant_provision_accepts_selected_policy_binding() {
        let (_guard, _dir) = setup_remote_shell_store(7);

        let provision = shell_grant_provision(
            Some(GrantScope::RemoteShellExec),
            None,
            Some(serde_json::json!({
                "mode": "selected",
                "policy_ids": ["echo-argv"],
            })),
            Some(false),
            Some(true),
        )
        .expect("shell grant provision");

        assert_eq!(provision.grant_scope, GrantScope::RemoteShellExec);
        // Shell scope 自动带 file_access read_write
        assert_eq!(provision.file_access, FileAccessScope::ReadWrite);
        assert_eq!(provision.stdin_allowed, Some(true));
        assert_eq!(
            provision
                .policy_binding
                .as_ref()
                .and_then(|value| value.get("policy_ids"))
                .and_then(|value| value.as_array())
                .map(|values| values
                    .iter()
                    .filter_map(|value| value.as_str())
                    .collect::<Vec<_>>()),
            Some(vec!["echo-argv"])
        );
    }

    #[test]
    fn test_shell_grant_provision_with_file_access_without_shell_policy() {
        let _guard = crate::remote_invoke::remote_shell_test_guard();
        let dir = TempDir::new().expect("tempdir");
        let data_dir = dir.path().join("bifrost-data");
        std::fs::create_dir_all(&data_dir).expect("create data dir");
        bifrost_storage::set_data_dir(data_dir);
        RemoteShellStore::new()
            .expect("remote shell store")
            .save(&RemoteShellSet {
                schema_version: 1,
                version: 1,
                policies: vec![],
                profiles: vec![],
            })
            .expect("save empty remote shell store");

        let provision =
            shell_grant_provision(None, Some(FileAccessScope::ReadWrite), None, None, None)
                .expect("file access should work without shell policy");

        // No enabled shell policy => falls back to RemoteQuery for shell scope
        assert_eq!(provision.grant_scope, GrantScope::RemoteQuery);
        // But file_access is preserved
        assert_eq!(provision.file_access, FileAccessScope::ReadWrite);
        assert!(provision.policy_binding.is_none());
        assert!(provision.shell_policy_set_version_snapshot.is_none());
    }

    #[test]
    fn test_shell_grant_provision_with_file_access_and_shell_scope() {
        let _guard = crate::remote_invoke::remote_shell_test_guard();
        let dir = TempDir::new().expect("tempdir");
        let data_dir = dir.path().join("bifrost-data");
        std::fs::create_dir_all(&data_dir).expect("create data dir");
        bifrost_storage::set_data_dir(data_dir);
        RemoteShellStore::new()
            .expect("remote shell store")
            .save(&RemoteShellSet {
                schema_version: 1,
                version: 1,
                policies: vec![],
                profiles: vec![],
            })
            .expect("save empty remote shell store");

        // When no enabled shell policy, grant_scope falls back to RemoteQuery
        // but file_access is preserved from the request.
        let provision = shell_grant_provision(
            Some(GrantScope::RemoteShellExec),
            Some(FileAccessScope::ReadWrite),
            None,
            None,
            None,
        )
        .expect("file access should work even without shell policy");

        assert_eq!(provision.grant_scope, GrantScope::RemoteQuery);
        assert_eq!(provision.file_access, FileAccessScope::ReadWrite);
        assert!(provision.policy_binding.is_none());
        assert!(provision.shell_policy_set_version_snapshot.is_none());
    }

    #[test]
    fn test_shell_grant_provision_rejects_unknown_selected_policy() {
        let (_guard, _dir) = setup_remote_shell_store(7);

        let error = shell_grant_provision(
            Some(GrantScope::RemoteShellExec),
            None,
            Some(serde_json::json!({
                "mode": "selected",
                "policy_ids": ["missing-policy"],
            })),
            None,
            None,
        )
        .expect_err("missing policy should fail");

        assert!(error.to_string().contains("missing-policy"));
    }

    #[test]
    fn test_resolve_shell_command_policy_for_grant_applies_live_policy_edits() {
        let (_guard, _dir) = setup_remote_shell_store(9);
        let store = RemoteShellStore::new().unwrap();
        let mut set = store.load().unwrap();
        set.policies[0].metadata["allowed_executables"] = serde_json::json!([echo_argv_program()]);
        store.save(&set).unwrap();
        let grants = Arc::new(RwLock::new(HashMap::new()));
        let mut grant = make_active_grant("g1", GrantMode::Permanent);
        grant.grant_scope = GrantScope::RemoteShellExec;
        grant.policy_binding = Some(serde_json::json!({ "mode": "all" }));
        grant.shell_policy_set_version_snapshot = Some(8);
        grants.write().insert("g1".to_string(), grant);

        let mut command = RemoteCommand {
            kind: CommandKind::ShellExec,
            exec_mode: Some(ShellExecMode::ArgvExec),
            argv: Some(echo_argv()),
            ..Default::default()
        };
        let executor = Arc::new(RemoteInvokeExecutor::new("127.0.0.1", 18080));

        assert_eq!(
            resolve_shell_command_policy_for_grant(&mut command, &grants, "g1", &executor),
            None
        );
        assert_eq!(command.policy_id.as_deref(), Some("echo-argv"));

        set.version += 1;
        set.policies[0].enabled = false;
        store.save(&set).unwrap();
        command.policy_id = None;
        let reason =
            resolve_shell_command_policy_for_grant(&mut command, &grants, "g1", &executor).unwrap();
        assert!(reason.contains("no enabled shell policy"), "{reason}");
    }

    #[test]
    fn test_resolve_shell_command_policy_for_grant_rejects_caller_selected_policy() {
        let (_guard, _dir) = setup_remote_shell_store(7);
        let grants = Arc::new(RwLock::new(HashMap::new()));
        let mut grant = make_active_grant("g1", GrantMode::Permanent);
        grant.grant_scope = GrantScope::RemoteShellExec;
        grant.policy_binding = Some(serde_json::json!({ "mode": "all" }));
        grant.shell_policy_set_version_snapshot = Some(7);
        grants.write().insert("g1".to_string(), grant);

        let mut command = RemoteCommand {
            kind: CommandKind::ShellExec,
            policy_id: Some("echo-argv".to_string()),
            exec_mode: Some(ShellExecMode::ArgvExec),
            argv: Some(echo_argv()),
            ..Default::default()
        };
        let executor = Arc::new(RemoteInvokeExecutor::new("127.0.0.1", 18080));

        let reason = resolve_shell_command_policy_for_grant(&mut command, &grants, "g1", &executor)
            .expect("caller policy should be rejected");
        assert!(reason.contains("must not specify policy_id"));
    }

    #[test]
    fn test_resolve_shell_command_policy_for_grant_selects_target_policy() {
        let (_guard, dir) = setup_remote_shell_store(7);
        let data_dir = dir.path().join("bifrost-data");
        bifrost_storage::set_data_dir(data_dir);
        RemoteShellStore::new()
            .expect("store")
            .save(&RemoteShellSet {
                schema_version: 1,
                version: 7,
                policies: vec![
                    RemoteShellPolicy {
                        id: "echo-argv".to_string(),
                        name: "echo-argv".to_string(),
                        description: None,
                        enabled: true,
                        profile_id: None,
                        metadata: serde_json::json!({
                            "exec_mode": "argv_exec",
                            "allowed_executables": [echo_argv_program()]
                        }),
                    },
                    RemoteShellPolicy {
                        id: "pwd-argv".to_string(),
                        name: "pwd-argv".to_string(),
                        description: None,
                        enabled: true,
                        profile_id: None,
                        metadata: serde_json::json!({
                            "exec_mode": "argv_exec",
                            "allowed_executables": [pwd_argv_program()]
                        }),
                    },
                ],
                profiles: vec![],
            })
            .expect("save store");

        let grants = Arc::new(RwLock::new(HashMap::new()));
        let mut grant = make_active_grant("g1", GrantMode::Permanent);
        grant.grant_scope = GrantScope::RemoteShellExec;
        grant.policy_binding = Some(serde_json::json!({
            "mode": "selected",
            "policy_ids": ["pwd-argv"]
        }));
        grant.shell_policy_set_version_snapshot = Some(7);
        grants.write().insert("g1".to_string(), grant);

        let mut command = RemoteCommand {
            kind: CommandKind::ShellExec,
            exec_mode: Some(ShellExecMode::ArgvExec),
            argv: Some(vec![pwd_argv_program().to_string()]),
            ..Default::default()
        };
        let executor = Arc::new(RemoteInvokeExecutor::new("127.0.0.1", 18080));

        let reason = resolve_shell_command_policy_for_grant(&mut command, &grants, "g1", &executor);
        assert!(reason.is_none());
        assert_eq!(command.policy_id.as_deref(), Some("pwd-argv"));
    }

    #[test]
    fn test_has_usable_grant_crypto_requires_matching_local_material() {
        let grant = GrantInfo {
            grant_id: "grant-1".to_string(),
            caller_ephemeral_pub: Some("caller-epk".to_string()),
            client_ephemeral_pub: Some("client-epk".to_string()),
            ..make_active_grant("grant-1", GrantMode::Permanent)
        };
        let mut grant_crypto = HashMap::new();

        assert!(!has_usable_grant_crypto(&grant_crypto, &grant));

        grant_crypto.insert(
            "grant-1".to_string(),
            GrantCryptoMaterial {
                shared_secret: vec![1, 2, 3],
                caller_ephemeral_pub: "caller-epk".to_string(),
                client_ephemeral_pub: "client-epk".to_string(),
                caller_long_term_fp: String::new(),
                peer_binding_fp: String::new(),
            },
        );
        assert!(has_usable_grant_crypto(&grant_crypto, &grant));

        grant_crypto.insert(
            "grant-1".to_string(),
            GrantCryptoMaterial {
                shared_secret: vec![1, 2, 3],
                caller_ephemeral_pub: "other-caller".to_string(),
                client_ephemeral_pub: "client-epk".to_string(),
                caller_long_term_fp: String::new(),
                peer_binding_fp: String::new(),
            },
        );
        assert!(!has_usable_grant_crypto(&grant_crypto, &grant));
    }

    #[test]
    fn test_build_call_command_summary_falls_back_to_decrypted_command_when_preview_blank() {
        let command = RemoteCommand {
            kind: CommandKind::QueryReadonly,
            command: "status".to_string(),
            args_json: None,
            query: None,
            policy_id: None,
            exec_mode: None,
            argv: None,
            shell: None,
            command_text: None,
            cwd: None,
            env: None,
            stdin_mode: None,
            timeout_ms: None,
            login: false,
            pty: None,
            output_mode: None,
            stream_mode: None,
            grant_id: None,
            caller_fingerprint: None,
            ssh_fingerprint: None,
            file_access: Default::default(),
            computer_use: Default::default(),
            browser_use: Default::default(),
        };

        let summary = build_call_command_summary(
            Some(&serde_json::json!({
                "command_preview": "",
                "masked_args_json": "[\"--json\"]"
            })),
            &command,
            CommandKind::QueryReadonly,
        );

        assert_eq!(summary.command_preview, "status");
        assert_eq!(summary.masked_args_json.as_deref(), Some("[\"--json\"]"));
    }

    #[test]
    fn test_build_call_command_summary_replaces_route_level_preview_with_decrypted_command() {
        let command = RemoteCommand {
            kind: CommandKind::QueryReadonly,
            command: "status".to_string(),
            args_json: None,
            query: None,
            policy_id: None,
            exec_mode: None,
            argv: None,
            shell: None,
            command_text: None,
            cwd: None,
            env: None,
            stdin_mode: None,
            timeout_ms: None,
            login: false,
            pty: None,
            output_mode: None,
            stream_mode: None,
            grant_id: None,
            caller_fingerprint: None,
            ssh_fingerprint: None,
            file_access: Default::default(),
            computer_use: Default::default(),
            browser_use: Default::default(),
        };

        let summary = build_call_command_summary(
            Some(&serde_json::json!({
                "command_preview": "query.readonly"
            })),
            &command,
            CommandKind::QueryReadonly,
        );

        assert_eq!(summary.command_preview, "status");
    }

    #[test]
    fn test_build_call_command_summary_falls_back_to_decrypted_args_json_when_masked_args_missing()
    {
        let command = RemoteCommand {
            kind: CommandKind::QueryReadonly,
            command: "search.get".to_string(),
            args_json: Some(r#"{"query":"needle","max_results":5,"max_scan":50}"#.to_string()),
            query: None,
            policy_id: None,
            exec_mode: None,
            argv: None,
            shell: None,
            command_text: None,
            cwd: None,
            env: None,
            stdin_mode: None,
            timeout_ms: None,
            login: false,
            pty: None,
            output_mode: None,
            stream_mode: None,
            grant_id: None,
            caller_fingerprint: None,
            ssh_fingerprint: None,
            file_access: Default::default(),
            computer_use: Default::default(),
            browser_use: Default::default(),
        };

        let summary = build_call_command_summary(
            Some(&serde_json::json!({
                "command_preview": "search.get"
            })),
            &command,
            CommandKind::QueryReadonly,
        );

        assert_eq!(
            summary.masked_args_json.as_deref(),
            Some(r#"{"query":"needle","max_results":5,"max_scan":50}"#)
        );
    }

    #[test]
    fn test_build_call_command_summary_preserves_existing_masked_args_json() {
        let command = RemoteCommand {
            kind: CommandKind::QueryReadonly,
            command: "search.get".to_string(),
            args_json: Some(r#"{"query":"needle","max_results":5}"#.to_string()),
            query: None,
            policy_id: None,
            exec_mode: None,
            argv: None,
            shell: None,
            command_text: None,
            cwd: None,
            env: None,
            stdin_mode: None,
            timeout_ms: None,
            login: false,
            pty: None,
            output_mode: None,
            stream_mode: None,
            grant_id: None,
            caller_fingerprint: None,
            ssh_fingerprint: None,
            file_access: Default::default(),
            computer_use: Default::default(),
            browser_use: Default::default(),
        };

        let summary = build_call_command_summary(
            Some(&serde_json::json!({
                "command_preview": "search.get",
                "masked_args_json": "{\"query\":\"***\"}"
            })),
            &command,
            CommandKind::QueryReadonly,
        );

        assert_eq!(
            summary.masked_args_json.as_deref(),
            Some("{\"query\":\"***\"}")
        );
    }

    #[test]
    fn test_build_call_command_summary_falls_back_to_query_args_when_args_json_missing() {
        let command = RemoteCommand {
            kind: CommandKind::QueryReadonly,
            command: String::new(),
            args_json: None,
            query: Some(CanonicalQueryCommand::Search(SearchArgs {
                keyword: "needle".to_string(),
                limit: Some(5),
                max_scan: Some(50),
                max_results: Some(5),
                ..SearchArgs::default()
            })),
            policy_id: None,
            exec_mode: None,
            argv: None,
            shell: None,
            command_text: None,
            cwd: None,
            env: None,
            stdin_mode: None,
            timeout_ms: None,
            login: false,
            pty: None,
            output_mode: None,
            stream_mode: None,
            grant_id: None,
            caller_fingerprint: None,
            ssh_fingerprint: None,
            file_access: Default::default(),
            computer_use: Default::default(),
            browser_use: Default::default(),
        };

        let summary = build_call_command_summary(None, &command, CommandKind::QueryReadonly);

        let masked = summary
            .masked_args_json
            .as_deref()
            .expect("query args should be serialized");
        assert!(masked.contains("\"keyword\":\"needle\""));
        assert!(masked.contains("\"limit\":5"));
        assert!(masked.contains("\"max_scan\":50"));
        assert!(masked.contains("\"max_results\":5"));
    }

    fn make_call_info(call_id: &str) -> CallInfo {
        CallInfo {
            call_id: call_id.to_string(),
            grant_id: "grant-1".to_string(),
            pairing_id: None,
            client_instance_id: "test-instance".to_string(),
            caller_fingerprint: "test-fp".to_string(),
            auth_method: AuthMethod::PairCode,
            command_kind: CommandKind::QueryReadonly,
            status: CallStatus::Streaming,
            command_summary: CommandSummary {
                command_preview: "status".to_string(),
                ..Default::default()
            },
            command: RemoteCommand {
                kind: CommandKind::QueryReadonly,
                command: "status".to_string(),
                args_json: None,
                query: None,
                policy_id: None,
                exec_mode: None,
                argv: None,
                shell: None,
                command_text: None,
                cwd: None,
                env: None,
                stdin_mode: None,
                timeout_ms: None,
                login: false,
                pty: None,
                output_mode: None,
                stream_mode: None,
                grant_id: None,
                caller_fingerprint: None,
                ssh_fingerprint: None,
                file_access: Default::default(),
                computer_use: Default::default(),
                browser_use: Default::default(),
            },
            source_ip: None,
            caller_display_name: Some("TestCaller".to_string()),
            payload_digest: None,
            stdout_digest: None,
            stderr_digest: None,
            exit_code: None,
            started_at: 1000,
            ended_at: None,
            duration_ms: None,
            bytes_in: None,
            bytes_out: None,
            ssh_key_id: None,
            ssh_key_fingerprint: None,
            policy_id: None,
            exec_mode: None,
            output_mode: None,
            pty_enabled: None,
        }
    }

    #[test]
    fn test_update_call_in_history_completed() {
        let history = RwLock::new(VecDeque::new());
        history.write().push_back(make_call_info("c1"));

        let updated = update_call_in_history(
            &history,
            "c1",
            CallResult {
                status: CallStatus::Completed,
                exit_code: 0,
                duration_ms: 150,
                bytes_out: Some(1024),
                stdout_digest: Some("digest-out".to_string()),
                stderr_digest: None,
            },
        );

        assert!(updated);
        let h = history.read();
        let call = h.front().unwrap();
        assert_eq!(call.status, CallStatus::Completed);
        assert_eq!(call.exit_code, Some(0));
        assert_eq!(call.duration_ms, Some(150));
        assert_eq!(call.bytes_out, Some(1024));
        assert_eq!(call.stdout_digest, Some("digest-out".to_string()));
        assert!(call.ended_at.is_some());
    }

    #[test]
    fn test_update_call_in_history_failed() {
        let history = RwLock::new(VecDeque::new());
        history.write().push_back(make_call_info("c1"));

        let updated = update_call_in_history(
            &history,
            "c1",
            CallResult {
                status: CallStatus::Failed,
                exit_code: -1,
                duration_ms: 50,
                bytes_out: None,
                stdout_digest: None,
                stderr_digest: None,
            },
        );

        assert!(updated);
        let h = history.read();
        let call = h.front().unwrap();
        assert_eq!(call.status, CallStatus::Failed);
        assert_eq!(call.exit_code, Some(-1));
        assert_eq!(call.duration_ms, Some(50));
        assert_eq!(call.bytes_out, None);
    }

    #[test]
    fn test_update_call_in_history_not_found() {
        let history = RwLock::new(VecDeque::new());
        history.write().push_back(make_call_info("c1"));

        let updated = update_call_in_history(
            &history,
            "nonexistent",
            CallResult {
                status: CallStatus::Failed,
                exit_code: -1,
                duration_ms: 0,
                bytes_out: None,
                stdout_digest: None,
                stderr_digest: None,
            },
        );

        assert!(!updated);
        let h = history.read();
        let call = h.front().unwrap();
        assert_eq!(call.status, CallStatus::Streaming);
        assert_eq!(call.exit_code, None);
    }

    #[test]
    fn test_update_call_in_history_multiple_calls() {
        let history = RwLock::new(VecDeque::new());
        history.write().push_back(make_call_info("c1"));
        history.write().push_back(make_call_info("c2"));
        history.write().push_back(make_call_info("c3"));

        let updated = update_call_in_history(
            &history,
            "c2",
            CallResult {
                status: CallStatus::Completed,
                exit_code: 0,
                duration_ms: 200,
                bytes_out: Some(512),
                stdout_digest: None,
                stderr_digest: None,
            },
        );

        assert!(updated);
        let h = history.read();
        assert_eq!(h[0].call_id, "c1");
        assert_eq!(h[0].status, CallStatus::Streaming);
        assert_eq!(h[1].call_id, "c2");
        assert_eq!(h[1].status, CallStatus::Completed);
        assert_eq!(h[1].exit_code, Some(0));
        assert_eq!(h[2].call_id, "c3");
        assert_eq!(h[2].status, CallStatus::Streaming);
    }

    #[test]
    fn test_update_call_in_history_cancelled_is_terminal() {
        let history = RwLock::new(VecDeque::new());
        history.write().push_back(make_call_info("c1"));

        let cancelled = update_call_in_history(
            &history,
            "c1",
            CallResult {
                status: CallStatus::Cancelled,
                exit_code: 130,
                duration_ms: 12,
                bytes_out: None,
                stdout_digest: None,
                stderr_digest: None,
            },
        );
        let late_completion = update_call_in_history(
            &history,
            "c1",
            CallResult {
                status: CallStatus::Completed,
                exit_code: 0,
                duration_ms: 99,
                bytes_out: Some(10),
                stdout_digest: Some("late".to_string()),
                stderr_digest: None,
            },
        );

        assert!(cancelled);
        assert!(!late_completion);
        let h = history.read();
        let call = h.front().unwrap();
        assert_eq!(call.status, CallStatus::Cancelled);
        assert_eq!(call.exit_code, Some(130));
        assert_eq!(call.duration_ms, Some(12));
    }

    #[test]
    fn test_update_call_in_history_does_not_override_completed_with_cancelled() {
        let history = RwLock::new(VecDeque::new());
        history.write().push_back(make_call_info("c1"));

        let completed = update_call_in_history(
            &history,
            "c1",
            CallResult {
                status: CallStatus::Completed,
                exit_code: 0,
                duration_ms: 30,
                bytes_out: Some(10),
                stdout_digest: Some("digest".to_string()),
                stderr_digest: None,
            },
        );
        let cancelled = update_call_in_history(
            &history,
            "c1",
            CallResult {
                status: CallStatus::Cancelled,
                exit_code: 130,
                duration_ms: 31,
                bytes_out: None,
                stdout_digest: None,
                stderr_digest: None,
            },
        );

        assert!(completed);
        assert!(!cancelled);
        let h = history.read();
        let call = h.front().unwrap();
        assert_eq!(call.status, CallStatus::Completed);
        assert_eq!(call.exit_code, Some(0));
    }

    #[test]
    fn test_find_call_started_at_returns_latest_matching_call() {
        let history = RwLock::new(VecDeque::new());
        let mut first = make_call_info("c1");
        first.started_at = 111;
        let mut second = make_call_info("c2");
        second.started_at = 222;
        let mut latest = make_call_info("c1");
        latest.started_at = 333;

        history.write().push_back(first);
        history.write().push_back(second);
        history.write().push_back(latest);

        assert_eq!(find_call_started_at(&history, "c1"), Some(333));
        assert_eq!(find_call_started_at(&history, "missing"), None);
    }

    #[test]
    fn test_parse_call_status_from_relay_reads_cancelled() {
        let call = serde_json::json!({
            "call_id": "c1",
            "status": "cancelled",
        });

        assert_eq!(
            parse_call_status_from_relay(&call),
            Some(CallStatus::Cancelled)
        );
    }

    #[test]
    fn test_parse_call_status_from_relay_rejects_unknown_status() {
        let call = serde_json::json!({
            "call_id": "c1",
            "status": "mystery",
        });

        assert_eq!(parse_call_status_from_relay(&call), None);
    }

    #[test]
    fn test_build_grant_info_from_grant_created_uses_grant_mode_from_data() {
        let payload = serde_json::json!({
            "grant_id": "g-session",
            "caller_fingerprint": "fp-1",
            "grant_mode": "permanent",
        });
        let grant =
            build_grant_info_from_grant_created(&payload, "client-x", 9999).expect("should build");
        assert_eq!(grant.grant_id, "g-session");
        assert_eq!(grant.grant_mode, GrantMode::Permanent);
        assert!(grant.max_calls.is_none());
        assert!(grant.remaining_calls.is_none());
    }

    #[test]
    fn test_auto_recovered_grant_passes_validation() {
        let mut grants = HashMap::new();
        let auto_grant = GrantInfo {
            grant_id: "auto-g".to_string(),
            client_instance_id: "inst".to_string(),
            caller_fingerprint: "fp".to_string(),
            caller_display_name: None,
            label: None,
            grant_mode: GrantMode::Permanent,
            grant_scope: GrantScope::RemoteQuery,
            file_access: Default::default(),
            computer_use: Default::default(),
            browser_use: Default::default(),
            auth_method: AuthMethod::PairCode,
            status: GrantStatus::Active,
            first_authorized_at: 1000,
            last_command_at: None,
            expires_at: None,
            last_used_at: None,
            max_calls: None,
            remaining_calls: None,
            use_count: 0,
            ssh_key_id: None,
            ssh_key_fingerprint: None,
            caller_ephemeral_pub: None,
            client_ephemeral_pub: None,
            policy_binding: None,
            shell_policy_set_version_snapshot: None,
            interactive_allowed: None,
            stdin_allowed: None,
            os_version: None,
            arch: None,
        };
        grants.insert("auto-g".to_string(), auto_grant);

        let result = validate_grant_for_call(&mut grants, "auto-g", 5000);
        assert!(
            result.is_none(),
            "auto-recovered grant should pass validation"
        );
        assert_eq!(grants["auto-g"].last_used_at, Some(5000));
    }

    #[test]
    fn test_preserve_existing_grant_runtime_state_blocks_relay_escalation_and_ttl_extension() {
        let mut existing = make_active_grant("g-30m", GrantMode::ThirtyMinutes);
        existing.grant_scope = GrantScope::RemoteQuery;
        existing.file_access = FileAccessScope::None;
        existing.expires_at = Some(10_000);
        existing.max_calls = Some(5);
        existing.remaining_calls = Some(2);

        let mut malicious_incoming = make_active_grant("g-30m", GrantMode::Permanent);
        malicious_incoming.grant_scope = GrantScope::RemoteShellInteractive;
        malicious_incoming.file_access = FileAccessScope::ReadWrite;
        malicious_incoming.computer_use = AutomationScope::Control;
        malicious_incoming.browser_use = AutomationScope::Control;
        malicious_incoming.expires_at = None;
        malicious_incoming.max_calls = None;
        malicious_incoming.remaining_calls = Some(999);

        preserve_existing_grant_runtime_state(&mut malicious_incoming, &existing);

        assert_eq!(malicious_incoming.grant_mode, GrantMode::ThirtyMinutes);
        assert_eq!(malicious_incoming.grant_scope, GrantScope::RemoteQuery);
        assert_eq!(malicious_incoming.file_access, FileAccessScope::None);
        assert_eq!(malicious_incoming.computer_use, AutomationScope::None);
        assert_eq!(malicious_incoming.browser_use, AutomationScope::None);
        assert_eq!(malicious_incoming.expires_at, Some(10_000));
        assert_eq!(malicious_incoming.max_calls, Some(5));
        assert_eq!(malicious_incoming.remaining_calls, Some(2));
    }

    #[test]
    fn test_preserve_existing_grant_runtime_state_allows_narrowing_expiry_only() {
        let mut existing = make_active_grant("g-narrow", GrantMode::OneDay);
        existing.expires_at = Some(50_000);

        let mut extended = make_active_grant("g-narrow", GrantMode::OneDay);
        extended.expires_at = Some(90_000);
        preserve_existing_grant_runtime_state(&mut extended, &existing);
        assert_eq!(extended.expires_at, Some(50_000));

        let mut narrowed = make_active_grant("g-narrow", GrantMode::OneDay);
        narrowed.expires_at = Some(30_000);
        preserve_existing_grant_runtime_state(&mut narrowed, &existing);
        assert_eq!(narrowed.expires_at, Some(30_000));
    }

    #[test]
    fn test_build_grant_info_from_grant_created_parses_shell_exec_scope_and_keys() {
        let payload = serde_json::json!({
            "grant_id": "grant-shell",
            "caller_fingerprint": "caller-shell",
            "grant_mode": "permanent",
            "grant_scope": "remote_shell_exec",
            "caller_ephemeral_pub": "caller-epk",
            "client_ephemeral_pub": "client-epk",
            "interactive_allowed": false,
            "stdin_allowed": true,
            "shell_policy_set_version_snapshot": 3
        });

        let grant = build_grant_info_from_grant_created(&payload, "client-shell", 777)
            .expect("grant should parse");

        assert_eq!(grant.grant_scope, GrantScope::RemoteShellExec);
        assert_eq!(grant.caller_ephemeral_pub.as_deref(), Some("caller-epk"));
        assert_eq!(grant.client_ephemeral_pub.as_deref(), Some("client-epk"));
        assert_eq!(grant.interactive_allowed, Some(false));
        assert_eq!(grant.stdin_allowed, Some(true));
        assert_eq!(grant.shell_policy_set_version_snapshot, Some(3));
    }

    #[test]
    fn query_permission_checks_actual_content_and_grant() {
        use bifrost_command::CanonicalQueryCommand::*;
        let mut cmd: RemoteCommand =
            serde_json::from_value(serde_json::json!({"command":"status"})).unwrap();
        let query = |cmd: &RemoteCommand| {
            query_scope_allows(cmd, GrantScope::RemoteQuery, FileAccessScope::ReadWrite)
        };
        let elevated = |cmd: &RemoteCommand| {
            query_scope_allows(cmd, GrantScope::RemoteShellExec, FileAccessScope::ReadWrite)
        };
        assert!(query(&cmd));
        cmd.command = "admin.http".into();
        assert!(!query(&cmd));
        assert!(!elevated(&cmd));
        cmd.query = Some(TrafficList(Default::default()));
        assert!(query(&cmd));
        cmd.query = Some(TrafficGet(bifrost_command::TrafficGetArgs {
            request_headers: true,
            ..Default::default()
        }));
        assert!(!query(&cmd));
        assert!(elevated(&cmd));
        assert!(!query_scope_allows(
            &cmd,
            GrantScope::RemoteShellExec,
            FileAccessScope::None
        ));
        cmd.query = Some(TrafficClear(Default::default()));
        assert!(!elevated(&cmd));
    }

    #[test]
    fn test_grant_scope_rejects_shell_exec_for_query_scope() {
        assert!(!GrantScope::RemoteQuery.allows_command(CommandKind::ShellExec));
        assert!(GrantScope::RemoteShellExec.allows_command(CommandKind::ShellExec));
    }

    #[test]
    fn test_build_grant_crypto_material_derives_x25519_secret() {
        let rng = SystemRandom::new();
        let caller_private =
            EphemeralPrivateKey::generate(&X25519, &rng).expect("caller private key");
        let caller_public = caller_private
            .compute_public_key()
            .expect("caller public key");
        let caller_public_b64 =
            base64::engine::general_purpose::STANDARD.encode(caller_public.as_ref());

        let material = build_grant_crypto_material(
            &caller_public_b64,
            "sha256:caller-fp".to_string(),
            String::new(),
        )
        .expect("grant crypto");
        assert_eq!(material.caller_ephemeral_pub, caller_public_b64);
        assert!(!material.client_ephemeral_pub.is_empty());
        assert_eq!(material.shared_secret.len(), 32);
    }
}

#[cfg(test)]
mod helper_tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn sha256_hex_is_deterministic_and_hex_encoded() {
        let fp1 = sha256_hex(b"hello world");
        let fp2 = sha256_hex(b"hello world");
        assert_eq!(fp1, fp2);
        assert_eq!(fp1.len(), 64);
        assert!(fp1.chars().all(|c| c.is_ascii_hexdigit()));

        let fp_other = sha256_hex(b"HELLO WORLD");
        assert_ne!(fp1, fp_other);
    }

    #[test]
    fn ssh_key_seed_policy_resolved_roots_prefers_explicit_roots() {
        let custom_roots = vec![PathBuf::from("/tmp/one"), PathBuf::from("/tmp/two")];
        let policy = SshKeySeedPolicy {
            roots: custom_roots.clone(),
            ops: Vec::new(),
            allow_overwrite: None,
            allow_recursive_delete: None,
        };

        let resolved = policy.resolved_roots();
        assert_eq!(resolved, custom_roots);
    }

    #[test]
    fn ssh_key_seed_policy_defaults_to_full_trust_roots() {
        let policy = SshKeySeedPolicy::default();
        let resolved = policy.resolved_roots();

        assert_eq!(resolved, full_trust_file_roots());
        assert!(resolved.iter().all(|root| root.is_absolute()));
    }

    #[test]
    fn max_optional_u64_handles_all_combinations() {
        assert_eq!(max_optional_u64(Some(1), Some(2)), Some(2));
        assert_eq!(max_optional_u64(Some(5), None), Some(5));
        assert_eq!(max_optional_u64(None, Some(7)), Some(7));
        assert_eq!(max_optional_u64(None, None), None);
    }

    #[test]
    fn min_optional_u32_handles_all_combinations() {
        assert_eq!(min_optional_u32(Some(1), Some(2)), Some(1));
        assert_eq!(min_optional_u32(Some(5), None), Some(5));
        assert_eq!(min_optional_u32(None, Some(7)), Some(7));
        assert_eq!(min_optional_u32(None, None), None);
    }

    #[test]
    fn is_relay_unauthorized_matches_network_error_message() {
        let unauthorized = BifrostError::Network("relay unauthorized".to_string());
        let other = BifrostError::Network("some other error".to_string());

        assert!(is_relay_unauthorized(&unauthorized));
        assert!(!is_relay_unauthorized(&other));
    }

    #[test]
    fn pairing_not_found_or_expired_error_includes_pairing_id() {
        let err = pairing_not_found_or_expired_error("pair-123");
        match err {
            BifrostError::Network(msg) => {
                assert!(msg.contains("pair-123"));
                assert!(msg.contains("not found or expired"));
            }
            other => panic!("expected Network error, got {other:?}"),
        }
    }

    fn make_test_grant(grant_id: &str, mode: GrantMode) -> GrantInfo {
        GrantInfo {
            grant_id: grant_id.to_string(),
            client_instance_id: "client".to_string(),
            caller_fingerprint: "fp".to_string(),
            caller_display_name: None,
            label: None,
            grant_mode: mode,
            grant_scope: GrantScope::RemoteQuery,
            file_access: FileAccessScope::None,
            computer_use: Default::default(),
            browser_use: Default::default(),
            auth_method: AuthMethod::PairCode,
            status: GrantStatus::Active,
            first_authorized_at: 1,
            last_command_at: None,
            expires_at: None,
            last_used_at: None,
            max_calls: None,
            remaining_calls: None,
            use_count: 0,
            ssh_key_id: None,
            ssh_key_fingerprint: None,
            caller_ephemeral_pub: None,
            client_ephemeral_pub: None,
            policy_binding: None,
            shell_policy_set_version_snapshot: None,
            interactive_allowed: None,
            stdin_allowed: None,
            os_version: None,
            arch: None,
        }
    }

    #[test]
    fn apply_stored_grant_policy_overrides_scope_file_access_and_flags() {
        let grant = make_test_grant("g1", GrantMode::Permanent);
        let stored = StoredGrantPolicy {
            grant_scope: GrantScope::RemoteShellExec,
            file_access: FileAccessScope::Read,
            computer_use: AutomationScope::Observe,
            browser_use: AutomationScope::Control,
            policy_binding: Some(serde_json::json!({"mode":"all"})),
            shell_policy_set_version_snapshot: Some(3),
            interactive_allowed: Some(true),
            stdin_allowed: Some(false),
        };

        let updated = apply_stored_grant_policy(grant, Some(&stored));
        assert_eq!(updated.grant_scope, GrantScope::RemoteShellExec);
        assert_eq!(updated.file_access, FileAccessScope::Read);
        assert_eq!(updated.computer_use, AutomationScope::Observe);
        assert_eq!(updated.browser_use, AutomationScope::Control);
        assert_eq!(updated.policy_binding, stored.policy_binding);
        assert_eq!(
            updated.shell_policy_set_version_snapshot,
            stored.shell_policy_set_version_snapshot
        );
        assert_eq!(updated.interactive_allowed, stored.interactive_allowed);
        assert_eq!(updated.stdin_allowed, stored.stdin_allowed);
    }

    #[test]
    fn apply_stored_grant_policy_leaves_grant_unchanged_when_no_policy() {
        let grant = make_test_grant("g1", GrantMode::Permanent);
        let updated = apply_stored_grant_policy(grant.clone(), None);
        assert_eq!(updated.grant_scope, grant.grant_scope);
        assert_eq!(updated.file_access, grant.file_access);
        assert_eq!(updated.policy_binding, grant.policy_binding);
    }
}

#[cfg(test)]
mod coverage_boost {
    use super::*;
    use crate::remote_invoke::{Identity, RemoteInvokeConfig};
    use crate::test_support::TestAdminState;

    use base64::Engine;
    use bifrost_core::BifrostError;
    use ring::agreement::{EphemeralPrivateKey, X25519};
    use ring::rand::SystemRandom;
    use serde_json::{json, Value};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[derive(Clone, Copy)]
    enum TestSseBehavior {
        Silent,
        PingThenClose,
    }

    async fn spawn_test_sse_relay(
        behavior: TestSseBehavior,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test SSE relay");
        let addr = listener.local_addr().expect("test SSE relay address");
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut buffer = [0_u8; 1024];
                    loop {
                        let Ok(read) = socket.read(&mut buffer).await else {
                            return;
                        };
                        if read == 0 {
                            return;
                        }
                        request.extend_from_slice(&buffer[..read]);
                        if request.windows(4).any(|window| window == b"\r\n\r\n") {
                            break;
                        }
                    }
                    let request = String::from_utf8_lossy(&request);
                    if request.contains("/v4/remote-invoke/client/stream?") {
                        socket
                            .write_all(
                                b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: keep-alive\r\n\r\n",
                            )
                            .await
                            .expect("write SSE headers");
                        match behavior {
                            TestSseBehavior::Silent => {
                                tokio::time::sleep(Duration::from_secs(5)).await;
                            }
                            TestSseBehavior::PingThenClose => {
                                for _ in 0..3 {
                                    tokio::time::sleep(Duration::from_millis(20)).await;
                                    let payload = "event: ping\ndata: {}\n\n";
                                    let chunk = format!("{:x}\r\n{}\r\n", payload.len(), payload);
                                    socket
                                        .write_all(chunk.as_bytes())
                                        .await
                                        .expect("write SSE ping");
                                }
                                socket
                                    .write_all(b"0\r\n\r\n")
                                    .await
                                    .expect("finish SSE stream");
                            }
                        }
                    } else if request.contains("/v4/remote-invoke/client/active-grants?") {
                        let body = r#"{"code":0,"message":null,"data":[]}"#;
                        let response = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                            body.len(),
                            body,
                        );
                        socket
                            .write_all(response.as_bytes())
                            .await
                            .expect("write active grants response");
                    } else {
                        socket
                            .write_all(
                                b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                            )
                            .await
                            .expect("write not found response");
                    }
                });
            }
        });
        (format!("http://{addr}"), task)
    }

    fn make_test_worker_for_relay(
        relay_url: &str,
        sse_keepalive_ms: u64,
    ) -> (TestAdminState, Arc<RemoteInvokeWorker>) {
        let harness = TestAdminState::builder().build();
        let data_dir = harness.data_dir().to_path_buf();
        let identity = Identity::load_or_create(&data_dir).expect("identity");
        let config = RemoteInvokeConfig {
            enabled: true,
            relay_url: relay_url.to_string(),
            sse_keepalive_ms,
            ..Default::default()
        };
        let relay_client = Arc::new(RelayClient::new(
            relay_url,
            &identity.instance_id,
            &identity.device_name,
            &identity.platform,
        ));
        relay_client.set_auth_token("test-token".to_string());
        let worker = Arc::new(RemoteInvokeWorker {
            config,
            identity,
            sync_manager: None,
            relay_client,
            executor: Arc::new(RemoteInvokeExecutor::new_with_state(
                "127.0.0.1",
                0,
                harness.state(),
            )),
            state: Arc::new(RwLock::new(WorkerState::Disconnected)),
            pending_pairings: Arc::new(RwLock::new(HashMap::new())),
            active_calls: Arc::new(RwLock::new(HashMap::new())),
            early_call_frames: Arc::new(RwLock::new(HashMap::new())),
            early_call_frame_saturated_until: Arc::new(AtomicU64::new(0)),
            call_history_store: Arc::new(CallHistoryStore::new(&data_dir)),
            local_grants: Arc::new(RwLock::new(HashMap::new())),
            grant_crypto: Arc::new(RwLock::new(HashMap::new())),
            grant_crypto_store: Arc::new(GrantCryptoStore::new(&data_dir)),
            grant_policy_store: Arc::new(GrantPolicyStore::new(&data_dir)),
            grant_info_store: Arc::new(GrantInfoStore::new(&data_dir)),
            grant_policy: Arc::new(RwLock::new(HashMap::new())),
            discovery_session: Arc::new(RwLock::new(None)),
            recent_pair_codes: Arc::new(RwLock::new(Vec::new())),
            seen_open_calls: Arc::new(Mutex::new(BoundedReplayCache::new(
                OPEN_CALL_REPLAY_TTL_MS,
                OPEN_CALL_REPLAY_MAX_ENTRIES,
            ))),
            seen_ssh_proofs: Arc::new(Mutex::new(BoundedReplayCache::new(
                SSH_PROOF_REPLAY_TTL_MS,
                SSH_PROOF_REPLAY_MAX_ENTRIES,
            ))),
            ssh_key_store: Arc::new(SshKeyStore::new(&data_dir)),
            shutdown: Arc::new(AtomicBool::new(false)),
            current_stream_id: Arc::new(RwLock::new(None)),
            reconnect_notify: Arc::new(Notify::new()),
        });
        (harness, worker)
    }

    #[tokio::test]
    async fn sse_idle_stream_returns_reconnectable_error() {
        let (relay_url, relay_task) = spawn_test_sse_relay(TestSseBehavior::Silent).await;
        let (_harness, worker) = make_test_worker_for_relay(&relay_url, 20);

        let error = tokio::time::timeout(Duration::from_secs(2), worker.run_sse_session())
            .await
            .expect("silent SSE watchdog test must remain bounded")
            .expect_err("silent SSE must hit the idle watchdog");

        relay_task.abort();
        let message = error.to_string();
        assert!(message.contains("SSE stream idle timeout"), "{message}");
        assert!(message.contains("stream_id="), "{message}");
    }

    #[tokio::test]
    async fn sse_idle_deadline_resets_for_each_received_ping() {
        let (relay_url, relay_task) = spawn_test_sse_relay(TestSseBehavior::PingThenClose).await;
        let (_harness, worker) = make_test_worker_for_relay(&relay_url, 15);
        let started = tokio::time::Instant::now();

        tokio::time::timeout(Duration::from_secs(2), worker.run_sse_session())
            .await
            .expect("SSE ping reset test must remain bounded")
            .expect("periodic SSE pings must keep the stream alive until normal close");

        relay_task.abort();
        assert!(started.elapsed() >= Duration::from_millis(60));
    }

    /// Helper: build a worker whose storage-backed components (SSH key store,
    /// grant stores, call history) are wired directly to the harness data dir
    /// instead of relying on the process-global `bifrost_storage::data_dir()`.
    /// This avoids cross-test interference for SSH-focused tests.
    fn make_ssh_test_worker() -> (TestAdminState, Arc<RemoteInvokeWorker>) {
        let harness = TestAdminState::builder().build();
        let data_dir = harness.data_dir().to_path_buf();

        let identity = Identity::load_or_create(&data_dir).expect("identity");
        let config = RemoteInvokeConfig {
            enabled: true,
            relay_url: "http://127.0.0.1".to_string(),
            ..Default::default()
        };

        let relay_client = Arc::new(RelayClient::new(
            &config.relay_url,
            &identity.instance_id,
            &identity.device_name,
            &identity.platform,
        ));
        let executor = Arc::new(RemoteInvokeExecutor::new_with_state(
            "127.0.0.1",
            0,
            harness.state(),
        ));

        let call_history_store = Arc::new(CallHistoryStore::new(&data_dir));
        let grant_crypto_store = Arc::new(GrantCryptoStore::new(&data_dir));
        let grant_policy_store = Arc::new(GrantPolicyStore::new(&data_dir));
        let grant_info_store = Arc::new(GrantInfoStore::new(&data_dir));
        let ssh_key_store = Arc::new(SshKeyStore::new(&data_dir));

        let worker = Arc::new(RemoteInvokeWorker {
            config,
            identity,
            sync_manager: None,
            relay_client,
            executor,
            state: Arc::new(RwLock::new(WorkerState::Disconnected)),
            pending_pairings: Arc::new(RwLock::new(HashMap::new())),
            active_calls: Arc::new(RwLock::new(HashMap::new())),
            early_call_frames: Arc::new(RwLock::new(HashMap::new())),
            early_call_frame_saturated_until: Arc::new(AtomicU64::new(0)),
            call_history_store,
            local_grants: Arc::new(RwLock::new(HashMap::new())),
            grant_crypto: Arc::new(RwLock::new(HashMap::new())),
            grant_crypto_store,
            grant_policy_store,
            grant_info_store,
            grant_policy: Arc::new(RwLock::new(HashMap::new())),
            discovery_session: Arc::new(RwLock::new(None)),
            recent_pair_codes: Arc::new(RwLock::new(Vec::new())),
            seen_open_calls: Arc::new(Mutex::new(BoundedReplayCache::new(
                OPEN_CALL_REPLAY_TTL_MS,
                OPEN_CALL_REPLAY_MAX_ENTRIES,
            ))),
            seen_ssh_proofs: Arc::new(Mutex::new(BoundedReplayCache::new(
                SSH_PROOF_REPLAY_TTL_MS,
                SSH_PROOF_REPLAY_MAX_ENTRIES,
            ))),
            ssh_key_store,
            shutdown: Arc::new(AtomicBool::new(false)),
            current_stream_id: Arc::new(RwLock::new(None)),
            reconnect_notify: Arc::new(Notify::new()),
        });

        (harness, worker)
    }

    /// Helper: minimal CallInfo identical to the one used in existing tests.
    fn make_call_info(call_id: &str) -> CallInfo {
        CallInfo {
            call_id: call_id.to_string(),
            grant_id: "grant-1".to_string(),
            pairing_id: None,
            client_instance_id: "test-instance".to_string(),
            caller_fingerprint: "test-fp".to_string(),
            auth_method: AuthMethod::PairCode,
            command_kind: CommandKind::QueryReadonly,
            status: CallStatus::Streaming,
            command_summary: CommandSummary {
                command_preview: "status".to_string(),
                ..Default::default()
            },
            command: RemoteCommand {
                kind: CommandKind::QueryReadonly,
                command: "status".to_string(),
                args_json: None,
                query: None,
                policy_id: None,
                exec_mode: None,
                argv: None,
                shell: None,
                command_text: None,
                cwd: None,
                env: None,
                stdin_mode: None,
                timeout_ms: None,
                login: false,
                pty: None,
                output_mode: None,
                stream_mode: None,
                grant_id: None,
                caller_fingerprint: None,
                ssh_fingerprint: None,
                file_access: Default::default(),
                computer_use: Default::default(),
                browser_use: Default::default(),
            },
            source_ip: None,
            caller_display_name: Some("TestCaller".to_string()),
            payload_digest: None,
            stdout_digest: None,
            stderr_digest: None,
            exit_code: None,
            started_at: 1000,
            ended_at: None,
            duration_ms: None,
            bytes_in: None,
            bytes_out: None,
            ssh_key_id: None,
            ssh_key_fingerprint: None,
            policy_id: None,
            exec_mode: None,
            output_mode: None,
            pty_enabled: None,
        }
    }

    /// Helper: build a GrantCryptoMaterial and matching session keys.
    const TEST_CALLER_CALL_NONCE: &str = "caller-call-nonce-000000000001";

    fn build_test_grant_crypto(
        _grant_id: &str,
        call_id: &str,
        _kind: CommandKind,
    ) -> (GrantCryptoMaterial, [u8; 32], [u8; 32], [u8; 32]) {
        let rng = SystemRandom::new();
        let caller_private = EphemeralPrivateKey::generate(&X25519, &rng).expect("caller key");
        let caller_public = caller_private.compute_public_key().expect("caller public");
        let engine = base64::engine::general_purpose::STANDARD;
        let caller_public_b64 = engine.encode(caller_public.as_ref());

        let material = build_grant_crypto_material(
            &caller_public_b64,
            "sha256:test-caller-fp".to_string(),
            String::new(),
        )
        .expect("grant crypto");

        let stdin_key = derive_call_subkey_v3(
            &material.shared_secret,
            call_id,
            TEST_CALLER_CALL_NONCE,
            &material.caller_ephemeral_pub,
            &material.client_ephemeral_pub,
            &material.caller_long_term_fp,
            &material.peer_binding_fp,
            CallSubkeyPurpose::CallerToClientStdin,
        )
        .expect("stdin subkey");
        let stdout_key = derive_call_subkey_v3(
            &material.shared_secret,
            call_id,
            TEST_CALLER_CALL_NONCE,
            &material.caller_ephemeral_pub,
            &material.client_ephemeral_pub,
            &material.caller_long_term_fp,
            &material.peer_binding_fp,
            CallSubkeyPurpose::ClientToCallerStdout,
        )
        .expect("stdout subkey");
        let exit_key = derive_call_subkey_v3(
            &material.shared_secret,
            call_id,
            TEST_CALLER_CALL_NONCE,
            &material.caller_ephemeral_pub,
            &material.client_ephemeral_pub,
            &material.caller_long_term_fp,
            &material.peer_binding_fp,
            CallSubkeyPurpose::ClientToCallerExit,
        )
        .expect("exit subkey");
        (material, stdin_key, stdout_key, exit_key)
    }

    fn encrypt_test_stdin_envelope(
        call_id: &str,
        seq: u64,
        stdin_key: &[u8; 32],
        frame_json: &Value,
    ) -> EncryptedEnvelope {
        let aad = build_call_frame_aad_v3(call_id, seq, FrameDirection::CallerToClient, "stdin");
        let payload = encrypt_call_payload_v3(frame_json, stdin_key, &aad).expect("encrypt stdin");
        EncryptedEnvelope {
            version: payload.version,
            call_id: call_id.to_string(),
            seq,
            direction: FrameDirection::CallerToClient,
            nonce: payload.nonce,
            ciphertext: payload.ciphertext,
            tag: payload.tag,
            aad: payload.aad,
        }
    }

    // ---------------------------------------------------------------------
    // ActiveCallControl helpers
    // ---------------------------------------------------------------------

    #[test]
    fn active_call_mark_cancelled_and_flag() {
        let active =
            ActiveCallControl::new("g1".to_string(), TEST_CALLER_CALL_NONCE.to_string(), 42);
        assert!(!active.is_cancelled());
        active.mark_cancelled();
        assert!(active.is_cancelled());
    }

    #[test]
    fn active_call_update_call_result_streaming_to_completed() {
        let active =
            ActiveCallControl::new("g1".to_string(), TEST_CALLER_CALL_NONCE.to_string(), 1000);
        active.set_call_info(make_call_info("c1"));

        let result = CallResult {
            status: CallStatus::Completed,
            exit_code: 0,
            duration_ms: 123,
            bytes_out: Some(10),
            stdout_digest: Some("out".to_string()),
            stderr_digest: Some("err".to_string()),
        };

        let updated = active
            .update_call_result(result)
            .expect("call should update");
        assert_eq!(updated.status, CallStatus::Completed);
        assert_eq!(updated.exit_code, Some(0));
        assert_eq!(updated.duration_ms, Some(123));
        assert_eq!(updated.bytes_out, Some(10));
        assert_eq!(updated.stdout_digest.as_deref(), Some("out"));
    }

    #[test]
    fn active_call_update_call_result_does_not_override_cancelled() {
        let active =
            ActiveCallControl::new("g1".to_string(), TEST_CALLER_CALL_NONCE.to_string(), 1000);
        let mut info = make_call_info("c1");
        info.status = CallStatus::Cancelled;
        active.set_call_info(info.clone());

        let result = CallResult {
            status: CallStatus::Completed,
            exit_code: 0,
            duration_ms: 1,
            bytes_out: None,
            stdout_digest: None,
            stderr_digest: None,
        };

        assert!(active.update_call_result(result).is_none());
        let stored = active.call_info.lock().clone().expect("call info");
        assert_eq!(stored.status, CallStatus::Cancelled);
    }

    #[test]
    fn active_call_mark_call_cancelled_sets_exit_code_and_status() {
        let active =
            ActiveCallControl::new("g1".to_string(), TEST_CALLER_CALL_NONCE.to_string(), 1_000);
        active.set_call_info(make_call_info("c1"));

        let updated = active
            .mark_call_cancelled(250)
            .expect("call info should exist");
        assert_eq!(updated.status, CallStatus::Cancelled);
        assert_eq!(updated.exit_code, Some(130));
        assert_eq!(updated.duration_ms, Some(250));
        assert!(updated.ended_at.is_some());
    }

    #[tokio::test]
    async fn active_call_send_stdin_errors_without_sender() {
        let active =
            ActiveCallControl::new("g1".to_string(), TEST_CALLER_CALL_NONCE.to_string(), 0);
        let err = active
            .send_stdin(b"hello".to_vec())
            .await
            .expect_err("missing stdin sender should error");
        match err {
            BifrostError::Config(msg) => {
                assert!(msg.contains("not accepting stdin"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[tokio::test]
    async fn active_call_abort_task_clears_joinhandle() {
        let active = Arc::new(ActiveCallControl::new(
            "g1".to_string(),
            TEST_CALLER_CALL_NONCE.to_string(),
            0,
        ));
        let cloned = Arc::clone(&active);
        let handle = tokio::spawn(async move {
            // Long-ish sleep that should be aborted before completion.
            tokio::time::sleep(Duration::from_secs(5)).await;
            cloned.mark_cancelled();
        });
        *active.task.lock() = Some(handle);

        active.abort_task();
        assert!(active.task.lock().is_none());
    }

    // ---------------------------------------------------------------------
    // Small pure helpers
    // ---------------------------------------------------------------------

    #[test]
    fn generate_pair_code_returns_fixed_length_digits() {
        let code = generate_pair_code();
        assert_eq!(code.len() as u32, PAIR_CODE_DIGITS);
        assert!(code.chars().all(|c| c.is_ascii_digit()));
    }

    #[test]
    fn pairing_request_is_alive_uses_ttl_when_no_expires_at() {
        let pairing = TimestampedPairing {
            request: PairingRequest {
                pairing_id: "p1".to_string(),
                caller_info: CallerInfo::default(),
                command_summary: CommandSummary::default(),
                command: RemoteCommand::default(),
                caller_pubkey: String::new(),
                expires_at: None,
                client_ephemeral_pub: None,
                caller_ephemeral_pub: None,
            },
            received_at: 1_000,
            caller_ephemeral_sig: None,
            pair_code_snapshot: None,
        };
        let ttl_ms = 5_000;
        assert!(pairing_request_is_alive(&pairing, 5_999, ttl_ms));
        assert!(!pairing_request_is_alive(&pairing, 6_001, ttl_ms));
    }

    #[test]
    fn parse_relay_timestamp_millis_accepts_integer_value() {
        let value = Value::from(1_234_567_u64);
        assert_eq!(parse_relay_timestamp_millis(&value), Some(1_234_567));
    }

    #[test]
    fn should_apply_call_result_rejects_update_after_cancelled() {
        assert!(!should_apply_call_result(
            CallStatus::Cancelled,
            CallStatus::Completed,
        ));
    }

    #[test]
    fn should_apply_call_result_rejects_cancel_after_completed() {
        assert!(!should_apply_call_result(
            CallStatus::Completed,
            CallStatus::Cancelled,
        ));
    }

    #[test]
    fn build_grant_crypto_material_rejects_invalid_b64() {
        let err = build_grant_crypto_material("not-base64", String::new(), String::new());
        match err {
            Ok(_) => panic!("expected error for invalid base64 caller_ephemeral_pub"),
            Err(BifrostError::Config(msg)) => {
                assert!(msg.contains("invalid caller_ephemeral_pub encoding"));
            }
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }

    // ---------------------------------------------------------------------
    // Encryption / decryption helpers
    // ---------------------------------------------------------------------

    #[test]
    fn decrypt_call_command_errors_when_grant_crypto_missing() {
        let (_harness, worker) = make_ssh_test_worker();
        let payload = EncryptedPayload {
            version: 3,
            nonce: String::new(),
            ciphertext: String::new(),
            tag: String::new(),
            aad: None,
        };
        let err = worker
            .decrypt_call_command(
                "missing-grant",
                "call-1",
                CommandKind::QueryReadonly,
                &payload,
            )
            .expect_err("missing grant should error");
        match err {
            BifrostError::Config(msg) => {
                assert!(msg.contains("missing grant shared secret"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn decrypt_call_command_round_trips_encrypted_command_payload_and_blocks_replay() {
        let (_harness, worker) = make_ssh_test_worker();
        let grant_id = "grant-decrypt";
        let call_id = "call-decrypt";
        let kind = CommandKind::QueryReadonly;

        let (material, _stdin_key, _stdout_key, _exit_key) =
            build_test_grant_crypto(grant_id, call_id, kind);

        let original = RemoteCommand {
            kind,
            command: "status".to_string(),
            args_json: Some("[\"--json\"]".to_string()),
            ..Default::default()
        };

        let payload = crate::remote_invoke::types::encrypt_open_call_command_v3(
            &original,
            &material.shared_secret,
            &material.caller_ephemeral_pub,
            &material.client_ephemeral_pub,
            &worker.identity.instance_id,
            kind,
            TEST_CALLER_CALL_NONCE,
            &material.caller_long_term_fp,
            &material.peer_binding_fp,
            now_millis(),
        )
        .expect("encrypt v3 payload");

        worker
            .grant_crypto
            .write()
            .insert(grant_id.to_string(), material);

        let decrypted = worker
            .decrypt_call_command(grant_id, call_id, kind, &payload)
            .expect("decrypt v3 payload");

        assert_eq!(decrypted.command.kind, original.kind);
        assert_eq!(decrypted.command.command, original.command);
        assert_eq!(decrypted.command.args_json, original.args_json);
        assert_eq!(decrypted.caller_call_nonce, TEST_CALLER_CALL_NONCE);

        // F-01: replaying the same encrypted command under a different call_id MUST fail.
        let replay_err = worker
            .decrypt_call_command(grant_id, "call-decrypt-replay-2", kind, &payload)
            .expect_err("replayed open_call nonce must be rejected across call_id");
        assert!(replay_err.to_string().contains("replayed"));
    }

    #[test]
    fn encrypt_call_exit_round_trips_exit_payload() {
        let grant_id = "grant-exit";
        let call_id = "call-exit";
        let kind = CommandKind::ShellExec;
        let (material, _stdin_key, _stdout_key, exit_key) =
            build_test_grant_crypto(grant_id, call_id, kind);

        let payload = RemoteInvokeWorker::encrypt_call_exit(
            &material,
            call_id,
            TEST_CALLER_CALL_NONCE,
            7,
            Some(42),
            Some("stderr".to_string()),
            3,
            "stdout-sha256".to_string(),
            Some("stderr-sha256".to_string()),
        )
        .expect("encrypt exit");

        let expected_aad =
            build_call_frame_aad_v3(call_id, 0, FrameDirection::ClientToCaller, "exit");
        let decoded: Value =
            decrypt_call_payload_v3(&payload, &exit_key, &expected_aad).expect("decrypt exit");

        assert_eq!(decoded["exit_code"], 7);
        assert_eq!(decoded["duration_ms"], 42);
        assert_eq!(decoded["stderr"], "stderr");
        assert_eq!(decoded["total_frames"], 3);
        assert_eq!(decoded["stdout_sha256"], "stdout-sha256");
        assert_eq!(decoded["stderr_sha256"], "stderr-sha256");
    }

    #[test]
    fn encrypt_call_frame_round_trips_chunk_payload() {
        let grant_id = "grant-frame";
        let call_id = "call-frame";
        let kind = CommandKind::ShellExec;
        let (material, _stdin_key, stdout_key, _exit_key) =
            build_test_grant_crypto(grant_id, call_id, kind);

        let envelope = RemoteInvokeWorker::encrypt_call_frame(
            &material,
            call_id,
            TEST_CALLER_CALL_NONCE,
            1,
            "hello-chunk".to_string(),
        )
        .expect("encrypt frame");

        assert_eq!(envelope.call_id, call_id);
        assert_eq!(envelope.seq, 1);
        assert_eq!(envelope.direction, FrameDirection::ClientToCaller);

        let payload = EncryptedPayload {
            version: envelope.version,
            nonce: envelope.nonce.clone(),
            ciphertext: envelope.ciphertext.clone(),
            tag: envelope.tag.clone(),
            aad: envelope.aad.clone(),
        };
        let expected_aad =
            build_call_frame_aad_v3(call_id, 1, FrameDirection::ClientToCaller, "stdout");
        let decoded: Value =
            decrypt_call_payload_v3(&payload, &stdout_key, &expected_aad).expect("decrypt frame");
        assert_eq!(decoded["chunk"], "hello-chunk");
    }

    // ---------------------------------------------------------------------
    // SSH connect result & route refresh
    // ---------------------------------------------------------------------

    fn make_valid_ssh_connect_event(
        worker: &RemoteInvokeWorker,
        connect_id: &str,
    ) -> (SshConnectEvent, String, String) {
        use ring::signature::{Ed25519KeyPair, KeyPair};
        let active = worker
            .ssh_key_store
            .get_active_key()
            .expect("load active ssh key")
            .expect("active ssh key");
        let ssh_kp =
            Ed25519KeyPair::from_pkcs8(&active.decrypted_private_key_pkcs8).expect("ssh kp");

        let rng = SystemRandom::new();
        let caller_private = EphemeralPrivateKey::generate(&X25519, &rng).expect("caller key");
        let caller_public = caller_private.compute_public_key().expect("caller public");
        let engine = base64::engine::general_purpose::STANDARD;
        let caller_ephemeral_pub = engine.encode(caller_public.as_ref());

        let caller_pop_pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("caller pop pkcs8");
        let caller_pop_kp =
            Ed25519KeyPair::from_pkcs8(caller_pop_pkcs8.as_ref()).expect("caller pop kp");
        const SPKI_PREFIX: [u8; 12] = [
            0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
        ];
        let mut der = Vec::with_capacity(44);
        der.extend_from_slice(&SPKI_PREFIX);
        der.extend_from_slice(caller_pop_kp.public_key().as_ref());
        let caller_pubkey_b64 = engine.encode(&der);
        let caller_fp_hex = sha256_hex(&der);
        let caller_long_term_fp = format!("sha256:{caller_fp_hex}");

        let ts = now_millis();
        let challenge_id = format!("chal-{}", uuid::Uuid::new_v4());
        let challenge = format!("challenge-nonce-{}", uuid::Uuid::new_v4());
        let ssh_payload = crate::remote_invoke::types::build_ssh_e2e_signature_payload(
            &active.record.device_code,
            &active.record.ssh_key_fingerprint,
            &challenge_id,
            &challenge,
            &caller_ephemeral_pub,
            &caller_pubkey_b64,
            ts,
        );
        let ssh_sig = engine.encode(ssh_kp.sign(ssh_payload.as_bytes()).as_ref());
        let proof = crate::remote_invoke::types::SshAuthProof {
            challenge_id,
            challenge,
            timestamp: ts,
            signature: ssh_sig,
        };

        let eph_payload = crate::remote_invoke::types::build_ephemeral_signature_payload_v2(
            &ssh_device_binding_context(&active.record.device_code),
            &caller_long_term_fp,
            &caller_ephemeral_pub,
            ts,
        );
        let eph_sig_raw = engine.encode(caller_pop_kp.sign(eph_payload.as_bytes()).as_ref());
        let caller_ephemeral_sig =
            crate::remote_invoke::types::encode_ephemeral_sig_v2(ts, &eph_sig_raw);

        let caller_info = CallerInfo {
            fingerprint: caller_fp_hex.clone(),
            caller_pubkey: Some(caller_pubkey_b64),
            display_name: Some("Caller".to_string()),
            user_agent: None,
            source_ip: None,
            platform: None,
            hostname: None,
            username: None,
            label: Some("label".to_string()),
            os_version: Some("os".to_string()),
            arch: Some("arch".to_string()),
            caller_ephemeral_sig: Some(caller_ephemeral_sig.clone()),
            ssh_auth_proof: Some(proof.clone()),
        };

        let event = SshConnectEvent {
            connect_id: connect_id.to_string(),
            device_code: active.record.device_code.clone(),
            ssh_key_fingerprint: active.record.ssh_key_fingerprint.clone(),
            caller_ephemeral_pub: Some(caller_ephemeral_pub),
            caller_pubkey: caller_info.caller_pubkey.clone(),
            caller_ephemeral_sig: Some(caller_ephemeral_sig),
            ssh_auth_proof: Some(proof),
            caller_info: Some(caller_info),
            relay_verified: true,
        };
        (event, caller_fp_hex, active.record.ssh_key_fingerprint)
    }

    #[test]
    fn build_ssh_connect_result_rejects_when_relay_not_verified() {
        let (_harness, worker) = make_ssh_test_worker();
        let event = SshConnectEvent {
            connect_id: "c1".to_string(),
            device_code: "dev".to_string(),
            ssh_key_fingerprint: "fp".to_string(),
            caller_ephemeral_pub: None,
            caller_pubkey: None,
            caller_ephemeral_sig: None,
            ssh_auth_proof: None,
            caller_info: None,
            relay_verified: false,
        };

        let result = worker.build_ssh_connect_result(&event);
        assert_eq!(result.connect_id, event.connect_id);
        assert!(matches!(result.status, SshConnectResultStatus::Rejected));
        assert_eq!(result.reason.as_deref(), Some("relay_not_verified"));
        assert!(result.grant_id.is_none());
    }

    #[test]
    fn build_ssh_connect_result_rejects_when_no_active_key() {
        let (_harness, worker) = make_ssh_test_worker();
        let event = SshConnectEvent {
            connect_id: "c2".to_string(),
            device_code: "dev".to_string(),
            ssh_key_fingerprint: "fp".to_string(),
            caller_ephemeral_pub: None,
            caller_pubkey: None,
            caller_ephemeral_sig: None,
            ssh_auth_proof: None,
            caller_info: None,
            relay_verified: true,
        };

        let result = worker.build_ssh_connect_result(&event);
        assert!(matches!(result.status, SshConnectResultStatus::Rejected));
        assert_eq!(result.reason.as_deref(), Some("ssh_key_not_found"));
        assert!(result.grant_id.is_none());
    }

    #[test]
    fn build_ssh_connect_result_rejects_on_device_code_mismatch() {
        let (_harness, worker) = make_ssh_test_worker();
        let material = worker
            .ssh_key_store
            .create_or_replace_key("label".to_string(), GrantMode::Permanent)
            .expect("create ssh key");

        let event = SshConnectEvent {
            connect_id: "c3".to_string(),
            device_code: "other-device".to_string(),
            ssh_key_fingerprint: material.record.ssh_key_fingerprint.clone(),
            caller_ephemeral_pub: None,
            caller_pubkey: None,
            caller_ephemeral_sig: None,
            ssh_auth_proof: None,
            caller_info: None,
            relay_verified: true,
        };

        let result = worker.build_ssh_connect_result(&event);
        assert!(matches!(result.status, SshConnectResultStatus::Rejected));
        assert_eq!(result.reason.as_deref(), Some("ssh_key_not_found"));
    }

    #[test]
    fn build_ssh_connect_result_rejects_on_fingerprint_mismatch() {
        let (_harness, worker) = make_ssh_test_worker();
        let material = worker
            .ssh_key_store
            .create_or_replace_key("label".to_string(), GrantMode::Permanent)
            .expect("create ssh key");

        let event = SshConnectEvent {
            connect_id: "c4".to_string(),
            device_code: material.record.device_code.clone(),
            ssh_key_fingerprint: "wrong-fp".to_string(),
            caller_ephemeral_pub: None,
            caller_pubkey: None,
            caller_ephemeral_sig: None,
            ssh_auth_proof: None,
            caller_info: None,
            relay_verified: true,
        };

        let result = worker.build_ssh_connect_result(&event);
        assert!(matches!(result.status, SshConnectResultStatus::Rejected));
        assert_eq!(
            result.reason.as_deref(),
            Some("ssh_key_fingerprint_mismatch")
        );
    }

    #[test]
    fn build_ssh_connect_result_rejects_when_caller_ephemeral_pub_missing() {
        let (_harness, worker) = make_ssh_test_worker();
        let material = worker
            .ssh_key_store
            .create_or_replace_key("label".to_string(), GrantMode::Permanent)
            .expect("create ssh key");

        let event = SshConnectEvent {
            connect_id: "c5".to_string(),
            device_code: material.record.device_code.clone(),
            ssh_key_fingerprint: material.record.ssh_key_fingerprint.clone(),
            caller_ephemeral_pub: None,
            caller_pubkey: None,
            caller_ephemeral_sig: None,
            ssh_auth_proof: None,
            caller_info: None,
            relay_verified: true,
        };

        let result = worker.build_ssh_connect_result(&event);
        assert!(matches!(result.status, SshConnectResultStatus::Rejected));
        assert_eq!(
            result.reason.as_deref(),
            Some("caller_ephemeral_pub is required for encrypted ssh remote commands"),
        );
    }

    #[test]
    fn build_ssh_connect_result_rejects_relay_verified_without_ssh_e2e_proof() {
        let (_harness, worker) = make_ssh_test_worker();
        worker
            .ssh_key_store
            .create_or_replace_key("label".to_string(), GrantMode::Permanent)
            .expect("create ssh key");

        let (mut event, _, _) = make_valid_ssh_connect_event(&worker, "c6-no-proof");
        event.ssh_auth_proof = None;
        if let Some(ci) = event.caller_info.as_mut() {
            ci.ssh_auth_proof = None;
        }

        let result = worker.build_ssh_connect_result(&event);
        assert!(matches!(result.status, SshConnectResultStatus::Rejected));
        assert_eq!(result.reason.as_deref(), Some("ssh_auth_proof_required"));
    }

    #[test]
    fn build_ssh_connect_result_rejects_swapped_caller_ephemeral_pub() {
        let (_harness, worker) = make_ssh_test_worker();
        worker
            .ssh_key_store
            .create_or_replace_key("label".to_string(), GrantMode::Permanent)
            .expect("create ssh key");

        let (mut event, _, _) = make_valid_ssh_connect_event(&worker, "c6-tampered-eph");
        // Simulate MITM replacing caller_ephemeral_pub in transit after SSH signing.
        event.caller_ephemeral_pub =
            Some("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_string());

        let result = worker.build_ssh_connect_result(&event);
        assert!(matches!(result.status, SshConnectResultStatus::Rejected));
        assert_eq!(result.reason.as_deref(), Some("ssh_e2e_signature_invalid"));
    }

    #[test]
    fn build_ssh_connect_result_approves_with_valid_e2e_proof_and_blocks_replay() {
        let (_harness, worker) = make_ssh_test_worker();
        worker
            .ssh_key_store
            .create_or_replace_key("label".to_string(), GrantMode::Permanent)
            .expect("create ssh key");

        let (event, caller_fp_hex, ssh_fp) = make_valid_ssh_connect_event(&worker, "c7");

        let result = worker.build_ssh_connect_result(&event);
        assert!(matches!(result.status, SshConnectResultStatus::Approved));
        assert_eq!(result.connect_id, event.connect_id);
        assert_eq!(
            result.caller_fingerprint.as_deref(),
            Some(caller_fp_hex.as_str())
        );
        assert_eq!(result.ssh_key_fingerprint.as_deref(), Some(ssh_fp.as_str()));
        assert_eq!(result.grant_mode, Some(GrantMode::Permanent));
        assert!(result.grant_id.is_some());
        assert!(result.client_long_term_pubkey.is_some());
        assert!(result.client_ephemeral_sig.is_some());

        // Replaying the exact same ssh_auth_proof MUST be rejected.
        let replay = worker.build_ssh_connect_result(&event);
        assert!(matches!(replay.status, SshConnectResultStatus::Rejected));
        assert_eq!(replay.reason.as_deref(), Some("ssh_auth_proof_replayed"));
    }

    #[test]
    fn trigger_ssh_route_refresh_sets_state_to_reconnecting() {
        let (_harness, worker) = make_ssh_test_worker();
        assert_ne!(worker.state(), WorkerState::Reconnecting);
        worker.trigger_ssh_route_refresh();
        assert_eq!(worker.state(), WorkerState::Reconnecting);
    }

    #[test]
    fn export_active_ssh_key_round_trips_after_create() {
        let (_harness, worker) = make_ssh_test_worker();

        let material = worker
            .create_ssh_key("export-key".to_string(), GrantMode::Permanent, None)
            .expect("create ssh key");

        let exported = worker
            .export_active_ssh_key()
            .expect("export active key")
            .expect("active key should exist");
        assert_eq!(exported.record.id, material.record.id);
    }

    #[test]
    fn create_ssh_key_creates_active_key_and_seeds_policy() {
        let (_harness, worker) = make_ssh_test_worker();

        let material = worker
            .create_ssh_key("test-key".to_string(), GrantMode::Permanent, None)
            .expect("create ssh key");

        let exported = worker
            .export_active_ssh_key()
            .expect("export active key")
            .expect("active key should exist");

        assert_eq!(exported.record.id, material.record.id);
        assert_eq!(exported.record.label, "test-key");
    }

    #[test]
    fn update_ssh_key_updates_label_and_mode() {
        let (_harness, worker) = make_ssh_test_worker();
        let material = worker
            .create_ssh_key("old-label".to_string(), GrantMode::Permanent, None)
            .expect("create ssh key");

        let updated = worker
            .update_ssh_key(
                Some("new-label".to_string()),
                Some(GrantMode::ThirtyMinutes),
            )
            .expect("update key")
            .expect("key should exist");

        assert_eq!(updated.id, material.record.id);
        assert_eq!(updated.label, "new-label");
        assert_eq!(updated.grant_mode, GrantMode::ThirtyMinutes);
    }

    #[test]
    fn update_ssh_key_returns_none_when_no_active_key() {
        let (_harness, worker) = make_ssh_test_worker();
        let updated = worker
            .update_ssh_key(None, None)
            .expect("update without key");
        assert!(updated.is_none());
    }

    #[test]
    fn reset_ssh_key_rotates_active_key() {
        let (_harness, worker) = make_ssh_test_worker();
        let original = worker
            .create_ssh_key("reset-label".to_string(), GrantMode::Permanent, None)
            .expect("create ssh key");

        let reset = worker
            .reset_ssh_key()
            .expect("reset result")
            .expect("reset should return material");

        assert_ne!(reset.record.id, original.record.id);

        let active = worker
            .export_active_ssh_key()
            .expect("export active")
            .expect("active key");
        assert_eq!(active.record.id, reset.record.id);
    }

    #[test]
    fn revoke_ssh_key_revokes_and_clears_local_grants() {
        let (_harness, worker) = make_ssh_test_worker();
        let material = worker
            .create_ssh_key("revoke-label".to_string(), GrantMode::Permanent, None)
            .expect("create ssh key");

        let grant = GrantInfo {
            grant_id: "ssh-grant".to_string(),
            client_instance_id: "inst".to_string(),
            caller_fingerprint: "fp".to_string(),
            caller_display_name: None,
            label: None,
            grant_mode: GrantMode::Permanent,
            grant_scope: GrantScope::RemoteQuery,
            file_access: FileAccessScope::None,
            computer_use: Default::default(),
            browser_use: Default::default(),
            auth_method: AuthMethod::SshPublickey,
            status: GrantStatus::Active,
            first_authorized_at: now_millis(),
            last_command_at: None,
            expires_at: None,
            last_used_at: None,
            max_calls: None,
            remaining_calls: None,
            use_count: 0,
            ssh_key_id: Some(material.record.id.clone()),
            ssh_key_fingerprint: Some(material.record.ssh_key_fingerprint.clone()),
            caller_ephemeral_pub: None,
            client_ephemeral_pub: None,
            policy_binding: None,
            shell_policy_set_version_snapshot: None,
            interactive_allowed: None,
            stdin_allowed: None,
            os_version: None,
            arch: None,
        };
        worker
            .local_grants
            .write()
            .insert(grant.grant_id.clone(), grant);

        let revoked = worker.revoke_ssh_key().expect("revoke key");
        assert!(revoked.is_some());
        assert!(worker.local_grants.read().get("ssh-grant").is_none());
    }

    #[test]
    fn ensure_active_ssh_file_access_policy_returns_none_without_key() {
        let (_harness, worker) = make_ssh_test_worker();
        let result = worker
            .ensure_active_ssh_file_access_policy()
            .expect("ensure policy");
        assert!(result.is_none());
    }

    #[test]
    fn ensure_active_ssh_file_access_policy_returns_some_with_key() {
        let (_harness, worker) = make_ssh_test_worker();
        worker
            .create_ssh_key("policy-label".to_string(), GrantMode::Permanent, None)
            .expect("create ssh key");

        let result = worker
            .ensure_active_ssh_file_access_policy()
            .expect("ensure policy");
        assert!(result.is_some());
    }

    #[test]
    fn ensure_active_ssh_file_access_policy_migrates_legacy_full_ops() {
        let (_harness, worker) = make_ssh_test_worker();
        let material = worker
            .create_ssh_key(
                "legacy-policy-label".to_string(),
                GrantMode::Permanent,
                None,
            )
            .expect("create ssh key");
        let legacy_ops = file_policy_full_ops()
            .into_iter()
            .filter(|op| {
                !matches!(
                    op,
                    bifrost_core::file_access::FileOp::ReadMany
                        | bifrost_core::file_access::FileOp::Outline
                )
            })
            .collect::<Vec<_>>();

        let mut cfg = crate::remote_invoke::file_policy_store::load_raw_config();
        let grant = cfg
            .grants
            .iter_mut()
            .find(|grant| {
                grant.match_.ssh_fingerprint.as_deref()
                    == Some(material.record.ssh_key_fingerprint.as_str())
            })
            .expect("seeded ssh file-access grant");
        grant.ops = legacy_ops;
        crate::remote_invoke::file_policy_store::save_raw_config(&cfg)
            .expect("save legacy file-access config");

        worker
            .ensure_active_ssh_file_access_policy()
            .expect("ensure policy");

        let cfg = crate::remote_invoke::file_policy_store::load_raw_config();
        let grant = cfg
            .grants
            .iter()
            .find(|grant| {
                grant.match_.ssh_fingerprint.as_deref()
                    == Some(material.record.ssh_key_fingerprint.as_str())
            })
            .expect("migrated ssh file-access grant");
        assert!(grant
            .ops
            .contains(&bifrost_core::file_access::FileOp::ReadMany));
        assert!(grant
            .ops
            .contains(&bifrost_core::file_access::FileOp::Outline));
        assert_eq!(grant.ops.len(), file_policy_full_ops().len());
    }

    // ---------------------------------------------------------------------
    // Sleep helper
    // ---------------------------------------------------------------------

    #[tokio::test]
    async fn sleep_with_shutdown_check_returns_after_delay() {
        let (_harness, worker) = make_ssh_test_worker();
        worker.sleep_with_shutdown_check(5).await;
    }

    #[tokio::test]
    async fn sleep_with_shutdown_check_returns_on_reconnect_notify() {
        let (_harness, worker) = make_ssh_test_worker();
        let notify_worker = Arc::clone(&worker);
        let handle = tokio::spawn(async move {
            notify_worker.sleep_with_shutdown_check(5_000).await;
        });
        // Give the spawned task a moment to start and then trigger reconnect.
        tokio::time::sleep(Duration::from_millis(10)).await;
        worker.reconnect_notify.notify_waiters();
        // The task should finish quickly instead of waiting for the full delay.
        tokio::time::timeout(Duration::from_millis(100), handle)
            .await
            .expect("sleep_with_shutdown_check should wake early")
            .expect("task join");
    }

    // ---------------------------------------------------------------------
    // apply_cancelled_call
    // ---------------------------------------------------------------------

    #[test]
    fn apply_cancelled_call_updates_active_call_and_persists_history() {
        let (_harness, worker) = make_ssh_test_worker();
        let call_id = "call-cancel-active";

        let active_call = Arc::new(ActiveCallControl::new(
            "grant-1".to_string(),
            TEST_CALLER_CALL_NONCE.to_string(),
            now_millis(),
        ));
        let mut info = make_call_info(call_id);
        info.started_at = now_millis();
        active_call.set_call_info(info.clone());
        worker
            .active_calls
            .write()
            .insert(call_id.to_string(), Arc::clone(&active_call));

        worker.apply_cancelled_call(call_id);

        assert!(!worker.active_calls.read().contains_key(call_id));
        let stored = worker
            .get_call(call_id)
            .expect("cancelled call should be persisted");
        assert_eq!(stored.status, CallStatus::Cancelled);
        assert_eq!(stored.exit_code, Some(130));
        assert!(stored.duration_ms.is_some());
        assert!(stored.ended_at.is_some());
    }

    #[test]
    fn apply_cancelled_call_updates_persisted_call_when_not_active() {
        let (_harness, worker) = make_ssh_test_worker();
        let call_id = "call-cancel-history";
        let mut info = make_call_info(call_id);
        info.started_at = now_millis();
        worker.persist_call_history_entry(&info);

        worker.apply_cancelled_call(call_id);

        let stored = worker
            .get_call(call_id)
            .expect("cancelled call should be persisted");
        assert_eq!(stored.status, CallStatus::Cancelled);
        assert_eq!(stored.exit_code, Some(130));
        assert!(stored.duration_ms.is_some());
        assert!(stored.ended_at.is_some());
    }

    #[test]
    fn apply_cancelled_call_noop_when_unknown_call() {
        let (_harness, worker) = make_ssh_test_worker();
        worker.apply_cancelled_call("missing-call-id");
        // Nothing to assert beyond "no panic"; this exercises the debug! branch.
    }

    // ---------------------------------------------------------------------
    // list_grants_and_cleanup & revoke_local_ssh_grants
    // ---------------------------------------------------------------------

    fn grant_fixture(grant_id: &str, timestamp: u64) -> GrantInfo {
        GrantInfo {
            grant_id: grant_id.to_string(),
            client_instance_id: "inst".to_string(),
            caller_fingerprint: format!("fp-{grant_id}"),
            caller_display_name: None,
            label: None,
            grant_mode: GrantMode::Permanent,
            grant_scope: GrantScope::RemoteQuery,
            file_access: FileAccessScope::None,
            computer_use: Default::default(),
            browser_use: Default::default(),
            auth_method: AuthMethod::PairCode,
            status: GrantStatus::Active,
            first_authorized_at: timestamp,
            last_command_at: None,
            expires_at: None,
            last_used_at: None,
            max_calls: None,
            remaining_calls: None,
            use_count: 0,
            ssh_key_id: None,
            ssh_key_fingerprint: None,
            caller_ephemeral_pub: None,
            client_ephemeral_pub: None,
            policy_binding: None,
            shell_policy_set_version_snapshot: None,
            interactive_allowed: None,
            stdin_allowed: None,
            os_version: None,
            arch: None,
        }
    }

    #[test]
    fn list_grants_and_cleanup_returns_live_and_prunes_dead() {
        let (_harness, worker) = make_ssh_test_worker();
        let now = now_millis();
        let grant_live = grant_fixture("live", now);
        let mut grant_dead = grant_live.clone();
        grant_dead.grant_id = "dead".to_string();
        grant_dead.status = GrantStatus::Expired;

        worker
            .local_grants
            .write()
            .insert(grant_live.grant_id.clone(), grant_live);
        worker
            .local_grants
            .write()
            .insert(grant_dead.grant_id.clone(), grant_dead);

        let live_values = worker.list_grants_and_cleanup();
        assert_eq!(live_values.len(), 1);
        assert_eq!(live_values[0]["grant_id"], "live");
        assert!(worker.local_grants.read().get("dead").is_none());
    }

    #[test]
    fn list_grants_and_cleanup_prunes_stale_inactive_grants() {
        let (_harness, worker) = make_ssh_test_worker();
        let now = now_millis();
        let stale_at = now.saturating_sub(STALE_GRANT_RETENTION_MS + 1);
        // Cleanup reads the clock again, so keep the live fixture comfortably
        // inside the retention window even under instrumented parallel tests.
        let recent_at = now.saturating_sub(STALE_GRANT_RETENTION_MS / 2);
        let boundary = grant_fixture("boundary", now - STALE_GRANT_RETENTION_MS);
        assert!(!is_grant_info_stale(&boundary, now));
        assert!(is_grant_info_stale(&boundary, now + 1));
        let mut recently_used = grant_fixture("recently-used", stale_at);
        recently_used.last_command_at = Some(now);

        for grant in [
            grant_fixture("stale", stale_at),
            grant_fixture("recent", recent_at),
            recently_used,
        ] {
            worker
                .local_grants
                .write()
                .insert(grant.grant_id.clone(), grant);
        }

        let live_values = worker.list_grants_and_cleanup();
        let live_ids = live_values
            .iter()
            .filter_map(|value| value.get("grant_id").and_then(Value::as_str))
            .collect::<HashSet<_>>();

        assert!(!live_ids.contains("stale"));
        assert!(live_ids.contains("recent"));
        assert!(live_ids.contains("recently-used"));
        assert!(worker.local_grants.read().get("stale").is_none());
    }

    #[test]
    fn list_grants_and_cleanup_keeps_stale_grant_with_active_call() {
        let (_harness, worker) = make_ssh_test_worker();
        let now = now_millis();
        let stale_at = now.saturating_sub(STALE_GRANT_RETENTION_MS + 1);
        let grant = grant_fixture("running", stale_at);
        worker
            .local_grants
            .write()
            .insert(grant.grant_id.clone(), grant);
        worker.active_calls.write().insert(
            "call-running".to_string(),
            Arc::new(ActiveCallControl::new(
                "running".to_string(),
                TEST_CALLER_CALL_NONCE.to_string(),
                now,
            )),
        );

        let live_values = worker.list_grants_and_cleanup();

        assert_eq!(live_values.len(), 1);
        assert_eq!(live_values[0]["grant_id"], "running");
        assert!(worker.local_grants.read().get("running").is_some());
    }

    #[test]
    fn list_grants_and_cleanup_keeps_dead_grant_with_active_call() {
        let (_harness, worker) = make_ssh_test_worker();
        let now = now_millis();
        let mut grant = grant_fixture("consumed-running", now);
        grant.status = GrantStatus::Consumed;
        worker
            .local_grants
            .write()
            .insert(grant.grant_id.clone(), grant);
        worker.active_calls.write().insert(
            "call-consumed-running".to_string(),
            Arc::new(ActiveCallControl::new(
                "consumed-running".to_string(),
                TEST_CALLER_CALL_NONCE.to_string(),
                now,
            )),
        );

        let live_values = worker.list_grants_and_cleanup();

        assert_eq!(live_values.len(), 1);
        assert_eq!(live_values[0]["grant_id"], "consumed-running");
        assert!(worker.local_grants.read().get("consumed-running").is_some());
    }

    #[test]
    fn list_grants_and_cleanup_restores_persisted_grants() {
        let (_harness, worker) = make_ssh_test_worker();
        let now = now_millis();
        let mut grant = grant_fixture("persisted-only", now);
        grant.auth_method = AuthMethod::SshPublickey;
        grant.ssh_key_id = Some("ssh-key-1".to_string());
        grant.ssh_key_fingerprint = Some("ssh-fp".to_string());
        grant.caller_ephemeral_pub = Some("caller-eph".to_string());
        grant.client_ephemeral_pub = Some("client-eph".to_string());
        worker.persist_grant_info(&grant.grant_id, &grant);
        worker.persist_grant_crypto(
            &grant.grant_id,
            &GrantCryptoMaterial {
                shared_secret: vec![1, 2, 3],
                caller_ephemeral_pub: "caller-eph".to_string(),
                client_ephemeral_pub: "client-eph".to_string(),
                caller_long_term_fp: String::new(),
                peer_binding_fp: String::new(),
            },
        );
        assert!(worker.local_grants.read().is_empty());

        let live_values = worker.list_grants_and_cleanup();

        assert_eq!(live_values.len(), 1);
        assert_eq!(live_values[0]["grant_id"], "persisted-only");
        assert!(worker.local_grants.read().get("persisted-only").is_some());
        assert!(worker.grant_crypto.read().get("persisted-only").is_some());
    }

    #[test]
    fn relay_orphan_reconcile_keeps_recent_ssh_grant_temporarily() {
        let now = now_millis();
        let mut recent_ssh = grant_fixture("recent-ssh", now);
        recent_ssh.auth_method = AuthMethod::SshPublickey;
        recent_ssh.ssh_key_id = Some("ssh-key-1".to_string());
        recent_ssh.ssh_key_fingerprint = Some("ssh-fp".to_string());

        assert!(!should_purge_relay_orphan_grant(&recent_ssh, now));

        let mut old_ssh = recent_ssh.clone();
        old_ssh.first_authorized_at = now.saturating_sub(RECENT_SSH_GRANT_RECONCILE_GRACE_MS + 1);
        assert!(should_purge_relay_orphan_grant(&old_ssh, now));

        let mut pair_code = recent_ssh;
        pair_code.auth_method = AuthMethod::PairCode;
        assert!(should_purge_relay_orphan_grant(&pair_code, now));
    }

    #[test]
    fn revoke_local_ssh_grants_revokes_ssh_grants_without_filter() {
        let (_harness, worker) = make_ssh_test_worker();

        let ssh_grant = GrantInfo {
            grant_id: "ssh-grant".to_string(),
            client_instance_id: "inst".to_string(),
            caller_fingerprint: "fp".to_string(),
            caller_display_name: None,
            label: None,
            grant_mode: GrantMode::Permanent,
            grant_scope: GrantScope::RemoteQuery,
            file_access: FileAccessScope::None,
            computer_use: Default::default(),
            browser_use: Default::default(),
            auth_method: AuthMethod::SshPublickey,
            status: GrantStatus::Active,
            first_authorized_at: now_millis(),
            last_command_at: None,
            expires_at: None,
            last_used_at: None,
            max_calls: None,
            remaining_calls: None,
            use_count: 0,
            ssh_key_id: Some("ssh-key-1".to_string()),
            ssh_key_fingerprint: Some("ssh-fp".to_string()),
            caller_ephemeral_pub: None,
            client_ephemeral_pub: None,
            policy_binding: None,
            shell_policy_set_version_snapshot: None,
            interactive_allowed: None,
            stdin_allowed: None,
            os_version: None,
            arch: None,
        };
        worker
            .local_grants
            .write()
            .insert(ssh_grant.grant_id.clone(), ssh_grant);

        worker.revoke_local_ssh_grants(None);
        assert!(worker.local_grants.read().get("ssh-grant").is_none());
    }

    #[test]
    fn revoke_local_ssh_grants_keeps_other_auth_methods_and_filtered_keys() {
        let (_harness, worker) = make_ssh_test_worker();

        let grant_pair = GrantInfo {
            grant_id: "pair-grant".to_string(),
            client_instance_id: "inst".to_string(),
            caller_fingerprint: "fp".to_string(),
            caller_display_name: None,
            label: None,
            grant_mode: GrantMode::Permanent,
            grant_scope: GrantScope::RemoteQuery,
            file_access: FileAccessScope::None,
            computer_use: Default::default(),
            browser_use: Default::default(),
            auth_method: AuthMethod::PairCode,
            status: GrantStatus::Active,
            first_authorized_at: now_millis(),
            last_command_at: None,
            expires_at: None,
            last_used_at: None,
            max_calls: None,
            remaining_calls: None,
            use_count: 0,
            ssh_key_id: None,
            ssh_key_fingerprint: None,
            caller_ephemeral_pub: None,
            client_ephemeral_pub: None,
            policy_binding: None,
            shell_policy_set_version_snapshot: None,
            interactive_allowed: None,
            stdin_allowed: None,
            os_version: None,
            arch: None,
        };
        let grant_ssh_other = GrantInfo {
            grant_id: "ssh-other".to_string(),
            auth_method: AuthMethod::SshPublickey,
            ssh_key_id: Some("other-key".to_string()),
            ..grant_pair.clone()
        };
        let grant_ssh_target = GrantInfo {
            grant_id: "ssh-target".to_string(),
            auth_method: AuthMethod::SshPublickey,
            ssh_key_id: Some("target-key".to_string()),
            ..grant_pair.clone()
        };

        let mut grants = worker.local_grants.write();
        grants.insert(grant_pair.grant_id.clone(), grant_pair);
        grants.insert(grant_ssh_other.grant_id.clone(), grant_ssh_other);
        grants.insert(grant_ssh_target.grant_id.clone(), grant_ssh_target);
        drop(grants);

        worker.revoke_local_ssh_grants(Some("target-key"));

        let grants = worker.local_grants.read();
        assert!(grants.get("pair-grant").is_some());
        assert!(grants.get("ssh-other").is_some());
        assert!(grants.get("ssh-target").is_none());
    }

    // ---------------------------------------------------------------------
    // dispatch_sse_event & handle_call_frame
    // ---------------------------------------------------------------------

    #[tokio::test]
    async fn dispatch_sse_event_parsing_pairing_request_sets_pending() {
        let (_harness, worker) = make_ssh_test_worker();
        let payload = json!({
            "pairing_id": "pair-1",
            "caller_fingerprint": "fp",
            "expires_at": 0
        });

        worker
            .dispatch_sse_event("pairing_request", &payload.to_string())
            .await;

        let pending = worker.pending_pairings();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].pairing_id, "pair-1");
    }

    #[tokio::test]
    async fn handle_pairing_request_missing_pairing_id_is_ignored() {
        let (_harness, worker) = make_ssh_test_worker();
        let payload = json!({
            "caller_fingerprint": "fp-missing",
            "command_summary": {},
            "command": {},
            "caller_pubkey": "",
        });

        worker.handle_pairing_request(payload).await;

        assert!(worker.pending_pairings().is_empty());
    }

    #[tokio::test]
    async fn handle_pairing_request_uses_caller_info_when_present() {
        let (_harness, worker) = make_ssh_test_worker();
        let payload = json!({
            "pairing_id": "pair-ci",
            "caller_info": {
                "fingerprint": "fp-ci",
                "display_name": "Display Name",
                "hostname": "host-ci"
            },
            "command_summary": {},
            "command": {},
            "caller_pubkey": "pubkey-ci",
        });

        worker.handle_pairing_request(payload).await;

        let pending = worker.pending_pairings();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].pairing_id, "pair-ci");
        assert_eq!(pending[0].caller_info.fingerprint, "fp-ci");
        assert_eq!(
            pending[0].caller_info.display_name.as_deref(),
            Some("Display Name")
        );
        assert_eq!(pending[0].caller_info.hostname.as_deref(), Some("host-ci"));
    }

    #[tokio::test]
    async fn dispatch_sse_event_call_cancel_delegates_to_apply_cancelled_call() {
        let (_harness, worker) = make_ssh_test_worker();
        let call_id = "call-from-cancel";
        let mut info = make_call_info(call_id);
        info.started_at = now_millis();
        worker.persist_call_history_entry(&info);

        let payload = json!({ "call_id": call_id });
        worker
            .dispatch_sse_event("call_cancel", &payload.to_string())
            .await;

        let stored = worker
            .get_call(call_id)
            .expect("cancelled call should exist");
        assert_eq!(stored.status, CallStatus::Cancelled);
        assert_eq!(stored.exit_code, Some(130));
    }

    #[tokio::test]
    async fn dispatch_sse_event_client_hello_ack_does_not_change_state() {
        let (_harness, worker) = make_ssh_test_worker();
        assert_eq!(worker.state(), WorkerState::Disconnected);
        worker.dispatch_sse_event("client_hello_ack", "{}").await;
        assert_eq!(worker.state(), WorkerState::Disconnected);
    }

    #[tokio::test]
    async fn dispatch_sse_event_ping_is_noop() {
        let (_harness, worker) = make_ssh_test_worker();
        worker.dispatch_sse_event("ping", "{}").await;
        // State should remain unchanged.
        assert_eq!(worker.state(), WorkerState::Disconnected);
    }

    #[tokio::test]
    async fn dispatch_sse_event_replaced_sets_state_disconnected() {
        let (_harness, worker) = make_ssh_test_worker();
        // Initial state is Disconnected; calling replaced should keep it Disconnected.
        worker.dispatch_sse_event("replaced", "{}").await;
        assert_eq!(worker.state(), WorkerState::Disconnected);
    }

    #[tokio::test]
    async fn dispatch_sse_event_unknown_event_is_ignored() {
        let (_harness, worker) = make_ssh_test_worker();
        worker.dispatch_sse_event("unknown_event", "{}").await;
        // No panic and no state change.
        assert_eq!(worker.state(), WorkerState::Disconnected);
    }

    #[tokio::test]
    async fn handle_call_frame_forwards_plain_bytes_via_stdin_channel() {
        let (_harness, worker) = make_ssh_test_worker();
        let grant_id = "grant-frame-stdin";
        let call_id = "call-frame-stdin";
        let kind = CommandKind::ShellExec;
        let (material, stdin_key, _stdout_key, _exit_key) =
            build_test_grant_crypto(grant_id, call_id, kind);

        worker
            .grant_crypto
            .write()
            .insert(grant_id.to_string(), material.clone());

        let active_call = Arc::new(ActiveCallControl::new(
            grant_id.to_string(),
            TEST_CALLER_CALL_NONCE.to_string(),
            now_millis(),
        ));
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        active_call.set_stdin_sender(tx);
        worker
            .active_calls
            .write()
            .insert(call_id.to_string(), Arc::clone(&active_call));

        let frame_json = json!({ "data": "hello-stdin" });
        let envelope = encrypt_test_stdin_envelope(call_id, 1, &stdin_key, &frame_json);
        let data = json!({
            "call_id": call_id,
            "envelope_json": serde_json::to_string(&envelope).unwrap(),
        });

        worker.handle_call_frame(data).await;

        let received = rx.recv().await.expect("stdin bytes should arrive");
        assert_eq!(received, b"hello-stdin".to_vec());
    }

    #[tokio::test]
    async fn handle_call_frame_buffers_until_active_call_accepts_stdin() {
        let (_harness, worker) = make_ssh_test_worker();
        let grant_id = "grant-frame-early-stdin";
        let call_id = "call-frame-early-stdin";
        let kind = CommandKind::ShellExec;
        let (material, stdin_key, _stdout_key, _exit_key) =
            build_test_grant_crypto(grant_id, call_id, kind);

        worker
            .grant_crypto
            .write()
            .insert(grant_id.to_string(), material.clone());

        let frame_json = json!({ "data": "early-stdin" });
        let envelope = encrypt_test_stdin_envelope(call_id, 1, &stdin_key, &frame_json);
        let data = json!({
            "call_id": call_id,
            "envelope_json": serde_json::to_string(&envelope).unwrap(),
        });

        worker.handle_call_frame(data).await;
        assert_eq!(
            worker
                .early_call_frames
                .read()
                .get(call_id)
                .map(|pending| pending.frames.len()),
            Some(1)
        );

        let active_call = Arc::new(ActiveCallControl::new(
            grant_id.to_string(),
            TEST_CALLER_CALL_NONCE.to_string(),
            now_millis(),
        ));
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        active_call.set_stdin_sender(tx);
        worker
            .active_calls
            .write()
            .insert(call_id.to_string(), Arc::clone(&active_call));
        worker
            .flush_early_call_frames(call_id, &active_call)
            .await
            .expect("flush early stdin");

        let received = rx.recv().await.expect("early stdin bytes should replay");
        assert_eq!(received, b"early-stdin".to_vec());
        assert!(!worker.early_call_frames.read().contains_key(call_id));
    }

    #[tokio::test]
    async fn early_call_frame_buffer_preserves_more_than_legacy_sixteen_frames() {
        let (_harness, worker) = make_ssh_test_worker();
        let grant_id = "grant-frame-early-many";
        let call_id = "call-frame-early-many";
        let kind = CommandKind::ShellExec;
        let (material, stdin_key, _stdout_key, _exit_key) =
            build_test_grant_crypto(grant_id, call_id, kind);
        worker
            .grant_crypto
            .write()
            .insert(grant_id.to_string(), material);

        for seq in 1..=20_u64 {
            let frame_json = json!({ "data": format!("frame-{seq}\n") });
            let envelope = encrypt_test_stdin_envelope(call_id, seq, &stdin_key, &frame_json);
            worker
                .handle_call_frame(json!({
                    "call_id": call_id,
                    "envelope_json": serde_json::to_string(&envelope).unwrap(),
                }))
                .await;
        }

        let active_call = Arc::new(ActiveCallControl::new(
            grant_id.to_string(),
            TEST_CALLER_CALL_NONCE.to_string(),
            now_millis(),
        ));
        let (tx, mut rx) = tokio::sync::mpsc::channel(32);
        active_call.set_stdin_sender(tx);
        worker
            .flush_early_call_frames(call_id, &active_call)
            .await
            .expect("flush all early frames");

        for seq in 1..=20_u64 {
            assert_eq!(
                rx.recv().await.expect("replayed frame"),
                format!("frame-{seq}\n").into_bytes()
            );
        }
    }

    #[tokio::test]
    async fn early_call_frame_byte_overflow_rejects_instead_of_truncating() {
        let (_harness, worker) = make_ssh_test_worker();
        let call_id = "call-frame-early-overflow";
        worker.buffer_early_call_frame(
            call_id.to_string(),
            EncryptedEnvelope {
                version: 2,
                call_id: call_id.to_string(),
                seq: 1,
                direction: FrameDirection::CallerToClient,
                nonce: String::new(),
                ciphertext: "x".repeat(MAX_EARLY_CALL_FRAME_BYTES_PER_CALL + 1),
                tag: String::new(),
                aad: None,
            },
        );

        let active_call = Arc::new(ActiveCallControl::new(
            "grant".to_string(),
            TEST_CALLER_CALL_NONCE.to_string(),
            now_millis(),
        ));
        let error = worker
            .flush_early_call_frames(call_id, &active_call)
            .await
            .expect_err("overflow must reject the call");

        assert!(error.to_string().contains("per-call limit"));
        assert!(!worker.early_call_frames.read().contains_key(call_id));
    }

    #[tokio::test]
    async fn early_call_frame_count_overflow_rejects_before_stdin_channel_can_deadlock() {
        let (_harness, worker) = make_ssh_test_worker();
        let call_id = "call-frame-early-count-overflow";
        for seq in 1..=(MAX_EARLY_CALL_FRAMES_PER_CALL as u64 + 1) {
            worker.buffer_early_call_frame(
                call_id.to_string(),
                EncryptedEnvelope {
                    version: 2,
                    call_id: call_id.to_string(),
                    seq,
                    direction: FrameDirection::CallerToClient,
                    nonce: String::new(),
                    ciphertext: "x".to_string(),
                    tag: String::new(),
                    aad: None,
                },
            );
        }

        let active_call = Arc::new(ActiveCallControl::new(
            "grant".to_string(),
            TEST_CALLER_CALL_NONCE.to_string(),
            now_millis(),
        ));
        let error = worker
            .flush_early_call_frames(call_id, &active_call)
            .await
            .expect_err("frame count overflow must reject the call");

        assert!(error.to_string().contains("64 frames"));
    }

    #[tokio::test]
    async fn expired_early_call_frames_reject_instead_of_running_without_stdin() {
        let (_harness, worker) = make_ssh_test_worker();
        let call_id = "call-frame-early-expired";
        worker.buffer_early_call_frame(
            call_id.to_string(),
            EncryptedEnvelope {
                version: 2,
                call_id: call_id.to_string(),
                seq: 1,
                direction: FrameDirection::CallerToClient,
                nonce: String::new(),
                ciphertext: "ciphertext".to_string(),
                tag: String::new(),
                aad: None,
            },
        );
        worker
            .early_call_frames
            .write()
            .get_mut(call_id)
            .unwrap()
            .frames[0]
            .received_at = now_millis().saturating_sub(EARLY_CALL_FRAME_TTL_MS + 1);

        let active_call = Arc::new(ActiveCallControl::new(
            "grant".to_string(),
            TEST_CALLER_CALL_NONCE.to_string(),
            now_millis(),
        ));
        let error = worker
            .flush_early_call_frames(call_id, &active_call)
            .await
            .expect_err("expired stdin must reject the call");

        assert!(error.to_string().contains("expired"));
    }

    #[tokio::test]
    async fn saturated_early_call_map_rejects_untracked_call_instead_of_dropping_stdin() {
        let (_harness, worker) = make_ssh_test_worker();
        for index in 0..MAX_EARLY_CALL_FRAME_CALLS {
            let call_id = format!("call-frame-saturation-{index}");
            worker.buffer_early_call_frame(
                call_id.clone(),
                EncryptedEnvelope {
                    version: 2,
                    call_id,
                    seq: 1,
                    direction: FrameDirection::CallerToClient,
                    nonce: String::new(),
                    ciphertext: "ciphertext".to_string(),
                    tag: String::new(),
                    aad: None,
                },
            );
        }
        worker.buffer_early_call_frame(
            "call-frame-saturation-overflow".to_string(),
            EncryptedEnvelope {
                version: 2,
                call_id: "call-frame-saturation-overflow".to_string(),
                seq: 1,
                direction: FrameDirection::CallerToClient,
                nonce: String::new(),
                ciphertext: "ciphertext".to_string(),
                tag: String::new(),
                aad: None,
            },
        );

        let active_call = Arc::new(ActiveCallControl::new(
            "grant".to_string(),
            TEST_CALLER_CALL_NONCE.to_string(),
            now_millis(),
        ));
        let error = worker
            .flush_early_call_frames("call-frame-saturation-overflow", &active_call)
            .await
            .expect_err("saturated buffer must reject untracked call");

        assert!(error.to_string().contains("saturated"));

        let existing_call_id = "call-frame-saturation-0";
        worker.buffer_early_call_frame(
            existing_call_id.to_string(),
            EncryptedEnvelope {
                version: 2,
                call_id: existing_call_id.to_string(),
                seq: 2,
                direction: FrameDirection::CallerToClient,
                nonce: String::new(),
                ciphertext: "later-ciphertext".to_string(),
                tag: String::new(),
                aad: None,
            },
        );
        let error = worker
            .flush_early_call_frames(existing_call_id, &active_call)
            .await
            .expect_err("saturated buffer must reject existing call receiving later input");
        assert!(error.to_string().contains("saturated"));
    }

    #[tokio::test]
    async fn handle_call_frame_rejects_seq_mismatch_without_poisoning_replay_window() {
        let (_harness, worker) = make_ssh_test_worker();
        let grant_id = "grant-frame-replay";
        let call_id = "call-frame-replay";
        let kind = CommandKind::ShellExec;
        let (material, stdin_key, _stdout_key, _exit_key) =
            build_test_grant_crypto(grant_id, call_id, kind);

        worker
            .grant_crypto
            .write()
            .insert(grant_id.to_string(), material.clone());

        let active_call = Arc::new(ActiveCallControl::new(
            grant_id.to_string(),
            TEST_CALLER_CALL_NONCE.to_string(),
            now_millis(),
        ));
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        active_call.set_stdin_sender(tx);
        worker
            .active_calls
            .write()
            .insert(call_id.to_string(), Arc::clone(&active_call));

        let frame_json = json!({ "data": "fresh-after-reject" });
        let good_envelope = encrypt_test_stdin_envelope(call_id, 1, &stdin_key, &frame_json);
        let mut bad_envelope = good_envelope.clone();
        bad_envelope.seq = 99;
        worker
            .handle_call_frame(json!({
                "call_id": call_id,
                "envelope_json": serde_json::to_string(&bad_envelope).unwrap(),
            }))
            .await;
        assert!(rx.try_recv().is_err());

        worker
            .handle_call_frame(json!({
                "call_id": call_id,
                "envelope_json": serde_json::to_string(&good_envelope).unwrap(),
            }))
            .await;

        let received = rx.recv().await.expect("valid stdin bytes should arrive");
        assert_eq!(received, b"fresh-after-reject".to_vec());
    }

    #[tokio::test]
    async fn handle_call_frame_returns_when_grant_crypto_missing() {
        let (_harness, worker) = make_ssh_test_worker();
        let call_id = "call-no-crypto";
        let envelope = EncryptedEnvelope {
            version: 2,
            call_id: call_id.to_string(),
            seq: 1,
            direction: FrameDirection::CallerToClient,
            nonce: String::new(),
            ciphertext: String::new(),
            tag: String::new(),
            aad: None,
        };
        let data = json!({
            "call_id": call_id,
            "envelope_json": serde_json::to_string(&envelope).unwrap(),
        });

        // No panic, exercises early return branch when grant_crypto is missing.
        worker.handle_call_frame(data).await;
    }

    #[tokio::test]
    async fn handle_call_frame_returns_on_missing_call_id_or_envelope() {
        let (_harness, worker) = make_ssh_test_worker();

        let data_missing_call_id = json!({ "envelope_json": "{}" });
        worker.handle_call_frame(data_missing_call_id).await;

        let data_missing_envelope = json!({ "call_id": "call-missing-envelope" });
        worker.handle_call_frame(data_missing_envelope).await;
    }

    #[tokio::test]
    async fn handle_call_frame_rejects_invalid_direction() {
        let (_harness, worker) = make_ssh_test_worker();
        let call_id = "call-bad-dir";
        let envelope = EncryptedEnvelope {
            version: 2,
            call_id: call_id.to_string(),
            seq: 1,
            direction: FrameDirection::ClientToCaller,
            nonce: String::new(),
            ciphertext: String::new(),
            tag: String::new(),
            aad: None,
        };
        let data = json!({
            "call_id": call_id,
            "envelope_json": serde_json::to_string(&envelope).unwrap(),
        });

        worker.handle_call_frame(data).await;
    }

    #[tokio::test]
    async fn handle_call_frame_returns_for_inactive_call() {
        let (_harness, worker) = make_ssh_test_worker();
        let call_id = "call-inactive";
        let envelope = EncryptedEnvelope {
            version: 2,
            call_id: call_id.to_string(),
            seq: 1,
            direction: FrameDirection::CallerToClient,
            nonce: String::new(),
            ciphertext: String::new(),
            tag: String::new(),
            aad: None,
        };
        let data = json!({
            "call_id": call_id,
            "envelope_json": serde_json::to_string(&envelope).unwrap(),
        });

        worker.handle_call_frame(data).await;
    }

    #[tokio::test]
    async fn handle_call_frame_returns_on_decrypt_error() {
        let (_harness, worker) = make_ssh_test_worker();
        let grant_id = "grant-decrypt-error";
        let call_id = "call-decrypt-error";
        let (material, _stdin_key, _stdout_key, _exit_key) =
            build_test_grant_crypto(grant_id, call_id, CommandKind::ShellExec);

        worker
            .grant_crypto
            .write()
            .insert(grant_id.to_string(), material);
        let active_call = Arc::new(ActiveCallControl::new(
            grant_id.to_string(),
            TEST_CALLER_CALL_NONCE.to_string(),
            now_millis(),
        ));
        worker
            .active_calls
            .write()
            .insert(call_id.to_string(), Arc::clone(&active_call));

        let envelope = EncryptedEnvelope {
            version: 3,
            call_id: call_id.to_string(),
            seq: 1,
            direction: FrameDirection::CallerToClient,
            nonce: "not-base64".to_string(),
            ciphertext: "bad".to_string(),
            tag: "bad".to_string(),
            aad: None,
        };
        let data = json!({
            "call_id": call_id,
            "envelope_json": serde_json::to_string(&envelope).unwrap(),
        });

        worker.handle_call_frame(data).await;
    }

    #[tokio::test]
    async fn handle_call_frame_prioritizes_data_b64_over_plain_data() {
        let (_harness, worker) = make_ssh_test_worker();
        let grant_id = "grant-frame-b64";
        let call_id = "call-frame-b64";
        let (material, stdin_key, _stdout_key, _exit_key) =
            build_test_grant_crypto(grant_id, call_id, CommandKind::ShellExec);

        worker
            .grant_crypto
            .write()
            .insert(grant_id.to_string(), material);

        let active_call = Arc::new(ActiveCallControl::new(
            grant_id.to_string(),
            TEST_CALLER_CALL_NONCE.to_string(),
            now_millis(),
        ));
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        active_call.set_stdin_sender(tx);
        worker
            .active_calls
            .write()
            .insert(call_id.to_string(), Arc::clone(&active_call));

        let encoded = base64::engine::general_purpose::STANDARD.encode(b"from-b64".as_ref());
        let frame_json = json!({ "data_b64": encoded, "data": "ignored" });
        let envelope = encrypt_test_stdin_envelope(call_id, 1, &stdin_key, &frame_json);
        let data = json!({
            "call_id": call_id,
            "envelope_json": serde_json::to_string(&envelope).unwrap(),
        });

        worker.handle_call_frame(data).await;

        let received = rx.recv().await.expect("stdin bytes should arrive");
        assert_eq!(received, b"from-b64".to_vec());
    }

    #[tokio::test]
    async fn handle_call_frame_returns_on_base64_decode_error() {
        let (_harness, worker) = make_ssh_test_worker();
        let grant_id = "grant-frame-b64-error";
        let call_id = "call-frame-b64-error";
        let (material, stdin_key, _stdout_key, _exit_key) =
            build_test_grant_crypto(grant_id, call_id, CommandKind::ShellExec);

        worker
            .grant_crypto
            .write()
            .insert(grant_id.to_string(), material);

        let active_call = Arc::new(ActiveCallControl::new(
            grant_id.to_string(),
            TEST_CALLER_CALL_NONCE.to_string(),
            now_millis(),
        ));
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        active_call.set_stdin_sender(tx);
        worker
            .active_calls
            .write()
            .insert(call_id.to_string(), Arc::clone(&active_call));

        let frame_json = json!({ "data_b64": "***not-base64***" });
        let envelope = encrypt_test_stdin_envelope(call_id, 1, &stdin_key, &frame_json);
        let data = json!({
            "call_id": call_id,
            "envelope_json": serde_json::to_string(&envelope).unwrap(),
        });

        worker.handle_call_frame(data).await;

        // Decode failure should result in no stdin bytes being forwarded.
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn handle_call_frame_returns_on_empty_payload() {
        let (_harness, worker) = make_ssh_test_worker();
        let grant_id = "grant-frame-empty";
        let call_id = "call-frame-empty";
        let (material, stdin_key, _stdout_key, _exit_key) =
            build_test_grant_crypto(grant_id, call_id, CommandKind::ShellExec);

        worker
            .grant_crypto
            .write()
            .insert(grant_id.to_string(), material);

        let active_call = Arc::new(ActiveCallControl::new(
            grant_id.to_string(),
            TEST_CALLER_CALL_NONCE.to_string(),
            now_millis(),
        ));
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        active_call.set_stdin_sender(tx);
        worker
            .active_calls
            .write()
            .insert(call_id.to_string(), Arc::clone(&active_call));

        let frame_json = json!({ "data": "" });
        let envelope = encrypt_test_stdin_envelope(call_id, 1, &stdin_key, &frame_json);
        let data = json!({
            "call_id": call_id,
            "envelope_json": serde_json::to_string(&envelope).unwrap(),
        });

        worker.handle_call_frame(data).await;

        // Empty payload should be ignored.
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn handle_call_frame_logs_error_when_stdin_sender_missing() {
        let (_harness, worker) = make_ssh_test_worker();
        let grant_id = "grant-no-stdin";
        let call_id = "call-no-stdin";
        let (material, stdin_key, _stdout_key, _exit_key) =
            build_test_grant_crypto(grant_id, call_id, CommandKind::ShellExec);

        worker
            .grant_crypto
            .write()
            .insert(grant_id.to_string(), material);

        let active_call = Arc::new(ActiveCallControl::new(
            grant_id.to_string(),
            TEST_CALLER_CALL_NONCE.to_string(),
            now_millis(),
        ));
        worker
            .active_calls
            .write()
            .insert(call_id.to_string(), Arc::clone(&active_call));

        let frame_json = json!({ "data": "hello" });
        let envelope = encrypt_test_stdin_envelope(call_id, 1, &stdin_key, &frame_json);
        let data = json!({
            "call_id": call_id,
            "envelope_json": serde_json::to_string(&envelope).unwrap(),
        });

        // send_stdin will error because no stdin sender was configured.
        worker.handle_call_frame(data).await;
    }

    // ---------------------------------------------------------------------
    // run_loop / registration_session_token / early-return helpers
    // ---------------------------------------------------------------------

    #[test]
    fn registration_session_token_returns_none_without_sync_manager() {
        let (_harness, worker) = make_ssh_test_worker();
        assert!(worker.registration_session_token().is_none());
    }

    #[tokio::test]
    async fn register_with_relay_requires_session_token() {
        let (_harness, worker) = make_ssh_test_worker();
        let err = worker
            .register_with_relay()
            .await
            .expect_err("missing sync session token should be rejected");
        match err {
            BifrostError::Config(msg) => {
                assert!(msg.contains("sync session token"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[tokio::test]
    async fn run_loop_exits_immediately_when_shutdown_is_set() {
        let (_harness, worker) = make_ssh_test_worker();
        worker
            .shutdown
            .store(true, std::sync::atomic::Ordering::SeqCst);
        worker.run_loop().await;
        assert_eq!(worker.state(), WorkerState::Disconnected);
    }

    // ---------------------------------------------------------------------
    // Small accessors and local-only helpers
    // ---------------------------------------------------------------------

    #[test]
    fn discovery_session_and_active_call_ids_accessors() {
        let (_harness, worker) = make_ssh_test_worker();
        assert!(worker.discovery_session().is_none());
        assert!(worker.active_call_ids().is_empty());

        let c1 = Arc::new(ActiveCallControl::new(
            "g1".to_string(),
            TEST_CALLER_CALL_NONCE.to_string(),
            now_millis(),
        ));
        let c2 = Arc::new(ActiveCallControl::new(
            "g2".to_string(),
            TEST_CALLER_CALL_NONCE.to_string(),
            now_millis(),
        ));
        {
            let mut active = worker.active_calls.write();
            active.insert("c1".to_string(), c1);
            active.insert("c2".to_string(), c2);
        }

        let mut ids = worker.active_call_ids();
        ids.sort();
        assert_eq!(ids, vec!["c1".to_string(), "c2".to_string()]);
    }

    #[test]
    fn clear_calls_clears_persisted_history() {
        let (_harness, worker) = make_ssh_test_worker();
        let mut call = make_call_info("clear-me");
        call.started_at = now_millis();
        worker.persist_call_history_entry(&call);
        assert_eq!(worker.list_calls().len(), 1);

        worker.clear_calls();
        assert!(worker.list_calls().is_empty());
    }

    #[test]
    fn relay_client_and_executor_accessors_expose_internals() {
        let (_harness, worker) = make_ssh_test_worker();
        let relay = worker.relay_client();
        let executor = worker.executor();

        assert!(!relay.base_url().is_empty());
        assert!(Arc::ptr_eq(relay, worker.relay_client()));
        assert!(Arc::ptr_eq(executor, worker.executor()));
    }

    // ---------------------------------------------------------------------
    // update_relay_url
    // ---------------------------------------------------------------------

    #[test]
    fn update_relay_url_is_noop_when_unchanged() {
        let (_harness, worker) = make_ssh_test_worker();
        let old_url = worker.relay_client().base_url();
        worker.update_relay_url(&old_url);
        assert_eq!(worker.relay_client().base_url(), old_url);
    }

    #[test]
    fn update_relay_url_clears_state_when_changed() {
        let (_harness, worker) = make_ssh_test_worker();

        *worker.discovery_session.write() = Some(DiscoverySession {
            session_id: "session-1".to_string(),
            pair_code: "123456".to_string(),
            expires_at: now_millis() + 10_000,
            created_at: now_millis(),
        });
        worker.pending_pairings.write().insert(
            "pairing-1".to_string(),
            TimestampedPairing {
                request: PairingRequest {
                    pairing_id: "pairing-1".to_string(),
                    caller_info: CallerInfo::default(),
                    command_summary: CommandSummary::default(),
                    command: RemoteCommand::default(),
                    caller_pubkey: String::new(),
                    expires_at: None,
                    client_ephemeral_pub: None,
                    caller_ephemeral_pub: None,
                },
                received_at: now_millis(),
                caller_ephemeral_sig: None,
                pair_code_snapshot: None,
            },
        );
        worker.local_grants.write().insert(
            "grant-1".to_string(),
            GrantInfo {
                grant_id: "grant-1".to_string(),
                client_instance_id: worker.identity.instance_id.clone(),
                caller_fingerprint: "fp".to_string(),
                caller_display_name: None,
                label: None,
                grant_mode: GrantMode::Permanent,
                grant_scope: GrantScope::RemoteQuery,
                file_access: FileAccessScope::None,
                computer_use: Default::default(),
                browser_use: Default::default(),
                auth_method: AuthMethod::PairCode,
                status: GrantStatus::Active,
                first_authorized_at: now_millis(),
                last_command_at: None,
                expires_at: None,
                last_used_at: None,
                max_calls: None,
                remaining_calls: None,
                use_count: 0,
                ssh_key_id: None,
                ssh_key_fingerprint: None,
                caller_ephemeral_pub: None,
                client_ephemeral_pub: None,
                policy_binding: None,
                shell_policy_set_version_snapshot: None,
                interactive_allowed: None,
                stdin_allowed: None,
                os_version: None,
                arch: None,
            },
        );
        worker.grant_crypto.write().insert(
            "grant-1".to_string(),
            GrantCryptoMaterial {
                shared_secret: vec![1, 2, 3],
                caller_ephemeral_pub: String::new(),
                client_ephemeral_pub: String::new(),
                caller_long_term_fp: String::new(),
                peer_binding_fp: String::new(),
            },
        );

        let new_url = format!("{}/changed", worker.relay_client().base_url());
        worker.update_relay_url(&new_url);

        assert_eq!(
            worker.relay_client().base_url(),
            new_url.trim_end_matches('/'),
        );
        assert!(worker.discovery_session.read().is_none());
        assert!(worker.pending_pairings.read().is_empty());
        assert!(worker.local_grants.read().is_empty());
        assert!(worker.grant_crypto.read().is_empty());
    }

    // ---------------------------------------------------------------------
    // approve_pairing / reject_pairing early error paths
    // ---------------------------------------------------------------------

    #[tokio::test]
    async fn approve_pairing_returns_error_when_pairing_missing() {
        let (_harness, worker) = make_ssh_test_worker();
        let err = worker
            .approve_pairing(
                "missing",
                GrantMode::Permanent,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .expect_err("missing pairing should be rejected");
        match err {
            BifrostError::Network(msg) => {
                assert!(msg.contains("not found or expired"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[tokio::test]
    async fn reject_pairing_returns_error_when_pairing_missing() {
        let (_harness, worker) = make_ssh_test_worker();
        let err = worker
            .reject_pairing("missing")
            .await
            .expect_err("missing pairing should be rejected");
        match err {
            BifrostError::Network(msg) => {
                assert!(msg.contains("not found or expired"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    // ---------------------------------------------------------------------
    // poll_pending_pairings_from_relay / reconcile_active_calls_with_relay
    // ---------------------------------------------------------------------

    #[tokio::test]
    async fn poll_pending_pairings_from_relay_noop_without_discovery_session() {
        let (_harness, worker) = make_ssh_test_worker();
        assert!(worker.discovery_session.read().is_none());
        worker.poll_pending_pairings_from_relay().await;
        assert!(worker.pending_pairings.read().is_empty());
    }

    #[tokio::test]
    async fn reconcile_active_calls_with_relay_noop_without_active_calls() {
        let (_harness, worker) = make_ssh_test_worker();
        assert!(worker.active_calls.read().is_empty());
        worker.reconcile_active_calls_with_relay().await;
    }

    #[tokio::test]
    async fn maybe_refresh_pair_code_does_nothing_without_session() {
        let (_harness, worker) = make_ssh_test_worker();
        worker.maybe_refresh_pair_code().await;
        assert!(worker.discovery_session.read().is_none());
    }

    // ---------------------------------------------------------------------
    // handle_grant_created (no network branches)
    // ---------------------------------------------------------------------

    #[tokio::test]
    async fn handle_grant_created_missing_grant_id_is_ignored() {
        let (_harness, worker) = make_ssh_test_worker();
        let payload = json!({
            "caller_fingerprint": "fp",
            "grant_mode": "permanent"
        });
        worker.handle_grant_created(payload).await;
        assert!(worker.local_grants.read().is_empty());
    }

    #[tokio::test]
    async fn handle_grant_created_inserts_grant_when_crypto_available() {
        let (_harness, worker) = make_ssh_test_worker();
        let grant_id = "grant-created";
        worker.grant_crypto.write().insert(
            grant_id.to_string(),
            GrantCryptoMaterial {
                shared_secret: vec![1],
                caller_ephemeral_pub: String::new(),
                client_ephemeral_pub: String::new(),
                caller_long_term_fp: String::new(),
                peer_binding_fp: String::new(),
            },
        );
        let payload = json!({
            "grant_id": grant_id,
            "grant_mode": "permanent",
            "grant_scope": "remote_query",
            "file_access": "none",
            "caller_fingerprint": "fp-created"
        });

        worker.handle_grant_created(payload).await;

        let grants = worker.local_grants.read();
        let info = grants.get(grant_id).expect("grant should be inserted");
        assert_eq!(info.grant_id, grant_id);
        assert_eq!(info.caller_fingerprint, "fp-created");
    }

    #[tokio::test]
    async fn handle_grant_created_fills_active_ssh_key_id() {
        let (_harness, worker) = make_ssh_test_worker();
        let material = worker
            .ssh_key_store
            .create_or_replace_key("label".to_string(), GrantMode::Permanent)
            .expect("create ssh key");
        let grant_id = "ssh-grant-created";
        worker.grant_crypto.write().insert(
            grant_id.to_string(),
            GrantCryptoMaterial {
                shared_secret: vec![1],
                caller_ephemeral_pub: "caller-eph".to_string(),
                client_ephemeral_pub: "client-eph".to_string(),
                caller_long_term_fp: String::new(),
                peer_binding_fp: String::new(),
            },
        );
        let payload = json!({
            "grant_id": grant_id,
            "auth_method": "ssh_publickey",
            "grant_mode": "permanent",
            "grant_scope": "remote_shell_interactive",
            "file_access": "read_write",
            "caller_fingerprint": "caller-fp",
            "ssh_key_fingerprint": material.record.ssh_key_fingerprint,
        });

        worker.handle_grant_created(payload).await;

        let grants = worker.local_grants.read();
        let info = grants.get(grant_id).expect("grant should be inserted");
        assert_eq!(info.auth_method, AuthMethod::SshPublickey);
        assert_eq!(
            info.ssh_key_id.as_deref(),
            Some(material.record.id.as_str())
        );
        assert_eq!(
            info.ssh_key_fingerprint.as_deref(),
            Some(material.record.ssh_key_fingerprint.as_str())
        );
    }

    #[test]
    fn f08_inbound_seq_buffer_enforces_strict_ordering_and_rejects_replays() {
        let mut buf = InboundSeqBuffer::default();
        // seq 0 is rejected.
        assert!(buf.push(0, b"bad".to_vec()).is_err());
        // Out-of-order seq 2 is buffered until seq 1 arrives.
        assert!(buf.push(2, b"world".to_vec()).unwrap().is_empty());
        // Duplicate buffered seq 2 is rejected.
        assert!(buf.push(2, b"dup".to_vec()).is_err());
        // When seq 1 arrives, both seq 1 and seq 2 release in strict order.
        let released = buf.push(1, b"hello ".to_vec()).unwrap();
        assert_eq!(released, vec![b"hello ".to_vec(), b"world".to_vec()]);
        // Replay of already-delivered seq 1 or 2 is rejected.
        assert!(buf.push(1, b"replay".to_vec()).is_err());
        assert!(buf.push(2, b"replay".to_vec()).is_err());
        // Seq beyond MAX_REORDER_WINDOW is rejected.
        assert!(buf.push(200, b"too-far".to_vec()).is_err());
        // Next contiguous seq 3 delivers immediately.
        assert_eq!(buf.push(3, b"!".to_vec()).unwrap(), vec![b"!".to_vec()]);
    }

    #[test]
    fn f01_bounded_replay_cache_enforces_ttl_and_saturation_fail_closed() {
        let mut cache = BoundedReplayCache::new(1_000, 2);
        cache
            .record_all(&["k1".to_string(), "k2".to_string()], 10_000)
            .expect("record 2");
        assert!(cache.contains_fresh("k1", 10_500));
        // Duplicate fails.
        assert!(cache.record_all(&["k1".to_string()], 10_500).is_err());
        // Saturated cache fails closed while entries are unexpired.
        assert!(cache.record_all(&["k3".to_string()], 10_500).is_err());
        // After TTL expires, old entries prune and new entry succeeds.
        assert!(!cache.contains_fresh("k1", 12_000));
        cache
            .record_all(&["k3".to_string()], 12_000)
            .expect("record after prune");
        assert!(cache.contains_fresh("k3", 12_001));
    }

    #[test]
    fn f02_encrypt_call_stream_frame_and_done_roundtrip_under_v3_subkey() {
        let call_id = "call-stream-v3";
        let (material, _stdin_key, _stdout_key, _exit_key) =
            build_test_grant_crypto("g-stream", call_id, CommandKind::ShellExec);
        let stream_key = derive_call_subkey_v3(
            &material.shared_secret,
            call_id,
            TEST_CALLER_CALL_NONCE,
            &material.caller_ephemeral_pub,
            &material.client_ephemeral_pub,
            &material.caller_long_term_fp,
            &material.peer_binding_fp,
            CallSubkeyPurpose::ClientToCallerStreamFrame,
        )
        .expect("stream subkey");

        let frame = stream_emit::build_stdout_frame(1, 0, b"top-secret-output");
        let env = RemoteInvokeWorker::encrypt_call_stream_frame(
            &material,
            call_id,
            TEST_CALLER_CALL_NONCE,
            1,
            &frame,
        )
        .expect("encrypt stream frame");
        let serialized = serde_json::to_string(&env).expect("json");
        assert!(!serialized.contains("top-secret-output"));
        let aad =
            build_call_frame_aad_v3(call_id, 1, FrameDirection::ClientToCaller, "stream_frame");
        let dec: StreamFrame = decrypt_call_payload_v3(
            &EncryptedPayload {
                version: env.version,
                nonce: env.nonce,
                ciphertext: env.ciphertext,
                tag: env.tag,
                aad: env.aad,
            },
            &stream_key,
            &aad,
        )
        .expect("decrypt stream frame");
        assert!(matches!(
            dec,
            StreamFrame::Stdout {
                seq: 1,
                offset: 0,
                ..
            }
        ));

        let done = stream_emit::build_done_frame(
            0,
            17,
            0,
            sha256_hex(b"top-secret-output"),
            sha256_hex(b""),
            12,
            None,
            None,
        );
        let done_env = RemoteInvokeWorker::encrypt_call_stream_done(
            &material,
            call_id,
            TEST_CALLER_CALL_NONCE,
            &done,
        )
        .expect("encrypt done frame");
        assert_eq!(done_env.seq, 0);
        let done_aad =
            build_call_frame_aad_v3(call_id, 0, FrameDirection::ClientToCaller, "stream_done");
        let dec_done: StreamFrame = decrypt_call_payload_v3(
            &EncryptedPayload {
                version: done_env.version,
                nonce: done_env.nonce,
                ciphertext: done_env.ciphertext,
                tag: done_env.tag,
                aad: done_env.aad,
            },
            &stream_key,
            &done_aad,
        )
        .expect("decrypt done frame");
        assert!(matches!(dec_done, StreamFrame::Done { exit_code: 0, .. }));
    }

    #[test]
    fn f03_ssh_connect_rejects_mismatched_caller_pubkey_and_missing_ephemeral_sig() {
        let (_harness, worker) = make_ssh_test_worker();
        worker
            .ssh_key_store
            .create_or_replace_key("label".to_string(), GrantMode::Permanent)
            .expect("create ssh key");

        let (mut mismatched, _, _) = make_valid_ssh_connect_event(&worker, "c-mismatch");
        mismatched.caller_pubkey = Some("different-pubkey".to_string());
        let res = worker.build_ssh_connect_result(&mismatched);
        assert!(matches!(res.status, SshConnectResultStatus::Rejected));
        assert_eq!(res.reason.as_deref(), Some("caller_pubkey_mismatch"));

        let (mut no_sig, _, _) = make_valid_ssh_connect_event(&worker, "c-nosig");
        no_sig.caller_ephemeral_sig = None;
        if let Some(ci) = no_sig.caller_info.as_mut() {
            ci.caller_ephemeral_sig = None;
        }
        let res2 = worker.build_ssh_connect_result(&no_sig);
        assert!(matches!(res2.status, SshConnectResultStatus::Rejected));
        assert_eq!(
            res2.reason.as_deref(),
            Some("caller_ephemeral_sig_required")
        );
    }

    #[tokio::test]
    async fn f05_approve_pairing_rejects_missing_pubkey_or_unsigned_downgrade_and_target_signs() {
        let (_harness, worker) = make_ssh_test_worker();
        let now = now_millis();
        worker.remember_pair_code("654321", now);
        let contexts = worker.active_pair_code_binding_contexts(Some("111111"), now);
        assert_eq!(contexts.len(), 2);
        // Pair codes remain valid across the full 10-minute (600s) TTL window even after refresh.
        let six_minutes_later = now + 6 * 60 * 1000;
        worker.remember_pair_code("777777", six_minutes_later);
        let ctx_at_6m = worker.active_pair_code_binding_contexts(None, six_minutes_later);
        assert!(ctx_at_6m.contains(&pair_code_binding_context("654321")));
        assert!(ctx_at_6m.contains(&pair_code_binding_context("777777")));
        let after_ten_minutes = now + 600 * 1000 + 1;
        assert!(!worker
            .active_pair_code_binding_contexts(None, after_ten_minutes)
            .contains(&pair_code_binding_context("654321")));
        worker.remember_pair_code("888888", after_ten_minutes);
        assert!(!worker
            .recent_pair_codes
            .read()
            .iter()
            .any(|(code, _)| code == "654321"));

        // Pending pairing without caller_pubkey fails closed.
        let pid1 = "pair-no-pubkey";
        worker.pending_pairings.write().insert(
            pid1.to_string(),
            TimestampedPairing {
                request: PairingRequest {
                    pairing_id: pid1.to_string(),
                    caller_info: CallerInfo::default(),
                    caller_pubkey: String::new(),
                    command_summary: CommandSummary::default(),
                    command: RemoteCommand::default(),
                    caller_ephemeral_pub: Some(
                        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_string(),
                    ),
                    client_ephemeral_pub: None,
                    expires_at: Some(now + 60_000),
                },
                received_at: now,
                caller_ephemeral_sig: None,
                pair_code_snapshot: Some("654321".to_string()),
            },
        );
        let err1 = worker
            .approve_pairing(
                pid1,
                GrantMode::Once,
                Some(GrantScope::RemoteQuery),
                Some(FileAccessScope::None),
                None,
                None,
                None,
            )
            .await
            .expect_err("missing caller_pubkey must be rejected");
        assert!(err1.to_string().contains("caller_pubkey"));

        // Pending pairing with caller_pubkey but stripped caller_ephemeral_sig fails closed.
        let pid2 = "pair-no-sig";
        worker.pending_pairings.write().insert(
            pid2.to_string(),
            TimestampedPairing {
                request: PairingRequest {
                    pairing_id: pid2.to_string(),
                    caller_info: CallerInfo::default(),
                    caller_pubkey: "some-pubkey".to_string(),
                    command_summary: CommandSummary::default(),
                    command: RemoteCommand::default(),
                    caller_ephemeral_pub: Some(
                        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_string(),
                    ),
                    client_ephemeral_pub: None,
                    expires_at: Some(now + 60_000),
                },
                received_at: now,
                caller_ephemeral_sig: None,
                pair_code_snapshot: Some("654321".to_string()),
            },
        );
        let err2 = worker
            .approve_pairing(
                pid2,
                GrantMode::Once,
                Some(GrantScope::RemoteQuery),
                Some(FileAccessScope::None),
                None,
                None,
                None,
            )
            .await
            .expect_err("stripped caller_ephemeral_sig must be rejected");
        assert!(err2.to_string().contains("caller_ephemeral_sig"));

        // Mismatched top-level and caller_info caller_pubkey fails closed.
        let pid3 = "pair-mismatch-pubkey";
        worker.pending_pairings.write().insert(
            pid3.to_string(),
            TimestampedPairing {
                request: PairingRequest {
                    pairing_id: pid3.to_string(),
                    caller_info: CallerInfo {
                        caller_pubkey: Some("pubkey-b".to_string()),
                        ..Default::default()
                    },
                    caller_pubkey: "pubkey-a".to_string(),
                    command_summary: CommandSummary::default(),
                    command: RemoteCommand::default(),
                    caller_ephemeral_pub: Some(
                        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_string(),
                    ),
                    client_ephemeral_pub: None,
                    expires_at: Some(now + 60_000),
                },
                received_at: now,
                caller_ephemeral_sig: Some("v2:1:sig".to_string()),
                pair_code_snapshot: Some("654321".to_string()),
            },
        );
        let err3 = worker
            .approve_pairing(
                pid3,
                GrantMode::Once,
                Some(GrantScope::RemoteQuery),
                Some(FileAccessScope::None),
                None,
                None,
                None,
            )
            .await
            .expect_err("mismatched top/info caller_pubkey must be rejected");
        assert!(err3.to_string().contains("mismatched"));

        // Target reverse signature verifies cleanly against worker identity long_term_pubkey.
        let target_sig = worker
            .sign_target_ephemeral_pub("sha256:caller", "caller-eph", "client-eph", now)
            .expect("sign target eph");
        let verified_target_fp = crate::remote_invoke::types::verify_target_ephemeral_sig(
            &worker.identity.long_term_pubkey,
            &worker.identity.instance_id,
            "sha256:caller",
            "caller-eph",
            "client-eph",
            &target_sig,
            None,
            now,
        )
        .expect("verify target eph");
        assert!(verified_target_fp.starts_with("sha256:"));
    }

    #[tokio::test]
    async fn f09_handle_call_open_rejects_unknown_grant_and_duplicate_call_id() {
        let (_harness, worker) = make_ssh_test_worker();
        // Unknown grant_id MUST fail closed (no synthesize/recover from relay payload).
        worker
            .handle_call_open(json!({
                "call_id": "call-ghost-1",
                "grant_id": "ghost-grant-id",
                "command_kind": "shell.exec",
                "grant_scope": "remote_shell_exec",
                "file_access": "read_write"
            }))
            .await;
        assert!(!worker.local_grants.read().contains_key("ghost-grant-id"));

        // Pre-seen call_id MUST be rejected before touching grants.
        worker
            .seen_open_calls
            .lock()
            .record_all(&["cid:call-dup-1".to_string()], now_millis())
            .expect("seed replay cache");
        worker
            .handle_call_open(json!({
                "call_id": "call-dup-1",
                "grant_id": "any-grant",
                "command_kind": "query.readonly"
            }))
            .await;
        assert!(!worker.active_calls.read().contains_key("call-dup-1"));
    }

    #[tokio::test]
    async fn f12_relay_client_rejects_non_loopback_http_on_operations() {
        let client = RelayClient::new("http://relay.example.com", "inst-1", "dev", "macos");
        assert!(client.ensure_secure_base_url().is_err());
        assert!(client
            .try_update_base_url("http://evil.example.com")
            .is_err());
        assert!(client.revoke_ack("g1").await.is_err());
        assert!(client.delete_grant("g1").await.is_err());
        assert!(client.poll_pending_pairings().await.is_err());
        assert!(client.cancel_pending_pairings().await.is_err());
        assert!(client.fetch_active_grants().await.is_err());
        assert!(client.fetch_client_call("c1").await.is_err());
        assert!(client
            .request_registration_challenge(
                &ClientRegistrationChallengeRequest {
                    client_instance_id: "inst-1".to_string(),
                },
                None,
            )
            .await
            .is_err());
        assert!(client
            .register(
                &ClientRegistrationRequest {
                    client_instance_id: "inst-1".to_string(),
                    device_name: "dev".to_string(),
                    platform: "macos".to_string(),
                    bifrost_version: "0.0.1".to_string(),
                    client_long_term_pubkey: "pub".to_string(),
                    challenge_id: "cid".to_string(),
                    timestamp: 1,
                    signature: "sig".to_string(),
                    ssh_device_route: None,
                },
                None,
            )
            .await
            .is_err());
        assert!(client
            .heartbeat(&ClientHeartbeatRequest {
                client_instance_id: "inst-1".to_string(),
                stream_id: "s1".to_string(),
                active_call_ids: Vec::new(),
                ssh_device_route: None,
            })
            .await
            .is_err());
        assert!(client
            .publish_pair_code(&PublishPairCodeRequest {
                client_instance_id: "inst-1".to_string(),
                pair_code: "123456".to_string(),
                expires_at: 1,
                ttl: Some(600),
                discovery_session_id: None,
            })
            .await
            .is_err());
        assert!(client.close_discovery_session("s1").await.is_err());
        assert!(client
            .submit_grant_decision(
                "p1",
                &GrantDecisionRequest {
                    pairing_id: "p1".to_string(),
                    client_instance_id: "inst-1".to_string(),
                    decision: GrantDecision::Reject,
                    grant_mode: None,
                    grant_scope: None,
                    file_access: None,
                    computer_use: None,
                    browser_use: None,
                    client_ephemeral_pub: None,
                    client_long_term_pubkey: None,
                    client_ephemeral_sig: None,
                },
            )
            .await
            .is_err());
        assert!(client
            .post_call_frame(
                "c1",
                &ClientCallFrameRequest {
                    call_id: "c1".to_string(),
                    client_instance_id: "inst-1".to_string(),
                    envelope_json: "{}".to_string(),
                },
            )
            .await
            .is_err());
        assert!(client
            .post_call_stream_frame(
                "c1",
                &ClientCallStreamFrameRequest {
                    call_id: "c1".to_string(),
                    client_instance_id: "inst-1".to_string(),
                    frame_json: "{}".to_string(),
                },
            )
            .await
            .is_err());
        assert!(client
            .post_call_exit(
                "c1",
                &ClientCallExitRequest {
                    call_id: "c1".to_string(),
                    client_instance_id: "inst-1".to_string(),
                    exit_code: 0,
                    duration_ms: None,
                    stderr: None,
                    stdout_digest: None,
                    stderr_digest: None,
                    bytes_in: None,
                    bytes_out: None,
                    exit_encrypted: None,
                },
            )
            .await
            .is_err());
        assert!(client
            .post_ssh_connect_result(&RemoteInvokeWorker::build_ssh_connect_rejected("c1", "no"))
            .await
            .is_err());
        assert!(client
            .update_grant(
                "g1",
                &UpdateGrantRequest {
                    client_instance_id: "inst-1".to_string(),
                    grant_scope: Some(GrantScope::RemoteQuery),
                    file_access: Some(FileAccessScope::None),
                    computer_use: Some(AutomationScope::None),
                    browser_use: Some(AutomationScope::None),
                },
            )
            .await
            .is_err());

        client
            .try_update_base_url("https://relay.example.com/")
            .expect("https update");
        assert_eq!(client.base_url(), "https://relay.example.com");
        client
            .try_update_base_url("http://127.0.0.1:8888/")
            .expect("loopback update");
        assert_eq!(client.base_url(), "http://127.0.0.1:8888");
    }

    async fn spawn_recording_mock_relay(
        records: Arc<Mutex<Vec<(String, String)>>>,
        decision_grant_id: String,
    ) -> (String, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock relay");
        let addr = listener.local_addr().expect("local addr");
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let records = Arc::clone(&records);
                let decision_grant_id = decision_grant_id.clone();
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
                    let header_end;
                    loop {
                        let n = match socket.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => n,
                        };
                        raw.extend_from_slice(&buf[..n]);
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = pos + 4;
                            break;
                        }
                    }
                    let header_text = String::from_utf8_lossy(&raw[..header_end]).into_owned();
                    let content_len = header_text
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    while raw.len() < header_end + content_len {
                        let n = match socket.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => n,
                        };
                        raw.extend_from_slice(&buf[..n]);
                    }
                    let first_line = header_text.lines().next().unwrap_or("");
                    let req_path = first_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("")
                        .to_string();
                    let req_body = String::from_utf8_lossy(
                        &raw[header_end..raw.len().min(header_end + content_len)],
                    )
                    .into_owned();
                    records.lock().push((req_path.clone(), req_body));

                    let resp_body = if req_path.contains("/decision") {
                        json!({
                            "code": 0,
                            "data": {
                                "grant_id": decision_grant_id,
                                "expires_at": u64::MAX
                            }
                        })
                        .to_string()
                    } else if req_path.contains("/pending-pairings") {
                        json!({
                            "code": 0,
                            "data": [{
                                "pairing_id": "pair-polled-1",
                                "caller_pubkey": "polled-pubkey",
                                "caller_ephemeral_pub": "polled-eph",
                                "caller_ephemeral_sig": "v2:1:sig",
                                "caller_info": {
                                    "fingerprint": "polled-fp",
                                    "display_name": "Polled Caller",
                                    "arch": "arm64"
                                }
                            }]
                        })
                        .to_string()
                    } else if req_path.contains("/grants/") && first_line.starts_with("PATCH ") {
                        json!({
                            "code": 0,
                            "data": {
                                "grant_id": decision_grant_id,
                                "grant_mode": "permanent",
                                "grant_scope": "remote_shell_interactive",
                                "expires_at": null
                            }
                        })
                        .to_string()
                    } else {
                        json!({ "code": 0, "data": {} }).to_string()
                    };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        resp_body.len(),
                        resp_body
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}"), task)
    }

    #[tokio::test]
    async fn f05_f09_approve_reject_poll_update_and_delete_grant_end_to_end() {
        use ring::signature::{Ed25519KeyPair, KeyPair};
        let records = Arc::new(Mutex::new(Vec::new()));
        let (relay_url, relay_task) =
            spawn_recording_mock_relay(Arc::clone(&records), "grant-e2e-approved".to_string())
                .await;
        let (_harness, worker) = make_test_worker_for_relay(&relay_url, 500);

        // Publish & refresh pair code so recent_pair_codes and discovery_session are exercised.
        let session = worker
            .enter_discovery_mode()
            .await
            .expect("enter discovery");
        assert_eq!(session.expires_at - session.created_at, 600_000);
        let pair_code = session.pair_code.clone();
        let refreshed = worker
            .refresh_pair_code()
            .await
            .expect("refresh pair code")
            .expect("session");
        assert_ne!(refreshed.pair_code, pair_code);
        assert_eq!(refreshed.expires_at - refreshed.created_at, 600_000);

        {
            let recorded = records.lock();
            let pair_code_requests: Vec<serde_json::Value> = recorded
                .iter()
                .filter(|(path, _)| path == "/v4/remote-invoke/client/pair-code")
                .map(|(_, body)| serde_json::from_str(body).expect("parse pair-code payload"))
                .collect();
            assert_eq!(pair_code_requests.len(), 2);
            assert_eq!(pair_code_requests[0]["ttl"], 600);
            assert_eq!(pair_code_requests[0]["pair_code"], pair_code);
            assert_eq!(pair_code_requests[0]["expires_at"], session.expires_at);
            assert_eq!(pair_code_requests[1]["ttl"], 600);
            assert_eq!(pair_code_requests[1]["pair_code"], refreshed.pair_code);
            assert_eq!(pair_code_requests[1]["expires_at"], refreshed.expires_at);
        }

        // Poll pending pairings via mock relay.
        worker.poll_pending_pairings_from_relay().await;
        assert!(worker.pending_pairings.read().contains_key("pair-polled-1"));
        worker
            .reject_pairing("pair-polled-1")
            .await
            .expect("reject pairing");

        // Build a validly signed v2 pairing bound to the earlier pair_code in recent_pair_codes.
        let rng = SystemRandom::new();
        let caller_priv = EphemeralPrivateKey::generate(&X25519, &rng).expect("x25519");
        let caller_eph = base64::engine::general_purpose::STANDARD
            .encode(caller_priv.compute_public_key().expect("pub").as_ref());
        let caller_pop_pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("ed25519");
        let caller_pop_kp = Ed25519KeyPair::from_pkcs8(caller_pop_pkcs8.as_ref()).expect("kp");
        const SPKI_PREFIX: [u8; 12] = [
            0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
        ];
        let mut der = Vec::with_capacity(44);
        der.extend_from_slice(&SPKI_PREFIX);
        der.extend_from_slice(caller_pop_kp.public_key().as_ref());
        let caller_pub_b64 = base64::engine::general_purpose::STANDARD.encode(&der);
        let caller_fp =
            crate::remote_invoke::types::fingerprint_long_term_pubkey(&caller_pub_b64).expect("fp");
        let now = now_millis();
        let payload = crate::remote_invoke::types::build_ephemeral_signature_payload_v2(
            &pair_code_binding_context(&pair_code),
            &caller_fp,
            &caller_eph,
            now,
        );
        let sig_b64 = base64::engine::general_purpose::STANDARD
            .encode(caller_pop_kp.sign(payload.as_bytes()).as_ref());
        let wire_sig = crate::remote_invoke::types::encode_ephemeral_sig_v2(now, &sig_b64);

        worker.pending_pairings.write().insert(
            "pair-ok".to_string(),
            TimestampedPairing {
                request: PairingRequest {
                    pairing_id: "pair-ok".to_string(),
                    caller_info: CallerInfo {
                        fingerprint: "fp-ignored".to_string(),
                        caller_pubkey: Some(caller_pub_b64.clone()),
                        display_name: Some("Valid Caller".to_string()),
                        caller_ephemeral_sig: Some(wire_sig.clone()),
                        ..Default::default()
                    },
                    caller_pubkey: caller_pub_b64.clone(),
                    command_summary: CommandSummary::default(),
                    command: RemoteCommand::default(),
                    caller_ephemeral_pub: Some(caller_eph.clone()),
                    client_ephemeral_pub: None,
                    expires_at: Some(now + 60_000),
                },
                received_at: now,
                caller_ephemeral_sig: Some(wire_sig),
                pair_code_snapshot: Some(pair_code),
            },
        );

        worker
            .approve_pairing(
                "pair-ok",
                GrantMode::ThirtyMinutes,
                Some(GrantScope::RemoteQuery),
                Some(FileAccessScope::None),
                None,
                None,
                None,
            )
            .await
            .expect("approve valid v2 pairing");

        // Local grant must exist and clamp expires_at (relay returned u64::MAX, local 30m wins!).
        let saved = worker
            .local_grants
            .read()
            .get("grant-e2e-approved")
            .cloned()
            .expect("saved grant");
        assert!(saved.expires_at.unwrap() < u64::MAX);
        assert!(worker
            .grant_crypto
            .read()
            .contains_key("grant-e2e-approved"));

        // Relay decision body MUST include client_long_term_pubkey and client_ephemeral_sig.
        let decision_body = records
            .lock()
            .iter()
            .find(|(p, _)| p.contains("pair-ok/decision"))
            .map(|(_, b)| b.clone())
            .expect("decision request recorded");
        let decision_json: Value = serde_json::from_str(&decision_body).expect("json");
        assert!(decision_json["client_long_term_pubkey"].as_str().is_some());
        assert!(decision_json["client_ephemeral_sig"].as_str().is_some());

        // Update grant scope preserves local expiration/mode while applying requested scope.
        worker
            .update_grant_with_automation(
                "grant-e2e-approved",
                Some(GrantScope::RemoteQuery),
                Some(FileAccessScope::Read),
                Some(AutomationScope::None),
                Some(AutomationScope::None),
                None,
                None,
                None,
            )
            .await
            .expect("update grant scope");
        let updated = worker
            .local_grants
            .read()
            .get("grant-e2e-approved")
            .cloned()
            .expect("updated grant");
        assert_eq!(updated.grant_mode, GrantMode::ThirtyMinutes);
        assert_eq!(updated.file_access, FileAccessScope::Read);
        assert_eq!(updated.expires_at, saved.expires_at);

        // Delete grant cleans local_grants, grant_crypto, grant_policy, and grant_info_store.
        worker
            .delete_grant("grant-e2e-approved")
            .await
            .expect("delete grant");
        assert!(!worker
            .local_grants
            .read()
            .contains_key("grant-e2e-approved"));
        assert!(!worker
            .grant_crypto
            .read()
            .contains_key("grant-e2e-approved"));

        // Pairing signed 8 minutes ago (between 5m EPHEMERAL_SIG_MAX_AGE_MS and 10m TTL) must still
        // approve cleanly via pair_code_retention_window_ms(), while default 5m verification rejects it.
        let eight_minutes_ago = now_millis().saturating_sub(8 * 60 * 1000);
        let pair_code_8m = worker
            .discovery_session()
            .expect("discovery session active")
            .pair_code;
        let payload_8m = crate::remote_invoke::types::build_ephemeral_signature_payload_v2(
            &pair_code_binding_context(&pair_code_8m),
            &caller_fp,
            &caller_eph,
            eight_minutes_ago,
        );
        let sig_8m_b64 = base64::engine::general_purpose::STANDARD
            .encode(caller_pop_kp.sign(payload_8m.as_bytes()).as_ref());
        let wire_sig_8m =
            crate::remote_invoke::types::encode_ephemeral_sig_v2(eight_minutes_ago, &sig_8m_b64);
        assert!(
            verify_caller_ephemeral_sig_v2(
                &caller_pub_b64,
                &caller_eph,
                &wire_sig_8m,
                &[pair_code_binding_context(&pair_code_8m)],
                now_millis(),
            )
            .is_err(),
            "default 5-minute ssh_connect verification must continue rejecting 8-minute-old sigs"
        );
        worker.pending_pairings.write().insert(
            "pair-8m-window".to_string(),
            TimestampedPairing {
                request: PairingRequest {
                    pairing_id: "pair-8m-window".to_string(),
                    caller_info: CallerInfo {
                        fingerprint: "fp-ignored".to_string(),
                        caller_pubkey: Some(caller_pub_b64.clone()),
                        display_name: Some("Delayed Approver".to_string()),
                        caller_ephemeral_sig: Some(wire_sig_8m.clone()),
                        ..Default::default()
                    },
                    caller_pubkey: caller_pub_b64.clone(),
                    command_summary: CommandSummary::default(),
                    command: RemoteCommand::default(),
                    caller_ephemeral_pub: Some(caller_eph.clone()),
                    client_ephemeral_pub: None,
                    expires_at: Some(eight_minutes_ago + 600_000),
                },
                received_at: eight_minutes_ago,
                caller_ephemeral_sig: Some(wire_sig_8m),
                pair_code_snapshot: Some(pair_code_8m.clone()),
            },
        );
        worker
            .approve_pairing(
                "pair-8m-window",
                GrantMode::Once,
                Some(GrantScope::RemoteQuery),
                Some(FileAccessScope::None),
                None,
                None,
                None,
            )
            .await
            .expect("approve pairing within 6-9 minute window");

        // Pairing signed beyond the 10-minute retention window (10m + 5s ago) must still be rejected.
        let expired_sig_ts = now_millis().saturating_sub(605 * 1000);
        let payload_expired = crate::remote_invoke::types::build_ephemeral_signature_payload_v2(
            &pair_code_binding_context(&pair_code_8m),
            &caller_fp,
            &caller_eph,
            expired_sig_ts,
        );
        let sig_expired_b64 = base64::engine::general_purpose::STANDARD
            .encode(caller_pop_kp.sign(payload_expired.as_bytes()).as_ref());
        let wire_sig_expired =
            crate::remote_invoke::types::encode_ephemeral_sig_v2(expired_sig_ts, &sig_expired_b64);
        worker.pending_pairings.write().insert(
            "pair-over-10m".to_string(),
            TimestampedPairing {
                request: PairingRequest {
                    pairing_id: "pair-over-10m".to_string(),
                    caller_info: CallerInfo {
                        fingerprint: "fp-ignored".to_string(),
                        caller_pubkey: Some(caller_pub_b64.clone()),
                        display_name: Some("Expired Approver".to_string()),
                        caller_ephemeral_sig: Some(wire_sig_expired.clone()),
                        ..Default::default()
                    },
                    caller_pubkey: caller_pub_b64,
                    command_summary: CommandSummary::default(),
                    command: RemoteCommand::default(),
                    caller_ephemeral_pub: Some(caller_eph.clone()),
                    client_ephemeral_pub: None,
                    expires_at: Some(now_millis() + 60_000),
                },
                received_at: now_millis(),
                caller_ephemeral_sig: Some(wire_sig_expired),
                pair_code_snapshot: Some(pair_code_8m),
            },
        );
        let expired_err = worker
            .approve_pairing(
                "pair-over-10m",
                GrantMode::Once,
                Some(GrantScope::RemoteQuery),
                Some(FileAccessScope::None),
                None,
                None,
                None,
            )
            .await
            .expect_err("pairing signature older than 10-minute retention window must be rejected");
        assert!(expired_err
            .to_string()
            .contains("outside the allowed freshness window"));

        relay_task.abort();
    }

    #[tokio::test]
    async fn f01_f02_f08_handle_call_open_encrypted_execution_and_rejections() {
        let records = Arc::new(Mutex::new(Vec::new()));
        let (relay_url, relay_task) =
            spawn_recording_mock_relay(Arc::clone(&records), "g-unused".to_string()).await;
        let (_harness, worker) = make_test_worker_for_relay(&relay_url, 500);

        let grant_id = "grant-exec-v3";
        let (material, _stdin_key, _stdout_key, _exit_key) =
            build_test_grant_crypto(grant_id, "call-exec-1", CommandKind::QueryReadonly);
        let grant = GrantInfo {
            grant_id: grant_id.to_string(),
            client_instance_id: worker.identity.instance_id.clone(),
            caller_fingerprint: "caller-exec-fp".to_string(),
            caller_display_name: Some("Exec Caller".to_string()),
            label: None,
            grant_mode: GrantMode::Permanent,
            grant_scope: GrantScope::RemoteQuery,
            file_access: FileAccessScope::None,
            computer_use: AutomationScope::None,
            browser_use: AutomationScope::None,
            auth_method: AuthMethod::PairCode,
            status: GrantStatus::Active,
            first_authorized_at: now_millis(),
            last_command_at: None,
            expires_at: None,
            last_used_at: None,
            max_calls: None,
            remaining_calls: None,
            use_count: 0,
            ssh_key_id: None,
            ssh_key_fingerprint: None,
            caller_ephemeral_pub: Some(material.caller_ephemeral_pub.clone()),
            client_ephemeral_pub: Some(material.client_ephemeral_pub.clone()),
            policy_binding: None,
            shell_policy_set_version_snapshot: None,
            interactive_allowed: None,
            stdin_allowed: None,
            os_version: None,
            arch: None,
        };
        worker
            .local_grants
            .write()
            .insert(grant_id.to_string(), grant);
        worker
            .grant_crypto
            .write()
            .insert(grant_id.to_string(), material.clone());

        // 1) Normal encrypted v3 QueryReadonly execution -> emits encrypted /frame, /stream-frame, /exit.
        let cmd_ok = RemoteCommand {
            kind: CommandKind::QueryReadonly,
            command: "traffic.list".to_string(),
            query: Some(bifrost_command::CanonicalQueryCommand::TrafficList(
                bifrost_command::TrafficListArgs::default(),
            )),
            ..Default::default()
        };
        let enc_ok = crate::remote_invoke::types::encrypt_open_call_command_v3(
            &cmd_ok,
            &material.shared_secret,
            &material.caller_ephemeral_pub,
            &material.client_ephemeral_pub,
            &worker.identity.instance_id,
            CommandKind::QueryReadonly,
            "caller-nonce-exec-ok-00001",
            &material.caller_long_term_fp,
            &material.peer_binding_fp,
            now_millis(),
        )
        .expect("encrypt cmd_ok");
        worker
            .handle_call_open(json!({
                "call_id": "call-exec-1",
                "grant_id": grant_id,
                "command_kind": "query.readonly",
                "command_encrypted": enc_ok,
                "command_summary": { "command_preview": "status" }
            }))
            .await;

        // Wait up to 3s for spawned task to post /exit.
        for _ in 0..60 {
            if records
                .lock()
                .iter()
                .any(|(p, _)| p.contains("call-exec-1/exit"))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let exit_body = records
            .lock()
            .iter()
            .find(|(p, _)| p.contains("call-exec-1/exit"))
            .map(|(_, b)| b.clone())
            .expect("exit posted for call-exec-1");
        let exit_json: Value = serde_json::from_str(&exit_body).expect("exit json");
        assert!(exit_json["exit_encrypted"].is_object());
        assert!(exit_json.get("stderr").is_none() || exit_json["stderr"].is_null());
        assert!(exit_json.get("stdout_digest").is_none() || exit_json["stdout_digest"].is_null());
        // Verify /stream-frame payloads are E2EE v3 envelopes (never plaintext StreamFrame JSON).
        let stream_frame_count = records
            .lock()
            .iter()
            .filter(|(p, _)| p.contains("call-exec-1/stream-frame"))
            .count();
        assert!(stream_frame_count >= 1);
        for (p, b) in records.lock().iter() {
            if p.contains("call-exec-1/stream-frame") {
                let sf: Value = serde_json::from_str(b).expect("stream-frame json");
                let inner: Value =
                    serde_json::from_str(sf["frame_json"].as_str().expect("frame_json"))
                        .expect("inner json");
                assert_eq!(inner["version"], 3);
                assert!(inner["ciphertext"].as_str().is_some());
            }
        }

        // 1b) Failing command triggers error exit path with encrypted stderr & no plaintext digest.
        let cmd_fail = RemoteCommand {
            kind: CommandKind::QueryReadonly,
            command: "unknown.unsupported.command".to_string(),
            ..Default::default()
        };
        let enc_fail = crate::remote_invoke::types::encrypt_open_call_command_v3(
            &cmd_fail,
            &material.shared_secret,
            &material.caller_ephemeral_pub,
            &material.client_ephemeral_pub,
            &worker.identity.instance_id,
            CommandKind::QueryReadonly,
            "caller-nonce-exec-fail-001",
            &material.caller_long_term_fp,
            &material.peer_binding_fp,
            now_millis(),
        )
        .expect("encrypt cmd_fail");
        worker
            .handle_call_open(json!({
                "call_id": "call-exec-fail",
                "grant_id": grant_id,
                "command_kind": "query.readonly",
                "command_encrypted": enc_fail,
            }))
            .await;
        for _ in 0..60 {
            if records
                .lock()
                .iter()
                .any(|(p, _)| p.contains("call-exec-fail/exit"))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(records
            .lock()
            .iter()
            .any(|(p, b)| p.contains("call-exec-fail/exit") && b.contains("exit_encrypted")));

        // 2) Command kind mismatch (outer query.readonly, inner shell.exec) sends encrypted exit -2.
        let cmd_mismatch = RemoteCommand {
            kind: CommandKind::ShellExec,
            command: "id".to_string(),
            ..Default::default()
        };
        let enc_mismatch = crate::remote_invoke::types::encrypt_open_call_command_v3(
            &cmd_mismatch,
            &material.shared_secret,
            &material.caller_ephemeral_pub,
            &material.client_ephemeral_pub,
            &worker.identity.instance_id,
            CommandKind::QueryReadonly,
            "caller-nonce-mismatch-0002",
            &material.caller_long_term_fp,
            &material.peer_binding_fp,
            now_millis(),
        )
        .expect("encrypt mismatch");
        worker
            .handle_call_open(json!({
                "call_id": "call-exec-mismatch",
                "grant_id": grant_id,
                "command_kind": "query.readonly",
                "command_encrypted": enc_mismatch,
            }))
            .await;
        assert!(records
            .lock()
            .iter()
            .any(|(p, b)| p.contains("call-exec-mismatch/exit") && b.contains("exit_encrypted")));

        // 2b) Mutating query declared under query.readonly sends encrypted exit -2.
        let cmd_mutating = RemoteCommand {
            kind: CommandKind::QueryReadonly,
            command: "traffic.clear".to_string(),
            query: Some(bifrost_command::CanonicalQueryCommand::TrafficClear(
                bifrost_command::TrafficClearArgs { ids: None },
            )),
            ..Default::default()
        };
        let enc_mutating = crate::remote_invoke::types::encrypt_open_call_command_v3(
            &cmd_mutating,
            &material.shared_secret,
            &material.caller_ephemeral_pub,
            &material.client_ephemeral_pub,
            &worker.identity.instance_id,
            CommandKind::QueryReadonly,
            "caller-nonce-mutating-0002",
            &material.caller_long_term_fp,
            &material.peer_binding_fp,
            now_millis(),
        )
        .expect("encrypt mutating");
        worker
            .handle_call_open(json!({
                "call_id": "call-exec-mutating",
                "grant_id": grant_id,
                "command_kind": "query.readonly",
                "command_encrypted": enc_mutating,
            }))
            .await;
        assert!(records
            .lock()
            .iter()
            .any(|(p, b)| p.contains("call-exec-mutating/exit") && b.contains("exit_encrypted")));

        // 2c) ShellExec denied by missing shell policy sends encrypted exit -2.
        let mut shell_grant = worker.local_grants.read().get(grant_id).cloned().unwrap();
        shell_grant.grant_id = "grant-shell-denied".to_string();
        shell_grant.grant_scope = GrantScope::RemoteShellExec;
        worker
            .local_grants
            .write()
            .insert("grant-shell-denied".to_string(), shell_grant);
        worker
            .grant_crypto
            .write()
            .insert("grant-shell-denied".to_string(), material.clone());
        let cmd_shell = RemoteCommand {
            kind: CommandKind::ShellExec,
            command: "id".to_string(),
            ..Default::default()
        };
        let enc_shell = crate::remote_invoke::types::encrypt_open_call_command_v3(
            &cmd_shell,
            &material.shared_secret,
            &material.caller_ephemeral_pub,
            &material.client_ephemeral_pub,
            &worker.identity.instance_id,
            CommandKind::ShellExec,
            "caller-nonce-shell-den-002",
            &material.caller_long_term_fp,
            &material.peer_binding_fp,
            now_millis(),
        )
        .expect("encrypt shell");
        worker
            .handle_call_open(json!({
                "call_id": "call-exec-shell-denied",
                "grant_id": "grant-shell-denied",
                "command_kind": "shell.exec",
                "command_encrypted": enc_shell,
            }))
            .await;
        assert!(records.lock().iter().any(|(p, b)| {
            p.contains("call-exec-shell-denied/exit") && b.contains("exit_encrypted")
        }));

        // 3) Early stdin on non-stdin query.readonly command sends encrypted exit -2.
        worker.early_call_frames.write().insert(
            "call-exec-stdin-rej".to_string(),
            PendingCallFrames::default(),
        );
        let enc_stdin_rej = crate::remote_invoke::types::encrypt_open_call_command_v3(
            &cmd_ok,
            &material.shared_secret,
            &material.caller_ephemeral_pub,
            &material.client_ephemeral_pub,
            &worker.identity.instance_id,
            CommandKind::QueryReadonly,
            "caller-nonce-stdin-rej-003",
            &material.caller_long_term_fp,
            &material.peer_binding_fp,
            now_millis(),
        )
        .expect("encrypt stdin_rej");
        worker
            .handle_call_open(json!({
                "call_id": "call-exec-stdin-rej",
                "grant_id": grant_id,
                "command_kind": "query.readonly",
                "command_encrypted": enc_stdin_rej,
            }))
            .await;
        assert!(records
            .lock()
            .iter()
            .any(|(p, b)| p.contains("call-exec-stdin-rej/exit") && b.contains("exit_encrypted")));

        // 4) max_active_calls exceeded sends encrypted exit -2.
        for i in 0..worker.config.max_active_calls.max(1) {
            worker.active_calls.write().insert(
                format!("busy-call-{i}"),
                Arc::new(ActiveCallControl::new(
                    grant_id.to_string(),
                    TEST_CALLER_CALL_NONCE.to_string(),
                    now_millis(),
                )),
            );
        }
        let enc_busy = crate::remote_invoke::types::encrypt_open_call_command_v3(
            &cmd_ok,
            &material.shared_secret,
            &material.caller_ephemeral_pub,
            &material.client_ephemeral_pub,
            &worker.identity.instance_id,
            CommandKind::QueryReadonly,
            "caller-nonce-busy-limit-04",
            &material.caller_long_term_fp,
            &material.peer_binding_fp,
            now_millis(),
        )
        .expect("encrypt busy");
        worker
            .handle_call_open(json!({
                "call_id": "call-exec-busy",
                "grant_id": grant_id,
                "command_kind": "query.readonly",
                "command_encrypted": enc_busy,
            }))
            .await;
        assert!(records
            .lock()
            .iter()
            .any(|(p, b)| p.contains("call-exec-busy/exit") && b.contains("exit_encrypted")));
        worker.active_calls.write().clear();

        // 5) Persist & reload GrantCryptoStore (upsert + update_relay_url + reload path).
        worker.persist_grant_crypto(grant_id, &material);
        worker.persist_grant_crypto(grant_id, &material);
        worker.grant_crypto.write().remove(grant_id);
        assert!(worker.get_grant_crypto(grant_id).is_some());
        worker.update_relay_url("https://relay-switched.example.com");
        worker.update_relay_url(&relay_url);
        assert!(worker.grant_crypto.read().contains_key(grant_id));

        // 6) handle_grant_created cannot escalate an existing local grant.
        let mut local_g = worker.local_grants.read().get(grant_id).cloned().unwrap();
        local_g.grant_mode = GrantMode::ThirtyMinutes;
        local_g.expires_at = Some(now_millis() + 60_000);
        worker
            .local_grants
            .write()
            .insert(grant_id.to_string(), local_g.clone());
        worker
            .handle_grant_created(json!({
                "grant_id": grant_id,
                "grant_mode": "permanent",
                "grant_scope": "remote_shell_interactive",
                "file_access": "read_write",
                "caller_fingerprint": "forged-fp",
                "caller_ephemeral_pub": material.caller_ephemeral_pub,
                "client_ephemeral_pub": material.client_ephemeral_pub,
            }))
            .await;
        let after = worker.local_grants.read().get(grant_id).cloned().unwrap();
        assert_eq!(after.grant_mode, GrantMode::ThirtyMinutes);
        assert_eq!(after.grant_scope, GrantScope::RemoteQuery);
        assert_eq!(after.expires_at, local_g.expires_at);

        // 7) SSH connect invalid caller_ephemeral_sig & invalid caller_ephemeral_pub.
        worker
            .ssh_key_store
            .create_or_replace_key("ssh-neg".to_string(), GrantMode::Permanent)
            .expect("create ssh key");
        let (mut bad_eph_sig, _, _) = make_valid_ssh_connect_event(&worker, "c-bad-ephsig");
        bad_eph_sig.caller_ephemeral_sig = Some("v2:1:invalid".to_string());
        if let Some(ci) = bad_eph_sig.caller_info.as_mut() {
            ci.caller_ephemeral_sig = Some("v2:1:invalid".to_string());
        }
        let r_bad = worker.build_ssh_connect_result(&bad_eph_sig);
        assert!(matches!(r_bad.status, SshConnectResultStatus::Rejected));
        assert_eq!(
            r_bad.reason.as_deref(),
            Some("caller_ephemeral_sig_invalid")
        );

        // 8) handle_grant_created bounded-wait path when grant_crypto arrives asynchronously.
        let async_gid = "grant-async-crypto";
        let worker_for_delay = Arc::clone(&worker);
        let mat_for_delay = material.clone();
        let delay_insert = async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            worker_for_delay
                .grant_crypto
                .write()
                .insert(async_gid.to_string(), mat_for_delay);
        };
        let handle_fut = worker.handle_grant_created(json!({
            "grant_id": async_gid,
            "grant_mode": "30m",
            "grant_scope": "remote_query",
            "file_access": "none",
            "caller_fingerprint": "async-fp",
            "caller_ephemeral_pub": material.caller_ephemeral_pub,
            "client_ephemeral_pub": material.client_ephemeral_pub,
        }));
        tokio::join!(delay_insert, handle_fut);
        assert!(worker.local_grants.read().contains_key(async_gid));

        // 9) Executor error path (invalid File args JSON -> Err -> encrypted exit -1 with no plaintext digest).
        let mut file_grant = worker.local_grants.read().get(grant_id).cloned().unwrap();
        file_grant.grant_id = "grant-file-err".to_string();
        file_grant.file_access = FileAccessScope::Read;
        worker
            .local_grants
            .write()
            .insert("grant-file-err".to_string(), file_grant);
        worker
            .grant_crypto
            .write()
            .insert("grant-file-err".to_string(), material.clone());
        let cmd_file_err = RemoteCommand {
            kind: CommandKind::File,
            command: "file.stat".to_string(),
            args_json: Some("{not-valid-json".to_string()),
            ..Default::default()
        };
        let enc_file_err = crate::remote_invoke::types::encrypt_open_call_command_v3(
            &cmd_file_err,
            &material.shared_secret,
            &material.caller_ephemeral_pub,
            &material.client_ephemeral_pub,
            &worker.identity.instance_id,
            CommandKind::File,
            "caller-nonce-file-err-0005",
            &material.caller_long_term_fp,
            &material.peer_binding_fp,
            now_millis(),
        )
        .expect("encrypt file_err");
        worker
            .handle_call_open(json!({
                "call_id": "call-exec-file-err",
                "grant_id": "grant-file-err",
                "command_kind": "file",
                "command_encrypted": enc_file_err,
            }))
            .await;
        for _ in 0..60 {
            if records
                .lock()
                .iter()
                .any(|(p, _)| p.contains("call-exec-file-err/exit"))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(records
            .lock()
            .iter()
            .any(|(p, b)| p.contains("call-exec-file-err/exit") && b.contains("exit_encrypted")));

        relay_task.abort();
    }

    #[tokio::test]
    async fn phase1_stream_mode_and_pipelined_frame_uploads_behavior() {
        assert_eq!(
            frame_upload_concurrency(FrameDeliveryMode::FrameOnly),
            MAX_CONCURRENT_FRAME_UPLOADS
        );
        assert_eq!(frame_upload_concurrency(FrameDeliveryMode::StreamOnly), 1);
        assert_eq!(frame_upload_concurrency(FrameDeliveryMode::Dual), 1);

        // Verify drain_completed_frame_uploads and finish_frame_uploads error propagation.
        let tasks = tokio::sync::Mutex::new(tokio::task::JoinSet::<Result<()>>::new());
        tasks.lock().await.spawn(async { Ok(()) });
        tasks.lock().await.spawn(async {
            Err(BifrostError::Network(
                "simulated upload failure".to_string(),
            ))
        });
        let finish_err = finish_frame_uploads(&tasks).await.unwrap_err();
        assert!(finish_err.to_string().contains("simulated upload failure"));

        let tasks2 = tokio::sync::Mutex::new(tokio::task::JoinSet::<Result<()>>::new());
        tasks2.lock().await.spawn(async { Ok(()) });
        tasks2
            .lock()
            .await
            .spawn(async { Err(BifrostError::Network("early upload error".to_string())) });
        tokio::time::sleep(Duration::from_millis(10)).await;
        let drain_err = drain_completed_frame_uploads(&tasks2).await.unwrap_err();
        assert!(drain_err.to_string().contains("early upload error"));

        let tasks3 = tokio::sync::Mutex::new(tokio::task::JoinSet::<Result<()>>::new());
        tasks3.lock().await.spawn(async {
            panic!("simulated upload panic");
        });
        let panic_err = finish_frame_uploads(&tasks3).await.unwrap_err();
        assert!(panic_err.to_string().contains("frame upload task failed"));

        // Local mock admin serving a 2.5 MiB body so emit_stdout splits into 3x 1 MiB chunks.
        let big_payload = "x".repeat(2 * 1024 * 1024 + 512 * 1024);
        let big_payload_for_server = big_payload.clone();
        let admin_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let admin_addr = admin_listener.local_addr().unwrap();
        let admin_task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = admin_listener.accept().await else {
                    break;
                };
                let body = big_payload_for_server.clone();
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    let mut buf = [0u8; 4096];
                    let _ = stream.read(&mut buf).await;
                    let req = String::from_utf8_lossy(&buf);
                    let resp_body = if req.contains("/_bifrost/api/traffic") {
                        format!(r#"{{"records":[{{"id":"1","body":"{body}"}}]}}"#)
                    } else {
                        r#"{"status":"ok"}"#.to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        resp_body.len(),
                        resp_body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });

        // Mock relay tracking concurrent /frame POSTs and recording all call endpoints.
        let records: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let inflight_frames = Arc::new(AtomicU64::new(0));
        let max_inflight_frames = Arc::new(AtomicU64::new(0));
        let fail_frame_calls = Arc::new(AtomicBool::new(false));
        let relay_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let relay_addr = relay_listener.local_addr().unwrap();
        let rec_srv = Arc::clone(&records);
        let inflight_srv = Arc::clone(&inflight_frames);
        let max_inflight_srv = Arc::clone(&max_inflight_frames);
        let fail_frame_srv = Arc::clone(&fail_frame_calls);
        let relay_task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = relay_listener.accept().await else {
                    break;
                };
                let rec = Arc::clone(&rec_srv);
                let inflight = Arc::clone(&inflight_srv);
                let max_inflight = Arc::clone(&max_inflight_srv);
                let fail_frames = Arc::clone(&fail_frame_srv);
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 8192];
                    let mut header_end = None;
                    let mut content_len = 0usize;
                    loop {
                        let Ok(n) = stream.read(&mut buf).await else {
                            return;
                        };
                        if n == 0 {
                            break;
                        }
                        raw.extend_from_slice(&buf[..n]);
                        if header_end.is_none() {
                            if let Some(idx) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                                header_end = Some(idx + 4);
                                let hdrs = String::from_utf8_lossy(&raw[..idx]);
                                for line in hdrs.lines() {
                                    if let Some((k, v)) = line.split_once(':') {
                                        if k.eq_ignore_ascii_case("content-length") {
                                            content_len = v.trim().parse().unwrap_or(0);
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(he) = header_end {
                            if raw.len() >= he + content_len {
                                break;
                            }
                        }
                    }
                    let req_line = String::from_utf8_lossy(&raw)
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_string();
                    let path = req_line.split_whitespace().nth(1).unwrap_or("").to_string();
                    let body = header_end
                        .map(|he| String::from_utf8_lossy(&raw[he..]).to_string())
                        .unwrap_or_default();

                    if path.ends_with("/frame") {
                        let cur = inflight.fetch_add(1, Ordering::SeqCst) + 1;
                        max_inflight.fetch_max(cur, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(40)).await;
                        inflight.fetch_sub(1, Ordering::SeqCst);
                    }
                    rec.lock().push((path.clone(), body));

                    let (status_line, resp_body) =
                        if fail_frames.load(Ordering::SeqCst) && path.ends_with("/frame") {
                            (
                                "HTTP/1.1 500 Internal Server Error",
                                r#"{"code":500,"message":"boom"}"#,
                            )
                        } else {
                            ("HTTP/1.1 200 OK", r#"{"code":0,"data":null}"#)
                        };
                    let resp = format!(
                        "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });

        let harness = TestAdminState::builder().build();
        let data_dir = harness.data_dir().to_path_buf();
        let identity = Identity::load_or_create(&data_dir).expect("identity");
        let cfg = RemoteInvokeConfig {
            enabled: true,
            relay_url: format!("http://{relay_addr}"),
            ..RemoteInvokeConfig::default()
        };
        let mut worker = RemoteInvokeWorker::new(
            cfg,
            identity,
            None,
            harness.state(),
            "127.0.0.1",
            admin_addr.port(),
        );
        Arc::get_mut(&mut worker).unwrap().executor =
            Arc::new(RemoteInvokeExecutor::new("127.0.0.1", admin_addr.port()));
        worker.relay_client.set_auth_token("test-token".to_string());
        let grant_id = "grant-phase1";
        let (material, _, _, _) =
            build_test_grant_crypto(grant_id, "call-frame-only", CommandKind::QueryReadonly);
        worker
            .grant_crypto
            .write()
            .insert(grant_id.to_string(), material.clone());
        worker.local_grants.write().insert(
            grant_id.to_string(),
            GrantInfo {
                grant_id: grant_id.to_string(),
                client_instance_id: worker.identity.instance_id.clone(),
                caller_fingerprint: material.caller_long_term_fp.clone(),
                caller_display_name: Some("Phase1 Caller".to_string()),
                label: None,
                grant_mode: GrantMode::Permanent,
                grant_scope: GrantScope::RemoteQuery,
                file_access: FileAccessScope::None,
                computer_use: AutomationScope::None,
                browser_use: AutomationScope::None,
                auth_method: AuthMethod::PairCode,
                status: GrantStatus::Active,
                first_authorized_at: now_millis(),
                last_command_at: None,
                expires_at: None,
                last_used_at: None,
                max_calls: None,
                remaining_calls: None,
                use_count: 0,
                ssh_key_id: None,
                ssh_key_fingerprint: None,
                caller_ephemeral_pub: Some(material.caller_ephemeral_pub.clone()),
                client_ephemeral_pub: Some(material.client_ephemeral_pub.clone()),
                policy_binding: None,
                shell_policy_set_version_snapshot: None,
                interactive_allowed: None,
                stdin_allowed: None,
                os_version: None,
                arch: None,
            },
        );

        // 1) P0-4 + P0-5: FrameOnly sends ONLY /frame + /exit (zero /stream-frame) and uploads >= 2 frames concurrently.
        let cmd_frame_only = RemoteCommand {
            kind: CommandKind::QueryReadonly,
            command: "traffic.list".to_string(),
            query: Some(bifrost_command::CanonicalQueryCommand::TrafficList(
                bifrost_command::TrafficListArgs {
                    limit: Some(1),
                    ..Default::default()
                },
            )),
            stream_mode: Some(FrameDeliveryMode::FrameOnly),
            ..Default::default()
        };
        let enc_frame_only = crate::remote_invoke::types::encrypt_open_call_command_v3(
            &cmd_frame_only,
            &material.shared_secret,
            &material.caller_ephemeral_pub,
            &material.client_ephemeral_pub,
            &worker.identity.instance_id,
            CommandKind::QueryReadonly,
            "nonce-frame-only-0001",
            &material.caller_long_term_fp,
            &material.peer_binding_fp,
            now_millis(),
        )
        .expect("encrypt frame_only");
        worker
            .handle_call_open(json!({
                "call_id": "call-frame-only",
                "grant_id": grant_id,
                "command_kind": "query.readonly",
                "command_encrypted": enc_frame_only,
            }))
            .await;
        for _ in 0..100 {
            if records
                .lock()
                .iter()
                .any(|(p, _)| p.contains("call-frame-only/exit"))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let frame_only_frames = records
            .lock()
            .iter()
            .filter(|(p, _)| p.contains("call-frame-only/frame"))
            .count();
        let frame_only_stream_frames = records
            .lock()
            .iter()
            .filter(|(p, _)| p.contains("call-frame-only/stream-frame"))
            .count();
        assert_eq!(
            frame_only_frames, 3,
            "2.5 MiB payload should emit 3x 1 MiB chunks"
        );
        assert_eq!(
            frame_only_stream_frames, 0,
            "FrameOnly must not post /stream-frame or done_frame"
        );
        assert!(
            max_inflight_frames.load(Ordering::SeqCst) >= 2,
            "FrameOnly should pipeline chunk uploads concurrently (max_inflight={})",
            max_inflight_frames.load(Ordering::SeqCst)
        );

        // 2) P0-1 + P0-4: StreamOnly sends ONLY /stream-frame (data + done) + /exit (zero /frame) without 100ms sleep.
        let cmd_stream_only = RemoteCommand {
            kind: CommandKind::QueryReadonly,
            command: "status".to_string(),
            query: None,
            stream_mode: Some(FrameDeliveryMode::StreamOnly),
            ..Default::default()
        };
        let enc_stream_only = crate::remote_invoke::types::encrypt_open_call_command_v3(
            &cmd_stream_only,
            &material.shared_secret,
            &material.caller_ephemeral_pub,
            &material.client_ephemeral_pub,
            &worker.identity.instance_id,
            CommandKind::QueryReadonly,
            "nonce-stream-only-0002",
            &material.caller_long_term_fp,
            &material.peer_binding_fp,
            now_millis(),
        )
        .expect("encrypt stream_only");
        worker
            .handle_call_open(json!({
                "call_id": "call-stream-only",
                "grant_id": grant_id,
                "command_kind": "query.readonly",
                "command_encrypted": enc_stream_only,
            }))
            .await;
        // Keep the mock relay and worker runnable without advancing Tokio timers.
        // The first upload must not depend on the legacy 100 ms delivery delay.
        tokio::time::pause();
        let start = std::time::Instant::now();
        while !records
            .lock()
            .iter()
            .any(|(p, _)| p.contains("call-stream-only/stream-frame"))
        {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "stream upload waited for a timer"
            );
            tokio::task::yield_now().await;
        }
        tokio::time::resume();
        tokio::time::timeout(Duration::from_secs(2), async {
            while worker.active_calls.read().contains_key("call-stream-only") {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("stream-only call did not complete");
        let expected = sha256_hex(br#"{"status":"ok"}"#);
        assert_eq!(
            worker
                .get_call("call-stream-only")
                .unwrap()
                .stdout_digest
                .as_ref(),
            Some(&expected)
        );
        let stream_only_legacy = records
            .lock()
            .iter()
            .filter(|(p, _)| p.contains("call-stream-only/frame"))
            .count();
        let stream_only_sf = records
            .lock()
            .iter()
            .filter(|(p, _)| p.contains("call-stream-only/stream-frame"))
            .count();
        assert_eq!(
            stream_only_legacy, 0,
            "StreamOnly must not post legacy /frame"
        );
        assert!(
            stream_only_sf >= 2,
            "StreamOnly must post encrypted stdout and terminal done /stream-frame"
        );
        {
            let recorded = records.lock();
            let last_sf_idx = recorded
                .iter()
                .rposition(|(p, _)| p.contains("call-stream-only/stream-frame"))
                .expect("stream-frame index");
            let exit_idx = recorded
                .iter()
                .position(|(p, _)| p.contains("call-stream-only/exit"))
                .expect("exit index");
            assert!(
                last_sf_idx < exit_idx,
                "terminal done /stream-frame must be posted before /exit (last_sf_idx={last_sf_idx}, exit_idx={exit_idx})"
            );
            let exit_body: Value =
                serde_json::from_str(&recorded[exit_idx].1).expect("parse stream-only exit body");
            let exit_enc: EncryptedPayload =
                serde_json::from_value(exit_body["exit_encrypted"].clone())
                    .expect("parse stream-only exit_encrypted");
            let exit_key = derive_call_subkey_v3(
                &material.shared_secret,
                "call-stream-only",
                "nonce-stream-only-0002",
                &material.caller_ephemeral_pub,
                &material.client_ephemeral_pub,
                &material.caller_long_term_fp,
                &material.peer_binding_fp,
                CallSubkeyPurpose::ClientToCallerExit,
            )
            .expect("derive stream-only exit subkey");
            let exit_aad = build_call_frame_aad_v3(
                "call-stream-only",
                0,
                FrameDirection::ClientToCaller,
                "exit",
            );
            let exit_decoded: Value = decrypt_call_payload_v3(&exit_enc, &exit_key, &exit_aad)
                .expect("decrypt stream-only exit_encrypted");
            let exit_stdout_sha = exit_decoded["stdout_sha256"]
                .as_str()
                .expect("stream-only exit stdout_sha256");
            assert_eq!(exit_stdout_sha, expected);
            assert_eq!(exit_decoded["total_frames"], 0);
        }

        // 3) Frame upload failure in FrameOnly mode propagates as exit_code -1.
        fail_frame_calls.store(true, Ordering::SeqCst);
        let enc_frame_fail = crate::remote_invoke::types::encrypt_open_call_command_v3(
            &cmd_frame_only,
            &material.shared_secret,
            &material.caller_ephemeral_pub,
            &material.client_ephemeral_pub,
            &worker.identity.instance_id,
            CommandKind::QueryReadonly,
            "nonce-frame-fail-0003",
            &material.caller_long_term_fp,
            &material.peer_binding_fp,
            now_millis(),
        )
        .expect("encrypt frame_fail");
        worker
            .handle_call_open(json!({
                "call_id": "call-frame-fail",
                "grant_id": grant_id,
                "command_kind": "query.readonly",
                "command_encrypted": enc_frame_fail,
            }))
            .await;
        for _ in 0..100 {
            if records
                .lock()
                .iter()
                .any(|(p, _)| p.contains("call-frame-fail/exit"))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let fail_exit_body = records
            .lock()
            .iter()
            .find(|(p, _)| p.contains("call-frame-fail/exit"))
            .map(|(_, b)| b.clone())
            .expect("exit posted for call-frame-fail");
        let fail_exit_json: Value = serde_json::from_str(&fail_exit_body).expect("exit json");
        assert_eq!(fail_exit_json["exit_code"], -1);

        relay_task.abort();
        admin_task.abort();
    }
}
