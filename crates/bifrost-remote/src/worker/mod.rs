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

use crate::call_history_store::{
    now_millis, sanitize_call_for_history, CallHistoryPage, CallHistoryStore,
};
use crate::executor::RemoteInvokeExecutor;
use crate::file_policy_store::{
    ensure_ssh_fingerprint_grant_full_ops as file_policy_ensure_ssh_grant_full_ops,
    full_file_ops as file_policy_full_ops, full_trust_file_roots,
    has_ssh_fingerprint_grant as file_policy_has_ssh_grant,
    rekey_ssh_fingerprint_grant as file_policy_rekey_ssh_grant,
    remove_grant_id_grant as file_policy_remove_grant_id_grant,
    upsert_ssh_fingerprint_grant as file_policy_upsert_ssh_grant,
};
use crate::grant_crypto_store::{GrantCryptoStore, StoredGrantCryptoMaterial};
use crate::grant_info_store::GrantInfoStore;
use crate::grant_policy_store::{GrantPolicyStore, StoredGrantPolicy};
use crate::host::RemoteHostContext;
use crate::identity::Identity;
use crate::relay_client::RelayClient;
use crate::session_ring;
use crate::ssh_keys::{SshKeyMaterial, SshKeyRecord, SshKeyStore};
use crate::stream_emit;
use crate::types::{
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

use crate::audit_log::{worker_failed, worker_opened, worker_policy_denied, worker_undecodable};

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
        host: RemoteHostContext,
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
            Arc::new(RemoteInvokeExecutor::new_with_host(
                admin_host, admin_port, host,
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

    pub fn list_calls_page(&self, limit: usize, before: Option<u64>) -> CallHistoryPage {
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

    pub(super) fn broker_client_configured(&self) -> bool {
        crate::runtime::remote_broker::broker_client_configured()
    }
}

mod call_exec;
mod call_frames;
mod helpers;
mod lifecycle;
mod pairing_ssh;

use helpers::*;

#[cfg(test)]
mod tests_call_streaming;
#[cfg(test)]
mod tests_grant_sync;
#[cfg(test)]
mod tests_grants;
#[cfg(test)]
mod tests_history;
#[cfg(test)]
mod tests_pairing_e2e;
#[cfg(test)]
mod tests_sse_ssh;
