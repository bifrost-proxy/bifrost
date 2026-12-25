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

                        let payload = if path.contains("tenant_access_token") {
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
        event_connection_enabled: false,
        event_types: Vec::new(),
        agent_config: Some(ImProviderAgentConfig {
            mode: Some(mode),
            ..Default::default()
        }),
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
