pub(super) struct TestDataDir(tempfile::TempDir);

impl TestDataDir {
    pub(super) fn new() -> Self {
        Self(tempfile::tempdir().expect("tempdir"))
    }

    pub(super) fn data_dir(&self) -> &std::path::Path {
        self.0.path()
    }
}

use super::*;
use crate::{Identity, RemoteInvokeConfig};

use base64::Engine;
use bifrost_core::BifrostError;
use ring::agreement::{EphemeralPrivateKey, X25519};
use ring::rand::SystemRandom;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Clone, Copy)]
pub(super) enum TestSseBehavior {
    Silent,
    PingThenClose,
}

pub(super) async fn spawn_test_sse_relay(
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

pub(super) fn make_test_worker_for_relay(
    relay_url: &str,
    sse_keepalive_ms: u64,
) -> (TestDataDir, Arc<RemoteInvokeWorker>) {
    let harness = TestDataDir::new();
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
        executor: Arc::new(RemoteInvokeExecutor::new_with_host(
            "127.0.0.1",
            0,
            RemoteHostContext::default(),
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
pub(super) fn make_ssh_test_worker() -> (TestDataDir, Arc<RemoteInvokeWorker>) {
    let harness = TestDataDir::new();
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
    let executor = Arc::new(RemoteInvokeExecutor::new_with_host(
        "127.0.0.1",
        0,
        RemoteHostContext::default(),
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
pub(super) fn make_call_info(call_id: &str) -> CallInfo {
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
pub(super) const TEST_CALLER_CALL_NONCE: &str = "caller-call-nonce-000000000001";

pub(super) fn build_test_grant_crypto(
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

pub(super) fn encrypt_test_stdin_envelope(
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
    let active = ActiveCallControl::new("g1".to_string(), TEST_CALLER_CALL_NONCE.to_string(), 42);
    assert!(!active.is_cancelled());
    active.mark_cancelled();
    assert!(active.is_cancelled());
}

#[test]
fn active_call_update_call_result_streaming_to_completed() {
    let active = ActiveCallControl::new("g1".to_string(), TEST_CALLER_CALL_NONCE.to_string(), 1000);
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
    let active = ActiveCallControl::new("g1".to_string(), TEST_CALLER_CALL_NONCE.to_string(), 1000);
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
    let active = ActiveCallControl::new("g1".to_string(), TEST_CALLER_CALL_NONCE.to_string(), 0);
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

    let payload = crate::types::encrypt_open_call_command_v3(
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

    let expected_aad = build_call_frame_aad_v3(call_id, 0, FrameDirection::ClientToCaller, "exit");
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

pub(super) fn make_valid_ssh_connect_event(
    worker: &RemoteInvokeWorker,
    connect_id: &str,
) -> (SshConnectEvent, String, String) {
    use ring::signature::{Ed25519KeyPair, KeyPair};
    let active = worker
        .ssh_key_store
        .get_active_key()
        .expect("load active ssh key")
        .expect("active ssh key");
    let ssh_kp = Ed25519KeyPair::from_pkcs8(&active.decrypted_private_key_pkcs8).expect("ssh kp");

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
    let ssh_payload = crate::types::build_ssh_e2e_signature_payload(
        &active.record.device_code,
        &active.record.ssh_key_fingerprint,
        &challenge_id,
        &challenge,
        &caller_ephemeral_pub,
        &caller_pubkey_b64,
        ts,
    );
    let ssh_sig = engine.encode(ssh_kp.sign(ssh_payload.as_bytes()).as_ref());
    let proof = crate::types::SshAuthProof {
        challenge_id,
        challenge,
        timestamp: ts,
        signature: ssh_sig,
    };

    let eph_payload = crate::types::build_ephemeral_signature_payload_v2(
        &ssh_device_binding_context(&active.record.device_code),
        &caller_long_term_fp,
        &caller_ephemeral_pub,
        ts,
    );
    let eph_sig_raw = engine.encode(caller_pop_kp.sign(eph_payload.as_bytes()).as_ref());
    let caller_ephemeral_sig = crate::types::encode_ephemeral_sig_v2(ts, &eph_sig_raw);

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
    event.caller_ephemeral_pub = Some("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_string());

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
