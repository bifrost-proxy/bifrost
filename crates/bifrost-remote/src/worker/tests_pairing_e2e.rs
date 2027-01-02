use super::tests_sse_ssh::*;
use super::*;
use base64::Engine;
use ring::agreement::{EphemeralPrivateKey, X25519};
use ring::rand::SystemRandom;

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
    let aad = build_call_frame_aad_v3(call_id, 1, FrameDirection::ClientToCaller, "stream_frame");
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
    let verified_target_fp = crate::types::verify_target_ephemeral_sig(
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

pub(super) async fn spawn_recording_mock_relay(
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
        spawn_recording_mock_relay(Arc::clone(&records), "grant-e2e-approved".to_string()).await;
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
    let caller_fp = crate::types::fingerprint_long_term_pubkey(&caller_pub_b64).expect("fp");
    let now = now_millis();
    let payload = crate::types::build_ephemeral_signature_payload_v2(
        &pair_code_binding_context(&pair_code),
        &caller_fp,
        &caller_eph,
        now,
    );
    let sig_b64 = base64::engine::general_purpose::STANDARD
        .encode(caller_pop_kp.sign(payload.as_bytes()).as_ref());
    let wire_sig = crate::types::encode_ephemeral_sig_v2(now, &sig_b64);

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
    let payload_8m = crate::types::build_ephemeral_signature_payload_v2(
        &pair_code_binding_context(&pair_code_8m),
        &caller_fp,
        &caller_eph,
        eight_minutes_ago,
    );
    let sig_8m_b64 = base64::engine::general_purpose::STANDARD
        .encode(caller_pop_kp.sign(payload_8m.as_bytes()).as_ref());
    let wire_sig_8m = crate::types::encode_ephemeral_sig_v2(eight_minutes_ago, &sig_8m_b64);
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
    let payload_expired = crate::types::build_ephemeral_signature_payload_v2(
        &pair_code_binding_context(&pair_code_8m),
        &caller_fp,
        &caller_eph,
        expired_sig_ts,
    );
    let sig_expired_b64 = base64::engine::general_purpose::STANDARD
        .encode(caller_pop_kp.sign(payload_expired.as_bytes()).as_ref());
    let wire_sig_expired = crate::types::encode_ephemeral_sig_v2(expired_sig_ts, &sig_expired_b64);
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
