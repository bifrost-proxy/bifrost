use std::net::SocketAddr;
use std::sync::Arc;

use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};

use crate::handlers::im_gateway::handle_im_gateway;
use crate::im_gateway::external_cli::{managed_instructions, ExternalCliQueuePriority};
use crate::im_gateway::owner_auth::{classify_action, ActionClassificationInput, RiskTier};
use crate::im_gateway::peer_registry::{
    normalize_workspace_dir, record_peer_session_activity, PeerTrustLevel,
};
use crate::im_gateway::types::{
    ImDocCommentContext, ImEvent, ImEventMessage, ImEventSource, ImProviderAgentConfig,
    ImProviderAgentMode, ImProviderConfig, ImProviderManagerSessionScope, ImProviderType,
};
use crate::im_gateway::ConversationScope;

use super::super::super::event_loop::{
    group_dispatch_session_key_with_store, session_key_for_provider_event,
    should_inject_manager_runtime_context_with_store,
    should_route_to_primary_manager_session_with_store,
};
use super::super::super::*;
use super::super::render_manager_runtime_context_for_source;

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

fn provider_with_scope(
    id: &str,
    provider_type: ImProviderType,
    owner: Option<&str>,
    scope: ImProviderManagerSessionScope,
    workspace: Option<&str>,
) -> ImProviderConfig {
    ImProviderConfig {
        id: id.to_string(),
        provider_type,
        display_name: id.to_string(),
        enabled: true,
        base_url: None,
        app_id: Some("cli_test".to_string()),
        secret_ref: None,
        owner_open_id: owner.map(ToString::to_string),
        owner_auth_enabled: true,
        non_owner_dm_policy: Default::default(),
        event_connection_enabled: true,
        event_types: Vec::new(),
        agent_config: Some(ImProviderAgentConfig {
            mode: Some(ImProviderAgentMode::Manager),
            manager_session_scope: Some(scope),
            manager_workspace: workspace.map(ToString::to_string),
            ..Default::default()
        }),
        group_thread_auto_follow: None,
        created_at: 1,
        updated_at: 1,
    }
}

fn make_event(
    provider: &ImProviderConfig,
    chat_type: &str,
    chat_id: &str,
    user_id: &str,
    thread_id: Option<&str>,
    message_id: &str,
) -> ImEvent {
    ImEvent {
        event_id: format!("evt_{message_id}"),
        provider_id: provider.id.clone(),
        provider_type: provider.provider_type,
        event_type: if provider.provider_type == ImProviderType::Webhook {
            "github.pr".to_string()
        } else {
            "message.receive".to_string()
        },
        source: ImEventSource {
            chat_id: Some(chat_id.to_string()),
            chat_type: Some(chat_type.to_string()),
            user_id: Some(user_id.to_string()),
            user_name: Some(user_id.to_string()),
            sender_type: Some("user".to_string()),
            message_id: Some(message_id.to_string()),
        },
        message: Some(ImEventMessage {
            text: "test message".to_string(),
            thread_id: thread_id.map(ToString::to_string),
            root_id: thread_id.map(|_| format!("om_root_{message_id}")),
            ..Default::default()
        }),
        received_at: 1000,
        raw_digest: None,
    }
}

#[test]
fn unified_vs_per_conversation_routing_across_feishu_weixin_and_webhook() {
    let dir = tempfile::tempdir().unwrap();
    let group_store = crate::im_gateway::ImGroupContextStore::new(dir.path());

    // 1. Unified Feishu (explicit opt-in fallback): all Owner entry points converge on primary session
    let feishu_unified = provider_with_scope(
        "feishu-u",
        ImProviderType::Feishu,
        Some("ou_owner"),
        ImProviderManagerSessionScope::Unified,
        None,
    );
    let p2p_u = make_event(&feishu_unified, "p2p", "oc_p2p", "ou_owner", None, "om_1");
    let p2p_topic_u = make_event(
        &feishu_unified,
        "p2p",
        "oc_p2p",
        "ou_owner",
        Some("omt_topic_1"),
        "om_2",
    );
    let grp_u = make_event(
        &feishu_unified,
        "group",
        "oc_grp_1",
        "ou_owner",
        Some("omt_grp_1"),
        "om_3",
    );
    assert!(should_route_to_primary_manager_session_with_store(
        &feishu_unified,
        &p2p_topic_u,
        &group_store
    ));
    assert_eq!(
        session_key_for_provider_event(&feishu_unified, &p2p_u),
        "feishu-u:ou_owner"
    );
    assert_eq!(
        session_key_for_provider_event(&feishu_unified, &p2p_topic_u),
        "feishu-u:ou_owner"
    );
    assert_eq!(
        group_dispatch_session_key_with_store(&feishu_unified, &grp_u, &group_store).as_deref(),
        Some("feishu-u:ou_owner")
    );

    // 2. Per-Conversation Feishu: distinct session keys per scope while keeping Manager context
    let feishu_pc = provider_with_scope(
        "feishu-pc",
        ImProviderType::Feishu,
        Some("ou_owner"),
        ImProviderManagerSessionScope::PerConversation,
        None,
    );
    let p2p = make_event(&feishu_pc, "p2p", "oc_p2p", "ou_owner", None, "om_1");
    let p2p_topic = make_event(
        &feishu_pc,
        "p2p",
        "oc_p2p",
        "ou_owner",
        Some("omt_topic_1"),
        "om_2",
    );
    let grp_thread = make_event(
        &feishu_pc,
        "group",
        "oc_grp_1",
        "ou_owner",
        Some("omt_grp_1"),
        "om_3",
    );
    let grp_auto = make_event(
        &feishu_pc,
        "group",
        "oc_grp_1",
        "ou_owner",
        None,
        "om_root_4",
    );
    let mut doc_evt = make_event(&feishu_pc, "p2p", "oc_doc", "ou_owner", None, "om_5");
    doc_evt.message.as_mut().unwrap().doc_comment = Some(ImDocCommentContext {
        file_type: "docx".to_string(),
        file_token: "doxcnXYZ".to_string(),
        comment_id: "cmt_77".to_string(),
        ..Default::default()
    });

    assert!(!should_route_to_primary_manager_session_with_store(
        &feishu_pc,
        &p2p_topic,
        &group_store
    ));
    assert!(should_inject_manager_runtime_context_with_store(
        &feishu_pc,
        &p2p_topic,
        &group_store
    ));
    assert!(should_inject_manager_runtime_context_with_store(
        &feishu_pc,
        &grp_thread,
        &group_store
    ));
    assert_eq!(
        session_key_for_provider_event(&feishu_pc, &p2p),
        "feishu-pc:ou_owner"
    );
    assert_eq!(
        session_key_for_provider_event(&feishu_pc, &p2p_topic),
        "im:feishu-pc:p2p:oc_p2p:thread:omt_topic_1"
    );
    assert_eq!(
        group_dispatch_session_key_with_store(&feishu_pc, &grp_thread, &group_store).as_deref(),
        Some("im:feishu-pc:owner:group:oc_grp_1:thread:omt_grp_1")
    );
    assert_eq!(
        group_dispatch_session_key_with_store(&feishu_pc, &grp_auto, &group_store).as_deref(),
        Some("im:feishu-pc:owner:group:oc_grp_1:thread:root:om_root_4")
    );
    assert_eq!(
        session_key_for_provider_event(&feishu_pc, &doc_evt),
        "im:feishu-pc:doc:doxcnXYZ:cmt_77"
    );

    // 3. Non-owner & non-owner-dm-group isolation red lines stay enforced in per_conversation mode
    let non_owner_grp = make_event(
        &feishu_pc,
        "group",
        "oc_grp_1",
        "ou_guest",
        Some("omt_grp_1"),
        "om_6",
    );
    assert!(!should_inject_manager_runtime_context_with_store(
        &feishu_pc,
        &non_owner_grp,
        &group_store
    ));
    group_store
        .save_non_owner_dm_group(&crate::im_gateway::group_context::NonOwnerDmGroupRecord {
            provider_id: feishu_pc.id.clone(),
            chat_id: "oc_auto_dm".into(),
            requester_open_id: "ou_guest".into(),
            owner_open_id: "ou_owner".into(),
            source_message_id: "om_src_1".into(),
            group_name: "Guest DM".into(),
            created_at: 100,
            updated_at: 100,
        })
        .unwrap();
    let owner_in_auto_dm = make_event(&feishu_pc, "group", "oc_auto_dm", "ou_owner", None, "om_7");
    assert!(!should_inject_manager_runtime_context_with_store(
        &feishu_pc,
        &owner_in_auto_dm,
        &group_store
    ));

    // 4. Weixin direct & group isolation
    let wx_pc = provider_with_scope(
        "wx-pc",
        ImProviderType::Weixin,
        Some("wx_owner"),
        ImProviderManagerSessionScope::PerConversation,
        None,
    );
    let wx_a = make_event(&wx_pc, "p2p", "wx_owner", "wx_owner", None, "m1");
    let wx_b = make_event(&wx_pc, "p2p", "wx_friend", "wx_friend", None, "m2");
    let wx_grp = make_event(&wx_pc, "group", "wx_room_1", "wx_owner", None, "m3");
    assert_eq!(
        session_key_for_provider_event(&wx_pc, &wx_a),
        "wx-pc:wx_owner"
    );
    assert_eq!(
        session_key_for_provider_event(&wx_pc, &wx_b),
        "wx-pc:wx_friend"
    );
    assert_eq!(
        session_key_for_provider_event(&wx_pc, &wx_grp),
        "im:wx-pc:group:wx_room_1"
    );

    // 5. Webhook per-event correlation isolation & Background queue priority
    let hook_pc = provider_with_scope(
        "hook-ci",
        ImProviderType::Webhook,
        None,
        ImProviderManagerSessionScope::PerConversation,
        None,
    );
    let hook_1 = make_event(&hook_pc, "event", "pr-101", "ci-bot", None, "h1");
    let hook_2 = make_event(&hook_pc, "event", "pr-102", "ci-bot", None, "h2");
    let hook_key_1 = session_key_for_provider_event(&hook_pc, &hook_1);
    let hook_key_2 = session_key_for_provider_event(&hook_pc, &hook_2);
    assert_eq!(hook_key_1, "im:hook-ci:event:github.pr:pr-101");
    assert_eq!(hook_key_2, "im:hook-ci:event:github.pr:pr-102");
    assert_eq!(
        super::super::super::event_loop::resolve_external_cli_queue_priority(
            &hook_pc,
            &hook_1,
            &hook_key_1,
            false
        ),
        ExternalCliQueuePriority::Background
    );
    assert_eq!(
        super::super::super::event_loop::resolve_external_cli_queue_priority(
            &feishu_pc,
            &p2p_topic,
            "im:feishu-pc:p2p:oc_p2p:thread:omt_topic_1",
            false
        ),
        ExternalCliQueuePriority::OwnerP2p
    );
}

#[tokio::test]
async fn workspace_peer_summary_injection_and_http_api_enforce_same_workspace_and_owner_boundaries()
{
    let dir = tempfile::tempdir().unwrap();
    let _env_guard = crate::test_env::BifrostDataDirGuard::set(dir.path());

    let shared_ws = dir.path().join("shared-manager-ws");
    let other_ws = dir.path().join("other-manager-ws");
    std::fs::create_dir_all(&shared_ws).unwrap();
    std::fs::create_dir_all(&other_ws).unwrap();
    let shared_ws_str = shared_ws.display().to_string();
    let other_ws_str = other_ws.display().to_string();

    let service = Arc::new(ImGatewayService::new(dir.path()));
    let feishu = provider_with_scope(
        "feishu-main",
        ImProviderType::Feishu,
        Some("ou_owner"),
        ImProviderManagerSessionScope::PerConversation,
        Some(&shared_ws_str),
    );
    let weixin = provider_with_scope(
        "wx-main",
        ImProviderType::Weixin,
        Some("wx_owner"),
        ImProviderManagerSessionScope::PerConversation,
        Some(&shared_ws_str),
    );
    let webhook = provider_with_scope(
        "hook-ci",
        ImProviderType::Webhook,
        None,
        ImProviderManagerSessionScope::PerConversation,
        Some(&shared_ws_str),
    );
    let other_provider = provider_with_scope(
        "feishu-other",
        ImProviderType::Feishu,
        Some("ou_owner"),
        ImProviderManagerSessionScope::PerConversation,
        Some(&other_ws_str),
    );
    service.provider_store.add(feishu.clone()).unwrap();
    service.provider_store.add(weixin.clone()).unwrap();
    service.provider_store.add(webhook.clone()).unwrap();
    service.provider_store.add(other_provider.clone()).unwrap();

    // Register auto-created non-owner DM group so we can verify 403 isolation
    service
        .group_context_store
        .save_non_owner_dm_group(&crate::im_gateway::group_context::NonOwnerDmGroupRecord {
            provider_id: "feishu-main".into(),
            chat_id: "oc_guest_dm".into(),
            requester_open_id: "ou_guest".into(),
            owner_open_id: "ou_owner".into(),
            source_message_id: "om_src_2".into(),
            group_name: "Guest DM".into(),
            created_at: 100,
            updated_at: 100,
        })
        .unwrap();

    // Before peers exist: Owner runtime context has NO Peer summary block
    let empty_ctx = render_manager_runtime_context_for_source(
        dir.path(),
        Some(9900),
        &service.manager_store,
        &feishu,
        "feishu-main:ou_owner",
        Some(("open_id", "ou_owner")),
        None,
        None,
        None,
        None,
        false,
        managed_instructions::Mode::Resume,
    )
    .unwrap();
    assert!(!empty_ctx.contains("Peers (same workspace):"));

    // Record cross-provider peer activities in shared_ws + one isolated session in other_ws
    record_peer_session_activity(
        "feishu-main:ou_owner",
        "codex",
        Some("codex"),
        &shared_ws,
        Some(&feishu),
        &ConversationScope::Direct {
            user_id: Some("ou_owner".into()),
        },
        PeerTrustLevel::Owner,
        "idle",
        Some("Check release blockers"),
        Some("All blockers cleared"),
    );
    record_peer_session_activity(
        "im:feishu-main:group:oc_dev:thread:omt_9",
        "codex",
        Some("codex"),
        &shared_ws,
        Some(&feishu),
        &ConversationScope::Thread {
            chat_id: "oc_dev".into(),
            thread_id: "omt_9".into(),
        },
        PeerTrustLevel::Owner,
        "running",
        Some("Debugging clippy failure"),
        Some("Fixed borrow checker issue"),
    );
    record_peer_session_activity(
        "wx-main:wx_owner",
        "codex",
        Some("codex"),
        &shared_ws,
        Some(&weixin),
        &ConversationScope::Direct {
            user_id: Some("wx_owner".into()),
        },
        PeerTrustLevel::Owner,
        "idle",
        Some(r#"Deploy status context_token="wx_secret_999" Bearer sk-live-secret999000111222333"#),
        Some("Deployment green"),
    );
    record_peer_session_activity(
        "im:hook-ci:event:github.pr:pr-732",
        "codex",
        Some("codex"),
        &shared_ws,
        Some(&webhook),
        &ConversationScope::Event {
            source: "github.pr".into(),
            correlation_key: "pr-732".into(),
        },
        PeerTrustLevel::Untrusted,
        "idle",
        Some("GitHub PR 732 opened"),
        Some("Triggered triage"),
    );
    record_peer_session_activity(
        "web:local-1",
        "codex",
        Some("codex"),
        &shared_ws,
        None,
        &ConversationScope::from_web_session("local-1"),
        PeerTrustLevel::Owner,
        "idle",
        Some("Drafting RFC"),
        Some("RFC outline ready"),
    );
    record_peer_session_activity(
        "feishu-other:ou_owner",
        "codex",
        Some("codex"),
        &other_ws,
        Some(&other_provider),
        &ConversationScope::Direct {
            user_id: Some("ou_owner".into()),
        },
        PeerTrustLevel::Owner,
        "idle",
        Some("Secret other workspace note"),
        Some("Should never leak"),
    );

    // 1. Owner Feishu session sees all 4 same-workspace peers (including Weixin, Webhook, WebUI) in compact [Context]
    let owner_ctx = render_manager_runtime_context_for_source(
        dir.path(),
        Some(9900),
        &service.manager_store,
        &feishu,
        "feishu-main:ou_owner",
        Some(("open_id", "ou_owner")),
        None,
        None,
        None,
        None,
        false,
        managed_instructions::Mode::Resume,
    )
    .unwrap();
    assert!(owner_ctx.contains("Peers (same workspace):"));
    assert!(owner_ctx.contains("im:feishu-main:group:oc_dev:thread:omt_9"));
    assert!(owner_ctx.contains("wx-main:wx_owner"));
    assert!(owner_ctx.contains("im:hook-ci:event:github.pr:pr-732"));
    assert!(owner_ctx.contains("web:local-1"));
    assert!(!owner_ctx.contains("feishu-other:ou_owner"));
    assert!(!owner_ctx.contains("wx_secret_999"));
    assert!(!owner_ctx.contains("sk-live-secret999000111222333"));

    // 2. Webhook session NEVER sees Owner peers in [Context]
    let webhook_ctx = render_manager_runtime_context_for_source(
        dir.path(),
        Some(9900),
        &service.manager_store,
        &webhook,
        "im:hook-ci:event:github.pr:pr-732",
        None,
        None,
        None,
        None,
        None,
        false,
        managed_instructions::Mode::Resume,
    )
    .unwrap();
    assert!(!webhook_ctx.contains("Peers (same workspace):"));
    assert!(!webhook_ctx.contains("feishu-main:ou_owner"));

    // 3. HTTP API tests: PATCH manager_session_scope + GET /peer-sessions + GET /peer-sessions/{key}/read
    let (addr, server_task) = spawn_test_server(Arc::clone(&service)).await;
    let http = reqwest::Client::new();

    // PATCH valid & invalid manager_session_scope
    let bad_patch = http
        .patch(format!(
            "http://{addr}/_bifrost/api/im-gateway/providers/feishu-main"
        ))
        .json(&json!({ "agent_config": { "manager_session_scope": "bogus" } }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_patch.status(), StatusCode::BAD_REQUEST);

    let ok_patch = http
        .patch(format!(
            "http://{addr}/_bifrost/api/im-gateway/providers/feishu-main"
        ))
        .json(&json!({ "agent_config": { "manager_session_scope": "per_conversation" } }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_patch.status(), StatusCode::OK);
    let get_resp = http
        .get(format!(
            "http://{addr}/_bifrost/api/im-gateway/providers/feishu-main"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(get_resp.status(), StatusCode::OK);
    let fetched_body: Value = get_resp.json().await.unwrap();
    assert_eq!(
        fetched_body["agent_config"]["manager_session_scope"],
        "per_conversation"
    );

    // Owner lists peers in shared workspace
    let list_resp = http
        .get(format!(
            "http://{addr}/_bifrost/api/im-gateway/manager/peer-sessions"
        ))
        .query(&[
            ("workspace", shared_ws_str.as_str()),
            ("requester_session", "feishu-main:ou_owner"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK);
    let list_json: Value = list_resp.json().await.unwrap();
    assert_eq!(
        list_json["workspaceDir"].as_str(),
        Some(normalize_workspace_dir(&shared_ws).as_str())
    );
    let peer_keys: Vec<&str> = list_json["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["sessionKey"].as_str())
        .collect();
    assert!(peer_keys.contains(&"wx-main:wx_owner"));
    assert!(peer_keys.contains(&"im:hook-ci:event:github.pr:pr-732"));
    assert!(peer_keys.contains(&"web:local-1"));
    assert!(!peer_keys.contains(&"feishu-main:ou_owner")); // self excluded
    assert!(!peer_keys.contains(&"feishu-other:ou_owner")); // other workspace excluded

    // Owner reads Weixin peer session -> succeeds & redacts context_token + bearer secret
    let encoded_wx = urlencoding::encode("wx-main:wx_owner");
    let read_resp = http
        .get(format!(
            "http://{addr}/_bifrost/api/im-gateway/manager/peer-sessions/{encoded_wx}/read"
        ))
        .query(&[
            ("tail", "10"),
            ("requester_session", "feishu-main:ou_owner"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(read_resp.status(), StatusCode::OK);
    let read_json: Value = read_resp.json().await.unwrap();
    let turns = read_json["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 2);
    let user_turn = turns[0]["content"].as_str().unwrap();
    assert!(user_turn.contains("[REDACTED]"));
    assert!(!user_turn.contains("wx_secret_999"));
    assert!(!user_turn.contains("sk-live-secret999000111222333"));

    // Security red line 1: Webhook session CANNOT list or read Owner peer sessions -> 403
    let hook_list = http
        .get(format!(
            "http://{addr}/_bifrost/api/im-gateway/manager/peer-sessions"
        ))
        .query(&[
            ("workspace", shared_ws_str.as_str()),
            ("requester_session", "im:hook-ci:event:github.pr:pr-732"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(hook_list.status(), StatusCode::FORBIDDEN);

    let encoded_owner = urlencoding::encode("feishu-main:ou_owner");
    let hook_read = http
        .get(format!(
            "http://{addr}/_bifrost/api/im-gateway/manager/peer-sessions/{encoded_owner}/read"
        ))
        .query(&[("requester_session", "im:hook-ci:event:github.pr:pr-732")])
        .send()
        .await
        .unwrap();
    assert_eq!(hook_read.status(), StatusCode::FORBIDDEN);

    // Security red line 2: Non-owner DM group requester -> 403
    let guest_dm_read = http
        .get(format!(
            "http://{addr}/_bifrost/api/im-gateway/manager/peer-sessions/{encoded_owner}/read"
        ))
        .query(&[("requester_session", "im:feishu-main:group:oc_guest_dm")])
        .send()
        .await
        .unwrap();
    assert_eq!(guest_dm_read.status(), StatusCode::FORBIDDEN);

    // Security red line 3: Cross-workspace read -> 403
    let encoded_other = urlencoding::encode("feishu-other:ou_owner");
    let cross_ws_read = http
        .get(format!(
            "http://{addr}/_bifrost/api/im-gateway/manager/peer-sessions/{encoded_other}/read"
        ))
        .query(&[("requester_session", "feishu-main:ou_owner")])
        .send()
        .await
        .unwrap();
    assert_eq!(cross_ws_read.status(), StatusCode::FORBIDDEN);

    // Unknown session -> 404
    let missing_read = http
        .get(format!(
            "http://{addr}/_bifrost/api/im-gateway/manager/peer-sessions/nonexistent%3Asess/read"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_read.status(), StatusCode::NOT_FOUND);

    // Security red line 4: owner_auth classifier marks `bifrost agent sessions` as SensitiveRead
    let classification = classify_action(&ActionClassificationInput {
        command: Some("bifrost -h 127.0.0.1 -p 9900 agent sessions read feishu-main:ou_owner --tail 10 --json".to_string()),
        ..Default::default()
    });
    assert_eq!(classification.risk_tier, RiskTier::SensitiveRead);

    server_task.abort();
}

#[tokio::test]
async fn peer_sessions_http_error_paths_provider_resolution_and_full_mode_context() {
    let dir = tempfile::tempdir().unwrap();
    let _env_guard = crate::test_env::BifrostDataDirGuard::set(dir.path());

    assert_eq!(ImProviderManagerSessionScope::Unified.as_str(), "unified");
    assert_eq!(
        ImProviderManagerSessionScope::PerConversation.as_str(),
        "per_conversation"
    );

    let ws = dir.path().join("ws-full");
    std::fs::create_dir_all(&ws).unwrap();
    let ws_str = ws.display().to_string();

    let service = Arc::new(ImGatewayService::new(dir.path()));
    let feishu = provider_with_scope(
        "feishu-full",
        ImProviderType::Feishu,
        Some("ou_owner"),
        ImProviderManagerSessionScope::PerConversation,
        Some(&ws_str),
    );
    let weixin = provider_with_scope(
        "wx-full",
        ImProviderType::Weixin,
        Some("wx_owner"),
        ImProviderManagerSessionScope::PerConversation,
        Some(&ws_str),
    );
    service.provider_store.add(feishu.clone()).unwrap();
    service.provider_store.add(weixin.clone()).unwrap();

    // Seed a live session in AgentSessionManager + persisted peer in ws
    let mut live_sess = service.agent_session_manager.take_session("web:live-peer");
    live_sess.work_dir = Some(ws_str.clone());
    live_sess.title = Some("Live Web Peer".into());
    service.agent_session_manager.return_session(live_sess);

    record_peer_session_activity(
        "wx-full:wx_owner",
        "codex",
        Some("codex"),
        &ws,
        Some(&weixin),
        &ConversationScope::Direct {
            user_id: Some("wx_owner".into()),
        },
        PeerTrustLevel::Owner,
        "idle",
        Some("Weixin hello"),
        Some("Weixin reply"),
    );

    // Full mode Manager runtime context also injects Peers block + CLI read hint
    let full_ctx = render_manager_runtime_context_for_source(
        dir.path(),
        Some(9900),
        &service.manager_store,
        &feishu,
        "feishu-full:ou_owner",
        Some(("open_id", "ou_owner")),
        None,
        None,
        None,
        None,
        false,
        managed_instructions::Mode::Full,
    )
    .unwrap();
    assert!(full_ctx.contains("Peers (same workspace):"));
    assert!(full_ctx.contains("agent sessions read <SESSION_KEY> --tail 10 --json"));

    let (addr, server_task) = spawn_test_server(Arc::clone(&service)).await;
    let http = reqwest::Client::new();

    // PATCH non-string manager_session_scope -> 400; PATCH null -> clears scope
    let non_str_patch = http
        .patch(format!(
            "http://{addr}/_bifrost/api/im-gateway/providers/feishu-full"
        ))
        .json(&json!({ "agent_config": { "manager_session_scope": 123 } }))
        .send()
        .await
        .unwrap();
    assert_eq!(non_str_patch.status(), StatusCode::BAD_REQUEST);

    let null_patch = http
        .patch(format!(
            "http://{addr}/_bifrost/api/im-gateway/providers/feishu-full"
        ))
        .json(&json!({ "agent_config": { "manager_session_scope": null } }))
        .send()
        .await
        .unwrap();
    assert_eq!(null_patch.status(), StatusCode::OK);

    // Method not allowed & 404 on peer-sessions routes
    let post_list = http
        .post(format!(
            "http://{addr}/_bifrost/api/im-gateway/manager/peer-sessions"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(post_list.status(), StatusCode::METHOD_NOT_ALLOWED);

    let post_read = http
        .post(format!(
            "http://{addr}/_bifrost/api/im-gateway/manager/peer-sessions/wx-full%3Awx_owner/read"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(post_read.status(), StatusCode::METHOD_NOT_ALLOWED);

    let unknown_sub = http
        .get(format!(
            "http://{addr}/_bifrost/api/im-gateway/manager/peer-sessions/wx-full%3Awx_owner/other"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown_sub.status(), StatusCode::NOT_FOUND);

    // Missing query params -> 400; unknown provider -> 404; unknown requester -> 404
    let no_params = http
        .get(format!(
            "http://{addr}/_bifrost/api/im-gateway/manager/peer-sessions"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(no_params.status(), StatusCode::BAD_REQUEST);

    let missing_provider = http
        .get(format!(
            "http://{addr}/_bifrost/api/im-gateway/manager/peer-sessions?provider=no-such"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_provider.status(), StatusCode::NOT_FOUND);

    let missing_req = http
        .get(format!(
            "http://{addr}/_bifrost/api/im-gateway/manager/peer-sessions?requester_session=no%3Asuch"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_req.status(), StatusCode::NOT_FOUND);

    // Resolve via ?provider=feishu-full and via ?requester_session=feishu-full:ou_owner
    let via_provider = http
        .get(format!(
            "http://{addr}/_bifrost/api/im-gateway/manager/peer-sessions?provider=feishu-full"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(via_provider.status(), StatusCode::OK);
    let vp_json: Value = via_provider.json().await.unwrap();
    let vp_keys: Vec<&str> = vp_json["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["sessionKey"].as_str())
        .collect();
    assert!(vp_keys.contains(&"wx-full:wx_owner"));
    assert!(vp_keys.contains(&"web:live-peer"));

    let via_req = http
        .get(format!(
            "http://{addr}/_bifrost/api/im-gateway/manager/peer-sessions"
        ))
        .query(&[("requester_session", "feishu-full:ou_owner")])
        .send()
        .await
        .unwrap();
    assert_eq!(via_req.status(), StatusCode::OK);

    // Worker key rejected with 400 on read
    let worker_read = http
        .get(format!(
            "http://{addr}/_bifrost/api/im-gateway/manager/peer-sessions/mgr-worker%3Afeishu-full%3Awt_1/read"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(worker_read.status(), StatusCode::BAD_REQUEST);

    // Explicit ?workspace= mismatch rejected with 403
    let other_ws = dir.path().join("other-dir");
    std::fs::create_dir_all(&other_ws).unwrap();
    let mismatch_read = http
        .get(format!(
            "http://{addr}/_bifrost/api/im-gateway/manager/peer-sessions/wx-full%3Awx_owner/read"
        ))
        .query(&[("workspace", other_ws.display().to_string())])
        .send()
        .await
        .unwrap();
    assert_eq!(mismatch_read.status(), StatusCode::FORBIDDEN);

    server_task.abort();
}

#[test]
fn legacy_provider_without_manager_session_scope_defaults_to_per_conversation_and_preserves_p2p_primary_key(
) {
    let dir = tempfile::tempdir().unwrap();
    let group_store = crate::im_gateway::ImGroupContextStore::new(dir.path());

    // Legacy config with agent_config = None
    let legacy_none = ImProviderConfig {
        id: "feishu-legacy".to_string(),
        provider_type: ImProviderType::Feishu,
        display_name: "Legacy Feishu".to_string(),
        enabled: true,
        base_url: None,
        app_id: Some("cli_legacy".to_string()),
        secret_ref: None,
        owner_open_id: Some("ou_owner".to_string()),
        owner_auth_enabled: true,
        non_owner_dm_policy: Default::default(),
        event_connection_enabled: true,
        event_types: Vec::new(),
        agent_config: None,
        group_thread_auto_follow: None,
        created_at: 1,
        updated_at: 1,
    };
    assert_eq!(
        legacy_none.effective_manager_session_scope(),
        ImProviderManagerSessionScope::PerConversation
    );
    assert!(legacy_none.is_per_conversation_manager_scope());

    // Legacy config with agent_config present but manager_session_scope omitted
    let mut legacy_omitted = legacy_none.clone();
    legacy_omitted.agent_config = Some(ImProviderAgentConfig {
        mode: Some(ImProviderAgentMode::Manager),
        manager_session_scope: None,
        ..Default::default()
    });
    assert_eq!(
        legacy_omitted.effective_manager_session_scope(),
        ImProviderManagerSessionScope::PerConversation
    );

    // Owner primary P2P direct chat keeps canonical `{provider_id}:{owner_open_id}` key so upgrade never loses history
    let p2p_direct = make_event(&legacy_none, "p2p", "oc_p2p", "ou_owner", None, "om_p2p_1");
    assert_eq!(
        session_key_for_provider_event(&legacy_none, &p2p_direct),
        "feishu-legacy:ou_owner"
    );

    // Other scopes automatically get independent concurrent Manager sessions
    let p2p_topic = make_event(
        &legacy_none,
        "p2p",
        "oc_p2p",
        "ou_owner",
        Some("omt_topic_legacy"),
        "om_p2p_2",
    );
    let grp_thread = make_event(
        &legacy_none,
        "group",
        "oc_grp_legacy",
        "ou_owner",
        Some("omt_grp_legacy"),
        "om_grp_1",
    );
    assert_eq!(
        session_key_for_provider_event(&legacy_none, &p2p_topic),
        "im:feishu-legacy:p2p:oc_p2p:thread:omt_topic_legacy"
    );
    let owner_grp_key =
        group_dispatch_session_key_with_store(&legacy_none, &grp_thread, &group_store)
            .expect("owner group session key");
    assert_eq!(
        owner_grp_key,
        "im:feishu-legacy:owner:group:oc_grp_legacy:thread:omt_grp_legacy"
    );
    assert_eq!(
        crate::im_gateway::group_context::canonical_group_session_key(&owner_grp_key),
        "im:feishu-legacy:group:oc_grp_legacy:thread:omt_grp_legacy"
    );
    assert!(crate::im_gateway::can_session_view_peers(
        &legacy_none,
        &owner_grp_key,
        true
    ));
    assert_eq!(
        crate::im_gateway::ConversationScope::infer_from_session_key(
            &owner_grp_key,
            Some(ImProviderType::Feishu)
        )
        .compact_label(),
        "thread:omt_grp_legacy"
    );
    assert!(should_inject_manager_runtime_context_with_store(
        &legacy_none,
        &p2p_topic,
        &group_store
    ));

    // Owner vs non-Owner isolation under default per_conversation with owner_auth_enabled = true:
    // 1. Same Feishu group thread -> Owner (:owner:group:) and non-Owner (:group:) NEVER share a session key or Codex thread.
    let guest_grp_thread = make_event(
        &legacy_none,
        "group",
        "oc_grp_legacy",
        "ou_guest",
        Some("omt_grp_legacy"),
        "om_grp_2",
    );
    let guest_grp_key =
        group_dispatch_session_key_with_store(&legacy_none, &guest_grp_thread, &group_store)
            .expect("guest group session key");
    assert_eq!(
        guest_grp_key,
        "im:feishu-legacy:group:oc_grp_legacy:thread:omt_grp_legacy"
    );
    assert_ne!(owner_grp_key, guest_grp_key);
    assert!(!crate::im_gateway::can_session_view_peers(
        &legacy_none,
        &guest_grp_key,
        true
    ));
    assert!(!should_inject_manager_runtime_context_with_store(
        &legacy_none,
        &guest_grp_thread,
        &group_store
    ));

    // 2. Same Feishu doc comment -> Owner and non-Owner get strictly distinct session keys.
    let owner_doc = ImEvent {
        event_id: "ev_doc_owner".to_string(),
        provider_id: legacy_none.id.clone(),
        provider_type: ImProviderType::Feishu,
        event_type: crate::im_gateway::feishu::DOC_COMMENT_NOTICE_EVENT_TYPE.to_string(),
        source: ImEventSource {
            chat_id: Some("doc:docx:tok_iso:cmt_iso".to_string()),
            chat_type: Some("doc_comment".to_string()),
            user_id: Some("ou_owner".to_string()),
            ..Default::default()
        },
        message: Some(ImEventMessage {
            doc_comment: Some(ImDocCommentContext {
                file_token: "tok_iso".to_string(),
                file_type: "docx".to_string(),
                comment_id: "cmt_iso".to_string(),
                ..Default::default()
            }),
            ..Default::default()
        }),
        received_at: 2,
        raw_digest: None,
    };
    let mut guest_doc = owner_doc.clone();
    guest_doc.event_id = "ev_doc_guest".to_string();
    guest_doc.source.user_id = Some("ou_guest".to_string());
    let owner_doc_key = session_key_for_provider_event(&legacy_none, &owner_doc);
    let guest_doc_key = session_key_for_provider_event(&legacy_none, &guest_doc);
    assert_eq!(owner_doc_key, "im:feishu-legacy:doc:tok_iso:cmt_iso");
    assert_eq!(guest_doc_key, "im:feishu-legacy:doc:docx:tok_iso:cmt_iso");
    assert_ne!(owner_doc_key, guest_doc_key);
}
