use std::net::SocketAddr;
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
};
use crate::im_gateway::manager_schedule_types::{ScheduleManagerTask, ScheduleMisfirePolicy};
use crate::im_gateway::scheduler::{DueScheduleAction, ImScheduler};
use crate::im_gateway::types::{
    ImMessageChannelBinding, ImProviderAgentConfig, ImProviderAgentMode, ImProviderConfig,
    ImProviderType, ImSchedule, MessageTargetMode, ScheduleTaskType, ScheduleTrigger,
};

use super::super::*;

fn env_lock() -> &'static tokio::sync::Mutex<()> {
    super::super::tests::IM_GATEWAY_TEST_ENV_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

struct ScopedEnvVar {
    key: &'static str,
    prev: Option<std::ffi::OsString>,
}

impl ScopedEnvVar {
    fn set(key: &'static str, value: &str) -> Self {
        let prev = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, prev }
    }
}

impl Drop for ScopedEnvVar {
    fn drop(&mut self) {
        if let Some(prev) = self.prev.take() {
            std::env::set_var(self.key, prev);
        } else {
            std::env::remove_var(self.key);
        }
    }
}

async fn spawn_test_server(
    service: SharedImGatewayService,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test server");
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

async fn spawn_fake_feishu() -> (
    String,
    Arc<parking_lot::Mutex<Vec<(String, Value)>>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake feishu");
    let addr = listener.local_addr().expect("feishu addr");
    let recorded = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let recorded_clone = Arc::clone(&recorded);
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let recorded = Arc::clone(&recorded_clone);
            tokio::spawn(async move {
                let handler = service_fn(move |req: Request<Incoming>| {
                    let recorded = Arc::clone(&recorded);
                    async move {
                        let path = req.uri().path().to_string();
                        let body = req
                            .collect()
                            .await
                            .map(|c| c.to_bytes())
                            .unwrap_or_default();
                        let json_body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                        recorded.lock().push((path.clone(), json_body));

                        let payload = if path == "/ilink/bot/sendmessage" {
                            json!({"ret": 0, "message_id": "wx-test-digest"})
                        } else if path.contains("tenant_access_token") {
                            json!({
                                "code": 0,
                                "tenant_access_token": "t-fake-token",
                                "expire": 7200
                            })
                        } else {
                            json!({
                                "code": 0,
                                "data": { "message_id": format!("om_sched_{}", uuid_short()) }
                            })
                        };
                        let resp = Response::builder()
                            .status(StatusCode::OK)
                            .header("Content-Type", "application/json")
                            .body(Full::new(Bytes::from(payload.to_string())))
                            .unwrap();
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
    (format!("http://{addr}/open-apis"), recorded, task)
}

async fn http_json(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
    caller_session: Option<&str>,
) -> (StatusCode, Value) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("http://{addr}{path}");
    let mut req = match method {
        "GET" => client.get(&url),
        "POST" => client.post(&url),
        "PATCH" => client.patch(&url),
        "DELETE" => client.delete(&url),
        other => panic!("unsupported method {other}"),
    };
    if let Some(session) = caller_session {
        req = req.header("X-Bifrost-Session-Key", session);
    }
    if let Some(b) = body {
        req = req.json(&b);
    }
    let resp = req.send().await.expect("send http request");
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap();
    let text = resp.text().await.unwrap_or_default();
    let val = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }));
    (status, val)
}

fn make_feishu_provider(id: &str, base_url: &str, mode: ImProviderAgentMode) -> ImProviderConfig {
    ImProviderConfig {
        id: id.to_string(),
        provider_type: ImProviderType::Feishu,
        display_name: format!("Provider {id}"),
        enabled: true,
        base_url: Some(base_url.to_string()),
        app_id: Some("cli_test_sched".to_string()),
        secret_ref: Some("secret-test".to_string()),
        owner_open_id: Some("ou_owner_sched".to_string()),
        owner_auth_enabled: true,
        non_owner_dm_policy: Default::default(),
        event_connection_enabled: false,
        event_types: Vec::new(),
        agent_config: Some(ImProviderAgentConfig {
            mode: Some(mode),
            ..Default::default()
        }),
        group_thread_auto_follow: None,
        created_at: 1,
        updated_at: 1,
    }
}

fn test_python_executable() -> &'static str {
    if cfg!(windows) {
        "python"
    } else {
        "python3"
    }
}

fn configure_mock_runner(service: &ImGatewayService, runner_id: &str, python_script: &str) {
    let mut cfg = service.external_cli_config_store.load();
    cfg.default_runner_id = runner_id.to_string();
    cfg.runners.insert(
        runner_id.to_string(),
        ExternalCliAgentSettings {
            enabled: true,
            adapter: "mock".to_string(),
            instructions: None,
            adapter_config: ExternalCliAdapterConfig {
                executable: Some(test_python_executable().to_string()),
                args: vec!["-c".to_string(), python_script.to_string()],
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
        .expect("save external cli config");
}

#[test]
fn once_trigger_min_interval_and_misfire_evaluation_cover_all_policies() {
    let now = 1_800_000_000_000u64;

    let once_future = ScheduleTrigger::Once {
        run_at: now + 60_000,
    };
    assert_eq!(
        ImScheduler::compute_next_run(&once_future, now),
        Some(now + 60_000)
    );
    assert_eq!(
        ImScheduler::preview_next_runs(&once_future, now, 3).unwrap(),
        vec![now + 60_000]
    );
    assert!(ImScheduler::preview_next_runs(&once_future, now, 0)
        .unwrap()
        .is_empty());

    let once_past = ScheduleTrigger::Once {
        run_at: now - 10_000,
    };
    assert_eq!(ImScheduler::compute_next_run(&once_past, now), None);
    assert!(ImScheduler::preview_next_runs(&once_past, now, 3)
        .unwrap()
        .is_empty());

    let once_zero = ScheduleTrigger::Once { run_at: 0 };
    assert!(ImScheduler::compute_next_run_result(&once_zero, now).is_err());
    assert!(ImScheduler::preview_next_runs(&once_zero, now, 3).is_err());

    // Minimum interval validation
    assert!(ImScheduler::validate_min_interval(
        &ScheduleTrigger::Interval { every_ms: 10_000 },
        now,
        60_000
    )
    .is_err());
    assert!(ImScheduler::validate_min_interval(
        &ScheduleTrigger::Interval { every_ms: 60_000 },
        now,
        60_000
    )
    .is_ok());
    // Every-second 6-field cron fails 60s min interval
    assert!(ImScheduler::validate_min_interval(
        &ScheduleTrigger::Cron {
            expr: "* * * * * *".to_string(),
            timezone: "UTC".to_string(),
        },
        now,
        60_000
    )
    .is_err());
    assert!(ImScheduler::validate_min_interval(&once_future, now, 60_000).is_ok());

    // Misfire & lifecycle evaluation
    let mut base = ImSchedule {
        id: "m1".to_string(),
        name: "Misfire Test".to_string(),
        enabled: true,
        idempotency_key: None,
        message_channel: Some(ImMessageChannelBinding {
            provider_id: "p1".to_string(),
            target_id: "owner".to_string(),
            target_mode: MessageTargetMode::Owner,
        }),
        trigger: ScheduleTrigger::Interval { every_ms: 300_000 },
        task_type: ScheduleTaskType::Manager,
        script: Default::default(),
        agent: None,
        manager: Some(ScheduleManagerTask {
            prompt: "Check".to_string(),
            ..Default::default()
        }),
        timeout_ms: 60_000,
        max_output_bytes: 4096,
        concurrency_policy: Default::default(),
        misfire_policy: None,
        misfire_grace_ms: None,
        max_runs: None,
        expires_at: None,
        max_consecutive_failures: None,
        retry: Default::default(),
        next_run_at: Some(now - 10_000),
        last_run_at: None,
        last_run_id: None,
        last_run_status: None,
        run_count: 0,
        consecutive_failures: 0,
        auto_paused_reason: None,
        created_at: 1,
        updated_at: 1,
    };

    // Within 60s jitter -> normal run
    assert_eq!(
        ImScheduler::evaluate_due_schedule(&base, now),
        DueScheduleAction::Run { misfired: false }
    );

    // Missed by 5 minutes under default Skip policy -> SkipMissed
    base.next_run_at = Some(now - 300_000);
    assert_eq!(
        ImScheduler::evaluate_due_schedule(&base, now),
        DueScheduleAction::SkipMissed
    );

    // CoalesceOne within grace -> Run { misfired: true }
    base.misfire_policy = Some(ScheduleMisfirePolicy::CoalesceOne);
    base.misfire_grace_ms = Some(600_000);
    assert_eq!(
        ImScheduler::evaluate_due_schedule(&base, now),
        DueScheduleAction::Run { misfired: true }
    );

    // CoalesceOne outside grace -> SkipMissed
    base.next_run_at = Some(now - 900_000);
    assert_eq!(
        ImScheduler::evaluate_due_schedule(&base, now),
        DueScheduleAction::SkipMissed
    );

    // Once schedule defaults to CoalesceOne within 24h grace
    let mut once_sched = base.clone();
    once_sched.trigger = ScheduleTrigger::Once {
        run_at: now - 300_000,
    };
    once_sched.misfire_policy = None;
    once_sched.misfire_grace_ms = None;
    once_sched.next_run_at = Some(now - 300_000);
    assert_eq!(
        ImScheduler::evaluate_due_schedule(&once_sched, now),
        DueScheduleAction::Run { misfired: true }
    );
    // Once with explicit Skip -> DisableExpired
    once_sched.misfire_policy = Some(ScheduleMisfirePolicy::Skip);
    assert!(matches!(
        ImScheduler::evaluate_due_schedule(&once_sched, now),
        DueScheduleAction::DisableExpired(_)
    ));
    // Once outside grace -> DisableExpired
    once_sched.misfire_policy = Some(ScheduleMisfirePolicy::CoalesceOne);
    once_sched.misfire_grace_ms = Some(120_000);
    assert!(matches!(
        ImScheduler::evaluate_due_schedule(&once_sched, now),
        DueScheduleAction::DisableExpired(_)
    ));

    // max_runs & expires_at
    let mut limited = base.clone();
    limited.next_run_at = Some(now - 1_000);
    limited.max_runs = Some(2);
    limited.run_count = 2;
    assert!(matches!(
        ImScheduler::evaluate_due_schedule(&limited, now),
        DueScheduleAction::DisableExpired(_)
    ));
    assert_eq!(
        ImScheduler::compute_next_run_for_schedule(&limited, now),
        None
    );

    let mut expiring = base.clone();
    expiring.expires_at = Some(now);
    assert!(matches!(
        ImScheduler::evaluate_due_schedule(&expiring, now),
        DueScheduleAction::DisableExpired(_)
    ));
}

#[tokio::test]
async fn manager_schedules_http_crud_security_guardrails_and_execution_flow() {
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let _data_dir_guard = crate::test_env::BifrostDataDirGuard::set(temp.path());
    let _exec_mode_guard = ScopedEnvVar::set("BIFROST_IM_GATEWAY_EXECUTION_MODE", "inline");
    let _loopback_guard = ScopedEnvVar::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
    let _quota_guard = ScopedEnvVar::set("BIFROST_SCHEDULE_MAX_PER_PROVIDER", "2");

    let (feishu_url, feishu_calls, feishu_task) = spawn_fake_feishu().await;
    let service = Arc::new(ImGatewayService::new_with_agent_proxy_port(
        temp.path(),
        Some(18899),
    ));
    let provider = make_feishu_provider("feishu-mgr", &feishu_url, ImProviderAgentMode::Manager);
    service.provider_store.add(provider.clone()).unwrap();

    // Mock runner that validates Manager Workspace + Scheduled Wakeup prompt and honors NO_ACTION!
    configure_mock_runner(
        &service,
        "mock-mgr",
        r#"import json, sys
text = sys.stdin.buffer.read().decode("utf-8", errors="replace")
if "SILENT_CHECK" in text:
    out = {"type": "assistant_final", "content": "NO_ACTION"}
elif "FAIL_NOW" in text:
    sys.exit(2)
elif "Bifrost Manager Scheduled Wakeup" in text and "Agent Manager Mode: enabled" in text:
    out = {"type": "assistant_final", "content": "Morning digest: all services healthy."}
else:
    out = {"type": "assistant_final", "content": "MISSING_MANAGER_CONTEXT"}
sys.stdout.buffer.write((json.dumps(out) + "\n").encode("utf-8"))
"#,
    );

    let (addr, server_task) = spawn_test_server(Arc::clone(&service)).await;
    let future_ts = now_ms() + 600_000;

    // 1. Worker caller is rejected with HTTP 403 Forbidden
    let (status, err_body) = http_json(
        addr,
        "POST",
        "/_bifrost/api/im-gateway/manager/schedules",
        Some(json!({
            "name": "Unauthorized Worker Cron",
            "providerId": "feishu-mgr",
            "trigger": { "type": "once", "run_at": future_ts },
            "prompt": "Do something"
        })),
        Some("mgr-worker:feishu-mgr:wt_evil"),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body={err_body}");

    // 2. Min-interval guardrail rejects sub-60s Manager schedules
    let (status, err_body) = http_json(
        addr,
        "POST",
        "/_bifrost/api/im-gateway/manager/schedules/preview",
        Some(json!({
            "name": "Too Fast",
            "providerId": "feishu-mgr",
            "trigger": { "type": "interval", "every_ms": 5000 },
            "prompt": "Spam"
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body={err_body}");
    assert!(err_body["error"]
        .as_str()
        .unwrap_or("")
        .contains("minimum allowed interval"));

    // 3. Preview valid Cron Manager schedule
    let create_payload = json!({
        "name": "Morning Digest",
        "providerId": "feishu-mgr",
        "trigger": { "type": "cron", "expr": "0 9 * * 1-5", "timezone": "Asia/Shanghai" },
        "prompt": "Produce morning digest",
        "sessionMode": "manager_session",
        "deliveryMode": "auto",
        "runnerId": "mock-mgr",
        "model": "gpt-lite",
        "reasoningEffort": "low",
        "maxConsecutiveFailures": 2,
        "idempotencyKey": "idem-morning-1"
    });
    let (status, preview_body) = http_json(
        addr,
        "POST",
        "/_bifrost/api/im-gateway/manager/schedules/preview",
        Some(create_payload.clone()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={preview_body}");
    assert_eq!(
        preview_body["upcoming_run_times"].as_array().unwrap().len(),
        3
    );
    assert_eq!(preview_body["schedule"]["task_type"], "manager");

    // 4. Create schedule + idempotent replay + conflict check
    let (status, created) = http_json(
        addr,
        "POST",
        "/_bifrost/api/im-gateway/manager/schedules",
        Some(create_payload.clone()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={created}");
    let sched_id = created["schedule"]["id"].as_str().unwrap().to_string();

    let (status, replayed) = http_json(
        addr,
        "POST",
        "/_bifrost/api/im-gateway/manager/schedules",
        Some(create_payload.clone()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(replayed["idempotentReplay"], true);
    assert_eq!(replayed["schedule"]["id"], sched_id);

    let mut conflict_payload = create_payload.clone();
    conflict_payload["name"] = json!("Different Name Same Key");
    let (status, _) = http_json(
        addr,
        "POST",
        "/_bifrost/api/im-gateway/manager/schedules",
        Some(conflict_payload),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // 5. Run manually -> Manager woken up with full context and delivers Feishu native `post` bubble!
    let (status, run_resp) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}/run"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={run_resp}");
    assert_eq!(run_resp["run"]["status"], "success", "body={run_resp}");
    assert_eq!(
        run_resp["run"]["delivery_status"],
        "delivered",
        "logs={:?}, feishu={:?}",
        service.message_log_store.list(),
        *feishu_calls.lock()
    );
    assert_eq!(
        run_resp["run"]["agent_final_response"],
        "Morning digest: all services healthy."
    );
    let sent_posts: Vec<_> = feishu_calls
        .lock()
        .iter()
        .filter(|(p, b)| p.contains("/im/v1/messages") && b["msg_type"] == "post")
        .cloned()
        .collect();
    assert_eq!(sent_posts.len(), 1, "expected 1 native Feishu post bubble");

    // 6. Create second schedule with `isolated_manager` + `NO_ACTION` -> stays completely silent!
    let (status, silent_created) = http_json(
        addr,
        "POST",
        "/_bifrost/api/im-gateway/manager/schedules",
        Some(json!({
            "name": "Silent Check",
            "providerId": "feishu-mgr",
            "trigger": { "type": "once", "run_at": future_ts },
            "prompt": "SILENT_CHECK",
            "sessionMode": "isolated_manager",
            "deliveryMode": "auto",
            "runnerId": "mock-mgr"
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={silent_created}");
    let silent_id = silent_created["schedule"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 7. Provider quota guardrail rejects 3rd active schedule with HTTP 429
    let (status, quota_err) = http_json(
        addr,
        "POST",
        "/_bifrost/api/im-gateway/manager/schedules",
        Some(json!({
            "name": "Over Quota",
            "providerId": "feishu-mgr",
            "trigger": { "type": "once", "run_at": future_ts + 60_000 },
            "prompt": "Over quota",
            "runnerId": "mock-mgr"
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "body={quota_err}");

    // Run silent schedule -> NO_ACTION suppresses IM message AND auto-disables Once schedule!
    let feishu_count_before = feishu_calls.lock().len();
    let (status, silent_run) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{silent_id}/run"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={silent_run}");
    assert_eq!(silent_run["run"]["status"], "success");
    assert_eq!(silent_run["run"]["delivery_status"], "silent_no_action");
    assert_eq!(
        feishu_calls.lock().len(),
        feishu_count_before,
        "NO_ACTION must not send any IM message"
    );
    let (_, silent_detail) = http_json(
        addr,
        "GET",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{silent_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(silent_detail["schedule"]["enabled"], false);
    assert_eq!(silent_detail["schedule"]["run_count"], 1);

    // 8. PATCH schedule to trigger FAIL_NOW twice -> circuit breaker auto-pauses & sends alert!
    let (status, patched) = http_json(
        addr,
        "PATCH",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}"),
        Some(json!({ "prompt": "FAIL_NOW", "maxConsecutiveFailures": 2 })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={patched}");

    let _ = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}/run"),
        Some(json!({})),
        None,
    )
    .await;
    let _ = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}/run"),
        Some(json!({})),
        None,
    )
    .await;

    let (status, after_fail) = http_json(
        addr,
        "GET",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(after_fail["schedule"]["enabled"], false);
    assert_eq!(after_fail["schedule"]["consecutive_failures"], 2);
    assert!(after_fail["schedule"]["auto_paused_reason"]
        .as_str()
        .unwrap_or("")
        .contains("auto-paused after 2 consecutive failures"));

    // Runtime context renders auto-paused schedule & CLI templates
    let runtime_ctx = super::render_manager_runtime_context(
        temp.path(),
        Some(18899),
        &service.manager_store,
        &provider,
        "feishu-mgr:ou_owner_sched",
        Some(("chat_id", "oc_chat_1")),
        None,
        None,
        None,
        None,
    )
    .expect("manager runtime context");
    assert!(runtime_ctx.contains("Managed Schedules ("));
    assert!(runtime_ctx.contains("[auto_paused]"));
    assert!(runtime_ctx.contains("agent schedule <preview|add>"));

    // 9. Resume resets consecutive_failures & clears auto_paused_reason; Pause & Delete work
    let (status, resumed) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}/resume"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={resumed}");
    assert_eq!(resumed["schedule"]["enabled"], true);
    assert_eq!(resumed["schedule"]["consecutive_failures"], 0);
    assert!(resumed["schedule"]["auto_paused_reason"].is_null());

    let (status, list_resp) = http_json(
        addr,
        "GET",
        "/_bifrost/api/im-gateway/manager/schedules?provider_id=feishu-mgr&enabled=true",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list_resp["schedules"].as_array().unwrap().len(), 1);
    assert_eq!(list_resp["summary"]["active"], 1);

    let (status, _) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}/pause"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, runs_resp) = http_json(
        addr,
        "GET",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}/runs"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(runs_resp["runs"].as_array().unwrap().len() >= 3);

    // Edge validations: immutable idempotencyKey on PATCH, 404/405 routes
    let (status, _) = http_json(
        addr,
        "PATCH",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}"),
        Some(json!({ "idempotencyKey": "new-key" })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = http_json(
        addr,
        "GET",
        "/_bifrost/api/im-gateway/manager/schedules/nonexistent-id",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = http_json(
        addr,
        "GET",
        "/_bifrost/api/im-gateway/manager/schedules/preview",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);

    let (status, _) = http_json(
        addr,
        "DELETE",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    server_task.abort();
    feishu_task.abort();
    let _ = Duration::from_millis(1);
}

#[tokio::test]
async fn process_due_schedule_handles_misfire_skip_expiry_once_and_silent_delivery() {
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let _data_dir_guard = crate::test_env::BifrostDataDirGuard::set(temp.path());
    let _exec_mode_guard = ScopedEnvVar::set("BIFROST_IM_GATEWAY_EXECUTION_MODE", "inline");
    let _loopback_guard = ScopedEnvVar::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");

    let (feishu_url, feishu_calls, feishu_task) = spawn_fake_feishu().await;
    let service = Arc::new(ImGatewayService::new_with_agent_proxy_port(
        temp.path(),
        Some(18898),
    ));
    let provider = make_feishu_provider("feishu-due", &feishu_url, ImProviderAgentMode::Manager);
    service.provider_store.add(provider).unwrap();
    configure_mock_runner(
        &service,
        "mock-due",
        r#"import json, sys
sys.stdin.buffer.read()
sys.stdout.buffer.write((json.dumps({"type": "assistant_final", "content": "Silent audit completed"}) + "\n").encode("utf-8"))
"#,
    );

    let now = now_ms();
    // 1. Recurring schedule missed by 5 minutes under Skip -> skipped & advanced without running
    let skipped_sched = ImSchedule {
        id: "sched-skip".to_string(),
        name: "Skip Missed".to_string(),
        enabled: true,
        idempotency_key: None,
        message_channel: Some(ImMessageChannelBinding {
            provider_id: "feishu-due".to_string(),
            target_id: "owner".to_string(),
            target_mode: MessageTargetMode::Owner,
        }),
        trigger: ScheduleTrigger::Interval { every_ms: 300_000 },
        task_type: ScheduleTaskType::Manager,
        script: Default::default(),
        agent: None,
        manager: Some(ScheduleManagerTask {
            prompt: "Skip test".to_string(),
            runner_id: Some("mock-due".to_string()),
            ..Default::default()
        }),
        timeout_ms: 30_000,
        max_output_bytes: 4096,
        concurrency_policy: Default::default(),
        misfire_policy: Some(ScheduleMisfirePolicy::Skip),
        misfire_grace_ms: None,
        max_runs: None,
        expires_at: None,
        max_consecutive_failures: Some(5),
        retry: Default::default(),
        next_run_at: Some(now - 300_000),
        last_run_at: None,
        last_run_id: None,
        last_run_status: None,
        run_count: 0,
        consecutive_failures: 0,
        auto_paused_reason: None,
        created_at: 1,
        updated_at: 1,
    };
    service.schedule_store.add(skipped_sched.clone()).unwrap();
    service.process_due_schedule(skipped_sched, now);
    let after_skip = service.schedule_store.get("sched-skip").unwrap();
    assert!(after_skip.enabled);
    assert!(after_skip.next_run_at.unwrap_or(0) > now);
    assert!(service.run_store.list_by_schedule("sched-skip").is_empty());

    // 2. Expired schedule -> disabled with auto_paused_reason
    let mut expired_sched = after_skip.clone();
    expired_sched.id = "sched-expired".to_string();
    expired_sched.expires_at = Some(now - 1_000);
    expired_sched.next_run_at = Some(now - 2_000);
    service.schedule_store.add(expired_sched.clone()).unwrap();
    service.process_due_schedule(expired_sched, now);
    let after_exp = service.schedule_store.get("sched-expired").unwrap();
    assert!(!after_exp.enabled);
    assert!(after_exp.next_run_at.is_none());
    assert!(after_exp.auto_paused_reason.is_some());

    // 3. One-shot Manager schedule with `delivery_mode = silent` & `isolated_manager` -> executes once, auto-disables, sends 0 IM messages!
    let once_sched = ImSchedule {
        id: "sched-once-silent".to_string(),
        name: "One-shot Silent".to_string(),
        enabled: true,
        idempotency_key: None,
        message_channel: Some(ImMessageChannelBinding {
            provider_id: "feishu-due".to_string(),
            target_id: "owner".to_string(),
            target_mode: MessageTargetMode::Owner,
        }),
        trigger: ScheduleTrigger::Once {
            run_at: now - 5_000,
        },
        task_type: ScheduleTaskType::Manager,
        script: Default::default(),
        agent: None,
        manager: Some(ScheduleManagerTask {
            prompt: "Run silent check".to_string(),
            session_mode: crate::im_gateway::ManagerScheduleSessionMode::IsolatedManager,
            reset_session_each_run: false,
            delivery_mode: crate::im_gateway::ManagerScheduleDeliveryMode::Silent,
            runner_id: Some("mock-due".to_string()),
            ..Default::default()
        }),
        timeout_ms: 30_000,
        max_output_bytes: 4096,
        concurrency_policy: Default::default(),
        misfire_policy: None,
        misfire_grace_ms: None,
        max_runs: None,
        expires_at: None,
        max_consecutive_failures: Some(5),
        retry: Default::default(),
        next_run_at: Some(now - 5_000),
        last_run_at: None,
        last_run_id: None,
        last_run_status: None,
        run_count: 0,
        consecutive_failures: 0,
        auto_paused_reason: None,
        created_at: 1,
        updated_at: 1,
    };
    service.schedule_store.add(once_sched.clone()).unwrap();
    service.process_due_schedule(once_sched, now);
    for _ in 0..200 {
        if !service.scheduler.is_running("sched-once-silent") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let after_once = service.schedule_store.get("sched-once-silent").unwrap();
    assert!(!after_once.enabled);
    assert!(after_once.next_run_at.is_none());
    assert_eq!(after_once.run_count, 1);
    let runs = service.run_store.list_by_schedule("sched-once-silent");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].delivery_status.as_deref(), Some("silent_policy"));
    assert!(
        feishu_calls.lock().is_empty(),
        "silent delivery must send 0 IM messages"
    );

    feishu_task.abort();
}

#[tokio::test]
async fn manager_schedule_edge_paths_patch_delivery_queue_drain_and_context_cover_all_branches() {
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let _data_dir_guard = crate::test_env::BifrostDataDirGuard::set(temp.path());
    let _exec_mode_guard = ScopedEnvVar::set("BIFROST_IM_GATEWAY_EXECUTION_MODE", "inline");
    let _loopback_guard = ScopedEnvVar::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");

    let (feishu_url, feishu_calls, feishu_task) = spawn_fake_feishu().await;
    let service = Arc::new(ImGatewayService::new_with_agent_proxy_port(
        temp.path(),
        Some(18897),
    ));
    let mgr_provider =
        make_feishu_provider("feishu-edge", &feishu_url, ImProviderAgentMode::Manager);
    let direct_provider =
        make_feishu_provider("feishu-direct", &feishu_url, ImProviderAgentMode::Direct);
    service.provider_store.add(mgr_provider.clone()).unwrap();
    service.provider_store.add(direct_provider).unwrap();

    configure_mock_runner(
        &service,
        "mock-edge",
        r#"import json, sys
text = sys.stdin.buffer.read().decode("utf-8", errors="replace")
content = "" if "EMPTY_OK" in text else "Followup handled"
sys.stdout.buffer.write((json.dumps({"type": "assistant_final", "content": content}) + "\n").encode("utf-8"))
"#,
    );
    {
        let mut cfg = service.external_cli_config_store.load();
        cfg.runners.insert(
            "disabled-runner".to_string(),
            ExternalCliAgentSettings {
                enabled: false,
                adapter: "mock".to_string(),
                instructions: None,
                adapter_config: ExternalCliAdapterConfig::default(),
                inject_bifrost_tools: false,
                skill_paths: Vec::new(),
                delivery_mode: ExternalCliDeliveryMode::FinalReply,
            },
        );
        service.external_cli_config_store.save(cfg).unwrap();
    }

    let mut patch_target = ImSchedule {
        id: "patch-1".to_string(),
        name: "Patch Test".to_string(),
        enabled: true,
        idempotency_key: None,
        message_channel: Some(ImMessageChannelBinding {
            provider_id: "feishu-edge".to_string(),
            target_id: "owner".to_string(),
            target_mode: MessageTargetMode::Owner,
        }),
        trigger: ScheduleTrigger::Interval { every_ms: 120_000 },
        task_type: ScheduleTaskType::Script,
        script: Default::default(),
        agent: None,
        manager: Some(ScheduleManagerTask {
            prompt: "Initial".to_string(),
            ..Default::default()
        }),
        timeout_ms: 30_000,
        max_output_bytes: 4096,
        concurrency_policy: Default::default(),
        misfire_policy: None,
        misfire_grace_ms: None,
        max_runs: None,
        expires_at: None,
        max_consecutive_failures: None,
        retry: Default::default(),
        next_run_at: None,
        last_run_at: None,
        last_run_id: None,
        last_run_status: None,
        run_count: 0,
        consecutive_failures: 0,
        auto_paused_reason: None,
        created_at: 1,
        updated_at: 1,
    };
    patch_target.infer_task_type();
    assert_eq!(patch_target.task_type, ScheduleTaskType::Manager);
    assert_eq!(patch_target.effective_max_consecutive_failures(), Some(5));
    patch_target.max_consecutive_failures = Some(0);
    assert_eq!(patch_target.effective_max_consecutive_failures(), None);

    apply_schedule_patch(
        &mut patch_target,
        &json!({
            "manager": {
                "prompt": "Updated prompt",
                "parentSessionKey": "feishu-edge:ou_owner_sched",
                "sessionMode": "isolated_manager",
                "resetSessionEachRun": false,
                "deliveryMode": "always",
                "runnerId": "mock-edge",
                "model": "gpt-lite",
                "reasoningEffort": "medium",
                "workDir": temp.path().display().to_string(),
                "conversationRef": { "adapter": "mock", "threadId": "thr_1", "updatedAt": 10 }
            },
            "concurrencyPolicy": "queue_one",
            "misfirePolicy": "coalesce_one",
            "misfireGraceMs": 120000,
            "maxRuns": 4,
            "expiresAt": now_ms() + 3_600_000,
            "maxConsecutiveFailures": 3,
            "retry": { "max_retries": 1, "delay_ms": 10 }
        }),
    );
    assert_eq!(
        patch_target.manager.as_ref().unwrap().prompt,
        "Updated prompt"
    );
    apply_schedule_patch(
        &mut patch_target,
        &json!({
            "manager": { "conversationRef": null },
            "misfirePolicy": null,
            "misfireGraceMs": null,
            "maxRuns": null,
            "expiresAt": null,
            "maxConsecutiveFailures": null
        }),
    );
    assert!(patch_target.misfire_policy.is_none());

    let mut bad = patch_target.clone();
    bad.max_runs = Some(0);
    assert!(bad.validate_for_save().is_err());
    bad.max_runs = None;
    bad.trigger = ScheduleTrigger::Once { run_at: 0 };
    assert!(bad.validate_for_save().is_err());
    bad.trigger = ScheduleTrigger::Interval { every_ms: 120_000 };
    bad.manager.as_mut().unwrap().prompt.clear();
    assert!(bad.validate_for_save().is_err());
    bad.message_channel = None;
    assert!(bad.validate_for_save().is_err());

    for mut bad_exec in [
        {
            let mut s = patch_target.clone();
            s.manager = None;
            s
        },
        {
            let mut s = patch_target.clone();
            s.manager.as_mut().unwrap().prompt = "   ".to_string();
            s
        },
        {
            let mut s = patch_target.clone();
            s.message_channel = None;
            s
        },
        {
            let mut s = patch_target.clone();
            s.manager.as_mut().unwrap().runner_id = Some("no-such-runner".to_string());
            s
        },
        {
            let mut s = patch_target.clone();
            s.manager.as_mut().unwrap().runner_id = Some("disabled-runner".to_string());
            s
        },
    ] {
        let r = super::schedule_exec::execute_manager_schedule_once(
            &service,
            &bad_exec,
            uuid_short(),
            crate::im_gateway::types::TriggerSource::ManualRun,
            false,
            None,
        )
        .await;
        assert_eq!(r.status, crate::im_gateway::types::TaskRunStatus::Failed);
        bad_exec.enabled = false;
    }

    let mut always_sched = patch_target.clone();
    always_sched.id = "sched-always-drain".to_string();
    always_sched.max_runs = Some(5);
    always_sched.consecutive_failures = 1;
    always_sched.manager = Some(ScheduleManagerTask {
        prompt: "EMPTY_OK".to_string(),
        parent_session_key: Some("feishu-edge:ou_owner_sched".to_string()),
        session_mode: crate::im_gateway::ManagerScheduleSessionMode::ManagerSession,
        delivery_mode: crate::im_gateway::ManagerScheduleDeliveryMode::Always,
        runner_id: Some("mock-edge".to_string()),
        ..Default::default()
    });
    service.schedule_store.add(always_sched.clone()).unwrap();
    let _ = service.queue_manager.push_queue(
        "feishu-edge:ou_owner_sched",
        "queued follow-up question".to_string(),
    );
    let mut always_run = super::schedule_exec::execute_manager_schedule_once(
        &service,
        &always_sched,
        "r-always".to_string(),
        crate::im_gateway::types::TriggerSource::Schedule,
        true,
        Some(now_ms() - 120_000),
    )
    .await;
    assert_eq!(
        always_run.status,
        crate::im_gateway::types::TaskRunStatus::Success
    );
    assert_eq!(always_run.misfired, Some(true));
    service.run_store.add(always_run.clone()).unwrap();
    super::schedule_exec::deliver_manager_schedule_result(&service, &always_sched, &mut always_run)
        .await;
    assert_eq!(always_run.delivery_status.as_deref(), Some("delivered"));
    assert!(!feishu_calls.lock().is_empty());

    let mut no_owner_provider = mgr_provider.clone();
    no_owner_provider.owner_open_id = None;
    let chat_target = ImTarget {
        id: "t-chat".to_string(),
        provider_id: no_owner_provider.id.clone(),
        display_name: "Chat".to_string(),
        receive_id_type: "chat_id".to_string(),
        receive_id: "oc_group_9".to_string(),
        default_msg_type: "text".to_string(),
        enabled: true,
        created_at: 0,
        updated_at: 0,
    };
    let resolved_group = super::schedule_exec::resolve_canonical_manager_session_key(
        &service,
        &no_owner_provider,
        &chat_target,
        &ScheduleManagerTask::default(),
    );
    assert_eq!(resolved_group, "im:feishu-edge:group:oc_group_9");

    let (addr, server_task) = spawn_test_server(Arc::clone(&service)).await;
    let future_ts = now_ms() + 600_000;
    let (status, warn_preview) = http_json(
        addr,
        "POST",
        "/_bifrost/api/im-gateway/manager/schedules/preview",
        Some(json!({
            "name": "Direct Warn",
            "providerId": "feishu-direct",
            "targetId": "oc_chat_direct",
            "trigger": { "type": "once", "run_at": future_ts },
            "prompt": "Check",
            "runnerId": "mock-edge"
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={warn_preview}");
    assert!(!warn_preview["warnings"].as_array().unwrap().is_empty());

    let (status, _) = http_json(
        addr,
        "POST",
        "/_bifrost/api/im-gateway/manager/schedules",
        Some(json!({
            "name": "Bad Runner",
            "providerId": "feishu-edge",
            "trigger": { "type": "once", "run_at": future_ts },
            "prompt": "Check",
            "runnerId": "nonexistent-runner"
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    for qs in [
        "task_type=all&enabled=false",
        "task_type=script",
        "task_type=agent",
        "task_type=bogus",
    ] {
        let (status, _) = http_json(
            addr,
            "GET",
            &format!("/_bifrost/api/im-gateway/manager/schedules?{qs}"),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    for (method, suffix) in [
        ("PATCH", ""),
        ("POST", "/pause"),
        ("POST", "/resume"),
        ("POST", "/run"),
        ("DELETE", ""),
    ] {
        let (status, _) = http_json(
            addr,
            method,
            &format!("/_bifrost/api/im-gateway/manager/schedules/sched-always-drain{suffix}"),
            (method == "PATCH" || method == "POST").then(|| json!({})),
            Some("mgr-worker:feishu-edge:wt_1"),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    let mut expired_once = always_sched.clone();
    expired_once.id = "sched-expired-once".to_string();
    expired_once.enabled = false;
    expired_once.trigger = ScheduleTrigger::Once {
        run_at: now_ms() - 10_000,
    };
    service.schedule_store.add(expired_once).unwrap();
    let (status, _) = http_json(
        addr,
        "POST",
        "/_bifrost/api/im-gateway/manager/schedules/sched-expired-once/resume",
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    for (method, path, expected) in [
        (
            "GET",
            "/_bifrost/api/im-gateway/manager/schedules/missing/runs",
            StatusCode::NOT_FOUND,
        ),
        (
            "POST",
            "/_bifrost/api/im-gateway/manager/schedules/missing/pause",
            StatusCode::NOT_FOUND,
        ),
        (
            "POST",
            "/_bifrost/api/im-gateway/manager/schedules/missing/resume",
            StatusCode::NOT_FOUND,
        ),
        (
            "POST",
            "/_bifrost/api/im-gateway/manager/schedules/missing/run",
            StatusCode::NOT_FOUND,
        ),
        (
            "DELETE",
            "/_bifrost/api/im-gateway/manager/schedules/missing",
            StatusCode::NOT_FOUND,
        ),
        (
            "GET",
            "/_bifrost/api/im-gateway/manager/schedules/sched-always-drain/pause",
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            "GET",
            "/_bifrost/api/im-gateway/manager/schedules/sched-always-drain/resume",
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            "GET",
            "/_bifrost/api/im-gateway/manager/schedules/sched-always-drain/run",
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            "POST",
            "/_bifrost/api/im-gateway/manager/schedules/sched-always-drain/runs",
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            "GET",
            "/_bifrost/api/im-gateway/manager/schedules/a/b/c",
            StatusCode::NOT_FOUND,
        ),
    ] {
        let (status, _) = http_json(addr, method, path, None, None).await;
        assert_eq!(status, expected, "path={path}");
    }

    server_task.abort();
    feishu_task.abort();
}

#[tokio::test]
async fn manager_schedule_preflight_zero_token_gate_context_injection_and_failure_circuit_breaker()
{
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let _data_dir_guard = crate::test_env::BifrostDataDirGuard::set(temp.path());
    let _exec_mode_guard = ScopedEnvVar::set("BIFROST_IM_GATEWAY_EXECUTION_MODE", "inline");
    let _loopback_guard = ScopedEnvVar::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");

    let (feishu_url, feishu_calls, feishu_task) = spawn_fake_feishu().await;
    let service = Arc::new(ImGatewayService::new_with_agent_proxy_port(
        temp.path(),
        Some(18896),
    ));
    let provider = make_feishu_provider("feishu-pf", &feishu_url, ImProviderAgentMode::Manager);
    service.provider_store.add(provider.clone()).unwrap();

    // Marker file incremented every time the LLM runner is actually spawned!
    let llm_calls_file = temp.path().join("llm_calls.log");
    let llm_calls_json_path = serde_json::to_string(&llm_calls_file.display().to_string()).unwrap();
    let mock_py = format!(
        r#"import json, pathlib, sys
text = sys.stdin.buffer.read().decode("utf-8", errors="replace")
with open({llm_calls_json_path}, "a", encoding="utf-8") as fh:
    fh.write("CALL\n")
if "[Preflight Check Output]" in text and "MR #42 updated" in text and "[Scheduled Task Instructions]" in text:
    reply = "Processed preflight payload: MR #42 updated."
else:
    reply = "Normal wakeup without preflight."
sys.stdout.buffer.write((json.dumps({{"type": "assistant_final", "content": reply}}) + "\n").encode("utf-8"))
"#
    );
    configure_mock_runner(&service, "mock-pf", &mock_py);

    let llm_call_count = || -> usize {
        std::fs::read_to_string(&llm_calls_file)
            .map(|s| s.lines().count())
            .unwrap_or(0)
    };
    let py = test_python_executable();
    let (addr, server_task) = spawn_test_server(Arc::clone(&service)).await;

    // Validation guardrails: conflicting checkCmd + checkScriptFile or timeout without script -> HTTP 400
    let (status, _) = http_json(
        addr,
        "POST",
        "/_bifrost/api/im-gateway/manager/schedules/preview",
        Some(json!({
            "name": "Bad Conflict",
            "providerId": "feishu-pf",
            "trigger": { "type": "interval", "every_ms": 120_000 },
            "prompt": "Handle updates",
            "checkCmd": "echo NO_ACTION",
            "checkScriptFile": "/tmp/gate.sh",
            "runnerId": "mock-pf"
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = http_json(
        addr,
        "POST",
        "/_bifrost/api/im-gateway/manager/schedules/preview",
        Some(json!({
            "name": "Timeout Without Script",
            "providerId": "feishu-pf",
            "trigger": { "type": "interval", "every_ms": 120_000 },
            "prompt": "Handle updates",
            "checkTimeoutSecs": 30,
            "runnerId": "mock-pf"
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // 1. Create schedule with checkCmd outputting NO_ACTION (even under deliveryMode=always!)
    let (status, created) = http_json(
        addr,
        "POST",
        "/_bifrost/api/im-gateway/manager/schedules",
        Some(json!({
            "name": "MR Preflight Gate",
            "providerId": "feishu-pf",
            "trigger": { "type": "interval", "every_ms": 120_000 },
            "prompt": "Dispatch CR workers from preflight output.",
            "sessionMode": "isolated_manager",
            "deliveryMode": "always",
            "checkCmd": format!("{py} -c \"print('NO_ACTION')\""),
            "checkTimeoutSecs": 30,
            "maxConsecutiveFailures": 2,
            "runnerId": "mock-pf"
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={created}");
    let sched_id = created["schedule"]["id"].as_str().unwrap().to_string();
    assert_eq!(
        created["schedule"]["manager"]["preflight"]["timeout_ms"],
        30_000
    );

    // Runtime context reflects preflight badge and --check-cmd CLI template.
    let runtime_ctx = super::render_manager_runtime_context(
        temp.path(),
        Some(18896),
        &service.manager_store,
        &provider,
        "feishu-pf:ou_owner_sched",
        None,
        None,
        None,
        None,
        None,
    )
    .expect("runtime context");
    assert!(runtime_ctx.contains(", preflight"));
    assert!(runtime_ctx.contains("--check-cmd"));

    // Run 1: NO_ACTION -> 0 LLM calls, 0 Feishu messages, status=success, delivery=preflight_no_change
    let (status, run_no_action) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}/run"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={run_no_action}");
    assert_eq!(run_no_action["run"]["status"], "success");
    assert_eq!(
        run_no_action["run"]["delivery_status"],
        "preflight_no_change"
    );
    assert_eq!(
        run_no_action["run"]["stdout_preview"],
        "NO_ACTION (preflight skipped LLM)"
    );
    assert!(run_no_action["run"]["runner_id"].is_null());
    assert_eq!(llm_call_count(), 0, "NO_ACTION must invoke LLM 0 times");
    assert!(
        feishu_calls.lock().is_empty(),
        "NO_ACTION preflight must send 0 IM messages"
    );

    // Run 2: Empty whitespace stdout -> also 0 LLM calls, 0 Feishu messages
    let (status, _) = http_json(
        addr,
        "PATCH",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}"),
        Some(json!({
            "checkCmd": format!("{py} -c \"print('   \\n  ')\"")
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, run_empty) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}/run"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(run_empty["run"]["status"], "success");
    assert_eq!(run_empty["run"]["delivery_status"], "preflight_no_change");
    assert_eq!(
        llm_call_count(),
        0,
        "empty preflight must invoke LLM 0 times"
    );
    assert!(feishu_calls.lock().is_empty());

    // Run 3: Actionable stdout via checkScriptFile -> wakes LLM once, injects [Preflight Check Output], sends 1 Feishu post
    let gate_script_path = if cfg!(windows) {
        let p = temp.path().join("emit_update.cmd");
        std::fs::write(
            &p,
            "@echo off\r\necho {\"has_updates\":true,\"events\":[\"MR #42 updated\"]}\r\n",
        )
        .unwrap();
        p
    } else {
        let p = temp.path().join("emit_update.sh");
        std::fs::write(
            &p,
            "printf '%s\\n' '{\"has_updates\":true,\"events\":[\"MR #42 updated\"]}'\n",
        )
        .unwrap();
        p
    };
    let (status, patched_file) = http_json(
        addr,
        "PATCH",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}"),
        Some(json!({
            "checkScriptFile": gate_script_path.display().to_string(),
            "checkTimeoutSecs": 20
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={patched_file}");
    assert!(patched_file["schedule"]["manager"]["preflight"]["script_text"].is_null());
    assert_eq!(
        patched_file["schedule"]["manager"]["preflight"]["timeout_ms"],
        20_000
    );

    let (status, run_updated) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}/run"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={run_updated}");
    assert_eq!(run_updated["run"]["status"], "success");
    assert_eq!(run_updated["run"]["delivery_status"], "delivered");
    assert_eq!(
        run_updated["run"]["agent_final_response"],
        "Processed preflight payload: MR #42 updated."
    );
    assert_eq!(
        llm_call_count(),
        1,
        "actionable preflight must wake LLM once"
    );
    let sent_posts: Vec<_> = feishu_calls
        .lock()
        .iter()
        .filter(|(p, b)| p.contains("/im/v1/messages") && b["msg_type"] == "post")
        .cloned()
        .collect();
    assert_eq!(sent_posts.len(), 1);

    // Run 4 & 5: Non-zero exit code -> 0 LLM calls, records stderr/exit_code, increments consecutive_failures -> circuit breaker auto-pauses!
    let (status, _) = http_json(
        addr,
        "PATCH",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}"),
        Some(json!({
            "checkCmd": format!("{py} -c \"import sys; sys.stderr.write('token expired\\n'); sys.exit(7)\"")
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    for _ in 0..2 {
        let (status, fail_run) = http_json(
            addr,
            "POST",
            &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}/run"),
            Some(json!({})),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "body={fail_run}");
        assert_eq!(fail_run["run"]["status"], "failed");
        assert_eq!(fail_run["run"]["exit_code"], 7);
        assert!(fail_run["run"]["error"]
            .as_str()
            .unwrap_or("")
            .contains("token expired"));
    }
    assert_eq!(
        llm_call_count(),
        1,
        "failed preflight must never invoke LLM"
    );
    let (_, after_cb) = http_json(
        addr,
        "GET",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(after_cb["schedule"]["enabled"], false);
    assert_eq!(after_cb["schedule"]["consecutive_failures"], 2);
    assert!(after_cb["schedule"]["auto_paused_reason"]
        .as_str()
        .unwrap_or("")
        .contains("auto-paused after 2 consecutive failures"));

    // Run 6: Timeout -> status=timeout, 0 extra LLM calls
    let (status, _) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}/resume"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = http_json(
        addr,
        "PATCH",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}"),
        Some(json!({
            "checkCmd": format!("{py} -c \"import time; time.sleep(5)\""),
            "checkTimeoutMs": 150
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, timeout_run) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}/run"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(timeout_run["run"]["status"], "timeout");
    assert!(timeout_run["run"]["error"]
        .as_str()
        .unwrap_or("")
        .contains("timed out"));
    assert_eq!(
        llm_call_count(),
        1,
        "timed out preflight must not invoke LLM"
    );

    // Run 7: Missing script_file preparation error -> status=failed, 0 extra LLM calls
    let (status, _) = http_json(
        addr,
        "PATCH",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}"),
        Some(json!({
            "checkScriptFile": temp.path().join("does_not_exist.sh").display().to_string()
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, missing_run) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}/run"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(missing_run["run"]["status"], "failed");
    assert!(missing_run["run"]["error"]
        .as_str()
        .unwrap_or("")
        .contains("preflight check error"));
    assert_eq!(llm_call_count(), 1);

    // Run 8: clearCheck clears preflight -> restores normal LLM invocation
    let (status, cleared) = http_json(
        addr,
        "PATCH",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}"),
        Some(json!({ "clearCheck": true })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={cleared}");
    assert!(cleared["schedule"]["manager"]["preflight"].is_null());

    let (status, normal_run) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{sched_id}/run"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(normal_run["run"]["status"], "success");
    assert_eq!(
        normal_run["run"]["agent_final_response"],
        "Normal wakeup without preflight."
    );
    assert_eq!(llm_call_count(), 2);

    server_task.abort();
    feishu_task.abort();
}

#[tokio::test]
async fn script_schedule_delivery_modes_auto_silent_and_always_backward_compat() {
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let _data_dir_guard = crate::test_env::BifrostDataDirGuard::set(temp.path());
    let _exec_mode_guard = ScopedEnvVar::set("BIFROST_IM_GATEWAY_EXECUTION_MODE", "inline");
    let _loopback_guard = ScopedEnvVar::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");

    let (feishu_url, feishu_calls, feishu_task) = spawn_fake_feishu().await;
    let service = Arc::new(ImGatewayService::new_with_agent_proxy_port(
        temp.path(),
        Some(18895),
    ));
    let provider = make_feishu_provider("feishu-script", &feishu_url, ImProviderAgentMode::Manager);
    service.provider_store.add(provider).unwrap();

    let (addr, server_task) = spawn_test_server(Arc::clone(&service)).await;
    let py = test_python_executable();

    // 1. Script with delivery_mode = auto and NO_ACTION stdout -> 0 IM messages!
    let (status, created) = http_json(
        addr,
        "POST",
        "/_bifrost/api/im-gateway/schedules",
        Some(json!({
            "name": "TeamPlan Balance Guard",
            "message_channel": {
                "provider_id": "feishu-script",
                "target_id": "owner",
                "target_mode": "owner"
            },
            "trigger": { "type": "interval", "every_ms": 60_000 },
            "task_type": "script",
            "script": {
                "script_text": format!("{py} -c \"print('NO_ACTION')\""),
                "delivery_mode": "auto"
            }
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={created}");
    let sched_id = created["id"].as_str().unwrap().to_string();

    let (status, run_silent) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/schedules/{sched_id}/run"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={run_silent}");
    assert_eq!(run_silent["status"], "success");
    assert_eq!(run_silent["delivery_status"], "silent_no_action");
    assert!(
        feishu_calls.lock().is_empty(),
        "auto + NO_ACTION script must send 0 messages"
    );

    // 2. PATCH script_text only (delivery_mode preserved!) to emit alert -> sends raw script output directly!
    let (status, patched) = http_json(
        addr,
        "PATCH",
        &format!("/_bifrost/api/im-gateway/schedules/{sched_id}"),
        Some(json!({
            "script": {
                "script_text": format!("{py} -c \"print('TeamPlan balance alert: 420 remaining')\"")
            }
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={patched}");
    assert_eq!(patched["script"]["delivery_mode"], "auto");

    let (status, run_alert) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/schedules/{sched_id}/run"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={run_alert}");
    assert_eq!(run_alert["status"], "success");
    assert_eq!(run_alert["delivery_status"], "delivered");
    let logs = service.message_log_store.list();
    assert_eq!(logs.len(), 1);
    assert_eq!(
        logs[0].content.as_deref(),
        Some("TeamPlan balance alert: 420 remaining")
    );

    // 3. PATCH delivery_mode = silent (script_text preserved!) -> 0 additional IM messages!
    let (status, patched_silent) = http_json(
        addr,
        "PATCH",
        &format!("/_bifrost/api/im-gateway/schedules/{sched_id}"),
        Some(json!({ "delivery_mode": "silent" })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={patched_silent}");
    assert_eq!(patched_silent["script"]["delivery_mode"], "silent");
    assert!(patched_silent["script"]["script_text"].is_string());

    let msg_count_before = service.message_log_store.list().len();
    let (status, run_policy_silent) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/schedules/{sched_id}/run"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(run_policy_silent["delivery_status"], "silent_policy");
    assert_eq!(service.message_log_store.list().len(), msg_count_before);

    // 4. PATCH delivery_mode = null (default always) + NO_ACTION -> backward compatible template sent!
    let (status, _) = http_json(
        addr,
        "PATCH",
        &format!("/_bifrost/api/im-gateway/schedules/{sched_id}"),
        Some(json!({
            "script": {
                "script_text": format!("{py} -c \"print('NO_ACTION')\""),
                "delivery_mode": null
            }
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, run_always) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/schedules/{sched_id}/run"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(run_always["delivery_status"], "delivered");
    let logs_after = service.message_log_store.list();
    assert_eq!(logs_after.len(), msg_count_before + 1);
    assert!(logs_after
        .first()
        .and_then(|l| l.content.as_deref())
        .unwrap_or("")
        .contains("executed"));

    // 5. Auto mode with failing script -> delivers failure alert
    let (status, _) = http_json(
        addr,
        "PATCH",
        &format!("/_bifrost/api/im-gateway/schedules/{sched_id}"),
        Some(json!({
            "script": {
                "script_text": format!("{py} -c \"import sys; sys.stderr.write('boom\\n'); sys.exit(2)\""),
                "delivery_mode": "auto"
            }
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, run_fail) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/schedules/{sched_id}/run"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(run_fail["status"], "failed");
    assert_eq!(run_fail["delivery_status"], "delivered");

    server_task.abort();
    feishu_task.abort();
}

#[tokio::test]
async fn preflight_patch_and_create_variants_and_non_feishu_script_delivery_cover_all_branches() {
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let _data_dir_guard = crate::test_env::BifrostDataDirGuard::set(temp.path());
    let _exec_mode_guard = ScopedEnvVar::set("BIFROST_IM_GATEWAY_EXECUTION_MODE", "inline");
    let _loopback_guard = ScopedEnvVar::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");

    let (feishu_url, _, feishu_task) = spawn_fake_feishu().await;
    let service = Arc::new(ImGatewayService::new_with_agent_proxy_port(
        temp.path(),
        Some(18894),
    ));
    let provider = make_feishu_provider("feishu-patch", &feishu_url, ImProviderAgentMode::Manager);
    service.provider_store.add(provider).unwrap();
    configure_mock_runner(
        &service,
        "mock-patch",
        r#"import json, sys
sys.stdin.buffer.read()
sys.stdout.buffer.write((json.dumps({"type": "assistant_final", "content": "ok"}) + "\n").encode("utf-8"))
"#,
    );

    let (addr, server_task) = spawn_test_server(Arc::clone(&service)).await;
    let py = test_python_executable();

    let (status, preview) = http_json(
        addr,
        "POST",
        "/_bifrost/api/im-gateway/manager/schedules/preview",
        Some(json!({
            "name": "Preflight Full Options",
            "providerId": "feishu-patch",
            "trigger": { "type": "interval", "every_ms": 120_000 },
            "prompt": "Act on output",
            "preflight": { "script_text": "echo old" },
            "checkScriptFile": "/tmp/gate.sh",
            "checkCwd": temp.path().display().to_string(),
            "checkTimeoutMs": 25_000,
            "checkMaxOutputBytes": 16_384,
            "runnerId": "mock-patch"
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={preview}");
    let pf = &preview["schedule"]["manager"]["preflight"];
    assert!(pf["script_text"].is_null());
    assert_eq!(pf["script_file"], "/tmp/gate.sh");
    assert_eq!(pf["timeout_ms"], 25_000);
    assert_eq!(pf["max_output_bytes"], 16_384);

    let mut sched: ImSchedule = serde_json::from_value(preview["schedule"].clone()).unwrap();
    apply_schedule_patch(
        &mut sched,
        &json!({
            "preflight": { "script_text": "echo hi", "timeout_ms": 10000 }
        }),
    );
    assert_eq!(
        sched
            .manager
            .as_ref()
            .unwrap()
            .preflight
            .as_ref()
            .unwrap()
            .script_text
            .as_deref(),
        Some("echo hi")
    );
    apply_schedule_patch(
        &mut sched,
        &json!({
            "checkCwd": "/tmp",
            "checkTimeoutMs": null,
            "checkMaxOutputBytes": 8192
        }),
    );
    {
        let pf = sched.manager.as_ref().unwrap().preflight.as_ref().unwrap();
        assert_eq!(pf.cwd.as_deref(), Some("/tmp"));
        assert!(pf.timeout_ms.is_none());
        assert_eq!(pf.max_output_bytes, Some(8192));
    }
    apply_schedule_patch(
        &mut sched,
        &json!({
            "checkCwd": "",
            "checkTimeoutSecs": null,
            "checkMaxOutputBytes": null
        }),
    );
    {
        let pf = sched.manager.as_ref().unwrap().preflight.as_ref().unwrap();
        assert!(pf.cwd.is_none());
        assert!(pf.max_output_bytes.is_none());
    }
    apply_schedule_patch(&mut sched, &json!({ "checkCmd": "" }));
    assert!(sched.manager.as_ref().unwrap().preflight.is_none());

    apply_schedule_patch(&mut sched, &json!({ "checkScriptFile": "/tmp/a.sh" }));
    assert!(sched.manager.as_ref().unwrap().preflight.is_some());
    apply_schedule_patch(&mut sched, &json!({ "checkScriptFile": "" }));
    assert!(sched.manager.as_ref().unwrap().preflight.is_none());

    apply_schedule_patch(
        &mut sched,
        &json!({ "preflight": { "script_text": "echo x" } }),
    );
    apply_schedule_patch(&mut sched, &json!({ "preflight": null }));
    assert!(sched.manager.as_ref().unwrap().preflight.is_none());

    let mut stdout_fail = sched.clone();
    stdout_fail.manager.as_mut().unwrap().preflight =
        Some(crate::im_gateway::SchedulePreflightCheck {
            script_text: Some(format!(
                "{py} -c \"import sys; print('stdout fail reason'); sys.exit(4)\""
            )),
            ..Default::default()
        });
    let r1 = super::schedule_exec::execute_manager_schedule_once(
        &service,
        &stdout_fail,
        "r-stdout-fail".to_string(),
        crate::im_gateway::types::TriggerSource::ManualRun,
        false,
        None,
    )
    .await;
    assert_eq!(r1.status, crate::im_gateway::types::TaskRunStatus::Failed);
    assert!(r1
        .error
        .as_deref()
        .unwrap_or("")
        .contains("stdout fail reason"));

    let mut quiet_fail = sched.clone();
    quiet_fail.manager.as_mut().unwrap().preflight =
        Some(crate::im_gateway::SchedulePreflightCheck {
            script_text: Some(format!("{py} -c \"import sys; sys.exit(5)\"")),
            ..Default::default()
        });
    let r2 = super::schedule_exec::execute_manager_schedule_once(
        &service,
        &quiet_fail,
        "r-quiet-fail".to_string(),
        crate::im_gateway::types::TriggerSource::ManualRun,
        false,
        None,
    )
    .await;
    assert_eq!(r2.status, crate::im_gateway::types::TaskRunStatus::Failed);
    assert_eq!(
        r2.error.as_deref(),
        Some("preflight check failed with exit code 5")
    );

    let mut script_sched: ImSchedule = serde_json::from_value(json!({
        "id": "script-patch-1",
        "name": "Script Patch",
        "message_channel": {
            "provider_id": "feishu-patch",
            "target_id": "owner",
            "target_mode": "owner"
        },
        "trigger": { "type": "interval", "every_ms": 60_000 },
        "task_type": "script",
        "script": { "script_text": "echo hi", "delivery_mode": "auto" }
    }))
    .unwrap();
    apply_schedule_patch(
        &mut script_sched,
        &json!({
            "script": {
                "script_file": "/tmp/run.sh",
                "cwd": "/tmp",
                "env": { "FOO": "bar" }
            }
        }),
    );
    assert_eq!(
        script_sched.script.script_file.as_deref(),
        Some("/tmp/run.sh")
    );
    assert_eq!(script_sched.script.cwd.as_deref(), Some("/tmp"));
    assert_eq!(
        script_sched.script.env.get("FOO").map(String::as_str),
        Some("bar")
    );
    apply_schedule_patch(&mut script_sched, &json!({ "delivery_mode": null }));
    assert!(script_sched.script.delivery_mode.is_none());
    apply_schedule_patch(&mut script_sched, &json!({ "script": "not-an-object" }));

    let webhook_provider = ImProviderConfig {
        id: "webhook-1".to_string(),
        provider_type: ImProviderType::Webhook,
        display_name: "Webhook".to_string(),
        enabled: true,
        base_url: Some(format!("{feishu_url}/webhook")),
        app_id: None,
        secret_ref: None,
        owner_open_id: Some("owner-1".to_string()),
        owner_auth_enabled: true,
        non_owner_dm_policy: Default::default(),
        event_connection_enabled: false,
        event_types: Vec::new(),
        agent_config: None,
        group_thread_auto_follow: None,
        created_at: 1,
        updated_at: 1,
    };
    service.provider_store.add(webhook_provider).unwrap();
    let mut wh_sched = script_sched.clone();
    wh_sched.id = "wh-script".to_string();
    wh_sched.message_channel.as_mut().unwrap().provider_id = "webhook-1".to_string();
    wh_sched.script.delivery_mode = Some(crate::im_gateway::ManagerScheduleDeliveryMode::Auto);
    let mut wh_run = crate::im_gateway::types::ImTaskRun {
        run_id: "r-wh".to_string(),
        trigger_source: crate::im_gateway::types::TriggerSource::ManualRun,
        route_id: None,
        schedule_id: Some(wh_sched.id.clone()),
        provider_id: Some("webhook-1".to_string()),
        target_id: Some("owner".to_string()),
        status: crate::im_gateway::types::TaskRunStatus::Success,
        started_at: 1,
        ended_at: Some(2),
        duration_ms: Some(1),
        exit_code: Some(0),
        input_preview: None,
        stdout_preview: Some("webhook alert text".to_string()),
        stderr_preview: None,
        stdout_digest: None,
        stderr_digest: None,
        error: None,
        task_type: Some(ScheduleTaskType::Script),
        runner_id: None,
        agent_final_response: None,
        agent_tool_calls: Vec::new(),
        agent_plan_steps: None,
        delivery_status: None,
        misfired: None,
        scheduled_for_at: None,
    };
    service.run_store.add(wh_run.clone()).unwrap();
    super::super::schedules::send_schedule_run_notification(&service, &wh_sched, &mut wh_run).await;
    assert!(wh_run.delivery_status.is_some());

    wh_sched.message_channel = None;
    super::super::schedules::send_schedule_run_notification(&service, &wh_sched, &mut wh_run).await;

    server_task.abort();
    feishu_task.abort();
}

#[tokio::test]
async fn delivery_mode_on_failure_only_is_silent_on_success_and_alerts_on_failure_for_script_and_manager(
) {
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let _data_dir_guard = crate::test_env::BifrostDataDirGuard::set(temp.path());
    let _exec_mode_guard = ScopedEnvVar::set("BIFROST_IM_GATEWAY_EXECUTION_MODE", "inline");
    let _loopback_guard = ScopedEnvVar::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");

    let (feishu_url, feishu_calls, feishu_task) = spawn_fake_feishu().await;
    let service = Arc::new(ImGatewayService::new_with_agent_proxy_port(
        temp.path(),
        Some(18893),
    ));
    let provider = make_feishu_provider("feishu-ofo", &feishu_url, ImProviderAgentMode::Manager);
    service.provider_store.add(provider).unwrap();

    configure_mock_runner(
        &service,
        "mock-ofo",
        r#"import json, sys
text = sys.stdin.buffer.read().decode("utf-8", errors="replace")
if "FAIL_MGR" in text:
    sys.exit(3)
assert "on_failure_only" in text
sys.stdout.buffer.write((json.dumps({"type": "assistant_final", "content": "All healthy with verbose details"}) + "\n").encode("utf-8"))
"#,
    );

    let (addr, server_task) = spawn_test_server(Arc::clone(&service)).await;
    let py = test_python_executable();

    // 1. Script schedule with delivery_mode = on_failure_only
    let (status, script_created) = http_json(
        addr,
        "POST",
        "/_bifrost/api/im-gateway/schedules",
        Some(json!({
            "name": "Nightly Backup Script",
            "message_channel": {
                "provider_id": "feishu-ofo",
                "target_id": "owner",
                "target_mode": "owner"
            },
            "trigger": { "type": "interval", "every_ms": 60_000 },
            "task_type": "script",
            "script": {
                "script_text": format!("{py} -c \"print('Backup completed: 120 files archived')\""),
                "delivery_mode": "on_failure_only"
            }
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={script_created}");
    let script_id = script_created["id"].as_str().unwrap().to_string();

    // Script success with non-empty stdout -> silent (0 IM messages!)
    let (status, script_ok_run) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/schedules/{script_id}/run"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(script_ok_run["status"], "success");
    assert_eq!(script_ok_run["delivery_status"], "silent_on_success");
    assert!(
        feishu_calls.lock().is_empty(),
        "script on_failure_only must stay silent on success even with stdout"
    );

    // Script failure -> delivers failure alert!
    let (status, _) = http_json(
        addr,
        "PATCH",
        &format!("/_bifrost/api/im-gateway/schedules/{script_id}"),
        Some(json!({
            "script": {
                "script_text": format!("{py} -c \"import sys; sys.stderr.write('disk full\\n'); sys.exit(1)\"")
            }
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, script_fail_run) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/schedules/{script_id}/run"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(script_fail_run["status"], "failed");
    assert_eq!(script_fail_run["delivery_status"], "delivered");
    let logs_after_script_fail = service.message_log_store.list();
    assert_eq!(logs_after_script_fail.len(), 1);
    assert!(logs_after_script_fail[0]
        .content
        .as_deref()
        .unwrap_or("")
        .contains("disk full"));

    // 2. Manager schedule with deliveryMode = on_failure_only
    let (status, mgr_created) = http_json(
        addr,
        "POST",
        "/_bifrost/api/im-gateway/manager/schedules",
        Some(json!({
            "name": "Silent-On-Success Manager Check",
            "providerId": "feishu-ofo",
            "trigger": { "type": "interval", "every_ms": 120_000 },
            "prompt": "Run background audit",
            "sessionMode": "isolated_manager",
            "deliveryMode": "on_failure_only",
            "runnerId": "mock-ofo"
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={mgr_created}");
    let mgr_id = mgr_created["schedule"]["id"].as_str().unwrap().to_string();

    // Manager success with verbose reply -> silent (0 extra IM messages!)
    let msg_count_before_mgr_ok = service.message_log_store.list().len();
    let (status, mgr_ok_run) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{mgr_id}/run"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={mgr_ok_run}");
    assert_eq!(mgr_ok_run["run"]["status"], "success");
    assert_eq!(mgr_ok_run["run"]["delivery_status"], "silent_on_success");
    assert_eq!(
        service.message_log_store.list().len(),
        msg_count_before_mgr_ok,
        "manager on_failure_only must stay silent on success"
    );

    // Manager failure -> delivers failure alert!
    let (status, _) = http_json(
        addr,
        "PATCH",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{mgr_id}"),
        Some(json!({ "prompt": "FAIL_MGR" })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, mgr_fail_run) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{mgr_id}/run"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(mgr_fail_run["run"]["status"], "failed");
    assert_eq!(mgr_fail_run["run"]["delivery_status"], "delivered");
    assert_eq!(
        service.message_log_store.list().len(),
        msg_count_before_mgr_ok + 1
    );

    // Manager preflight failure under on_failure_only -> delivers failure alert!
    let (status, _) = http_json(
        addr,
        "PATCH",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{mgr_id}"),
        Some(json!({
            "checkCmd": format!("{py} -c \"import sys; sys.stderr.write('preflight broke\\n'); sys.exit(2)\"")
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, pf_fail_run) = http_json(
        addr,
        "POST",
        &format!("/_bifrost/api/im-gateway/manager/schedules/{mgr_id}/run"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(pf_fail_run["run"]["status"], "failed");
    assert_eq!(pf_fail_run["run"]["delivery_status"], "delivered");
    assert_eq!(
        service.message_log_store.list().len(),
        msg_count_before_mgr_ok + 2
    );

    server_task.abort();
    feishu_task.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn managed_codex_internal_and_queued_turns_restore_identity_and_gate() {
    use super::callbacks::{
        dispatch_manager_callback_turn, CallbackBucketKey, CallbackRoute, WorkerCallbackNotice,
    };
    use std::os::unix::fs::PermissionsExt;
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().unwrap();
    let _data = crate::test_env::BifrostDataDirGuard::set(temp.path());
    let _inline = ScopedEnvVar::set("BIFROST_IM_GATEWAY_EXECUTION_MODE", "inline");
    let _local = ScopedEnvVar::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
    let (url, calls, server) = spawn_fake_feishu().await;
    let service = Arc::new(ImGatewayService::new(temp.path()));
    let id = "codex-identity";
    let key = "codex-identity:ou_owner_sched";
    let mut provider = make_feishu_provider(id, &url, ImProviderAgentMode::Manager);
    let config = provider.agent_config.as_mut().unwrap();
    config.work_dir = Some(temp.path().display().to_string());
    config.base_instructions = Some("BASE_CUSTOM".into());
    config.developer_instructions = Some("DEVELOPER_CUSTOM".into());
    config.user_instructions = Some("USER_CUSTOM".into());
    service.provider_store.add(provider.clone()).unwrap();
    let mut agent_cfg = service.agent_config_store.load();
    agent_cfg.runner = Some(bifrost_agent::AgentRunnerMode::Custom(
        "identity-test".into(),
    ));
    service.agent_config_store.save(&agent_cfg).unwrap();
    let script = temp.path().join("codex");
    std::fs::write(&script,r#"#!/usr/bin/env python3
import sys, json, pathlib
def send(**d):print(json.dumps(d),flush=True)
for line in sys.stdin:
    f=json.loads(line)
    m,i,p=f['method'],f.get('id'),f.get('params')
    if m=='initialize':send(id=i,result={'userAgent':'test'})
    elif m=='config/read':send(id=i,result={'config':{'developer_instructions':'NATIVE'}})
    elif m in ['thread/start','thread/resume']:
        setup=p
        send(id=i,result={'thread':{'id':'test-thread'}})
    elif m=='turn/start':
        with pathlib.Path(__file__).with_suffix('.jsonl').open('a') as out:
            out.write(json.dumps([setup,p["input"][0]["text"]])+'\n')
        send(id=i,result={'turn':{'id':'t'}})
        send(method='item/completed',params={'threadId':'test-thread','turnId':'t','item':{'type':'agentMessage','text':'ok'}})
        send(method='turn/completed',params={'threadId':'test-thread','turn':{'id':'t','status':'completed'}})
    elif m=='account/rateLimits/read':send(id=i,error={'code':-32601,'message':'unsupported'})
"#).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut cfg = service.external_cli_config_store.load();
    cfg.default_runner_id = "identity-test".into();
    cfg.runners.insert(
        "identity-test".into(),
        ExternalCliAgentSettings {
            enabled: true,
            adapter: "codex".into(),
            adapter_config: ExternalCliAdapterConfig {
                executable: Some(script.display().to_string()),
                danger_full_access: Some(true),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    service.external_cli_config_store.save(cfg).unwrap();
    let runner = configured_runner_id_for_im_session(
        &service.group_context_store,
        key,
        &effective_agent_config_for_provider(&service.agent_config_store.load(), &provider),
    );
    let resolved = crate::im_gateway::external_cli::effective_config_for_provider_and_runner(
        &service.external_cli_config_store.load(),
        Some(id),
        runner.as_deref(),
    );
    assert_eq!(
        resolved.settings.adapter_config.executable.as_deref(),
        script.to_str()
    );
    // A real Owner speaking in the destination must not implicitly approve a
    // background task or grant it access to the Owner conversation's permissions.
    let internal = ImEvent {
        event_id: "internal".into(),
        provider_id: id.into(),
        provider_type: provider.provider_type,
        event_type: "manager.callback".into(),
        source: crate::im_gateway::ImEventSource {
            chat_id: Some("oc_owner".into()),
            ..Default::default()
        },
        message: None,
        received_at: now_ms(),
        raw_digest: None,
    };
    let mut request = crate::im_gateway::external_cli::run_request_from_settings(
        "notice",
        Some(id.into()),
        Some(key.into()),
        &resolved.settings,
    );
    let guard = super::codex_turn::enforce(&service, &provider, &internal, &mut request).unwrap();
    assert!(guard.app_server_approval_handler.is_some());
    let thread = crate::im_gateway::owner_auth::build_thread_scope_key(id, &internal, key);
    let outcome = service
        .owner_approval_coordinator
        .promote_session_by_owner_message(id, key, &thread, "ou_owner_sched")
        .await;
    assert_eq!(outcome.promoted_turns, 0);
    drop(guard);

    let queue = |sender: &str, chat: &str| {
        let group = chat == "oc_later";
        let text = format!("question {chat}");
        let mut event = internal.clone();
        event.event_id = format!("event-{chat}");
        event.event_type = "message.receive".into();
        event.source.user_id = Some(sender.into());
        event.source.message_id = Some(format!("om_{chat}"));
        event.source.chat_id = Some(chat.into());
        event.source.chat_type = Some(if group { "group" } else { "p2p" }.into());
        event.message = Some(crate::im_gateway::types::ImEventMessage {
            text: text.clone(),
            ..Default::default()
        });
        let turn = group.then(|| {
            let store = &service.group_context_store;
            store.record_event(&event, "websocket").unwrap();
            store
                .prepare_turn(
                    &event,
                    crate::im_gateway::group_context::GroupTriggerKind::Queue,
                    &text,
                )
                .unwrap()
                .turn_id
        });
        let context = crate::im_gateway::queue_manager::QueueItemContext::from_event(&event, turn);
        service
            .queue_manager
            .push_queue_with_images_and_context(key, text, vec![], Some(context))
            .unwrap();
    };
    queue("ou_guest", "oc_guest");
    queue("ou_owner_sched", "oc_owner");
    service
        .queue_manager
        .push_queue(key, "unbound".into())
        .unwrap();
    let schedule = ImSchedule {
        id: "patch-1".to_string(),
        name: "Patch Test".to_string(),
        enabled: true,
        idempotency_key: None,
        message_channel: Some(ImMessageChannelBinding {
            provider_id: "codex-identity".to_string(),
            target_id: "owner".to_string(),
            target_mode: MessageTargetMode::Owner,
        }),
        trigger: ScheduleTrigger::Interval { every_ms: 120_000 },
        task_type: ScheduleTaskType::Manager,
        script: Default::default(),
        agent: None,
        manager: Some(ScheduleManagerTask {
            prompt: "scheduled check".into(),
            parent_session_key: Some(key.into()),
            runner_id: Some("identity-test".into()),
            session_mode: crate::im_gateway::ManagerScheduleSessionMode::ManagerSession,
            ..Default::default()
        }),
        timeout_ms: 30_000,
        max_output_bytes: 4096,
        concurrency_policy: Default::default(),
        misfire_policy: None,
        misfire_grace_ms: None,
        max_runs: None,
        expires_at: None,
        max_consecutive_failures: None,
        retry: Default::default(),
        next_run_at: None,
        last_run_at: None,
        last_run_id: None,
        last_run_status: None,
        run_count: 0,
        consecutive_failures: 0,
        auto_paused_reason: None,
        created_at: 1,
        updated_at: 1,
    };

    let run = super::schedule_exec::execute_manager_schedule_once(
        &service,
        &schedule,
        "run".into(),
        crate::im_gateway::types::TriggerSource::Schedule,
        false,
        None,
    )
    .await;
    assert_eq!(
        run.status,
        crate::im_gateway::types::TaskRunStatus::Success,
        "{:?}",
        run.error
    );
    let route = CallbackRoute {
        im_receive_id_type: Some("chat_id".into()),
        im_receive_id: Some("oc_callback".into()),
        ..Default::default()
    };
    let bucket = CallbackBucketKey {
        provider_id: id.into(),
        parent_session_key: key.into(),
        route: route.clone(),
    };
    let notice = WorkerCallbackNotice {
        result_id: None,
        task_id: "task".into(),
        name: "worker".into(),
        status: crate::im_gateway::manager_store::ManagerTaskStatus::Completed,
        runner_id: "identity-test".into(),
        work_dir: "workspace".into(),
        worktree_branch: None,
        device_name: None,
        summary: Some("UNTRUSTED_SUMMARY".into()),
        error: None,
        pending_question: None,
        progress_card_message_id: None,
    };
    queue("ou_guest", "oc_later");
    dispatch_manager_callback_turn(&service, &bucket, &route, &[notice], Duration::from_secs(3))
        .await;
    assert_eq!(
        service
            .group_context_store
            .existing_turn(id, "om_oc_later")
            .unwrap()
            .unwrap()
            .status,
        "completed"
    );
    let raw = std::fs::read_to_string(script.with_extension("jsonl")).unwrap();
    let rows: Vec<(Value, String)> = raw
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 5, "{raw}");
    for i in [0, 1, 3, 4] {
        assert_eq!(rows[i].0["approvalPolicy"], "untrusted");
        assert_eq!(rows[i].0["sandbox"], "read-only");
    }
    for (i, source) in [(0, "scheduler"), (3, "worker_callback")] {
        let (setup, msg) = &rows[i];
        let policy = setup["developerInstructions"].as_str().unwrap();
        assert!(
            policy.starts_with("NATIVE")
                && policy.contains("BASE_CUSTOM")
                && policy.contains("DEVELOPER_CUSTOM")
                && !policy.contains("UNTRUSTED_SUMMARY")
        );
        assert!(
            msg.contains(&format!("source={source}"))
                && msg.contains("caller=none")
                && msg.contains("[/Context]\n")
        );
        assert!(!msg.contains("DEVELOPER_CUSTOM") && !msg.contains("caller=owner"));
    }
    assert!(rows[0].1.contains("USER_CUSTOM") && !rows[3].1.contains("USER_CUSTOM"));
    assert!(!rows[0].1.contains("Operating Guidelines") && rows[0].1.contains("scheduled check"));
    let update: Value =
        serde_json::from_str(rows[3].1.split_once("[Message]\n").unwrap().1).unwrap();
    assert_eq!(update["preview"], "UNTRUSTED_SUMMARY");
    assert_eq!(update["truncated"], false);
    assert!(update.get("work_dir").is_none());
    for i in [1, 4] {
        assert!(rows[i].0.get("threadId").is_none());
        assert!(rows[i].1.contains("Caller Role: non_owner") && !rows[i].1.contains("oc_callback"));
    }
    assert_eq!(rows[2].0["sandbox"], "danger-full-access");
    assert!(
        rows[2].1.contains("caller=owner")
            && rows[2].1.contains("oc_owner")
            && !rows[2].1.contains("CLI:")
    );
    let calls = calls.lock();
    // With message IDs, Feishu routes replies by the original message endpoint.
    let replies = calls
        .iter()
        .filter_map(|(path, _)| path.strip_prefix("/open-apis/im/v1/messages/"))
        .collect::<Vec<_>>();
    assert_eq!(
        replies,
        [
            "om_oc_guest/reply",
            "om_oc_owner/reply",
            "om_oc_later/reply"
        ]
    );
    let sends = calls
        .iter()
        .filter(|(path, _)| path == "/open-apis/im/v1/messages")
        .map(|(_, body)| &body["receive_id"])
        .collect::<Vec<_>>();
    assert_eq!(sends, [&json!("oc_callback")]);
    assert!(!calls
        .iter()
        .any(|(path, _)| path.contains("push_follow_up")));
    server.abort();
}

#[tokio::test]
async fn schedule_reply_agent_digest_posts_body_once_without_execution_metadata() {
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().unwrap();
    let _data_dir = crate::test_env::BifrostDataDirGuard::set(temp.path());
    let _loopback = ScopedEnvVar::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
    let (url, calls, server) = spawn_fake_feishu().await;
    let service = ImGatewayService::new(temp.path());
    service
        .provider_store
        .add(make_feishu_provider(
            "digest",
            &url,
            ImProviderAgentMode::Direct,
        ))
        .unwrap();

    let mut schedule = ImSchedule {
        id: "private-run-id".into(),
        name: "Morning".into(),
        enabled: true,
        idempotency_key: None,
        message_channel: Some(ImMessageChannelBinding {
            provider_id: "digest".into(),
            target_id: "ou_owner_sched".into(),
            target_mode: MessageTargetMode::SourceUser,
        }),
        trigger: ScheduleTrigger::Interval { every_ms: 60_000 },
        task_type: ScheduleTaskType::Agent,
        script: Default::default(),
        agent: Some(Default::default()),
        manager: None,
        timeout_ms: 10_000,
        max_output_bytes: 4096,
        concurrency_policy: Default::default(),
        misfire_policy: None,
        misfire_grace_ms: None,
        max_runs: None,
        expires_at: None,
        max_consecutive_failures: None,
        retry: Default::default(),
        next_run_at: None,
        last_run_at: None,
        last_run_id: None,
        last_run_status: None,
        run_count: 0,
        consecutive_failures: 0,
        auto_paused_reason: None,
        created_at: 0,
        updated_at: 0,
    };
    let mut run = super::super::schedules::failed_schedule_run(
        uuid_short(),
        crate::im_gateway::types::TriggerSource::Schedule,
        &schedule.id,
        Some("digest".into()),
        None,
        String::new(),
    );
    run.status = crate::im_gateway::types::TaskRunStatus::Success;
    run.error = None;
    run.task_type = Some(ScheduleTaskType::Agent);
    run.agent_final_response =
        Some("## Morning digest\n\n**Headlines**\n[来源](https://example.org/news)".into());
    service.run_store.add(run.clone()).unwrap();
    super::super::schedules::send_schedule_run_notification(&service, &schedule, &mut run).await;
    assert_eq!(run.delivery_status.as_deref(), Some("delivered"));

    let _wx_loopback = ScopedEnvVar::set("BIFROST_E2E_ALLOW_WEIXIN_LOOPBACK_BASE_URL", "1");
    let mut wx = make_feishu_provider(
        "wx-digest",
        url.trim_end_matches("/open-apis"),
        ImProviderAgentMode::Direct,
    );
    wx.provider_type = ImProviderType::Weixin;
    wx.app_id = Some("bot@im.bot".into());
    service.provider_store.add(wx.clone()).unwrap();
    service
        .connection_manager
        .weixin_provider()
        .store_context_for_test(&wx, "ou_owner_sched", "test-context")
        .unwrap();
    schedule.message_channel.as_mut().unwrap().provider_id = wx.id.clone();
    run.run_id = uuid_short();
    run.provider_id = Some(wx.id);
    run.delivery_status = None;
    service.run_store.add(run.clone()).unwrap();
    super::super::schedules::send_schedule_run_notification(&service, &schedule, &mut run).await;
    server.abort();
    assert_eq!(run.delivery_status.as_deref(), Some("delivered"));
    let requests = calls.lock();
    let mut sent = requests
        .iter()
        .filter(|(path, _)| path.contains("/im/v1/messages"));
    let (_, msg) = sent.next().unwrap();
    assert!(sent.next().is_none());
    assert_eq!(msg["msg_type"], "post");
    let content = msg["content"].as_str().unwrap();
    assert!(content.contains("Headlines"));
    assert!(!content.contains("private-run-id"));
    assert!(!content.contains("Duration"));
    assert!(!content.contains("```text"));
    let mut wx_messages = requests
        .iter()
        .filter(|(path, _)| path == "/ilink/bot/sendmessage");
    let (_, wx_msg) = wx_messages
        .next()
        .expect("expected one Weixin sendmessage request");
    assert!(wx_messages.next().is_none());
    assert_eq!(
        wx_msg["msg"]["item_list"][0]["text_item"]["text"],
        "## Morning digest\n\n**Headlines**\n\n[来源](https://example.org/news)"
    );
}
