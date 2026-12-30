use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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
    test_register_accepting_live_guide, ExternalCliAdapterConfig, ExternalCliAgentSettings,
    ExternalCliDeliveryMode, ExternalCliGatewayConfig,
};
use crate::im_gateway::manager_store::{
    ManagerTask, ManagerTaskRole, ManagerTaskStatus, WORKER_SESSION_KEY_PREFIX,
};
use crate::im_gateway::types::{
    ImProviderAgentConfig, ImProviderAgentMode, ImProviderConfig, ImProviderType,
};

use super::super::*;
use super::progress_card::{
    format_worker_card_terminal_body, resolve_worker_card_thread_routing,
    worker_progress_card_title, WorkerCardRolloverReason,
};

mod resilience;

struct ScopedEnvVar {
    key: &'static str,
    prev: Option<String>,
}

impl ScopedEnvVar {
    fn set(key: &'static str, value: &str) -> Self {
        let prev = std::env::var(key).ok();
        std::env::set_var(key, value);
        Self { key, prev }
    }
}

impl Drop for ScopedEnvVar {
    fn drop(&mut self) {
        if let Some(prev) = self.prev.as_deref() {
            std::env::set_var(self.key, prev);
        } else {
            std::env::remove_var(self.key);
        }
    }
}

fn env_lock() -> &'static tokio::sync::Mutex<()> {
    super::super::tests::IM_GATEWAY_TEST_ENV_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn test_python_executable() -> &'static str {
    if cfg!(windows) {
        "python"
    } else {
        "python3"
    }
}

#[derive(Clone)]
struct MockFeishuCall {
    method: String,
    path: String,
    body: Value,
}

#[derive(Default)]
struct MockFeishuFaults {
    fail_freeze_card_id: parking_lot::Mutex<Option<String>>,
    fail_create_card: AtomicBool,
}

async fn spawn_controllable_feishu_server() -> (
    String,
    Arc<parking_lot::Mutex<Vec<MockFeishuCall>>>,
    Arc<MockFeishuFaults>,
    tokio::task::JoinHandle<()>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock feishu");
    let addr = listener.local_addr().expect("mock feishu addr");
    let calls = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let calls_srv = Arc::clone(&calls);
    let faults = Arc::new(MockFeishuFaults::default());
    let faults_srv = Arc::clone(&faults);
    let card_seq = Arc::new(AtomicUsize::new(1));
    let msg_seq = Arc::new(AtomicUsize::new(1));

    let handle = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let calls = Arc::clone(&calls_srv);
            let faults = Arc::clone(&faults_srv);
            let card_seq = Arc::clone(&card_seq);
            let msg_seq = Arc::clone(&msg_seq);
            tokio::spawn(async move {
                let svc = service_fn(move |req: Request<Incoming>| {
                    let calls = Arc::clone(&calls);
                    let faults = Arc::clone(&faults);
                    let card_seq = Arc::clone(&card_seq);
                    let msg_seq = Arc::clone(&msg_seq);
                    async move {
                        let method = req.method().as_str().to_string();
                        let path = req.uri().path().to_string();
                        let bytes = req
                            .into_body()
                            .collect()
                            .await
                            .map(|c| c.to_bytes())
                            .unwrap_or_default();
                        let payload: Value =
                            serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
                        calls.lock().push(MockFeishuCall {
                            method: method.clone(),
                            path: path.clone(),
                            body: payload,
                        });

                        let resp_body = if path.ends_with("/auth/v3/tenant_access_token/internal") {
                            json!({"code": 0, "tenant_access_token": "tok_rollover", "expire": 7200})
                        } else if path.ends_with("/bot/v3/info") {
                            json!({"code": 0, "bot": {"open_id": "ou_bot_self", "app_name": "BifrostBot"}})
                        } else if method == "POST" && path.ends_with("/cardkit/v1/cards") {
                            if faults.fail_create_card.load(Ordering::SeqCst) {
                                json!({"code": 500000, "msg": "injected card create failure"})
                            } else {
                                let id = card_seq.fetch_add(1, Ordering::SeqCst);
                                json!({"code": 0, "data": {"card_id": format!("card_feishu_{id}")}})
                            }
                        } else if method == "PUT" && path.contains("/cardkit/v1/cards/") {
                            let blocked = faults.fail_freeze_card_id.lock().clone();
                            if let Some(target_card) = blocked {
                                if path.contains(&format!("/cardkit/v1/cards/{target_card}")) {
                                    json!({"code": 300305, "msg": "injected freeze failure"})
                                } else {
                                    json!({"code": 0, "data": {}})
                                }
                            } else {
                                json!({"code": 0, "data": {}})
                            }
                        } else if method == "POST" && path.contains("/im/v1/messages") {
                            let id = msg_seq.fetch_add(1, Ordering::SeqCst);
                            json!({"code": 0, "data": {"message_id": format!("om_feishu_{id}")}})
                        } else {
                            json!({"code": 0, "data": {}})
                        };

                        Ok::<_, std::convert::Infallible>(
                            Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(resp_body.to_string())))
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

    (format!("http://{addr}/open-apis"), calls, faults, handle)
}

async fn spawn_im_gateway_server(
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
        "DELETE" => client.delete(&url),
        _ => unreachable!(),
    };
    let resp = builder.send().await.expect("http_json send");
    let status = resp.status().as_u16();
    let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
    (status, val)
}

fn add_feishu_provider(service: &ImGatewayService, id: &str, base_url: &str) -> ImProviderConfig {
    let provider = ImProviderConfig {
        id: id.to_string(),
        provider_type: ImProviderType::Feishu,
        display_name: format!("Test {id}"),
        enabled: true,
        base_url: Some(base_url.to_string()),
        app_id: Some("cli_test_rollover".to_string()),
        secret_ref: Some("sec_test_rollover".to_string()),
        owner_open_id: Some("ou_owner".to_string()),
        owner_auth_enabled: true,
        non_owner_dm_policy: Default::default(),
        event_connection_enabled: false,
        event_types: Vec::new(),
        agent_config: Some(ImProviderAgentConfig {
            mode: Some(ImProviderAgentMode::Manager),
            manager_max_concurrency: Some(4),
            manager_show_worker_progress_card: Some(true),
            ..Default::default()
        }),
        group_thread_auto_follow: None,
        created_at: now_ms(),
        updated_at: now_ms(),
    };
    service.provider_store.add(provider.clone()).unwrap();
    provider
}

fn configure_mock_runner(service: &ImGatewayService, python_script: &str) {
    let mut cfg = ExternalCliGatewayConfig {
        version: 1,
        default_runner_id: "mock-rollover".to_string(),
        runners: std::collections::BTreeMap::new(),
        channels: std::collections::BTreeMap::new(),
    };
    cfg.runners.insert(
        "mock-rollover".to_string(),
        ExternalCliAgentSettings {
            enabled: true,
            adapter: "mock".to_string(),
            instructions: None,
            adapter_config: ExternalCliAdapterConfig {
                executable: Some(test_python_executable().to_string()),
                args: vec![
                    "-u".to_string(),
                    "-c".to_string(),
                    python_script.to_string(),
                ],
                timeout_secs: Some(30),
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
        "mock-rollover".to_string(),
    ));
    service
        .agent_config_store
        .save(&agent_cfg)
        .expect("enable agent config");
}

async fn wait_for_task_status_and_summary(
    addr: SocketAddr,
    task_id: &str,
    expected_status: &str,
    summary_needle: Option<&str>,
) -> Value {
    let mut last_task = Value::Null;
    for _ in 0..240 {
        let (_, body) = http_json(
            addr,
            "GET",
            &format!("/api/im-gateway/manager/tasks/{task_id}"),
            None,
        )
        .await;
        last_task = body["task"].clone();
        let status = last_task["status"].as_str();
        if expected_status != "failed" && status == Some("failed") {
            panic!("task {task_id} failed unexpectedly while waiting for {expected_status}: {last_task}");
        }
        let status_ok = status == Some(expected_status);
        let summary_ok = summary_needle.is_none_or(|needle| {
            last_task["summary"]
                .as_str()
                .unwrap_or_default()
                .contains(needle)
        });
        if status_ok && summary_ok {
            return last_task;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for task {task_id} -> status={expected_status}, summary={summary_needle:?}; last_task={last_task}");
}

fn sample_task(
    reply_to: Option<&str>,
    thread_id: Option<&str>,
    card_id: Option<&str>,
) -> ManagerTask {
    ManagerTask {
        task_id: "wt_unit".to_string(),
        provider_id: "feishu-u".to_string(),
        parent_session_key: "feishu-u:ou_owner".to_string(),
        worker_session_key: format!("{WORKER_SESSION_KEY_PREFIX}feishu-u:wt_unit"),
        name: "Unit Task".to_string(),
        role: ManagerTaskRole::Worker,
        depth: 1,
        runner_id: "codex".to_string(),
        adapter: "codex".to_string(),
        model: None,
        reasoning_effort: None,
        prompt: "Run unit checks".to_string(),
        work_dir: "/tmp/repo".to_string(),
        source_repo_dir: None,
        worktree_path: None,
        worktree_branch: Some("feat/rollover".to_string()),
        device_selector: None,
        device_name: None,
        remote_call_id: None,
        status: ManagerTaskStatus::Completed,
        im_receive_id_type: Some("chat_id".to_string()),
        im_receive_id: Some("oc_chat".to_string()),
        im_reply_to_message_id: reply_to.map(ToString::to_string),
        im_reply_in_thread: thread_id.map(str::trim).is_some_and(|v| !v.is_empty()),
        im_thread_id: thread_id.map(ToString::to_string),
        progress_card_message_id: card_id.map(ToString::to_string),
        show_progress_card: true,
        notify_parent: false,
        pending_question: None,
        latest_run_id: None,
        summary: None,
        error: None,
        last_event_summary: None,
        adopted_external_session_id: None,
        created_at: 1_000,
        updated_at: 1_000,
        started_at: Some(1_000),
        finished_at: Some(2_000),
    }
}

#[test]
fn resolve_worker_card_thread_routing_and_rollover_reason_metadata_cover_all_variants() {
    assert_eq!(
        resolve_worker_card_thread_routing(&sample_task(None, None, Some("om_card_1"))),
        (None, false)
    );
    assert_eq!(
        resolve_worker_card_thread_routing(&sample_task(Some("om_msg_1"), Some("   "), None)),
        (Some("om_msg_1".to_string()), false)
    );
    assert_eq!(
        resolve_worker_card_thread_routing(&sample_task(
            Some("om_root_1"),
            Some("omt_1"),
            Some("om_card_1")
        )),
        (Some("om_root_1".to_string()), true)
    );
    assert_eq!(
        resolve_worker_card_thread_routing(&sample_task(None, Some("omt_1"), Some("om_card_1"))),
        (Some("om_card_1".to_string()), true)
    );

    let mut device_task = sample_task(None, None, None);
    device_task.worktree_branch = None;
    device_task.device_name = Some("eden-mac".to_string());
    assert!(worker_progress_card_title(&device_task).contains("eden-mac"));
    let body_empty = format_worker_card_terminal_body(&device_task, ManagerTaskStatus::Stopped, "");
    assert!(body_empty.contains("eden-mac"));
    let body_full = format_worker_card_terminal_body(
        &sample_task(None, None, None),
        ManagerTaskStatus::Completed,
        "All green",
    );
    assert!(body_full.contains("feat/rollover"));
    assert!(body_full.contains("All green"));

    for reason in [
        WorkerCardRolloverReason::FollowUp,
        WorkerCardRolloverReason::Steer,
        WorkerCardRolloverReason::QueuedFollowUp,
        WorkerCardRolloverReason::Retry,
        WorkerCardRolloverReason::UserDecision,
    ] {
        assert!(!reason.freeze_notice().is_empty());
        assert!(!reason.new_card_notice().is_empty());
    }
    assert!(WorkerCardRolloverReason::Steer.preserve_runner_summary());
    assert!(WorkerCardRolloverReason::UserDecision.preserve_runner_summary());
    assert!(!WorkerCardRolloverReason::FollowUp.preserve_runner_summary());
    assert!(!WorkerCardRolloverReason::QueuedFollowUp.preserve_runner_summary());
    assert!(!WorkerCardRolloverReason::Retry.preserve_runner_summary());
}

#[tokio::test]
async fn idle_completed_worker_follow_up_and_retry_freeze_old_card_rollover_new_card_and_retain_both_anchors(
) {
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().expect("tempdir");
    let _data_dir_guard = crate::test_env::BifrostDataDirGuard::set(temp.path());
    let _loopback_guard = ScopedEnvVar::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");

    let (feishu_url, calls, _faults, _feishu_task) = spawn_controllable_feishu_server().await;
    let service = Arc::new(ImGatewayService::new(temp.path()));
    add_feishu_provider(&service, "feishu-roll", &feishu_url);
    configure_mock_runner(
        &service,
        r#"import json, sys
prompt = sys.stdin.buffer.read().decode("utf-8", errors="replace")
if "RETRY_TURN" in prompt:
    print(json.dumps({"type": "assistant_final", "content": "TURN_3_RETRY_OK"}))
elif "FOLLOW_UP_TURN" in prompt:
    print(json.dumps({"type": "assistant_final", "content": "TURN_2_FOLLOW_UP_OK"}))
else:
    print(json.dumps({"type": "assistant_final", "content": "TURN_1_INITIAL_OK"}))
"#,
    );
    let (addr, _srv) = spawn_im_gateway_server(Arc::clone(&service)).await;

    // 1. Spawn initial worker with Feishu progress card.
    let (status, spawned) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/spawn",
        Some(json!({
            "prompt": "INITIAL_TURN",
            "name": "Rollover Worker",
            "providerId": "feishu-roll",
            "workDir": temp.path().display().to_string(),
            "receiveIdType": "chat_id",
            "receiveId": "oc_roll_chat",
            "notifyParent": false
        })),
    )
    .await;
    assert_eq!(status, 202, "spawn failed: {spawned}");
    let task_id = spawned["task"]["taskId"].as_str().unwrap().to_string();
    let card1_msg_id = spawned["task"]["progressCardMessageId"]
        .as_str()
        .expect("initial card msg id")
        .to_string();
    assert_eq!(card1_msg_id, "om_feishu_1");

    wait_for_task_status_and_summary(addr, &task_id, "completed", Some("TURN_1_INITIAL_OK")).await;

    // 2. Send follow-up to completed worker -> freezes card 1, emits card 2 at bottom.
    let (send_status, send_resp) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{task_id}/send"),
        Some(json!({ "message": "FOLLOW_UP_TURN" })),
    )
    .await;
    assert_eq!(send_status, 202, "follow-up send failed: {send_resp}");
    let card2_msg_id = send_resp["task"]["progressCardMessageId"]
        .as_str()
        .expect("rolled over card2 msg id")
        .to_string();
    assert_eq!(card2_msg_id, "om_feishu_2");
    assert_ne!(card1_msg_id, card2_msg_id);

    wait_for_task_status_and_summary(addr, &task_id, "completed", Some("TURN_2_FOLLOW_UP_OK"))
        .await;

    // Check DB state & both anchors preserved!
    let task_after_turn2 = service.manager_store.get_task(&task_id).unwrap().unwrap();
    assert_eq!(
        task_after_turn2.progress_card_message_id.as_deref(),
        Some("om_feishu_2")
    );
    let (_, resolved_old) = service
        .manager_store
        .resolve_worker_anchor("feishu-roll", &[&card1_msg_id])
        .unwrap()
        .expect("old frozen card anchor must remain resolvable");
    assert_eq!(resolved_old.task_id, task_id);
    let (_, resolved_new) = service
        .manager_store
        .resolve_worker_anchor("feishu-roll", &[&card2_msg_id])
        .unwrap()
        .expect("new card anchor must be resolvable");
    assert_eq!(resolved_new.task_id, task_id);

    // Check Feishu calls: zero recalls/deletes, card_feishu_1 frozen with Turn 1 content + freeze notice,
    // and Turn 2 output ONLY applied to card_feishu_2 (never back onto card_feishu_1!).
    {
        let recorded = calls.lock();
        assert!(
            !recorded.iter().any(|c| c.method == "DELETE"),
            "old progress cards must never be recalled or deleted"
        );
        let card1_updates: Vec<&MockFeishuCall> = recorded
            .iter()
            .filter(|c| c.method == "PUT" && c.path.ends_with("/cardkit/v1/cards/card_feishu_1"))
            .collect();
        let last_card1_data = card1_updates
            .last()
            .expect("card_feishu_1 must receive freeze update")
            .body["card"]["data"]
            .as_str()
            .unwrap_or_default();
        assert!(
            last_card1_data.contains("TURN_1_INITIAL_OK"),
            "frozen card 1 must preserve Turn 1 output: {last_card1_data}"
        );
        assert!(
            last_card1_data.contains("已收到新指令，本卡片已冻结，最新进度见下方新卡片"),
            "frozen card 1 must include clear freeze notice: {last_card1_data}"
        );
        assert!(
            !last_card1_data.contains("TURN_2_FOLLOW_UP_OK"),
            "frozen card 1 must never be patched by Turn 2"
        );
        let card2_updates: Vec<&MockFeishuCall> = recorded
            .iter()
            .filter(|c| c.method == "PUT" && c.path.ends_with("/cardkit/v1/cards/card_feishu_2"))
            .collect();
        assert!(
            card2_updates.iter().any(|c| {
                c.body["card"]["data"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("TURN_2_FOLLOW_UP_OK")
            }),
            "card_feishu_2 must receive Turn 2 completion output"
        );
    }

    // 3. Retry completed worker -> freezes card 2 with retry notice, emits card 3, keeps all 3 anchors!
    let (retry_status, retry_resp) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{task_id}/retry"),
        Some(json!({ "prompt": "RETRY_TURN" })),
    )
    .await;
    assert_eq!(retry_status, 202, "retry failed: {retry_resp}");
    let card3_msg_id = retry_resp["task"]["progressCardMessageId"]
        .as_str()
        .expect("retried card3 msg id")
        .to_string();
    assert_eq!(card3_msg_id, "om_feishu_3");

    wait_for_task_status_and_summary(addr, &task_id, "completed", Some("TURN_3_RETRY_OK")).await;

    for anchor_id in [&card1_msg_id, &card2_msg_id, &card3_msg_id] {
        let (_, resolved) = service
            .manager_store
            .resolve_worker_anchor("feishu-roll", &[anchor_id])
            .unwrap()
            .expect("every historical & latest card anchor must resolve to task");
        assert_eq!(resolved.task_id, task_id);
    }
    let recorded = calls.lock();
    let card2_frozen = recorded
        .iter()
        .rev()
        .find(|c| c.method == "PUT" && c.path.ends_with("/cardkit/v1/cards/card_feishu_2"))
        .expect("card_feishu_2 freeze update");
    assert!(card2_frozen.body["card"]["data"]
        .as_str()
        .unwrap_or_default()
        .contains("任务已发起重试，本卡片已冻结，最新进度见下方新卡片"));
}

#[tokio::test]
async fn running_worker_live_steer_via_send_and_guide_freezes_active_card_and_rolls_over_bottom_card(
) {
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().expect("tempdir");
    let _data_dir_guard = crate::test_env::BifrostDataDirGuard::set(temp.path());
    let _loopback_guard = ScopedEnvVar::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");

    let (feishu_url, calls, _faults, _feishu_task) = spawn_controllable_feishu_server().await;
    let service = Arc::new(ImGatewayService::new(temp.path()));
    add_feishu_provider(&service, "feishu-steer", &feishu_url);

    let release_file = temp.path().join("release-steer-worker");
    configure_mock_runner(
        &service,
        &format!(
            r#"import json, pathlib, sys, time
sys.stdin.buffer.read()
release = pathlib.Path({})
deadline = time.monotonic() + 20
while not release.exists():
    if time.monotonic() >= deadline:
        raise TimeoutError("worker not released")
    time.sleep(0.02)
print(json.dumps({{"type": "assistant_final", "content": "STEERED_TURN_COMPLETED"}}))
"#,
            json!(release_file)
        ),
    );
    let (addr, _srv) = spawn_im_gateway_server(Arc::clone(&service)).await;

    let (status, spawned) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/spawn",
        Some(json!({
            "prompt": "SLOW_RUNNING_TASK",
            "name": "Steer Worker",
            "providerId": "feishu-steer",
            "workDir": temp.path().display().to_string(),
            "receiveIdType": "chat_id",
            "receiveId": "oc_steer_chat",
            "notifyParent": false
        })),
    )
    .await;
    assert_eq!(status, 202);
    let task_id = spawned["task"]["taskId"].as_str().unwrap().to_string();
    let worker_sk = spawned["task"]["workerSessionKey"]
        .as_str()
        .unwrap()
        .to_string();
    let card1_msg_id = spawned["task"]["progressCardMessageId"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(card1_msg_id, "om_feishu_1");

    // Register accepting live-guide channel for this running worker session.
    let (_guide_guard, mut guide_rx) = test_register_accepting_live_guide(&worker_sk);

    // 1. Live steer via POST /tasks/{id}/send (mode = steer).
    let (st1, resp1) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{task_id}/send"),
        Some(json!({ "message": "Switch focus to regression fix", "mode": "steer" })),
    )
    .await;
    assert_eq!(st1, 200, "steer send failed: {resp1}");
    assert_eq!(resp1["delivery"], "guided");
    assert_eq!(resp1["progressCardMessageId"], "om_feishu_2");
    assert_eq!(
        guide_rx.recv().await.as_deref(),
        Some("Switch focus to regression fix")
    );

    // 2. Live steer via POST /tasks/{id}/guide.
    let (st2, resp2) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{task_id}/guide"),
        Some(json!({ "message": "Also update docs" })),
    )
    .await;
    assert_eq!(st2, 200, "guide failed: {resp2}");
    assert_eq!(resp2["delivery"], "steered");
    assert_eq!(resp2["progressCardMessageId"], "om_feishu_3");
    assert_eq!(guide_rx.recv().await.as_deref(), Some("Also update docs"));

    // Release running worker -> terminal update MUST go ONLY to card_feishu_3!
    std::fs::write(&release_file, b"go").unwrap();
    wait_for_task_status_and_summary(addr, &task_id, "completed", Some("STEERED_TURN_COMPLETED"))
        .await;

    let final_task = service.manager_store.get_task(&task_id).unwrap().unwrap();
    assert_eq!(
        final_task.progress_card_message_id.as_deref(),
        Some("om_feishu_3")
    );
    for anchor_id in ["om_feishu_1", "om_feishu_2", "om_feishu_3"] {
        let (_, resolved) = service
            .manager_store
            .resolve_worker_anchor("feishu-steer", &[anchor_id])
            .unwrap()
            .expect("all three steer cards must stay anchored");
        assert_eq!(resolved.task_id, task_id);
    }

    let recorded = calls.lock();
    let card1_frozen = recorded
        .iter()
        .rev()
        .find(|c| c.method == "PUT" && c.path.ends_with("/cardkit/v1/cards/card_feishu_1"))
        .expect("card_feishu_1 freeze update");
    let card1_data = card1_frozen.body["card"]["data"]
        .as_str()
        .unwrap_or_default();
    assert!(card1_data.contains("已收到实时引导指令，本卡片已冻结，最新进度见下方新卡片"));
    assert!(
        !card1_data.contains("STEERED_TURN_COMPLETED"),
        "frozen card 1 must never receive final steered output"
    );
    assert!(
        !card1_data.contains("处理中..."),
        "frozen mid-turn card must not stay stuck showing 处理中..."
    );

    let card3_final = recorded
        .iter()
        .rev()
        .find(|c| c.method == "PUT" && c.path.ends_with("/cardkit/v1/cards/card_feishu_3"))
        .expect("card_feishu_3 final update");
    assert!(card3_final.body["card"]["data"]
        .as_str()
        .unwrap_or_default()
        .contains("STEERED_TURN_COMPLETED"));
}

#[tokio::test]
async fn queued_follow_up_rolls_over_card_when_new_turn_starts_and_preserves_turn1_output() {
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().expect("tempdir");
    let _data_dir_guard = crate::test_env::BifrostDataDirGuard::set(temp.path());
    let _loopback_guard = ScopedEnvVar::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");

    let (feishu_url, calls, _faults, _feishu_task) = spawn_controllable_feishu_server().await;
    let service = Arc::new(ImGatewayService::new(temp.path()));
    add_feishu_provider(&service, "feishu-queue", &feishu_url);

    let release_file = temp.path().join("release-queue-turn1");
    configure_mock_runner(
        &service,
        &format!(
            r#"import json, pathlib, sys, time
prompt = sys.stdin.buffer.read().decode("utf-8", errors="replace")
release = pathlib.Path({})
if "QUEUED_SECOND" in prompt:
    print(json.dumps({{"type": "assistant_final", "content": "TURN_2_QUEUED_DONE"}}))
else:
    deadline = time.monotonic() + 20
    while not release.exists():
        if time.monotonic() >= deadline:
            raise TimeoutError("turn 1 not released")
        time.sleep(0.02)
    print(json.dumps({{"type": "assistant_final", "content": "TURN_1_QUEUED_DONE"}}))
"#,
            json!(release_file)
        ),
    );
    let (addr, _srv) = spawn_im_gateway_server(Arc::clone(&service)).await;

    let (st, spawned) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/spawn",
        Some(json!({
            "prompt": "FIRST_SLOW_TURN",
            "name": "Queued Worker",
            "providerId": "feishu-queue",
            "workDir": temp.path().display().to_string(),
            "receiveIdType": "chat_id",
            "receiveId": "oc_queue_chat",
            "notifyParent": false
        })),
    )
    .await;
    assert_eq!(st, 202);
    let task_id = spawned["task"]["taskId"].as_str().unwrap().to_string();
    assert_eq!(spawned["task"]["progressCardMessageId"], "om_feishu_1");

    // Enqueue follow-up while Turn 1 is still running -> must NOT roll over prematurely.
    let (q_st, q_resp) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{task_id}/send"),
        Some(json!({ "message": "QUEUED_SECOND", "mode": "queue" })),
    )
    .await;
    assert_eq!(q_st, 202);
    assert_eq!(q_resp["delivery"], "queued");
    assert_eq!(
        calls
            .lock()
            .iter()
            .filter(|c| c.method == "POST" && c.path.ends_with("/cardkit/v1/cards"))
            .count(),
        1,
        "enqueueing a follow-up must not prematurely create a second card before Turn 2 starts"
    );

    // Release Turn 1 -> Turn 1 finishes, worker pops queued Turn 2, freezes card 1 with Turn 1 result,
    // emits card 2 for Turn 2, and finishes Turn 2 on card 2!
    std::fs::write(&release_file, b"go").unwrap();
    wait_for_task_status_and_summary(addr, &task_id, "completed", Some("TURN_2_QUEUED_DONE")).await;

    let task = service.manager_store.get_task(&task_id).unwrap().unwrap();
    assert_eq!(
        task.progress_card_message_id.as_deref(),
        Some("om_feishu_2")
    );
    assert!(service
        .manager_store
        .resolve_worker_anchor("feishu-queue", &["om_feishu_1"])
        .unwrap()
        .is_some());
    assert!(service
        .manager_store
        .resolve_worker_anchor("feishu-queue", &["om_feishu_2"])
        .unwrap()
        .is_some());

    let recorded = calls.lock();
    let card1_frozen = recorded
        .iter()
        .rev()
        .find(|c| c.method == "PUT" && c.path.ends_with("/cardkit/v1/cards/card_feishu_1"))
        .expect("card_feishu_1 frozen on queued rollover");
    let card1_data = card1_frozen.body["card"]["data"]
        .as_str()
        .unwrap_or_default();
    assert!(card1_data.contains("TURN_1_QUEUED_DONE"));
    assert!(card1_data.contains("上一轮已完成，排队的新指令已在下方新卡片继续执行"));
    assert!(!card1_data.contains("TURN_2_QUEUED_DONE"));

    let card2_final = recorded
        .iter()
        .rev()
        .find(|c| c.method == "PUT" && c.path.ends_with("/cardkit/v1/cards/card_feishu_2"))
        .expect("card_feishu_2 finished Turn 2");
    assert!(card2_final.body["card"]["data"]
        .as_str()
        .unwrap_or_default()
        .contains("TURN_2_QUEUED_DONE"));
}

#[tokio::test]
async fn thread_bound_worker_preserves_reply_in_thread_on_rollover() {
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().expect("tempdir");
    let _data_dir_guard = crate::test_env::BifrostDataDirGuard::set(temp.path());
    let _loopback_guard = ScopedEnvVar::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");

    let (feishu_url, calls, _faults, _feishu_task) = spawn_controllable_feishu_server().await;
    let service = Arc::new(ImGatewayService::new(temp.path()));
    add_feishu_provider(&service, "feishu-thr", &feishu_url);
    configure_mock_runner(
        &service,
        r#"import json, sys
prompt = sys.stdin.buffer.read().decode("utf-8", errors="replace")
if "THREAD_FOLLOW_UP" in prompt:
    print(json.dumps({"type": "assistant_final", "content": "THREAD_TURN_2_OK"}))
else:
    print(json.dumps({"type": "assistant_final", "content": "THREAD_TURN_1_OK"}))
"#,
    );
    let (addr, _srv) = spawn_im_gateway_server(Arc::clone(&service)).await;

    let (st, spawned) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/spawn",
        Some(json!({
            "prompt": "THREAD_INIT",
            "name": "Thread Worker",
            "providerId": "feishu-thr",
            "workDir": temp.path().display().to_string(),
            "receiveIdType": "chat_id",
            "receiveId": "oc_group_thr",
            "replyToMessageId": "om_thread_root_42",
            "threadId": "omt_thread_42",
            "notifyParent": false
        })),
    )
    .await;
    assert_eq!(st, 202);
    let task_id = spawned["task"]["taskId"].as_str().unwrap().to_string();
    assert_eq!(spawned["task"]["progressCardMessageId"], "om_feishu_1");

    wait_for_task_status_and_summary(addr, &task_id, "completed", Some("THREAD_TURN_1_OK")).await;

    let (send_st, send_resp) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{task_id}/send"),
        Some(json!({ "message": "THREAD_FOLLOW_UP" })),
    )
    .await;
    assert_eq!(send_st, 202);
    assert_eq!(send_resp["task"]["progressCardMessageId"], "om_feishu_2");

    wait_for_task_status_and_summary(addr, &task_id, "completed", Some("THREAD_TURN_2_OK")).await;

    let reply_calls: Vec<MockFeishuCall> = calls
        .lock()
        .iter()
        .filter(|c| {
            c.method == "POST" && c.path.ends_with("/im/v1/messages/om_thread_root_42/reply")
        })
        .cloned()
        .collect();
    assert_eq!(
        reply_calls.len(),
        2,
        "both initial card and rolled-over card must reply to om_thread_root_42"
    );
    assert_eq!(reply_calls[0].body["reply_in_thread"], true);
    assert_eq!(reply_calls[1].body["reply_in_thread"], true);
}

#[tokio::test]
async fn delivery_policy_compact_callbacks_merge_decisions_and_reject_stale_bindings() {
    use super::callbacks::{
        dispatch_manager_callback_turn, CallbackBucketKey, CallbackRoute, WorkerCallbackNotice,
    };
    use crate::im_gateway::{
        manager_store::PendingWorkerQuestion, weixin::weixin_tests::delivery_mock,
    };
    let _guard = env_lock().lock().await;
    let _local = ScopedEnvVar::set("BIFROST_E2E_ALLOW_WEIXIN_LOOPBACK_BASE_URL", "1");
    let dir = tempfile::tempdir().unwrap();
    let service = Arc::new(ImGatewayService::new(dir.path()));
    let (mut cfg, sent) = delivery_mock().await;
    cfg.event_connection_enabled = false;
    service.provider_store.add(cfg.clone()).unwrap();
    let provider = service.provider_store.get(&cfg.id).unwrap();
    assert_eq!(provider.base_url, cfg.base_url);
    let user = provider.owner_open_id.clone().unwrap();
    let wx = service.connection_manager.weixin_provider();
    wx.store_context_for_test(&provider, &user, "test-context")
        .unwrap();
    let route = CallbackRoute {
        im_receive_id: Some(user.clone()),
        im_receive_id_type: Some("open_id".into()),
        ..Default::default()
    };
    let key = CallbackBucketKey {
        provider_id: cfg.id.clone(),
        parent_session_key: format!("{}:{user}", cfg.id),
        route: route.clone(),
    };
    let mut notices = Vec::new();
    for id in [
        "wt_running",
        "wt_empty",
        "wt_silent",
        "wt_ready",
        "wt_choice",
        "wt_failure",
        "wt_remote",
        "wt_unbound",
    ] {
        let mut task = sample_task(None, None, None);
        task.task_id = id.into();
        task.worker_session_key = format!("worker:{id}");
        task.provider_id = cfg.id.clone();
        task.parent_session_key = key.parent_session_key.clone();
        task.im_receive_id_type = route.im_receive_id_type.clone();
        task.im_receive_id = route.im_receive_id.clone();
        task.summary = Some("公开结论".into());
        match id {
            "wt_running" => task.status = ManagerTaskStatus::Running,
            "wt_empty" => task.summary = None,
            "wt_silent" => task.summary = Some("NO_ACTION".into()),
            "wt_choice" => {
                task.status = ManagerTaskStatus::NeedsInput;
                task.pending_question = Some(PendingWorkerQuestion {
                    input_prompt_id: None,
                    question: "继续吗".into(),
                    options: vec!["继续".into(), "取消".into()],
                    choice_card_message_id: None,
                    created_at: 123,
                });
            }
            "wt_failure" => {
                task.status = ManagerTaskStatus::Failed;
                task.error = Some("PRIVATE_ERROR".into());
            }
            "wt_remote" => {
                task.remote_call_id = Some("call".into());
                task.summary = Some("PRIVATE_OUTPUT".into());
            }
            _ => {}
        }
        service.manager_store.create_task(&task).unwrap();
        if id != "wt_unbound" {
            assert!(wx.worker_binding(&provider, &user, id, true).unwrap());
        }
        notices.push(WorkerCallbackNotice::from_task(&task));
    }
    dispatch_manager_callback_turn(&service, &key, &route, &notices[..3], Duration::ZERO).await;
    assert!(sent.lock().is_empty());
    assert_eq!(wx.estimate(&provider)["attempts"], 0);
    for _ in 0..2 {
        dispatch_manager_callback_turn(&service, &key, &route, &notices, Duration::ZERO).await;
    }
    let records = sent.lock();
    assert_eq!(records.len(), 1);
    let text = records[0]["msg"]["item_list"][0]["text_item"]["text"]
        .as_str()
        .unwrap();
    for public in [
        "wt_ready",
        "公开结论",
        "继续吗",
        "/manager_choice wt_choice 0",
        "/manager_choice wt_choice 1",
        "wt_failure",
        "wt_remote",
    ] {
        assert!(text.contains(public), "{text}");
    }
    assert!(!text.contains("PRIVATE") && !text.contains("wt_unbound"));
    for skipped in ["wt_running", "wt_empty", "wt_silent"] {
        assert!(!text.contains(skipped));
    }
}

#[tokio::test]
async fn delivery_policy_direct_input_is_bound_and_does_not_consume_on_wrong_sender() {
    use crate::im_gateway::{
        external_cli::{AppServerUserInputOption, AppServerUserInputPrompt},
        weixin::weixin_tests::delivery_mock,
    };
    let _guard = env_lock().lock().await;
    let _local = ScopedEnvVar::set("BIFROST_E2E_ALLOW_WEIXIN_LOOPBACK_BASE_URL", "1");
    let dir = tempfile::tempdir().unwrap();
    let service = Arc::new(ImGatewayService::new(dir.path()));
    let (cfg, requests) = delivery_mock().await;
    let user = cfg.owner_open_id.as_deref().unwrap();
    let client = service.provider_client(&cfg);
    client
        .weixin()
        .unwrap()
        .store_context_for_test(&cfg, user, "context")
        .unwrap();
    let prompt = AppServerUserInputPrompt {
        prompt_id: "private_prompt".into(),
        question_id: "q1".into(),
        header: None,
        question: "是否继续？".into(),
        options: vec![AppServerUserInputOption {
            label: "确认".into(),
            description: Some("PRIVATE".into()),
        }],
    };
    send_user_input_choice_card_with_receipt(
        &client,
        &cfg,
        user,
        "p2p",
        user,
        "session",
        None,
        None,
        None,
        false,
        &prompt,
        &service.message_log_store,
    )
    .await
    .unwrap();
    let records = requests.lock();
    let text = records[0]["msg"]["item_list"][0]["text_item"]["text"]
        .as_str()
        .unwrap();
    assert!(
        text.contains("是否继续") && !text.contains("PRIVATE") && !text.contains("private_prompt")
    );
    let (key, index) = parse_uir_answer_command(text.split("→ ").nth(1).unwrap()).unwrap();
    assert!(take_bound_user_input(&key, &cfg, Some("other"), index).is_none());
    assert!(take_bound_user_input(&key, &cfg, Some(user), 10).is_none());
    let mut rotated = cfg.clone();
    rotated.secret_ref = Some("new-login".into());
    assert!(take_bound_user_input(&key, &rotated, Some(user), index).is_none());
    let answer = take_bound_user_input(&key, &cfg, Some(user), index).unwrap();
    assert_eq!(answer.prompt_id, prompt.prompt_id);
    assert!(take_bound_user_input(&key, &cfg, Some(user), index).is_none());
}

#[tokio::test]
async fn delivery_policy_api_negotiates_fallbacks_native_pairs_and_deferred_receipts() {
    use super::super::messages::handle_messages_send_body;
    use crate::im_gateway::{types::MessageStatus, weixin::weixin_tests::delivery_mock};
    let _guard = env_lock().lock().await;
    let _local = ScopedEnvVar::set("BIFROST_E2E_ALLOW_WEIXIN_LOOPBACK_BASE_URL", "1");
    let dir = tempfile::tempdir().unwrap();
    let service = ImGatewayService::new(dir.path());
    let (mut cfg, requests) = delivery_mock().await;
    cfg.event_connection_enabled = false;
    service.provider_store.add(cfg.clone()).unwrap();
    let wx = service.connection_manager.weixin_provider();
    let user = cfg.owner_open_id.as_deref().unwrap();
    wx.store_context_for_test(&cfg, user, "context").unwrap();
    let send = |parts: Value, extra: Value| {
        let service = &service;
        let mut body = json!({"provider_id":cfg.id,"destination":{"mode":"owner"},"parts":parts});
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        async move {
            let response =
                handle_messages_send_body(service, serde_json::from_value(body).unwrap()).await;
            let status = response.status();
            let body: Value =
                serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
                    .unwrap();
            (status, body)
        }
    };
    let pair = |state: &str| json!({"type":"progress","task_id":"wt_abc","run_id":"run","tool_id":"tool","tool_name":"read_file","state":state});
    let quote = json!({"type":"quote","text":"excerpt"});
    let card = json!({"type":"card","card":{"header":{"title":{"content":"choose"}},"elements":[
        {"tag":"div","fields":[{"text":{"content":"visible field"}}]},
        {"tag":"table","columns":[{"name":"total","display_name":"Total"},{"name":"item","display_name":"Item"}],"rows":[{"total":12,"item":"A","secret":"PRIVATE"},{"total":0,"item":"B"}]},
        {"actions":[{"text":{"content":"ok"},"value":{"secret":"PRIVATE"}}]}]}});
    let status = json!({"type":"progress","task_id":"wt_abc","run_id":"run","state":"checking"});
    for extra in [
        json!({"reply_to_message_id":"om"}),
        json!({"reply_in_thread":true}),
        json!({"follow_ups":["press"]}),
    ] {
        assert_eq!(send(json!([quote]), extra).await.0, StatusCode::BAD_REQUEST);
    }
    for invalid in [
        json!({"type":"progress","task_id":"bad id","run_id":"r","state":"waiting"}),
        json!({"type":"progress","task_id":"job","run_id":"r","state":"start"}),
        json!({"type":"audio","file_key":""}),
        pair("invalid"),
    ] {
        assert_eq!(
            send(json!([invalid]), json!({})).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    let (_, denied) = send(
        json!([quote,card,{"type":"audio","file_key":"a"}]),
        json!({"require_native":true}),
    )
    .await;
    assert!(denied["receipts"]
        .as_array()
        .unwrap()
        .iter()
        .all(|v| v["status"] == "failed"));
    assert!(requests.lock().is_empty());
    let (http,result)=send(json!([quote,card,pair("start"),pair("success"),status,{"type":"video","file_key":"missing"}]),json!({})).await;
    assert_eq!(http, StatusCode::MULTI_STATUS, "{result}");
    assert_eq!(result["receipts"][0]["delivered_kind"], "text");
    assert!(result["receipts"][1]["warning"].is_string());
    assert_eq!(result["receipts"][2]["delivered_kind"], "tool_progress");
    assert_eq!(result["receipts"][5]["status"], "failed");
    assert_eq!(wx.estimate(&cfg)["attempts"], 5);
    assert_eq!(wx.estimate(&cfg)["reserved_tool_finishes"], 0);
    let (http, partial) = send(
        json!([{"type":"text","text":"six"},{"type":"markdown","text":"seven"}]),
        json!({}),
    )
    .await;
    assert_eq!(http, StatusCode::MULTI_STATUS);
    assert_eq!(partial["receipts"][1]["status"], "deferred");
    let (http, delayed) = send(json!([{"type":"post","text":"eight"}]), json!({})).await;
    assert_eq!(http, StatusCode::ACCEPTED);
    assert_eq!(delayed["status"], "deferred");
    assert_eq!(wx.estimate(&cfg)["pending"], 2);
    assert_eq!(
        service
            .message_log_store
            .list()
            .iter()
            .filter(|v| v.status == MessageStatus::Deferred)
            .count(),
        2
    );
    let records = requests.lock();
    assert_eq!(records.len(), 6);
    assert!(
        records[1].to_string().contains("choose") && !records[1].to_string().contains("PRIVATE")
    );
    let fallback = records[1]["msg"]["item_list"][0]["text_item"]["text"]
        .as_str()
        .unwrap();
    for expected in [
        "visible field",
        "Total：12 | Item：A",
        "Total：0 | Item：B",
        "ok",
    ] {
        assert!(fallback.contains(expected), "{fallback}");
    }
    assert_eq!(records[2]["msg"]["run_id"], records[3]["msg"]["run_id"]);
}

#[tokio::test]
async fn delivery_policy_mock_worker_runs_and_schedule_share_manager_context() {
    use crate::im_gateway::{
        types::{
            ImMessageChannelBinding, ImSchedule, MessageStatus, MessageTargetMode, ScheduleTrigger,
        },
        weixin::weixin_tests::delivery_mock,
    };
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().unwrap();
    let _dir = crate::test_env::BifrostDataDirGuard::set(temp.path());
    let _local = ScopedEnvVar::set("BIFROST_E2E_ALLOW_WEIXIN_LOOPBACK_BASE_URL", "1");
    let (mut cfg, requests) = delivery_mock().await;
    cfg.event_connection_enabled = false;
    cfg.agent_config = Some(ImProviderAgentConfig {
        mode: Some(ImProviderAgentMode::Manager),
        manager_show_worker_progress_card: Some(true),
        manager_max_concurrency: Some(4),
        ..Default::default()
    });
    let service = Arc::new(ImGatewayService::new(temp.path()));
    service.provider_store.add(cfg.clone()).unwrap();
    let cfg = service.provider_store.get(&cfg.id).unwrap();
    assert!(cfg
        .base_url
        .as_deref()
        .unwrap()
        .starts_with("http://127.0.0.1:"));
    configure_mock_runner(
        &service,
        r#"import json, sys, time
sys.stdin.buffer.read()
print(json.dumps({"type":"tool_started","tool_name":"read_file","arguments":"PRIVATE_ARGS"}))
time.sleep(0.45)
print(json.dumps({"type":"tool_finished","tool_name":"read_file","arguments":"PRIVATE_ARGS","result":"PRIVATE_OUTPUT","success":True}))
print(json.dumps({"type":"assistant_final","content":"PUBLIC_RESULT"}))
"#,
    );
    let (addr, _server) = spawn_im_gateway_server(service.clone()).await;
    let owner = cfg.owner_open_id.as_deref().unwrap();
    let wx = service.connection_manager.weixin_provider();
    let mut schedule: ImSchedule = serde_json::from_value(
        json!({"id":"report","name":"daily","trigger":ScheduleTrigger::Interval{every_ms:300000}}),
    )
    .unwrap();
    let channel = ImMessageChannelBinding {
        provider_id: cfg.id.clone(),
        target_id: "owner".into(),
        target_mode: MessageTargetMode::Owner,
    };
    schedule.message_channel = Some(channel);
    super::schedule_exec::send_schedule_auto_paused_alert(&service, &schedule, "no inbound").await;
    assert_eq!(wx.estimate(&cfg)["pending"], 1);
    assert_eq!(
        service.message_log_store.list()[0].status,
        MessageStatus::Deferred
    );
    wx.store_context_for_test(&cfg, owner, "local-only")
        .unwrap();
    super::schedule_exec::send_schedule_auto_paused_alert(&service, &schedule, "test alarm").await;
    assert_eq!(wx.estimate(&cfg)["attempts"], 1);
    let mut ids = vec![];
    for name in ["first", "second"] {
        let (status,body)=http_json(addr,"POST","/api/im-gateway/manager/tasks/spawn",Some(json!({
            "providerId":cfg.id,"name":name,"prompt":"fake runner","workDir":temp.path().display().to_string(),
            "parentSessionKey":format!("{}:{owner}",cfg.id),"runnerId":"mock-rollover",
            "receiveIdType":"open_id","receiveId":owner,"notifyParent":false
        }))).await;
        assert_eq!(status, 202, "{body}");
        let id = body["task"]["taskId"].as_str().unwrap().to_owned();
        assert!(wx.worker_binding(&cfg, owner, &id, false).unwrap());
        ids.push(id);
    }
    assert_ne!(ids[0], ids[1]);
    for id in ids {
        wait_for_task_status_and_summary(addr, &id, "completed", Some("PUBLIC_RESULT")).await;
    }
    assert_eq!(wx.estimate(&cfg)["active_tasks"], 0);
    let records = requests.lock();
    assert!(records.iter().any(|body| body["status"] == 1));
    assert_eq!(
        records
            .iter()
            .filter(|body| body.get("msg").is_some())
            .count(),
        1
    );
    assert!(!format!("{records:?}").contains("PRIVATE"));
}

#[tokio::test]
async fn delivery_policy_adoption_binds_once_and_feishu_progress_preserves_thread() {
    use super::super::messages::handle_messages_send_body;
    use crate::im_gateway::weixin::weixin_tests::delivery_mock;
    let _guard = env_lock().lock().await;
    let dir = tempfile::tempdir().unwrap();
    let _data = crate::test_env::BifrostDataDirGuard::set(dir.path());
    let _local = ScopedEnvVar::set("BIFROST_E2E_ALLOW_WEIXIN_LOOPBACK_BASE_URL", "1");
    let _feishu = ScopedEnvVar::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
    let service = Arc::new(ImGatewayService::new(dir.path()));
    let (mut cfg, _) = delivery_mock().await;
    cfg.event_connection_enabled = false;
    service.provider_store.add(cfg.clone()).unwrap();
    let (addr, _srv) = spawn_im_gateway_server(service.clone()).await;
    let (status, result) = http_json(addr, "POST", "/api/im-gateway/manager/tasks/adopt",
        Some(json!({"externalSessionId":"existing-local-mock","adapter":"codex","providerId":cfg.id,"workDir":dir.path()}))).await;
    assert_eq!(status, 201, "{result}");
    let id = result["task"]["taskId"].as_str().unwrap();
    let wx = service.connection_manager.weixin_provider();
    let user = cfg.owner_open_id.clone().unwrap();
    assert!(wx.worker_binding(&cfg, &user, id, false).unwrap());
    cfg.secret_ref = Some("another-login".into());
    assert!(!wx.worker_binding(&cfg, &user, id, false).unwrap());

    let (url, calls, _, _server) = spawn_controllable_feishu_server().await;
    add_feishu_provider(&service, "thread-progress", &url);
    let body = json!({"provider_id":"thread-progress","destination":{"mode":"owner"},
        "reply_to_message_id":"om_origin","reply_in_thread":true,
        "parts":[{"type":"progress","task_id":"wt_1","run_id":"turn_2","state":"checking"}]});
    let result = handle_messages_send_body(&service, serde_json::from_value(body).unwrap()).await;
    assert!(result.status().is_success(), "{:?}", result.status());
    let calls = calls.lock();
    let reply = calls
        .iter()
        .find(|c| c.path.ends_with("/messages/om_origin/reply"))
        .unwrap();
    assert_eq!(reply.body["reply_in_thread"], true);
    assert!(reply.body.to_string().contains("turn_2"));
    assert!(!calls.iter().any(|c| c.path.ends_with("/im/v1/messages")));
}

#[tokio::test]
async fn delivery_policy_discards_answered_and_replaced_questions_without_losing_results() {
    use super::callbacks::{
        dispatch_manager_callback_turn, CallbackBucketKey, CallbackRoute, WorkerCallbackNotice,
    };
    use crate::im_gateway::{
        manager_store::PendingWorkerQuestion, weixin::weixin_tests::delivery_mock,
    };
    let _guard = env_lock().lock().await;
    let _local = ScopedEnvVar::set("BIFROST_E2E_ALLOW_WEIXIN_LOOPBACK_BASE_URL", "1");
    let dir = tempfile::tempdir().unwrap();
    let service = Arc::new(ImGatewayService::new(dir.path()));
    let (mut cfg, sent) = delivery_mock().await;
    cfg.event_connection_enabled = false;
    service.provider_store.add(cfg.clone()).unwrap();
    let user = cfg.owner_open_id.clone().unwrap();
    let wx = service.connection_manager.weixin_provider();
    let route = CallbackRoute {
        im_receive_id: Some(user.clone()),
        im_receive_id_type: Some("open_id".into()),
        ..Default::default()
    };
    let key = CallbackBucketKey {
        provider_id: cfg.id.clone(),
        parent_session_key: format!("{}:{user}", cfg.id),
        route: route.clone(),
    };
    let mut notices = Vec::new();
    let question = |name: &str| PendingWorkerQuestion {
        input_prompt_id: None,
        question: name.to_owned(),
        options: vec!["继续".into()],
        choice_card_message_id: None,
        created_at: 42,
    };
    for id in ["wt_answered", "wt_replaced", "wt_still_live", "wt_result"] {
        let mut task = sample_task(None, None, None);
        task.task_id = id.to_owned();
        task.provider_id = cfg.id.clone();
        task.worker_session_key = format!("worker:{id}");
        task.parent_session_key = key.parent_session_key.clone();
        task.im_receive_id = Some(user.clone());
        task.summary = Some("durable report".into());
        if id != "wt_result" {
            task.status = ManagerTaskStatus::NeedsInput;
            task.pending_question = Some(question(id));
        }
        service.manager_store.create_task(&task).unwrap();
        wx.worker_binding(&cfg, &user, id, true).unwrap();
        notices.push(WorkerCallbackNotice::from_task(&task));
    }
    dispatch_manager_callback_turn(&service, &key, &route, &notices, Duration::ZERO).await;
    assert_eq!(wx.estimate(&cfg)["pending"], 1);
    assert!(sent.lock().is_empty());
    service
        .manager_store
        .set_pending_question(
            "wt_answered",
            None,
            Some(ManagerTaskStatus::Running),
            now_ms(),
        )
        .unwrap();
    service
        .manager_store
        .set_pending_question(
            "wt_replaced",
            Some(&question("new question")),
            None,
            now_ms(),
        )
        .unwrap();
    for mid in ["a", "b"] {
        wx.accept_inbound(&cfg,&mut json!({"message_type":1,"message_id":mid,"context_token":"ctx","from_user_id":user,"text":"hi"})).await.unwrap();
    }
    assert_eq!(wx.estimate(&cfg)["pending"], 0);
    let records = sent.lock();
    assert_eq!(records.len(), 1);
    let text = records[0]["msg"]["item_list"][0]["text_item"]["text"]
        .as_str()
        .unwrap();
    assert!(
        !text.contains("wt_answered") && !text.contains("wt_replaced"),
        "{text}"
    );
    assert!(
        text.contains("durable report") && text.contains("/manager_choice wt_still_live 0"),
        "{text}"
    );
}
