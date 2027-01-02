struct DataDirGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    old_env: Option<String>,
    old_dir: std::path::PathBuf,
}

impl DataDirGuard {
    fn set(path: &std::path::Path) -> Self {
        let lock = crate::remote_shell_test_guard();
        let old_env = std::env::var("BIFROST_DATA_DIR").ok();
        let old_dir = bifrost_storage::data_dir();
        std::env::set_var("BIFROST_DATA_DIR", path);
        bifrost_storage::set_data_dir(path.to_path_buf());
        Self {
            _lock: lock,
            old_env,
            old_dir,
        }
    }
}

impl Drop for DataDirGuard {
    fn drop(&mut self) {
        match self.old_env.take() {
            Some(v) => std::env::set_var("BIFROST_DATA_DIR", v),
            None => std::env::remove_var("BIFROST_DATA_DIR"),
        }
        bifrost_storage::set_data_dir(self.old_dir.clone());
    }
}

use super::*;

pub(super) static BROKER_TEST_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn active_grant() -> GrantInfo {
    use crate::types::{AuthMethod, FileAccessScope, GrantMode, GrantScope};

    GrantInfo {
        grant_id: "grant-test".to_string(),
        client_instance_id: "client".to_string(),
        caller_fingerprint: "caller".to_string(),
        caller_display_name: None,
        label: None,
        grant_mode: GrantMode::Permanent,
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

fn envelope(command: RemoteCommand) -> RemoteExecutionEnvelope {
    RemoteExecutionEnvelope::from_command(&command)
}

fn capabilities_for(token: &str, relay_url: &str) -> parking_lot::RwLock<RelayCapabilities> {
    let mut capabilities = RelayCapabilities::default();
    capabilities
        .relay_by_token
        .insert(token.to_string(), relay_url.to_string());
    capabilities
        .token_by_relay
        .insert(relay_url.to_string(), token.to_string());
    parking_lot::RwLock::new(capabilities)
}

#[test]
fn broker_client_requires_all_capability_environment() {
    let _lock = BROKER_TEST_ENV_LOCK.blocking_lock();
    std::env::remove_var(BROKER_ADDR_ENV);
    std::env::remove_var(BROKER_TOKEN_ENV);
    assert!(!broker_client_configured());
}

#[tokio::test(flavor = "current_thread")]
async fn broker_client_streams_chunked_stdin_stdout_and_terminal_frames() {
    let _lock = BROKER_TEST_ENV_LOCK.lock().await;

    async fn bind_listener() -> (TcpListener, String) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        std::env::set_var(BROKER_ADDR_ENV, &addr);
        std::env::set_var(BROKER_TOKEN_ENV, "token");
        (listener, addr)
    }

    let (listener, _) = bind_listener().await;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read_half, mut write_half) = stream.into_split();
        let mut reader = BufReader::new(read_half);
        let start =
            bifrost_worker_runtime::read_limited_async_line(&mut reader, BROKER_MAX_FRAME_BYTES)
                .await
                .unwrap()
                .unwrap();
        assert!(matches!(
            serde_json::from_str::<BrokerRequest>(&start).unwrap(),
            BrokerRequest::Start { token, .. } if token == "token"
        ));
        let mut stdin = Vec::new();
        loop {
            let line = bifrost_worker_runtime::read_limited_async_line(
                &mut reader,
                BROKER_MAX_FRAME_BYTES,
            )
            .await
            .unwrap()
            .unwrap();
            match serde_json::from_str::<BrokerRequest>(&line).unwrap() {
                BrokerRequest::Stdin { data_base64 } => stdin.extend(
                    base64::engine::general_purpose::STANDARD
                        .decode(data_base64)
                        .unwrap(),
                ),
                BrokerRequest::StdinClose => break,
                BrokerRequest::Start { .. } => panic!("unexpected duplicate start"),
            }
        }
        assert_eq!(stdin.len(), BROKER_STDIN_CHUNK_BYTES + 7);
        write_response(
            &mut write_half,
            &BrokerResponse::Stdout {
                data_base64: base64::engine::general_purpose::STANDARD.encode(b"streamed"),
            },
        )
        .await
        .unwrap();
        write_response(
            &mut write_half,
            &BrokerResponse::Result {
                response: RemoteInvokeResponse {
                    exit_code: 7,
                    ..Default::default()
                },
            },
        )
        .await
        .unwrap();
    });
    let (stdin_tx, stdin_rx) = mpsc::channel(1);
    stdin_tx
        .send(vec![b'i'; BROKER_STDIN_CHUNK_BYTES + 7])
        .await
        .unwrap();
    drop(stdin_tx);
    let mut stdout = Vec::new();
    let response =
        execute_via_main_broker(&RemoteCommand::default(), Some(stdin_rx), &mut |chunk| {
            stdout.extend(chunk);
            std::future::ready(Ok(()))
        })
        .await
        .unwrap();
    assert_eq!(response.exit_code, 7);
    assert_eq!(stdout, b"streamed");
    server.await.unwrap();

    let (listener, _) = bind_listener().await;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read_half, mut write_half) = stream.into_split();
        let mut reader = BufReader::new(read_half);
        let start =
            bifrost_worker_runtime::read_limited_async_line(&mut reader, BROKER_MAX_FRAME_BYTES)
                .await
                .unwrap()
                .unwrap();
        assert!(matches!(
            serde_json::from_str::<BrokerRequest>(&start).unwrap(),
            BrokerRequest::Start { .. }
        ));
        // Reject immediately, but drain the racing StdinClose just as the broker does.
        write_terminal_response(
            &mut reader,
            &mut write_half,
            &BrokerResponse::Error {
                error: "rejected".to_string(),
            },
        )
        .await
        .unwrap();
    });
    let error = execute_via_main_broker(&RemoteCommand::default(), None, &mut |_| {
        std::future::ready(Ok(()))
    })
    .await
    .unwrap_err();
    assert_eq!(error, "rejected");
    server.await.unwrap();

    std::env::remove_var(BROKER_ADDR_ENV);
    assert!(execute_via_main_broker(
        &RemoteCommand::default(),
        None,
        &mut |_| std::future::ready(Ok(())),
    )
    .await
    .unwrap_err()
    .contains(BROKER_ADDR_ENV));
    std::env::remove_var(BROKER_TOKEN_ENV);
}

#[test]
fn worker_environment_contains_only_the_broker_capabilities() {
    let endpoint = BrokerEndpoint::for_test(
        "127.0.0.1:12345",
        "https://relay.example",
        "previous-capability",
    );
    let mut spec = bifrost_worker_runtime::WorkerSpawnSpec::new(
        "remote",
        bifrost_worker_runtime::WorkerKind::RemoteInvoke,
        "bifrost",
        Vec::new(),
    );
    configure_worker_env(&mut spec, &endpoint, "https://relay.example");
    assert_eq!(spec.env.get(BROKER_ADDR_ENV), Some(&endpoint.addr));
    let token = spec.env.get(BROKER_TOKEN_ENV).unwrap();
    assert_ne!(token, "previous-capability");
    assert_eq!(
        endpoint.capabilities.read().relay_by_token.get(token),
        Some(&"https://relay.example".to_string())
    );
    assert!(!endpoint
        .capabilities
        .read()
        .relay_by_token
        .contains_key("previous-capability"));

    let other_token = endpoint.issue_relay_token("https://other-relay.example");
    let capabilities = endpoint.capabilities.read();
    assert_eq!(
        capabilities
            .relay_by_token
            .get(&other_token)
            .map(String::as_str),
        Some("https://other-relay.example")
    );
    assert_ne!(other_token, *token);
}

#[tokio::test]
async fn main_broker_endpoint_is_loopback_stable_and_refreshes_runtime_state() {
    let _lock = BROKER_TEST_ENV_LOCK.lock().await;
    let host = RemoteHostContext::default();
    let first = ensure_main_broker(host.clone(), "127.0.0.1".to_string(), 0)
        .await
        .unwrap();
    let second = ensure_main_broker(host, "localhost".to_string(), 1)
        .await
        .unwrap();
    assert_eq!(first.addr, second.addr);
    assert!(Arc::ptr_eq(&first.capabilities, &second.capabilities));
    assert!(first.addr.starts_with("127.0.0.1:"));
    let runtime = runtime_state().read().clone().unwrap();
    assert_eq!(runtime.admin_host, "localhost");
    assert_eq!(runtime.admin_port, 1);

    let stale = broker_server().lock().await.take().unwrap();
    stale.task.abort();
    let _ = stale.task.await;
    let recovered = ensure_main_broker(RemoteHostContext::default(), "127.0.0.1".to_string(), 2)
        .await
        .unwrap();
    assert!(!Arc::ptr_eq(&recovered.capabilities, &first.capabilities));
}

#[tokio::test(flavor = "current_thread")]
async fn main_broker_reauthorizes_and_executes_a_persisted_readonly_grant() {
    let _lock = BROKER_TEST_ENV_LOCK.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let _data_dir = DataDirGuard::set(temp.path());
    let relay_url = "https://relay.valid-broker.test";
    let grant = active_grant();
    GrantInfoStore::new(temp.path())
        .upsert(relay_url, &grant.grant_id, &grant)
        .unwrap();

    let admin_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let admin_port = admin_listener.local_addr().unwrap().port();
    let admin = tokio::spawn(async move {
        let paths = Arc::new(std::sync::Mutex::new(Vec::new()));
        for _ in 0..2 {
            let (stream, _) = admin_listener.accept().await.unwrap();
            let paths = paths.clone();
            let service = hyper::service::service_fn(
                move |request: hyper::Request<hyper::body::Incoming>| {
                    let paths = paths.clone();
                    async move {
                        paths.lock().unwrap().push(request.uri().path().to_string());
                        Ok::<_, std::convert::Infallible>(
                            hyper::Response::builder()
                                .header(hyper::header::CONNECTION, "close")
                                .body(http_body_util::Full::new(bytes::Bytes::from_static(b"{}")))
                                .unwrap(),
                        )
                    }
                },
            );
            hyper::server::conn::http1::Builder::new()
                .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                .await
                .unwrap();
        }
        Arc::try_unwrap(paths).unwrap().into_inner().unwrap()
    });

    let endpoint = ensure_main_broker(
        RemoteHostContext::default(),
        "127.0.0.1".to_string(),
        admin_port,
    )
    .await
    .unwrap();
    let command = RemoteCommand {
        command: "status".to_string(),
        grant_id: Some(grant.grant_id.clone()),
        caller_fingerprint: Some(grant.caller_fingerprint.clone()),
        file_access: grant.file_access,
        ..Default::default()
    };
    let mut stream = TcpStream::connect(&endpoint.addr).await.unwrap();
    let token = endpoint.issue_relay_token(relay_url);
    write_request(
        &mut stream,
        &BrokerRequest::Start {
            token,
            envelope: Box::new(envelope(command)),
        },
    )
    .await
    .unwrap();
    write_request(&mut stream, &BrokerRequest::StdinClose)
        .await
        .unwrap();

    let mut reader = BufReader::new(stream);
    let mut stdout = Vec::new();
    let response = loop {
        let line =
            bifrost_worker_runtime::read_limited_async_line(&mut reader, BROKER_MAX_FRAME_BYTES)
                .await
                .unwrap()
                .expect("broker terminal response");
        match serde_json::from_str::<BrokerResponse>(&line).unwrap() {
            BrokerResponse::Stdout { data_base64 } => stdout.extend(
                base64::engine::general_purpose::STANDARD
                    .decode(data_base64)
                    .unwrap(),
            ),
            BrokerResponse::Result { response } => break response,
            BrokerResponse::Error { error } => panic!("valid broker call failed: {error}"),
        }
    };

    assert_eq!(
        response.exit_code, 0,
        "broker response stderr={:?} stdout={:?}",
        response.stderr, response.stdout
    );
    assert!(!stdout.is_empty());
    assert!(serde_json::from_slice::<serde_json::Value>(&stdout).is_ok());
    let persisted = GrantInfoStore::new(temp.path())
        .load_for_relay(relay_url)
        .unwrap();
    assert_eq!(persisted[&grant.grant_id].use_count, 1);
    assert!(persisted[&grant.grant_id].last_used_at.is_some());
    let paths = admin.await.unwrap();
    assert_eq!(
        paths,
        [
            "/_bifrost/api/power/remote-call".to_string(),
            "/_bifrost/api/system".to_string()
        ]
    );
}

#[tokio::test]
async fn stdout_forwarder_preserves_non_shell_command_output() {
    let (sender, mut receiver) = mpsc::channel(1);
    let expected = br#"{"content_b64":"cmVtb3RlLWZpbGU="}"#.to_vec();

    forward_stdout_chunk(&sender, expected.clone())
        .await
        .unwrap();

    assert_eq!(receiver.recv().await, Some(expected));
}

#[tokio::test]
async fn buffered_stdout_is_written_before_terminal_result() {
    use tokio::io::AsyncReadExt;

    let (sender, mut receiver) = mpsc::channel(1);
    sender.send(b"final-frame".to_vec()).await.unwrap();
    drop(sender);
    let (mut client, mut server) = tokio::io::duplex(1024);

    write_buffered_stdout(&mut server, &mut receiver)
        .await
        .unwrap();
    drop(server);

    let mut encoded = String::new();
    client.read_to_string(&mut encoded).await.unwrap();
    let frame: BrokerResponse = serde_json::from_str(encoded.trim()).unwrap();
    match frame {
        BrokerResponse::Stdout { data_base64 } => assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(data_base64)
                .unwrap(),
            b"final-frame"
        ),
        other => panic!("expected stdout frame, got {other:?}"),
    }
}

#[tokio::test]
async fn broker_frame_writers_round_trip_and_bound_oversized_frames() {
    use tokio::io::AsyncReadExt;

    let (mut client, mut server) = tokio::io::duplex(1024);
    write_request(&mut server, &BrokerRequest::StdinClose)
        .await
        .unwrap();
    write_response(
        &mut server,
        &BrokerResponse::Error {
            error: "bounded".to_string(),
        },
    )
    .await
    .unwrap();
    drop(server);
    let mut text = String::new();
    client.read_to_string(&mut text).await.unwrap();
    let mut lines = text.lines();
    assert!(matches!(
        serde_json::from_str::<BrokerRequest>(lines.next().unwrap()).unwrap(),
        BrokerRequest::StdinClose
    ));
    assert!(matches!(
        serde_json::from_str::<BrokerResponse>(lines.next().unwrap()).unwrap(),
        BrokerResponse::Error { error } if error == "bounded"
    ));

    let oversized = BrokerRequest::Stdin {
        data_base64: "x".repeat(BROKER_MAX_FRAME_BYTES),
    };
    assert!(write_request(&mut tokio::io::sink(), &oversized)
        .await
        .unwrap_err()
        .contains("exceeds"));
}

#[tokio::test]
async fn broker_connection_rejects_missing_malformed_and_unauthorized_start() {
    let _lock = BROKER_TEST_ENV_LOCK.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let _data_dir = DataDirGuard::set(temp.path());

    async fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (client, accepted) = tokio::join!(TcpStream::connect(addr), listener.accept());
        (client.unwrap(), accepted.unwrap().0)
    }

    let (client, server) = pair().await;
    drop(client);
    let capabilities = capabilities_for("token", "https://missing-grant.example.test");
    assert!(serve_connection(server, &capabilities)
        .await
        .unwrap_err()
        .contains("closed before start"));

    let (mut client, server) = pair().await;
    client.write_all(b"not-json\n").await.unwrap();
    assert!(serve_connection(server, &capabilities)
        .await
        .unwrap_err()
        .contains("parse Remote Execution broker start"));

    let (mut client, server) = pair().await;
    write_request(&mut client, &BrokerRequest::StdinClose)
        .await
        .unwrap();
    assert!(serve_connection(server, &capabilities)
        .await
        .unwrap_err()
        .contains("requires start"));

    let (mut client, server) = pair().await;
    write_request(
        &mut client,
        &BrokerRequest::Start {
            token: "wrong".to_string(),
            envelope: Box::new(envelope(RemoteCommand::default())),
        },
    )
    .await
    .unwrap();
    client.shutdown().await.unwrap();
    serve_connection(server, &capabilities).await.unwrap();
    let mut reader = BufReader::new(client);
    let line = bifrost_worker_runtime::read_limited_async_line(&mut reader, BROKER_MAX_FRAME_BYTES)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        serde_json::from_str::<BrokerResponse>(&line).unwrap(),
        BrokerResponse::Error { error } if error.contains("capability token")
    ));

    *runtime_state().write() = Some(BrokerRuntimeState {
        host: RemoteHostContext::default(),
        admin_host: "127.0.0.1".to_string(),
        admin_port: 9,
    });
    let (mut client, server) = pair().await;
    write_request(
        &mut client,
        &BrokerRequest::Start {
            token: "token".to_string(),
            envelope: Box::new(envelope(RemoteCommand {
                grant_id: Some("missing-grant".to_string()),
                ..Default::default()
            })),
        },
    )
    .await
    .unwrap();
    client.shutdown().await.unwrap();
    serve_connection(server, &capabilities).await.unwrap();
    let mut reader = BufReader::new(client);
    let line = bifrost_worker_runtime::read_limited_async_line(&mut reader, BROKER_MAX_FRAME_BYTES)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        serde_json::from_str::<BrokerResponse>(&line).unwrap(),
        BrokerResponse::Error { error } if error.contains("not authorized")
    ));
    *runtime_state().write() = None;

    let (stdout_tx, stdout_rx) = mpsc::channel(1);
    drop(stdout_rx);
    assert!(forward_stdout_chunk(&stdout_tx, b"orphaned".to_vec())
        .await
        .unwrap_err()
        .to_string()
        .contains("consumer closed"));
}

#[tokio::test(flavor = "current_thread")]
async fn broker_rejects_disconnected_invalid_oversized_and_duplicate_stdin_frames() {
    let _lock = BROKER_TEST_ENV_LOCK.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let _data_dir = DataDirGuard::set(temp.path());
    let relay_url = "https://relay.stdin-guards.test";
    let grant = active_grant();
    GrantInfoStore::new(temp.path())
        .upsert(relay_url, &grant.grant_id, &grant)
        .unwrap();
    *runtime_state().write() = Some(BrokerRuntimeState {
        host: RemoteHostContext::default(),
        admin_host: "127.0.0.1".to_string(),
        admin_port: 9,
    });

    async fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (client, accepted) = tokio::join!(TcpStream::connect(addr), listener.accept());
        (client.unwrap(), accepted.unwrap().0)
    }

    let start = || BrokerRequest::Start {
        token: "token".to_string(),
        envelope: Box::new(envelope(RemoteCommand {
            command: "status".to_string(),
            grant_id: Some(grant.grant_id.clone()),
            caller_fingerprint: Some(grant.caller_fingerprint.clone()),
            file_access: grant.file_access,
            ..Default::default()
        })),
    };
    let capabilities = capabilities_for("token", relay_url);

    let (mut client, server) = pair().await;
    write_request(&mut client, &start()).await.unwrap();
    drop(client);
    assert!(serve_connection(server, &capabilities)
        .await
        .unwrap_err()
        .contains("client disconnected"));

    let (mut client, server) = pair().await;
    write_request(&mut client, &start()).await.unwrap();
    client.write_all(b"not-json\n").await.unwrap();
    assert!(serve_connection(server, &capabilities)
        .await
        .unwrap_err()
        .contains("parse Remote Execution broker stdin"));

    let (mut client, server) = pair().await;
    write_request(&mut client, &start()).await.unwrap();
    write_request(
        &mut client,
        &BrokerRequest::Stdin {
            data_base64: "%%%".to_string(),
        },
    )
    .await
    .unwrap();
    assert!(serve_connection(server, &capabilities)
        .await
        .unwrap_err()
        .contains("decode Remote Execution broker stdin"));

    let (mut client, server) = pair().await;
    write_request(&mut client, &start()).await.unwrap();
    write_request(
        &mut client,
        &BrokerRequest::Stdin {
            data_base64: base64::engine::general_purpose::STANDARD.encode(vec![
                0;
                BROKER_STDIN_CHUNK_BYTES
                    + 1
            ]),
        },
    )
    .await
    .unwrap();
    assert!(serve_connection(server, &capabilities)
        .await
        .unwrap_err()
        .contains("stdin chunk exceeds hard limit"));

    let (mut client, server) = pair().await;
    write_request(&mut client, &start()).await.unwrap();
    write_request(&mut client, &start()).await.unwrap();
    assert!(serve_connection(server, &capabilities)
        .await
        .unwrap_err()
        .contains("duplicate Remote Execution broker start"));
    *runtime_state().write() = None;
}

#[test]
fn persisted_grant_authorization_rejects_every_authority_mismatch() {
    use crate::types::{FileAccessScope, GrantScope};

    let command = RemoteCommand {
        grant_id: Some("grant-test".to_string()),
        caller_fingerprint: Some("caller".to_string()),
        file_access: FileAccessScope::None,
        ..Default::default()
    };
    let valid = envelope(command.clone());

    let mut grant = active_grant();
    grant.status = GrantStatus::Revoked;
    assert!(
        validate_and_consume_grant("grant-test", &mut grant, &valid, 10)
            .unwrap_err()
            .contains("not active")
    );

    let mut grant = active_grant();
    grant.expires_at = Some(10);
    assert!(
        validate_and_consume_grant("grant-test", &mut grant, &valid, 10)
            .unwrap_err()
            .contains("expired")
    );

    let mut grant = active_grant();
    grant.remaining_calls = Some(0);
    assert!(
        validate_and_consume_grant("grant-test", &mut grant, &valid, 10)
            .unwrap_err()
            .contains("remaining calls")
    );

    let mut bad_command = command.clone();
    bad_command.caller_fingerprint = Some("other".to_string());
    assert!(validate_and_consume_grant(
        "grant-test",
        &mut active_grant(),
        &envelope(bad_command),
        10,
    )
    .unwrap_err()
    .contains("caller fingerprint"));

    let mut grant = active_grant();
    grant.ssh_key_fingerprint = Some("ssh".to_string());
    assert!(
        validate_and_consume_grant("grant-test", &mut grant, &valid, 10)
            .unwrap_err()
            .contains("SSH fingerprint")
    );

    let mut bad_command = command.clone();
    bad_command.file_access = FileAccessScope::Read;
    assert!(validate_and_consume_grant(
        "grant-test",
        &mut active_grant(),
        &envelope(bad_command),
        10,
    )
    .unwrap_err()
    .contains("file access"));

    let mut bad_command = command;
    bad_command.kind = crate::types::CommandKind::PowerMgmt;
    let mut grant = active_grant();
    grant.grant_scope = GrantScope::RemoteQuery;
    assert!(
        validate_and_consume_grant("grant-test", &mut grant, &envelope(bad_command), 10,)
            .unwrap_err()
            .contains("does not allow")
    );

    let mut grant = active_grant();
    validate_and_consume_grant("grant-test", &mut grant, &valid, 42).unwrap();
    assert_eq!(grant.use_count, 1);
    assert_eq!(grant.last_command_at, Some(42));
    assert_eq!(grant.last_used_at, Some(42));
    assert_eq!(grant.remaining_calls, None);
    assert_eq!(grant.status, GrantStatus::Active);
}

#[test]
fn main_broker_consumes_one_shot_grant_once() {
    use crate::types::{FileAccessScope, GrantMode};

    let mut grant = active_grant();
    grant.grant_id = "grant-once".to_string();
    grant.grant_mode = GrantMode::Once;
    grant.max_calls = Some(1);
    grant.remaining_calls = Some(1);
    let command = RemoteCommand {
        grant_id: Some("grant-once".to_string()),
        caller_fingerprint: Some("caller".to_string()),
        file_access: FileAccessScope::None,
        ..Default::default()
    };
    let envelope = RemoteExecutionEnvelope::from_command(&command);

    validate_and_consume_grant("grant-once", &mut grant, &envelope, 42).unwrap();
    assert_eq!(grant.remaining_calls, Some(0));
    assert_eq!(grant.status, GrantStatus::Consumed);
    assert_eq!(grant.use_count, 1);
    assert!(validate_and_consume_grant("grant-once", &mut grant, &envelope, 43).is_err());
}

#[test]
fn main_broker_reselects_worker_supplied_shell_policy_from_persisted_grant() {
    use crate::types::{FileAccessScope, GrantScope};

    let temp = tempfile::tempdir().unwrap();
    let _data_dir = DataDirGuard::set(temp.path());
    let relay_url = "https://relay.shell-policy.test";
    let mut grant = active_grant();
    grant.grant_scope = GrantScope::RemoteShellExec;
    bifrost_storage::ensure_default_ssh_key_shell_policy().unwrap();
    grant.policy_binding = Some(serde_json::json!({
        "mode": "selected",
        "policy_ids": [bifrost_storage::DEFAULT_SSH_KEY_SHELL_POLICY_ID]
    }));
    grant.shell_policy_set_version_snapshot = Some(
        bifrost_storage::RemoteShellStore::new()
            .unwrap()
            .current_version()
            .unwrap(),
    );
    GrantInfoStore::new(temp.path())
        .upsert(relay_url, &grant.grant_id, &grant)
        .unwrap();
    let command = RemoteCommand {
        kind: crate::types::CommandKind::ShellExec,
        command: "echo should-not-run".to_string(),
        command_text: Some("echo should-not-run".to_string()),
        exec_mode: Some(crate::types::ShellExecMode::ShellText),
        policy_id: Some("worker-selected-policy".to_string()),
        grant_id: Some(grant.grant_id.clone()),
        caller_fingerprint: Some(grant.caller_fingerprint.clone()),
        file_access: FileAccessScope::None,
        ..Default::default()
    };
    let runtime = BrokerRuntimeState {
        host: RemoteHostContext::default(),
        admin_host: "127.0.0.1".to_string(),
        admin_port: 0,
    };
    let store = bifrost_storage::RemoteShellStore::new().unwrap();
    let mut set = store.load().unwrap();
    set.version += 1;
    set.policies[0].name = "Renamed".into();
    store.save(&set).unwrap();
    let authorized = reauthorize_intent(relay_url, envelope(command.clone()), &runtime).unwrap();
    assert_eq!(
        authorized.policy_id.as_deref(),
        Some(bifrost_storage::DEFAULT_SSH_KEY_SHELL_POLICY_ID)
    );
    set.version += 1;
    set.policies[0].id = "replacement".into();
    store.save(&set).unwrap();
    let error = reauthorize_intent(relay_url, envelope(command), &runtime).unwrap_err();
    assert!(error.contains("not found"), "{error}");
    let persisted = GrantInfoStore::new(temp.path())
        .load_for_relay(relay_url)
        .unwrap();
    assert_eq!(persisted[&grant.grant_id].use_count, 1);
}
