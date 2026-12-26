use std::sync::{Arc, Mutex};
use std::time::Duration;

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use tokio::net::TcpListener;

use crate::im_gateway::external_cli::{
    ExternalCliAdapterConfig, ExternalCliRunRequest, ExternalCliRunStatus, ExternalCliRuntime,
    ExternalCliTransport,
};
use crate::im_gateway::feishu::card_action::normalize_feishu_card_action_detailed;
use crate::im_gateway::owner_auth::{
    ActionClassification, ActionClassificationInput, ActiveTurnApprovalContext,
    OwnerApprovalCardDeliverer, OwnerApprovalCoordinator, OwnerApprovalDecision,
    OwnerApprovalPrompt, OwnerGrant, OwnerGrantScope, RiskTier, OWNER_APPROVAL_TOKEN_ENV,
    OWNER_APPROVAL_URL_ENV,
};
use crate::im_gateway::types::{
    ImEvent, ImEventMessage, ImEventSource, ImProviderConfig, ImProviderType,
};

use super::owner_approval::{
    build_owner_approval_card, build_settled_owner_approval_card, format_owner_approval_summary,
    handle_owner_approval_callback_command, parse_owner_approval_command,
    prepare_non_owner_turn_enforcement, FeishuOwnerApprovalDeliverer, OwnerApprovalCallbackCommand,
};
use super::*;

struct ScopedEnv {
    key: &'static str,
    prev: Option<std::ffi::OsString>,
}

impl ScopedEnv {
    fn set(key: &'static str, val: &str) -> Self {
        let prev = std::env::var_os(key);
        std::env::set_var(key, val);
        Self { key, prev }
    }
}

impl Drop for ScopedEnv {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => std::env::set_var(self.key, v),
            None => std::env::remove_var(self.key),
        }
    }
}

#[derive(Clone, Default)]
struct MockFeishuServerState {
    chat_mode: String,
    owner_in_chat: bool,
    ephemeral_should_fail: bool,
    requests: Arc<Mutex<Vec<(String, String, Value)>>>,
}

async fn start_mock_feishu_server(state: Arc<Mutex<MockFeishuServerState>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let state = Arc::clone(&state);
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let _ = http1::Builder::new()
                    .serve_connection(
                        io,
                        service_fn(move |req: Request<hyper::body::Incoming>| {
                            let state = Arc::clone(&state);
                            async move {
                                let method = req.method().to_string();
                                let path = req.uri().path().to_string();
                                let query = req.uri().query().unwrap_or("").to_string();
                                let full_path = if query.is_empty() {
                                    path.clone()
                                } else {
                                    format!("{path}?{query}")
                                };
                                let bytes = req
                                    .collect()
                                    .await
                                    .map(|b| b.to_bytes())
                                    .unwrap_or_default();
                                let body: Value =
                                    serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                                let (chat_mode, owner_in_chat, ephemeral_fail) = {
                                    let guard = state.lock().unwrap();
                                    guard.requests.lock().unwrap().push((
                                        method.clone(),
                                        full_path.clone(),
                                        body.clone(),
                                    ));
                                    (
                                        guard.chat_mode.clone(),
                                        guard.owner_in_chat,
                                        guard.ephemeral_should_fail,
                                    )
                                };

                                let resp_json = if path.ends_with("/auth/v3/tenant_access_token/internal") {
                                    json!({
                                        "code": 0,
                                        "tenant_access_token": "t-mock-token",
                                        "expire": 7200
                                    })
                                } else if path.contains("/im/v1/chats/") && path.ends_with("/members") {
                                    let items = if owner_in_chat {
                                        vec![json!({ "member_id": "ou_owner" }), json!({ "member_id": "ou_guest" })]
                                    } else {
                                        vec![json!({ "member_id": "ou_guest" })]
                                    };
                                    json!({
                                        "code": 0,
                                        "data": { "items": items, "has_more": false }
                                    })
                                } else if path.contains("/im/v1/chats/") {
                                    json!({
                                        "code": 0,
                                        "data": {
                                            "chat_id": "oc_group_1",
                                            "name": "Engineering Group",
                                            "chat_mode": chat_mode,
                                            "group_message_type": "chat",
                                            "external": false
                                        }
                                    })
                                } else if path.ends_with("/ephemeral/v1/send") {
                                    if ephemeral_fail {
                                        json!({ "code": 230002, "msg": "user not in chat" })
                                    } else {
                                        json!({ "code": 0, "data": { "message_id": "om_eph_approval_1" } })
                                    }
                                } else if path.ends_with("/ephemeral/v1/delete") {
                                    json!({ "code": 0, "data": {} })
                                } else if path.contains("/im/v1/messages") {
                                    json!({ "code": 0, "data": { "message_id": "om_dm_approval_1" } })
                                } else {
                                    json!({ "code": 0, "data": {} })
                                };

                                Ok::<_, hyper::Error>(
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .header("Content-Type", "application/json")
                                        .body(Full::new(Bytes::from(resp_json.to_string())))
                                        .unwrap(),
                                )
                            }
                        }),
                    )
                    .await;
            });
        }
    });
    format!("http://127.0.0.1:{}", addr.port())
}

async fn start_im_gateway_test_server(service: SharedImGatewayService) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let service = Arc::clone(&service);
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let _ = http1::Builder::new()
                    .serve_connection(
                        io,
                        service_fn(move |req: Request<hyper::body::Incoming>| {
                            let service = Arc::clone(&service);
                            async move {
                                let raw_path = req.uri().path().to_string();
                                let path = raw_path
                                    .strip_prefix("/_bifrost")
                                    .unwrap_or(&raw_path)
                                    .to_string();
                                Ok::<_, hyper::Error>(
                                    handle_im_gateway(req, Some(service), &path).await,
                                )
                            }
                        }),
                    )
                    .await;
            });
        }
    });
    format!("http://127.0.0.1:{}", addr.port())
}

fn mock_feishu_provider(
    base_url: &str,
    owner_open_id: Option<&str>,
    enabled: bool,
) -> ImProviderConfig {
    ImProviderConfig {
        id: "feishu-main".to_string(),
        provider_type: ImProviderType::Feishu,
        display_name: "Feishu Test".to_string(),
        enabled: true,
        base_url: Some(base_url.to_string()),
        app_id: Some("cli_test_app".to_string()),
        secret_ref: Some("test_app_secret".to_string()),
        owner_open_id: owner_open_id.map(str::to_string),
        owner_auth_enabled: enabled,
        event_connection_enabled: true,
        event_types: vec!["message.receive".to_string()],
        agent_config: None,
        created_at: 0,
        updated_at: 0,
    }
}

fn sample_group_event(sender: &str, thread_id: Option<&str>) -> ImEvent {
    ImEvent {
        event_id: "evt_group_1".to_string(),
        provider_id: "feishu-main".to_string(),
        provider_type: ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: ImEventSource {
            chat_id: Some("oc_group_1".to_string()),
            chat_type: Some("group".to_string()),
            user_id: Some(sender.to_string()),
            user_name: Some("Colleague".to_string()),
            sender_type: Some("user".to_string()),
            message_id: Some("om_src_1".to_string()),
        },
        message: Some(ImEventMessage {
            text: "please run cargo test".to_string(),
            thread_id: thread_id.map(str::to_string),
            ..Default::default()
        }),
        received_at: now_ms(),
        raw_digest: None,
    }
}

fn sample_prompt(risk_tier: RiskTier, thread_id: Option<&str>) -> OwnerApprovalPrompt {
    OwnerApprovalPrompt {
        approval_id: "oa_1234567890ab".to_string(),
        provider_id: "feishu-main".to_string(),
        owner_open_id: "ou_owner".to_string(),
        requester_open_id: "ou_guest".to_string(),
        requester_name: Some("Colleague".to_string()),
        source_chat_id: Some("oc_group_1".to_string()),
        source_chat_type: Some("group".to_string()),
        source_thread_id: thread_id.map(str::to_string),
        source_message_id: Some("om_src_1".to_string()),
        session_key: "im:feishu-main:group:oc_group_1".to_string(),
        classification: ActionClassification {
            risk_tier,
            reason: "test reason".to_string(),
            action_pattern: "cmd:cargo test".to_string(),
            redacted_preview: "tool=Bash | cmd=`cargo test`".to_string(),
        },
    }
}

#[test]
fn approval_card_renders_requester_mention_and_restricts_critical_buttons() {
    let write_prompt = sample_prompt(RiskTier::Write, None);
    let summary = format_owner_approval_summary(&write_prompt, Some("Dev Group"));
    assert!(summary.contains("<at id=\"ou_guest\"></at>"));
    assert!(summary.contains("ou_guest"));
    assert!(summary.contains("Dev Group"));
    assert!(summary.contains("写操作"));

    let write_card = build_owner_approval_card(
        &write_prompt,
        &summary,
        "oc_group_1",
        "group",
        true,
        Some("secret"),
        10_000,
    );
    let write_cols = write_card["body"]["elements"][1]["columns"]
        .as_array()
        .unwrap();
    assert_eq!(write_cols.len(), 5);

    // CriticalSensitive MUST NOT expose Always or ThreadSession buttons
    let crit_prompt = sample_prompt(RiskTier::CriticalSensitive, None);
    let crit_summary = format_owner_approval_summary(&crit_prompt, Some("Dev Group"));
    assert!(crit_summary.contains("高危敏感操作"));
    let crit_card = build_owner_approval_card(
        &crit_prompt,
        &crit_summary,
        "",
        "p2p",
        false,
        Some("secret"),
        10_000,
    );
    let crit_cols = crit_card["body"]["elements"][1]["columns"]
        .as_array()
        .unwrap();
    assert_eq!(crit_cols.len(), 3);
    let crit_labels: Vec<&str> = crit_cols
        .iter()
        .map(|c| c["elements"][0]["text"]["content"].as_str().unwrap())
        .collect();
    assert_eq!(crit_labels, vec!["允许本次", "拒绝", "拒绝并停止"]);

    // Verify signed button callback passes feishu_card_action verification ONLY for owner
    let btn_value = &write_cols[0]["elements"][0]["behaviors"][0]["value"];
    let valid_cb = json!({
        "header": { "event_id": "evt_cb_1", "event_type": "card.action.trigger" },
        "event": {
            "operator": { "open_id": "ou_owner" },
            "action": { "tag": "button", "value": btn_value },
            "context": { "open_message_id": "om_card_1", "open_chat_id": "oc_group_1" }
        }
    });
    let (ev, _toast) =
        normalize_feishu_card_action_detailed(&valid_cb, "feishu-main", 10_500, Some("secret"))
            .expect("valid owner click")
            .expect("normalized event");
    assert_eq!(
        parse_owner_approval_command(&ev.message.unwrap().text),
        Some(OwnerApprovalCallbackCommand::Approve {
            approval_id: "oa_1234567890ab".to_string(),
            decision: OwnerApprovalDecision::AllowOnce,
        })
    );

    // Non-owner click MUST be rejected at card action verification!
    let bad_cb = json!({
        "header": { "event_id": "evt_cb_2", "event_type": "card.action.trigger" },
        "event": {
            "operator": { "open_id": "ou_guest" },
            "action": { "tag": "button", "value": btn_value },
            "context": { "open_message_id": "om_card_1", "open_chat_id": "oc_group_1" }
        }
    });
    assert!(
        normalize_feishu_card_action_detailed(&bad_cb, "feishu-main", 10_500, Some("secret"))
            .is_err()
    );

    // Settled card includes Revoke + Stop buttons when grant_id is present
    let settled = build_settled_owner_approval_card(
        &crate::im_gateway::owner_auth::coordinator::OwnerApprovalCardSettlement {
            provider_id: "feishu-main".to_string(),
            owner_open_id: "ou_owner".to_string(),
            approval_id: "oa_1234567890ab".to_string(),
            source_chat_id: Some("oc_group_1".to_string()),
            card_message_id: Some("om_dm_1".to_string()),
            card_is_ephemeral: false,
            summary_markdown: summary,
            decision_label: "✅ 已授予本话题始终允许".to_string(),
            resolved_at_ms: 1_710_000_000_000,
            grant_id: Some("og_grant_1".to_string()),
            include_stop_button: true,
        },
        "",
        "p2p",
        false,
        Some("secret"),
    );
    let settled_cols = settled["body"]["elements"][1]["columns"]
        .as_array()
        .unwrap();
    assert_eq!(settled_cols.len(), 2);
    assert_eq!(
        parse_owner_approval_command("/owner_grant_revoke og_grant_1"),
        Some(OwnerApprovalCallbackCommand::RevokeGrant {
            grant_id: "og_grant_1".to_string()
        })
    );
    assert_eq!(
        parse_owner_approval_command("/owner_session_stop oa_1234567890ab"),
        Some(OwnerApprovalCallbackCommand::StopSession {
            approval_id: "oa_1234567890ab".to_string()
        })
    );
}

#[tokio::test]
async fn smart_delivery_uses_ephemeral_in_standard_group_and_dm_fallback_for_topic_absent_or_error()
{
    let _loopback = ScopedEnv::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
    let state = Arc::new(Mutex::new(MockFeishuServerState {
        chat_mode: "group".to_string(),
        owner_in_chat: true,
        ephemeral_should_fail: false,
        requests: Arc::new(Mutex::new(Vec::new())),
    }));
    let base_url = start_mock_feishu_server(Arc::clone(&state)).await;
    let tmp = tempfile::tempdir().unwrap();
    let service = ImGatewayService::new(tmp.path());
    let provider = mock_feishu_provider(&base_url, Some("ou_owner"), true);
    let client = service.provider_client(&provider);

    // Case 1: Standard group + Owner in chat -> ephemeral card ONLY to Owner, zero group reply
    let deliverer = FeishuOwnerApprovalDeliverer::new(
        client.clone(),
        provider.clone(),
        sample_group_event("ou_guest", None),
        Arc::clone(&service.message_log_store),
    );
    let outcome = deliverer
        .deliver_approval_card(sample_prompt(RiskTier::Write, None))
        .await
        .expect("ephemeral delivery");
    assert!(outcome.card_is_ephemeral);
    assert!(!outcome.delivered_via_dm);
    {
        let reqs = state.lock().unwrap().requests.lock().unwrap().clone();
        assert!(reqs
            .iter()
            .any(|(_, p, b)| { p.ends_with("/ephemeral/v1/send") && b["open_id"] == "ou_owner" }));
        assert!(!reqs.iter().any(|(_, p, _)| p.contains("/im/v1/messages")));
    }

    // Case 2: Owner NOT in chat -> skips ephemeral, sends Owner DM + non-sensitive group notice
    {
        let mut s = state.lock().unwrap();
        s.owner_in_chat = false;
        s.requests.lock().unwrap().clear();
    }
    let tmp2 = tempfile::tempdir().unwrap();
    let service2 = ImGatewayService::new(tmp2.path());
    let client2 = service2.provider_client(&provider);
    let deliverer2 = FeishuOwnerApprovalDeliverer::new(
        client2,
        provider.clone(),
        sample_group_event("ou_guest", None),
        Arc::clone(&service2.message_log_store),
    );
    let outcome2 = deliverer2
        .deliver_approval_card(sample_prompt(RiskTier::SensitiveRead, None))
        .await
        .expect("dm fallback when owner absent");
    assert!(!outcome2.card_is_ephemeral);
    assert!(outcome2.delivered_via_dm);
    {
        let reqs = state.lock().unwrap().requests.lock().unwrap().clone();
        assert!(!reqs
            .iter()
            .any(|(_, p, _)| p.ends_with("/ephemeral/v1/send")));
        assert!(reqs.iter().any(|(_, p, b)| {
            p.contains("/im/v1/messages?receive_id_type=open_id") && b["receive_id"] == "ou_owner"
        }));
        let group_notice = reqs
            .iter()
            .find(|(_, p, _)| {
                p.contains("/im/v1/messages/om_src_1/reply")
                    || p.contains("receive_id_type=chat_id")
            })
            .expect("non-sensitive group notice");
        let notice_str = group_notice.2.to_string();
        assert!(notice_str.contains("已私聊发送授权卡片给设备 Owner"));
        assert!(!notice_str.contains("cargo test"));
    }

    // Case 3: Topic group -> skips ephemeral, sends Owner DM
    {
        let mut s = state.lock().unwrap();
        s.chat_mode = "topic".to_string();
        s.owner_in_chat = true;
        s.requests.lock().unwrap().clear();
    }
    let tmp3 = tempfile::tempdir().unwrap();
    let service3 = ImGatewayService::new(tmp3.path());
    let client3 = service3.provider_client(&provider);
    let deliverer3 = FeishuOwnerApprovalDeliverer::new(
        client3,
        provider.clone(),
        sample_group_event("ou_guest", None),
        Arc::clone(&service3.message_log_store),
    );
    let outcome3 = deliverer3
        .deliver_approval_card(sample_prompt(RiskTier::Write, None))
        .await
        .expect("dm fallback for topic group");
    assert!(outcome3.delivered_via_dm);

    // Case 4: Ephemeral API error -> automatic DM fallback
    {
        let mut s = state.lock().unwrap();
        s.chat_mode = "group".to_string();
        s.owner_in_chat = true;
        s.ephemeral_should_fail = true;
        s.requests.lock().unwrap().clear();
    }
    let tmp4 = tempfile::tempdir().unwrap();
    let service4 = ImGatewayService::new(tmp4.path());
    let client4 = service4.provider_client(&provider);
    let deliverer4 = FeishuOwnerApprovalDeliverer::new(
        client4,
        provider,
        sample_group_event("ou_guest", None),
        Arc::clone(&service4.message_log_store),
    );
    let outcome4 = deliverer4
        .deliver_approval_card(sample_prompt(RiskTier::Write, None))
        .await
        .expect("dm fallback after ephemeral error");
    assert!(outcome4.delivered_via_dm);
}

#[tokio::test]
async fn runner_enforcement_preserves_owner_and_hardens_non_owner_across_transports() {
    let tmp = tempfile::tempdir().unwrap();
    let service = ImGatewayService::new(tmp.path());
    let provider = mock_feishu_provider("https://open.feishu.cn/open-apis", Some("ou_owner"), true);
    let client = service.provider_client(&provider);

    // 1. Owner turn -> untouched!
    let mut owner_req = ExternalCliRunRequest {
        message: "hi".to_string(),
        images: Vec::new(),
        files: Vec::new(),
        operation: "chat".to_string(),
        params: Value::Null,
        provider_id: Some("feishu-main".to_string()),
        runner_id: None,
        session_key: Some("sk_owner".to_string()),
        runtime: "external_cli".to_string(),
        adapter: "codex".to_string(),
        work_dir: Some(tmp.path().to_path_buf()),
        instructions: None,
        adapter_config: ExternalCliAdapterConfig {
            transport: Some(ExternalCliTransport::AppServer),
            danger_full_access: Some(true),
            approval_policy: Some("never".to_string()),
            ..Default::default()
        },
        allow_work_dirs: vec![tmp.path().display().to_string()],
        inject_bifrost_tools: false,
        skill_paths: Vec::new(),
    };
    let owner_guard = prepare_non_owner_turn_enforcement(
        &mut owner_req,
        &client,
        &provider,
        &sample_group_event("ou_owner", None),
        "sk_owner",
        &service.message_log_store,
        &service.agent_session_manager,
        Some(&service.owner_approval_coordinator),
        Some(9900),
    );
    assert!(owner_guard.is_none());
    assert_eq!(owner_req.adapter_config.danger_full_access, Some(true));
    assert_eq!(
        owner_req.adapter_config.approval_policy.as_deref(),
        Some("never")
    );

    // 2. Non-owner + AppServer -> untrusted approvalPolicy + ephemeral token + approval handler
    let mut guest_app_req = owner_req.clone();
    let guest_guard = prepare_non_owner_turn_enforcement(
        &mut guest_app_req,
        &client,
        &provider,
        &sample_group_event("ou_guest", Some("omt_1")),
        "sk_guest",
        &service.message_log_store,
        &service.agent_session_manager,
        Some(&service.owner_approval_coordinator),
        Some(9900),
    )
    .expect("non-owner guard");
    assert_eq!(guest_app_req.adapter_config.danger_full_access, Some(false));
    assert_eq!(
        guest_app_req.adapter_config.approval_policy.as_deref(),
        Some("untrusted")
    );
    assert!(guest_app_req
        .adapter_config
        .env
        .contains_key(OWNER_APPROVAL_TOKEN_ENV));
    assert!(guest_app_req
        .adapter_config
        .env
        .get(OWNER_APPROVAL_URL_ENV)
        .unwrap()
        .contains("/_bifrost/api/im-gateway/internal/owner-approval/check"));
    assert!(guest_guard.app_server_approval_handler.is_some());
    drop(guest_guard);

    // 3. Non-owner + Claude Code StreamJson -> PreToolUse hook temp settings file cleaned up on drop
    let mut claude_req = owner_req.clone();
    claude_req.adapter = "claude_code".to_string();
    claude_req.adapter_config.transport = Some(ExternalCliTransport::StreamJson);
    let claude_guard = prepare_non_owner_turn_enforcement(
        &mut claude_req,
        &client,
        &provider,
        &sample_group_event("ou_guest", None),
        "sk_claude",
        &service.message_log_store,
        &service.agent_session_manager,
        Some(&service.owner_approval_coordinator),
        Some(9900),
    )
    .expect("claude guard");
    let settings_file = claude_req
        .adapter_config
        .extra
        .get("bifrostOwnerApprovalSettingsFile")
        .and_then(Value::as_str)
        .expect("settings file path")
        .to_string();
    assert!(std::path::Path::new(&settings_file).exists());
    drop(claude_guard);
    assert!(!std::path::Path::new(&settings_file).exists());

    // 4. Non-owner + Legacy Exec runner -> sandbox downgraded to read-only
    let mut exec_req = owner_req.clone();
    exec_req.adapter_config.transport = Some(ExternalCliTransport::Exec);
    let _exec_guard = prepare_non_owner_turn_enforcement(
        &mut exec_req,
        &client,
        &provider,
        &sample_group_event("ou_guest", None),
        "sk_exec",
        &service.message_log_store,
        &service.agent_session_manager,
        Some(&service.owner_approval_coordinator),
        Some(9900),
    )
    .expect("exec guard");
    assert_eq!(exec_req.adapter_config.danger_full_access, Some(false));
    assert_eq!(
        exec_req.adapter_config.sandbox.as_deref(),
        Some("read-only")
    );
}

mod integration;
