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

pub(in crate::handlers::im_gateway) async fn start_im_gateway_test_server(
    service: SharedImGatewayService,
) -> String {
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
        non_owner_dm_policy: Default::default(),
        event_connection_enabled: true,
        event_types: vec!["message.receive".to_string()],
        agent_config: None,
        group_thread_auto_follow: None,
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
    let write_labels: Vec<&str> = write_cols
        .iter()
        .map(|c| c["elements"][0]["text"]["content"].as_str().unwrap())
        .collect();
    assert_eq!(
        write_labels,
        vec![
            "允许本次",
            "允许 5 次",
            "本会话始终有效",
            "跳过此步",
            "拒绝并停止"
        ]
    );

    // CriticalSensitive MUST NOT expose MultiUse or SessionAlways buttons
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
    assert_eq!(crit_labels, vec!["允许本次", "跳过此步", "拒绝并停止"]);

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
    let settings_json: Value =
        serde_json::from_str(&std::fs::read_to_string(&settings_file).unwrap()).unwrap();
    assert_eq!(
        settings_json["hooks"]["PreToolUse"][0]["hooks"][0]["timeout"],
        86_400
    );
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

#[test]
fn group_context_isolation_blocks_manager_context_cross_group_workers_and_leaked_credentials() {
    use crate::im_gateway::manager_store::{
        ManagerTask, ManagerTaskRole, ManagerTaskStatus, ManagerWorkerAnchor,
    };

    let mut provider = mock_feishu_provider("http://127.0.0.1:9999", Some("ou_owner"), true);
    provider.agent_config = Some(crate::im_gateway::types::ImProviderAgentConfig {
        mode: Some(crate::im_gateway::types::ImProviderAgentMode::Manager),
        ..Default::default()
    });
    let owner_group = sample_group_event("ou_owner", None);
    let guest_group = sample_group_event("ou_guest", None);
    let mut owner_p2p = sample_group_event("ou_owner", None);
    owner_p2p.source.chat_type = Some("p2p".to_string());

    // 1. Non-owner group MUST NOT receive Owner's global manager_runtime_context / manager_workspace
    assert!(event_loop::should_inject_manager_runtime_context(
        &provider, &owner_p2p
    ));
    assert!(event_loop::should_inject_manager_runtime_context(
        &provider,
        &owner_group
    ));
    assert!(!event_loop::should_inject_manager_runtime_context(
        &provider,
        &guest_group
    ));

    // 2. Group `wt_xxx` task binding only permits tasks belonging to the same group chat_id
    let make_task =
        |parent_session_key: &str, recv_type: Option<&str>, recv_id: Option<&str>| ManagerTask {
            task_id: "wt_abcd1234".to_string(),
            provider_id: "feishu-main".to_string(),
            parent_session_key: parent_session_key.to_string(),
            worker_session_key: "mgr-worker:wt_abcd1234".to_string(),
            name: "test".to_string(),
            role: ManagerTaskRole::Worker,
            depth: 1,
            runner_id: "codex".to_string(),
            adapter: "codex".to_string(),
            model: None,
            reasoning_effort: None,
            prompt: "p".to_string(),
            work_dir: std::env::temp_dir().join("ws").display().to_string(),
            source_repo_dir: None,
            worktree_path: None,
            worktree_branch: None,
            device_selector: None,
            device_name: None,
            remote_call_id: None,
            status: ManagerTaskStatus::Running,
            im_receive_id_type: recv_type.map(ToString::to_string),
            im_receive_id: recv_id.map(ToString::to_string),
            im_reply_to_message_id: None,
            im_reply_in_thread: false,
            im_thread_id: None,
            progress_card_message_id: None,
            show_progress_card: true,
            notify_parent: true,
            pending_question: None,
            latest_run_id: None,
            summary: None,
            error: None,
            last_event_summary: None,
            adopted_external_session_id: None,
            created_at: 1,
            updated_at: 1,
            started_at: None,
            finished_at: None,
        };
    let p2p_worker = make_task("im:feishu-main:ou_owner", Some("open_id"), Some("ou_owner"));
    let p2p_chat_worker = make_task(
        "im:feishu-main:ou_owner",
        Some("chat_id"),
        Some("oc_group_1"),
    );
    let group_a_worker = make_task(
        "im:feishu-main:group:oc_group_1",
        Some("chat_id"),
        Some("oc_group_1"),
    );
    let group_b_worker = make_task(
        "im:feishu-main:group:oc_group_2:thread:omt_9",
        Some("chat_id"),
        Some("oc_group_2"),
    );

    assert!(!manager::manager_task_belongs_to_group_chat(
        &p2p_worker,
        "oc_group_1"
    ));
    assert!(!manager::manager_task_belongs_to_group_chat(
        &p2p_chat_worker,
        "oc_group_1"
    ));
    assert!(manager::manager_task_belongs_to_group_chat(
        &group_a_worker,
        "oc_group_1"
    ));
    assert!(!manager::manager_task_belongs_to_group_chat(
        &group_b_worker,
        "oc_group_1"
    ));

    // Anchor resolution in a group chat also rejects P2P worker anchors
    let tmp = tempfile::tempdir().unwrap();
    let manager_store = Arc::new(crate::im_gateway::ImManagerStore::new(tmp.path()));
    manager_store.create_task(&p2p_worker).unwrap();
    manager_store
        .upsert_worker_anchor(&ManagerWorkerAnchor {
            provider_id: "feishu-main".to_string(),
            message_id: "om_anchor_p2p".to_string(),
            task_id: p2p_worker.task_id.clone(),
            chat_id: "oc_p2p".to_string(),
            worker_session_key: p2p_worker.worker_session_key.clone(),
            manager_session_key: p2p_worker.parent_session_key.clone(),
            kind: "progress_card".to_string(),
            created_at: 1,
        })
        .unwrap();
    let mctx = event_loop::EventLoopManagerContext {
        data_dir: tmp.path().to_path_buf(),
        proxy_port: None,
        manager_store: Arc::clone(&manager_store),
        service: None,
    };
    let mut quoted_in_group = sample_group_event("ou_guest", None);
    quoted_in_group.message.as_mut().unwrap().parent_id = Some("om_anchor_p2p".to_string());
    assert!(event_loop::resolve_worker_anchor_for_event(
        Some(&mctx),
        "feishu-main",
        &quoted_in_group
    )
    .is_none());

    // 3. Outbound credential redaction on agent_reply, messages, and progress_card for non-owner groups
    let leaked = "Secret sk-proj-abcdefghijklmnopqrstuvwxyz12345 and provider secret_test_12345";
    let mut prov_with_secret = provider.clone();
    prov_with_secret.secret_ref = Some("secret_test_12345".to_string());
    let redacted_guest =
        agent_reply::maybe_redact_outbound_reply_for_event(&prov_with_secret, &guest_group, leaked);
    assert_eq!(redacted_guest, "Secret [REDACTED] and provider [REDACTED]");
    // Owner replies are not redacted
    let unredacted_owner =
        agent_reply::maybe_redact_outbound_reply_for_event(&prov_with_secret, &owner_group, leaked);
    assert_eq!(unredacted_owner, leaked);

    // messages.rs group target redaction
    let group_target = ImTarget {
        id: "t1".to_string(),
        provider_id: "feishu-main".to_string(),
        display_name: "Dev Group".to_string(),
        receive_id_type: "chat_id".to_string(),
        receive_id: "oc_group_1".to_string(),
        default_msg_type: "text".to_string(),
        enabled: true,
        created_at: 0,
        updated_at: 0,
    };
    let part = messages::SendPartRequest::Markdown {
        text: "Authorization: Bearer my_super_secret_token_999999".to_string(),
    };
    let redacted_part = messages::maybe_redact_bundle_part(&prov_with_secret, &group_target, &part);
    match redacted_part.as_ref() {
        messages::SendPartRequest::Markdown { text } => {
            assert_eq!(text, "Authorization: Bearer [REDACTED]");
        }
        other => panic!("unexpected part variant: {other:?}"),
    }

    // progress_card.rs non-owner group snapshot redaction
    let mut snap = crate::im_gateway::progress_card::ImAgentProgressSnapshot::new(
        "im:feishu-main:group:oc_group_1",
        "check",
    );
    snap.action_context = Some(
        crate::im_gateway::progress_card::ProgressCardActionContext {
            provider_id: "feishu-main".to_string(),
            chat_id: "oc_group_1".to_string(),
            chat_type: "group".to_string(),
            user_id: "ou_guest".to_string(),
            signing_secret: None,
            worker_task_id: None,
        },
    );
    snap.output = "Found token ghp_1234567890abcdefghij1234567890abcd in log".to_string();
    snap.proposed_plan = Some("Plan with sk-proj-abcdefghijklmnopqrstuvwxyz12345".to_string());
    snap.last_thought = Some("Cookie: sid=secret_cookie_123456".to_string());
    snap.activity_notice = Some("Authorization: Bearer secret_notice_token_12345".to_string());
    snap.latest_tool = Some(crate::im_gateway::progress_card::ProgressToolSummary {
        tool_name: "Bash".to_string(),
        arguments: Some("cmd sk-proj-abcdefghijklmnopqrstuvwxyz12345".to_string()),
        success: Some(true),
        result_preview: Some("ghp_1234567890abcdefghij1234567890abcd".to_string()),
        duration_ms: Some(10),
    });
    snap.tool_calls.push(bifrost_agent::ToolCallLog {
        tool_name: "Bash".to_string(),
        arguments: "Authorization: Bearer secret_arg_token_12345".to_string(),
        result: "gho_ABCDEFGHIJKLMNOPQRSTUVWXYZ1234".to_string(),
        success: true,
    });
    crate::im_gateway::progress_card::redact_progress_snapshot_if_needed(
        &prov_with_secret,
        &mut snap,
    );
    assert_eq!(snap.output, "Found token [REDACTED] in log");
    assert_eq!(snap.proposed_plan.as_deref(), Some("Plan with [REDACTED]"));
    assert_eq!(snap.last_thought.as_deref(), Some("Cookie: [REDACTED]"));
    assert_eq!(
        snap.activity_notice.as_deref(),
        Some("Authorization: Bearer [REDACTED]")
    );
    assert_eq!(
        snap.latest_tool.as_ref().unwrap().arguments.as_deref(),
        Some("cmd [REDACTED]")
    );
    assert_eq!(snap.tool_calls[0].result, "[REDACTED]");

    let card_part = messages::SendPartRequest::NativeCard {
        card: json!({"content": "sk-proj-abcdefghijklmnopqrstuvwxyz12345"}),
    };
    match messages::maybe_redact_bundle_part(&prov_with_secret, &group_target, &card_part).as_ref()
    {
        messages::SendPartRequest::NativeCard { card } => {
            assert_eq!(card["content"], "[REDACTED]");
        }
        other => panic!("expected NativeCard, got {other:?}"),
    }
    let text_part = messages::SendPartRequest::Text {
        text: "ghp_1234567890abcdefghij1234567890abcd".to_string(),
    };
    assert!(matches!(
        messages::maybe_redact_bundle_part(&prov_with_secret, &group_target, &text_part).as_ref(),
        messages::SendPartRequest::Text { text } if text == "[REDACTED]"
    ));
    let post_part = messages::SendPartRequest::Post {
        text: "gho_ABCDEFGHIJKLMNOPQRSTUVWXYZ1234".to_string(),
    };
    assert!(matches!(
        messages::maybe_redact_bundle_part(&prov_with_secret, &group_target, &post_part).as_ref(),
        messages::SendPartRequest::Post { text } if text == "[REDACTED]"
    ));
    let img_part = messages::SendPartRequest::Image {
        image_key: "img_v3_1".to_string(),
    };
    assert!(matches!(
        messages::maybe_redact_bundle_part(&prov_with_secret, &group_target, &img_part).as_ref(),
        messages::SendPartRequest::Image { image_key } if image_key == "img_v3_1"
    ));

    let cfg = crate::im_gateway::agent::ImAgentConfig {
        work_dir: Some("/Users/eden/code/bifrost".to_string()),
        ..Default::default()
    };
    let sanitized_pwd = agent_chat_thread_commands::format_effective_im_work_dir_for_caller(
        &ImGroupContextStore::new(tmp.path()),
        "im:feishu-main:group:oc_group_1",
        &cfg,
        true,
    );
    assert!(sanitized_pwd.contains("[workspace]/bifrost"));
    assert!(!sanitized_pwd.contains("/Users/eden"));

    // 4. `/resume new` revokes SessionAlways grants via helper
    let service = ImGatewayService::new(tmp.path());
    service
        .owner_grant_store
        .add_grant(OwnerGrant {
            grant_id: "og_res_new".to_string(),
            provider_id: "feishu-main".to_string(),
            chat_id: Some("oc_group_1".to_string()),
            requester_open_id: "ou_guest".to_string(),
            granted_by_open_id: "ou_owner".to_string(),
            scope: OwnerGrantScope::SessionAlways,
            thread_scope_key: Some(
                "feishu:feishu-main:oc_group_1:session:im:feishu-main:group:oc_group_1".to_string(),
            ),
            session_key: Some("im:feishu-main:group:oc_group_1".to_string()),
            risk_tier: RiskTier::Write,
            action_pattern: "cmd:cargo test".to_string(),
            summary: "cargo test".to_string(),
            max_uses: None,
            use_count: 0,
            created_at: 100,
        })
        .unwrap();
    event_loop::maybe_revoke_owner_session_grants_for_command(
        Some(&service.owner_approval_coordinator),
        "feishu-main",
        &guest_group,
        "im:feishu-main:group:oc_group_1",
        "/resume new",
    );
    assert!(service
        .owner_grant_store
        .list_for_provider("feishu-main")
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn non_owner_group_status_pwd_and_app_server_skip_flow_end_to_end() {
    use crate::im_gateway::external_cli::AppServerApprovalDecision;
    use crate::im_gateway::owner_auth::OwnerApprovalResolveOutcome;

    let state = Arc::new(Mutex::new(MockFeishuServerState {
        chat_mode: "group".to_string(),
        owner_in_chat: true,
        ephemeral_should_fail: false,
        requests: Arc::new(Mutex::new(Vec::new())),
    }));
    let requests = Arc::clone(&state.lock().unwrap().requests);
    let base_url = start_mock_feishu_server(Arc::clone(&state)).await;
    let tmp = tempfile::tempdir().unwrap();
    let service = Arc::new(ImGatewayService::new(tmp.path()));
    let provider = mock_feishu_provider(&base_url, Some("ou_owner"), true);
    service.provider_store.add(provider.clone()).unwrap();
    let client = service.provider_client(&provider);
    let guest_event = sample_group_event("ou_guest", None);
    let session_key = "im:feishu-main:group:oc_group_1";

    let agent_cfg = crate::im_gateway::agent::ImAgentConfig {
        work_dir: Some("/Users/eden/code/bifrost".to_string()),
        ..Default::default()
    };

    // 1. `/status` and `/pwd` for non-owner group sanitize Owner's full home path
    assert!(
        agent_chat::handle_idle_im_command(
            "/status",
            session_key,
            &agent_cfg,
            agent_chat::IdleImCommandContext {
                client: &client,
                provider: &provider,
                provider_store: &service.provider_store,
                group_context_store: &service.group_context_store,
                external_cli_config_store: &service.external_cli_config_store,
                event: &guest_event,
                message_log_store: &service.message_log_store,
                agent_session_manager: &service.agent_session_manager,
                queue_manager: &service.queue_manager,
            },
        )
        .await
    );
    assert!(
        agent_chat::handle_idle_im_command(
            "/pwd",
            session_key,
            &agent_cfg,
            agent_chat::IdleImCommandContext {
                client: &client,
                provider: &provider,
                provider_store: &service.provider_store,
                group_context_store: &service.group_context_store,
                external_cli_config_store: &service.external_cli_config_store,
                event: &guest_event,
                message_log_store: &service.message_log_store,
                agent_session_manager: &service.agent_session_manager,
                queue_manager: &service.queue_manager,
            },
        )
        .await
    );
    let logged = service.message_log_store.list();
    let status_and_pwd_text: String = logged
        .iter()
        .filter_map(|m| m.content.as_deref())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(status_and_pwd_text.contains("[workspace]/bifrost"));
    assert!(!status_and_pwd_text.contains("/Users/eden/code/bifrost"));

    // 2. App-Server approval closure maps Owner Skip decision -> AppServerApprovalDecision::Skip
    let mut run_req = ExternalCliRunRequest {
        message: "check".to_string(),
        images: Vec::new(),
        files: Vec::new(),
        operation: "chat".to_string(),
        params: Value::Null,
        provider_id: Some("feishu-main".to_string()),
        runner_id: Some("codex".to_string()),
        session_key: Some(session_key.to_string()),
        runtime: "external_cli".to_string(),
        adapter: "codex".to_string(),
        work_dir: Some(tmp.path().to_path_buf()),
        instructions: None,
        adapter_config: Default::default(),
        allow_work_dirs: vec![tmp.path().display().to_string()],
        inject_bifrost_tools: false,
        skill_paths: Vec::new(),
    };
    let guard = prepare_non_owner_turn_enforcement(
        &mut run_req,
        &client,
        &provider,
        &guest_event,
        session_key,
        &service.message_log_store,
        &service.agent_session_manager,
        Some(&service.owner_approval_coordinator),
        Some(9900),
    )
    .expect("enforcement guard");
    let handler = guard
        .app_server_approval_handler
        .clone()
        .expect("app-server approval handler");
    let eval_handle = tokio::spawn(async move {
        (handler)(crate::im_gateway::external_cli::AppServerApprovalRequest {
            method: "item/commandExecution/requestApproval".to_string(),
            tool_name: Some("Bash".to_string()),
            command: Some("cargo test -p bifrost-admin".to_string()),
            paths: Vec::new(),
            cwd: Some(tmp.path().display().to_string()),
            is_file_change: false,
            raw_params: Value::Null,
        })
        .await
    });

    let approval_id: String = loop {
        let maybe_id = requests.lock().unwrap().iter().find_map(|(_, p, body)| {
            if p.contains("ephemeral") {
                let raw = body.to_string();
                let pos = raw.find("/owner_approve oa_")?;
                let rest = &raw[pos + "/owner_approve ".len()..];
                rest.split_whitespace().next().map(ToString::to_string)
            } else {
                None
            }
        });
        if let Some(id) = maybe_id {
            break id;
        }
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    };

    let outcome = service
        .owner_approval_coordinator
        .resolve_approval(
            "feishu-main",
            "ou_owner",
            "ou_owner",
            &approval_id,
            OwnerApprovalDecision::Skip,
        )
        .await;
    assert!(matches!(
        outcome,
        OwnerApprovalResolveOutcome::Resolved {
            decision: OwnerApprovalDecision::Skip,
            ..
        }
    ));
    let app_decision = eval_handle.await.unwrap();
    assert_eq!(app_decision, AppServerApprovalDecision::Skip);
    drop(guard);
}

#[tokio::test]
async fn owner_takeover_in_group_thread_covers_scenario_a_and_scenario_b() {
    use crate::im_gateway::external_cli::AppServerApprovalDecision;
    use crate::im_gateway::queue_manager::QueueItemContext;

    let state = Arc::new(Mutex::new(MockFeishuServerState {
        chat_mode: "group".to_string(),
        owner_in_chat: true,
        ephemeral_should_fail: false,
        requests: Arc::new(Mutex::new(Vec::new())),
    }));
    let base_url = start_mock_feishu_server(Arc::clone(&state)).await;
    let tmp = tempfile::tempdir().unwrap();
    let service = Arc::new(ImGatewayService::new(tmp.path()));
    let provider = mock_feishu_provider(&base_url, Some("ou_owner"), true);
    service.provider_store.add(provider.clone()).unwrap();
    let client = service.provider_client(&provider);

    let guest_event = sample_group_event("ou_guest", Some("omt_1"));
    let other_guest_event = sample_group_event("ou_guest_2", Some("omt_1"));
    let owner_event = sample_group_event("ou_owner", Some("omt_1"));
    let session_key = "im:feishu-main:group:oc_group_1:thread:omt_1";

    let base_run_req = || ExternalCliRunRequest {
        message: "do work".to_string(),
        images: Vec::new(),
        files: Vec::new(),
        operation: "chat".to_string(),
        params: Value::Null,
        provider_id: Some("feishu-main".to_string()),
        runner_id: Some("codex".to_string()),
        session_key: Some(session_key.to_string()),
        runtime: "external_cli".to_string(),
        adapter: "codex".to_string(),
        work_dir: Some(tmp.path().to_path_buf()),
        instructions: None,
        adapter_config: Default::default(),
        allow_work_dirs: vec![tmp.path().display().to_string()],
        inject_bifrost_tools: false,
        skill_paths: Vec::new(),
    };

    // --- Scenario A1 + A3 + A4: Pending approval on active non-owner turn ---
    let mut run_req = base_run_req();
    let guard = prepare_non_owner_turn_enforcement(
        &mut run_req,
        &client,
        &provider,
        &guest_event,
        session_key,
        &service.message_log_store,
        &service.agent_session_manager,
        Some(&service.owner_approval_coordinator),
        Some(9900),
    )
    .expect("non-owner guard");
    let handler = guard
        .app_server_approval_handler
        .clone()
        .expect("app-server approval handler");
    let ws = tmp.path().display().to_string();
    let h1 = Arc::clone(&handler);
    let ws1 = ws.clone();
    let suspended_1 = tokio::spawn(async move {
        (h1)(crate::im_gateway::external_cli::AppServerApprovalRequest {
            method: "item/commandExecution/requestApproval".to_string(),
            tool_name: Some("Bash".to_string()),
            command: Some("cargo test -p bifrost-admin".to_string()),
            paths: Vec::new(),
            cwd: Some(ws1),
            is_file_change: false,
            raw_params: Value::Null,
        })
        .await
    });

    while service.owner_approval_coordinator.pending_count() == 0 {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    // A4 (security regression): another non-owner sending "继续" MUST NOT promote or release
    let consumed_by_guest = owner_approval::handle_owner_in_thread_takeover_if_applicable(
        &provider,
        &service.provider_store,
        &other_guest_event,
        session_key,
        "@bot 继续",
        true,
        Some(&service.owner_approval_coordinator),
    )
    .await;
    assert!(!consumed_by_guest);
    assert_eq!(service.owner_approval_coordinator.pending_count(), 1);

    // A3: Owner sending `/stop` MUST NOT release or promote
    let consumed_by_stop = owner_approval::handle_owner_in_thread_takeover_if_applicable(
        &provider,
        &service.provider_store,
        &owner_event,
        session_key,
        "/stop",
        true,
        Some(&service.owner_approval_coordinator),
    )
    .await;
    assert!(!consumed_by_stop);
    assert_eq!(service.owner_approval_coordinator.pending_count(), 1);

    // A1: Owner sending pure `@bot 继续` releases pending approval, returns true (no duplicate queue),
    // and promotes the active turn so subsequent risky actions auto-allow immediately
    let consumed_by_owner_ack = owner_approval::handle_owner_in_thread_takeover_if_applicable(
        &provider,
        &service.provider_store,
        &owner_event,
        session_key,
        "@bot 继续",
        true,
        Some(&service.owner_approval_coordinator),
    )
    .await;
    assert!(consumed_by_owner_ack);
    assert_eq!(
        suspended_1.await.unwrap(),
        AppServerApprovalDecision::Accept
    );
    assert_eq!(service.owner_approval_coordinator.pending_count(), 0);

    // Subsequent risky action in the SAME promoted active turn auto-allows immediately
    let follow_decision = (handler)(crate::im_gateway::external_cli::AppServerApprovalRequest {
        method: "item/fileChange/requestApproval".to_string(),
        tool_name: Some("fileChange".to_string()),
        command: None,
        paths: vec![tmp.path().join("src/lib.rs").display().to_string()],
        cwd: Some(ws.clone()),
        is_file_change: true,
        raw_params: Value::Null,
    })
    .await;
    assert_eq!(follow_decision, AppServerApprovalDecision::Accept);
    drop(guard);

    // --- Scenario A2: Owner sends substantive follow-up (`@bot 继续，顺便检查一下 CI`) ---
    let mut run_req_2 = base_run_req();
    let guard_2 = prepare_non_owner_turn_enforcement(
        &mut run_req_2,
        &client,
        &provider,
        &guest_event,
        session_key,
        &service.message_log_store,
        &service.agent_session_manager,
        Some(&service.owner_approval_coordinator),
        Some(9900),
    )
    .expect("non-owner guard 2");
    let handler_2 = guard_2.app_server_approval_handler.clone().unwrap();
    let ws2 = ws.clone();
    let suspended_2 = tokio::spawn(async move {
        (handler_2)(crate::im_gateway::external_cli::AppServerApprovalRequest {
            method: "item/commandExecution/requestApproval".to_string(),
            tool_name: Some("Bash".to_string()),
            command: Some("npm run build".to_string()),
            paths: Vec::new(),
            cwd: Some(ws2),
            is_file_change: false,
            raw_params: Value::Null,
        })
        .await
    });
    while service.owner_approval_coordinator.pending_count() == 0 {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let consumed_substantive = owner_approval::handle_owner_in_thread_takeover_if_applicable(
        &provider,
        &service.provider_store,
        &owner_event,
        session_key,
        "@bot 继续，顺便检查一下 CI",
        true,
        Some(&service.owner_approval_coordinator),
    )
    .await;
    // Must return false so event_loop still passes the extra instruction to handle_busy_message,
    // while ALSO having released the pending approval!
    assert!(!consumed_substantive);
    assert_eq!(
        suspended_2.await.unwrap(),
        AppServerApprovalDecision::Accept
    );
    drop(guard_2);

    // --- Scenario B: After non-owner turn ends, queued/direct Owner turn has ZERO non-owner residue ---
    let queued_owner_ctx = QueueItemContext {
        event_id: "evt_owner_q".to_string(),
        message_id: Some("om_owner_q".to_string()),
        user_id: Some("ou_owner".to_string()),
        user_name: Some("Owner".to_string()),
        thread_id: Some("omt_1".to_string()),
        root_id: Some("om_root_1".to_string()),
        group_turn_id: None,
        ..Default::default()
    };
    let restored_owner_event =
        event_loop::event_for_queue_item(&guest_event, Some(&queued_owner_ctx));
    assert_eq!(
        restored_owner_event.source.user_id.as_deref(),
        Some("ou_owner")
    );
    // Deliberately pre-populate stale non-owner env/extra to prove defense-in-depth scrubbing
    let mut owner_req = base_run_req();
    owner_req.adapter_config.env.insert(
        OWNER_APPROVAL_TOKEN_ENV.to_string(),
        "stale_tok".to_string(),
    );
    owner_req.adapter_config.env.insert(
        OWNER_APPROVAL_URL_ENV.to_string(),
        "http://stale".to_string(),
    );
    owner_req.adapter_config.extra.insert(
        "bifrostOwnerApprovalSettingsFile".to_string(),
        Value::String("stale.json".to_string()),
    );
    let owner_guard = prepare_non_owner_turn_enforcement(
        &mut owner_req,
        &client,
        &provider,
        &restored_owner_event,
        session_key,
        &service.message_log_store,
        &service.agent_session_manager,
        Some(&service.owner_approval_coordinator),
        Some(9900),
    );
    assert!(owner_guard.is_none());
    assert!(!owner_req
        .adapter_config
        .env
        .contains_key(OWNER_APPROVAL_TOKEN_ENV));
    assert!(!owner_req
        .adapter_config
        .env
        .contains_key(OWNER_APPROVAL_URL_ENV));
    assert!(!owner_req
        .adapter_config
        .extra
        .contains_key("bifrostOwnerApprovalSettingsFile"));

    // Additional coverage: busy `/status` & `/pwd` sanitization for non-owner group,
    // takeover early-exit guards (disabled auth, missing owner, None coordinator),
    // and `maybe_revoke_owner_session_grants_for_command` non-reset & None coordinator paths.
    let busy_cfg = crate::im_gateway::agent::ImAgentConfig {
        work_dir: Some("/Users/eden/code/bifrost".to_string()),
        ..Default::default()
    };
    let make_busy_ctx = || BusyMessageContext {
        queue_manager: &service.queue_manager,
        client: &client,
        provider: &provider,
        event: &guest_event,
        message_log_store: &service.message_log_store,
        agent_session_manager: &service.agent_session_manager,
        progress_registry: &service.progress_registry,
        external_cli_config_store: &service.external_cli_config_store,
        agent_config: &busy_cfg,
        group_context_store: &service.group_context_store,
        group_turn_id: None,
        default_mode: busy_message_mode::BusyMessageDefaultMode::Queue,
        status_context: Default::default(),
        default_work_dir: Some("/Users/eden/code/bifrost".to_string()),
    };
    agent_chat::handle_busy_message("/status", session_key, make_busy_ctx()).await;
    agent_chat::handle_busy_message("/pwd", session_key, make_busy_ctx()).await;
    // Also exercise busy `/status` with an idle session detail present
    let _ = service
        .agent_session_manager
        .try_take_session_with_work_dir(session_key, Some("/Users/eden/code/bifrost".to_string()))
        .map(|s| service.agent_session_manager.return_session(s));
    agent_chat::handle_busy_message("/status", session_key, make_busy_ctx()).await;

    let mut disabled_prov = provider.clone();
    disabled_prov.id = "feishu-disabled-takeover".to_string();
    disabled_prov.owner_auth_enabled = false;
    service.provider_store.add(disabled_prov.clone()).unwrap();
    assert!(
        !owner_approval::handle_owner_in_thread_takeover_if_applicable(
            &disabled_prov,
            &service.provider_store,
            &owner_event,
            session_key,
            "继续",
            true,
            Some(&service.owner_approval_coordinator),
        )
        .await
    );
    assert!(
        !owner_approval::handle_owner_in_thread_takeover_if_applicable(
            &provider,
            &service.provider_store,
            &owner_event,
            session_key,
            "继续",
            true,
            None,
        )
        .await
    );
    event_loop::maybe_revoke_owner_session_grants_for_command(
        None,
        "feishu-main",
        &guest_event,
        session_key,
        "/clear",
    );
    event_loop::maybe_revoke_owner_session_grants_for_command(
        Some(&service.owner_approval_coordinator),
        "feishu-main",
        &guest_event,
        session_key,
        "/status",
    );
    assert!(!manager::manager_task_belongs_to_group_chat(
        &crate::im_gateway::manager_store::ManagerTask {
            task_id: "wt_empty".to_string(),
            provider_id: "feishu-main".to_string(),
            parent_session_key: "im:feishu-main:ou_owner".to_string(),
            worker_session_key: "mgr-worker:wt_empty".to_string(),
            name: "n".to_string(),
            role: crate::im_gateway::manager_store::ManagerTaskRole::Worker,
            depth: 1,
            runner_id: "codex".to_string(),
            adapter: "codex".to_string(),
            model: None,
            reasoning_effort: None,
            prompt: "p".to_string(),
            work_dir: tmp.path().display().to_string(),
            source_repo_dir: None,
            worktree_path: None,
            worktree_branch: None,
            device_selector: None,
            device_name: None,
            remote_call_id: None,
            status: crate::im_gateway::manager_store::ManagerTaskStatus::Running,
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
            created_at: 0,
            updated_at: 0,
            started_at: None,
            finished_at: None,
        },
        "   ",
    ));
}

mod integration;
