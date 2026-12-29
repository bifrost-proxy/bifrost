use super::*;
use crate::im_gateway::feishu::{
    normalize_feishu_event, FeishuContainerMessagesQuery, FeishuProvider, CHAT_UPDATED_EVENT_TYPE,
    MESSAGE_REACTION_DELETED_EVENT_TYPE, MESSAGE_RECALLED_EVENT_TYPE,
};
use crate::im_gateway::message_log_store::ImMessageLogStore;
use crate::im_gateway::types::{
    ImMessageLog, ImMessageReference, ImProviderConfig, ImProviderType, MessageDirection,
    MessageStatus,
};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

fn mock_feishu_config(base_url: String) -> ImProviderConfig {
    ImProviderConfig {
        id: "feishu-test".to_string(),
        provider_type: ImProviderType::Feishu,
        display_name: "Feishu Test".to_string(),
        enabled: true,
        base_url: Some(base_url),
        app_id: Some("cli_test_app".to_string()),
        secret_ref: Some("secret_test".to_string()),
        owner_open_id: Some("ou_owner".to_string()),
        owner_auth_enabled: true,
        non_owner_dm_policy: Default::default(),
        event_connection_enabled: false,
        event_types: Vec::new(),
        agent_config: None,
        group_thread_auto_follow: None,
        created_at: 0,
        updated_at: 0,
    }
}

async fn spawn_mock_feishu(
    handler: impl Fn(String, String, String, Value) -> (u16, Value) + Send + Sync + 'static,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(handler);
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                let svc = service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                    let handler = Arc::clone(&handler);
                    async move {
                        let method = req.method().as_str().to_string();
                        let path = req.uri().path().to_string();
                        let query = req.uri().query().unwrap_or_default().to_string();
                        let body_bytes = req
                            .collect()
                            .await
                            .map(|b| b.to_bytes())
                            .unwrap_or_default();
                        let body_json: Value =
                            serde_json::from_slice(&body_bytes).unwrap_or(Value::Null);
                        let (status, payload) =
                            if path.ends_with("/auth/v3/tenant_access_token/internal") {
                                (
                                    200,
                                    json!({
                                        "code": 0,
                                        "tenant_access_token": "t-mock-token",
                                        "expire": 7200
                                    }),
                                )
                            } else {
                                handler(method, path, query, body_json)
                            };
                        let bytes = serde_json::to_vec(&payload).unwrap();
                        Ok::<_, hyper::Error>(
                            hyper::Response::builder()
                                .status(status)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(bytes)))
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
    (format!("http://{addr}/open-apis"), task)
}

#[test]
fn classify_recall_and_edit_error_codes() {
    let recalled = classify_feishu_recall_error(230011, "message was withdrawn");
    assert_eq!(recalled.kind, FeishuRecallErrorKind::AlreadyRecalled);
    assert_eq!(recalled.code, Some(230011));

    let recalled_timeout = classify_feishu_recall_error(230011, "withdraw time limit exceeded");
    assert_eq!(recalled_timeout.kind, FeishuRecallErrorKind::TimeoutExpired);

    let timeout = classify_feishu_recall_error(230025, "timeout");
    assert_eq!(timeout.kind, FeishuRecallErrorKind::TimeoutExpired);

    let perm = classify_feishu_recall_error(99991672, "no permission");
    assert_eq!(perm.kind, FeishuRecallErrorKind::PermissionDenied);

    let generic = classify_feishu_recall_error(50001, "server busy");
    assert_eq!(generic.kind, FeishuRecallErrorKind::ApiError);

    assert!(format_feishu_edit_error("edit", 230011, "deleted")
        .to_string()
        .contains("已撤回"));
    assert!(format_feishu_edit_error("edit", 230070, "20 times")
        .to_string()
        .contains("20 次"));
    assert!(format_feishu_edit_error("edit", 230073, "only sender")
        .to_string()
        .contains("机器人自身"));
    assert!(format_feishu_edit_error("edit", 230027, "permission")
        .to_string()
        .contains("编辑权限"));
    assert!(format_feishu_edit_error("edit", 50002, "other")
        .to_string()
        .contains("50002"));

    let translated = translate_feishu_patch_card_error(BifrostError::Network(
        "feishu patch_card failed: code=230073, msg=only sender".to_string(),
    ));
    assert!(translated.to_string().contains("机器人自身"));
    let passthrough =
        translate_feishu_patch_card_error(BifrostError::Network("socket reset".to_string()));
    assert!(passthrough.to_string().contains("socket reset"));
}

#[tokio::test]
async fn recall_edit_reactions_and_forwards_work_against_mock_openapi() {
    type RecordedCall = (String, String, String, Value);
    let calls: Arc<Mutex<Vec<RecordedCall>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_ref = Arc::clone(&calls);
    let (base_url, server) = spawn_mock_feishu(move |method, path, query, body| {
        calls_ref
            .lock()
            .unwrap()
            .push((method.clone(), path.clone(), query.clone(), body.clone()));
        match (method.as_str(), path.as_str()) {
            ("DELETE", "/open-apis/im/v1/messages/om_ok") => (200, json!({"code": 0})),
            ("DELETE", "/open-apis/im/v1/messages/om_gone") => (
                200,
                json!({"code": 230011, "msg": "message was withdrawn"}),
            ),
            ("PUT", "/open-apis/im/v1/messages/om_edit_ok") => (200, json!({"code": 0})),
            ("PUT", "/open-apis/im/v1/messages/om_edit_limit") => (
                200,
                json!({"code": 230070, "msg": "exceed edit limit 20 times"}),
            ),
            ("GET", "/open-apis/im/v1/messages/om_react/reactions") => {
                if query.contains("page_token=p2") {
                    (
                        200,
                        json!({
                            "code": 0,
                            "data": {
                                "items": [
                                    {
                                        "reaction_id": "rx_self_newer",
                                        "reaction_type": {"emoji_type": "EYES"},
                                        "operator": {"operator_id": "cli_test_app", "operator_type": "app"},
                                        "action_time": "2000"
                                    }
                                ],
                                "has_more": false
                            }
                        }),
                    )
                } else {
                    (
                        200,
                        json!({
                            "code": 0,
                            "data": {
                                "items": [
                                    {
                                        "reaction_id": "rx_user",
                                        "reaction_type": {"emoji_type": "EYES"},
                                        "operator": {"operator_id": "ou_user1", "operator_type": "user"},
                                        "action_time": "9999"
                                    },
                                    {
                                        "reaction_id": "rx_self_older",
                                        "reaction_type": {"emoji_type": "EYES"},
                                        "operator": {"operator_id": "cli_test_app", "operator_type": "app"},
                                        "action_time": "1000"
                                    }
                                ],
                                "has_more": true,
                                "page_token": "p2"
                            }
                        }),
                    )
                }
            }
            ("POST", "/open-apis/im/v1/messages/om_fwd/forward") => (
                200,
                json!({"code": 0, "data": {"message_id": "om_fwd_new"}}),
            ),
            ("POST", "/open-apis/im/v1/messages/merge_forward") => (
                200,
                json!({"code": 0, "data": {"message": {"message_id": "om_merge_new"}}}),
            ),
            ("POST", "/open-apis/im/v1/threads/omt_1/forward") => (
                200,
                json!({"code": 0, "data": {"message_id": "om_thread_new"}}),
            ),
            _ => (404, json!({"code": 404, "msg": "not found"})),
        }
    })
    .await;

    let provider = FeishuProvider::new();
    let cfg = mock_feishu_config(base_url);

    // Recall
    provider
        .recall_message_detailed(&cfg, "om_ok")
        .await
        .unwrap();
    let err = provider
        .recall_message_detailed(&cfg, "om_gone")
        .await
        .unwrap_err();
    assert_eq!(err.kind, FeishuRecallErrorKind::AlreadyRecalled);
    assert!(provider.recall_message_detailed(&cfg, "  ").await.is_err());

    // Edit text + post + errors
    let edited_text = provider
        .edit_text_or_post_message(&cfg, "om_edit_ok", "text", "updated")
        .await
        .unwrap();
    assert_eq!(edited_text.kind, "text");
    assert!(edited_text.updated);

    let edited_post = provider
        .edit_text_or_post_message(&cfg, "om_edit_ok", "post", "**bold** update")
        .await
        .unwrap();
    assert_eq!(edited_post.kind, "post");

    assert!(provider
        .edit_text_or_post_message(&cfg, "om_edit_limit", "post", "hi")
        .await
        .unwrap_err()
        .to_string()
        .contains("20 次"));
    assert!(provider
        .edit_text_or_post_message(&cfg, "", "text", "hi")
        .await
        .is_err());
    assert!(provider
        .edit_text_or_post_message(&cfg, "om_edit_ok", "invalid", "hi")
        .await
        .is_err());

    // Reactions list + find_latest_self_reaction_id
    let latest = provider
        .find_latest_self_reaction_id(&cfg, "om_react", "EYES")
        .await
        .unwrap();
    assert_eq!(latest.as_deref(), Some("rx_self_newer"));

    // Forwards
    let f1 = provider
        .forward_message(&cfg, "om_fwd", "chat_id", "oc_dst")
        .await
        .unwrap();
    assert_eq!(f1.message_id.as_deref(), Some("om_fwd_new"));

    let f2 = provider
        .merge_forward_messages(
            &cfg,
            &["om_1".to_string(), "om_2".to_string()],
            "chat_id",
            "oc_dst",
        )
        .await
        .unwrap();
    assert_eq!(f2.message_id.as_deref(), Some("om_merge_new"));

    let f3 = provider
        .forward_thread(&cfg, "omt_1", "open_id", "ou_owner")
        .await
        .unwrap();
    assert_eq!(f3.message_id.as_deref(), Some("om_thread_new"));

    assert!(provider
        .forward_message(&cfg, "", "chat_id", "oc_dst")
        .await
        .is_err());
    assert!(provider
        .merge_forward_messages(&cfg, &[], "chat_id", "oc_dst")
        .await
        .is_err());
    assert!(provider
        .forward_thread(&cfg, " ", "chat_id", "oc_dst")
        .await
        .is_err());

    server.abort();
}

#[tokio::test]
async fn container_messages_chats_members_and_scopes_work() {
    let (base_url, server) = spawn_mock_feishu(move |method, path, query, _body| {
        match (method.as_str(), path.as_str()) {
            ("GET", "/open-apis/im/v1/messages") => {
                assert!(query.contains("container_id_type=chat"));
                assert!(query.contains("start_time=1700000000"));
                assert!(query.contains("end_time=1700003600"));
                assert!(query.contains("sort_type=ByCreateTimeDesc"));
                (
                    200,
                    json!({
                        "code": 0,
                        "data": {
                            "items": [
                                {
                                    "message_id": "om_1",
                                    "chat_id": "oc_chat1",
                                    "msg_type": "text",
                                    "create_time": "1700000100000",
                                    "sender": {"id": "ou_u1", "sender_type": "user"},
                                    "body": {"content": "{\"text\":\"first\"}"}
                                },
                                {
                                    "message_id": "om_2",
                                    "chat_id": "oc_chat1",
                                    "msg_type": "text",
                                    "create_time": "1700000200000",
                                    "sender": {"id": "cli_test_app", "sender_type": "app"},
                                    "body": {"content": "{\"text\":\"second\"}"}
                                }
                            ],
                            "has_more": true,
                            "page_token": "next_p"
                        }
                    }),
                )
            }
            ("GET", "/open-apis/im/v1/messages/om_mf") => (
                200,
                json!({
                    "code": 0,
                    "data": {
                        "items": [
                            {
                                "message_id": "om_mf",
                                "chat_id": "oc_chat1",
                                "msg_type": "merge_forward",
                                "sender": {"id": "ou_u1", "sender_type": "user"},
                                "body": {"content": "{\"text\":\"Merged\"}"}
                            },
                            {
                                "message_id": "om_child",
                                "upper_message_id": "om_mf",
                                "chat_id": "oc_chat1",
                                "msg_type": "text",
                                "sender": {"id": "ou_u2", "sender_type": "user"},
                                "body": {"content": "{\"text\":\"child body\"}"}
                            }
                        ]
                    }
                }),
            ),
            ("GET", "/open-apis/im/v1/chats") => (
                200,
                json!({
                    "code": 0,
                    "data": {
                        "items": [
                            {
                                "chat_id": "oc_chat1",
                                "name": "Dev Group",
                                "description": "Engineering",
                                "owner_id": "ou_owner",
                                "external": false
                            }
                        ],
                        "has_more": false
                    }
                }),
            ),
            ("GET", "/open-apis/im/v1/chats/oc_chat1") => (
                200,
                json!({
                    "code": 0,
                    "data": {
                        "chat_id": "oc_chat1",
                        "name": "Dev Group",
                        "chat_mode": "group",
                        "external": false
                    }
                }),
            ),
            ("GET", "/open-apis/im/v1/chats/oc_chat1/members") => {
                if query.contains("page_token=m2") {
                    (
                        200,
                        json!({
                            "code": 0,
                            "data": {
                                "items": [{"member_id": "ou_u2", "member_id_type": "open_id", "name": "Bob"}],
                                "member_total": 2,
                                "has_more": false
                            }
                        }),
                    )
                } else {
                    (
                        200,
                        json!({
                            "code": 0,
                            "data": {
                                "items": [{"member_id": "ou_u1", "member_id_type": "open_id", "name": "Alice"}],
                                "member_total": 2,
                                "has_more": true,
                                "page_token": "m2"
                            }
                        }),
                    )
                }
            }
            ("GET", "/open-apis/application/v6/scopes") => {
                if query.contains("page_token=s2") {
                    (
                        200,
                        json!({
                            "code": 0,
                            "data": {
                                "scopes": [
                                    {"scope_name": "im:message:recall", "grant_status": 0, "scope_type": "tenant"}
                                ],
                                "has_more": false
                            }
                        }),
                    )
                } else {
                    (
                        200,
                        json!({
                            "code": 0,
                            "data": {
                                "scopes": [
                                    {"scope_name": "im:message", "grant_status": 1, "scope_type": "tenant"},
                                    {"scope_name": "im:chat:read", "grant_status": 1, "scope_type": "tenant"}
                                ],
                                "has_more": true,
                                "page_token": "s2"
                            }
                        }),
                    )
                }
            }
            _ => (404, json!({"code": 404, "msg": "not found"})),
        }
    })
    .await;

    let provider = FeishuProvider::new();
    let cfg = mock_feishu_config(base_url);

    // Container messages with chat + desc + time window
    let page = provider
        .fetch_container_messages(
            &cfg,
            &FeishuContainerMessagesQuery {
                container_id_type: "chat",
                container_id: "oc_chat1",
                start_time: Some("1700000000"),
                end_time: Some("1700003600"),
                sort_type: Some("desc"),
                limit: Some(2),
                page_token: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(page.messages.len(), 2);
    assert_eq!(page.messages[0].message_id, "om_2");
    assert!(page.has_more);
    assert_eq!(page.page_token.as_deref(), Some("next_p"));

    // Validation errors for container messages
    assert!(provider
        .fetch_container_messages(
            &cfg,
            &FeishuContainerMessagesQuery {
                container_id_type: "invalid",
                container_id: "oc_1",
                ..Default::default()
            }
        )
        .await
        .is_err());
    assert!(provider
        .fetch_container_messages(
            &cfg,
            &FeishuContainerMessagesQuery {
                container_id_type: "chat",
                container_id: "oc_1",
                limit: Some(101),
                ..Default::default()
            }
        )
        .await
        .is_err());

    // expand_forward = true vs false
    let expanded = provider
        .fetch_message_with_options(&cfg, "om_mf", true)
        .await
        .unwrap();
    assert!(expanded.text.contains("child body"));
    let unexpanded = provider
        .fetch_message_with_options(&cfg, "om_mf", false)
        .await
        .unwrap();
    assert!(unexpanded.text.contains("未展开"));

    // Chats list + info cache invalidation
    let chats = provider.list_chats(&cfg, Some(20), None).await.unwrap();
    assert_eq!(chats.items.len(), 1);
    assert_eq!(chats.items[0].name.as_deref(), Some("Dev Group"));
    let _ = provider.fetch_chat_info(&cfg, "oc_chat1").await.unwrap();
    provider.invalidate_chat_info_cache(&cfg, "oc_chat1");

    // Chat members with contains across pages
    let members = provider
        .list_chat_members(&cfg, "oc_chat1", Some(1), None, Some("ou_u2"))
        .await
        .unwrap();
    assert_eq!(members.items.len(), 1);
    assert_eq!(members.is_member, Some(true));
    assert!(provider
        .list_chat_members(&cfg, "oc_chat1", Some(0), None, None)
        .await
        .is_err());

    // Scopes
    let scopes = provider.list_application_scopes(&cfg).await.unwrap();
    assert_eq!(scopes.granted.len(), 2);
    assert_eq!(scopes.ungranted.len(), 1);
    assert_eq!(scopes.ungranted[0].scope_name, "im:message:recall");

    // Additional edge & error paths on container_messages, members, scopes, reactions
    assert!(provider
        .fetch_container_messages(
            &cfg,
            &FeishuContainerMessagesQuery {
                container_id_type: "chat",
                container_id: "  ",
                ..Default::default()
            }
        )
        .await
        .is_err());
    assert!(provider
        .fetch_container_messages(
            &cfg,
            &FeishuContainerMessagesQuery {
                container_id_type: "chat",
                container_id: "oc_1",
                sort_type: Some("random"),
                ..Default::default()
            }
        )
        .await
        .is_err());
    assert!(provider
        .list_chat_members(&cfg, "  ", Some(10), None, None)
        .await
        .is_err());
    assert!(provider
        .list_reactions(&cfg, " ", None, None, None)
        .await
        .is_err());

    server.abort();
}

#[tokio::test]
async fn feishu_ops_surface_api_errors_cleanly() {
    let (base_url, server) =
        spawn_mock_feishu(move |_method, path, _query, _body| match path.as_str() {
            "/open-apis/im/v1/messages" => (200, json!({"code": 230027, "msg": "no permission"})),
            "/open-apis/im/v1/messages/om_x/reactions" => {
                (200, json!({"code": 230099, "msg": "reaction err"}))
            }
            "/open-apis/im/v1/messages/om_x/forward" => {
                (200, json!({"code": 230001, "msg": "forward err"}))
            }
            "/open-apis/im/v1/chats" => (200, json!({"code": 99991672, "msg": "missing scope"})),
            "/open-apis/im/v1/chats/oc_1/members" => {
                (200, json!({"code": 230027, "msg": "missing member scope"}))
            }
            "/open-apis/application/v6/scopes" => (500, json!({"code": 500, "msg": "internal"})),
            _ => (200, json!({"code": 50001, "msg": "boom"})),
        })
        .await;

    let provider = FeishuProvider::new();
    let cfg = mock_feishu_config(base_url);

    assert!(provider
        .fetch_container_messages(
            &cfg,
            &FeishuContainerMessagesQuery {
                container_id_type: "chat",
                container_id: "oc_1",
                ..Default::default()
            }
        )
        .await
        .is_err());
    assert!(provider
        .list_reactions(&cfg, "om_x", Some("OK"), Some(10), Some("pt1"))
        .await
        .is_err());
    assert!(provider
        .forward_message(&cfg, "om_x", "chat_id", "oc_2")
        .await
        .is_err());
    assert!(provider
        .list_chats(&cfg, Some(10), Some("pt1"))
        .await
        .is_err());
    assert!(provider
        .list_chat_members(&cfg, "oc_1", Some(10), Some("pt1"), Some("ou_1"))
        .await
        .is_err());
    assert!(provider.list_application_scopes(&cfg).await.is_err());

    server.abort();
}

#[test]
fn normalize_new_feishu_ws_events_and_log_store_recall_marking() {
    let recalled_raw = json!({
        "header": {
            "event_id": "ev_recall_1",
            "event_type": "im.message.recalled_v1",
            "create_time": "1700000000000"
        },
        "event": {
            "message_id": "om_recalled_1",
            "chat_id": "oc_group_1",
            "chat_type": "group",
            "recall_type": "message_owner"
        }
    });
    let recalled = normalize_feishu_event(&recalled_raw, "feishu-main").expect("recalled event");
    assert_eq!(recalled.event_type, MESSAGE_RECALLED_EVENT_TYPE);
    assert_eq!(recalled.source.message_id.as_deref(), Some("om_recalled_1"));
    assert_eq!(recalled.source.chat_id.as_deref(), Some("oc_group_1"));

    let react_del_user = json!({
        "header": {
            "event_id": "ev_rdel_1",
            "event_type": "im.message.reaction.deleted_v1",
            "create_time": "1700000000100"
        },
        "event": {
            "message_id": "om_msg_1",
            "operator_type": "user",
            "user_id": {"open_id": "ou_alice"},
            "reaction_type": {"emoji_type": "EYES"}
        }
    });
    let rdel = normalize_feishu_event(&react_del_user, "feishu-main").expect("reaction deleted");
    assert_eq!(rdel.event_type, MESSAGE_REACTION_DELETED_EVENT_TYPE);
    assert_eq!(rdel.source.user_id.as_deref(), Some("ou_alice"));

    let react_del_app = json!({
        "header": {"event_id": "ev_rdel_2", "event_type": "im.message.reaction.deleted_v1"},
        "event": {
            "message_id": "om_msg_1",
            "operator_type": "app",
            "user_id": {"open_id": "cli_bot"},
            "reaction_type": {"emoji_type": "EYES"}
        }
    });
    assert!(normalize_feishu_event(&react_del_app, "feishu-main").is_none());

    let chat_upd_raw = json!({
        "header": {
            "event_id": "ev_chat_1",
            "event_type": "im.chat.updated_v1",
            "create_time": "1700000000200"
        },
        "event": {
            "chat_id": "oc_group_1",
            "operator_id": {"open_id": "ou_owner"},
            "after_change": {"name": "Renamed Group"}
        }
    });
    let chat_upd = normalize_feishu_event(&chat_upd_raw, "feishu-main").expect("chat updated");
    assert_eq!(chat_upd.event_type, CHAT_UPDATED_EVENT_TYPE);
    assert!(chat_upd.message.unwrap().text.contains("Renamed Group"));

    // Message log store recall marking
    let temp = tempfile::tempdir().unwrap();
    let store = ImMessageLogStore::new(temp.path());
    store
        .add(ImMessageLog {
            id: "log1".to_string(),
            provider_id: "feishu-main".to_string(),
            direction: MessageDirection::Outbound,
            status: MessageStatus::Success,
            timestamp: 1_700_000_000_000,
            target_id: Some("oc_group_1".to_string()),
            target_name: Some("Group".to_string()),
            message_id: Some("om_recalled_1".to_string()),
            msg_type: Some("post".to_string()),
            content_preview: Some("hello".to_string()),
            content: Some("hello".to_string()),
            trigger: Some("cli".to_string()),
            error: None,
            sender_open_id: None,
            event_id: None,
            reaction_added: None,
        })
        .unwrap();
    assert_eq!(
        store.find_message_direction("feishu-main", "om_recalled_1"),
        Some(MessageDirection::Outbound)
    );
    assert!(store.mark_recalled("feishu-main", "om_recalled_1").unwrap());
    let logs = store.list_by_provider("feishu-main");
    assert_eq!(logs[0].status, MessageStatus::Recalled);
    // Recalled messages must not be resolved as reference quotes
    let resolved = store.resolve_reference_text(
        "feishu-main",
        Some("oc_group_1"),
        None,
        &ImMessageReference {
            message_id: Some("om_recalled_1".to_string()),
            text: None,
            created_at_ms: None,
        },
    );
    assert!(resolved.is_none());
}
