use std::net::SocketAddr;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};

use crate::handlers::im_gateway::handle_im_gateway;
use crate::im_gateway::external_cli::{
    ExternalCliAdapterConfig, ExternalCliAgentSettings, ExternalCliDeliveryMode,
    ExternalCliGatewayConfig,
};
use crate::im_gateway::types::{
    ImEvent, ImEventMessage, ImEventSource, ImProviderAgentConfig, ImProviderAgentMode,
    ImProviderConfig, ImProviderType,
};

use super::super::*;
use super::*;

pub(crate) fn env_lock() -> &'static tokio::sync::Mutex<()> {
    super::super::tests::IM_GATEWAY_TEST_ENV_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

pub(crate) async fn spawn_im_gateway_server(
    service: SharedImGatewayService,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test im_gateway server");
    let addr = listener.local_addr().expect("local addr");
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let svc = Arc::clone(&service);
            tokio::spawn(async move {
                let handler = service_fn(move |req: Request<Incoming>| {
                    let svc = Arc::clone(&svc);
                    async move {
                        let raw_path = req.uri().path().to_string();
                        let path = raw_path
                            .strip_prefix("/_bifrost")
                            .unwrap_or(&raw_path)
                            .to_string();
                        let resp = handle_im_gateway(req, Some(svc), &path).await;
                        Ok::<_, std::convert::Infallible>(resp)
                    }
                });
                let _ = http1::Builder::new()
                    .keep_alive(false)
                    .serve_connection(TokioIo::new(stream), handler)
                    .await;
            });
        }
    });
    (addr, task)
}

pub(super) async fn spawn_fake_feishu_server() -> (
    String,
    Arc<parking_lot::Mutex<Vec<(String, Value)>>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake feishu");
    let addr = listener.local_addr().expect("fake feishu addr");
    let captured = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let captured_srv = Arc::clone(&captured);
    let seq = Arc::new(std::sync::atomic::AtomicUsize::new(1));
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let captured = Arc::clone(&captured_srv);
            let seq = Arc::clone(&seq);
            tokio::spawn(async move {
                let handler = service_fn(move |req: Request<Incoming>| {
                    let captured = Arc::clone(&captured);
                    let seq = Arc::clone(&seq);
                    async move {
                        let path = req.uri().path().to_string();
                        let bytes = req
                            .into_body()
                            .collect()
                            .await
                            .map(|c| c.to_bytes())
                            .unwrap_or_default();
                        let payload: Value =
                            serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
                        let reject_mail = path.ends_with("/im/v1/messages")
                            && payload["receive_id"] == "ou_mailbox_reject";
                        captured.lock().push((path.clone(), payload));

                        let body = if reject_mail {
                            json!({"code":230001,"msg":"synthetic mailbox rejection"})
                        } else if path.ends_with("/auth/v3/tenant_access_token/internal") {
                            json!({"code": 0, "tenant_access_token": "tok_test", "expire": 7200})
                        } else if path.ends_with("/im/v1/files") {
                            json!({"code":0,"data":{"file_key":"fake-upload"}})
                        } else if path.ends_with("/messages/om_rejected/reply") {
                            json!({"code":230001,"msg":"synthetic thread error"})
                        } else if path.ends_with("/bot/v3/info") {
                            json!({"code": 0, "bot": {"open_id": "ou_bot_self", "app_name": "BifrostBot"}})
                        } else if path.ends_with("/cardkit/v1/cards") {
                            let id = seq.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            json!({"code": 0, "data": {"card_id": format!("card_feishu_{id}")}})
                        } else {
                            let id = seq.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            json!({"code": 0, "data": {"message_id": format!("om_feishu_{id}")}})
                        };
                        Ok::<_, std::convert::Infallible>(
                            Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(body.to_string())))
                                .unwrap(),
                        )
                    }
                });
                let _ = http1::Builder::new()
                    .keep_alive(false)
                    .serve_connection(TokioIo::new(stream), handler)
                    .await;
            });
        }
    });
    (format!("http://{addr}/open-apis"), captured, task)
}

async fn http_json(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()
        .expect("build test reqwest client");
    let url = format!("http://{addr}{path}");
    let builder = match method {
        "GET" => client.get(&url),
        "POST" => client.post(&url).json(&body.unwrap_or_else(|| json!({}))),
        "PATCH" => client.patch(&url).json(&body.unwrap_or_else(|| json!({}))),
        "DELETE" => client.delete(&url),
        _ => unreachable!(),
    };
    let resp = builder.send().await.expect("http_json send");
    let status = resp.status().as_u16();
    let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
    (status, val)
}

fn test_python_executable() -> &'static str {
    if cfg!(windows) {
        "python"
    } else {
        "python3"
    }
}

fn write_fake_remote_script(
    dir: &std::path::Path,
    stem: &str,
    unix_body: &str,
    win_body: &str,
) -> PathBuf {
    if cfg!(windows) {
        let path = dir.join(format!("{stem}.cmd"));
        std::fs::write(&path, win_body).unwrap();
        path
    } else {
        let path = dir.join(format!("{stem}.sh"));
        std::fs::write(&path, unix_body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }
}

pub(crate) fn configure_mock_runner(service: &ImGatewayService, script: &str) {
    let mut cfg = ExternalCliGatewayConfig {
        version: 1,
        default_runner_id: "mock-mgr".to_string(),
        runners: std::collections::BTreeMap::new(),
        channels: std::collections::BTreeMap::new(),
    };
    cfg.runners.insert(
        "mock-mgr".to_string(),
        ExternalCliAgentSettings {
            enabled: true,
            adapter: "mock".to_string(),
            instructions: None,
            adapter_config: ExternalCliAdapterConfig {
                executable: Some(test_python_executable().to_string()),
                args: vec!["-c".to_string(), script.to_string()],
                ..Default::default()
            },
            inject_bifrost_tools: false,
            skill_paths: Vec::new(),
            delivery_mode: ExternalCliDeliveryMode::FinalReply,
        },
    );
    service
        .external_cli_config_store
        .save(cfg)
        .expect("save mock runner config");
    let mut agent_cfg = service.agent_config_store.load();
    agent_cfg.enabled = true;
    agent_cfg.runner = Some(bifrost_agent::AgentRunnerMode::Custom(
        "mock-mgr".to_string(),
    ));
    service
        .agent_config_store
        .save(&agent_cfg)
        .expect("enable agent config");
}

pub(crate) fn add_feishu_provider(
    service: &ImGatewayService,
    id: &str,
    feishu_base_url: &str,
    mode: Option<ImProviderAgentMode>,
    max_concurrency: Option<usize>,
) -> ImProviderConfig {
    let provider = ImProviderConfig {
        id: id.to_string(),
        provider_type: ImProviderType::Feishu,
        display_name: format!("Bot {id}"),
        enabled: true,
        base_url: Some(feishu_base_url.to_string()),
        app_id: Some(format!("cli_{id}")),
        secret_ref: Some("secret_test".to_string()),
        owner_open_id: Some("ou_owner".to_string()),
        owner_auth_enabled: true,
        non_owner_dm_policy: Default::default(),
        event_connection_enabled: false,
        event_types: vec!["message.receive".to_string()],
        agent_config: Some(ImProviderAgentConfig {
            mode,
            manager_max_concurrency: max_concurrency,
            ..Default::default()
        }),
        group_thread_auto_follow: None,
        created_at: 1,
        updated_at: 1,
    };
    service
        .provider_store
        .add(provider.clone())
        .expect("add test provider");
    provider
}

fn init_temp_git_repo() -> tempfile::TempDir {
    let repo = tempfile::tempdir().expect("temp git repo");
    for args in [
        vec!["init"],
        vec!["config", "user.email", "test@example.com"],
        vec!["config", "user.name", "Test User"],
    ] {
        let status = Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(&args)
            .status()
            .expect("git init");
        assert!(status.success());
    }
    std::fs::write(repo.path().join("README.md"), "# test\n").unwrap();
    assert!(Command::new("git")
        .arg("-C")
        .arg(repo.path())
        .args(["add", "README.md"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(repo.path())
        .args(["commit", "-m", "init"])
        .status()
        .unwrap()
        .success());
    repo
}

#[tokio::test]
async fn manager_http_api_covers_workspaces_devices_spawn_progress_card_ask_answer_adopt_and_archive(
) {
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().expect("temp data dir");
    let repo = init_temp_git_repo();
    std::env::set_var("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
    std::env::set_var("BIFROST_MANAGER_CALLBACK_DEBOUNCE_MS", "50");

    let (feishu_url, captured_feishu, _feishu_task) = spawn_fake_feishu_server().await;
    let service = Arc::new(ImGatewayService::new(temp.path()));
    add_feishu_provider(&service, "feishu-alpha", &feishu_url, None, Some(2));
    add_feishu_provider(
        &service,
        "feishu-beta",
        &feishu_url,
        Some(ImProviderAgentMode::Direct),
        Some(2),
    );
    configure_mock_runner(
        &service,
        r#"import json, sys
prompt = sys.stdin.buffer.read().decode("utf-8", errors="replace")
print(json.dumps({"type": "tool_started", "title": "exec", "content": "cargo test"}))
print(json.dumps({"type": "assistant_final", "content": "WORKER_DONE: ok"}))
"#,
    );

    let (addr, _server_task) = spawn_im_gateway_server(Arc::clone(&service)).await;

    // 1. Workspaces list & isolated single workspace inspection
    let (status, ws_list) =
        http_json(addr, "GET", "/api/im-gateway/manager/workspaces", None).await;
    assert_eq!(status, 200);
    assert_eq!(ws_list["workspaces"].as_array().unwrap().len(), 2);

    let (status, ws_alpha) = http_json(
        addr,
        "GET",
        "/api/im-gateway/manager/workspaces/feishu-alpha",
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(ws_alpha["workspace"]["mode"], "manager");
    assert!(ws_alpha["agentsMd"]
        .as_str()
        .unwrap()
        .contains("Bifrost Agent Manager"));

    let (status, _) = http_json(
        addr,
        "GET",
        "/api/im-gateway/manager/workspaces/nonexistent",
        None,
    )
    .await;
    assert_eq!(status, 404);

    // 2. Devices endpoint returns local device
    let (status, devices_resp) =
        http_json(addr, "GET", "/api/im-gateway/manager/devices", None).await;
    assert_eq!(status, 200);
    assert!(devices_resp["devices"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["isLocal"] == true));

    // 3. Spawn worker with git worktree + Feishu progress card!
    let (status, spawn_resp) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/spawn",
        Some(json!({
            "prompt": "Fix proxy test",
            "name": "Proxy Fix",
            "providerId": "feishu-alpha",
            "parentSessionKey": "feishu-alpha:ou_owner",
            "runnerId": "mock-mgr",
            "workDir": repo.path().display().to_string(),
            "worktree": true,
            "branch": "feat/proxy-fix",
            "receiveIdType": "chat_id",
            "receiveId": "oc_mgr_chat"
        })),
    )
    .await;
    assert_eq!(status, 202, "spawn response: {spawn_resp}");
    let task_id = spawn_resp["task"]["taskId"].as_str().unwrap().to_string();
    let card_msg_id = spawn_resp["task"]["progressCardMessageId"]
        .as_str()
        .expect("feishu progress card message id")
        .to_string();
    assert_eq!(spawn_resp["task"]["worktreeBranch"], "feat/proxy-fix");
    let wt_path = PathBuf::from(spawn_resp["task"]["worktreePath"].as_str().unwrap());
    assert!(wt_path.is_dir());

    // Anchor must be persisted for priority worker context!
    let (_, anchored_task) = service
        .manager_store
        .resolve_worker_anchor("feishu-alpha", &[&card_msg_id])
        .unwrap()
        .expect("worker card anchor");
    assert_eq!(anchored_task.task_id, task_id);

    // 4. Recursion guard rejects worker spawning sub-worker
    let worker_sk = spawn_resp["task"]["workerSessionKey"]
        .as_str()
        .unwrap()
        .to_string();
    let (rec_status, rec_body) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/spawn",
        Some(json!({
            "prompt": "Recursive child",
            "providerId": "feishu-alpha",
            "parentSessionKey": worker_sk,
            "workDir": repo.path().display().to_string()
        })),
    )
    .await;
    assert_eq!(rec_status, 400);
    assert!(rec_body["error"]
        .as_str()
        .unwrap()
        .contains("recursively spawn"));

    // Wait for worker completion
    let mut final_task = Value::Null;
    for _ in 0..80 {
        let (_, detail) = http_json(
            addr,
            "GET",
            &format!("/api/im-gateway/manager/tasks/{task_id}"),
            None,
        )
        .await;
        if detail["task"]["status"] == "completed" {
            final_task = detail["task"].clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(final_task["status"], "completed");
    assert!(final_task["summary"]
        .as_str()
        .unwrap_or("")
        .contains("WORKER_DONE"));

    // 5. Logs & list endpoints
    let (status, logs_resp) = http_json(
        addr,
        "GET",
        &format!("/api/im-gateway/manager/tasks/{task_id}/logs?limit=20"),
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert!(!logs_resp["events"].as_array().unwrap().is_empty());

    let (status, list_resp) = http_json(
        addr,
        "GET",
        "/api/im-gateway/manager/tasks?provider_id=feishu-alpha&status=completed",
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(list_resp["tasks"].as_array().unwrap().len(), 1);

    let (bad_status, _) = http_json(
        addr,
        "GET",
        "/api/im-gateway/manager/tasks?status=bogus",
        None,
    )
    .await;
    assert_eq!(bad_status, 400);

    // 6. Ask & Answer decision loop (Phase 2 Choice Card)
    let (ask_status, ask_resp) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{task_id}/ask"),
        Some(json!({
            "question": "Deploy to staging?",
            "options": ["Yes, deploy", "Skip"]
        })),
    )
    .await;
    assert_eq!(ask_status, 200);
    assert_eq!(ask_resp["task"]["status"], "needs_input");
    assert!(ask_resp["choiceCardMessageId"].as_str().is_some());

    let (ans_status, ans_resp) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{task_id}/answer"),
        Some(json!({ "optionIndex": 0 })),
    )
    .await;
    assert_eq!(ans_status, 200);
    assert_eq!(ans_resp["choice"], "Yes, deploy");

    // Wait for follow-up turn triggered by answer to complete
    for _ in 0..80 {
        let (_, detail) = http_json(
            addr,
            "GET",
            &format!("/api/im-gateway/manager/tasks/{task_id}"),
            None,
        )
        .await;
        if detail["task"]["status"] == "completed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // 7. Send follow-up turn to idle worker
    let (send_status, send_resp) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{task_id}/send"),
        Some(json!({ "message": "Verify docs too" })),
    )
    .await;
    assert_eq!(send_status, 202);
    assert_eq!(send_resp["delivery"], "started");
    for _ in 0..80 {
        let (_, detail) = http_json(
            addr,
            "GET",
            &format!("/api/im-gateway/manager/tasks/{task_id}"),
            None,
        )
        .await;
        if detail["task"]["status"] == "completed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // 8. Archive & cleanup managed git worktree!
    let (arch_status, arch_resp) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{task_id}/archive"),
        Some(json!({ "cleanupWorktree": true })),
    )
    .await;
    assert_eq!(arch_status, 200);
    assert_eq!(arch_resp["worktreeRemoved"], true);
    assert_eq!(arch_resp["task"]["status"], "archived");
    assert!(!wt_path.exists());

    // 9. Adopt local CLI session (Phase 2)
    let (adopt_status, adopt_resp) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/adopt",
        Some(json!({
            "externalSessionId": "ext-session-999",
            "adapter": "codex",
            "name": "Existing terminal session",
            "providerId": "feishu-alpha",
            "workDir": repo.path().display().to_string()
        })),
    )
    .await;
    assert_eq!(adopt_status, 201);
    assert_eq!(adopt_resp["task"]["role"], "adopted");
    assert_eq!(
        adopt_resp["task"]["adoptedExternalSessionId"],
        "ext-session-999"
    );

    // Local sessions discovery endpoint responds 200
    let (ls_status, _) = http_json(
        addr,
        "GET",
        "/api/im-gateway/manager/local-sessions?limit=5",
        None,
    )
    .await;
    assert_eq!(ls_status, 200);

    // Stop endpoint on adopted task marks stopped
    let adopted_id = adopt_resp["task"]["taskId"].as_str().unwrap();
    let (stop_status, stop_resp) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{adopted_id}/stop"),
        Some(json!({})),
    )
    .await;
    assert_eq!(stop_status, 200);
    assert_eq!(stop_resp["task"]["status"], "stopped");

    // Feishu received progress card + choice card + callback notifications!
    assert!(!captured_feishu.lock().is_empty());
}

#[tokio::test]
async fn manager_spawn_enforces_concurrency_limit_and_dispatches_remote_device() {
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().expect("temp data dir");
    std::env::set_var("BIFROST_MANAGER_CALLBACK_DEBOUNCE_MS", "50");

    // Seed a paired remote device in temp data_dir
    let conn_payload = json!({
        "version": 2,
        "connections": [{
            "client_instance_id": "client-remote-sg",
            "device_name": "sg-node",
            "platform": "linux",
            "relay_url": "https://relay.example.com",
            "grant_id": "g1",
            "grant_mode": "permanent",
            "caller_fingerprint": "fp",
            "connected_at": 1700000000,
            "grant_session_expires_at": "2099-01-01T00:00:00Z"
        }]
    });
    std::fs::write(
        temp.path().join("remote-connections.json"),
        conn_payload.to_string(),
    )
    .unwrap();

    // Fake remote dispatch binary that echoes args and succeeds
    let fake_bin = write_fake_remote_script(
        temp.path(),
        "fake-bifrost-remote",
        "#!/bin/sh\necho \"REMOTE_EXEC_OK: $*\"\nexit 0\n",
        "@echo off\r\necho REMOTE_EXEC_OK: %*\r\nexit /b 0\r\n",
    );
    std::env::set_var("BIFROST_MANAGER_REMOTE_BIN", &fake_bin);

    let service = Arc::new(ImGatewayService::new(temp.path()));
    add_feishu_provider(
        &service,
        "feishu-conc",
        "http://127.0.0.1:9/open-apis",
        None,
        Some(1),
    );
    configure_mock_runner(
        &service,
        "import json, sys, time; sys.stdin.buffer.read().decode('utf-8', errors='replace'); time.sleep(0.05); print(json.dumps({'type':'assistant_final','content':'ok'}))",
    );

    // Pre-insert 1 running task to test concurrency limit = 1
    let now = now_ms();
    service
        .manager_store
        .create_task(&ManagerTask {
            task_id: "wt_busy".to_string(),
            provider_id: "feishu-conc".to_string(),
            parent_session_key: "feishu-conc:ou_owner".to_string(),
            worker_session_key: "mgr-worker:feishu-conc:wt_busy".to_string(),
            name: "Busy task".to_string(),
            role: ManagerTaskRole::Worker,
            depth: 1,
            runner_id: "mock-mgr".to_string(),
            adapter: "mock".to_string(),
            model: None,
            reasoning_effort: None,
            prompt: "busy".to_string(),
            work_dir: temp.path().display().to_string(),
            source_repo_dir: None,
            worktree_path: None,
            worktree_branch: None,
            device_selector: None,
            device_name: None,
            remote_call_id: None,
            status: ManagerTaskStatus::Running,
            im_receive_id_type: None,
            im_receive_id: None,
            im_reply_to_message_id: None,
            im_reply_in_thread: false,
            im_thread_id: None,
            progress_card_message_id: None,
            show_progress_card: false,
            notify_parent: false,
            pending_question: None,
            latest_run_id: None,
            summary: None,
            error: None,
            last_event_summary: None,
            adopted_external_session_id: None,
            created_at: now,
            updated_at: now,
            started_at: Some(now),
            finished_at: None,
        })
        .unwrap();

    let (addr, _server_task) = spawn_im_gateway_server(Arc::clone(&service)).await;

    // Hits 429 concurrency limit
    let (status, body) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/spawn",
        Some(json!({
            "prompt": "second task",
            "providerId": "feishu-conc",
            "workDir": temp.path().display().to_string(),
            "silent": true
        })),
    )
    .await;
    assert_eq!(status, 429);
    assert!(body["error"]
        .as_str()
        .unwrap()
        .contains("max concurrent worker limit"));

    // Stop busy task to free slot
    let (stop_st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/wt_busy/stop",
        Some(json!({})),
    )
    .await;
    assert_eq!(stop_st, 200);

    // Reject --worktree combined with --device
    let (bad_st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/spawn",
        Some(json!({
            "prompt": "remote wt",
            "providerId": "feishu-conc",
            "device": "sg-node",
            "worktree": true,
            "silent": true
        })),
    )
    .await;
    assert_eq!(bad_st, 400);

    // Dispatch remote worker task!
    let (rem_st, rem_body) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/spawn",
        Some(json!({
            "prompt": "inspect remote disk",
            "name": "SG Disk Check",
            "providerId": "feishu-conc",
            "device": "sg-node",
            "workDir": "/srv/app",
            "silent": true,
            "notifyParent": false
        })),
    )
    .await;
    assert_eq!(rem_st, 202, "remote spawn resp: {rem_body}");
    let remote_task_id = rem_body["task"]["taskId"].as_str().unwrap().to_string();
    assert_eq!(rem_body["task"]["deviceName"], "sg-node");

    let mut finished = Value::Null;
    for _ in 0..80 {
        let (_, detail) = http_json(
            addr,
            "GET",
            &format!("/api/im-gateway/manager/tasks/{remote_task_id}"),
            None,
        )
        .await;
        if detail["task"]["status"] == "completed" {
            finished = detail["task"].clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(finished["status"], "completed");
    assert!(finished["summary"]
        .as_str()
        .unwrap_or("")
        .contains("REMOTE_EXEC_OK:"));

    std::env::remove_var("BIFROST_MANAGER_REMOTE_BIN");
}

#[tokio::test]
async fn event_loop_injects_priority_worker_context_on_worker_card_thread_reply_and_handles_mode_switch(
) {
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().expect("temp data dir");
    std::env::set_var("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
    let (feishu_url, _captured, _feishu_task) = spawn_fake_feishu_server().await;
    let prompt_log = temp.path().join("prompts.jsonl");
    let service = Arc::new(ImGatewayService::new(temp.path()));
    let provider = add_feishu_provider(&service, "feishu-prio", &feishu_url, None, None);

    configure_mock_runner(
        &service,
        &format!(
            r#"import json, os, sys
prompt = sys.stdin.buffer.read().decode("utf-8", errors="replace")
with open({:?}, "a", encoding="utf-8") as f:
    f.write(json.dumps({{"cwd": os.getcwd(), "prompt": prompt}}, ensure_ascii=False) + "\n")
print(json.dumps({{"type": "assistant_final", "content": "MANAGER_ACK"}}))
"#,
            prompt_log.display().to_string()
        ),
    );

    // Seed a Worker + its Feishu progress card anchor
    let now = now_ms();
    service
        .manager_store
        .create_task(&ManagerTask {
            task_id: "wt_card_target".to_string(),
            provider_id: provider.id.clone(),
            parent_session_key: "feishu-prio:ou_owner".to_string(),
            worker_session_key: "mgr-worker:feishu-prio:wt_card_target".to_string(),
            name: "Build QUIC metrics".to_string(),
            role: ManagerTaskRole::Worker,
            depth: 1,
            runner_id: "mock-mgr".to_string(),
            adapter: "mock".to_string(),
            model: None,
            reasoning_effort: None,
            prompt: "Build metrics".to_string(),
            work_dir: temp.path().display().to_string(),
            source_repo_dir: None,
            worktree_path: None,
            worktree_branch: Some("feat/quic-metrics".to_string()),
            device_selector: None,
            device_name: None,
            remote_call_id: None,
            status: ManagerTaskStatus::Running,
            im_receive_id_type: Some("chat_id".to_string()),
            im_receive_id: Some("oc_p2p".to_string()),
            im_reply_to_message_id: None,
            im_reply_in_thread: false,
            im_thread_id: None,
            progress_card_message_id: Some("om_worker_card_77".to_string()),
            show_progress_card: true,
            notify_parent: false,
            pending_question: None,
            latest_run_id: None,
            summary: Some("Added Prometheus gauges".to_string()),
            error: None,
            last_event_summary: None,
            adopted_external_session_id: None,
            created_at: now,
            updated_at: now,
            started_at: Some(now),
            finished_at: None,
        })
        .unwrap();
    service
        .manager_store
        .upsert_worker_anchor(&ManagerWorkerAnchor {
            provider_id: provider.id.clone(),
            message_id: "om_worker_card_77".to_string(),
            task_id: "wt_card_target".to_string(),
            chat_id: "oc_p2p".to_string(),
            worker_session_key: "mgr-worker:feishu-prio:wt_card_target".to_string(),
            manager_session_key: "feishu-prio:ou_owner".to_string(),
            kind: "progress_card".to_string(),
            created_at: now,
        })
        .unwrap();

    let (addr, _server_task) = spawn_im_gateway_server(Arc::clone(&service)).await;

    // 1. User opens a thread / replies under the Worker's progress card in Feishu p2p!
    let (st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/debug/mock-inbound",
        Some(json!({
            "providerId": "feishu-prio",
            "chatId": "oc_p2p",
            "chatType": "p2p",
            "userId": "ou_owner",
            "messageId": "om_reply_1",
            "eventId": "evt_reply_1",
            "rootId": "om_worker_card_77",
            "threadId": "omt_worker_77",
            "text": "请顺便把单测覆盖率也补到 90% 以上"
        })),
    )
    .await;
    assert_eq!(st, 200);

    // Wait for Manager prompt capture (allow extra headroom under heavy parallel coverage load).
    let mut captured_lines = Vec::new();
    for _ in 0..450 {
        if let Ok(raw) = std::fs::read_to_string(&prompt_log) {
            captured_lines = raw.lines().map(ToString::to_string).collect();
            if !captured_lines.is_empty() {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(captured_lines.len(), 1);
    let record: Value = serde_json::from_str(&captured_lines[0]).unwrap();
    let prompt_text = record["prompt"].as_str().unwrap();
    let run_cwd = record["cwd"].as_str().unwrap();

    // Manager MUST run in its isolated per-provider workspace!
    assert!(
        run_cwd
            .replace('\\', "/")
            .contains("agent-manager/feishu-prio"),
        "expected isolated manager workspace cwd, got {run_cwd}"
    );
    // Priority Worker Context MUST be injected into the Manager's outbound context!
    assert!(prompt_text.contains("[Priority Worker Context"));
    assert!(prompt_text.contains("Priority Task ID: wt_card_target"));
    assert!(prompt_text.contains("feat/quic-metrics"));
    assert!(prompt_text.contains("请顺便把单测覆盖率也补到 90% 以上"));

    // 2. Test `/mode direct` command switches provider mode and isolates session key!
    let direct_event = ImEvent {
        event_id: "evt_mode_switch".to_string(),
        provider_id: provider.id.clone(),
        provider_type: ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: ImEventSource {
            chat_id: Some("oc_p2p".to_string()),
            chat_type: Some("p2p".to_string()),
            user_id: Some("ou_owner".to_string()),
            message_id: Some("om_mode_1".to_string()),
            ..Default::default()
        },
        message: Some(ImEventMessage {
            text: "/mode direct".to_string(),
            ..Default::default()
        }),
        received_at: now_ms(),
        raw_digest: None,
    };
    assert_eq!(
        session_key_for_provider_event(&provider, &direct_event),
        "feishu-prio:ou_owner"
    );
    let switched = persist_provider_agent_mode(
        &service.provider_store,
        &provider.id,
        ImProviderAgentMode::Direct,
    )
    .expect("switch to direct");
    assert_eq!(switched.effective_agent_mode(), ImProviderAgentMode::Direct);
    assert_eq!(
        session_key_for_provider_event(&switched, &direct_event),
        "direct:feishu-prio:ou_owner"
    );
}

#[tokio::test]
async fn manager_http_api_validation_errors_group_worker_anchor_and_choice_card_callbacks() {
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().expect("temp data dir");
    std::env::set_var("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
    std::env::set_var("BIFROST_MANAGER_CALLBACK_DEBOUNCE_MS", "30");

    let (feishu_url, _captured, _feishu_task) = spawn_fake_feishu_server().await;
    let prompt_log = temp.path().join("group_prompts.jsonl");
    let service = Arc::new(ImGatewayService::new(temp.path()));
    let provider = add_feishu_provider(&service, "feishu-grp", &feishu_url, None, Some(4));

    configure_mock_runner(
        &service,
        &format!(
            r#"import json, sys
prompt = sys.stdin.buffer.read().decode("utf-8", errors="replace")
with open({:?}, "a", encoding="utf-8") as f:
    f.write(json.dumps(prompt, ensure_ascii=False) + "\n")
if "FAIL_NOW" in prompt:
    sys.stderr.write("boom stderr\n")
    sys.exit(1)
print(json.dumps({{"type": "assistant_final", "content": "GROUP_MGR_OK"}}))
"#,
            prompt_log.display().to_string()
        ),
    );

    let (addr, _server_task) = spawn_im_gateway_server(Arc::clone(&service)).await;

    // 1. Method-not-allowed & 404 & validation error paths
    for (method, path) in [
        ("POST", "/api/im-gateway/manager/workspaces"),
        ("POST", "/api/im-gateway/manager/workspaces/feishu-grp"),
        ("POST", "/api/im-gateway/manager/devices"),
        ("POST", "/api/im-gateway/manager/local-sessions"),
        ("POST", "/api/im-gateway/manager/tasks"),
        ("GET", "/api/im-gateway/manager/tasks/spawn"),
        ("GET", "/api/im-gateway/manager/tasks/adopt"),
        ("POST", "/api/im-gateway/manager/tasks/wt_x/logs"),
        ("GET", "/api/im-gateway/manager/tasks/wt_x/send"),
        ("GET", "/api/im-gateway/manager/tasks/wt_x/guide"),
        ("GET", "/api/im-gateway/manager/tasks/wt_x/stop"),
        ("GET", "/api/im-gateway/manager/tasks/wt_x/archive"),
        ("GET", "/api/im-gateway/manager/tasks/wt_x/ask"),
        ("GET", "/api/im-gateway/manager/tasks/wt_x/answer"),
        ("POST", "/api/im-gateway/manager/tasks/wt_x"),
    ] {
        let (st, _) = http_json(addr, method, path, None).await;
        assert_eq!(st, 405, "expected 405 for {method} {path}");
    }
    let (st, _) = http_json(addr, "GET", "/api/im-gateway/manager/unknown/path", None).await;
    assert_eq!(st, 404);
    let (st, _) = http_json(
        addr,
        "GET",
        "/api/im-gateway/manager/tasks/wt_missing",
        None,
    )
    .await;
    assert_eq!(st, 404);
    let (st, _) = http_json(
        addr,
        "GET",
        "/api/im-gateway/manager/tasks/wt_missing/logs",
        None,
    )
    .await;
    assert_eq!(st, 404);
    let (st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/wt_missing/stop",
        Some(json!({})),
    )
    .await;
    assert_eq!(st, 404);
    let (st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/wt_missing/archive",
        Some(json!({})),
    )
    .await;
    assert_eq!(st, 404);
    let (st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/wt_missing/send",
        Some(json!({"message":"hi"})),
    )
    .await;
    assert_eq!(st, 404);
    let (st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/wt_missing/guide",
        Some(json!({"message":"hi"})),
    )
    .await;
    assert_eq!(st, 404);
    let (st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/wt_missing/ask",
        Some(json!({"question":"q","options":["a"]})),
    )
    .await;
    assert_eq!(st, 404);
    let (st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/wt_missing/answer",
        Some(json!({"answer":"a"})),
    )
    .await;
    assert_eq!(st, 404);

    // Invalid payloads
    let (st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/spawn",
        Some(json!({"prompt":"   "})),
    )
    .await;
    assert_eq!(st, 400);
    let (st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/spawn",
        Some(json!({"prompt":"x","workDir":"/nonexistent/dir/xyz"})),
    )
    .await;
    assert_eq!(st, 400);
    let (st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/spawn",
        Some(json!({"prompt":"x","device":"unknown-node"})),
    )
    .await;
    assert_eq!(st, 400);
    let (st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/adopt",
        Some(json!({"externalSessionId":"","adapter":"codex"})),
    )
    .await;
    assert_eq!(st, 400);
    let (st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/adopt",
        Some(json!({"externalSessionId":"s1","adapter":"invalid"})),
    )
    .await;
    assert_eq!(st, 400);
    let (st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/wt_x/send",
        Some(json!({"message":"  "})),
    )
    .await;
    assert_eq!(st, 400);
    let (st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/wt_x/guide",
        Some(json!({"message":"  "})),
    )
    .await;
    assert_eq!(st, 400);
    let (st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/wt_x/ask",
        Some(json!({"question":"","options":["a"]})),
    )
    .await;
    assert_eq!(st, 400);
    let (st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/wt_x/ask",
        Some(json!({"question":"q","options":[]})),
    )
    .await;
    assert_eq!(st, 400);

    // 2. Spawn a worker that fails (covers failed runner + error card + callback)
    let (st, fail_resp) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/spawn",
        Some(json!({
            "prompt": "FAIL_NOW please",
            "name": "Failing Worker",
            "providerId": "feishu-grp",
            "parentSessionKey": "im:feishu-grp:group:oc_team",
            "workDir": temp.path().display().to_string(),
            "receiveIdType": "chat_id",
            "receiveId": "oc_team"
        })),
    )
    .await;
    assert_eq!(st, 202);
    let fail_id = fail_resp["task"]["taskId"].as_str().unwrap().to_string();
    let fail_card_id = fail_resp["task"]["progressCardMessageId"]
        .as_str()
        .unwrap()
        .to_string();

    for _ in 0..80 {
        let (_, detail) = http_json(
            addr,
            "GET",
            &format!("/api/im-gateway/manager/tasks/{fail_id}"),
            None,
        )
        .await;
        if detail["task"]["status"] == "failed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }

    // Guide on non-running task returns 409
    let (st, _) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{fail_id}/guide"),
        Some(json!({"message": "steer"})),
    )
    .await;
    assert_eq!(st, 409);

    // Ask question then answer via `/manager_choice` inbound event!
    let (st, _) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{fail_id}/ask"),
        Some(json!({"question": "Retry?", "options": ["Retry now", "Abort"]})),
    )
    .await;
    assert_eq!(st, 200);

    // Archive active needs_input returns 409
    let (st, _) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{fail_id}/archive"),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, 409);

    // Answer out-of-range index returns 400; missing answer returns 400
    let (st, _) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{fail_id}/answer"),
        Some(json!({"optionIndex": 9})),
    )
    .await;
    assert_eq!(st, 400);
    let (st, _) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{fail_id}/answer"),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, 400);

    // Trigger `/manager_choice` via mock-inbound!
    let (st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/debug/mock-inbound",
        Some(json!({
            "providerId": "feishu-grp",
            "chatId": "oc_team",
            "chatType": "p2p",
            "userId": "ou_owner",
            "messageId": "om_choice_click_1",
            "eventId": "evt_choice_click_1",
            "text": format!("/manager_choice {fail_id} 0")
        })),
    )
    .await;
    assert_eq!(st, 200);

    // Wait for follow-up turn triggered by choice click to settle
    for _ in 0..80 {
        let (_, detail) = http_json(
            addr,
            "GET",
            &format!("/api/im-gateway/manager/tasks/{fail_id}"),
            None,
        )
        .await;
        if detail["task"]["status"] == "completed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }

    // 3. Group chat thread reply under Worker's Feishu progress card!
    // First: ambient (without @Bot) -> ignored; Second: with @Bot -> routed to Manager with Priority Worker Context!
    let (st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/debug/mock-inbound",
        Some(json!({
            "providerId": "feishu-grp",
            "chatId": "oc_team",
            "chatType": "group",
            "userId": "ou_owner",
            "messageId": "om_grp_ambient",
            "eventId": "evt_grp_ambient",
            "rootId": fail_card_id,
            "threadId": "omt_grp_1",
            "text": "just chatting without mention",
            "mentionBot": false
        })),
    )
    .await;
    assert_eq!(st, 200);

    let (st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/debug/mock-inbound",
        Some(json!({
            "providerId": "feishu-grp",
            "chatId": "oc_team",
            "chatType": "group",
            "userId": "ou_owner",
            "messageId": "om_grp_reply_1",
            "eventId": "evt_grp_reply_1",
            "rootId": fail_card_id,
            "threadId": "omt_grp_1",
            "text": "@_user_1 请检查一下这个 worker 的日志",
            "mentionBot": true,
            "mentionedBotOpenId": "ou_bot_self",
            "mentionedBotName": "BifrostBot"
        })),
    )
    .await;
    assert_eq!(st, 200);

    let mut found_group_priority = false;
    for _ in 0..80 {
        if let Ok(raw) = std::fs::read_to_string(&prompt_log) {
            if raw.contains("[Priority Worker Context") && raw.contains(&fail_id) {
                found_group_priority = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    assert!(
        found_group_priority,
        "group thread reply under worker progress card must inject Priority Worker Context"
    );

    // 4. Test `/mode` show, `/mode direct`, `/mode manager`, `/mode bad` via mock-inbound
    for (idx, cmd) in ["/mode", "/mode direct", "/mode invalid", "/mode manager"]
        .iter()
        .enumerate()
    {
        let (st, _) = http_json(
            addr,
            "POST",
            "/api/im-gateway/debug/mock-inbound",
            Some(json!({
                "providerId": "feishu-grp",
                "chatId": "oc_p2p_mode",
                "chatType": "p2p",
                "userId": "ou_owner",
                "messageId": format!("om_mode_cmd_{idx}"),
                "eventId": format!("evt_mode_cmd_{idx}"),
                "text": cmd
            })),
        )
        .await;
        assert_eq!(st, 200);
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    let reloaded = service.provider_store.get(&provider.id).unwrap();
    assert_eq!(
        reloaded.effective_agent_mode(),
        ImProviderAgentMode::Manager
    );

    // 5. Test provider PATCH for all new manager config fields in utils.rs
    let (st, _) = http_json(
        addr,
        "PATCH",
        "/api/im-gateway/providers/feishu-grp",
        Some(json!({
            "agent_config": {
                "mode": "direct",
                "manager_workspace": "/tmp/custom-mgr-ws",
                "manager_max_concurrency": 6,
                "chat_max_concurrency": 8,
                "manager_show_worker_progress_card": false
            }
        })),
    )
    .await;
    assert_eq!(st, 200);
    let patched = service.provider_store.get("feishu-grp").unwrap();
    assert_eq!(patched.effective_agent_mode(), ImProviderAgentMode::Direct);
    assert_eq!(patched.effective_manager_max_concurrency(), 6);
    assert_eq!(patched.effective_chat_max_concurrency(), 8);
    assert_eq!(patched.configured_chat_max_concurrency(), Some(8));
    assert!(!patched.effective_show_worker_progress_card());
    // Clear chat_max_concurrency back to default cleanly.
    let (st_clear, _) = http_json(
        addr,
        "PATCH",
        "/api/im-gateway/providers/feishu-grp",
        Some(json!({ "agent_config": { "chat_max_concurrency": null } })),
    )
    .await;
    assert_eq!(st_clear, 200);
    let cleared = service.provider_store.get("feishu-grp").unwrap();
    assert_eq!(cleared.configured_chat_max_concurrency(), None);
    assert_eq!(
        cleared.effective_chat_max_concurrency(),
        crate::im_gateway::types::DEFAULT_CHAT_MAX_CONCURRENCY
    );

    // Archive completed task then ensure sending to archived task returns 400
    let (st, _) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{fail_id}/archive"),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, 200);
    let (st, _) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{fail_id}/send"),
        Some(json!({"message": "too late"})),
    )
    .await;
    assert_eq!(st, 400);

    // 6. Remote device failure + stderr capture
    let fail_bin = write_fake_remote_script(
        temp.path(),
        "fake-remote-fail",
        "#!/bin/sh\necho 'remote out'\necho 'remote err' >&2\nexit 2\n",
        "@echo off\r\necho remote out\r\necho remote err 1>&2\r\nexit /b 2\r\n",
    );
    let conn_payload = json!({
        "version": 2,
        "connections": [{
            "client_instance_id": "client-remote-fail",
            "device_name": "fail-node",
            "platform": "linux",
            "relay_url": "https://relay.example.com",
            "grant_id": "g1",
            "grant_mode": "permanent",
            "caller_fingerprint": "fp",
            "connected_at": 1700000000,
            "grant_session_expires_at": "2099-01-01T00:00:00Z"
        }]
    });
    std::fs::write(
        temp.path().join("remote-connections.json"),
        conn_payload.to_string(),
    )
    .unwrap();
    std::env::set_var("BIFROST_MANAGER_REMOTE_BIN", &fail_bin);

    let (st, rem_fail) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/spawn",
        Some(json!({
            "prompt": "fail remotely",
            "providerId": "feishu-grp",
            "device": "fail-node",
            "receiveIdType": "chat_id",
            "receiveId": "oc_team",
            "silent": false,
            "notifyParent": false
        })),
    )
    .await;
    assert_eq!(st, 202);
    let rf_id = rem_fail["task"]["taskId"].as_str().unwrap().to_string();
    let mut rf_status = String::new();
    for _ in 0..80 {
        let (_, detail) = http_json(
            addr,
            "GET",
            &format!("/api/im-gateway/manager/tasks/{rf_id}"),
            None,
        )
        .await;
        rf_status = detail["task"]["status"].as_str().unwrap_or("").to_string();
        if rf_status == "failed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert_eq!(rf_status, "failed");
    std::env::remove_var("BIFROST_MANAGER_REMOTE_BIN");
}

#[tokio::test]
async fn manager_edge_paths_cover_exec_errors_freeform_answer_direct_mode_and_standalone_choice() {
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().expect("temp data dir");
    std::env::set_var("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
    std::env::set_var("BIFROST_MANAGER_CALLBACK_DEBOUNCE_MS", "30");

    let (feishu_url, _captured, _feishu_task) = spawn_fake_feishu_server().await;
    let service = Arc::new(ImGatewayService::new(temp.path()));
    add_feishu_provider(&service, "feishu-edge", &feishu_url, None, Some(4));
    let direct_provider = add_feishu_provider(
        &service,
        "feishu-direct-only",
        &feishu_url,
        Some(ImProviderAgentMode::Direct),
        Some(4),
    );

    // Runner with nonexistent binary to exercise local worker launch Err path & callback fallback
    let mut cfg = ExternalCliGatewayConfig {
        version: 1,
        default_runner_id: "broken-runner".to_string(),
        runners: std::collections::BTreeMap::new(),
        channels: std::collections::BTreeMap::new(),
    };
    cfg.runners.insert(
        "broken-runner".to_string(),
        ExternalCliAgentSettings {
            enabled: true,
            adapter: "mock".to_string(),
            instructions: None,
            adapter_config: ExternalCliAdapterConfig {
                executable: Some("/nonexistent/binary/bifrost-test-missing".to_string()),
                args: Vec::new(),
                ..Default::default()
            },
            inject_bifrost_tools: false,
            skill_paths: Vec::new(),
            delivery_mode: ExternalCliDeliveryMode::FinalReply,
        },
    );
    cfg.runners.insert(
        "ok-runner".to_string(),
        ExternalCliAgentSettings {
            enabled: true,
            adapter: "mock".to_string(),
            instructions: None,
            adapter_config: ExternalCliAdapterConfig {
                executable: Some(test_python_executable().to_string()),
                args: vec![
                    "-c".to_string(),
                    "import json, sys; sys.stdin.buffer.read().decode('utf-8', errors='replace'); print(json.dumps({'type':'assistant_final','content':'DIRECT_OK'}))"
                        .to_string(),
                ],
                ..Default::default()
            },
            inject_bifrost_tools: false,
            skill_paths: Vec::new(),
            delivery_mode: ExternalCliDeliveryMode::FinalReply,
        },
    );
    service.external_cli_config_store.save(cfg).unwrap();
    let mut agent_cfg = service.agent_config_store.load();
    agent_cfg.enabled = true;
    agent_cfg.runner = Some(bifrost_agent::AgentRunnerMode::Custom(
        "ok-runner".to_string(),
    ));
    service.agent_config_store.save(&agent_cfg).unwrap();

    let (addr, _server_task) = spawn_im_gateway_server(Arc::clone(&service)).await;

    // 1. Local worker launch error -> marks failed + finishes error card + triggers callback fallback
    let (st, broken_resp) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/spawn",
        Some(json!({
            "prompt": "broken exec",
            "providerId": "feishu-edge",
            "runnerId": "broken-runner",
            "workDir": temp.path().display().to_string(),
            "receiveIdType": "chat_id",
            "receiveId": "oc_edge",
            "threadId": "omt_edge"
        })),
    )
    .await;
    assert_eq!(st, 202);
    let broken_id = broken_resp["task"]["taskId"].as_str().unwrap().to_string();
    for _ in 0..80 {
        let (_, detail) = http_json(
            addr,
            "GET",
            &format!("/api/im-gateway/manager/tasks/{broken_id}"),
            None,
        )
        .await;
        if detail["task"]["status"] == "failed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }

    // 2. Remote worker spawn launch error (nonexistent remote binary) -> covers finish_remote_worker_error
    let conn_payload = json!({
        "version": 2,
        "connections": [{
            "client_instance_id": "client-missing-bin",
            "device_name": "missing-bin-node",
            "platform": "linux",
            "relay_url": "https://relay.example.com",
            "grant_id": "g1",
            "grant_mode": "permanent",
            "caller_fingerprint": "fp",
            "connected_at": 1700000000,
            "grant_session_expires_at": "2099-01-01T00:00:00Z"
        }]
    });
    std::fs::write(
        temp.path().join("remote-connections.json"),
        conn_payload.to_string(),
    )
    .unwrap();
    std::env::set_var(
        "BIFROST_MANAGER_REMOTE_BIN",
        "/nonexistent/bifrost-remote-missing",
    );
    let (st, rem_err_resp) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/spawn",
        Some(json!({
            "prompt": "remote launch err",
            "providerId": "feishu-edge",
            "device": "missing-bin-node",
            "receiveIdType": "chat_id",
            "receiveId": "oc_edge",
            "notifyParent": false
        })),
    )
    .await;
    assert_eq!(st, 202);
    let rem_err_id = rem_err_resp["task"]["taskId"].as_str().unwrap().to_string();
    for _ in 0..80 {
        let (_, detail) = http_json(
            addr,
            "GET",
            &format!("/api/im-gateway/manager/tasks/{rem_err_id}"),
            None,
        )
        .await;
        if detail["task"]["status"] == "failed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    // Also exercise freeform answer on a remote worker!
    let (st, _) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{rem_err_id}/answer"),
        Some(json!({ "answer": "Use fallback plan" })),
    )
    .await;
    assert_eq!(st, 200);
    tokio::time::sleep(Duration::from_millis(120)).await;
    std::env::remove_var("BIFROST_MANAGER_REMOTE_BIN");

    // 3. Direct-mode provider inbound p2p & group messages use isolated direct session keys & non-manager work_dir
    let (st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/debug/mock-inbound",
        Some(json!({
            "providerId": "feishu-direct-only",
            "chatId": "oc_direct",
            "chatType": "p2p",
            "userId": "ou_owner",
            "messageId": "om_direct_1",
            "eventId": "evt_direct_1",
            "text": "hello direct mode"
        })),
    )
    .await;
    assert_eq!(st, 200);
    let (st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/debug/mock-inbound",
        Some(json!({
            "providerId": "feishu-direct-only",
            "chatId": "oc_direct_grp",
            "chatType": "group",
            "userId": "ou_owner",
            "messageId": "om_direct_grp_1",
            "eventId": "evt_direct_grp_1",
            "text": "@_user_1 hello direct group",
            "mentionBot": true
        })),
    )
    .await;
    assert_eq!(st, 200);
    tokio::time::sleep(Duration::from_millis(300)).await;

    // 4. Standalone event loop (service: None) handling `/manager_choice` fallback branch
    let standalone_task_id = "wt_standalone_choice";
    let now = now_ms();
    service
        .manager_store
        .create_task(&ManagerTask {
            task_id: standalone_task_id.to_string(),
            provider_id: direct_provider.id.clone(),
            parent_session_key: "feishu-direct-only:ou_owner".to_string(),
            worker_session_key: format!(
                "{WORKER_SESSION_KEY_PREFIX}feishu-direct-only:{standalone_task_id}"
            ),
            name: "Standalone Choice".to_string(),
            role: ManagerTaskRole::Worker,
            depth: 1,
            runner_id: "ok-runner".to_string(),
            adapter: "mock".to_string(),
            model: None,
            reasoning_effort: None,
            prompt: "p".to_string(),
            work_dir: temp.path().display().to_string(),
            source_repo_dir: None,
            worktree_path: None,
            worktree_branch: None,
            device_selector: None,
            device_name: None,
            remote_call_id: None,
            status: ManagerTaskStatus::NeedsInput,
            im_receive_id_type: None,
            im_receive_id: None,
            im_reply_to_message_id: None,
            im_reply_in_thread: false,
            im_thread_id: None,
            progress_card_message_id: None,
            show_progress_card: false,
            notify_parent: false,
            pending_question: Some(PendingWorkerQuestion {
                input_prompt_id: None,
                question: "Pick one".to_string(),
                options: vec!["OptA".to_string(), "OptB".to_string()],
                choice_card_message_id: None,
                created_at: now,
            }),
            latest_run_id: None,
            summary: None,
            error: None,
            last_event_summary: None,
            adopted_external_session_id: None,
            created_at: now,
            updated_at: now,
            started_at: Some(now),
            finished_at: None,
        })
        .unwrap();

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let loop_handle = tokio::spawn(run_event_loop_with_options(
        rx,
        service.provider_client(&direct_provider),
        direct_provider.clone(),
        Arc::clone(&service.event_store),
        Arc::clone(&service.message_log_store),
        Arc::clone(&service.group_context_store),
        Arc::clone(&service.feishu_group_permission_store),
        Arc::clone(&service.route_store),
        Arc::clone(&service.provider_store),
        Arc::clone(&service.agent_config_store),
        Arc::clone(&service.schedule_store),
        Arc::clone(&service.scheduler),
        Arc::clone(&service.target_store),
        Arc::clone(&service.connection_manager),
        Arc::clone(&service.agent_session_manager),
        Arc::clone(&service.external_cli_config_store),
        Arc::clone(&service.queue_manager),
        Arc::clone(&service.progress_registry),
        EventLoopOptions {
            send_online_notification: false,
            manager_context: Some(EventLoopManagerContext {
                data_dir: temp.path().to_path_buf(),
                proxy_port: None,
                manager_store: Arc::clone(&service.manager_store),
                service: None,
            }),
            owner_approval: None,
            thread_triage_evaluator: None,
        },
    ));
    for (eid, text) in [
        ("e_sc_1", format!("/manager_choice {standalone_task_id} 0")),
        ("e_sc_2", format!("/manager_choice {standalone_task_id} 5")),
        ("e_sc_3", "/manager_choice wt_does_not_exist 0".to_string()),
    ] {
        tx.send(ImEvent {
            event_id: eid.to_string(),
            provider_id: direct_provider.id.clone(),
            provider_type: ImProviderType::Feishu,
            event_type: "message.receive".to_string(),
            source: ImEventSource {
                chat_id: Some("oc_sc".to_string()),
                chat_type: Some("p2p".to_string()),
                user_id: Some("ou_owner".to_string()),
                message_id: Some(format!("m_{eid}")),
                ..Default::default()
            },
            message: Some(ImEventMessage {
                text,
                ..Default::default()
            }),
            received_at: now_ms(),
            raw_digest: None,
        })
        .unwrap();
    }
    drop(tx);
    tokio::time::timeout(Duration::from_secs(10), loop_handle)
        .await
        .expect("standalone event loop completed")
        .expect("standalone event loop ok");

    let updated = service
        .manager_store
        .get_task(standalone_task_id)
        .unwrap()
        .unwrap();
    assert!(updated.pending_question.is_none());
    assert_eq!(updated.status, ManagerTaskStatus::Running);
}

#[tokio::test]
async fn manager_sends_plain_natural_text_replies_and_preserves_worker_progress_cards() {
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().expect("temp data dir");
    std::env::set_var("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");

    let (feishu_url, captured, _feishu_task) = spawn_fake_feishu_server().await;
    let service = Arc::new(ImGatewayService::new_with_agent_proxy_port(
        temp.path(),
        Some(19900),
    ));
    let provider = add_feishu_provider(&service, "feishu-nat", &feishu_url, None, Some(4));
    configure_mock_runner(
        &service,
        r#"import json, sys
sys.stdin.buffer.read().decode("utf-8", errors="replace")
print(json.dumps({"type": "assistant_final", "content": "好的，已经帮你派发后台任务，有进展马上同步你。"}))
"#,
    );

    let (addr, _server_task) = spawn_im_gateway_server(Arc::clone(&service)).await;

    // 1. Direct message to Manager -> MUST deliver native Feishu `post` rich-text Markdown bubble (`msg_type == "post"`, `tag == "md"`)!
    let (st, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/debug/mock-inbound",
        Some(json!({
            "providerId": "feishu-nat",
            "chatId": "oc_nat_p2p",
            "chatType": "p2p",
            "userId": "ou_owner",
            "messageId": "om_nat_1",
            "eventId": "evt_nat_1",
            "text": "帮我看下当前状态"
        })),
    )
    .await;
    assert_eq!(st, 200);

    let mut saw_post_md = false;
    for _ in 0..80 {
        {
            let calls = captured.lock();
            if calls.iter().any(|(path, body)| {
                if !path.ends_with("/im/v1/messages") || body["msg_type"] != "post" {
                    return false;
                }
                let content_str = body["content"].as_str().unwrap_or("");
                let parsed: Value = serde_json::from_str(content_str).unwrap_or_default();
                parsed["zh_cn"]["content"][0][0]["tag"] == "md"
                    && parsed["zh_cn"]["content"][0][0]["text"]
                        .as_str()
                        .unwrap_or("")
                        .contains("好的，已经帮你派发后台任务")
            }) {
                saw_post_md = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(
        saw_post_md,
        "Manager reply on Feishu must be delivered directly as a native post rich-text Markdown bubble without intermediate placeholder edits"
    );
    // Ensure Manager itself did NOT create a CardKit progress card for its own turn!
    assert!(
        !captured
            .lock()
            .iter()
            .any(|(path, _)| path.ends_with("/cardkit/v1/cards")),
        "Manager own turn must not create a Feishu CardKit progress card"
    );

    // Verify adaptive width_mode = "default" on Feishu markdown cards!
    let sample_card = crate::im_gateway::feishu::build_markdown_card("**bold** `code`");
    assert_eq!(sample_card["config"]["width_mode"], "default");

    // 2. Reply inside a thread -> uses reply_post_markdown with reply_in_thread=true
    let thread_event = ImEvent {
        event_id: "evt_nat_thread".to_string(),
        provider_id: provider.id.clone(),
        provider_type: ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: ImEventSource {
            chat_id: Some("oc_nat_p2p".to_string()),
            chat_type: Some("p2p".to_string()),
            user_id: Some("ou_owner".to_string()),
            message_id: Some("om_in_thread_9".to_string()),
            ..Default::default()
        },
        message: Some(ImEventMessage {
            text: "追问一下".to_string(),
            root_id: Some("om_worker_root".to_string()),
            thread_id: Some("omt_worker_9".to_string()),
            ..Default::default()
        }),
        received_at: now_ms(),
        raw_digest: None,
    };
    let reply_id = send_manager_natural_reply_from_work_dir(
        &service.provider_client(&provider),
        &provider,
        &thread_event,
        "收到，已经转发给对应 Worker 了。",
        &service.message_log_store,
        None,
    )
    .await;
    assert!(reply_id.is_some());
    assert!(captured.lock().iter().any(|(path, body)| {
        path.ends_with("/im/v1/messages/om_in_thread_9/reply")
            && body["msg_type"] == "post"
            && body["reply_in_thread"] == true
    }));

    // 3. Spawning a Worker STILL creates a Feishu CardKit progress card!
    let (sp_st, sp_body) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/spawn",
        Some(json!({
            "prompt": "do heavy work",
            "name": "Heavy Worker",
            "providerId": "feishu-nat",
            "workDir": temp.path().display().to_string(),
            "receiveIdType": "chat_id",
            "receiveId": "oc_nat_p2p",
            "notifyParent": false
        })),
    )
    .await;
    assert_eq!(sp_st, 202);
    assert!(sp_body["task"]["progressCardMessageId"].as_str().is_some());
    let worker_id = sp_body["task"]["taskId"].as_str().unwrap().to_string();
    let created_worker_card = captured
        .lock()
        .iter()
        .find(|(path, _)| path.ends_with("/cardkit/v1/cards"))
        .map(|(_, payload)| payload.clone())
        .expect("Background Worker must still render a Feishu CardKit progress card");
    let worker_card_data: Value = serde_json::from_str(
        created_worker_card["data"]
            .as_str()
            .expect("cardkit data json string"),
    )
    .expect("parse cardkit data json");
    assert!(worker_card_data.get("header").is_none());
    let worker_card_elements = worker_card_data["body"]["elements"]
        .as_array()
        .expect("worker card body elements");
    assert_eq!(worker_card_elements[0]["element_id"], "agent_title");
    assert_eq!(worker_card_elements[0]["tag"], "markdown");
    let worker_title_md = worker_card_elements[0]["content"]
        .as_str()
        .expect("worker title markdown");
    assert!(worker_title_md.contains("Heavy Worker"));
    assert!(worker_title_md.contains(&worker_id));
    assert_eq!(worker_card_elements[1]["element_id"], "agent_status_panel");

    // 4. Direct concurrent worker-anchor coverage (p2p & group ambient/elsewhere/trigger)
    let card_id = sp_body["task"]["progressCardMessageId"]
        .as_str()
        .unwrap()
        .to_string();
    let mctx = EventLoopManagerContext {
        data_dir: temp.path().to_path_buf(),
        proxy_port: Some(19900),
        manager_store: Arc::clone(&service.manager_store),
        service: Some(Arc::clone(&service)),
    };
    let conc_group_ambient = ImEvent {
        event_id: "evt_conc_amb".to_string(),
        provider_id: provider.id.clone(),
        provider_type: ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: ImEventSource {
            chat_id: Some("oc_grp".to_string()),
            chat_type: Some("group".to_string()),
            user_id: Some("ou_owner".to_string()),
            message_id: Some("om_ca_1".to_string()),
            ..Default::default()
        },
        message: Some(ImEventMessage {
            text: "unmentioned banter".to_string(),
            root_id: Some(card_id.clone()),
            thread_id: Some("omt_c1".to_string()),
            ..Default::default()
        }),
        received_at: now_ms(),
        raw_digest: None,
    };
    handle_concurrent_event_during_chat_with_manager(
        &conc_group_ambient,
        &provider,
        "feishu-nat:ou_owner",
        &service.queue_manager,
        &service.provider_client(&provider),
        &service.message_log_store,
        &service.agent_session_manager,
        &service.progress_registry,
        &service.agent_config_store,
        &service.provider_store,
        &service.event_store,
        &service.group_context_store,
        &service.external_cli_config_store,
        BusyMessageDefaultMode::Queue,
        Some(&mctx),
    )
    .await;

    let conc_p2p = ImEvent {
        event_id: "evt_conc_p2p".to_string(),
        provider_id: provider.id.clone(),
        provider_type: ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: ImEventSource {
            chat_id: Some("oc_nat_p2p".to_string()),
            chat_type: Some("p2p".to_string()),
            user_id: Some("ou_owner".to_string()),
            message_id: Some("om_cp_1".to_string()),
            ..Default::default()
        },
        message: Some(ImEventMessage {
            text: "concurrent p2p follow-up".to_string(),
            root_id: Some(card_id),
            thread_id: Some("omt_c2".to_string()),
            ..Default::default()
        }),
        received_at: now_ms(),
        raw_digest: None,
    };
    handle_concurrent_event_during_chat_with_manager(
        &conc_p2p,
        &provider,
        "feishu-nat:ou_owner",
        &service.queue_manager,
        &service.provider_client(&provider),
        &service.message_log_store,
        &service.agent_session_manager,
        &service.progress_registry,
        &service.agent_config_store,
        &service.provider_store,
        &service.event_store,
        &service.group_context_store,
        &service.external_cli_config_store,
        BusyMessageDefaultMode::Queue,
        Some(&mctx),
    )
    .await;
    assert!(!worker_id.is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn feishu_typing_reaction_post_bundle_no_auto_file_and_manager_silent_busy_acks() {
    use crate::im_gateway::feishu::FeishuProvider;
    use http_body_util::{BodyExt, Full};
    use hyper::body::{Bytes, Incoming};
    use hyper::service::service_fn;
    use hyper::{Request, Response, StatusCode};
    use hyper_util::rt::TokioIo;

    let _guard = env_lock().lock().await;
    std::env::set_var("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");

    let temp = tempfile::tempdir().unwrap();
    let sample_file = temp.path().join("report.pdf");
    std::fs::write(&sample_file, b"%PDF-1.4 sample").unwrap();

    let recorded_paths: Arc<std::sync::Mutex<Vec<(String, String)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded_bodies: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let paths_srv = Arc::clone(&recorded_paths);
    let bodies_srv = Arc::clone(&recorded_bodies);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let base_url = format!("http://127.0.0.1:{port}/open-apis");
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let paths = Arc::clone(&paths_srv);
            let bodies = Arc::clone(&bodies_srv);
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let svc = service_fn(move |req: Request<Incoming>| {
                    let paths = Arc::clone(&paths);
                    let bodies = Arc::clone(&bodies);
                    async move {
                        let method = req.method().as_str().to_string();
                        let path = req.uri().path().to_string();
                        let bytes = req.into_body().collect().await.unwrap().to_bytes();
                        if path.contains("tenant_access_token") {
                            return Ok::<_, hyper::Error>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .body(Full::new(Bytes::from_static(
                                        br#"{"code":0,"tenant_access_token":"tok","expire":7200}"#,
                                    )))
                                    .unwrap(),
                            );
                        }
                        paths.lock().unwrap().push((method.clone(), path.clone()));
                        if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                            bodies.lock().unwrap().push(val);
                        }
                        if method == "POST" && path.ends_with("/reactions") {
                            if path.contains("om_err") {
                                return Ok(Response::builder()
                                    .status(StatusCode::OK)
                                    .body(Full::new(Bytes::from_static(
                                        br#"{"code":999,"msg":"bad reaction"}"#,
                                    )))
                                    .unwrap());
                            }
                            return Ok(Response::builder()
                                .status(StatusCode::OK)
                                .body(Full::new(Bytes::from_static(
                                    br#"{"code":0,"data":{"reaction_id":"react_typing_1"}}"#,
                                )))
                                .unwrap());
                        }
                        if method == "PUT" && path.contains("/im/v1/messages/") {
                            if path.contains("om_put_err") {
                                return Ok(Response::builder()
                                    .status(StatusCode::OK)
                                    .body(Full::new(Bytes::from_static(
                                        br#"{"code":999,"msg":"update failed"}"#,
                                    )))
                                    .unwrap());
                            }
                            return Ok(Response::builder()
                                .status(StatusCode::OK)
                                .body(Full::new(Bytes::from_static(br#"{"code":0}"#)))
                                .unwrap());
                        }
                        if method == "DELETE" && path.contains("/reactions/") {
                            if path.contains("react_err") {
                                return Ok(Response::builder()
                                    .status(StatusCode::OK)
                                    .body(Full::new(Bytes::from_static(
                                        br#"{"code":999,"msg":"delete failed"}"#,
                                    )))
                                    .unwrap());
                            }
                            return Ok(Response::builder()
                                .status(StatusCode::OK)
                                .body(Full::new(Bytes::from_static(br#"{"code":0}"#)))
                                .unwrap());
                        }
                        Ok(Response::builder()
                            .status(StatusCode::OK)
                            .body(Full::new(Bytes::from_static(
                                br#"{"code":0,"data":{"message_id":"om_sent_1"}}"#,
                            )))
                            .unwrap())
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(io, svc)
                    .await;
            });
        }
    });

    let service = Arc::new(ImGatewayService::new(temp.path()));
    let provider = ImProviderConfig {
        id: "feishu-ux".to_string(),
        provider_type: ImProviderType::Feishu,
        display_name: "Feishu UX".to_string(),
        enabled: true,
        base_url: Some(base_url),
        app_id: Some("cli_ux".to_string()),
        secret_ref: Some("sec_ux".to_string()),
        owner_open_id: Some("ou_owner".to_string()),
        owner_auth_enabled: true,
        non_owner_dm_policy: Default::default(),
        event_connection_enabled: false,
        event_types: Vec::new(),
        agent_config: Some(ImProviderAgentConfig {
            mode: Some(ImProviderAgentMode::Manager),
            ..Default::default()
        }),
        group_thread_auto_follow: None,
        created_at: now_ms(),
        updated_at: now_ms(),
    };
    service.provider_store.add(provider.clone()).unwrap();

    // 1. Feishu Typing reaction create + delete (success & API error).
    let feishu = FeishuProvider::new();
    let rid = feishu
        .add_reaction_returning_id(&provider, "om_in_1", "Typing")
        .await
        .expect("add Typing reaction");
    assert_eq!(rid.as_deref(), Some("react_typing_1"));
    feishu
        .delete_reaction(&provider, "om_in_1", "react_typing_1")
        .await
        .expect("delete Typing reaction");
    assert!(feishu
        .add_reaction_returning_id(&provider, "om_err", "Typing")
        .await
        .is_err());
    assert!(feishu
        .delete_reaction(&provider, "om_in_1", "react_err")
        .await
        .is_err());

    // 2. `--post` bundle part (`SendPartRequest::Post`) sends native Feishu `post` Markdown.
    assert!(validate_send_part(&SendPartRequest::Post {
        text: "   ".to_string()
    })
    .is_err());
    assert!(validate_send_part(&SendPartRequest::Post {
        text: "**bold**".to_string()
    })
    .is_ok());
    let send_req: SendMessageRequest = serde_json::from_value(serde_json::json!({
        "provider_id": provider.id,
        "destination": {
            "mode": "direct",
            "receive_id_type": "chat_id",
            "receive_id": "oc_ux"
        },
        "parts": [
            { "type": "post", "text": "**Hello** `post`" }
        ]
    }))
    .unwrap();
    let resp = handle_messages_send_body(&service, send_req).await;
    let status = resp.status();
    let body_bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let bundle_json: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
    assert_eq!(status, StatusCode::OK, "post bundle: {bundle_json}");
    assert_eq!(bundle_json["receipts"][0]["requested_kind"], "post");
    assert_eq!(bundle_json["receipts"][0]["delivered_kind"], "post");

    // 3. Reply mentioning an existing local file path must NOT auto-upload or auto-send files.
    let client = service.provider_client(&provider);
    let reply_with_file = format!(
        "请查看 [报告](./report.pdf) 或路径 {}",
        sample_file.display()
    );
    let event = ImEvent {
        event_id: "evt_ux_1".to_string(),
        provider_id: provider.id.clone(),
        provider_type: ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: ImEventSource {
            chat_id: Some("oc_ux".to_string()),
            chat_type: Some("group".to_string()),
            user_id: Some("ou_owner".to_string()),
            message_id: Some("om_in_2".to_string()),
            ..Default::default()
        },
        message: Some(ImEventMessage {
            text: "hi".to_string(),
            ..Default::default()
        }),
        received_at: now_ms(),
        raw_digest: None,
    };
    send_manager_natural_reply_from_work_dir(
        &client,
        &provider,
        &event,
        &reply_with_file,
        &service.message_log_store,
        Some(temp.path()),
    )
    .await;
    send_agent_reply_from_work_dir(
        &client,
        &provider,
        &event,
        &reply_with_file,
        &service.message_log_store,
        Some(temp.path()),
    )
    .await;
    {
        let paths = recorded_paths.lock().unwrap();
        assert!(
            !paths.iter().any(|(_, p)| p.contains("/im/v1/files")),
            "no auto file upload should occur: {paths:?}"
        );
        let bodies = recorded_bodies.lock().unwrap();
        assert!(
            !bodies.iter().any(|b| b["msg_type"] == "file"),
            "no auto file message should be sent: {bodies:?}"
        );
    }

    // 4. Manager mode suppresses noisy robotic busy/queue/guide ack replies.
    let before_count = recorded_bodies.lock().unwrap().len();
    let agent_config = service.agent_config_store.load();
    let bctx = BusyMessageContext {
        queue_manager: &service.queue_manager,
        client: &client,
        provider: &provider,
        event: &event,
        message_log_store: &service.message_log_store,
        agent_session_manager: &service.agent_session_manager,
        progress_registry: &service.progress_registry,
        external_cli_config_store: &service.external_cli_config_store,
        agent_config: &agent_config,
        group_context_store: &service.group_context_store,
        group_turn_id: None,
        default_mode: BusyMessageDefaultMode::Queue,
        status_context: status_context_from_agent_config(&agent_config),
        default_work_dir: Some(temp.path().display().to_string()),
    };
    handle_busy_default_message("你是谁呢？", "feishu-ux:ou_owner", &bctx).await;
    let bctx_guide = BusyMessageContext {
        default_mode: BusyMessageDefaultMode::Guide,
        ..bctx
    };
    handle_busy_default_message("顺便看看日志", "feishu-ux:ou_owner", &bctx_guide).await;
    let after_count = recorded_bodies.lock().unwrap().len();
    assert_eq!(
        before_count, after_count,
        "Manager mode must not emit robotic busy/queue/guide ack messages"
    );

    // 5. Manager and Worker External CLI concurrency pools are isolated so workers never starve Manager turns.
    let manager_pool =
        crate::im_gateway::external_cli::external_cli_pool_for_session("feishu-ux:ou_owner");
    let worker_pool = crate::im_gateway::external_cli::external_cli_pool_for_session(
        "mgr-worker:feishu-ux:wt_123",
    );
    assert!(!std::sync::Arc::ptr_eq(manager_pool, worker_pool));
    assert!(worker_pool.available_permits() >= 16);

    // 6. CLI prefix resolver preserves non-default ports cleanly.
    assert_eq!(
        resolve_manager_cli_prefix(temp.path(), Some(19900)),
        "bifrost -H 127.0.0.1 -p 19900"
    );
    assert_eq!(
        resolve_manager_cli_prefix(temp.path(), Some(9900)),
        "bifrost"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn manager_callbacks_store_worktree_and_direct_fallback_cover_edge_branches() {
    use crate::handlers::im_gateway::manager::callbacks::{
        dispatch_manager_callback_turn, CallbackBucketKey, CallbackRoute, WorkerCallbackNotice,
    };

    let _guard = env_lock().lock().await;
    std::env::set_var("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");

    let temp = tempfile::tempdir().unwrap();
    let (feishu_url, _captured, _feishu_task) = spawn_fake_feishu_server().await;
    let service = Arc::new(ImGatewayService::new(temp.path()));
    let provider = add_feishu_provider(&service, "feishu-cb", &feishu_url, None, Some(4));

    let now = now_ms();
    service
        .manager_store
        .create_task(&ManagerTask {
            task_id: "wt_store_edge".to_string(),
            provider_id: provider.id.clone(),
            parent_session_key: "feishu-cb:ou_owner".to_string(),
            worker_session_key: "mgr-worker:feishu-cb:wt_store_edge".to_string(),
            name: "Store Edge".to_string(),
            role: ManagerTaskRole::Worker,
            depth: 1,
            runner_id: "mock-mgr".to_string(),
            adapter: "mock".to_string(),
            model: None,
            reasoning_effort: None,
            prompt: "edge".to_string(),
            work_dir: temp.path().display().to_string(),
            source_repo_dir: None,
            worktree_path: None,
            worktree_branch: None,
            device_selector: None,
            device_name: None,
            remote_call_id: None,
            status: ManagerTaskStatus::Running,
            im_receive_id_type: Some("chat_id".to_string()),
            im_receive_id: Some("oc_cb".to_string()),
            im_reply_to_message_id: None,
            im_reply_in_thread: false,
            im_thread_id: None,
            progress_card_message_id: None,
            show_progress_card: false,
            notify_parent: true,
            pending_question: None,
            latest_run_id: None,
            summary: Some("Done".to_string()),
            error: None,
            last_event_summary: None,
            adopted_external_session_id: None,
            created_at: now,
            updated_at: now,
            started_at: Some(now),
            finished_at: None,
        })
        .unwrap();
    service
        .manager_store
        .set_pending_question("wt_store_edge", None, None, now + 1)
        .unwrap();
    service
        .manager_store
        .set_remote_call_id("wt_store_edge", "call_remote_99", now + 2)
        .unwrap();
    let reloaded = service
        .manager_store
        .get_task("wt_store_edge")
        .unwrap()
        .unwrap();
    assert_eq!(reloaded.remote_call_id.as_deref(), Some("call_remote_99"));

    let route = CallbackRoute {
        im_receive_id_type: Some("chat_id".to_string()),
        im_receive_id: Some("oc_cb".to_string()),
        im_reply_to_message_id: None,
        im_reply_in_thread: false,
        im_thread_id: None,
    };
    let notice = WorkerCallbackNotice::from_task(&reloaded);
    let key = CallbackBucketKey {
        provider_id: provider.id.clone(),
        parent_session_key: "feishu-cb:ou_owner".to_string(),
        route: route.clone(),
    };
    let short_wait = Duration::from_millis(200);
    dispatch_manager_callback_turn(&service, &key, &route, &[], short_wait).await;
    dispatch_manager_callback_turn(
        &service,
        &CallbackBucketKey {
            provider_id: "missing-provider".to_string(),
            parent_session_key: "missing:ou".to_string(),
            route: route.clone(),
        },
        &route,
        std::slice::from_ref(&notice),
        short_wait,
    )
    .await;

    // When the Manager session stays busy beyond the wait budget, the callback must NOT
    // dump into `queue_manager` (where `clear_session()` at turn end could wipe it) and
    // instead delivers a direct fallback notice without interrupting the active turn.
    let held = service
        .agent_session_manager
        .try_take_session("feishu-cb:ou_owner")
        .expect("take session");
    dispatch_manager_callback_turn(
        &service,
        &key,
        &route,
        std::slice::from_ref(&notice),
        Duration::from_millis(50),
    )
    .await;
    assert!(service
        .queue_manager
        .queue_status("feishu-cb:ou_owner")
        .is_empty());
    service.agent_session_manager.return_session(held);

    {
        let mut ext = service.external_cli_config_store.load();
        ext.default_runner_id = "disabled-runner".to_string();
        ext.runners.insert(
            "disabled-runner".to_string(),
            ExternalCliAgentSettings {
                enabled: false,
                adapter: "custom".to_string(),
                instructions: None,
                adapter_config: ExternalCliAdapterConfig::default(),
                inject_bifrost_tools: false,
                skill_paths: Vec::new(),
                delivery_mode: ExternalCliDeliveryMode::FinalReply,
            },
        );
        service.external_cli_config_store.save(ext).unwrap();
        // A configured agent runner wins over the gateway default. Pin this
        // fixture to the disabled runner so it cannot start a local Codex.
        let mut agent = service.agent_config_store.load();
        agent.runner = Some(bifrost_agent::AgentRunnerMode::Custom(
            "disabled-runner".into(),
        ));
        service.agent_config_store.save(&agent).unwrap();
    }
    dispatch_manager_callback_turn(
        &service,
        &key,
        &route,
        std::slice::from_ref(&notice),
        short_wait,
    )
    .await;

    configure_mock_runner(&service, "import sys; sys.stdin.buffer.read(); sys.exit(1)");
    let queued_evt = ImEvent {
        event_id: "evt_cb_q1".to_string(),
        provider_id: provider.id.clone(),
        provider_type: ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: ImEventSource {
            chat_id: Some("oc_cb".to_string()),
            chat_type: Some("p2p".to_string()),
            user_id: Some("ou_owner".to_string()),
            message_id: Some("om_cb_q1".to_string()),
            ..Default::default()
        },
        message: Some(ImEventMessage {
            text: "follow up while callback ran".to_string(),
            root_id: Some("om_card_root".to_string()),
            parent_id: Some("om_card_parent".to_string()),
            reply_to: Some(crate::im_gateway::types::ImMessageReference {
                message_id: Some("om_card_reply".to_string()),
                created_at_ms: None,
                text: None,
            }),
            ..Default::default()
        }),
        received_at: now_ms(),
        raw_digest: None,
    };
    let _ = service.event_store.add(queued_evt);
    let _ = service
        .queue_manager
        .push_queue_with_attachments_and_context(
            "feishu-cb:ou_owner",
            "follow up while callback ran".to_string(),
            Vec::new(),
            Vec::new(),
            Some(crate::im_gateway::queue_manager::QueueItemContext {
                event_id: "evt_cb_q1".to_string(),
                message_id: Some("om_cb_q1".to_string()),
                user_id: Some("ou_owner".to_string()),
                user_name: None,
                group_turn_id: None,
                thread_id: None,
                root_id: None,
                ..Default::default()
            }),
        );
    dispatch_manager_callback_turn(
        &service,
        &key,
        &route,
        std::slice::from_ref(&notice),
        short_wait,
    )
    .await;

    let wx_provider = ImProviderConfig {
        id: "wx-edge".to_string(),
        provider_type: ImProviderType::Weixin,
        display_name: "Weixin Edge".to_string(),
        enabled: true,
        base_url: Some("http://127.0.0.1:1".to_string()),
        app_id: Some("bot@im.bot".to_string()),
        secret_ref: Some("tok".to_string()),
        owner_open_id: Some("owner@im.wechat".to_string()),
        owner_auth_enabled: true,
        non_owner_dm_policy: Default::default(),
        event_connection_enabled: false,
        event_types: Vec::new(),
        agent_config: Some(ImProviderAgentConfig {
            mode: Some(ImProviderAgentMode::Direct),
            ..Default::default()
        }),
        group_thread_auto_follow: None,
        created_at: now,
        updated_at: now,
    };
    service.provider_store.add(wx_provider.clone()).unwrap();
    let wx_event = ImEvent {
        event_id: "evt_wx_edge".to_string(),
        provider_id: wx_provider.id.clone(),
        provider_type: ImProviderType::Weixin,
        event_type: "message.receive".to_string(),
        source: ImEventSource {
            chat_id: Some("owner@im.wechat".to_string()),
            chat_type: Some("p2p".to_string()),
            user_id: Some("owner@im.wechat".to_string()),
            message_id: Some("msg_wx_1".to_string()),
            ..Default::default()
        },
        message: Some(ImEventMessage {
            text: "queued in direct mode".to_string(),
            ..Default::default()
        }),
        received_at: now,
        raw_digest: None,
    };
    let wx_client = service.provider_client(&wx_provider);
    let _ = send_manager_natural_reply_from_work_dir(
        &wx_client,
        &wx_provider,
        &wx_event,
        "weixin natural fallback",
        &service.message_log_store,
        Some(temp.path()),
    )
    .await;

    handle_concurrent_event_during_chat_with_manager(
        &wx_event,
        &wx_provider,
        "direct:wx-edge:other_user",
        &service.queue_manager,
        &wx_client,
        &service.message_log_store,
        &service.agent_session_manager,
        &service.progress_registry,
        &service.agent_config_store,
        &service.provider_store,
        &service.event_store,
        &service.group_context_store,
        &service.external_cli_config_store,
        BusyMessageDefaultMode::Queue,
        None,
    )
    .await;

    let repo = temp.path().join("repo-err");
    std::fs::create_dir_all(&repo).unwrap();
    let git_init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&repo)
        .status()
        .unwrap();
    assert!(git_init.success());
    let _ = std::process::Command::new("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(&repo)
        .status();
    let _ = std::process::Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(&repo)
        .status();
    std::fs::write(repo.join("a.txt"), "hi").unwrap();
    let _ = std::process::Command::new("git")
        .args(["add", "."])
        .current_dir(&repo)
        .status();
    let _ = std::process::Command::new("git")
        .args(["commit", "-q", "-m", "init"])
        .current_dir(&repo)
        .status();
    let ws = temp.path().join("ws-err");
    let created = crate::handlers::im_gateway::manager::worktree::create_managed_worktree(
        &repo,
        &ws,
        "wt_dup_1",
        Some("dup-branch"),
    )
    .unwrap();
    assert!(
        crate::handlers::im_gateway::manager::worktree::create_managed_worktree(
            &repo,
            &ws,
            "wt_dup_2",
            Some("dup-branch"),
        )
        .is_err()
    );
    let bogus_repo = temp.path().join("not-a-repo");
    std::fs::create_dir_all(&bogus_repo).unwrap();
    assert!(
        crate::handlers::im_gateway::manager::worktree::remove_managed_worktree(
            &bogus_repo,
            &ws,
            &created.worktree_path,
        )
        .is_err()
    );
    let _ = crate::handlers::im_gateway::manager::worktree::remove_managed_worktree(
        &repo,
        &ws,
        &created.worktree_path,
    );
}

#[tokio::test(flavor = "current_thread")]
async fn worker_spawn_and_send_support_model_effort_cwd_and_p2p_quoted_task_context() {
    let _guard = env_lock().lock().await;
    std::env::set_var("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");

    let temp = tempfile::tempdir().unwrap();
    let custom_cwd = temp.path().join("custom-repo");
    std::fs::create_dir_all(&custom_cwd).unwrap();
    let (feishu_url, _captured, _feishu_task) = spawn_fake_feishu_server().await;
    let service = Arc::new(ImGatewayService::new(temp.path()));
    let provider = add_feishu_provider(&service, "feishu-me", &feishu_url, None, Some(4));
    configure_mock_runner(
        &service,
        "import json, sys; sys.stdin.buffer.read(); print(json.dumps({'type':'assistant_final','content':'MODEL_EFFORT_OK'}))",
    );
    let (addr, _server_task) = spawn_im_gateway_server(Arc::clone(&service)).await;

    // 1. Spawn rejects invalid model slug & invalid effort level.
    let (st_bad_model, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/spawn",
        Some(json!({
            "prompt": "test",
            "providerId": "feishu-me",
            "model": "bad model with spaces",
            "silent": true,
            "notifyParent": false
        })),
    )
    .await;
    assert_eq!(st_bad_model, 400);

    let (st_bad_effort, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/spawn",
        Some(json!({
            "prompt": "test",
            "providerId": "feishu-me",
            "effort": "bad effort!",
            "silent": true,
            "notifyParent": false
        })),
    )
    .await;
    assert_eq!(st_bad_effort, 400);

    // 2. Spawn accepts model, reasoningEffort (or effort alias), and workDir (or cwd alias).
    let (st_ok, body_ok) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/spawn",
        Some(json!({
            "prompt": "check model and effort",
            "name": "Model Effort Worker",
            "providerId": "feishu-me",
            "model": "gpt-5.4",
            "effort": "HIGH",
            "cwd": custom_cwd.display().to_string(),
            "silent": true,
            "notifyParent": false
        })),
    )
    .await;
    assert_eq!(st_ok, 202, "spawn response: {body_ok}");
    let task_id = body_ok["task"]["taskId"].as_str().unwrap().to_string();
    assert_eq!(body_ok["task"]["model"], "gpt-5.4");
    assert_eq!(body_ok["task"]["reasoningEffort"], "high");
    assert_eq!(body_ok["task"]["workDir"], custom_cwd.display().to_string());

    // Wait for completion so we can test `send` with model/effort override.
    for _ in 0..80 {
        if let Ok(Some(t)) = service.manager_store.get_task(&task_id) {
            if t.status == ManagerTaskStatus::Completed {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let (st_send_bad, _) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{task_id}/send"),
        Some(json!({
            "message": "follow up",
            "model": "bad model!!"
        })),
    )
    .await;
    assert_eq!(st_send_bad, 400);

    let (st_send_ok, body_send) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{task_id}/send"),
        Some(json!({
            "message": "follow up with claude model",
            "model": "claude-sonnet-4-6",
            "effort": "xhigh"
        })),
    )
    .await;
    assert_eq!(st_send_ok, 202, "send response: {body_send}");
    assert_eq!(body_send["task"]["model"], "claude-sonnet-4-6");
    assert_eq!(body_send["task"]["reasoningEffort"], "xhigh");

    // 3. Feishu p2p quoted message resolves local log content + extracts `wt_*` task ID into structured prompt & priority task!
    let _ = service.message_log_store.add(ImMessageLog {
        id: uuid_short(),
        provider_id: provider.id.clone(),
        direction: MessageDirection::Outbound,
        status: MessageStatus::Success,
        timestamp: now_ms(),
        target_id: Some("oc_me".to_string()),
        target_name: Some("Manager Reply".to_string()),
        message_id: Some("om_prev_summary_1".to_string()),
        msg_type: Some("post".to_string()),
        content_preview: Some(format!("任务 {task_id} 已完成")),
        content: Some(format!("任务 {task_id} 已完成，改动在 custom-repo")),
        trigger: Some("agent_manager".to_string()),
        error: None,
        sender_open_id: None,
        event_id: None,
        reaction_added: None,
    });
    let quote_event = ImEvent {
        event_id: "evt_quote_1".to_string(),
        provider_id: provider.id.clone(),
        provider_type: ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: ImEventSource {
            chat_id: Some("oc_me".to_string()),
            chat_type: Some("p2p".to_string()),
            user_id: Some("ou_owner".to_string()),
            message_id: Some("om_curr_quote_2".to_string()),
            ..Default::default()
        },
        message: Some(ImEventMessage {
            text: "帮我继续改这个任务的单测".to_string(),
            parent_id: Some("om_prev_summary_1".to_string()),
            ..Default::default()
        }),
        received_at: now_ms(),
        raw_digest: None,
    };
    let mctx = EventLoopManagerContext {
        data_dir: temp.path().to_path_buf(),
        proxy_port: Some(19900),
        manager_store: Arc::clone(&service.manager_store),
        service: Some(Arc::clone(&service)),
    };
    let (formatted, priority_id, resources) = resolve_p2p_quoted_message_and_tasks(
        &service.provider_client(&provider),
        &provider,
        &quote_event,
        &service.message_log_store,
        Some(&mctx),
        None,
    )
    .await;
    assert_eq!(priority_id.as_deref(), Some(task_id.as_str()));
    assert!(resources.is_none());
    assert!(formatted.contains("- Message ID: om_prev_summary_1"));
    assert!(formatted.contains(&task_id));
    assert!(formatted.contains("Related Worker Tasks:"));
    assert!(formatted.contains("claude-sonnet-4-6"));
    assert!(formatted.contains("帮我继续改这个任务的单测"));
}

#[tokio::test(flavor = "current_thread")]
async fn feishu_choice_card_patches_in_place_and_uir_answer_resumes_without_new_reply() {
    use http_body_util::{BodyExt, Full};
    use hyper::body::{Bytes, Incoming};
    use hyper::service::service_fn;
    use hyper::{Request, Response, StatusCode};
    use hyper_util::rt::TokioIo;

    let _guard = env_lock().lock().await;
    std::env::set_var("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");

    let calls: Arc<std::sync::Mutex<Vec<(String, String, serde_json::Value)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let calls_srv = Arc::clone(&calls);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let base_url = format!("http://127.0.0.1:{port}/open-apis");
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let calls = Arc::clone(&calls_srv);
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let svc = service_fn(move |req: Request<Incoming>| {
                    let calls = Arc::clone(&calls);
                    async move {
                        let method = req.method().as_str().to_string();
                        let path = req.uri().path().to_string();
                        let bytes = req.into_body().collect().await.unwrap().to_bytes();
                        if path.contains("tenant_access_token") {
                            return Ok::<_, hyper::Error>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .body(Full::new(Bytes::from_static(
                                        br#"{"code":0,"tenant_access_token":"tok","expire":7200}"#,
                                    )))
                                    .unwrap(),
                            );
                        }
                        let body = serde_json::from_slice::<serde_json::Value>(&bytes)
                            .unwrap_or_else(|_| json!({}));
                        calls
                            .lock()
                            .unwrap()
                            .push((method.clone(), path.clone(), body));
                        Ok(Response::builder()
                            .status(StatusCode::OK)
                            .body(Full::new(Bytes::from_static(
                                br#"{"code":0,"data":{"message_id":"om_choice_card_77"}}"#,
                            )))
                            .unwrap())
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(io, svc)
                    .await;
            });
        }
    });

    let temp = tempfile::tempdir().unwrap();
    let service = Arc::new(ImGatewayService::new(temp.path()));
    let provider = add_feishu_provider(&service, "feishu-uir", &base_url, None, Some(4));
    let client = service.provider_client(&provider);

    // 1. Validate `/uir_answer` command parser & card-action whitelist.
    assert!(
        crate::im_gateway::feishu::card_action::is_allowed_choice_command(
            "/uir_answer uir_abc123 0"
        )
    );
    assert!(
        !crate::im_gateway::feishu::card_action::is_allowed_choice_command("/uir_answer ../bad 0")
    );
    assert_eq!(
        parse_uir_answer_command("/uir_answer uir_abc123 1"),
        Some(("uir_abc123".to_string(), 1))
    );
    assert_eq!(parse_uir_answer_command("/uir_answer uir_abc123 99"), None);

    // 2. Send native AskUserQuestion Choice Card -> registers pending entry and sends interactive card.
    let prompt = crate::im_gateway::external_cli::AppServerUserInputPrompt {
        prompt_id: "uir_test_77".to_string(),
        question_id: "q_1".to_string(),
        header: Some("删除范围".to_string()),
        question: "请确认要删除哪一组技能？".to_string(),
        options: vec![
            crate::im_gateway::external_cli::AppServerUserInputOption {
                label: "只删工作流技能".to_string(),
                description: Some("保留办公与文档技能".to_string()),
            },
            crate::im_gateway::external_cli::AppServerUserInputOption {
                label: "全部删除".to_string(),
                description: None,
            },
        ],
    };
    let card_id = send_user_input_choice_card(
        &client,
        &provider,
        "oc_uir",
        "p2p",
        "ou_owner",
        "feishu-uir:ou_owner",
        None,
        None,
        None,
        false,
        &prompt,
        &service.message_log_store,
    )
    .await
    .expect("choice card sent");
    assert_eq!(card_id, "om_choice_card_77");

    // 3. Clicking the Choice Card updates the card in-place via PATCH without posting a new message!
    let posts_before = calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(m, p, _)| m == "POST" && p.contains("/im/v1/messages"))
        .count();
    let click_event = ImEvent {
        event_id: "evt_uir_click".to_string(),
        provider_id: provider.id.clone(),
        provider_type: ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: ImEventSource {
            chat_id: Some("oc_uir".to_string()),
            chat_type: Some("p2p".to_string()),
            user_id: Some("ou_owner".to_string()),
            message_id: None,
            ..Default::default()
        },
        message: Some(ImEventMessage {
            text: "/uir_answer uir_test_77 0".to_string(),
            raw_type: Some("interactive_callback".to_string()),
            parent_id: Some("om_choice_card_77".to_string()),
            ..Default::default()
        }),
        received_at: now_ms(),
        raw_digest: None,
    };
    let entry = take_pending_user_input("uir_test_77").expect("registered entry");
    patch_choice_card_settled_or_reply(
        &client,
        &provider,
        &click_event,
        entry.card_message_id.as_deref(),
        &entry.card_markdown,
        &entry.options[0],
        "fallback",
        &service.message_log_store,
    )
    .await;

    // 4. Generic interactive callback reply (e.g. /model, /effort) also patches card in-place!
    send_agent_reply(
        &client,
        &provider,
        &click_event,
        "已将模型切换为 `gpt-5.4`",
        &service.message_log_store,
    )
    .await;

    {
        let recorded = calls.lock().unwrap();
        let posts_after = recorded
            .iter()
            .filter(|(m, p, _)| m == "POST" && p.contains("/im/v1/messages"))
            .count();
        let patches: Vec<_> = recorded
            .iter()
            .filter(|(m, p, _)| m == "PATCH" && p.ends_with("/im/v1/messages/om_choice_card_77"))
            .collect();
        assert_eq!(
            posts_before, posts_after,
            "Interactive card clicks must update the card in-place instead of sending a new chat message"
        );
        assert_eq!(
            patches.len(),
            2,
            "expected 2 in-place PATCH updates: {patches:?}"
        );
        let settled_content = patches[0].2["content"].as_str().unwrap_or_default();
        assert!(settled_content.contains("已选择：**只删工作流技能**"));
        assert!(!settled_content.contains("select_static"));
    }

    // 5. Reproduce auxiliary-worker `/manager_choice` (service: None, proxy_port: Some(port))
    // on an idle NeedsInput worker: must forward to HTTP /answer, relaunch worker to Completed,
    // and patch the Choice Card in-place without leaving a zombie `running` task!
    configure_mock_runner(
        &service,
        "import json, sys; prompt = sys.stdin.buffer.read().decode('utf-8', errors='replace'); print(json.dumps({'type':'assistant_final','content':'RELAUNCHED_WITH:' + prompt.strip()[-20:]}))",
    );
    let (mgr_addr, _mgr_srv) = spawn_im_gateway_server(Arc::clone(&service)).await;
    let now = now_ms();
    service
        .manager_store
        .create_task(&ManagerTask {
            task_id: "wt_relaunch_b".to_string(),
            provider_id: provider.id.clone(),
            parent_session_key: "feishu-uir:ou_owner".to_string(),
            worker_session_key: "mgr-worker:feishu-uir:wt_relaunch_b".to_string(),
            name: "Idle Choice Worker".to_string(),
            role: ManagerTaskRole::Worker,
            depth: 1,
            runner_id: "mock-mgr".to_string(),
            adapter: "mock".to_string(),
            model: None,
            reasoning_effort: None,
            prompt: "initial".to_string(),
            work_dir: temp.path().display().to_string(),
            source_repo_dir: None,
            worktree_path: None,
            worktree_branch: None,
            device_selector: None,
            device_name: None,
            remote_call_id: None,
            status: ManagerTaskStatus::NeedsInput,
            im_receive_id_type: Some("chat_id".to_string()),
            im_receive_id: Some("oc_uir".to_string()),
            im_reply_to_message_id: None,
            im_reply_in_thread: false,
            im_thread_id: None,
            progress_card_message_id: None,
            show_progress_card: false,
            notify_parent: false,
            pending_question: Some(crate::im_gateway::PendingWorkerQuestion {
                input_prompt_id: None,
                question: "Pick A or B?".to_string(),
                options: vec!["A".to_string(), "B".to_string()],
                choice_card_message_id: Some("om_idle_choice_card".to_string()),
                created_at: now,
            }),
            latest_run_id: None,
            summary: None,
            error: None,
            last_event_summary: None,
            adopted_external_session_id: None,
            created_at: now,
            updated_at: now,
            started_at: Some(now),
            finished_at: None,
        })
        .unwrap();

    let (ev_tx, ev_rx) = tokio::sync::mpsc::unbounded_channel();
    let loop_handle = tokio::spawn(run_event_loop_with_options(
        ev_rx,
        service.provider_client(&provider),
        provider.clone(),
        Arc::clone(&service.event_store),
        Arc::clone(&service.message_log_store),
        Arc::clone(&service.group_context_store),
        Arc::clone(&service.feishu_group_permission_store),
        Arc::clone(&service.route_store),
        Arc::clone(&service.provider_store),
        Arc::clone(&service.agent_config_store),
        Arc::clone(&service.schedule_store),
        Arc::clone(&service.scheduler),
        Arc::clone(&service.target_store),
        Arc::clone(&service.connection_manager),
        Arc::clone(&service.agent_session_manager),
        Arc::clone(&service.external_cli_config_store),
        Arc::clone(&service.queue_manager),
        Arc::clone(&service.progress_registry),
        EventLoopOptions {
            send_online_notification: false,
            manager_context: Some(EventLoopManagerContext {
                data_dir: temp.path().to_path_buf(),
                proxy_port: Some(mgr_addr.port()),
                manager_store: Arc::clone(&service.manager_store),
                service: None,
            }),
            owner_approval: None,
            thread_triage_evaluator: None,
        },
    ));
    ev_tx
        .send(ImEvent {
            event_id: "evt_relaunch_b".to_string(),
            provider_id: provider.id.clone(),
            provider_type: ImProviderType::Feishu,
            event_type: "message.receive".to_string(),
            source: ImEventSource {
                chat_id: Some("oc_uir".to_string()),
                chat_type: Some("p2p".to_string()),
                user_id: Some("ou_owner".to_string()),
                message_id: None,
                ..Default::default()
            },
            message: Some(ImEventMessage {
                text: "/manager_choice wt_relaunch_b 1".to_string(),
                raw_type: Some("interactive_callback".to_string()),
                parent_id: Some("om_idle_choice_card".to_string()),
                ..Default::default()
            }),
            received_at: now_ms(),
            raw_digest: None,
        })
        .unwrap();
    drop(ev_tx);
    tokio::time::timeout(Duration::from_secs(10), loop_handle)
        .await
        .expect("aux-worker event loop finished")
        .expect("aux-worker event loop ok");

    let mut final_task = None;
    for _ in 0..80 {
        if let Ok(Some(t)) = service.manager_store.get_task("wt_relaunch_b") {
            if t.status == ManagerTaskStatus::Completed {
                final_task = Some(t);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let final_task = final_task.expect("idle NeedsInput worker must relaunch and reach Completed");
    assert!(final_task.pending_question.is_none());
    assert!(
        final_task
            .summary
            .as_deref()
            .unwrap_or_default()
            .contains("RELAUNCHED_WITH:"),
        "expected relaunched output, got {:?}",
        final_task.summary
    );
    let card_patched = calls.lock().unwrap().iter().any(|(m, p, b)| {
        m == "PATCH"
            && p.ends_with("/im/v1/messages/om_idle_choice_card")
            && b["content"]
                .as_str()
                .unwrap_or_default()
                .contains("已选择：**B**")
    });
    assert!(
        card_patched,
        "Choice Card om_idle_choice_card must be patched in-place with selected choice B"
    );
}

#[tokio::test]
async fn worker_callback_survives_turn_end_clear_session_and_cross_process_active_runner() {
    let _guard = env_lock().lock().await;
    std::env::set_var("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
    let temp = tempfile::tempdir().expect("tempdir");
    let (feishu_base, captured, _feishu_srv) = spawn_fake_feishu_server().await;
    let service = Arc::new(ImGatewayService::new(temp.path()));

    let provider = ImProviderConfig {
        id: "feishu-zero-loss".to_string(),
        provider_type: ImProviderType::Feishu,
        display_name: "Feishu Zero Loss".to_string(),
        enabled: true,
        base_url: Some(feishu_base),
        app_id: Some("cli_zero_loss".to_string()),
        secret_ref: Some("sec_zero_loss".to_string()),
        owner_open_id: Some("ou_owner".to_string()),
        owner_auth_enabled: true,
        non_owner_dm_policy: Default::default(),
        event_connection_enabled: false,
        event_types: Vec::new(),
        agent_config: Some(ImProviderAgentConfig {
            mode: Some(ImProviderAgentMode::Manager),
            ..Default::default()
        }),
        group_thread_auto_follow: None,
        created_at: now_ms(),
        updated_at: now_ms(),
    };
    service.provider_store.add(provider.clone()).unwrap();
    configure_mock_runner(
        &service,
        "import sys; msg = sys.stdin.buffer.read().decode('utf-8', errors='replace'); print('MANAGER_SYNCED:' + ('wt_sync1' if 'wt_sync1' in msg else 'other'))",
    );

    let session_key = "feishu-zero-loss:ou_owner";
    let task = ManagerTask {
        task_id: "wt_sync1".to_string(),
        provider_id: provider.id.clone(),
        parent_session_key: session_key.to_string(),
        worker_session_key: format!("{WORKER_SESSION_KEY_PREFIX}feishu-zero-loss:wt_sync1"),
        name: "Zero Loss Task".to_string(),
        role: ManagerTaskRole::Worker,
        depth: 1,
        runner_id: "mock".to_string(),
        adapter: "custom".to_string(),
        model: None,
        reasoning_effort: None,
        prompt: "p".to_string(),
        work_dir: temp.path().display().to_string(),
        source_repo_dir: None,
        worktree_path: None,
        worktree_branch: None,
        device_selector: None,
        device_name: None,
        remote_call_id: None,
        status: ManagerTaskStatus::Completed,
        im_receive_id_type: Some("chat_id".to_string()),
        im_receive_id: Some("oc_zero_loss".to_string()),
        im_reply_to_message_id: None,
        im_reply_in_thread: false,
        im_thread_id: None,
        progress_card_message_id: None,
        show_progress_card: false,
        notify_parent: true,
        pending_question: None,
        latest_run_id: None,
        summary: Some("All checks passed".to_string()),
        error: None,
        last_event_summary: Some("Completed".to_string()),
        adopted_external_session_id: None,
        created_at: now_ms(),
        updated_at: now_ms(),
        started_at: Some(now_ms()),
        finished_at: Some(now_ms()),
    };
    service.manager_store.create_task(&task).unwrap();

    // Simulate BOTH an active in-process Manager session AND a cross-process active runner.
    let held_session = service
        .agent_session_manager
        .try_take_session(session_key)
        .expect("hold manager session");
    let _busy_tx = crate::im_gateway::external_cli::test_mark_worker_session_queued(session_key);
    assert!(crate::im_gateway::external_cli::is_worker_session_active(
        session_key
    ));

    std::env::set_var("BIFROST_MANAGER_CALLBACK_DEBOUNCE_MS", "30");
    service
        .manager_callbacks
        .enqueue_task_event(Arc::clone(&service), &task)
        .await;

    // Wait past debounce while Manager turn is still active: callback MUST NOT fire early
    // or touch `queue_manager`.
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        captured
            .lock()
            .iter()
            .all(|(p, _)| !p.ends_with("/im/v1/messages")),
        "callback must wait while Manager session/runner is active"
    );

    // Simulate turn-end `clear_session()` right before `return_session` (the old race that
    // wiped queued callbacks) AND clear the cross-process runner lock.
    service.queue_manager.clear_session(session_key);
    service.agent_session_manager.return_session(held_session);
    crate::im_gateway::external_cli::test_clear_worker_session_queued(session_key);

    // Callback must now execute cleanly and deliver Manager's reply to Feishu!
    let mut delivered = false;
    for _ in 0..200 {
        if captured.lock().iter().any(|(path, body)| {
            path.ends_with("/im/v1/messages")
                && body["content"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("MANAGER_SYNCED:wt_sync1")
        }) {
            delivered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    std::env::remove_var("BIFROST_MANAGER_CALLBACK_DEBOUNCE_MS");
    assert!(
        delivered,
        "Worker callback must not be lost after turn-end clear_session and must sync to Manager once idle"
    );
}

#[tokio::test]
async fn worker_send_defaults_to_steer_supports_queue_mode_and_full_lifecycle() {
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().expect("tempdir");
    let service = Arc::new(ImGatewayService::new(temp.path()));
    let provider = ImProviderConfig {
        id: "feishu-life".to_string(),
        provider_type: ImProviderType::Feishu,
        display_name: "Feishu Lifecycle".to_string(),
        enabled: true,
        base_url: None,
        app_id: None,
        secret_ref: None,
        owner_open_id: Some("ou_owner".to_string()),
        owner_auth_enabled: true,
        non_owner_dm_policy: Default::default(),
        event_connection_enabled: false,
        event_types: Vec::new(),
        agent_config: Some(ImProviderAgentConfig {
            mode: Some(ImProviderAgentMode::Manager),
            ..Default::default()
        }),
        group_thread_auto_follow: None,
        created_at: now_ms(),
        updated_at: now_ms(),
    };
    service.provider_store.add(provider.clone()).unwrap();
    // Hold slow turns until the test observes the queue or stops the task.
    // Fixed sleeps race with the HTTP requests on a loaded test host.
    let release = temp.path().join("release-initial-turn");
    configure_mock_runner(
        &service,
        &format!(
            r#"import pathlib, sys, time
msg = sys.stdin.buffer.read().decode('utf-8', errors='replace')
release = pathlib.Path({})
if 'SLOW_TURN' in msg:
    deadline = time.monotonic() + 30
    while 'SLOW_TURN to stop' in msg or not release.exists():
        if time.monotonic() >= deadline:
            raise TimeoutError("test did not release the worker")
        time.sleep(0.02)
print('OUT:' + msg.strip().splitlines()[-1])"#,
            json!(release)
        ),
    );

    let (addr, _srv) = spawn_im_gateway_server(Arc::clone(&service)).await;
    let work_dir = temp.path().display().to_string();

    // 1. Spawn a slow worker task.
    let (status, spawned) = http_json(
        addr,
        "POST",
        "/_bifrost/api/im-gateway/manager/tasks/spawn",
        Some(json!({
            "prompt": "SLOW_TURN initial",
            "name": "Queue & Lifecycle Worker",
            "providerId": "feishu-life",
            "workDir": work_dir,
            "silent": true,
            "notifyParent": false
        })),
    )
    .await;
    assert_eq!(status, 202);
    let task_id = spawned["task"]["taskId"].as_str().unwrap().to_string();

    // 2. Default `send` (mode omitted => steer) while running on non-steerable custom runner
    // must return 409 Conflict with a `--mode queue` hint (confirming default is Steer, not Queue).
    let (steer_status, steer_body) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/manager/tasks/{task_id}/send"),
        Some(json!({ "message": "try steer" })),
    )
    .await;
    assert_eq!(steer_status, 409);
    assert!(steer_body["error"]
        .as_str()
        .unwrap_or_default()
        .contains("--mode queue"));

    // 3. Explicit `mode: "queue"` while running enqueues the follow-up and runs it automatically
    // as soon as the initial turn finishes!
    let (q_status, q_body) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/manager/tasks/{task_id}/send"),
        Some(json!({
            "message": "QUEUED_SECOND_TURN",
            "mode": "queue",
            "model": "gpt-5.4",
            "reasoningEffort": "high"
        })),
    )
    .await;
    assert_eq!(q_status, 202);
    assert_eq!(q_body["delivery"], "queued");
    assert_eq!(q_body["queuePosition"], 1);

    let (get_status, get_body) = http_json(
        addr,
        "GET",
        &format!("/_bifrost/api/im-gateway/manager/tasks/{task_id}"),
        None,
    )
    .await;
    assert_eq!(get_status, 200);
    assert_eq!(get_body["queuedFollowUpCount"], 1);

    std::fs::write(&release, b"ready").unwrap();

    // Wait for both turns to complete sequentially.
    let mut completed = None;
    for _ in 0..200 {
        let (_, body) = http_json(
            addr,
            "GET",
            &format!("/_bifrost/api/im-gateway/manager/tasks/{task_id}"),
            None,
        )
        .await;
        if body["task"]["status"] == "completed" {
            completed = Some(body["task"].clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let completed = completed.expect("queued follow-up turn must run and complete");
    assert!(
        completed["summary"]
            .as_str()
            .unwrap_or_default()
            .contains("QUEUED_SECOND_TURN"),
        "expected queued follow-up summary, got {:?}",
        completed["summary"]
    );
    assert_eq!(completed["model"], "gpt-5.4");
    assert_eq!(completed["reasoningEffort"], "high");

    // 4. Retry finished worker via POST /tasks/{id}/retry.
    let (retry_status, retry_body) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/manager/tasks/{task_id}/retry"),
        Some(json!({ "prompt": "RETRIED_TURN_OK" })),
    )
    .await;
    assert_eq!(retry_status, 202);
    assert_eq!(retry_body["delivery"], "retried");

    let mut retried_done = false;
    for _ in 0..150 {
        let (_, body) = http_json(
            addr,
            "GET",
            &format!("/_bifrost/api/im-gateway/manager/tasks/{task_id}"),
            None,
        )
        .await;
        if body["task"]["status"] == "completed"
            && body["task"]["summary"]
                .as_str()
                .unwrap_or_default()
                .contains("RETRIED_TURN_OK")
        {
            retried_done = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        retried_done,
        "retried worker must complete with new summary"
    );

    // 5. Stop clears queued follow-ups on a running worker.
    let (_, spawned2) = http_json(
        addr,
        "POST",
        "/_bifrost/api/im-gateway/manager/tasks/spawn",
        Some(json!({
            "prompt": "SLOW_TURN to stop",
            "name": "Stoppable Worker",
            "providerId": "feishu-life",
            "workDir": work_dir,
            "silent": true,
            "notifyParent": false
        })),
    )
    .await;
    let task2_id = spawned2["task"]["taskId"].as_str().unwrap().to_string();
    let (q2_status, _) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/manager/tasks/{task2_id}/send"),
        Some(json!({ "message": "SHOULD_NOT_RUN", "mode": "queue" })),
    )
    .await;
    assert_eq!(q2_status, 202);

    // Deleting an active task without force must return 409 Conflict.
    let (del_conflict, _) = http_json(
        addr,
        "DELETE",
        &format!("/_bifrost/api/im-gateway/manager/tasks/{task2_id}"),
        None,
    )
    .await;
    assert_eq!(del_conflict, 409);

    let (stop_status, stop_body) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/manager/tasks/{task2_id}/stop"),
        Some(json!({})),
    )
    .await;
    assert_eq!(stop_status, 200);
    assert_eq!(stop_body["clearedQueuedCount"], 1);
    assert_eq!(stop_body["task"]["status"], "stopped");

    // 6. Batch archive all finished tasks, then physically delete one.
    let (batch_status, batch_body) = http_json(
        addr,
        "POST",
        "/_bifrost/api/im-gateway/manager/tasks/archive-finished",
        Some(json!({ "providerId": "feishu-life" })),
    )
    .await;
    assert_eq!(batch_status, 200);
    assert_eq!(batch_body["archivedCount"], 2);

    let (del_status, del_body) = http_json(
        addr,
        "DELETE",
        &format!("/_bifrost/api/im-gateway/manager/tasks/{task_id}"),
        None,
    )
    .await;
    assert_eq!(del_status, 200);
    assert_eq!(del_body["success"], true);
    let (after_del_status, _) = http_json(
        addr,
        "GET",
        &format!("/_bifrost/api/im-gateway/manager/tasks/{task_id}"),
        None,
    )
    .await;
    assert_eq!(after_del_status, 404);
}

#[tokio::test]
async fn feishu_doc_and_base_comment_mention_end_to_end_receive_hydrate_and_reply() {
    use crate::im_gateway::feishu::{normalize_feishu_event, DOC_COMMENT_NOTICE_EVENT_TYPE};

    let _guard = env_lock().lock().await;
    std::env::set_var("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");

    // 1. Verify raw `drive.notice.comment_add_v1` normalization for both docx (nested notice_meta)
    // and bitable/Base (top-level file_token + notice_meta.is_mentioned).
    let raw_docx = json!({
        "schema": "2.0",
        "header": {
            "event_id": "ev_doc_comment_1",
            "event_type": "drive.notice.comment_add_v1",
            "create_time": "1798116991000"
        },
        "event": {
            "comment_id": "7722853629824093424",
            "reply_id": "7722853672702479600",
            "file_token": "SHxgd1WADoS5CVxMUccczTnLnfg",
            "file_type": "docx",
            "notice_meta": {
                "notice_type": "add_reply",
                "is_mentioned": false,
                "from_user_type": "user",
                "from_user_id": { "open_id": "ou_human_1" },
                "to_user_id": { "open_id": "ou_bot_self" }
            }
        }
    });
    let mut docx_event = normalize_feishu_event(&raw_docx, "feishu-doc").expect("normalize docx");
    assert_eq!(docx_event.event_type, DOC_COMMENT_NOTICE_EVENT_TYPE);
    assert_eq!(docx_event.source.chat_type.as_deref(), Some("doc_comment"));

    let raw_base = json!({
        "schema": "2.0",
        "header": {
            "event_id": "ev_base_comment_1",
            "event_type": "drive.notice.comment_add_v1"
        },
        "event": {
            "comment_id": "cmt_base_1",
            "reply_id": "rep_base_1",
            "is_mentioned": true,
            "notice_meta": {
                "file_token": "basenBaseToken123",
                "file_type": "bitable",
                "notice_type": "add_comment",
                "from_user_type": "user",
                "from_user_id": { "open_id": "ou_human_1" },
                "to_user_id": { "open_id": "ou_bot_self" }
            }
        }
    });
    let base_event = normalize_feishu_event(&raw_base, "feishu-doc").expect("normalize bitable");
    assert_eq!(
        base_event
            .message
            .as_ref()
            .and_then(|m| m.doc_comment.as_ref())
            .map(|c| (c.file_type.as_str(), c.is_mentioned)),
        Some(("bitable", true))
    );

    // 2. Spin up a mock Feishu Drive Comment server covering subscription, batch_query, reply,
    // and full-document 1069302 fallback.
    let calls: Arc<std::sync::Mutex<Vec<(String, String, Value)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let calls_srv = Arc::clone(&calls);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let feishu_addr = listener.local_addr().unwrap();
    let _srv = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let calls_conn = Arc::clone(&calls_srv);
            tokio::spawn(async move {
                let svc = service_fn(move |req: Request<Incoming>| {
                    let calls_req = Arc::clone(&calls_conn);
                    async move {
                        let method = req.method().as_str().to_string();
                        let path_and_query = req
                            .uri()
                            .path_and_query()
                            .map(|pq| pq.as_str().to_string())
                            .unwrap_or_else(|| req.uri().path().to_string());
                        let bytes = req
                            .into_body()
                            .collect()
                            .await
                            .map(|c| c.to_bytes())
                            .unwrap_or_default();
                        let payload: Value =
                            serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
                        calls_req.lock().unwrap().push((
                            method.clone(),
                            path_and_query.clone(),
                            payload,
                        ));

                        let body = if path_and_query.contains("/auth/v3/tenant_access_token") {
                            json!({"code": 0, "tenant_access_token": "tok_doc", "expire": 7200})
                        } else if path_and_query.contains("/bot/v3/info") {
                            json!({"code": 0, "bot": {"open_id": "ou_bot_self", "app_name": "BifrostBot"}})
                        } else if path_and_query.contains("/drive/v1/user/subscription") {
                            json!({"code": 0, "msg": "success"})
                        } else if path_and_query.contains("/comments/batch_query") {
                            json!({
                                "code": 0,
                                "data": {
                                    "items": [{
                                        "comment_id": "7722853629824093424",
                                        "user_id": "ou_human_1",
                                        "is_whole": false,
                                        "is_solved": false,
                                        "quote": "新引擎命名为 Lean",
                                        "reply_list": {
                                            "replies": [
                                                {
                                                    "reply_id": "7722853629845048531",
                                                    "user_id": "ou_human_1",
                                                    "content": { "elements": [{ "type": "person", "person": { "user_id": "ou_bot_self" } }] }
                                                },
                                                {
                                                    "reply_id": "7722853672702479600",
                                                    "user_id": "ou_human_1",
                                                    "content": { "elements": [{ "type": "text_run", "text_run": { "text": "你看看这个文档" } }] }
                                                }
                                            ]
                                        }
                                    }]
                                }
                            })
                        } else if path_and_query.contains("/comments/cmt_whole/replies") {
                            json!({"code": 1069302, "msg": "whole comment cannot reply"})
                        } else if path_and_query.contains("/replies") {
                            json!({"code": 0, "data": {"reply_id": "rep_bot_1"}})
                        } else {
                            json!({"code": 0, "data": {"comment_id": "cmt_bot_whole_1"}})
                        };
                        Ok::<_, std::convert::Infallible>(
                            Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(body.to_string())))
                                .unwrap(),
                        )
                    }
                });
                let _ = http1::Builder::new()
                    .keep_alive(false)
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });

    let temp = tempfile::tempdir().expect("tempdir");
    let service = Arc::new(ImGatewayService::new(temp.path()));
    let provider = ImProviderConfig {
        id: "feishu-doc".to_string(),
        provider_type: ImProviderType::Feishu,
        display_name: "Feishu Doc".to_string(),
        enabled: true,
        base_url: Some(format!("http://{feishu_addr}/open-apis")),
        app_id: Some("cli_doc".to_string()),
        secret_ref: Some("sec_doc".to_string()),
        owner_open_id: Some("ou_human_1".to_string()),
        owner_auth_enabled: true,
        non_owner_dm_policy: Default::default(),
        event_connection_enabled: false,
        event_types: Vec::new(),
        agent_config: Some(ImProviderAgentConfig {
            mode: Some(ImProviderAgentMode::Manager),
            ..Default::default()
        }),
        group_thread_auto_follow: None,
        created_at: now_ms(),
        updated_at: now_ms(),
    };
    service.provider_store.add(provider.clone()).unwrap();
    let client = service.provider_client(&provider);
    let feishu = client.feishu().expect("feishu client");

    // Verify startup subscription API.
    feishu
        .subscribe_drive_comment_notices(&provider)
        .await
        .expect("subscribe drive.notice.comment_add_v1");

    // Verify bot-self-loop protection drops bot-authored comment notices.
    let mut self_event = docx_event.clone();
    self_event.source.user_id = Some("ou_bot_self".to_string());
    assert!(
        prepare_feishu_doc_comment_dispatch(&client, &provider, &mut self_event)
            .await
            .is_none()
    );

    // Verify follow-up reply in a thread where @bot appeared in reply #1 triggers hydration
    // AND routes Owner's Manager-mode doc comment into an isolated per-conversation session by default!
    let dispatch = prepare_feishu_doc_comment_dispatch(&client, &provider, &mut docx_event)
        .await
        .expect("follow-up reply in @bot comment thread must trigger");
    assert_eq!(
        dispatch.session_key,
        "im:feishu-doc:doc:SHxgd1WADoS5CVxMUccczTnLnfg:7722853629824093424"
    );

    // Non-owner doc comment with owner_auth_enabled MUST remain isolated from Owner's Manager session.
    let mut non_owner_doc_event = docx_event.clone();
    non_owner_doc_event.source.user_id = Some("ou_guest_commenter".to_string());
    let non_owner_dispatch =
        prepare_feishu_doc_comment_dispatch(&client, &provider, &mut non_owner_doc_event)
            .await
            .expect("non-owner doc comment still hydrates");
    assert_eq!(
        non_owner_dispatch.session_key,
        "im:feishu-doc:doc:docx:SHxgd1WADoS5CVxMUccczTnLnfg:7722853629824093424"
    );
    assert!(dispatch.message_text.contains("新引擎命名为 Lean"));
    assert!(dispatch.message_text.contains("你看看这个文档"));

    // Verify Manager natural reply writes directly back to the exact comment thread!
    let reply_id = send_manager_natural_reply_from_work_dir(
        &client,
        &provider,
        &docx_event,
        "已看完 Lean 流程引擎章节，整体结构清晰。",
        &service.message_log_store,
        None,
    )
    .await;
    assert_eq!(reply_id.as_deref(), Some("rep_bot_1"));
    assert!(calls.lock().unwrap().iter().any(|(m, p, b)| {
        m == "POST"
            && p.contains(
                "/drive/v1/files/SHxgd1WADoS5CVxMUccczTnLnfg/comments/7722853629824093424/replies",
            )
            && p.contains("file_type=docx")
            && b["content"]["elements"][0]["text_run"]["text"]
                == "已看完 Lean 流程引擎章节，整体结构清晰。"
    }));

    // Verify full-document comment (1069302) falls back to creating a new comment on bitable/docx!
    let fallback_res = feishu
        .reply_drive_comment(
            &provider,
            "basenBaseToken123",
            "bitable",
            "cmt_whole",
            "多维表格全文评论回复",
            false,
        )
        .await
        .expect("1069302 fallback");
    assert_eq!(fallback_res.message_id.as_deref(), Some("cmt_bot_whole_1"));

    // Verify direct is_whole=true skips /replies and posts to /comments directly,
    // plus send_agent_reply routes doc_comment events directly to Drive Comment API
    // and outbound context includes doc_comment instructions.
    let direct_whole = feishu
        .reply_drive_comment(
            &provider,
            "SHxgd1WADoS5CVxMUccczTnLnfg",
            "docx",
            "cmt_whole_direct",
            "全文评论直发",
            true,
        )
        .await
        .expect("is_whole direct comment");
    assert_eq!(direct_whole.message_id.as_deref(), Some("cmt_bot_whole_1"));

    let outbound_ctx =
        build_im_agent_outbound_context_with_manager(&client, &provider, &docx_event, None);
    assert!(outbound_ctx.contains("Conversation kind: doc_comment"));
    assert!(outbound_ctx.contains("Document Comment Thread Context"));
    assert!(outbound_ctx.contains("SHxgd1WADoS5CVxMUccczTnLnfg"));

    send_agent_reply(
        &client,
        &provider,
        &docx_event,
        "普通回复也走评论线程",
        &service.message_log_store,
    )
    .await;

    // Verify sender_type="bot" loop guard drops bot-authored doc comment notices.
    let mut bot_type_event = docx_event.clone();
    bot_type_event.source.sender_type = Some("bot".to_string());
    assert!(
        prepare_feishu_doc_comment_dispatch(&client, &provider, &mut bot_type_event)
            .await
            .is_none()
    );

    // Verify doc comment event loop runs end-to-end through run_event_loop_with_options!
    configure_mock_runner(
        &service,
        "import sys; msg = sys.stdin.buffer.read().decode('utf-8', errors='replace'); print('DOC_REPLY_OK:' + ('Lean' if 'Lean' in msg else 'none'))",
    );
    let (ev_tx, ev_rx) = mpsc::unbounded_channel();
    let loop_handle = tokio::spawn(run_event_loop_with_options(
        ev_rx,
        service.provider_client(&provider),
        provider.clone(),
        Arc::clone(&service.event_store),
        Arc::clone(&service.message_log_store),
        Arc::clone(&service.group_context_store),
        Arc::clone(&service.feishu_group_permission_store),
        Arc::clone(&service.route_store),
        Arc::clone(&service.provider_store),
        Arc::clone(&service.agent_config_store),
        Arc::clone(&service.schedule_store),
        Arc::clone(&service.scheduler),
        Arc::clone(&service.target_store),
        Arc::clone(&service.connection_manager),
        Arc::clone(&service.agent_session_manager),
        Arc::clone(&service.external_cli_config_store),
        Arc::clone(&service.queue_manager),
        Arc::clone(&service.progress_registry),
        EventLoopOptions {
            send_online_notification: false,
            manager_context: Some(EventLoopManagerContext {
                data_dir: temp.path().to_path_buf(),
                proxy_port: None,
                manager_store: Arc::clone(&service.manager_store),
                service: Some(Arc::clone(&service)),
            }),
            owner_approval: None,
            thread_triage_evaluator: None,
        },
    ));
    let mut fresh_docx = normalize_feishu_event(&raw_docx, "feishu-doc").expect("normalize");
    fresh_docx.event_id = "ev_doc_loop_1".to_string();
    ev_tx.send(fresh_docx).unwrap();
    drop(ev_tx);
    tokio::time::timeout(Duration::from_secs(15), loop_handle)
        .await
        .expect("doc event loop finished")
        .expect("doc event loop ok");
    assert!(calls.lock().unwrap().iter().any(|(m, p, b)| {
        m == "POST"
            && p.contains("/comments/7722853629824093424/replies")
            && b["content"]["elements"][0]["text_run"]["text"]
                .as_str()
                .unwrap_or_default()
                .contains("DOC_REPLY_OK:Lean")
    }));
}

#[tokio::test]
async fn manager_lifecycle_edge_errors_and_doc_comment_error_paths_are_handled_cleanly() {
    let _guard = env_lock().lock().await;
    std::env::set_var("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
    let temp = tempfile::tempdir().expect("tempdir");

    // 1. Mock Feishu error + paginated replies + docs_link + non-mentioned comment thread.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let feishu_addr = listener.local_addr().unwrap();
    let _srv = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let svc = service_fn(move |req: Request<Incoming>| async move {
                    let pq = req
                        .uri()
                        .path_and_query()
                        .map(|v| v.as_str().to_string())
                        .unwrap_or_default();
                    let _ = req.into_body().collect().await;
                    let body = if pq.contains("/auth/v3/tenant_access_token") {
                        json!({"code": 0, "tenant_access_token": "tok_err", "expire": 7200})
                    } else if pq.contains("/bot/v3/info") {
                        json!({"code": 0, "bot": {"open_id": "ou_bot_self", "app_name": "BifrostBot"}})
                    } else if pq.contains("/drive/v1/user/subscription") {
                        json!({"code": 99991672, "msg": "missing scope docs:document.comment:read"})
                    } else if pq.contains("/files/doc_paged/comments/batch_query") {
                        json!({
                            "code": 0,
                            "data": {
                                "items": [{
                                    "comment_id": "c_paged",
                                    "user_id": "ou_human_1",
                                    "is_whole": false,
                                    "has_more": true,
                                    "reply_list": { "replies": [] }
                                }]
                            }
                        })
                    } else if pq.contains("/files/doc_paged/comments/c_paged/replies") {
                        json!({
                            "code": 0,
                            "data": {
                                "items": [{
                                    "reply_id": "r_paged_1",
                                    "user_id": "ou_human_1",
                                    "content": {
                                        "elements": [
                                            {"type": "person", "person": {"user_id": "ou_other"}},
                                            {"type": "docs_link", "docs_link": {"url": "https://example.larkoffice.com/docx/abc"}},
                                            {"type": "text_run", "text_run": {"text": " 看下这个"}}
                                        ]
                                    }
                                }]
                            }
                        })
                    } else if pq.contains("/files/doc_empty/comments/batch_query") {
                        json!({
                            "code": 0,
                            "data": {
                                "items": [{
                                    "comment_id": "c_empty",
                                    "user_id": "ou_human_1",
                                    "is_whole": false,
                                    "reply_list": {
                                        "replies": [{
                                            "reply_id": "r_empty_1",
                                            "user_id": "ou_human_1",
                                            "content": {
                                                "elements": [
                                                    {"type": "person", "person": {"user_id": "ou_bot_self"}}
                                                ]
                                            }
                                        }]
                                    }
                                }]
                            }
                        })
                    } else if pq.contains("/comments/batch_query") {
                        json!({"code": 1069001, "msg": "permission denied"})
                    } else {
                        json!({"code": 1069002, "msg": "reply forbidden"})
                    };
                    Ok::<_, std::convert::Infallible>(
                        Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "application/json")
                            .body(Full::new(Bytes::from(body.to_string())))
                            .unwrap(),
                    )
                });
                let _ = http1::Builder::new()
                    .keep_alive(false)
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });

    let service = Arc::new(ImGatewayService::new(temp.path()));
    let provider = ImProviderConfig {
        id: "feishu-edge2".to_string(),
        provider_type: ImProviderType::Feishu,
        display_name: "Feishu Edge2".to_string(),
        enabled: true,
        base_url: Some(format!("http://{feishu_addr}/open-apis")),
        app_id: Some("cli_edge2".to_string()),
        secret_ref: Some("sec_edge2".to_string()),
        owner_open_id: Some("ou_human_1".to_string()),
        owner_auth_enabled: true,
        non_owner_dm_policy: Default::default(),
        event_connection_enabled: false,
        event_types: Vec::new(),
        agent_config: Some(ImProviderAgentConfig {
            mode: Some(ImProviderAgentMode::Manager),
            ..Default::default()
        }),
        group_thread_auto_follow: None,
        created_at: now_ms(),
        updated_at: now_ms(),
    };
    service.provider_store.add(provider.clone()).unwrap();
    let client = service.provider_client(&provider);
    let feishu = client.feishu().unwrap();

    // Subscription error, comment fetch error, reply error, and whole-comment error branches.
    assert!(feishu
        .subscribe_drive_comment_notices(&provider)
        .await
        .is_err());
    assert!(feishu
        .fetch_drive_comment(&provider, "doc_denied", "docx", "c_err")
        .await
        .is_err());
    assert!(feishu
        .reply_drive_comment(&provider, "doc_denied", "docx", "c_err", "hi", false)
        .await
        .is_err());
    assert!(feishu
        .reply_drive_comment(&provider, "doc_denied", "docx", "c_err", "hi", true)
        .await
        .is_err());

    // Paginated reply fetch with docs_link + non-mentioned thread must NOT trigger.
    let mut non_mentioned = ImEvent {
        event_id: "ev_nm".to_string(),
        provider_id: provider.id.clone(),
        provider_type: ImProviderType::Feishu,
        event_type: crate::im_gateway::feishu::DOC_COMMENT_NOTICE_EVENT_TYPE.to_string(),
        source: ImEventSource {
            chat_id: Some("doc:sheet:doc_paged:c_paged".to_string()),
            chat_type: Some("doc_comment".to_string()),
            user_id: Some("ou_human_1".to_string()),
            sender_type: Some("user".to_string()),
            message_id: Some("r_paged_1".to_string()),
            ..Default::default()
        },
        message: Some(ImEventMessage {
            raw_type: Some("doc_comment".to_string()),
            doc_comment: Some(crate::im_gateway::types::ImDocCommentContext {
                file_token: "doc_paged".to_string(),
                file_type: "sheet".to_string(),
                comment_id: "c_paged".to_string(),
                reply_id: Some("r_paged_1".to_string()),
                notice_type: Some("add_reply".to_string()),
                is_mentioned: false,
                is_whole: false,
                to_open_id: Some("ou_bot_self".to_string()),
                quote: None,
            }),
            ..Default::default()
        }),
        received_at: now_ms(),
        raw_digest: None,
    };
    assert!(
        prepare_feishu_doc_comment_dispatch(&client, &provider, &mut non_mentioned)
            .await
            .is_none()
    );

    // Pure @bot mention with no text still triggers with helpful fallback prompt.
    let mut pure_mention = non_mentioned.clone();
    if let Some(dc) = pure_mention
        .message
        .as_mut()
        .and_then(|m| m.doc_comment.as_mut())
    {
        dc.file_token = "doc_empty".to_string();
        dc.file_type = "slides".to_string();
        dc.comment_id = "c_empty".to_string();
        dc.reply_id = Some("r_empty_1".to_string());
        dc.is_mentioned = true;
    }
    let prepared = prepare_feishu_doc_comment_dispatch(&client, &provider, &mut pure_mention)
        .await
        .expect("pure @bot mention must trigger");
    assert!(prepared.message_text.contains("暂未附加额外文字"));

    // Failed doc comment reply logs failed status cleanly without panicking.
    let failed_reply = send_manager_natural_reply_from_work_dir(
        &client,
        &provider,
        &pure_mention,
        "reply will fail",
        &service.message_log_store,
        None,
    )
    .await;
    assert!(failed_reply.is_none());

    // 2. Lifecycle HTTP error & force-delete paths.
    let (addr, _mgr_srv) = spawn_im_gateway_server(Arc::clone(&service)).await;
    configure_mock_runner(
        &service,
        "import sys, time; sys.stdin.buffer.read(); time.sleep(0.6); print('ok')",
    );
    let (s, body) = http_json(
        addr,
        "POST",
        "/_bifrost/api/im-gateway/manager/tasks/spawn",
        Some(json!({
            "prompt": "work",
            "providerId": "feishu-edge2",
            "workDir": temp.path().display().to_string(),
            "silent": true,
            "notifyParent": false
        })),
    )
    .await;
    assert_eq!(s, 202);
    let tid = body["task"]["taskId"].as_str().unwrap().to_string();

    // Retry while running -> 409; retry missing -> 404; delete missing -> 404.
    let (r_conflict, _) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/manager/tasks/{tid}/retry"),
        Some(json!({})),
    )
    .await;
    assert_eq!(r_conflict, 409);
    let (r_missing, _) = http_json(
        addr,
        "POST",
        "/_bifrost/api/im-gateway/manager/tasks/wt_missing/retry",
        Some(json!({})),
    )
    .await;
    assert_eq!(r_missing, 404);
    let (d_missing, _) = http_json(
        addr,
        "DELETE",
        "/_bifrost/api/im-gateway/manager/tasks/wt_missing",
        None,
    )
    .await;
    assert_eq!(d_missing, 404);

    // Force-delete active task stops and deletes it cleanly!
    let (d_force, d_body) = http_json(
        addr,
        "DELETE",
        &format!("/_bifrost/api/im-gateway/manager/tasks/{tid}?force=true"),
        None,
    )
    .await;
    assert_eq!(d_force, 200);
    assert_eq!(d_body["success"], true);

    // Exercise `/uir_answer` invalid option index & expired prompt_id branches in event_loop.
    let (ev_tx, ev_rx) = mpsc::unbounded_channel();
    let loop_handle = tokio::spawn(run_event_loop_with_options(
        ev_rx,
        service.provider_client(&provider),
        provider.clone(),
        Arc::clone(&service.event_store),
        Arc::clone(&service.message_log_store),
        Arc::clone(&service.group_context_store),
        Arc::clone(&service.feishu_group_permission_store),
        Arc::clone(&service.route_store),
        Arc::clone(&service.provider_store),
        Arc::clone(&service.agent_config_store),
        Arc::clone(&service.schedule_store),
        Arc::clone(&service.scheduler),
        Arc::clone(&service.target_store),
        Arc::clone(&service.connection_manager),
        Arc::clone(&service.agent_session_manager),
        Arc::clone(&service.external_cli_config_store),
        Arc::clone(&service.queue_manager),
        Arc::clone(&service.progress_registry),
        EventLoopOptions {
            send_online_notification: false,
            manager_context: None,
            owner_approval: None,
            thread_triage_evaluator: None,
        },
    ));
    ev_tx
        .send(ImEvent {
            event_id: "ev_uir_expired".to_string(),
            provider_id: provider.id.clone(),
            provider_type: ImProviderType::Feishu,
            event_type: "message.receive".to_string(),
            source: ImEventSource {
                chat_id: Some("oc_edge2".to_string()),
                chat_type: Some("p2p".to_string()),
                user_id: Some("ou_human_1".to_string()),
                message_id: Some("om_uir_exp".to_string()),
                ..Default::default()
            },
            message: Some(ImEventMessage {
                text: "/uir_answer missing_prompt 0".to_string(),
                raw_type: Some("interactive_callback".to_string()),
                ..Default::default()
            }),
            received_at: now_ms(),
            raw_digest: None,
        })
        .unwrap();
    drop(ev_tx);
    tokio::time::timeout(Duration::from_secs(10), loop_handle)
        .await
        .expect("uir edge loop finished")
        .expect("uir edge loop ok");
}

#[tokio::test]
async fn feishu_doc_comment_reactions_send_routing_and_merge_forward_hydration() {
    use crate::im_gateway::feishu::{
        normalize_feishu_event, parse_feishu_doc_comment_target, FeishuProvider,
    };
    use crate::im_gateway::provider::ImProvider;

    let _guard = env_lock().lock().await;
    std::env::set_var("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");

    // 1. Target parser unit checks.
    assert_eq!(
        parse_feishu_doc_comment_target("doc:docx:SHxg123:7722853"),
        Some(("docx", "SHxg123", "7722853"))
    );
    assert_eq!(
        parse_feishu_doc_comment_target("doc:bitable:bascn1:9988"),
        Some(("bitable", "bascn1", "9988"))
    );
    assert_eq!(parse_feishu_doc_comment_target("oc_regular_chat"), None);
    assert_eq!(parse_feishu_doc_comment_target("doc:docx::123"), None);

    // 2. Mock Feishu API covering Drive comment reactions v2, comment replies, and merge_forward fetch.
    let calls: Arc<std::sync::Mutex<Vec<(String, String, Value)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let calls_srv = Arc::clone(&calls);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let feishu_addr = listener.local_addr().unwrap();
    let _srv = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let calls_conn = Arc::clone(&calls_srv);
            tokio::spawn(async move {
                let svc = service_fn(move |req: Request<Incoming>| {
                    let calls_req = Arc::clone(&calls_conn);
                    async move {
                        let method = req.method().as_str().to_string();
                        let pq = req
                            .uri()
                            .path_and_query()
                            .map(|v| v.as_str().to_string())
                            .unwrap_or_default();
                        let bytes = req
                            .into_body()
                            .collect()
                            .await
                            .map(|c| c.to_bytes())
                            .unwrap_or_default();
                        let payload: Value =
                            serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
                        calls_req.lock().unwrap().push((
                            method.clone(),
                            pq.clone(),
                            payload.clone(),
                        ));

                        let body = if pq.contains("/auth/v3/tenant_access_token") {
                            json!({"code": 0, "tenant_access_token": "tok_mf", "expire": 7200})
                        } else if pq.contains("/bot/v3/info") {
                            json!({"code": 0, "bot": {"open_id": "ou_bot_self", "app_name": "BifrostBot"}})
                        } else if pq.contains("/drive/v2/files/doc_bad_json/comments/reaction")
                            || pq.contains("/drive/v1/files/doc_bad_json/comments?")
                        {
                            return Ok::<_, std::convert::Infallible>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header("content-type", "text/plain")
                                    .body(Full::new(Bytes::from("not-json")))
                                    .unwrap(),
                            );
                        } else if pq.contains("/drive/v2/files/doc_fail_react/comments/reaction") {
                            json!({"code": 1069003, "msg": "reaction forbidden"})
                        } else if pq.contains("/drive/v2/files/SHxg123/comments/reaction")
                            && payload["action"] == "delete"
                        {
                            json!({"code": 1069004, "msg": "delete typing failed"})
                        } else if pq.contains("/drive/v2/files/")
                            && pq.contains("/comments/reaction")
                        {
                            json!({"code": 0, "msg": "success"})
                        } else if pq.contains("/drive/v1/files/doc_pages/comments/batch_query") {
                            json!({
                                "code": 0,
                                "data": {
                                    "items": [{
                                        "comment_id": "cmt_pages_1",
                                        "user_id": "ou_owner",
                                        "is_whole": false,
                                        "has_more": true,
                                        "reply_list": { "replies": [] }
                                    }]
                                }
                            })
                        } else if pq.contains("/comments/batch_query") {
                            json!({
                                "code": 0,
                                "data": {
                                    "items": [{
                                        "comment_id": "cmt_react_1",
                                        "user_id": "ou_owner",
                                        "is_whole": false,
                                        "reply_list": {
                                            "replies": [{
                                                "reply_id": "rep_react_1",
                                                "user_id": "ou_owner",
                                                "content": { "elements": [
                                                    { "type": "person", "person": { "user_id": "ou_bot_self" } },
                                                    { "type": "text_run", "text_run": { "text": " 看看这里" } }
                                                ] }
                                            }]
                                        }
                                    }]
                                }
                            })
                        } else if pq.contains("/comments/cmt_react_1/replies") && method == "POST" {
                            json!({"code": 0, "data": {"reply_id": "rep_bot_ack"}})
                        } else if pq.contains("/drive/v1/files/doc_list_err/comments?") {
                            json!({"code": 1069005, "msg": "list comments denied"})
                        } else if pq.contains("/drive/v1/files/SHxg123/comments?")
                            && method == "GET"
                        {
                            json!({
                                "code": 0,
                                "data": {
                                    "items": [
                                        {
                                            "comment_id": "cmt_sibling_1",
                                            "user_id": "ou_alice",
                                            "is_whole": false,
                                            "is_solved": false,
                                            "quote": "监控章节设计",
                                            "reply_list": {
                                                "replies": [{
                                                    "reply_id": "rep_sib_1",
                                                    "user_id": "ou_alice",
                                                    "content": { "elements": [{ "type": "text_run", "text_run": { "text": "建议补充指标告警" } }] }
                                                }]
                                            }
                                        }
                                    ]
                                }
                            })
                        } else if pq
                            .contains("/drive/v1/files/doc_pages/comments/cmt_pages_1/replies")
                            && !pq.contains("page_token=p2")
                        {
                            json!({
                                "code": 0,
                                "data": {
                                    "has_more": true,
                                    "page_token": "p2",
                                    "items": [{
                                        "reply_id": "rep_p1",
                                        "user_id": "ou_owner",
                                        "content": { "elements": [{ "type": "text_run", "text_run": { "text": "第1页评论" } }] }
                                    }]
                                }
                            })
                        } else if pq
                            .contains("/drive/v1/files/doc_pages/comments/cmt_pages_1/replies")
                            && pq.contains("page_token=p2")
                        {
                            json!({
                                "code": 0,
                                "data": {
                                    "has_more": false,
                                    "items": [{
                                        "reply_id": "rep_p2",
                                        "user_id": "ou_owner",
                                        "content": { "elements": [{ "type": "text_run", "text_run": { "text": "第2页评论" } }] }
                                    }]
                                }
                            })
                        } else if pq.contains("/im/v1/messages/om_merge_1") {
                            json!({
                                "code": 0,
                                "data": {
                                    "items": [
                                        {
                                            "message_id": "om_merge_1",
                                            "chat_id": "oc_p2p",
                                            "msg_type": "merge_forward",
                                            "sender": {"id": "ou_owner", "sender_type": "user"},
                                            "body": {"content": "\"Merged and Forwarded Message\""}
                                        },
                                        {
                                            "message_id": "om_child_1",
                                            "chat_id": "oc_p2p",
                                            "msg_type": "text",
                                            "sender": {"id": "ou_alice", "sender_type": "user"},
                                            "body": {"content": "{\"text\":\"第一条子消息\"}"}
                                        },
                                        {
                                            "message_id": "om_child_2",
                                            "chat_id": "oc_p2p",
                                            "msg_type": "interactive",
                                            "sender": {"id": "ou_bot_other", "sender_type": "app"},
                                            "body": {"content": "{\"title\":\"卡片标题\",\"elements\":[[{\"tag\":\"text\",\"text\":\"卡片正文内容\"}]]}"}
                                        },
                                        {
                                            "message_id": "om_child_3",
                                            "chat_id": "oc_p2p",
                                            "msg_type": "image",
                                            "sender": {"id": "ou_alice", "sender_type": "user"},
                                            "body": {"content": "{\"image_key\":\"img_v3_child\"}"}
                                        },
                                        {
                                            "message_id": "om_child_4",
                                            "chat_id": "oc_p2p",
                                            "msg_type": "file",
                                            "sender": {"id": "ou_alice", "sender_type": "user"},
                                            "body": {"content": "{\"file_key\":\"file_v3_child\",\"file_name\":\"report.pdf\"}"}
                                        }
                                    ]
                                }
                            })
                        } else if pq.contains("/im/v1/messages/om_merge_empty") {
                            json!({
                                "code": 0,
                                "data": {
                                    "items": [
                                        {
                                            "message_id": "om_merge_empty",
                                            "chat_id": "oc_p2p",
                                            "msg_type": "merge_forward",
                                            "sender": {"id": "ou_owner", "sender_type": "user"},
                                            "body": {"content": "{\"text\":\"fallback text\"}"}
                                        },
                                        {
                                            "message_id": "om_child_blank",
                                            "chat_id": "oc_p2p",
                                            "msg_type": "text",
                                            "sender": {"id": "ou_alice", "sender_type": "user"},
                                            "body": {"content": "{\"text\":\"   \"}"}
                                        }
                                    ]
                                }
                            })
                        } else if pq.contains("/im/v1/messages/om_plain_1") {
                            json!({
                                "code": 0,
                                "data": {
                                    "items": [{
                                        "message_id": "om_plain_1",
                                        "chat_id": "oc_p2p",
                                        "msg_type": "text",
                                        "sender": {"id": "ou_owner", "sender_type": "user"},
                                        "body": {"content": "{\"text\":\"普通单条消息\"}"}
                                    }]
                                }
                            })
                        } else if pq.contains("/im/v1/messages/om_card_1") {
                            json!({
                                "code": 0,
                                "data": {
                                    "items": [{
                                        "message_id": "om_card_1",
                                        "chat_id": "oc_p2p",
                                        "msg_type": "interactive",
                                        "sender": {"id": "ou_bot_other", "sender_type": "app"},
                                        "body": {"content": "{\"title\":\"独立卡片\",\"elements\":[[{\"tag\":\"text\",\"text\":\"独立卡片正文\"}]]}"}
                                    }]
                                }
                            })
                        } else if pq.contains("/drive/v2/files/doc_bad_json/comments/reaction")
                            || pq.contains("/drive/v1/files/doc_bad_json/comments?")
                        {
                            return Ok::<_, std::convert::Infallible>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header("content-type", "text/plain")
                                    .body(Full::new(Bytes::from("not-json")))
                                    .unwrap(),
                            );
                        } else {
                            json!({"code": 0, "data": {"message_id": "om_sent_1"}})
                        };
                        Ok::<_, std::convert::Infallible>(
                            Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(body.to_string())))
                                .unwrap(),
                        )
                    }
                });
                let _ = http1::Builder::new()
                    .keep_alive(false)
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });

    let temp = tempfile::tempdir().expect("tempdir");
    let service = Arc::new(ImGatewayService::new(temp.path()));
    let provider = ImProviderConfig {
        id: "feishu-ux2".to_string(),
        provider_type: ImProviderType::Feishu,
        display_name: "Feishu UX2".to_string(),
        enabled: true,
        base_url: Some(format!("http://{feishu_addr}/open-apis")),
        app_id: Some("cli_ux2".to_string()),
        secret_ref: Some("sec_ux2".to_string()),
        owner_open_id: Some("ou_owner".to_string()),
        owner_auth_enabled: true,
        non_owner_dm_policy: Default::default(),
        event_connection_enabled: false,
        event_types: Vec::new(),
        agent_config: Some(ImProviderAgentConfig {
            mode: Some(ImProviderAgentMode::Manager),
            ..Default::default()
        }),
        group_thread_auto_follow: None,
        created_at: now_ms(),
        updated_at: now_ms(),
    };
    service.provider_store.add(provider.clone()).unwrap();

    // 3. `im send` with `doc:<type>:<token>:<comment_id>` routes to Drive Comment Reply API
    // for send_text, send_post_markdown, and send_card_preserving_header!
    let feishu = FeishuProvider::new();
    let doc_target = ImTarget {
        id: "t_doc".to_string(),
        provider_id: provider.id.clone(),
        display_name: "Doc Comment".to_string(),
        receive_id_type: "chat_id".to_string(),
        receive_id: "doc:docx:SHxg123:cmt_react_1".to_string(),
        default_msg_type: "text".to_string(),
        enabled: true,
        created_at: 0,
        updated_at: 0,
    };
    assert_eq!(
        feishu
            .send_text(&provider, &doc_target, "收到，正在看文档")
            .await
            .unwrap()
            .message_id
            .as_deref(),
        Some("rep_bot_ack")
    );
    assert_eq!(
        feishu
            .send_post_markdown(&provider, &doc_target, "收到（post路由）", None)
            .await
            .unwrap()
            .message_id
            .as_deref(),
        Some("rep_bot_ack")
    );
    assert_eq!(
        feishu
            .send_card_preserving_header(
                &provider,
                &doc_target,
                json!({"header":{"title":{"content":"标题"}},"body":{"elements":[{"tag":"markdown","content":"卡片转评论"}]}}),
                SendOptions::default(),
            )
            .await
            .unwrap()
            .message_id
            .as_deref(),
        Some("rep_bot_ack")
    );

    // Reaction error + default file_type + empty-card fallback coverage.
    assert!(feishu
        .update_drive_comment_reply_reaction(&provider, "doc_fail_react", "", "r1", "add", "OK")
        .await
        .is_err());
    assert_eq!(
        feishu
            .send_card_preserving_header(&provider, &doc_target, json!({}), SendOptions::default(),)
            .await
            .unwrap()
            .message_id
            .as_deref(),
        Some("rep_bot_ack")
    );
    let plain_fetched = feishu
        .fetch_message(&provider, "om_plain_1")
        .await
        .expect("fetch plain text");
    assert_eq!(plain_fetched.text, "普通单条消息");
    let empty_mf = feishu
        .fetch_message(&provider, "om_merge_empty")
        .await
        .expect("fetch empty merge_forward");
    assert_eq!(empty_mf.text, "fallback text");

    // Multi-page comment replies & sibling document comments listing coverage.
    let paged_comment = feishu
        .fetch_drive_comment(&provider, "doc_pages", "docx", "cmt_pages_1")
        .await
        .expect("paged fetch")
        .expect("comment exists");
    assert_eq!(paged_comment.replies.len(), 2);
    assert_eq!(paged_comment.replies[0].text, "第1页评论");
    assert_eq!(paged_comment.replies[1].text, "第2页评论");
    let listed_comments = feishu
        .list_drive_comments(&provider, "SHxg123", "", 10)
        .await
        .expect("list comments");
    assert_eq!(listed_comments.len(), 1);
    assert!(feishu
        .list_drive_comments(&provider, "doc_list_err", "docx", 10)
        .await
        .is_err());
    assert!(feishu
        .list_drive_comments(&provider, "doc_bad_json", "docx", 10)
        .await
        .is_err());
    assert!(feishu
        .update_drive_comment_reply_reaction(&provider, "doc_bad_json", "docx", "r1", "add", "OK")
        .await
        .is_err());
    let mut bad_provider = provider.clone();
    bad_provider.base_url = Some("http://127.0.0.1:1/open-apis".to_string());
    assert!(feishu
        .update_drive_comment_reply_reaction(
            &bad_provider,
            "doc_net_err",
            "docx",
            "r1",
            "add",
            "OK"
        )
        .await
        .is_err());
    assert!(feishu
        .list_drive_comments(&bad_provider, "doc_net_err", "docx", 5)
        .await
        .is_err());

    let card_fetched = feishu
        .fetch_message(&provider, "om_card_1")
        .await
        .expect("fetch interactive card");
    assert!(card_fetched.text.contains("独立卡片正文"));
    let mut no_id_mf = ImEvent {
        event_id: "ev_mf_noid".to_string(),
        provider_id: provider.id.clone(),
        provider_type: ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: ImEventSource::default(),
        message: Some(ImEventMessage {
            raw_type: Some("merge_forward".to_string()),
            ..Default::default()
        }),
        received_at: now_ms(),
        raw_digest: None,
    };
    expand_inbound(
        &service.provider_client(&provider),
        &provider,
        &mut no_id_mf,
    )
    .await;

    // Normalize bot menu, message reaction, and chat removal/disband events.
    let menu_evt = normalize_feishu_event(
        &json!({
            "schema": "2.0",
            "header": { "event_id": "ev_menu_1", "event_type": "application.bot.menu_v6", "create_time": "1798128000000" },
            "event": {
                "event_key": "list_running_workers",
                "operator": {
                    "operator_id": { "open_id": "ou_owner" },
                    "operator_name": "Eden"
                }
            }
        }),
        &provider.id,
    )
    .expect("normalize menu");
    assert_eq!(
        menu_evt.event_type,
        crate::im_gateway::feishu::BOT_MENU_EVENT_TYPE
    );
    assert!(menu_evt
        .message
        .as_ref()
        .unwrap()
        .text
        .contains("list_running_workers"));

    let slash_menu_evt = normalize_feishu_event(
        &json!({
            "schema": "2.0",
            "header": { "event_id": "ev_menu_slash", "event_type": "application.bot.menu_v6" },
            "event": {
                "event_key": "/help",
                "operator": { "operator_id": { "open_id": "ou_owner" } }
            }
        }),
        &provider.id,
    )
    .expect("normalize slash menu");
    assert_eq!(slash_menu_evt.message.as_ref().unwrap().text, "/help");

    // Bot-authored reaction must be ignored to prevent self-loops.
    assert!(normalize_feishu_event(
        &json!({
            "schema": "2.0",
            "header": { "event_id": "ev_react_bot", "event_type": "im.message.reaction.created_v1" },
            "event": {
                "message_id": "om_1",
                "operator_type": "app",
                "reaction_type": { "emoji_type": "OK" },
                "user_id": { "open_id": "ou_bot_self" }
            }
        }),
        &provider.id,
    )
    .is_none());

    let user_react_evt = normalize_feishu_event(
        &json!({
            "schema": "2.0",
            "header": { "event_id": "ev_react_user", "event_type": "im.message.reaction.created_v1" },
            "event": {
                "message_id": "om_1",
                "operator_type": "user",
                "reaction_type": { "emoji_type": "THUMBSUP" },
                "user_id": { "open_id": "ou_owner" }
            }
        }),
        &provider.id,
    )
    .expect("normalize user reaction");
    assert_eq!(
        user_react_evt.event_type,
        crate::im_gateway::feishu::MESSAGE_REACTION_CREATED_EVENT_TYPE
    );
    assert!(user_react_evt
        .message
        .as_ref()
        .unwrap()
        .text
        .contains("THUMBSUP"));

    let bot_removed_evt = normalize_feishu_event(
        &json!({
            "schema": "2.0",
            "header": { "event_id": "ev_removed_1", "event_type": "im.chat.member.bot.deleted_v1" },
            "event": { "chat_id": "oc_cleanup_group" }
        }),
        &provider.id,
    )
    .expect("normalize bot removed");
    assert_eq!(
        bot_removed_evt.event_type,
        crate::im_gateway::feishu::CHAT_LIFECYCLE_CLEANUP_EVENT_TYPE
    );

    // Acknowledge error branch for doc comment reply reaction failure.
    let fail_doc_evt = normalize_feishu_event(
        &json!({
            "schema": "2.0",
            "header": { "event_id": "ev_doc_fail_ok", "event_type": "drive.notice.comment_add_v1" },
            "event": {
                "comment_id": "cmt_react_1",
                "reply_id": "rep_fail_1",
                "file_token": "doc_fail_react",
                "file_type": "docx",
                "is_mentioned": true
            }
        }),
        &provider.id,
    )
    .expect("normalize fail doc event");
    acknowledge_and_log_inbound_event(
        &service.provider_client(&provider),
        &provider,
        &fail_doc_evt,
        &service.message_log_store,
    )
    .await;

    // 4. Manager prompt for `doc:` route uses `--text` ack and `owner_open_id` for `agent spawn`.
    let mgr_ctx = render_manager_runtime_context(
        temp.path(),
        Some(19900),
        &service.manager_store,
        &provider,
        "im:feishu-ux2:doc:docx:SHxg123:cmt_react_1",
        Some(("chat_id", "doc:docx:SHxg123:cmt_react_1")),
        None,
        None,
        None,
        None,
    )
    .expect("manager context");
    if cfg!(windows) {
        assert!(mgr_ctx.contains("--text '<short ack"));
    } else {
        assert!(mgr_ctx.contains("--text \"<short ack"));
    }
    assert!(mgr_ctx.contains("--receive-id-type 'open_id' --receive-id 'ou_owner'"));

    // 5. `fetch_message` on `merge_forward` extracts ALL child text & card messages!
    let fetched = feishu
        .fetch_message(&provider, "om_merge_1")
        .await
        .expect("fetch merge_forward");
    // Image and file messages count even if they have no text.
    assert!(fetched.text.contains("合并转发消息（共 4 条子消息）"));
    assert_eq!(fetched.images[0].file_key, "img_v3_child");
    assert_eq!(fetched.files[0].name.as_deref(), Some("report.pdf"));
    assert!(fetched.text.contains("第一条子消息"));
    assert!(fetched.text.contains("卡片正文内容"));

    // 6. End-to-end event loop adds OK + Typing reactions on doc comment reply, removes Typing on
    // completion, AND hydrates inbound `merge_forward` p2p messages!
    configure_mock_runner(
        &service,
        "import sys; msg = sys.stdin.buffer.read().decode('utf-8', errors='replace'); sys.stdout.buffer.write(('SEEN:' + ('FIRST_CHILD_OK' if '第一条子消息' in msg else 'DOC_OK') + '\\n').encode('utf-8'))",
    );
    let (ev_tx, ev_rx) = mpsc::unbounded_channel();
    let loop_handle = tokio::spawn(run_event_loop_with_options(
        ev_rx,
        service.provider_client(&provider),
        provider.clone(),
        Arc::clone(&service.event_store),
        Arc::clone(&service.message_log_store),
        Arc::clone(&service.group_context_store),
        Arc::clone(&service.feishu_group_permission_store),
        Arc::clone(&service.route_store),
        Arc::clone(&service.provider_store),
        Arc::clone(&service.agent_config_store),
        Arc::clone(&service.schedule_store),
        Arc::clone(&service.scheduler),
        Arc::clone(&service.target_store),
        Arc::clone(&service.connection_manager),
        Arc::clone(&service.agent_session_manager),
        Arc::clone(&service.external_cli_config_store),
        Arc::clone(&service.queue_manager),
        Arc::clone(&service.progress_registry),
        EventLoopOptions {
            send_online_notification: false,
            manager_context: Some(EventLoopManagerContext {
                data_dir: temp.path().to_path_buf(),
                proxy_port: None,
                manager_store: Arc::clone(&service.manager_store),
                service: Some(Arc::clone(&service)),
            }),
            owner_approval: None,
            thread_triage_evaluator: None,
        },
    ));
    let doc_evt = normalize_feishu_event(
        &json!({
            "schema": "2.0",
            "header": { "event_id": "ev_doc_react_1", "event_type": "drive.notice.comment_add_v1" },
            "event": {
                "comment_id": "cmt_react_1",
                "reply_id": "rep_react_1",
                "file_token": "SHxg123",
                "file_type": "docx",
                "is_mentioned": true,
                "notice_meta": {
                    "notice_type": "add_reply",
                    "from_user_type": "user",
                    "from_user_id": { "open_id": "ou_owner" },
                    "to_user_id": { "open_id": "ou_bot_self" }
                }
            }
        }),
        &provider.id,
    )
    .expect("normalize doc event");
    ev_tx.send(doc_evt).unwrap();
    ev_tx.send(bot_removed_evt).unwrap();
    ev_tx
        .send(ImEvent {
            event_id: "ev_mf_1".to_string(),
            provider_id: provider.id.clone(),
            provider_type: ImProviderType::Feishu,
            event_type: "message.receive".to_string(),
            source: ImEventSource {
                chat_id: Some("oc_p2p".to_string()),
                chat_type: Some("p2p".to_string()),
                user_id: Some("ou_owner".to_string()),
                message_id: Some("om_merge_1".to_string()),
                ..Default::default()
            },
            message: Some(ImEventMessage {
                text: "Merged and Forwarded Message".to_string(),
                raw_type: Some("merge_forward".to_string()),
                ..Default::default()
            }),
            received_at: now_ms(),
            raw_digest: None,
        })
        .unwrap();
    ev_tx.send(menu_evt).unwrap();
    ev_tx.send(user_react_evt).unwrap();
    drop(ev_tx);
    tokio::time::timeout(Duration::from_secs(15), loop_handle)
        .await
        .expect("event loop finished")
        .expect("event loop ok");

    let recorded = calls.lock().unwrap().clone();
    assert!(recorded.iter().any(|(m, p, b)| {
        m == "POST"
            && p.contains("/drive/v2/files/SHxg123/comments/reaction")
            && b["action"] == "add"
            && b["reaction_type"] == "OK"
            && b["reply_id"] == "rep_react_1"
    }));
    assert!(recorded.iter().any(|(m, p, b)| {
        m == "POST"
            && p.contains("/drive/v2/files/SHxg123/comments/reaction")
            && b["action"] == "add"
            && b["reaction_type"] == "Typing"
    }));
    assert!(recorded.iter().any(|(m, p, b)| {
        m == "POST"
            && p.contains("/drive/v2/files/SHxg123/comments/reaction")
            && b["action"] == "delete"
            && b["reaction_type"] == "Typing"
    }));
    assert!(recorded.iter().any(|(m, p, b)| {
        m == "POST"
            && p.contains("/im/v1/messages")
            && b["content"]
                .as_str()
                .unwrap_or_default()
                .contains("SEEN:FIRST_CHILD_OK")
    }));

    // 7. Bundle send with `reply_to_message_id` + `reply_in_thread` replies directly inside the
    // Feishu topic thread across post, text, native_card, image, and file parts (both in-thread
    // and non-thread quote modes), and outbound context injects `--reply-to ... --reply-in-thread`.
    let thread_evt = ImEvent {
        event_id: "ev_thread_ctx".to_string(),
        provider_id: provider.id.clone(),
        provider_type: ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: ImEventSource {
            chat_id: Some("oc_p2p".to_string()),
            chat_type: Some("p2p".to_string()),
            user_id: Some("ou_owner".to_string()),
            message_id: Some("om_thread_leaf_1".to_string()),
            ..Default::default()
        },
        message: Some(ImEventMessage {
            text: "话题里追问".to_string(),
            root_id: Some("om_thread_root_1".to_string()),
            parent_id: Some("om_thread_root_1".to_string()),
            thread_id: Some("omt_thread_1".to_string()),
            ..Default::default()
        }),
        received_at: now_ms(),
        raw_digest: None,
    };
    let thread_ctx = build_im_agent_outbound_context_with_manager(
        &service.provider_client(&provider),
        &provider,
        &thread_evt,
        None,
    );
    assert!(thread_ctx.contains("--reply-to 'om_thread_leaf_1' --reply-in-thread"));

    for (reply_in_thread, expected_flag) in [(true, true), (false, false)] {
        let req_body: super::super::messages::SendMessageRequest = serde_json::from_value(json!({
            "provider_id": provider.id,
            "destination": {
                "mode": "direct",
                "receive_id_type": "chat_id",
                "receive_id": "oc_p2p"
            },
            "reply_to_message_id": "om_thread_leaf_1",
            "reply_in_thread": reply_in_thread,
            "parts": [
                { "type": "post", "text": "收到，正在排查" },
                { "type": "text", "text": "纯文本回复" },
                { "type": "native_card", "card": { "schema": "2.0", "body": { "elements": [{ "tag": "markdown", "content": "卡片回复" }] } } },
                { "type": "image", "image_key": "img_thread_1" },
                { "type": "file", "file_key": "file_thread_1", "file_name": "a.txt" }
            ]
        }))
        .unwrap();
        let resp_raw = super::super::messages::handle_messages_send_body(&service, req_body).await;
        assert_eq!(resp_raw.status(), StatusCode::OK);
        let resp_bytes = resp_raw.into_body().collect().await.unwrap().to_bytes();
        let resp: Value = serde_json::from_slice(&resp_bytes).unwrap();
        assert_eq!(resp["status"], "success");
        let after = calls.lock().unwrap().clone();
        for msg_type in ["post", "interactive", "image", "file"] {
            assert!(
                after.iter().any(|(m, p, b)| {
                    m == "POST"
                        && p.ends_with("/im/v1/messages/om_thread_leaf_1/reply")
                        && b["msg_type"] == msg_type
                        && b["reply_in_thread"] == expected_flag
                }),
                "expected reply_in_thread={expected_flag} for msg_type={msg_type}"
            );
        }
    }

    // Reusing an idempotency key with changed `reply_to_message_id` or `reply_in_thread`
    // must be rejected as a payload conflict rather than silently replaying the old route.
    let idem_first: super::super::messages::SendMessageRequest = serde_json::from_value(json!({
        "provider_id": provider.id,
        "idempotency_key": "idem-thread-route-check",
        "destination": {
            "mode": "direct",
            "receive_id_type": "chat_id",
            "receive_id": "oc_p2p"
        },
        "reply_to_message_id": "om_thread_leaf_1",
        "reply_in_thread": true,
        "parts": [{ "type": "post", "text": "幂等路由校验" }]
    }))
    .unwrap();
    let idem_first_resp =
        super::super::messages::handle_messages_send_body(&service, idem_first).await;
    assert_eq!(idem_first_resp.status(), StatusCode::OK);

    let idem_conflict: super::super::messages::SendMessageRequest = serde_json::from_value(json!({
        "provider_id": provider.id,
        "idempotency_key": "idem-thread-route-check",
        "destination": {
            "mode": "direct",
            "receive_id_type": "chat_id",
            "receive_id": "oc_p2p"
        },
        "reply_to_message_id": "om_thread_leaf_2",
        "reply_in_thread": true,
        "parts": [{ "type": "post", "text": "幂等路由校验" }]
    }))
    .unwrap();
    let idem_conflict_resp =
        super::super::messages::handle_messages_send_body(&service, idem_conflict).await;
    assert_eq!(idem_conflict_resp.status(), StatusCode::BAD_GATEWAY);
    let idem_conflict_bytes = idem_conflict_resp
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes();
    let idem_conflict_json: Value = serde_json::from_slice(&idem_conflict_bytes).unwrap();
    assert_eq!(idem_conflict_json["status"], "failed");
    assert!(idem_conflict_json["receipts"][0]["error"]
        .as_str()
        .unwrap_or_default()
        .contains("different"));

    // 8. Standard Agent reply cards, user-input choice cards, Worker `/ask` cards, and async
    // Worker callbacks all preserve `reply_in_thread=true` when triggered inside a Feishu thread.
    let client = service.provider_client(&provider);
    let _ = send_agent_reply(
        &client,
        &provider,
        &thread_evt,
        "标准回复卡也在话题内",
        &service.message_log_store,
    )
    .await;
    let prompt = crate::im_gateway::external_cli::AppServerUserInputPrompt {
        prompt_id: "uir_thread_1".to_string(),
        question_id: "q_thread_1".to_string(),
        header: Some("话题确认".to_string()),
        question: "话题内确认方案".to_string(),
        options: vec![crate::im_gateway::external_cli::AppServerUserInputOption {
            label: "继续执行".to_string(),
            description: None,
        }],
    };
    let uir_thread_card_id = send_user_input_choice_card(
        &client,
        &provider,
        "oc_p2p",
        "p2p",
        "ou_owner",
        "feishu-ux2:ou_owner",
        None,
        None,
        Some("om_thread_leaf_1"),
        true,
        &prompt,
        &service.message_log_store,
    )
    .await;
    assert!(uir_thread_card_id.is_some());

    let uir_non_thread_card_id = send_user_input_choice_card(
        &client,
        &provider,
        "oc_p2p",
        "p2p",
        "ou_owner",
        "feishu-ux2:ou_owner",
        None,
        None,
        Some("om_thread_leaf_1"),
        false,
        &prompt,
        &service.message_log_store,
    )
    .await;
    assert!(uir_non_thread_card_id.is_some());

    let thread_task = ManagerTask {
        task_id: "wt_thread_cb_1".to_string(),
        provider_id: provider.id.clone(),
        parent_session_key: "feishu-ux2:ou_owner".to_string(),
        worker_session_key: "mgr-worker:feishu-ux2:wt_thread_cb_1".to_string(),
        name: "Thread Worker".to_string(),
        role: ManagerTaskRole::Worker,
        depth: 1,
        runner_id: "mock".to_string(),
        adapter: "custom".to_string(),
        model: None,
        reasoning_effort: None,
        prompt: "work in thread".to_string(),
        work_dir: temp.path().display().to_string(),
        source_repo_dir: None,
        worktree_path: None,
        worktree_branch: None,
        device_selector: None,
        device_name: None,
        remote_call_id: None,
        status: ManagerTaskStatus::Running,
        im_receive_id_type: Some("chat_id".to_string()),
        im_receive_id: Some("oc_p2p".to_string()),
        im_reply_to_message_id: Some("om_thread_leaf_1".to_string()),
        im_reply_in_thread: true,
        im_thread_id: Some("omt_thread_1".to_string()),
        progress_card_message_id: None,
        show_progress_card: false,
        notify_parent: true,
        pending_question: None,
        latest_run_id: None,
        summary: Some("Worker in thread finished".to_string()),
        error: None,
        last_event_summary: None,
        adopted_external_session_id: None,
        created_at: now_ms(),
        updated_at: now_ms(),
        started_at: Some(now_ms()),
        finished_at: None,
    };
    service.manager_store.create_task(&thread_task).unwrap();
    let (mgr_addr, mgr_srv) = spawn_im_gateway_server(Arc::clone(&service)).await;
    let ask_client = reqwest::Client::builder().no_proxy().build().unwrap();
    let ask_resp = ask_client
        .post(format!(
            "http://{mgr_addr}/_bifrost/api/im-gateway/manager/tasks/wt_thread_cb_1/ask"
        ))
        .json(&json!({
            "question": "Worker 话题决策",
            "options": ["选项 A", "选项 B"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ask_resp.status(), reqwest::StatusCode::OK);
    mgr_srv.abort();

    let cb_route = super::callbacks::CallbackRoute {
        im_receive_id_type: Some("chat_id".to_string()),
        im_receive_id: Some("oc_p2p".to_string()),
        im_reply_to_message_id: Some("om_thread_leaf_1".to_string()),
        im_reply_in_thread: true,
        im_thread_id: Some("omt_thread_1".to_string()),
    }
    .normalized();
    let cb_notice = super::callbacks::WorkerCallbackNotice::from_task(&thread_task);
    let cb_key = super::callbacks::CallbackBucketKey {
        provider_id: provider.id.clone(),
        parent_session_key: "feishu-ux2:ou_owner".to_string(),
        route: cb_route.clone(),
    };
    let held_session = service
        .agent_session_manager
        .try_take_session("feishu-ux2:ou_owner")
        .expect("hold manager session");
    super::callbacks::dispatch_manager_callback_turn(
        &service,
        &cb_key,
        &cb_route,
        std::slice::from_ref(&cb_notice),
        Duration::from_millis(50),
    )
    .await;
    service.agent_session_manager.return_session(held_session);

    let thread_calls = calls.lock().unwrap().clone();
    assert!(thread_calls.iter().any(|(m, p, b)| {
        m == "POST"
            && p.ends_with("/im/v1/messages/om_thread_leaf_1/reply")
            && b["msg_type"] == "interactive"
            && b["reply_in_thread"] == true
            && b["content"]
                .as_str()
                .unwrap_or_default()
                .contains("标准回复卡也在话题内")
    }));
    assert!(thread_calls.iter().any(|(m, p, b)| {
        m == "POST"
            && p.ends_with("/im/v1/messages/om_thread_leaf_1/reply")
            && b["msg_type"] == "interactive"
            && b["reply_in_thread"] == true
            && b["content"]
                .as_str()
                .unwrap_or_default()
                .contains("话题内确认方案")
    }));
    assert!(thread_calls.iter().any(|(m, p, b)| {
        m == "POST"
            && p.ends_with("/im/v1/messages/om_thread_leaf_1/reply")
            && b["msg_type"] == "interactive"
            && b["reply_in_thread"] == true
            && b["content"]
                .as_str()
                .unwrap_or_default()
                .contains("Worker 话题决策")
    }));
    assert!(thread_calls.iter().any(|(m, p, b)| {
        m == "POST"
            && p.ends_with("/im/v1/messages/om_thread_leaf_1/reply")
            && b["msg_type"] == "post"
            && b["reply_in_thread"] == true
            && b["content"]
                .as_str()
                .unwrap_or_default()
                .contains("「Thread Worker」正在执行")
    }));
}

#[tokio::test(flavor = "current_thread")]
async fn manager_callback_deduplicates_fallback_after_proactive_im_send_across_outcomes() {
    use crate::handlers::im_gateway::manager::callbacks::{
        dispatch_manager_callback_turn, CallbackBucketKey, CallbackRoute, CallbackTurnOutcome,
        WorkerCallbackNotice,
    };
    use http_body_util::BodyExt;
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;

    let _guard = env_lock().lock().await;
    std::env::set_var("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");

    let temp = tempfile::tempdir().unwrap();
    let (feishu_url, captured, feishu_task) = spawn_fake_feishu_server().await;
    let service = Arc::new(ImGatewayService::new(temp.path()));
    let provider = add_feishu_provider(&service, "feishu-cb-dedup", &feishu_url, None, Some(4));

    // Expose real `handle_messages_send_body` over loopback HTTP so mock runners exercise
    // the exact `bifrost im send` API + message_log_store persistence path.
    let admin_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let admin_addr = admin_listener.local_addr().unwrap();
    let admin_service = Arc::clone(&service);
    let admin_task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = admin_listener.accept().await else {
                break;
            };
            let svc = Arc::clone(&admin_service);
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(
                        io,
                        service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                            let svc = Arc::clone(&svc);
                            async move {
                                let bytes = req
                                    .into_body()
                                    .collect()
                                    .await
                                    .map(|c| c.to_bytes())
                                    .unwrap_or_default();
                                let body: crate::handlers::im_gateway::messages::SendMessageRequest =
                                    serde_json::from_slice(&bytes).unwrap();
                                Ok::<_, hyper::Error>(
                                    crate::handlers::im_gateway::handle_messages_send_body(
                                        &svc, body,
                                    )
                                    .await,
                                )
                            }
                        }),
                    )
                    .await;
            });
        }
    });

    let route = CallbackRoute {
        im_receive_id_type: Some("chat_id".to_string()),
        im_receive_id: Some("oc_dedup_chat_001".to_string()),
        im_reply_to_message_id: None,
        im_reply_in_thread: false,
        im_thread_id: None,
    };
    let session_key = "im:feishu-cb-dedup:group:oc_dedup_chat_001".to_string();
    let key = CallbackBucketKey {
        provider_id: provider.id.clone(),
        parent_session_key: session_key.clone(),
        route: route.clone(),
    };
    let make_notice = |task_id: &str, summary: &str| WorkerCallbackNotice {
        result_id: None,
        task_id: task_id.to_string(),
        name: format!("构建 {}", task_id.trim_start_matches("wt_cb_")),
        status: ManagerTaskStatus::Completed,
        runner_id: "mock-mgr".to_string(),
        work_dir: temp.path().display().to_string(),
        worktree_branch: None,
        device_name: None,
        summary: Some(summary.to_string()),
        error: None,
        pending_question: None,
        progress_card_message_id: None,
    };
    let send_py = |target_chat: &str, text: &str, tail: &str| {
        format!(
            "import json, sys, urllib.request; \
             sys.stdin.buffer.read(); \
             payload = json.dumps({{\
                 'provider_id': 'feishu-cb-dedup', \
                 'destination': {{'mode': 'direct', 'receive_id_type': 'chat_id', 'receive_id': '{target_chat}'}}, \
                 'parts': [{{'type': 'post', 'text': '{text}'}}]\
             }}).encode(); \
             req = urllib.request.Request('http://{admin_addr}/messages/send', data=payload, headers={{'content-type': 'application/json'}}); \
             urllib.request.urlopen(req).read(); \
             {tail}"
        )
    };
    let count_feishu_sends = || {
        captured
            .lock()
            .iter()
            .filter(|(path, _)| path.contains("/im/v1/messages"))
            .map(|(_, body)| body.clone())
            .collect::<Vec<_>>()
    };

    // 1) Proactive `im send` in turn + empty final reply -> skip duplicate fallback.
    captured.lock().clear();
    configure_mock_runner(
        &service,
        &send_py(
            "oc_dedup_chat_001",
            "主动发送结果气泡-空回复",
            "sys.exit(0)",
        ),
    );
    let notice_a = make_notice("wt_cb_a", "summary A");
    let outcome_a = dispatch_manager_callback_turn(
        &service,
        &key,
        &route,
        std::slice::from_ref(&notice_a),
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(outcome_a, CallbackTurnOutcome::Completed);
    let sent_a = count_feishu_sends();
    assert_eq!(
        sent_a.len(),
        1,
        "expected only proactive send, got: {sent_a:?}"
    );
    assert!(sent_a[0].to_string().contains("主动发送结果气泡-空回复"));

    // 2) Proactive `im send` in turn + runner error -> skip duplicate fallback.
    captured.lock().clear();
    configure_mock_runner(
        &service,
        &send_py(
            "oc_dedup_chat_001",
            "主动发送结果气泡-runner失败",
            "sys.exit(1)",
        ),
    );
    let notice_b = make_notice("wt_cb_b", "summary B");
    let outcome_b = dispatch_manager_callback_turn(
        &service,
        &key,
        &route,
        std::slice::from_ref(&notice_b),
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(outcome_b, CallbackTurnOutcome::Completed);
    let sent_b = count_feishu_sends();
    assert_eq!(
        sent_b.len(),
        1,
        "expected only proactive send on error, got: {sent_b:?}"
    );
    assert!(sent_b[0]
        .to_string()
        .contains("主动发送结果气泡-runner失败"));

    // 3) Proactive `im send` in turn + runner preempted (Stopped) -> skip retry & fallback.
    captured.lock().clear();
    let sentinel = temp.path().join("sent_before_preempt.flag");
    configure_mock_runner(
        &service,
        &send_py(
            "oc_dedup_chat_001",
            "主动发送结果气泡-被抢占",
            &format!(
                "open({:?}, 'w').write('ok'); import time; time.sleep(15)",
                sentinel.display().to_string()
            ),
        ),
    );
    let notice_c = make_notice("wt_cb_c", "summary C");
    let svc_c = Arc::clone(&service);
    let key_c = key.clone();
    let route_c = route.clone();
    let handle_c = tokio::spawn(async move {
        dispatch_manager_callback_turn(
            &svc_c,
            &key_c,
            &route_c,
            std::slice::from_ref(&notice_c),
            Duration::from_secs(2),
        )
        .await
    });
    for _ in 0..200 {
        if sentinel.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        sentinel.exists(),
        "mock runner did not finish proactive im send"
    );
    let mut stopped = false;
    for _ in 0..100 {
        if crate::handlers::im_gateway::request_agent_stop_with_runs_root(
            &service.agent_session_manager,
            &session_key,
            &crate::im_gateway::external_cli::default_runs_root(),
        )
        .await
        .unwrap_or(false)
        {
            stopped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(stopped, "failed to preempt active callback runner");
    let outcome_c = handle_c.await.unwrap();
    assert_eq!(outcome_c, CallbackTurnOutcome::Completed);
    let sent_c = count_feishu_sends();
    assert_eq!(
        sent_c.len(),
        1,
        "expected only proactive send on preemption, got: {sent_c:?}"
    );
    assert!(sent_c[0].to_string().contains("主动发送结果气泡-被抢占"));

    // 3b) No proactive send + runner preempted (Stopped) -> returns Preempted for retry/fallback.
    captured.lock().clear();
    let sentinel_no_send = temp.path().join("preempt_without_send.flag");
    configure_mock_runner(
        &service,
        &format!(
            "import sys, time; sys.stdin.buffer.read(); open({:?}, 'w').write('ok'); time.sleep(15)",
            sentinel_no_send.display().to_string()
        ),
    );
    let notice_c2 = make_notice("wt_cb_c2", "summary C2");
    let svc_c2 = Arc::clone(&service);
    let key_c2 = key.clone();
    let route_c2 = route.clone();
    let handle_c2 = tokio::spawn(async move {
        dispatch_manager_callback_turn(
            &svc_c2,
            &key_c2,
            &route_c2,
            std::slice::from_ref(&notice_c2),
            Duration::from_secs(2),
        )
        .await
    });
    for _ in 0..200 {
        if sentinel_no_send.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(sentinel_no_send.exists());
    let mut stopped_c2 = false;
    for _ in 0..100 {
        if crate::handlers::im_gateway::request_agent_stop_with_runs_root(
            &service.agent_session_manager,
            &session_key,
            &crate::im_gateway::external_cli::default_runs_root(),
        )
        .await
        .unwrap_or(false)
        {
            stopped_c2 = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(stopped_c2);
    assert_eq!(handle_c2.await.unwrap(), CallbackTurnOutcome::Preempted);
    assert!(count_feishu_sends().is_empty());

    // 4) No proactive send + empty reply -> still delivers fallback notice.
    captured.lock().clear();
    configure_mock_runner(&service, "import sys; sys.stdin.buffer.read(); sys.exit(0)");
    let notice_d = make_notice("wt_cb_d", "无主动发送空回复兜底");
    let outcome_d = dispatch_manager_callback_turn(
        &service,
        &key,
        &route,
        std::slice::from_ref(&notice_d),
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(outcome_d, CallbackTurnOutcome::Completed);
    let sent_d = count_feishu_sends();
    assert_eq!(sent_d.len(), 1, "expected fallback send, got: {sent_d:?}");
    assert!(sent_d[0].to_string().contains("「构建 d」已完成"));
    assert!(sent_d[0].to_string().contains("无主动发送空回复兜底"));

    // 5) No proactive send + runner error -> still delivers fallback notice.
    captured.lock().clear();
    configure_mock_runner(&service, "import sys; sys.stdin.buffer.read(); sys.exit(1)");
    let notice_e = make_notice("wt_cb_e", "无主动发送出错兜底");
    let outcome_e = dispatch_manager_callback_turn(
        &service,
        &key,
        &route,
        std::slice::from_ref(&notice_e),
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(outcome_e, CallbackTurnOutcome::Completed);
    let sent_e = count_feishu_sends();
    assert_eq!(
        sent_e.len(),
        1,
        "expected fallback send on error, got: {sent_e:?}"
    );
    assert!(sent_e[0].to_string().contains("「构建 e」已完成"));
    assert!(sent_e[0].to_string().contains("无主动发送出错兜底"));

    // 6) Previous turn's outbound message + outbound to ANOTHER chat sharing the same 8-char prefix
    //    must NOT suppress fallback for `oc_dedup_chat_001`.
    captured.lock().clear();
    configure_mock_runner(
        &service,
        &send_py("oc_dedup_chat_002", "发给另一个会话的消息", "sys.exit(0)"),
    );
    let notice_f = make_notice("wt_cb_f", "跨会话与旧消息不误抑制");
    let outcome_f = dispatch_manager_callback_turn(
        &service,
        &key,
        &route,
        std::slice::from_ref(&notice_f),
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(outcome_f, CallbackTurnOutcome::Completed);
    let sent_f = count_feishu_sends();
    assert_eq!(
        sent_f.len(),
        2,
        "expected send to other chat AND fallback to target chat, got: {sent_f:?}"
    );
    assert!(sent_f
        .iter()
        .any(|m| m.to_string().contains("发给另一个会话的消息")));
    assert!(sent_f
        .iter()
        .any(|m| m.to_string().contains("「构建 f」已完成")
            && m.to_string().contains("跨会话与旧消息不误抑制")));

    // 7) Runner spawn error (`Err(error)` branch) without proactive send -> delivers fallback.
    captured.lock().clear();
    {
        let mut ext = service.external_cli_config_store.load();
        ext.default_runner_id = "mock-mgr".to_string();
        ext.runners.insert(
            "mock-mgr".to_string(),
            ExternalCliAgentSettings {
                enabled: true,
                adapter: "custom".to_string(),
                instructions: None,
                adapter_config: ExternalCliAdapterConfig {
                    executable: Some("/nonexistent-bifrost-callback-runner".to_string()),
                    args: vec![],
                    timeout_secs: Some(5),
                    ..Default::default()
                },
                inject_bifrost_tools: false,
                skill_paths: Vec::new(),
                delivery_mode: ExternalCliDeliveryMode::FinalReply,
            },
        );
        service.external_cli_config_store.save(ext).unwrap();
    }
    let notice_g = make_notice("wt_cb_g", "runner启动报错兜底");
    let outcome_g = dispatch_manager_callback_turn(
        &service,
        &key,
        &route,
        std::slice::from_ref(&notice_g),
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(outcome_g, CallbackTurnOutcome::Completed);
    let sent_g = count_feishu_sends();
    assert_eq!(
        sent_g.len(),
        1,
        "expected fallback on runner spawn error, got: {sent_g:?}"
    );
    assert!(sent_g[0].to_string().contains("「构建 g」已完成"));

    // 8) Repeated preemption through `ManagerCallbackDispatcher::enqueue_task_event`
    //    retries `MAX_PREEMPT_RETRIES` times and sends fallback when no proactive send occurred.
    captured.lock().clear();
    std::env::set_var("BIFROST_MANAGER_CALLBACK_DEBOUNCE_MS", "20");
    let preempt_counter = temp.path().join("preempt_runs.log");
    configure_mock_runner(
        &service,
        &format!(
            "import sys, time; sys.stdin.buffer.read(); open({:?}, 'a').write('x\\n'); time.sleep(15)",
            preempt_counter.display().to_string()
        ),
    );
    let now = now_ms();
    let preempt_task = ManagerTask {
        task_id: "wt_cb_preempt_repeat".to_string(),
        provider_id: provider.id.clone(),
        parent_session_key: session_key.clone(),
        worker_session_key: "mgr-worker:feishu-cb-dedup:wt_cb_preempt_repeat".to_string(),
        name: "Repeated Preempt Task".to_string(),
        role: ManagerTaskRole::Worker,
        depth: 1,
        runner_id: "mock-mgr".to_string(),
        adapter: "mock".to_string(),
        model: None,
        reasoning_effort: None,
        prompt: "work".to_string(),
        work_dir: temp.path().display().to_string(),
        source_repo_dir: None,
        worktree_path: None,
        worktree_branch: None,
        device_selector: None,
        device_name: None,
        remote_call_id: None,
        status: ManagerTaskStatus::Completed,
        im_receive_id_type: Some("chat_id".to_string()),
        im_receive_id: Some("oc_dedup_chat_001".to_string()),
        im_reply_to_message_id: None,
        im_reply_in_thread: false,
        im_thread_id: None,
        progress_card_message_id: None,
        show_progress_card: false,
        notify_parent: true,
        pending_question: None,
        latest_run_id: None,
        summary: Some("多次被抢占最终兜底".to_string()),
        error: None,
        last_event_summary: None,
        adopted_external_session_id: None,
        created_at: now,
        updated_at: now,
        started_at: Some(now),
        finished_at: Some(now),
    };
    service
        .manager_callbacks
        .enqueue_task_event(Arc::clone(&service), &preempt_task)
        .await;
    let mut preempted_attempts = 0usize;
    for _ in 0..3 {
        let target_runs = preempted_attempts + 1;
        for _ in 0..200 {
            let count = std::fs::read_to_string(&preempt_counter)
                .map(|s| s.lines().count())
                .unwrap_or(0);
            if count >= target_runs {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let mut stopped = false;
        for _ in 0..100 {
            if crate::handlers::im_gateway::request_agent_stop_with_runs_root(
                &service.agent_session_manager,
                &session_key,
                &crate::im_gateway::external_cli::default_runs_root(),
            )
            .await
            .unwrap_or(false)
            {
                stopped = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(stopped, "failed to preempt attempt {target_runs}");
        preempted_attempts = target_runs;
    }
    for _ in 0..200 {
        if !count_feishu_sends().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    std::env::remove_var("BIFROST_MANAGER_CALLBACK_DEBOUNCE_MS");
    let sent_h = count_feishu_sends();
    assert_eq!(
        sent_h.len(),
        1,
        "expected repeated preemption fallback notice, got: {sent_h:?}"
    );
    assert!(sent_h[0]
        .to_string()
        .contains("「Repeated Preempt Task」已完成"));
    assert!(sent_h[0].to_string().contains("多次被抢占最终兜底"));

    admin_task.abort();
    feishu_task.abort();
}

#[tokio::test]
async fn manager_mode_routes_all_authorized_sources_through_manager_with_model_inheritance_and_reply_isolation(
) {
    use crate::im_gateway::feishu::normalize_feishu_event;
    use crate::im_gateway::session_state::{
        load_session_state, remember_session_state, ImAgentSessionState,
    };

    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().expect("tempdir");
    let _env_guard = crate::handlers::im_gateway::tests::EnvGuard::set_data_dir(temp.path());
    std::env::set_var("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");

    let calls: Arc<std::sync::Mutex<Vec<(String, String, Value)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let calls_srv = Arc::clone(&calls);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let feishu_addr = listener.local_addr().unwrap();
    let _srv = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let calls_conn = Arc::clone(&calls_srv);
            tokio::spawn(async move {
                let svc = service_fn(move |req: Request<Incoming>| {
                    let calls_req = Arc::clone(&calls_conn);
                    async move {
                        let method = req.method().as_str().to_string();
                        let pq = req
                            .uri()
                            .path_and_query()
                            .map(|v| v.as_str().to_string())
                            .unwrap_or_default();
                        let bytes = req
                            .into_body()
                            .collect()
                            .await
                            .map(|c| c.to_bytes())
                            .unwrap_or_default();
                        let payload: Value =
                            serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
                        calls_req.lock().unwrap().push((
                            method.clone(),
                            pq.clone(),
                            payload.clone(),
                        ));

                        let body = if pq.contains("/auth/v3/tenant_access_token") {
                            json!({"code": 0, "tenant_access_token": "tok_unify", "expire": 7200})
                        } else if pq.contains("/bot/v3/info") {
                            json!({"code": 0, "bot": {"open_id": "ou_bot_self", "app_name": "BifrostBot"}})
                        } else if pq.contains("/drive/v1/files/Z7ELdI6lroCtkwxIXPicTniVnrf/comments/batch_query") {
                            json!({
                                "code": 0,
                                "data": {
                                    "items": [{
                                        "comment_id": "7724558157409782712",
                                        "user_id": "ou_owner",
                                        "is_whole": false,
                                        "quote": "本周重点进展",
                                        "reply_list": {
                                            "replies": [{
                                                "reply_id": "rep_doc_1",
                                                "user_id": "ou_owner",
                                                "content": { "elements": [
                                                    { "type": "person", "person": { "user_id": "ou_bot_self" } },
                                                    { "type": "text_run", "text_run": { "text": " 核对周报来源" } }
                                                ] }
                                            }]
                                        }
                                    }]
                                }
                            })
                        } else if pq.contains("/drive/v1/files/Z7ELdI6lroCtkwxIXPicTniVnrf/comments?") && method == "GET" {
                            json!({"code": 0, "data": {"items": []}})
                        } else if pq.contains("/drive/v1/files/Z7ELdI6lroCtkwxIXPicTniVnrf/comments/7724558157409782712/replies") && method == "POST" {
                            json!({"code": 0, "data": {"reply_id": "rep_bot_doc_1"}})
                        } else if pq.contains("/drive/v2/files/") && pq.contains("/comments/reaction") {
                            json!({"code": 0, "msg": "success"})
                        } else if pq.contains("/im/v1/chats/") {
                            json!({"code": 0, "data": {"name": "研发群"}})
                        } else if pq.contains("/reactions") && method == "POST" {
                            json!({"code": 0, "data": {"reaction_id": "react_1"}})
                        } else if pq.contains("/reactions/") && method == "DELETE" {
                            json!({"code": 0})
                        } else if pq.contains("/im/v1/messages/") && pq.contains("/reply") && method == "POST" {
                            json!({"code": 0, "data": {"message_id": "om_reply_group", "thread_id": "omt_grp_auto"}})
                        } else if pq.contains("/im/v1/messages") && method == "POST" {
                            json!({"code": 0, "data": {"message_id": "om_reply_p2p"}})
                        } else {
                            json!({"code": 0, "data": {}})
                        };

                        Ok::<_, std::convert::Infallible>(
                            Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(body.to_string())))
                                .unwrap(),
                        )
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });

    let service = Arc::new(ImGatewayService::new(temp.path()));
    let provider = ImProviderConfig {
        id: "feishu-unify".to_string(),
        provider_type: ImProviderType::Feishu,
        display_name: "Feishu Unify".to_string(),
        enabled: true,
        base_url: Some(format!("http://{feishu_addr}/open-apis")),
        app_id: Some("cli_unify".to_string()),
        secret_ref: Some("sec_unify".to_string()),
        owner_open_id: Some("ou_owner".to_string()),
        owner_auth_enabled: true,
        non_owner_dm_policy: Default::default(),
        event_connection_enabled: false,
        event_types: Vec::new(),
        agent_config: Some(ImProviderAgentConfig {
            mode: Some(ImProviderAgentMode::Manager),
            manager_session_scope: Some(
                crate::im_gateway::types::ImProviderManagerSessionScope::Unified,
            ),
            ..Default::default()
        }),
        group_thread_auto_follow: None,
        created_at: now_ms(),
        updated_at: now_ms(),
    };
    service.provider_store.add(provider.clone()).unwrap();

    // 1. Seed primary Manager session with custom model & reasoning effort overrides
    //    (simulating Owner having run `/model gemini-4-neon` and `/effort low` in P2P).
    let manager_session = "feishu-unify:ou_owner";
    remember_session_state(ImAgentSessionState {
        session_key: manager_session.to_string(),
        adapter: "codex".to_string(),
        runner_id: Some("codex".to_string()),
        external_thread_id: Some("thr_manager_main_001".to_string()),
        model_override: Some("gemini-4-neon".to_string()),
        model_override_source: Some("session slash command".to_string()),
        reasoning_effort_override: Some("low".to_string()),
        reasoning_effort_override_source: Some("session slash command".to_string()),
        updated_at: now_ms(),
        ..Default::default()
    })
    .unwrap();

    // Verify routing rules for every source & caller role:
    let doc_evt = normalize_feishu_event(
        &json!({
            "schema": "2.0",
            "header": { "event_id": "ev_doc_unify_1", "event_type": "drive.notice.comment_add_v1" },
            "event": {
                "comment_id": "7724558157409782712",
                "reply_id": "rep_doc_1",
                "file_token": "Z7ELdI6lroCtkwxIXPicTniVnrf",
                "file_type": "docx",
                "is_mentioned": true,
                "notice_meta": {
                    "notice_type": "add_reply",
                    "from_user_type": "user",
                    "from_user_id": { "open_id": "ou_owner" },
                    "to_user_id": { "open_id": "ou_bot_self" }
                }
            }
        }),
        &provider.id,
    )
    .expect("normalize doc event");
    let p2p_evt = ImEvent {
        event_id: "ev_p2p_unify_1".to_string(),
        provider_id: provider.id.clone(),
        provider_type: ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: ImEventSource {
            chat_id: Some("oc_p2p_owner".to_string()),
            chat_type: Some("p2p".to_string()),
            user_id: Some("ou_owner".to_string()),
            message_id: Some("om_p2p_1".to_string()),
            ..Default::default()
        },
        message: Some(ImEventMessage {
            text: "私聊追问：刚写的周报好了吗".to_string(),
            raw_type: Some("text".to_string()),
            ..Default::default()
        }),
        received_at: now_ms(),
        raw_digest: None,
    };
    let owner_group_evt = ImEvent {
        event_id: "ev_grp_owner_1".to_string(),
        provider_id: provider.id.clone(),
        provider_type: ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: ImEventSource {
            chat_id: Some("oc_group_rd".to_string()),
            chat_type: Some("group".to_string()),
            user_id: Some("ou_owner".to_string()),
            user_name: Some("Owner".to_string()),
            sender_type: Some("user".to_string()),
            message_id: Some("om_grp_owner_1".to_string()),
        },
        message: Some(ImEventMessage {
            text: "@_user_1 群里帮我看下接口延迟".to_string(),
            raw_type: Some("text".to_string()),
            mentions: vec![crate::im_gateway::types::ImMention {
                key: "@_user_1".to_string(),
                open_id: Some("ou_bot_self".to_string()),
                name: Some("BifrostBot".to_string()),
                is_bot: true,
                tenant_key: None,
            }],
            ..Default::default()
        }),
        received_at: now_ms(),
        raw_digest: None,
    };
    let mut guest_group_evt = owner_group_evt.clone();
    guest_group_evt.event_id = "ev_grp_guest_1".to_string();
    guest_group_evt.source.user_id = Some("ou_guest".to_string());
    guest_group_evt.source.message_id = Some("om_grp_guest_1".to_string());

    assert_eq!(
        session_key_for_provider_event(&provider, &p2p_evt),
        manager_session
    );
    assert_eq!(
        session_key_for_provider_event(&provider, &doc_evt),
        manager_session
    );
    assert_eq!(
        group_dispatch_session_key_with_store(
            &provider,
            &owner_group_evt,
            &service.group_context_store,
        )
        .as_deref(),
        Some(manager_session)
    );
    // Non-owner group event stays isolated from Owner's Manager session!
    let guest_group_session = group_dispatch_session_key_with_store(
        &provider,
        &guest_group_evt,
        &service.group_context_store,
    )
    .expect("guest group session key");
    assert_ne!(guest_group_session, manager_session);
    assert!(guest_group_session.contains(":group:oc_group_rd"));

    // Non-owner isolated session inherits non-sensitive Manager model/effort overrides as fallback,
    // while NEVER inheriting Owner's external_thread_id / conversation history!
    let inherited = load_effective_session_override_state(
        &provider,
        &guest_group_session,
        "codex",
        Some("codex"),
    )
    .expect("inherited model/effort override");
    assert_eq!(inherited.model_override.as_deref(), Some("gemini-4-neon"));
    assert_eq!(inherited.reasoning_effort_override.as_deref(), Some("low"));
    assert!(inherited.external_thread_id.is_none());
    assert!(load_session_state(&guest_group_session, "codex", Some("codex")).is_none());

    // Direct mode still isolates doc_comment and group into `:direct:` namespace.
    let mut direct_provider = provider.clone();
    direct_provider.agent_config = Some(ImProviderAgentConfig {
        mode: Some(ImProviderAgentMode::Direct),
        ..Default::default()
    });
    assert_eq!(
        session_key_for_provider_event(&direct_provider, &doc_evt),
        "im:feishu-unify:direct:doc:docx:Z7ELdI6lroCtkwxIXPicTniVnrf:7724558157409782712"
    );
    assert_eq!(
        session_key_for_provider_event(&direct_provider, &p2p_evt),
        "direct:feishu-unify:ou_owner"
    );

    // 2. Verify Manager runtime context accurately labels doc_comment & group triggers
    //    and suppresses P2P-only smart follow-ups on group/doc_comment even though
    //    session_key is the unified `feishu-unify:ou_owner`!
    let doc_mgr_ctx = render_manager_runtime_context_for_source(
        temp.path(),
        Some(19900),
        &service.manager_store,
        &provider,
        manager_session,
        Some((
            "chat_id",
            "doc:docx:Z7ELdI6lroCtkwxIXPicTniVnrf:7724558157409782712",
        )),
        None,
        None,
        None,
        None,
        false,
        managed_instructions::Mode::Full,
    )
    .expect("doc manager context");
    assert!(doc_mgr_ctx.contains("Manager Session Key: feishu-unify:ou_owner"));
    assert!(doc_mgr_ctx.contains("Current Turn Trigger Source: Feishu Document Comment"));
    assert!(!doc_mgr_ctx.contains("Smart follow-up bubbles (Feishu P2P)"));

    let group_mgr_ctx = render_manager_runtime_context_for_source(
        temp.path(),
        Some(19900),
        &service.manager_store,
        &provider,
        manager_session,
        Some(("chat_id", "oc_group_rd")),
        None,
        None,
        None,
        None,
        true,
        managed_instructions::Mode::Full,
    )
    .expect("group manager context");
    assert!(group_mgr_ctx.contains("Manager Session Key: feishu-unify:ou_owner"));
    assert!(group_mgr_ctx.contains("Current Turn Trigger Source: Feishu Group / Thread"));
    assert!(!group_mgr_ctx.contains("Smart follow-up bubbles (Feishu P2P)"));

    // 3. Verify non-owner cannot switch provider mode via `/mode direct`.
    let mut guest_mode_evt = guest_group_evt.clone();
    guest_mode_evt.event_id = "ev_guest_mode".to_string();
    let handled = handle_idle_im_command(
        "/mode direct",
        &guest_group_session,
        &service.agent_config_store.load(),
        IdleImCommandContext {
            client: &service.provider_client(&provider),
            provider: &provider,
            provider_store: &service.provider_store,
            group_context_store: &service.group_context_store,
            external_cli_config_store: &service.external_cli_config_store,
            event: &guest_mode_evt,
            message_log_store: &service.message_log_store,
            agent_session_manager: &service.agent_session_manager,
            queue_manager: &service.queue_manager,
        },
    )
    .await;
    assert!(handled);
    assert!(service
        .provider_store
        .get(&provider.id)
        .unwrap()
        .is_manager_mode());

    // 4. End-to-end concurrency test: send doc_comment + P2P + Owner group back-to-back
    //    into the SAME unified Manager session with a 200ms mock runner so turn 2 & turn 3
    //    arrive while turn 1 is actively running! Verify ZERO cross-channel reply leakage
    //    and every turn receives the exact unified Manager session + its own reply target!
    configure_mock_runner(
        &service,
        "import sys, time; msg = sys.stdin.buffer.read().decode('utf-8', errors='replace'); time.sleep(0.2); tag = 'DOC_REPLY_OK' if '核对周报来源' in msg else ('P2P_REPLY_OK' if '私聊追问' in msg else 'GROUP_REPLY_OK'); sys.stdout.buffer.write((tag + '\\n').encode('utf-8'))",
    );
    let (ev_tx, ev_rx) = mpsc::unbounded_channel();
    let loop_handle = tokio::spawn(run_event_loop_with_options(
        ev_rx,
        service.provider_client(&provider),
        provider.clone(),
        Arc::clone(&service.event_store),
        Arc::clone(&service.message_log_store),
        Arc::clone(&service.group_context_store),
        Arc::clone(&service.feishu_group_permission_store),
        Arc::clone(&service.route_store),
        Arc::clone(&service.provider_store),
        Arc::clone(&service.agent_config_store),
        Arc::clone(&service.schedule_store),
        Arc::clone(&service.scheduler),
        Arc::clone(&service.target_store),
        Arc::clone(&service.connection_manager),
        Arc::clone(&service.agent_session_manager),
        Arc::clone(&service.external_cli_config_store),
        Arc::clone(&service.queue_manager),
        Arc::clone(&service.progress_registry),
        EventLoopOptions {
            send_online_notification: false,
            manager_context: Some(EventLoopManagerContext {
                data_dir: temp.path().to_path_buf(),
                proxy_port: None,
                manager_store: Arc::clone(&service.manager_store),
                service: Some(Arc::clone(&service)),
            }),
            owner_approval: None,
            thread_triage_evaluator: None,
        },
    ));
    ev_tx.send(doc_evt).unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;
    ev_tx.send(p2p_evt).unwrap();
    ev_tx.send(owner_group_evt).unwrap();
    drop(ev_tx);
    tokio::time::timeout(Duration::from_secs(20), loop_handle)
        .await
        .expect("concurrent unified manager loop finished")
        .expect("concurrent unified manager loop ok");

    let recorded = calls.lock().unwrap().clone();
    // Doc comment reply went ONLY to Drive Comment Reply API, NEVER containing P2P/Group replies!
    let doc_replies: Vec<String> = recorded
        .iter()
        .filter(|(m, p, _)| {
            m == "POST"
                && p.contains(
                    "/drive/v1/files/Z7ELdI6lroCtkwxIXPicTniVnrf/comments/7724558157409782712/replies",
                )
        })
        .map(|(_, _, b)| b.to_string())
        .collect();
    assert!(
        doc_replies.iter().any(|b| b.contains("DOC_REPLY_OK")),
        "expected DOC_REPLY_OK in doc comment replies, got: {doc_replies:?}"
    );
    assert!(
        !doc_replies
            .iter()
            .any(|b| b.contains("P2P_REPLY_OK") || b.contains("GROUP_REPLY_OK")),
        "P2P/Group reply leaked into doc comment: {doc_replies:?}"
    );

    // P2P reply went ONLY to oc_p2p_owner!
    let p2p_replies: Vec<String> = recorded
        .iter()
        .filter(|(m, p, b)| {
            m == "POST"
                && p.contains("/im/v1/messages")
                && !p.contains("/reply")
                && b["receive_id"].as_str() == Some("oc_p2p_owner")
        })
        .map(|(_, _, b)| b.to_string())
        .collect();
    assert!(
        p2p_replies.iter().any(|b| b.contains("P2P_REPLY_OK")),
        "expected P2P_REPLY_OK to oc_p2p_owner, got: {p2p_replies:?}"
    );
    assert!(
        !p2p_replies
            .iter()
            .any(|b| b.contains("DOC_REPLY_OK") || b.contains("GROUP_REPLY_OK")),
        "Doc/Group reply leaked into P2P: {p2p_replies:?}"
    );

    // Owner group reply went ONLY to group reply endpoint for om_grp_owner_1!
    let group_replies: Vec<String> = recorded
        .iter()
        .filter(|(m, p, _)| m == "POST" && p.contains("/im/v1/messages/om_grp_owner_1/reply"))
        .map(|(_, _, b)| b.to_string())
        .collect();
    assert!(
        group_replies.iter().any(|b| b.contains("GROUP_REPLY_OK")),
        "expected GROUP_REPLY_OK to om_grp_owner_1/reply, got: {group_replies:?}"
    );
    assert!(
        !group_replies
            .iter()
            .any(|b| b.contains("DOC_REPLY_OK") || b.contains("P2P_REPLY_OK")),
        "Doc/P2P reply leaked into group: {group_replies:?}"
    );

    // All 3 turns executed on the SINGLE unified Manager session `feishu-unify:ou_owner`,
    // and NO detached `im:feishu-unify:doc:...` or `im:feishu-unify:group:...` session was created!
    assert!(service
        .agent_session_manager
        .get_session_detail(manager_session)
        .is_some());
    assert!(service
        .agent_session_manager
        .get_session_detail(
            "im:feishu-unify:doc:docx:Z7ELdI6lroCtkwxIXPicTniVnrf:7724558157409782712"
        )
        .is_none());
    assert!(service
        .agent_session_manager
        .get_session_detail("im:feishu-unify:group:oc_group_rd")
        .is_none());
}

#[tokio::test]
async fn worker_result_http_reads_exact_turn_and_unicode_pages() {
    use crate::im_gateway::manager_store::sample_task;
    let temp = tempfile::tempdir().unwrap();
    let service = Arc::new(ImGatewayService::new(temp.path()));
    let store = &service.manager_store;
    let task = sample_task("wt_result", "feishu-test", ManagerTaskStatus::Completed);
    store.create_task(&task).unwrap();
    store
        .save_worker_result(&task, "first", "甲🌱乙\n尾")
        .unwrap();
    store
        .save_worker_result(&task, "second", "second response")
        .unwrap();
    assert!(store
        .save_worker_result(&task, "first", "overwrite")
        .is_err());
    let mut other = task.clone();
    other.parent_session_key = "wrong-session".into();
    assert!(store.save_worker_result(&other, "wrong", "ignore").is_err());
    let (addr, srv) = spawn_im_gateway_server(Arc::clone(&service)).await;
    let path = "/api/im-gateway/manager/tasks/wt_result/result";
    let fetch = |q: &str| {
        let url = format!("{path}?{q}");
        async move { http_json(addr, "GET", &url, None).await }
    };
    let (code, page) = fetch("run=first&offset=1&limit=2").await;
    assert_eq!(code, 200);
    assert_eq!(
        page,
        json!({"taskId":"wt_result","resultId":"first","content":"🌱乙","totalChars":5,"offset":1,"nextOffset":3})
    );
    let (_, tail) = fetch("run=first&offset=3").await;
    assert_eq!(tail["content"], "\n尾");
    assert!(tail["nextOffset"].is_null());
    assert_eq!(fetch("run=first").await.1["content"], "甲🌱乙\n尾");
    assert_eq!(fetch("run=second").await.1["content"], "second response");
    assert_eq!(fetch("run=first&offset=5").await.1["content"], "");
    for q in [
        "",
        "run=",
        "run=first&limit=0",
        "run=first&offset=-1",
        "run=first&offset=6",
        "run=first&limit=x",
    ] {
        assert_eq!(fetch(q).await.0, 400, "{q}");
    }
    assert_eq!(fetch("run=unknown").await.0, 404);
    assert_eq!(
        http_json(
            addr,
            "GET",
            "/api/im-gateway/manager/tasks/other/result?run=first",
            None
        )
        .await
        .0,
        404
    );
    assert_eq!(http_json(addr, "POST", path, None).await.0, 405);
    store.delete_task("wt_result").unwrap();
    assert_eq!(fetch("run=first").await.0, 404);
    srv.abort();
}

#[tokio::test]
async fn manager_list_tasks_views_filters_and_pagination() {
    let temp = tempfile::tempdir().expect("temp data dir");
    let service = Arc::new(ImGatewayService::new(temp.path()));
    let (addr, srv) = spawn_im_gateway_server(Arc::clone(&service)).await;

    let make_task = |id: &str,
                     name: &str,
                     status: ManagerTaskStatus,
                     runner: &str,
                     adapter: &str,
                     branch: Option<&str>,
                     work_dir: &str,
                     updated_at: u64| ManagerTask {
        task_id: id.to_string(),
        provider_id: "feishu-list".to_string(),
        parent_session_key: "feishu-list:ou_owner".to_string(),
        worker_session_key: format!("mgr-worker:feishu-list:{id}"),
        name: name.to_string(),
        role: ManagerTaskRole::Worker,
        depth: 1,
        runner_id: runner.to_string(),
        adapter: adapter.to_string(),
        model: Some("gpt-5.4".to_string()),
        reasoning_effort: Some("high".to_string()),
        prompt: format!("FULL_PROMPT_{id}_").repeat(300),
        work_dir: work_dir.to_string(),
        source_repo_dir: Some(work_dir.to_string()),
        worktree_path: Some(temp.path().join("worktrees").join(id).display().to_string()),
        worktree_branch: branch.map(str::to_string),
        device_selector: None,
        device_name: None,
        remote_call_id: None,
        status,
        im_receive_id_type: None,
        im_receive_id: None,
        im_reply_to_message_id: None,
        im_reply_in_thread: false,
        im_thread_id: None,
        progress_card_message_id: Some(format!("om_card_{id}")),
        show_progress_card: true,
        notify_parent: true,
        pending_question: None,
        latest_run_id: Some(format!("run_{id}")),
        summary: Some(format!("FULL_SUMMARY_{id}_").repeat(300)),
        error: if status == ManagerTaskStatus::Failed {
            Some("ERR_DETAIL_".repeat(40))
        } else {
            None
        },
        last_event_summary: Some(format!("Event line 1 for {id}\n{}", "x".repeat(220))),
        adopted_external_session_id: None,
        created_at: updated_at - 100,
        updated_at,
        started_at: Some(updated_at - 50),
        finished_at: if status.is_terminal() {
            Some(updated_at)
        } else {
            None
        },
    };

    for task in [
        make_task(
            "wt_run",
            "优化 Codex 续传",
            ManagerTaskStatus::Running,
            "Codex",
            "codex",
            Some("feat/codex-resume"),
            "/srv/bifrost",
            6_000,
        ),
        make_task(
            "wt_queue",
            "Queued analysis",
            ManagerTaskStatus::Queued,
            "codex-fast",
            "codex",
            Some("feat/queue-check"),
            "/srv/bifrost",
            5_000,
        ),
        make_task(
            "wt_wait",
            "Need user choice",
            ManagerTaskStatus::NeedsInput,
            "Claude",
            "claude-code",
            Some("fix/auth-flow"),
            "/srv/auth",
            4_000,
        ),
        make_task(
            "wt_done",
            "Completed refactor",
            ManagerTaskStatus::Completed,
            "Codex",
            "codex",
            Some("feat/agent-list"),
            "/srv/bifrost",
            3_000,
        ),
        make_task(
            "wt_fail",
            "Broken build",
            ManagerTaskStatus::Failed,
            "Traex",
            "traex",
            Some("fix/windows-build"),
            "/srv/win",
            2_000,
        ),
        make_task(
            "wt_arch",
            "Archived task",
            ManagerTaskStatus::Archived,
            "Codex",
            "codex",
            Some("chore/old"),
            "/srv/old",
            1_000,
        ),
    ] {
        service.manager_store.create_task(&task).unwrap();
    }

    // 1. Default HTTP API (no view param) stays backward-compatible ("full") for WebUI
    let (st, full_resp) = http_json(
        addr,
        "GET",
        "/_bifrost/api/im-gateway/manager/tasks?provider_id=feishu-list",
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(full_resp["view"], "full");
    assert_eq!(full_resp["total"], 5);
    assert_eq!(full_resp["returned"], 5);
    assert_eq!(full_resp["offset"], 0);
    assert!(full_resp["limit"].is_null());
    assert_eq!(full_resp["hasMore"], false);
    assert_eq!(full_resp["countsByStatus"]["running"], 1);
    assert_eq!(full_resp["countsByStatus"]["completed"], 1);
    assert!(full_resp["tasks"][0]["prompt"]
        .as_str()
        .unwrap()
        .contains("FULL_PROMPT_wt_run"));
    assert!(full_resp["tasks"][0]["summary"]
        .as_str()
        .unwrap()
        .contains("FULL_SUMMARY_wt_run"));

    // 2. Compact view omits prompt & summary, truncates lastEventSummary, preserves core metadata
    let (st, compact_resp) = http_json(
        addr,
        "GET",
        "/_bifrost/api/im-gateway/manager/tasks?provider_id=feishu-list&view=compact",
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(compact_resp["view"], "compact");
    assert_eq!(compact_resp["total"], 5);
    let compact_first = &compact_resp["tasks"][0];
    assert_eq!(compact_first["taskId"], "wt_run");
    assert!(compact_first.get("prompt").is_none());
    assert!(compact_first.get("summary").is_none());
    assert_eq!(compact_first["model"], "gpt-5.4");
    assert_eq!(compact_first["worktreeBranch"], "feat/codex-resume");
    let ev = compact_first["lastEventSummary"].as_str().unwrap();
    assert!(ev.ends_with("..."));
    assert!(ev.chars().count() <= 160);
    assert!(compact_resp.to_string().len() < full_resp.to_string().len() / 5);

    // 3. Status-only view returns minimal task fields + countsByStatus
    let (st, status_resp) = http_json(
        addr,
        "GET",
        "/_bifrost/api/im-gateway/manager/tasks?provider_id=feishu-list&view=status",
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(status_resp["view"], "status");
    let status_first = &status_resp["tasks"][0];
    assert_eq!(status_first["taskId"], "wt_run");
    assert_eq!(status_first["status"], "running");
    assert_eq!(status_first["runnerId"], "Codex");
    assert!(status_first.get("prompt").is_none());
    assert!(status_first.get("summary").is_none());
    assert!(status_first.get("workDir").is_none());
    assert!(status_first.get("lastEventSummary").is_none());
    assert_eq!(status_resp["countsByStatus"]["needs_input"], 1);

    // 4. Status aliases: active, finished (respecting include_archived), and comma-separated
    let (st, active_resp) = http_json(
        addr,
        "GET",
        "/_bifrost/api/im-gateway/manager/tasks?provider_id=feishu-list&view=status&status=active",
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(active_resp["total"], 3);
    let active_ids: Vec<&str> = active_resp["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["taskId"].as_str().unwrap())
        .collect();
    assert_eq!(active_ids, vec!["wt_run", "wt_queue", "wt_wait"]);

    let (st, fin_resp) = http_json(
        addr,
        "GET",
        "/_bifrost/api/im-gateway/manager/tasks?provider_id=feishu-list&view=status&status=finished",
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(fin_resp["total"], 2);

    let (st, fin_arch_resp) = http_json(
        addr,
        "GET",
        "/_bifrost/api/im-gateway/manager/tasks?provider_id=feishu-list&view=status&status=finished&include_archived=true",
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(fin_arch_resp["total"], 3);

    let (st, multi_resp) = http_json(
        addr,
        "GET",
        "/_bifrost/api/im-gateway/manager/tasks?provider_id=feishu-list&view=compact&status=running,failed",
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(multi_resp["total"], 2);

    // 5. Runner (case-insensitive) + search + limit/offset pagination
    let (st, paged_resp) = http_json(
        addr,
        "GET",
        "/_bifrost/api/im-gateway/manager/tasks?provider_id=feishu-list&view=compact&runner=CODEX&limit=2&offset=1",
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(paged_resp["total"], 3);
    assert_eq!(paged_resp["returned"], 2);
    assert_eq!(paged_resp["offset"], 1);
    assert_eq!(paged_resp["limit"], 2);
    assert_eq!(paged_resp["hasMore"], false);
    assert_eq!(paged_resp["countsByStatus"]["running"], 1);
    assert_eq!(paged_resp["countsByStatus"]["queued"], 1);
    assert_eq!(paged_resp["countsByStatus"]["completed"], 1);
    let paged_ids: Vec<&str> = paged_resp["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["taskId"].as_str().unwrap())
        .collect();
    assert_eq!(paged_ids, vec!["wt_queue", "wt_done"]);

    let (st, first_page) = http_json(
        addr,
        "GET",
        "/_bifrost/api/im-gateway/manager/tasks?provider_id=feishu-list&view=compact&runner=codex&limit=1&offset=0",
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(first_page["total"], 3);
    assert_eq!(first_page["returned"], 1);
    assert_eq!(first_page["hasMore"], true);

    let (st, search_resp) = http_json(
        addr,
        "GET",
        "/_bifrost/api/im-gateway/manager/tasks?provider_id=feishu-list&view=compact&search=windows-build",
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(search_resp["total"], 1);
    assert_eq!(search_resp["tasks"][0]["taskId"], "wt_fail");

    // 6. Invalid view / status / limit / offset -> 400
    for bad_query in [
        "view=unknown",
        "status=invalid_state",
        "limit=0",
        "limit=abc",
        "offset=abc",
    ] {
        let (bad_st, _) = http_json(
            addr,
            "GET",
            &format!("/_bifrost/api/im-gateway/manager/tasks?{bad_query}"),
            None,
        )
        .await;
        assert_eq!(bad_st, 400, "expected 400 for query: {bad_query}");
    }

    srv.abort();
}

/// Run against the freshly built CLI. Only the paired-device transport is
/// replaced. The remote gateway and origin have distinct stores.
#[cfg(unix)]
#[tokio::test]
#[ignore = "requires BIFROST_MAILBOX_TEST_CLI pointing to a freshly built CLI"]
async fn mailbox_remote_exec_cli_round_trip() {
    let bin = std::fs::canonicalize(std::env::var("BIFROST_MAILBOX_TEST_CLI").unwrap()).unwrap();
    mailbox_remote_round_trip(&bin).await;
}

/// Exercise both gateways and the controller protocol even on lib-only CI builds.
#[cfg(unix)]
#[tokio::test]
async fn mailbox_remote_exec_protocol_round_trip() {
    mailbox_remote_round_trip(std::path::Path::new("")).await;
}

#[cfg(unix)]
async fn mailbox_remote_round_trip(bin: &std::path::Path) {
    let _guard = env_lock().lock().await;
    let dir = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let origin = Arc::new(ImGatewayService::new(dir.path()));
    let guest = Arc::new(ImGatewayService::new(remote.path()));
    add_feishu_provider(
        &origin,
        "fs-remote",
        "http://127.0.0.1:9/open-apis",
        None,
        None,
    );
    configure_mock_runner(&origin, "raise RuntimeError('must run remotely')");
    configure_mock_runner(
        &guest,
        &format!(
            r#"
import json, os, subprocess, sys
sys.stdin.buffer.read()
cli={bin:?}
assert 'BIFROST_WORKER_RELAY' in os.environ
assert os.environ['BIFROST_MANAGER_PROVIDER']=='fs-remote'
assert os.environ['BIFROST_PARENT_SESSION']=='fs-remote:ou_owner'
assert os.environ['BIFROST_MANAGER_TASK_ID'].startswith('wt_')
if cli:
    cmd=[cli,'agent','report','fixture remote progress','--silent','--json']
    bad=subprocess.run(cmd+['--task','wt_wrong'],capture_output=True)
    assert bad.returncode!=0
    ok=subprocess.run(cmd,capture_output=True,text=True,check=True)
    assert json.loads(ok.stdout)['forwarded']
print(json.dumps({{'type':'assistant_final','content':'guest complete'}}))
"#
        ),
    );
    let (addr, server) = spawn_im_gateway_server(guest.clone()).await;
    let (invalid, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/chat/stream",
        Some(
            json!({"message":"invalid","sessionKey":"mgr-worker:fs:wrong",
        "params":{"remoteMailbox":{"provider":"fs","parent":"fs:owner","task":"wt_fixture",
        "relay":"12123:12345678-aaaa-bbbb-cccc-000000000000"}}}),
        ),
    )
    .await;
    assert_eq!(invalid, 400);
    let (parent, worker) = spawn_im_gateway_server(origin.clone()).await;
    let script = format!(
        r#"#!/usr/bin/env python3
import os,sys
args=sys.argv[1:]
assert args[:4]==['remote','--client-id','test-device','exec'],args
args=args[4:]
env={{'PATH':os.environ['PATH'],'HOME':{home:?},'BIFROST_DATA_DIR':{home:?}}}
while args[0]!='--':
    flag,value=args[:2]
    args=args[2:]
    if flag=='--cwd':
        continue
    assert flag=='--env'
    k,v=value.split('=',1)
    assert k in ('BIFROST_MANAGER_TASK_ID','BIFROST_PARENT_SESSION','BIFROST_MANAGER_PROVIDER')
    env[k]=v
assert args[1:4]==['bifrost','agent','run']
assert env['BIFROST_PARENT_SESSION']=='fs-remote:ou_owner'
assert env['BIFROST_MANAGER_PROVIDER']=='fs-remote'
assert env['BIFROST_MANAGER_TASK_ID'].startswith('wt_')
print('BIFROST_REPORT_V1 not-json',flush=True)
print('BIFROST_REPORT_V1 {{"fromKind":"manager","body":"cross-session"}}',flush=True)
if {bin:?}:
    os.execve({bin:?},[{bin:?},'--host','127.0.0.1','--port','{port}']+args[2:],env)
import json, http.client
task=env['BIFROST_MANAGER_TASK_ID']
identity=dict(task=task,provider=env['BIFROST_MANAGER_PROVIDER'],parent=env['BIFROST_PARENT_SESSION'],
              relay='12345:12345678-aaaa-bbbb-cccc-000000000000')
req=dict(message='fixture',sessionKey=args[args.index('--session')+1],params=dict(remoteMailbox=identity))
conn=http.client.HTTPConnection('127.0.0.1',{port},timeout=5)
conn.request('POST','/api/im-gateway/chat/stream',json.dumps(req),{{'Content-Type':'application/json'}})
resp=conn.getresponse()
assert resp.status==200 and b'guest complete' in resp.read()
frame=dict(fromKind='worker',fromTaskId=task,toSessionKey=identity['parent'],providerId=identity['provider'],
           body='fixture remote progress',deliveryMode='inbox')
print('BIFROST_REPORT_V1 '+json.dumps(frame))
print(json.dumps(dict(eventType='tool_output',response='BIFROST_REPORT_V1 '+json.dumps(frame))))
print(json.dumps(dict(eventType='run_finished',response='guest complete')))
"#,
        home = remote.path(),
        port = addr.port()
    );
    let fake = write_fake_remote_script(dir.path(), "mailbox-remote", &script, "");
    std::fs::write(
        dir.path().join("remote-connections.json"),
        json!({"version":2,"connections":[{
            "client_instance_id":"test-device","device_name":"test-guest","platform":"linux",
            "grant_id":"synthetic","grant_mode":"permanent","caller_fingerprint":"synthetic",
            "connected_at":1700000000,"grant_session_expires_at":"2099-01-01T00:00:00Z"
        }]})
        .to_string(),
    )
    .unwrap();
    let previous = std::env::var_os("BIFROST_MANAGER_REMOTE_BIN");
    std::env::set_var("BIFROST_MANAGER_REMOTE_BIN", fake);
    let (status,result)=http_json(parent,"POST","/api/im-gateway/manager/tasks/spawn",
        Some(json!({"prompt":"run fixture","providerId":"fs-remote","parentSessionKey":"fs-remote:ou_owner",
        "device":"test-guest","workDir":remote.path(),"silent":true,"notifyParent":false}))).await;
    assert_eq!(status, 202, "{result}");
    let id = result["task"]["taskId"].as_str().unwrap();
    let mut task = origin.manager_store.get_task(id).unwrap().unwrap();
    for _ in 0..200 {
        if task.status.is_terminal() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        task = origin.manager_store.get_task(id).unwrap().unwrap();
    }
    if let Some(prev) = previous {
        std::env::set_var("BIFROST_MANAGER_REMOTE_BIN", prev)
    } else {
        std::env::remove_var("BIFROST_MANAGER_REMOTE_BIN")
    }
    server.abort();
    worker.abort();
    assert_eq!(
        task.status,
        ManagerTaskStatus::Completed,
        "{:?} {:?}",
        task.error,
        task.summary
    );
    let list = |svc: &ImGatewayService| {
        svc.manager_store
            .list_mailbox_messages("fs-remote:ou_owner", None, 10, now_ms())
            .unwrap()
    };
    assert!(list(&guest).is_empty());
    let mails = list(&origin);
    assert_eq!(mails.len(), 1, "{:?}", task.summary);
    assert_eq!(mails[0].body, "fixture remote progress");
    assert_eq!(mails[0].from_id, id);
}

#[tokio::test]
#[ignore = "manual loopback Manager foreground latency comparison"]
async fn mailbox_policy_foreground_benchmark() {
    let _guard = env_lock().lock().await;
    let d = tempfile::tempdir().unwrap();
    let (url, calls, feishu) = spawn_fake_feishu_server().await;
    let service = Arc::new(ImGatewayService::new_with_agent_proxy_port(
        d.path(),
        Some(19900),
    ));
    let cfg = add_feishu_provider(&service, "fs-latency", &url, None, Some(4));
    configure_mock_runner(
        &service,
        r#"import json,sys
sys.stdin.buffer.read()
print(json.dumps({"type":"assistant_final","content":"synthetic reply"}))
"#,
    );
    let (addr, server) = spawn_im_gateway_server(service.clone()).await;
    let ws =
        crate::im_gateway::manager_workspace::ensure_manager_workspace(d.path(), &cfg).unwrap();
    for i in 0..64 {
        service
            .manager_store
            .send_mailbox_message(
                crate::im_gateway::NewMailboxMessage {
                    mail_id: None,
                    workspace_dir: ws.display().to_string(),
                    provider_id: cfg.id.clone(),
                    to_session_key: "fs-latency:ou_owner".into(),
                    from_kind: crate::im_gateway::MailboxSenderKind::Manager,
                    from_id: "synthetic:peer".into(),
                    from_label: None,
                    kind: crate::im_gateway::MailboxMessageKind::Progress,
                    topic: None,
                    body: "x".repeat(512),
                    delivery_mode: crate::im_gateway::MailboxDeliveryMode::Inbox,
                    dedupe_key: None,
                    hop_count: 0,
                    ttl_ms: None,
                },
                now_ms() + i,
                0,
                20,
            )
            .unwrap();
    }
    let mut times = vec![];
    let count = || {
        calls
            .lock()
            .iter()
            .filter(|(p, b)| p.ends_with("/im/v1/messages") && b["msg_type"] == "post")
            .count()
    };
    for n in 0..21 {
        let before = count();
        let at = std::time::Instant::now();
        let (st,_)=http_json(addr,"POST","/api/im-gateway/debug/mock-inbound",Some(json!({"providerId":"fs-latency","chatId":"oc_synthetic","chatType":"p2p","userId":"ou_owner","messageId":format!("om_{n}"),"eventId":format!("evt_{n}"),"text":format!("status {n}")}))).await;
        assert_eq!(st, 200);
        while count() == before {
            assert!(at.elapsed() < Duration::from_secs(12));
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        if n != 0 {
            times.push(at.elapsed().as_millis());
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    times.sort();
    println!("foreground n=20 p50_ms={} p95_ms={}", times[9], times[18]);
    feishu.abort();
    server.abort();
}
