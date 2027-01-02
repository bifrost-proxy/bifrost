use super::tests_pairing_e2e::spawn_recording_mock_relay;
use super::tests_sse_ssh::*;
use super::*;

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
    let enc_ok = crate::types::encrypt_open_call_command_v3(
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
            let inner: Value = serde_json::from_str(sf["frame_json"].as_str().expect("frame_json"))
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
    let enc_fail = crate::types::encrypt_open_call_command_v3(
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
    let enc_mismatch = crate::types::encrypt_open_call_command_v3(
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
    let enc_mutating = crate::types::encrypt_open_call_command_v3(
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
    let enc_shell = crate::types::encrypt_open_call_command_v3(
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
    let enc_stdin_rej = crate::types::encrypt_open_call_command_v3(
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
    let enc_busy = crate::types::encrypt_open_call_command_v3(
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
    let enc_file_err = crate::types::encrypt_open_call_command_v3(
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

    let harness = TestDataDir::new();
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
        RemoteHostContext::default(),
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
    let enc_frame_only = crate::types::encrypt_open_call_command_v3(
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
    let enc_stream_only = crate::types::encrypt_open_call_command_v3(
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
    let enc_frame_fail = crate::types::encrypt_open_call_command_v3(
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
