use super::*;
use bifrost_worker_runtime::{WorkerFrame, WorkerLifecycleState, WorkerRequest};

async fn dispatch_worker_frame(
    frame: ParentFrame,
    context: Arc<WorkerStdioContext>,
    state: Arc<RemoteExecutionRuntime>,
    admin_host: &str,
    admin_port: u16,
) -> Result<(), String> {
    let admin_host = admin_host.to_string();
    tokio::spawn(async move {
        handle_worker_frame(frame, context, state, &admin_host, admin_port).await
    })
    .await
    .expect("Remote Execution worker dispatch task")
}

#[test]
fn execution_envelope_preserves_runtime_security_context() {
    let command = RemoteCommand {
        grant_id: Some("grant-1".to_string()),
        caller_fingerprint: Some("caller-1".to_string()),
        ssh_fingerprint: Some("ssh-1".to_string()),
        file_access: FileAccessScope::ReadWrite,
        ..Default::default()
    };
    let restored = RemoteExecutionEnvelope::from_command(&command).into_command();
    assert_eq!(restored.grant_id.as_deref(), Some("grant-1"));
    assert_eq!(restored.caller_fingerprint.as_deref(), Some("caller-1"));
    assert_eq!(restored.ssh_fingerprint.as_deref(), Some("ssh-1"));
    assert_eq!(restored.file_access, FileAccessScope::ReadWrite);
}

#[test]
fn execution_id_rejects_path_like_values() {
    assert!(validate_execution_id("../../escape").is_err());
    assert!(validate_execution_id("valid-id-1").is_ok());
}

#[test]
fn execution_id_spawn_and_isolation_contract_are_bounded() {
    for invalid in ["", "bad_value", "x/y"] {
        assert!(validate_execution_id(invalid).is_err());
    }
    assert!(validate_execution_id(&"x".repeat(129)).is_err());

    let spec = spawn_spec("execution-1", "127.0.0.1", 9876, Some(1)).unwrap();
    assert_eq!(spec.key, "remote_execution:execution-1");
    assert_eq!(spec.kind, WorkerKind::RemoteExecution);
    assert_eq!(spec.max_concurrency, 8);
    assert_eq!(spec.max_queue_depth, 64);
    assert_eq!(spec.request_timeout, Duration::from_secs(31));
    assert_eq!(
        spec.env
            .get(REMOTE_EXECUTION_PARENT_ENV)
            .map(String::as_str),
        Some("0")
    );
    assert!(spec
        .env_remove
        .iter()
        .any(|value| value == "BIFROST_REMOTE_SESSION_TOKEN"));
    assert!(spec
        .stderr_path
        .unwrap()
        .ends_with("execution-1.stderr.log"));
    assert!(remote_execution_runtime_root().ends_with("workers/remote-execution"));
    let _ = should_isolate_remote_execution();
}

#[tokio::test]
async fn stdout_events_validate_identity_payload_and_consumer_errors() {
    let event = |job_id: Option<&str>, event: &str, payload: serde_json::Value| WorkerEvent {
        request_id: Some("request".to_string()),
        job_id: job_id.map(ToString::to_string),
        event: event.to_string(),
        payload,
    };
    let mut output = Vec::new();
    handle_stdout_event(
        Some(event(
            Some("execution"),
            REMOTE_EXECUTION_EVENT,
            serde_json::json!({
                "dataBase64": base64::engine::general_purpose::STANDARD.encode(b"stdout")
            }),
        )),
        "execution",
        &mut |chunk| {
            output.extend(chunk);
            std::future::ready(Ok(()))
        },
    )
    .await
    .unwrap();
    assert_eq!(output, b"stdout");

    for ignored in [
        event(Some("other"), REMOTE_EXECUTION_EVENT, serde_json::json!({})),
        event(Some("execution"), "other", serde_json::json!({})),
    ] {
        handle_stdout_event(Some(ignored), "execution", &mut |_| {
            std::future::ready(Ok(()))
        })
        .await
        .unwrap();
    }
    assert!(
        handle_stdout_event(None, "execution", &mut |_| { std::future::ready(Ok(())) })
            .await
            .unwrap_err()
            .contains("channel closed")
    );
    assert!(handle_stdout_event(
        Some(event(
            Some("execution"),
            REMOTE_EXECUTION_EVENT,
            serde_json::json!({})
        )),
        "execution",
        &mut |_| std::future::ready(Ok(())),
    )
    .await
    .unwrap_err()
    .contains("missing dataBase64"));
    assert!(handle_stdout_event(
        Some(event(
            Some("execution"),
            REMOTE_EXECUTION_EVENT,
            serde_json::json!({"dataBase64": "%%%"})
        )),
        "execution",
        &mut |_| std::future::ready(Ok(())),
    )
    .await
    .unwrap_err()
    .contains("decode remote execution stdout"));
    assert!(handle_stdout_event(
        Some(event(
            Some("execution"),
            REMOTE_EXECUTION_EVENT,
            serde_json::json!({
                "dataBase64": base64::engine::general_purpose::STANDARD.encode(b"stdout")
            })
        )),
        "execution",
        &mut |_| std::future::ready(Err(bifrost_core::BifrostError::Config(
            "consumer failed".to_string(),
        ))),
    )
    .await
    .unwrap_err()
    .contains("consumer failed"));
}

#[tokio::test]
async fn worker_dispatch_covers_prepared_input_run_errors_and_controls() {
    // The shutdown assertion drains the same registry as the parent tests.
    let _jobs_guard = bifrost_worker_runtime::worker_jobs_test_guard_async().await;
    let _ = stop_all_registered_executions(Duration::from_secs(1)).await;
    let state = Arc::new(RemoteExecutionRuntime::default());
    let (context, mut output) = WorkerStdioContext::test_context(WorkerKind::RemoteExecution);
    let request = |id: &str, operation: &str, payload: serde_json::Value, job_id: Option<&str>| {
        ParentFrame::Request {
            request: WorkerRequest {
                request_id: id.to_string(),
                job_id: job_id.map(ToString::to_string),
                deadline_unix_ms: None,
                operation: operation.to_string(),
                payload,
            },
        }
    };

    dispatch_worker_frame(
        request(
            "prepare",
            "remote_execution.prepare",
            serde_json::json!({"executionId": "exec-1"}),
            None,
        ),
        context.clone(),
        state.clone(),
        "127.0.0.1",
        0,
    )
    .await
    .unwrap();
    let WorkerFrame::Response { response } = output.recv().await.unwrap() else {
        panic!("expected prepare response")
    };
    assert_eq!(response.payload["prepared"], true);

    dispatch_worker_frame(
        request(
            "stdin",
            "remote_execution.stdin",
            serde_json::json!({
                "executionId": "exec-1",
                "dataBase64": base64::engine::general_purpose::STANDARD.encode(b"input")
            }),
            None,
        ),
        context.clone(),
        state.clone(),
        "127.0.0.1",
        0,
    )
    .await
    .unwrap();
    let WorkerFrame::Response { response } = output.recv().await.unwrap() else {
        panic!("expected stdin response")
    };
    assert_eq!(response.payload["accepted"], true);

    dispatch_worker_frame(
        request(
            "close",
            "remote_execution.stdin_close",
            serde_json::json!({"executionId": "exec-1"}),
            None,
        ),
        context.clone(),
        state.clone(),
        "127.0.0.1",
        0,
    )
    .await
    .unwrap();
    let WorkerFrame::Response { response } = output.recv().await.unwrap() else {
        panic!("expected close response")
    };
    assert_eq!(response.payload["closed"], true);

    dispatch_worker_frame(
        request(
            "run",
            "remote_execution.run",
            serde_json::to_value(RemoteExecutionEnvelope::from_command(&RemoteCommand {
                command: "unsupported.query".to_string(),
                ..Default::default()
            }))
            .unwrap(),
            Some("exec-1"),
        ),
        context.clone(),
        state.clone(),
        "127.0.0.1",
        0,
    )
    .await
    .unwrap();
    let WorkerFrame::Response { response } = output.recv().await.unwrap() else {
        panic!("expected run response")
    };
    assert!(response.ok);
    assert!(response.payload.is_object());
    assert!(!state.inputs.lock().await.contains_key("exec-1"));

    for (frame, expected) in [
        (
            request(
                "bad-base64",
                "remote_execution.stdin",
                serde_json::json!({"executionId": "exec-1", "dataBase64": "%%%"}),
                None,
            ),
            "decode execution stdin",
        ),
        (
            request(
                "oversized-stdin",
                "remote_execution.stdin",
                serde_json::json!({
                    "executionId": "exec-1",
                    "dataBase64": base64::engine::general_purpose::STANDARD.encode(
                        vec![b'x'; REMOTE_EXECUTION_INPUT_CHUNK_BYTES + 1]
                    )
                }),
                None,
            ),
            "exceeds hard limit",
        ),
        (
            request(
                "unprepared",
                "remote_execution.stdin",
                serde_json::json!({"executionId": "missing", "dataBase64": ""}),
                None,
            ),
            "not prepared",
        ),
        (
            request(
                "run-no-job",
                "remote_execution.run",
                serde_json::json!({}),
                None,
            ),
            "requires job id",
        ),
        (
            request(
                "unknown",
                "remote_execution.unknown",
                serde_json::json!({}),
                None,
            ),
            "unsupported",
        ),
    ] {
        let error = dispatch_worker_frame(frame, context.clone(), state.clone(), "127.0.0.1", 0)
            .await
            .unwrap_err();
        assert!(error.contains(expected), "{error}");
    }

    state.inputs.lock().await.insert(
        "cancel-me".to_string(),
        PreparedInput {
            sender: None,
            receiver: None,
        },
    );
    dispatch_worker_frame(
        ParentFrame::Cancel {
            request_id: "cancel".to_string(),
            job_id: Some("cancel-me".to_string()),
        },
        context.clone(),
        state.clone(),
        "127.0.0.1",
        0,
    )
    .await
    .unwrap();
    assert!(!state.inputs.lock().await.contains_key("cancel-me"));

    dispatch_worker_frame(
        ParentFrame::ConfigApply {
            request_id: "config".to_string(),
            generation: 1,
            payload: serde_json::Value::Null,
        },
        context.clone(),
        state.clone(),
        "127.0.0.1",
        0,
    )
    .await
    .unwrap();
    let WorkerFrame::Response { response } = output.recv().await.unwrap() else {
        panic!("expected config response")
    };
    assert!(response.error.unwrap().contains("no mutable configuration"));

    for frame in [
        ParentFrame::Ping {
            request_id: "ping".to_string(),
        },
        ParentFrame::Shutdown {
            request_id: "shutdown".to_string(),
        },
    ] {
        dispatch_worker_frame(frame, context.clone(), state.clone(), "127.0.0.1", 0)
            .await
            .unwrap();
    }
    assert!(state.inputs.lock().await.is_empty());
    assert!(!cancel_registered_execution("missing", "request", "job")
        .await
        .unwrap());
    assert_eq!(
        stop_all_registered_executions(Duration::from_millis(1)).await,
        0
    );
}

#[cfg(unix)]
#[tokio::test]
async fn parent_forwards_chunked_stdin_cancels_registered_runs_and_cleans_up() {
    let _jobs_guard = bifrost_worker_runtime::worker_jobs_test_guard_async().await;
    bifrost_worker_runtime::clear_worker_jobs_for_tests();
    let _ = stop_all_registered_executions(Duration::from_secs(1)).await;
    let tail = r#"
run_id=''
while IFS= read -r line; do
  case "$line" in
    *'"type":"request"'*)
      request_id=$(printf '%s' "$line" | sed -n -e 's/.*"requestId":"\([^"]*\)".*/\1/p' -e 's/.*"request_id":"\([^"]*\)".*/\1/p')
      case "$line" in
        *'remote_execution.run'*) run_id="$request_id" ;;
        *) printf '{"type":"response","response":{"requestId":"%s","ok":true,"cancelled":false,"payload":{"accepted":true},"error":null}}\n' "$request_id" ;;
      esac
      ;;
    *'"type":"cancel"'*)
      printf '{"type":"response","response":{"requestId":"%s","ok":false,"cancelled":true,"payload":null,"error":"cancel acknowledged"}}\n' "$run_id"
      run_id=''
      ;;
    *'"type":"shutdown"'*)
      printf '{"type":"goodbye","worker_instance_id":"fake-instance","reason":"shutdown acknowledged"}\n'
      exit 0
      ;;
  esac
done
"#;
    let key = format!("remote_execution:test-{}", uuid::Uuid::new_v4());
    let mut spec =
        bifrost_worker_runtime::test_shell_worker_spec(&key, WorkerKind::RemoteExecution, tail);
    spec.request_timeout = Duration::from_secs(2);
    spec.heartbeat_timeout = Duration::from_secs(3);
    let worker = ManagedWorker::spawn(spec).await.unwrap();

    let (stdin_tx, stdin_rx) = mpsc::channel(1);
    stdin_tx
        .send(vec![b'x'; REMOTE_EXECUTION_INPUT_CHUNK_BYTES * 2 + 7])
        .await
        .unwrap();
    drop(stdin_tx);
    forward_stdin(
        worker.clone(),
        "execution-chunks".to_string(),
        Some(stdin_rx),
    )
    .await
    .unwrap();
    forward_stdin(worker.clone(), "execution-empty".to_string(), None)
        .await
        .unwrap();

    let temp = tempfile::tempdir().unwrap();
    let stderr_path = temp.path().join("worker.stderr.log");
    std::fs::write(&stderr_path, b"temporary worker log").unwrap();
    let shutdown_guard = WorkerShutdownGuard::new(worker.clone(), stderr_path.clone());
    let request_id = "registered-cancel-request".to_string();
    let request_worker = worker.clone();
    let pending = tokio::spawn(async move {
        request_worker
            .request_with_id(
                request_id,
                Some("registered-cancel-job".to_string()),
                "remote_execution.run",
                serde_json::Value::Null,
                None,
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while bifrost_worker_runtime::worker_job("registered-cancel-request")
            .is_none_or(|job| job.status != bifrost_worker_runtime::WorkerJobStatus::Running)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(cancel_registered_execution(
        &key,
        "registered-cancel-request",
        "registered-cancel-job"
    )
    .await
    .unwrap());
    assert_eq!(pending.await.unwrap().unwrap_err(), "cancel acknowledged");

    assert_eq!(
        stop_all_registered_executions(Duration::from_secs(1)).await,
        1
    );
    drop(shutdown_guard);
    tokio::time::timeout(Duration::from_secs(3), async {
        while stderr_path.exists() || worker.state() != WorkerLifecycleState::Stopped {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!ACTIVE_EXECUTION_WORKERS.contains_key(&key));
}

#[cfg(unix)]
#[tokio::test]
async fn parent_execute_remote_command_streams_output_and_reaps_the_worker() {
    let _jobs_guard = bifrost_worker_runtime::worker_jobs_test_guard_async().await;
    bifrost_worker_runtime::clear_worker_jobs_for_tests();
    let key = format!("remote_execution:execute-{}", uuid::Uuid::new_v4());
    let tail = r#"
while IFS= read -r line; do
  case "$line" in
    *'"type":"request"'*)
      request_id=$(printf '%s' "$line" | sed -n -e 's/.*"requestId":"\([^"]*\)".*/\1/p' -e 's/.*"request_id":"\([^"]*\)".*/\1/p')
      case "$line" in
        *'remote_execution.run'*)
          job_id=$(printf '%s' "$line" | sed -n -e 's/.*"jobId":"\([^"]*\)".*/\1/p' -e 's/.*"job_id":"\([^"]*\)".*/\1/p')
          printf '{"type":"event","event":{"requestId":"%s","jobId":"%s","event":"remote_execution.stdout","payload":{"dataBase64":"c3RyZWFtZWQ="}}}\n' "$request_id" "$job_id"
          ;;
      esac
      printf '{"type":"response","response":{"requestId":"%s","ok":true,"cancelled":false,"payload":{},"error":null}}\n' "$request_id"
      ;;
    *'"type":"shutdown"'*)
      printf '{"type":"goodbye","worker_instance_id":"fake-instance","reason":"shutdown acknowledged"}\n'
      exit 0
      ;;
  esac
done
"#;
    let mut spec =
        bifrost_worker_runtime::test_shell_worker_spec(&key, WorkerKind::RemoteExecution, tail);
    spec.request_timeout = Duration::from_secs(2);
    spec.heartbeat_timeout = Duration::from_secs(3);
    *TEST_REMOTE_EXECUTION_SPAWN_SPEC.lock() = Some(spec);

    let mut streamed = Vec::new();
    let response = execute_remote_command(
        &RemoteCommand {
            command: "query.status".to_string(),
            timeout_ms: Some(1_000),
            ..Default::default()
        },
        "127.0.0.1",
        0,
        None,
        &mut |chunk| {
            streamed.extend(chunk);
            std::future::ready(Ok(()))
        },
    )
    .await
    .unwrap();

    assert_eq!(response.exit_code, 0);
    assert_eq!(streamed, b"streamed");
    assert!(!ACTIVE_EXECUTION_WORKERS.contains_key(&key));
    assert_eq!(
        stop_all_registered_executions(Duration::from_secs(1)).await,
        1
    );
}

#[cfg(unix)]
#[tokio::test]
async fn parent_execute_remote_command_rejects_suspension_bad_results_and_stdin_failures() {
    let _jobs_guard = bifrost_worker_runtime::worker_jobs_test_guard_async().await;
    bifrost_worker_runtime::clear_worker_jobs_for_tests();
    let supervisor = global_worker_supervisor();

    supervisor
        .suspend_kind(WorkerKind::RemoteExecution, Duration::ZERO)
        .await;
    let error =
        execute_remote_command(&RemoteCommand::default(), "127.0.0.1", 0, None, &mut |_| {
            std::future::ready(Ok(()))
        })
        .await
        .unwrap_err();
    assert!(error.contains("suspended"), "{error}");
    supervisor.resume_kind(WorkerKind::RemoteExecution);

    let malformed_key = format!("remote_execution:malformed-{}", uuid::Uuid::new_v4());
    let malformed_tail = r#"
while IFS= read -r line; do
  case "$line" in
    *'"type":"request"'*)
      request_id=$(printf '%s' "$line" | sed -n -e 's/.*"requestId":"\([^"]*\)".*/\1/p' -e 's/.*"request_id":"\([^"]*\)".*/\1/p')
      case "$line" in
        *'remote_execution.run'*) payload='null' ;;
        *) payload='{"accepted":true}' ;;
      esac
      printf '{"type":"response","response":{"requestId":"%s","ok":true,"cancelled":false,"payload":%s,"error":null}}\n' "$request_id" "$payload"
      ;;
    *'"type":"shutdown"'*)
      printf '{"type":"goodbye","worker_instance_id":"fake-instance","reason":"shutdown acknowledged"}\n'
      exit 0
      ;;
  esac
done
"#;
    let mut malformed_spec = bifrost_worker_runtime::test_shell_worker_spec(
        &malformed_key,
        WorkerKind::RemoteExecution,
        malformed_tail,
    );
    malformed_spec.request_timeout = Duration::from_secs(2);
    malformed_spec.heartbeat_timeout = Duration::from_secs(3);
    *TEST_REMOTE_EXECUTION_SPAWN_SPEC.lock() = Some(malformed_spec);
    let error =
        execute_remote_command(&RemoteCommand::default(), "127.0.0.1", 0, None, &mut |_| {
            std::future::ready(Ok(()))
        })
        .await
        .unwrap_err();
    assert!(error.contains("parse remote execution response"), "{error}");

    let stdin_key = format!("remote_execution:stdin-error-{}", uuid::Uuid::new_v4());
    let stdin_tail = r#"
run_id=''
while IFS= read -r line; do
  case "$line" in
    *'"type":"request"'*)
      request_id=$(printf '%s' "$line" | sed -n -e 's/.*"requestId":"\([^"]*\)".*/\1/p' -e 's/.*"request_id":"\([^"]*\)".*/\1/p')
      case "$line" in
        *'remote_execution.run'*) run_id="$request_id" ;;
        *'remote_execution.stdin'*)
          printf '{"type":"response","response":{"requestId":"%s","ok":false,"cancelled":false,"payload":null,"error":"stdin rejected"}}\n' "$request_id"
          ;;
        *)
          printf '{"type":"response","response":{"requestId":"%s","ok":true,"cancelled":false,"payload":{"accepted":true},"error":null}}\n' "$request_id"
          ;;
      esac
      ;;
    *'"type":"cancel"'*)
      printf '{"type":"response","response":{"requestId":"%s","ok":false,"cancelled":true,"payload":null,"error":"cancel acknowledged"}}\n' "$run_id"
      ;;
    *'"type":"shutdown"'*)
      printf '{"type":"goodbye","worker_instance_id":"fake-instance","reason":"shutdown acknowledged"}\n'
      exit 0
      ;;
  esac
done
"#;
    let mut stdin_spec = bifrost_worker_runtime::test_shell_worker_spec(
        &stdin_key,
        WorkerKind::RemoteExecution,
        stdin_tail,
    );
    stdin_spec.request_timeout = Duration::from_secs(2);
    stdin_spec.heartbeat_timeout = Duration::from_secs(3);
    stdin_spec.max_concurrency = 8;
    *TEST_REMOTE_EXECUTION_SPAWN_SPEC.lock() = Some(stdin_spec);
    let (stdin_tx, stdin_rx) = mpsc::channel(1);
    stdin_tx.send(b"stdin".to_vec()).await.unwrap();
    drop(stdin_tx);
    let error = execute_remote_command(
        &RemoteCommand::default(),
        "127.0.0.1",
        0,
        Some(stdin_rx),
        &mut |_| std::future::ready(Ok(())),
    )
    .await
    .unwrap_err();
    assert!(error.contains("stdin rejected"), "{error}");

    tokio::time::timeout(Duration::from_secs(3), async {
        while ACTIVE_EXECUTION_WORKERS.contains_key(&malformed_key)
            || ACTIVE_EXECUTION_WORKERS.contains_key(&stdin_key)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let _ = stop_all_registered_executions(Duration::from_secs(1)).await;
}

#[cfg(unix)]
#[tokio::test]
async fn warm_worker_pool_reuses_worker_and_reaps_after_idle_ttl() {
    let _jobs_guard = bifrost_worker_runtime::worker_jobs_test_guard_async().await;
    bifrost_worker_runtime::clear_worker_jobs_for_tests();
    let _ = stop_all_registered_executions(Duration::from_secs(1)).await;

    let temp = tempfile::tempdir().unwrap();
    let spawn_count_file = temp.path().join("spawn-count.txt");
    let stderr_path = temp.path().join("warm-worker.stderr.log");
    let key = format!("remote_execution:warm-{}", uuid::Uuid::new_v4());
    let tail = format!(
        r#"
printf '1\n' >> '{}'
while IFS= read -r line; do
  case "$line" in
    *'"type":"request"'*)
      request_id=$(printf '%s' "$line" | sed -n -e 's/.*"requestId":"\([^"]*\)".*/\1/p' -e 's/.*"request_id":"\([^"]*\)".*/\1/p')
      case "$line" in
        *'remote_execution.run'*)
          job_id=$(printf '%s' "$line" | sed -n -e 's/.*"jobId":"\([^"]*\)".*/\1/p' -e 's/.*"job_id":"\([^"]*\)".*/\1/p')
          printf '{{"type":"event","event":{{"requestId":"%s","jobId":"%s","event":"remote_execution.stdout","payload":{{"dataBase64":"b2s="}}}}}}\n' "$request_id" "$job_id"
          ;;
      esac
      printf '{{"type":"response","response":{{"requestId":"%s","ok":true,"cancelled":false,"payload":{{}},"error":null}}}}\n' "$request_id"
      ;;
    *'"type":"shutdown"'*)
      printf '{{"type":"goodbye","worker_instance_id":"fake-instance","reason":"shutdown acknowledged"}}\n'
      exit 0
      ;;
  esac
done
"#,
        spawn_count_file.display()
    );
    let mut spec =
        bifrost_worker_runtime::test_shell_worker_spec(&key, WorkerKind::RemoteExecution, &tail);
    spec.request_timeout = Duration::from_secs(2);
    spec.heartbeat_timeout = Duration::from_secs(5);
    spec.stderr_path = Some(stderr_path.clone());
    *TEST_WARM_WORKER_IDLE_TTL.lock() = Some(Duration::from_millis(120));
    *TEST_REMOTE_EXECUTION_SPAWN_SPEC.lock() = Some(spec);

    // First call cold-spawns and parks the worker.
    let mut out1 = Vec::new();
    let resp1 = execute_remote_command(
        &RemoteCommand {
            command: "query.status".to_string(),
            timeout_ms: Some(1_000),
            ..Default::default()
        },
        "127.0.0.1",
        0,
        None,
        &mut |chunk| {
            out1.extend(chunk);
            std::future::ready(Ok(()))
        },
    )
    .await
    .unwrap();
    assert_eq!(resp1.exit_code, 0);
    assert_eq!(out1, b"ok");
    assert!(WARM_EXECUTION_WORKER.lock().is_some());

    // Second call immediately reuses the parked worker without spawning a new process.
    let mut out2 = Vec::new();
    let resp2 = execute_remote_command(
        &RemoteCommand {
            command: "query.status".to_string(),
            timeout_ms: Some(1_000),
            ..Default::default()
        },
        "127.0.0.1",
        0,
        None,
        &mut |chunk| {
            out2.extend(chunk);
            std::future::ready(Ok(()))
        },
    )
    .await
    .unwrap();
    assert_eq!(resp2.exit_code, 0);
    assert_eq!(out2, b"ok");
    let spawns = std::fs::read_to_string(&spawn_count_file)
        .unwrap()
        .lines()
        .count();
    assert_eq!(spawns, 1, "warm worker should be reused without respawning");

    // After idle TTL elapses, reaper stops the worker and cleans up stderr_path.
    tokio::time::timeout(Duration::from_secs(3), async {
        while WARM_EXECUTION_WORKER.lock().is_some() || stderr_path.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();

    // Also verify stop_all_registered_executions drains a parked warm worker immediately.
    *TEST_WARM_WORKER_IDLE_TTL.lock() = Some(Duration::from_secs(60));
    let key2 = format!("remote_execution:warm-drain-{}", uuid::Uuid::new_v4());
    let mut spec2 =
        bifrost_worker_runtime::test_shell_worker_spec(&key2, WorkerKind::RemoteExecution, &tail);
    spec2.request_timeout = Duration::from_secs(2);
    spec2.heartbeat_timeout = Duration::from_secs(5);
    *TEST_REMOTE_EXECUTION_SPAWN_SPEC.lock() = Some(spec2);
    let _ = execute_remote_command(
        &RemoteCommand {
            command: "query.status".to_string(),
            timeout_ms: Some(1_000),
            ..Default::default()
        },
        "127.0.0.1",
        0,
        None,
        &mut |_| std::future::ready(Ok(())),
    )
    .await
    .unwrap();
    assert!(WARM_EXECUTION_WORKER.lock().is_some());
    let stopped = stop_all_registered_executions(Duration::from_secs(1)).await;
    assert_eq!(stopped, 1);
    assert!(WARM_EXECUTION_WORKER.lock().is_none());

    // Edge case 1: warm worker parked when kind becomes suspended -> acquire drains warm worker and returns error.
    let key_susp = format!("remote_execution:warm-susp-{}", uuid::Uuid::new_v4());
    let mut spec_susp = bifrost_worker_runtime::test_shell_worker_spec(
        &key_susp,
        WorkerKind::RemoteExecution,
        &tail,
    );
    spec_susp.request_timeout = Duration::from_secs(2);
    spec_susp.heartbeat_timeout = Duration::from_secs(5);
    *TEST_REMOTE_EXECUTION_SPAWN_SPEC.lock() = Some(spec_susp);
    let _ = execute_remote_command(
        &RemoteCommand {
            command: "query.status".to_string(),
            timeout_ms: Some(1_000),
            ..Default::default()
        },
        "127.0.0.1",
        0,
        None,
        &mut |_| std::future::ready(Ok(())),
    )
    .await
    .unwrap();
    assert!(WARM_EXECUTION_WORKER.lock().is_some());
    let supervisor = global_worker_supervisor();
    supervisor
        .suspend_kind(WorkerKind::RemoteExecution, Duration::ZERO)
        .await;
    let susp_err =
        execute_remote_command(&RemoteCommand::default(), "127.0.0.1", 0, None, &mut |_| {
            std::future::ready(Ok(()))
        })
        .await
        .unwrap_err();
    assert!(susp_err.contains("suspended"));
    assert!(WARM_EXECUTION_WORKER.lock().is_none());
    supervisor.resume_kind(WorkerKind::RemoteExecution);

    // Edge case 2: unhealthy warm worker is discarded and replaced; occupied warm slot shuts down extra worker.
    let key_unhealthy = format!("remote_execution:warm-unhealthy-{}", uuid::Uuid::new_v4());
    let mut spec_unhealthy = bifrost_worker_runtime::test_shell_worker_spec(
        &key_unhealthy,
        WorkerKind::RemoteExecution,
        &tail,
    );
    spec_unhealthy.request_timeout = Duration::from_secs(2);
    spec_unhealthy.heartbeat_timeout = Duration::from_secs(5);
    let dead_worker = ManagedWorker::spawn(spec_unhealthy).await.unwrap();
    dead_worker.shutdown(Duration::from_secs(1)).await.unwrap();
    let dummy_stderr = temp.path().join("dead-warm.stderr.log");
    std::fs::write(&dummy_stderr, b"dead").unwrap();
    *WARM_EXECUTION_WORKER.lock() = Some(WarmExecutionWorker {
        worker: dead_worker,
        stderr_path: dummy_stderr.clone(),
        idle_reaper: tokio::spawn(async {}),
    });
    let key_fresh = format!("remote_execution:warm-fresh-{}", uuid::Uuid::new_v4());
    let mut spec_fresh = bifrost_worker_runtime::test_shell_worker_spec(
        &key_fresh,
        WorkerKind::RemoteExecution,
        &tail,
    );
    spec_fresh.request_timeout = Duration::from_secs(2);
    spec_fresh.heartbeat_timeout = Duration::from_secs(5);
    *TEST_REMOTE_EXECUTION_SPAWN_SPEC.lock() = Some(spec_fresh);
    let _ = execute_remote_command(
        &RemoteCommand {
            command: "query.status".to_string(),
            timeout_ms: Some(1_000),
            ..Default::default()
        },
        "127.0.0.1",
        0,
        None,
        &mut |_| std::future::ready(Ok(())),
    )
    .await
    .unwrap();
    assert!(WARM_EXECUTION_WORKER.lock().is_some());

    // Release an extra healthy worker while slot is already occupied -> extra worker shuts down cleanly.
    let key_extra = format!("remote_execution:warm-extra-{}", uuid::Uuid::new_v4());
    let mut spec_extra = bifrost_worker_runtime::test_shell_worker_spec(
        &key_extra,
        WorkerKind::RemoteExecution,
        &tail,
    );
    spec_extra.request_timeout = Duration::from_secs(2);
    spec_extra.heartbeat_timeout = Duration::from_secs(5);
    let extra_stderr = temp.path().join("extra.stderr.log");
    std::fs::write(&extra_stderr, b"extra").unwrap();
    let extra_worker = ManagedWorker::spawn(spec_extra).await.unwrap();
    let extra_guard = WorkerShutdownGuard::new(extra_worker.clone(), extra_stderr.clone());
    release_execution_worker(extra_worker.clone(), extra_stderr.clone(), extra_guard).await;
    assert_eq!(extra_worker.state(), WorkerLifecycleState::Stopped);
    assert!(!extra_stderr.exists());

    let _ = stop_all_registered_executions(Duration::from_secs(1)).await;
    *TEST_WARM_WORKER_IDLE_TTL.lock() = None;
}

#[cfg(unix)]
#[tokio::test]
async fn blocked_cold_start_does_not_block_another_start_or_survive_drain() {
    let _guard = bifrost_worker_runtime::worker_jobs_test_guard_async().await;
    stop_all_registered_executions(Duration::from_secs(1)).await;
    let dir = tempfile::tempdir().unwrap();
    let started = dir.path().join("started");
    let release = dir.path().join("release");
    let make_spec = |name| {
        bifrost_worker_runtime::test_shell_worker_spec(
            name,
            WorkerKind::RemoteExecution,
            "read -r line",
        )
    };
    let mut slow = make_spec("remote_execution:slow");
    slow.startup_timeout = Duration::from_secs(10);
    slow.args[1] = format!(
        "touch '{}'; while [ ! -f '{}' ]; do sleep 0.01; done; {}",
        started.display(),
        release.display(),
        slow.args[1]
    );
    *TEST_REMOTE_EXECUTION_SPAWN_SPEC.lock() = Some(slow);
    let first = tokio::spawn(acquire_execution_worker("slow", "127.0.0.1", 0, None));
    tokio::time::timeout(Duration::from_secs(3), async {
        while !started.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    *TEST_REMOTE_EXECUTION_SPAWN_SPEC.lock() = Some(make_spec("remote_execution:fast"));
    let (fast, stderr, guard) = tokio::time::timeout(
        Duration::from_secs(3),
        acquire_execution_worker("fast", "127.0.0.1", 0, None),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        stop_all_registered_executions(Duration::from_secs(1)).await,
        1
    );
    std::fs::write(release, b"ready").unwrap();
    assert!(matches!(first.await.unwrap(), Err(e) if e.contains("stopped during worker startup")));
    release_execution_worker(fast, stderr, guard).await;
    assert!(WARM_EXECUTION_WORKER.lock().is_none());
    assert!(ACTIVE_EXECUTION_WORKERS.is_empty());
}

#[test]
fn remote_shell_keeps_delegation_but_never_transport_credentials() {
    for kind in [
        Some("remote_execution"),
        Some("remote_invoke"),
        Some("im_gateway"),
        None,
    ] {
        let removed = private_env_for_kind(kind).collect::<Vec<_>>();
        assert_eq!(
            removed.contains(&"BIFROST_WORKER_KIND"),
            matches!(kind, Some("remote_execution" | "remote_invoke"))
        );
        for key in [
            "BIFROST_WORKER_STARTUP_TOKEN",
            "BIFROST_REMOTE_EXECUTION_BROKER_TOKEN",
            "BIFROST_REMOTE_SESSION_TOKEN",
            "BIFROST_REMOTE_WORKER_HTTP_TOKEN",
        ] {
            assert!(removed.contains(&key));
        }
        for key in [
            "BIFROST_DELEGATED",
            "BIFROST_EXTERNAL_CLI_WORKER",
            "BIFROST_PARENT_SESSION",
            "BIFROST_MANAGER_SESSION",
            "BIFROST_MAILBOX_CAPABILITY",
        ] {
            assert!(!removed.contains(&key));
        }
    }
}
