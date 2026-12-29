use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;
use crate::im_gateway::feishu::{
    FeishuApplicationScopes, FeishuCreateChatRequest, FeishuScopeItem,
};
use crate::im_gateway::types::{
    ImEventMessage, ImEventSource, ImFileAttachment, ImImageAttachment, ImProviderAgentConfig,
    ImProviderAgentMode, ImProviderConfig, ImProviderType, NonOwnerDmPolicy,
};

#[derive(Clone, Debug)]
struct RecordedHttpRequest {
    method: String,
    path: String,
    body: Value,
}

#[derive(Clone)]
struct MockFeishuServer {
    base_url: String,
    requests: Arc<Mutex<Vec<RecordedHttpRequest>>>,
    create_chat_calls: Arc<AtomicUsize>,
    _task: Arc<tokio::task::JoinHandle<()>>,
}

struct MockFeishuBehavior {
    create_chat_code: i64,
    create_chat_msg: String,
    create_chat_delay_ms: u64,
    user_display_name: Option<String>,
    include_chat_create_scope: bool,
}

impl Default for MockFeishuBehavior {
    fn default() -> Self {
        Self {
            create_chat_code: 0,
            create_chat_msg: "ok".to_string(),
            create_chat_delay_ms: 0,
            user_display_name: Some("Alice".to_string()),
            include_chat_create_scope: true,
        }
    }
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Option<(String, String, String)> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut header_end = None;
    let mut content_length = 0usize;
    loop {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if header_end.is_none() {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                let header_str = String::from_utf8_lossy(&buf[..pos]);
                for line in header_str.lines() {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            content_length = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
            }
        }
        if let Some(end) = header_end {
            if buf.len() >= end + content_length {
                break;
            }
        }
    }
    let end = header_end?;
    let head = String::from_utf8_lossy(&buf[..end]).to_string();
    let first_line = head.lines().next()?;
    let mut parts = first_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let body_bytes = &buf[end..buf.len().min(end + content_length)];
    let body = String::from_utf8_lossy(body_bytes).to_string();
    Some((method, path, body))
}

async fn spawn_mock_feishu_server(behavior: MockFeishuBehavior) -> MockFeishuServer {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let create_chat_calls = Arc::new(AtomicUsize::new(0));
    let msg_seq = Arc::new(AtomicUsize::new(0));
    let behavior = Arc::new(behavior);

    let reqs_bg = Arc::clone(&requests);
    let create_bg = Arc::clone(&create_chat_calls);
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let reqs = Arc::clone(&reqs_bg);
            let creates = Arc::clone(&create_bg);
            let seq = Arc::clone(&msg_seq);
            let behavior = Arc::clone(&behavior);
            tokio::spawn(async move {
                let Some((method, path, raw_body)) = read_http_request(&mut stream).await else {
                    return;
                };
                let parsed_body: Value = serde_json::from_str(&raw_body).unwrap_or(Value::Null);
                reqs.lock().push(RecordedHttpRequest {
                    method: method.clone(),
                    path: path.clone(),
                    body: parsed_body.clone(),
                });

                let (status, resp_json) = if path.contains("/auth/v3/tenant_access_token/internal")
                {
                    (
                        "200 OK",
                        json!({"code": 0, "tenant_access_token": "tok_test", "expire": 7200}),
                    )
                } else if method == "GET" && path.contains("/contact/v3/users/") {
                    match behavior.user_display_name.as_deref() {
                        Some(name) => (
                            "200 OK",
                            json!({"code": 0, "data": {"user": {"name": name}}}),
                        ),
                        None => (
                            "200 OK",
                            json!({"code": 99991672, "msg": "missing contact scope"}),
                        ),
                    }
                } else if method == "POST" && path.contains("/im/v1/chats") {
                    if behavior.create_chat_delay_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(behavior.create_chat_delay_ms))
                            .await;
                    }
                    let idx = creates.fetch_add(1, Ordering::SeqCst) + 1;
                    if behavior.create_chat_code == 0 {
                        let name = parsed_body
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("协作任务");
                        (
                            "200 OK",
                            json!({
                                "code": 0,
                                "data": {
                                    "chat_id": format!("oc_auto_{idx}"),
                                    "name": name
                                }
                            }),
                        )
                    } else {
                        (
                            "200 OK",
                            json!({
                                "code": behavior.create_chat_code,
                                "msg": behavior.create_chat_msg
                            }),
                        )
                    }
                } else if method == "GET" && path.contains("/application/v6/scopes") {
                    let mut scopes = vec![json!({
                        "scope_name": "im:message.group_msg",
                        "grant_status": 1,
                        "scope_type": "tenant"
                    })];
                    if behavior.include_chat_create_scope {
                        scopes.push(json!({
                            "scope_name": "im:chat:create",
                            "grant_status": 1,
                            "scope_type": "tenant"
                        }));
                    } else {
                        scopes.push(json!({
                            "scope_name": "im:chat:create",
                            "grant_status": 2,
                            "scope_type": "tenant"
                        }));
                    }
                    (
                        "200 OK",
                        json!({"code": 0, "data": {"scopes": scopes, "has_more": false}}),
                    )
                } else if method == "POST" && path.contains("/im/v1/messages") {
                    let n = seq.fetch_add(1, Ordering::SeqCst) + 1;
                    (
                        "200 OK",
                        json!({"code": 0, "data": {"message_id": format!("om_sent_{n}")}}),
                    )
                } else {
                    ("200 OK", json!({"code": 0, "data": {}}))
                };

                let payload = resp_json.to_string();
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nx-tt-logid: req-test-123\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    MockFeishuServer {
        base_url: format!("http://127.0.0.1:{}/open-apis", addr.port()),
        requests,
        create_chat_calls,
        _task: Arc::new(task),
    }
}

fn feishu_provider(
    base_url: &str,
    owner_open_id: Option<&str>,
    policy: NonOwnerDmPolicy,
    mode: ImProviderAgentMode,
) -> ImProviderConfig {
    ImProviderConfig {
        id: "feishu-dm-test".to_string(),
        provider_type: ImProviderType::Feishu,
        display_name: "Feishu DM Test".to_string(),
        enabled: true,
        base_url: Some(base_url.to_string()),
        app_id: Some("cli_dm_test".to_string()),
        secret_ref: Some("sec_dm_test".to_string()),
        owner_open_id: owner_open_id.map(str::to_string),
        owner_auth_enabled: true,
        non_owner_dm_policy: policy,
        event_connection_enabled: true,
        event_types: vec!["message.receive".to_string()],
        agent_config: Some(ImProviderAgentConfig {
            mode: Some(mode),
            ..Default::default()
        }),
        group_thread_auto_follow: None,
        created_at: 1,
        updated_at: 1,
    }
}

fn p2p_event(
    event_id: &str,
    message_id: &str,
    sender_open_id: Option<&str>,
    user_name: Option<&str>,
    text: &str,
) -> ImEvent {
    ImEvent {
        event_id: event_id.to_string(),
        provider_id: "feishu-dm-test".to_string(),
        provider_type: ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: ImEventSource {
            chat_id: Some("oc_p2p_guest".to_string()),
            chat_type: Some("p2p".to_string()),
            user_id: sender_open_id.map(str::to_string),
            user_name: user_name.map(str::to_string),
            message_id: Some(message_id.to_string()),
            ..Default::default()
        },
        message: Some(ImEventMessage {
            text: text.to_string(),
            raw_type: Some("text".to_string()),
            ..Default::default()
        }),
        received_at: now_ms(),
        raw_digest: None,
    }
}

#[test]
fn non_owner_dm_policy_serde_defaults_to_deny_and_roundtrips() {
    assert_eq!(NonOwnerDmPolicy::default(), NonOwnerDmPolicy::Deny);
    assert_eq!(NonOwnerDmPolicy::Deny.as_str(), "deny");
    assert_eq!(NonOwnerDmPolicy::Allow.as_str(), "allow");
    assert_eq!(NonOwnerDmPolicy::CreateGroup.as_str(), "create_group");
    assert_eq!(
        NonOwnerDmPolicy::parse("DENY"),
        Some(NonOwnerDmPolicy::Deny)
    );
    assert_eq!(
        NonOwnerDmPolicy::parse(" allow "),
        Some(NonOwnerDmPolicy::Allow)
    );
    assert_eq!(
        NonOwnerDmPolicy::parse("create_group"),
        Some(NonOwnerDmPolicy::CreateGroup)
    );
    assert_eq!(NonOwnerDmPolicy::parse("unknown"), None);

    // Legacy config without `non_owner_dm_policy` defaults strictly to `deny`.
    let legacy = json!({
        "id": "feishu-legacy",
        "provider_type": "feishu",
        "display_name": "Legacy",
        "enabled": true,
        "owner_open_id": "ou_owner"
    });
    let parsed: ImProviderConfig = serde_json::from_value(legacy).unwrap();
    assert_eq!(
        parsed.effective_non_owner_dm_policy(),
        NonOwnerDmPolicy::Deny
    );

    let explicit = json!({
        "id": "feishu-cg",
        "provider_type": "feishu",
        "display_name": "CG",
        "enabled": true,
        "owner_open_id": "ou_owner",
        "non_owner_dm_policy": "create_group"
    });
    let parsed_cg: ImProviderConfig = serde_json::from_value(explicit).unwrap();
    assert_eq!(
        parsed_cg.effective_non_owner_dm_policy(),
        NonOwnerDmPolicy::CreateGroup
    );
}

#[test]
fn helper_formatting_handles_short_long_names_and_attachments() {
    assert_eq!(abbreviate_open_id("ou_short"), "ou_short");
    assert_eq!(abbreviate_open_id("ou_1234567890abcdef"), "ou_123…cdef");
    assert_eq!(build_auto_group_name("Alice"), "协作任务 · Alice");
    assert_eq!(build_auto_group_name("  \n\t "), "协作任务 · 成员");
    let long_name = "长".repeat(80);
    let built = build_auto_group_name(&long_name);
    assert!(built.chars().count() <= 60);
    assert!(built.ends_with('…'));

    let scopes_granted = FeishuApplicationScopes {
        granted: vec![FeishuScopeItem {
            scope_name: "im:chat:create".to_string(),
            grant_status: 1,
            scope_type: Some("tenant".to_string()),
        }],
        ungranted: vec![],
    };
    assert!(scopes_granted.has_chat_create_scope());
    let scopes_broad = FeishuApplicationScopes {
        granted: vec![FeishuScopeItem {
            scope_name: "im:chat".to_string(),
            grant_status: 1,
            scope_type: Some("tenant".to_string()),
        }],
        ungranted: vec![],
    };
    assert!(scopes_broad.has_chat_create_scope());
    let scopes_missing = FeishuApplicationScopes::default();
    assert!(!scopes_missing.has_chat_create_scope());
}

#[tokio::test]
async fn owner_dm_and_group_chat_always_pass_through_under_all_policies() {
    let server = spawn_mock_feishu_server(MockFeishuBehavior::default()).await;
    let temp = tempfile::tempdir().unwrap();
    let service = ImGatewayService::new(temp.path());
    let client = ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));
    let locks = NonOwnerDmLocks::default();

    for policy in [
        NonOwnerDmPolicy::Deny,
        NonOwnerDmPolicy::Allow,
        NonOwnerDmPolicy::CreateGroup,
    ] {
        let provider = feishu_provider(
            &server.base_url,
            Some("ou_owner"),
            policy,
            ImProviderAgentMode::Manager,
        );
        let ctx = NonOwnerDmRoutingContext {
            client: &client,
            provider: &provider,
            group_context_store: &service.group_context_store,
            feishu_group_permission_store: &service.feishu_group_permission_store,
            message_log_store: &service.message_log_store,
            locks: &locks,
            burst_reuse_window_ms: AUTO_GROUP_BURST_REUSE_WINDOW_MS,
        };
        let mut owner_ev = p2p_event("ev_own", "om_own", Some("ou_owner"), Some("Owner"), "hi");
        assert_eq!(
            handle_non_owner_dm_policy(&ctx, &mut owner_ev).await,
            NonOwnerDmOutcome::PassThrough
        );
        assert_eq!(owner_ev.source.chat_type.as_deref(), Some("p2p"));

        let mut group_ev = p2p_event("ev_grp", "om_grp", Some("ou_alice"), Some("Alice"), "hi");
        group_ev.source.chat_type = Some("group".to_string());
        group_ev.source.chat_id = Some("oc_existing_group".to_string());
        assert_eq!(
            handle_non_owner_dm_policy(&ctx, &mut group_ev).await,
            NonOwnerDmOutcome::PassThrough
        );
    }
    assert_eq!(server.create_chat_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn deny_policy_blocks_non_owner_dm_with_polite_reply_and_preserves_unbound_setup() {
    let server = spawn_mock_feishu_server(MockFeishuBehavior::default()).await;
    let temp = tempfile::tempdir().unwrap();
    let service = ImGatewayService::new(temp.path());
    let client = ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));
    let locks = NonOwnerDmLocks::default();

    // 1. With owner configured -> deny blocks & replies politely
    let provider = feishu_provider(
        &server.base_url,
        Some("ou_owner"),
        NonOwnerDmPolicy::Deny,
        ImProviderAgentMode::Manager,
    );
    let ctx = NonOwnerDmRoutingContext {
        client: &client,
        provider: &provider,
        group_context_store: &service.group_context_store,
        feishu_group_permission_store: &service.feishu_group_permission_store,
        message_log_store: &service.message_log_store,
        locks: &locks,
        burst_reuse_window_ms: AUTO_GROUP_BURST_REUSE_WINDOW_MS,
    };
    let mut guest_ev = p2p_event(
        "ev_deny_1",
        "om_deny_1",
        Some("ou_alice"),
        Some("Alice"),
        "帮我看下服务器",
    );
    assert_eq!(
        handle_non_owner_dm_policy(&ctx, &mut guest_ev).await,
        NonOwnerDmOutcome::Blocked
    );
    assert_eq!(server.create_chat_calls.load(Ordering::SeqCst), 0);
    let logs = service.message_log_store.list_by_provider(&provider.id);
    assert!(logs
        .iter()
        .any(|l| l.event_id.as_deref() == Some("ev_deny_1")
            && l.status == MessageStatus::Rejected
            && l.error
                .as_deref()
                .is_some_and(|e| e.contains("non_owner_dm_policy=deny"))));
    assert!(logs
        .iter()
        .any(|l| l.direction == MessageDirection::Outbound
            && l.content
                .as_deref()
                .is_some_and(|c| c.contains("仅限管理员私聊"))));

    // 2. When owner_open_id is unset during initial binding -> deny does not break first-time setup
    let unbound = feishu_provider(
        &server.base_url,
        None,
        NonOwnerDmPolicy::Deny,
        ImProviderAgentMode::Manager,
    );
    let unbound_ctx = NonOwnerDmRoutingContext {
        provider: &unbound,
        ..ctx
    };
    let mut init_ev = p2p_event("ev_init_1", "om_init_1", Some("ou_first"), None, "hello");
    assert_eq!(
        handle_non_owner_dm_policy(&unbound_ctx, &mut init_ev).await,
        NonOwnerDmOutcome::PassThrough
    );
}

#[tokio::test]
async fn allow_policy_passes_non_owner_dm_but_isolates_from_owner_primary_manager_session() {
    let server = spawn_mock_feishu_server(MockFeishuBehavior::default()).await;
    let temp = tempfile::tempdir().unwrap();
    let service = ImGatewayService::new(temp.path());
    let client = ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));
    let locks = NonOwnerDmLocks::default();

    let provider = feishu_provider(
        &server.base_url,
        Some("ou_owner"),
        NonOwnerDmPolicy::Allow,
        ImProviderAgentMode::Manager,
    );
    let ctx = NonOwnerDmRoutingContext {
        client: &client,
        provider: &provider,
        group_context_store: &service.group_context_store,
        feishu_group_permission_store: &service.feishu_group_permission_store,
        message_log_store: &service.message_log_store,
        locks: &locks,
        burst_reuse_window_ms: AUTO_GROUP_BURST_REUSE_WINDOW_MS,
    };
    let mut guest_ev = p2p_event("ev_allow_1", "om_allow_1", Some("ou_alice"), None, "hi");
    assert_eq!(
        handle_non_owner_dm_policy(&ctx, &mut guest_ev).await,
        NonOwnerDmOutcome::PassThrough
    );
    // Non-owner P2P must NEVER route into Owner's primary Manager session!
    assert!(!should_route_to_primary_manager_session(
        &provider, &guest_ev
    ));
    assert!(!should_inject_manager_runtime_context(&provider, &guest_ev));
    let guest_session = session_key_for_provider_event(&provider, &guest_ev);
    let owner_session = manager_primary_session_key(&provider, None);
    assert_ne!(guest_session, owner_session);
    assert!(guest_session.contains("ou_alice"));
    assert!(crate::im_gateway::owner_auth::requires_owner_authorization_gate(&provider, &guest_ev));
}

#[tokio::test]
async fn create_group_fails_closed_when_owner_missing_sender_missing_or_api_fails() {
    let temp = tempfile::tempdir().unwrap();
    let service = ImGatewayService::new(temp.path());
    let client = ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));
    let locks = NonOwnerDmLocks::default();

    // Case 1: owner_open_id unset -> fail-closed
    let ok_server = spawn_mock_feishu_server(MockFeishuBehavior::default()).await;
    let missing_owner = feishu_provider(
        &ok_server.base_url,
        None,
        NonOwnerDmPolicy::CreateGroup,
        ImProviderAgentMode::Manager,
    );
    let ctx_missing_owner = NonOwnerDmRoutingContext {
        client: &client,
        provider: &missing_owner,
        group_context_store: &service.group_context_store,
        feishu_group_permission_store: &service.feishu_group_permission_store,
        message_log_store: &service.message_log_store,
        locks: &locks,
        burst_reuse_window_ms: AUTO_GROUP_BURST_REUSE_WINDOW_MS,
    };
    let mut ev1 = p2p_event("ev_fc_owner", "om_fc_owner", Some("ou_alice"), None, "task");
    assert_eq!(
        handle_non_owner_dm_policy(&ctx_missing_owner, &mut ev1).await,
        NonOwnerDmOutcome::Blocked
    );
    assert_eq!(ok_server.create_chat_calls.load(Ordering::SeqCst), 0);
    assert!(service
        .message_log_store
        .list_by_provider(&missing_owner.id)
        .iter()
        .any(|l| l.event_id.as_deref() == Some("ev_fc_owner")
            && l.status == MessageStatus::Rejected
            && l.error
                .as_deref()
                .is_some_and(|e| e.contains("owner_open_id"))));

    // Case 2: sender open_id missing -> fail-closed
    let with_owner = feishu_provider(
        &ok_server.base_url,
        Some("ou_owner"),
        NonOwnerDmPolicy::CreateGroup,
        ImProviderAgentMode::Manager,
    );
    let ctx_with_owner = NonOwnerDmRoutingContext {
        provider: &with_owner,
        ..ctx_missing_owner
    };
    let mut ev2 = p2p_event("ev_fc_sender", "om_fc_sender", None, None, "task");
    assert_eq!(
        handle_non_owner_dm_policy(&ctx_with_owner, &mut ev2).await,
        NonOwnerDmOutcome::Blocked
    );
    assert_eq!(ok_server.create_chat_calls.load(Ordering::SeqCst), 0);

    // Case 3: Feishu create_chat returns missing-scope error (99991672) -> fail-closed
    let err_server = spawn_mock_feishu_server(MockFeishuBehavior {
        create_chat_code: 99991672,
        create_chat_msg: "Access denied. Missing im:chat:create scope".to_string(),
        ..Default::default()
    })
    .await;
    let err_provider = feishu_provider(
        &err_server.base_url,
        Some("ou_owner"),
        NonOwnerDmPolicy::CreateGroup,
        ImProviderAgentMode::Manager,
    );
    let ctx_err = NonOwnerDmRoutingContext {
        provider: &err_provider,
        ..ctx_with_owner
    };
    let mut ev3 = p2p_event(
        "ev_fc_api",
        "om_fc_api",
        Some("ou_alice"),
        Some("Alice"),
        "help me",
    );
    assert_eq!(
        handle_non_owner_dm_policy(&ctx_err, &mut ev3).await,
        NonOwnerDmOutcome::Blocked
    );
    assert_eq!(err_server.create_chat_calls.load(Ordering::SeqCst), 1);
    assert_eq!(ev3.source.chat_type.as_deref(), Some("p2p"));
    let logs = service.message_log_store.list_by_provider(&err_provider.id);
    assert!(logs
        .iter()
        .any(|l| l.event_id.as_deref() == Some("ev_fc_api")
            && l.status == MessageStatus::Rejected
            && l.error
                .as_deref()
                .is_some_and(|e| e.contains("im:chat:create"))));
    assert!(logs
        .iter()
        .any(|l| l.direction == MessageDirection::Outbound
            && l.content
                .as_deref()
                .is_some_and(|c| c.contains("im:chat") && c.contains("自动建群失败"))));
}

#[tokio::test]
async fn create_group_creates_isolated_private_group_sends_handoff_and_preserves_attachments() {
    let server = spawn_mock_feishu_server(MockFeishuBehavior {
        user_display_name: Some("Alice Zhang".to_string()),
        ..Default::default()
    })
    .await;
    let temp = tempfile::tempdir().unwrap();
    let service = ImGatewayService::new(temp.path());
    let client = ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));
    let locks = NonOwnerDmLocks::default();

    let provider = feishu_provider(
        &server.base_url,
        Some("ou_owner"),
        NonOwnerDmPolicy::CreateGroup,
        ImProviderAgentMode::Manager,
    );
    let ctx = NonOwnerDmRoutingContext {
        client: &client,
        provider: &provider,
        group_context_store: &service.group_context_store,
        feishu_group_permission_store: &service.feishu_group_permission_store,
        message_log_store: &service.message_log_store,
        locks: &locks,
        burst_reuse_window_ms: AUTO_GROUP_BURST_REUSE_WINDOW_MS,
    };

    let mut ev = p2p_event(
        "ev_cg_1",
        "om_cg_1",
        Some("ou_alice_long_open_id"),
        None,
        "请帮我排查线上支付超时问题",
    );
    ev.message.as_mut().unwrap().images.push(ImImageAttachment {
        file_key: "img_v3_1".to_string(),
        source_message_id: Some("om_cg_1".to_string()),
        source: Default::default(),
        mime_type: Some("image/png".to_string()),
        data_base64: None,
        download_url: None,
        encrypted_query_param: None,
        aes_key: None,
    });
    ev.message.as_mut().unwrap().files.push(ImFileAttachment {
        file_key: "file_v3_1".to_string(),
        source_message_id: Some("om_cg_1".to_string()),
        name: Some("trace.log".to_string()),
        mime_type: Some("text/plain".to_string()),
        size_bytes: Some(128),
        data_base64: None,
        download_url: None,
        media_kind: Default::default(),
        duration_ms: None,
        encrypted_query_param: None,
        aes_key: None,
        codec: None,
        transcript: None,
    });

    let outcome = handle_non_owner_dm_policy(&ctx, &mut ev).await;
    let NonOwnerDmOutcome::RoutedToAutoGroup {
        chat_id,
        group_name,
        reused_existing,
        opening_message_id,
    } = outcome
    else {
        panic!("expected RoutedToAutoGroup, got {outcome:?}");
    };
    assert_eq!(chat_id, "oc_auto_1");
    assert_eq!(group_name, "协作任务 · Alice Zhang");
    assert!(!reused_existing);
    assert!(opening_message_id.is_some());

    // Verify Feishu create_chat request payload
    let reqs = server.requests.lock().clone();
    let create_req = reqs
        .iter()
        .find(|r| r.method == "POST" && r.path.contains("/im/v1/chats"))
        .expect("create_chat request recorded");
    assert!(create_req.path.contains("user_id_type=open_id"));
    assert!(create_req.path.contains("set_bot_manager=true"));
    assert_eq!(create_req.body["chat_mode"], "group");
    assert_eq!(create_req.body["chat_type"], "private");
    assert_eq!(create_req.body["owner_id"], "ou_owner");
    assert_eq!(
        create_req.body["user_id_list"],
        json!(["ou_owner", "ou_alice_long_open_id"])
    );
    assert_eq!(create_req.body["name"], "协作任务 · Alice Zhang");

    // Verify opening message in new group AND P2P redirect guidance
    let group_opening = reqs
        .iter()
        .find(|r| {
            r.method == "POST"
                && r.path.contains("/im/v1/messages")
                && r.body["receive_id"] == "oc_auto_1"
        })
        .expect("opening message sent to new group");
    let opening_content = group_opening.body["content"].as_str().unwrap_or("");
    assert!(opening_content.contains("ou_alice_long_open_id"));
    assert!(opening_content.contains("ou_owner"));
    assert!(opening_content.contains("线上支付超时问题"));

    let p2p_reply = reqs
        .iter()
        .find(|r| r.method == "POST" && r.path.contains("/im/v1/messages/om_cg_1/reply"))
        .expect("guidance reply sent in original P2P chat");
    let p2p_content = p2p_reply.body["content"].as_str().unwrap_or("");
    assert!(p2p_content.contains("协作任务 · Alice Zhang"));
    assert!(p2p_content.contains("隐私保护"));

    // Verify rewritten event targets the new group, preserves attachments, clears P2P message_id
    assert_eq!(ev.source.chat_type.as_deref(), Some("group"));
    assert_eq!(ev.source.chat_id.as_deref(), Some("oc_auto_1"));
    assert_eq!(ev.source.message_id, None);
    assert_eq!(ev.source.user_id.as_deref(), Some("ou_alice_long_open_id"));
    assert_eq!(ev.source.user_name.as_deref(), Some("Alice Zhang"));
    assert!(is_non_owner_dm_auto_group_event(&ev));
    assert_eq!(ev.message.as_ref().unwrap().images.len(), 1);
    assert_eq!(ev.message.as_ref().unwrap().files.len(), 1);

    // Verify auto-allowed in feishu_group_permission_store
    let perm_key = service
        .feishu_group_permission_store
        .legacy_check_key(&provider.id, "oc_auto_1");
    assert!(service
        .feishu_group_permission_store
        .is_complete(&perm_key)
        .unwrap());

    // Verify strict session isolation (for BOTH non-owner AND Owner follow-ups in this group!)
    assert!(service
        .group_context_store
        .is_non_owner_dm_group(&provider.id, "oc_auto_1"));
    assert!(!should_route_to_primary_manager_session_with_store(
        &provider,
        &ev,
        &service.group_context_store
    ));
    assert!(!should_inject_manager_runtime_context_with_store(
        &provider,
        &ev,
        &service.group_context_store
    ));
    let mut owner_followup = ev.clone();
    owner_followup.source.user_id = Some("ou_owner".to_string());
    assert!(!should_route_to_primary_manager_session_with_store(
        &provider,
        &owner_followup,
        &service.group_context_store
    ));
    assert!(!should_inject_manager_runtime_context_with_store(
        &provider,
        &owner_followup,
        &service.group_context_store
    ));

    // Verify auto-group dispatch produces isolated group session & attributed prompt without @bot
    let dispatch =
        prepare_auto_group_inbound_dispatch(&provider, &ev, &service.group_context_store);
    assert_eq!(
        dispatch.session_key,
        format!("im:{}:group:oc_auto_1", provider.id)
    );
    assert_ne!(
        dispatch.session_key,
        manager_primary_session_key(&provider, None)
    );
    assert!(dispatch.message_text.contains("协作任务 · Alice Zhang"));
    assert!(dispatch.message_text.contains("请帮我排查线上支付超时问题"));
    assert!(crate::im_gateway::owner_auth::requires_owner_authorization_gate(&provider, &ev));
}

#[tokio::test]
async fn create_group_deduplicates_concurrent_burst_and_creates_fresh_group_after_window() {
    let server = spawn_mock_feishu_server(MockFeishuBehavior {
        create_chat_delay_ms: 80,
        user_display_name: None, // also verifies open_id fallback naming
        ..Default::default()
    })
    .await;
    let temp = tempfile::tempdir().unwrap();
    let service = ImGatewayService::new(temp.path());
    let client = Arc::new(ImProviderClient::Feishu(Arc::clone(
        service.connection_manager.feishu_provider(),
    )));
    let locks = Arc::new(NonOwnerDmLocks::default());
    let provider = feishu_provider(
        &server.base_url,
        Some("ou_owner"),
        NonOwnerDmPolicy::CreateGroup,
        ImProviderAgentMode::Manager,
    );

    let run_one = |ev_id: &'static str, msg_id: &'static str, text: &'static str| {
        let client = Arc::clone(&client);
        let provider = provider.clone();
        let gc = Arc::clone(&service.group_context_store);
        let perm = Arc::clone(&service.feishu_group_permission_store);
        let log = Arc::clone(&service.message_log_store);
        let locks = Arc::clone(&locks);
        tokio::spawn(async move {
            let ctx = NonOwnerDmRoutingContext {
                client: &client,
                provider: &provider,
                group_context_store: &gc,
                feishu_group_permission_store: &perm,
                message_log_store: &log,
                locks: &locks,
                burst_reuse_window_ms: AUTO_GROUP_BURST_REUSE_WINDOW_MS,
            };
            let mut ev = p2p_event(ev_id, msg_id, Some("ou_bob_1234567890"), None, text);
            handle_non_owner_dm_policy(&ctx, &mut ev).await
        })
    };

    let (o1, o2) = tokio::join!(
        run_one("ev_burst_1", "om_burst_1", "第一条消息"),
        run_one("ev_burst_2", "om_burst_2", "第二条补充消息")
    );
    let o1 = o1.unwrap();
    let o2 = o2.unwrap();
    assert_eq!(server.create_chat_calls.load(Ordering::SeqCst), 1);

    let (c1, r1, n1) = match o1 {
        NonOwnerDmOutcome::RoutedToAutoGroup {
            chat_id,
            reused_existing,
            group_name,
            ..
        } => (chat_id, reused_existing, group_name),
        other => panic!("unexpected o1: {other:?}"),
    };
    let (c2, r2) = match o2 {
        NonOwnerDmOutcome::RoutedToAutoGroup {
            chat_id,
            reused_existing,
            ..
        } => (chat_id, reused_existing),
        other => panic!("unexpected o2: {other:?}"),
    };
    assert_eq!(c1, c2);
    assert_ne!(r1, r2, "exactly one call creates and the other reuses");
    assert_eq!(n1, "协作任务 · ou_bob…7890");

    // Exact message replay always reuses even when burst_reuse_window_ms == 0
    let ctx_zero_window = NonOwnerDmRoutingContext {
        client: &client,
        provider: &provider,
        group_context_store: &service.group_context_store,
        feishu_group_permission_store: &service.feishu_group_permission_store,
        message_log_store: &service.message_log_store,
        locks: &locks,
        burst_reuse_window_ms: 0,
    };
    let mut replay_ev = p2p_event(
        "ev_burst_1_replay",
        "om_burst_1",
        Some("ou_bob_1234567890"),
        None,
        "第一条消息",
    );
    match handle_non_owner_dm_policy(&ctx_zero_window, &mut replay_ev).await {
        NonOwnerDmOutcome::RoutedToAutoGroup {
            chat_id,
            reused_existing,
            ..
        } => {
            assert_eq!(chat_id, c1);
            assert!(reused_existing);
        }
        other => panic!("expected replay reuse, got {other:?}"),
    }
    assert_eq!(server.create_chat_calls.load(Ordering::SeqCst), 1);

    // Outside burst window with a new message -> creates a fresh isolated group for new task
    tokio::time::sleep(Duration::from_millis(5)).await;
    let mut new_task_ev = p2p_event(
        "ev_new_task",
        "om_new_task",
        Some("ou_bob_1234567890"),
        None,
        "全新的任务",
    );
    // Make existing record older than window
    service
        .group_context_store
        .touch_non_owner_dm_group(&provider.id, &c1, 1)
        .unwrap();
    match handle_non_owner_dm_policy(&ctx_zero_window, &mut new_task_ev).await {
        NonOwnerDmOutcome::RoutedToAutoGroup {
            chat_id,
            reused_existing,
            ..
        } => {
            assert_ne!(chat_id, c1);
            assert!(!reused_existing);
        }
        other => panic!("expected fresh group, got {other:?}"),
    }
    assert_eq!(server.create_chat_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn event_loop_create_group_auto_routes_task_and_suppresses_bot_joined_noise() {
    let server = spawn_mock_feishu_server(MockFeishuBehavior {
        user_display_name: Some("Bob".to_string()),
        ..Default::default()
    })
    .await;
    let temp = tempfile::tempdir().unwrap();
    let service = ImGatewayService::new(temp.path());
    let provider = feishu_provider(
        &server.base_url,
        Some("ou_owner"),
        NonOwnerDmPolicy::CreateGroup,
        ImProviderAgentMode::Manager,
    );

    // Disable agent so a deterministic slash/status or route path can run cleanly
    // OR use `/status` which works deterministically in-process without LLM!
    let mut agent_cfg = service.agent_config_store.load();
    agent_cfg.enabled = true;
    service.agent_config_store.save(&agent_cfg).unwrap();

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let client = ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));
    let loop_task = tokio::spawn(run_event_loop_with_options(
        rx,
        client,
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
            owner_approval: Some(Arc::clone(&service.owner_approval_coordinator)),
            thread_triage_evaluator: None,
        },
    ));

    // Send a non-owner DM with `/help` so the agent command executes deterministically inside the new group!
    let ev = p2p_event(
        "ev_loop_cg_1",
        "om_loop_cg_1",
        Some("ou_bob"),
        None,
        "/help",
    );
    tx.send(ev).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !service
        .group_context_store
        .is_non_owner_dm_group(&provider.id, "oc_auto_1")
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Also simulate Feishu's async BOT_JOINED and GROUP_MEMBER_ADDED events for the auto-created group
    let bot_joined = ImEvent {
        event_id: "ev_bot_joined_auto".to_string(),
        provider_id: provider.id.clone(),
        provider_type: ImProviderType::Feishu,
        event_type: crate::im_gateway::feishu_group_permission::BOT_JOINED_EVENT_TYPE.to_string(),
        source: ImEventSource {
            chat_id: Some("oc_auto_1".to_string()),
            chat_type: Some("group".to_string()),
            ..Default::default()
        },
        message: None,
        received_at: now_ms(),
        raw_digest: None,
    };
    let member_added = ImEvent {
        event_id: "ev_member_added_auto".to_string(),
        provider_id: provider.id.clone(),
        provider_type: ImProviderType::Feishu,
        event_type: crate::im_gateway::feishu::GROUP_MEMBER_ADDED_EVENT_TYPE.to_string(),
        source: ImEventSource {
            chat_id: Some("oc_auto_1".to_string()),
            chat_type: Some("group".to_string()),
            user_id: Some("ou_bob".to_string()),
            ..Default::default()
        },
        message: None,
        received_at: now_ms(),
        raw_digest: None,
    };
    tx.send(bot_joined).unwrap();
    tx.send(member_added).unwrap();
    drop(tx);
    let _ = tokio::time::timeout(Duration::from_secs(5), loop_task).await;

    assert_eq!(server.create_chat_calls.load(Ordering::SeqCst), 1);
    let reqs = server.requests.lock().clone();
    // Should have sent BOTH the opening message AND the `/help` task reply to `oc_auto_1`!
    let group_messages: Vec<&RecordedHttpRequest> = reqs
        .iter()
        .filter(|r| {
            r.method == "POST"
                && ((r.path.contains("/im/v1/messages") && r.body["receive_id"] == "oc_auto_1")
                    || (r.path.contains("/ephemeral/v1/send") && r.body["chat_id"] == "oc_auto_1"))
        })
        .collect();
    assert!(
        group_messages.len() >= 2,
        "expected opening message + task reply inside oc_auto_1, got {}",
        group_messages.len()
    );
    // BOT_JOINED should NOT have triggered /application/v6/scopes check or onboarding card
    assert!(!reqs
        .iter()
        .any(|r| r.path.contains("/application/v6/scopes")));
}

#[tokio::test]
async fn admin_api_validates_and_persists_non_owner_dm_policy_and_scopes_diagnostics() {
    let _loopback_guard = crate::handlers::im_gateway::tests::EnvVarGuard::set(
        "BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL",
        "1",
    );
    let server = spawn_mock_feishu_server(MockFeishuBehavior {
        include_chat_create_scope: false,
        ..Default::default()
    })
    .await;
    let temp = tempfile::tempdir().unwrap();
    let service = Arc::new(ImGatewayService::new(temp.path()));
    let api_base = crate::handlers::im_gateway::owner_approval_tests::start_im_gateway_test_server(
        Arc::clone(&service),
    )
    .await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. POST /providers omitting non_owner_dm_policy -> defaults to "deny"
    let create_resp = http
        .post(format!("{api_base}/_bifrost/api/im-gateway/providers"))
        .json(&json!({
            "id": "feishu-api-dm",
            "provider_type": "feishu",
            "display_name": "Feishu API DM",
            "enabled": true,
            "base_url": server.base_url,
            "app_id": "cli_api_dm",
            "app_secret": "sec_api_dm",
            "owner_open_id": "ou_owner"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(create_resp.status(), StatusCode::OK);

    let got: Value = http
        .get(format!(
            "{api_base}/_bifrost/api/im-gateway/providers/feishu-api-dm"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(got["non_owner_dm_policy"], "deny");

    // 2. PATCH with invalid value -> 400 Bad Request
    let bad_str = http
        .patch(format!(
            "{api_base}/_bifrost/api/im-gateway/providers/feishu-api-dm"
        ))
        .json(&json!({"non_owner_dm_policy": "invalid_mode"}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_str.status(), StatusCode::BAD_REQUEST);

    let bad_type = http
        .patch(format!(
            "{api_base}/_bifrost/api/im-gateway/providers/feishu-api-dm"
        ))
        .json(&json!({"non_owner_dm_policy": 123}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_type.status(), StatusCode::BAD_REQUEST);

    // 3. PATCH to create_group -> persists & shows missing scope diagnostic on /scopes
    let ok_cg = http
        .patch(format!(
            "{api_base}/_bifrost/api/im-gateway/providers/feishu-api-dm"
        ))
        .json(&json!({"non_owner_dm_policy": "create_group"}))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_cg.status(), StatusCode::OK);

    let got_cg: Value = http
        .get(format!(
            "{api_base}/_bifrost/api/im-gateway/providers/feishu-api-dm"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(got_cg["non_owner_dm_policy"], "create_group");

    let scopes: Value = http
        .get(format!(
            "{api_base}/_bifrost/api/im-gateway/providers/feishu-api-dm/scopes"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(scopes["non_owner_dm_policy"], "create_group");
    assert_eq!(scopes["create_group_scope_required"], true);
    assert_eq!(scopes["create_group_scope_granted"], false);

    // 4. PATCH to allow, then null resets to deny
    assert_eq!(
        http.patch(format!(
            "{api_base}/_bifrost/api/im-gateway/providers/feishu-api-dm"
        ))
        .json(&json!({"non_owner_dm_policy": "allow"}))
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        service
            .provider_store
            .get("feishu-api-dm")
            .unwrap()
            .non_owner_dm_policy,
        NonOwnerDmPolicy::Allow
    );

    assert_eq!(
        http.patch(format!(
            "{api_base}/_bifrost/api/im-gateway/providers/feishu-api-dm"
        ))
        .json(&json!({"non_owner_dm_policy": null}))
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        service
            .provider_store
            .get("feishu-api-dm")
            .unwrap()
            .non_owner_dm_policy,
        NonOwnerDmPolicy::Deny
    );
}

#[tokio::test]
async fn feishu_create_chat_and_user_display_name_openapi_edge_cases() {
    let server = spawn_mock_feishu_server(MockFeishuBehavior {
        user_display_name: Some("Charlie".to_string()),
        ..Default::default()
    })
    .await;
    let provider = feishu_provider(
        &server.base_url,
        Some("ou_owner"),
        NonOwnerDmPolicy::CreateGroup,
        ImProviderAgentMode::Manager,
    );
    let feishu = crate::im_gateway::feishu::FeishuProvider::new();

    // Empty name rejected locally
    let empty_req = FeishuCreateChatRequest::private_group("   ", "ou_owner", vec![], None);
    assert!(feishu.create_chat(&provider, &empty_req).await.is_err());

    // Valid create_chat deduplicates user_id_list and sends group_message_type
    let mut req = FeishuCreateChatRequest::private_group(
        "Team Chat",
        "ou_owner",
        vec![
            "ou_owner".to_string(),
            " ou_alice ".to_string(),
            "ou_owner".to_string(),
            "".to_string(),
        ],
        Some("uuid-1".to_string()),
    );
    req.group_message_type = Some("chat".to_string());
    let created = feishu.create_chat(&provider, &req).await.unwrap();
    assert_eq!(created.chat_id, "oc_auto_1");
    assert_eq!(created.name, "Team Chat");

    let name = feishu
        .fetch_user_display_name(&provider, "ou_charlie")
        .await
        .unwrap();
    assert_eq!(name.as_deref(), Some("Charlie"));
    assert_eq!(
        feishu
            .fetch_user_display_name(&provider, "  ")
            .await
            .unwrap(),
        None
    );

    // Non-Feishu client create_feishu_chat returns Config error
    let wx_client =
        ImProviderClient::Weixin(Arc::new(crate::im_gateway::weixin::WeixinProvider::new()));
    assert!(wx_client.create_feishu_chat(&provider, &req).await.is_err());
}
