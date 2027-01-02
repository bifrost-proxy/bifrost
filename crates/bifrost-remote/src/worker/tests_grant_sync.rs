use super::tests_sse_ssh::*;
use super::*;
use base64::Engine;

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

    let mut cfg = crate::file_policy_store::load_raw_config();
    let grant = cfg
        .grants
        .iter_mut()
        .find(|grant| {
            grant.match_.ssh_fingerprint.as_deref()
                == Some(material.record.ssh_key_fingerprint.as_str())
        })
        .expect("seeded ssh file-access grant");
    grant.ops = legacy_ops;
    crate::file_policy_store::save_raw_config(&cfg).expect("save legacy file-access config");

    worker
        .ensure_active_ssh_file_access_policy()
        .expect("ensure policy");

    let cfg = crate::file_policy_store::load_raw_config();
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
