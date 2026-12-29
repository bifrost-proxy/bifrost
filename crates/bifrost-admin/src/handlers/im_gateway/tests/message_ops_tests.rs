use super::*;
use crate::im_gateway::feishu::{
    normalize_feishu_event, CHAT_UPDATED_EVENT_TYPE, MESSAGE_REACTION_DELETED_EVENT_TYPE,
    MESSAGE_RECALLED_EVENT_TYPE,
};
use crate::im_gateway::types::{
    ImMessageLog, ImProviderAgentConfig, ImProviderConfig, ImProviderType, ImTarget,
    MessageDirection, MessageStatus,
};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use std::sync::Arc;

async fn spawn_mock_feishu_api() -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let svc = service_fn(|req: hyper::Request<hyper::body::Incoming>| async move {
                    let method = req.method().as_str().to_string();
                    let path = req.uri().path().to_string();
                    let query = req.uri().query().unwrap_or_default().to_string();
                    let body_bytes = req
                        .collect()
                        .await
                        .map(|b| b.to_bytes())
                        .unwrap_or_default();
                    let _body: Value = serde_json::from_slice(&body_bytes).unwrap_or(Value::Null);

                    if path.ends_with("/auth/v3/tenant_access_token/internal") {
                        return Ok::<_, hyper::Error>(json_ok(json!({
                            "code": 0,
                            "tenant_access_token": "t-admin-test",
                            "expire": 7200
                        })));
                    }
                    if path == "/open-apis/im/v1/messages/om_img/resources/img_key_1"
                        && query.contains("type=image")
                    {
                        return Ok(hyper::Response::builder()
                            .status(200)
                            .header("content-type", "image/png")
                            .body(Full::new(Bytes::from_static(b"\x89PNGmockdata")))
                            .unwrap());
                    }
                    if path == "/open-apis/im/v1/messages/om_file/resources/file_key_1"
                        && query.contains("type=file")
                    {
                        return Ok(hyper::Response::builder()
                            .status(200)
                            .header("content-type", "application/pdf")
                            .body(Full::new(Bytes::from_static(b"%PDF-mock")))
                            .unwrap());
                    }

                    let payload = match (method.as_str(), path.as_str()) {
                        ("GET", "/open-apis/bot/v3/info") => json!({
                            "code": 0,
                            "bot": {"open_id": "ou_bot_self", "app_name": "Test Bot"}
                        }),
                        ("GET", "/open-apis/im/v1/messages/om_remote_self_app") => json!({
                            "code": 0,
                            "data": {"items": [{
                                "message_id": "om_remote_self_app",
                                "chat_id": "oc_1",
                                "msg_type": "text",
                                "sender": {"id": "cli_admin_test", "sender_type": "app"},
                                "body": {"content": "{\"text\":\"bot msg\"}"}
                            }]}
                        }),
                        ("GET", "/open-apis/im/v1/messages/om_remote_self_open_id") => json!({
                            "code": 0,
                            "data": {"items": [{
                                "message_id": "om_remote_self_open_id",
                                "chat_id": "oc_1",
                                "msg_type": "text",
                                "sender": {"id": "ou_bot_self", "sender_type": "app"},
                                "body": {"content": "{\"text\":\"bot msg 2\"}"}
                            }]}
                        }),
                        ("GET", "/open-apis/im/v1/messages/om_human_msg") => json!({
                            "code": 0,
                            "data": {"items": [{
                                "message_id": "om_human_msg",
                                "chat_id": "oc_1",
                                "msg_type": "text",
                                "sender": {"id": "ou_human", "sender_type": "user"},
                                "body": {"content": "{\"text\":\"human msg\"}"}
                            }]}
                        }),
                        ("GET", "/open-apis/im/v1/messages/om_read_mf") => json!({
                            "code": 0,
                            "data": {"items": [
                                {
                                    "message_id": "om_read_mf",
                                    "chat_id": "oc_1",
                                    "msg_type": "merge_forward",
                                    "sender": {"id": "ou_human", "sender_type": "user"},
                                    "body": {"content": "{\"text\":\"Merged\"}"}
                                },
                                {
                                    "message_id": "om_sub_1",
                                    "upper_message_id": "om_read_mf",
                                    "chat_id": "oc_1",
                                    "msg_type": "text",
                                    "sender": {"id": "ou_human", "sender_type": "user"},
                                    "body": {"content": "{\"text\":\"sub-item\"}"}
                                }
                            ]}
                        }),
                        ("DELETE", "/open-apis/im/v1/messages/om_already_recalled") => json!({
                            "code": 230011,
                            "msg": "message was withdrawn"
                        }),
                        ("DELETE", "/open-apis/im/v1/messages/om_recall_timeout") => json!({
                            "code": 230025,
                            "msg": "recall timeout"
                        }),
                        ("DELETE", p)
                            if p.starts_with("/open-apis/im/v1/messages/")
                                && !p.contains("/reactions") =>
                        {
                            json!({"code": 0})
                        }
                        ("PUT", "/open-apis/im/v1/messages/om_edit_1") => json!({"code": 0}),
                        ("PATCH", "/open-apis/im/v1/messages/om_edit_1") => json!({"code": 0}),
                        ("POST", "/open-apis/im/v1/messages/om_rx/reactions") => {
                            json!({"code": 0, "data": {"reaction_id": "rx_new_1"}})
                        }
                        ("GET", "/open-apis/im/v1/messages/om_rx/reactions") => json!({
                            "code": 0,
                            "data": {
                                "items": [
                                    {
                                        "reaction_id": "rx_user_1",
                                        "reaction_type": {"emoji_type": "EYES"},
                                        "operator": {"operator_id": "ou_human", "operator_type": "user"},
                                        "action_time": "100"
                                    },
                                    {
                                        "reaction_id": "rx_bot_1",
                                        "reaction_type": {"emoji_type": "EYES"},
                                        "operator": {"operator_id": "cli_admin_test", "operator_type": "app"},
                                        "action_time": "200"
                                    }
                                ],
                                "has_more": false
                            }
                        }),
                        ("DELETE", "/open-apis/im/v1/messages/om_rx/reactions/rx_bot_1") => {
                            json!({"code": 0})
                        }
                        ("GET", "/open-apis/im/v1/messages") => json!({
                            "code": 0,
                            "data": {
                                "items": [{
                                    "message_id": "om_hist_1",
                                    "chat_id": "oc_1",
                                    "msg_type": "text",
                                    "create_time": "1700000100000",
                                    "sender": {"id": "ou_human", "sender_type": "user"},
                                    "body": {"content": "{\"text\":\"hello history\"}"}
                                }],
                                "has_more": false
                            }
                        }),
                        ("POST", "/open-apis/im/v1/pins") => json!({
                            "code": 0,
                            "data": {"pin": {"message_id": "om_pin_1", "chat_id": "oc_1", "operator_id": "cli_admin_test"}}
                        }),
                        ("DELETE", "/open-apis/im/v1/pins/om_pin_1") => json!({"code": 0}),
                        ("GET", "/open-apis/im/v1/pins") => json!({
                            "code": 0,
                            "data": {
                                "items": [{"message_id": "om_pin_1", "chat_id": "oc_1"}],
                                "has_more": false
                            }
                        }),
                        ("GET", "/open-apis/im/v1/chats") => json!({
                            "code": 0,
                            "data": {
                                "items": [{"chat_id": "oc_1", "name": "Ops", "external": false}],
                                "has_more": false
                            }
                        }),
                        ("GET", "/open-apis/im/v1/chats/oc_1") => json!({
                            "code": 0,
                            "data": {"chat_id": "oc_1", "name": "Ops", "chat_mode": "group", "external": false}
                        }),
                        ("GET", "/open-apis/im/v1/chats/oc_1/members") => json!({
                            "code": 0,
                            "data": {
                                "items": [{"member_id": "ou_alice", "member_id_type": "open_id", "name": "Alice"}],
                                "member_total": 1,
                                "has_more": false
                            }
                        }),
                        ("POST", "/open-apis/im/v1/messages/om_fwd_1/forward") => {
                            json!({"code": 0, "data": {"message_id": "om_fwd_out"}})
                        }
                        ("POST", "/open-apis/im/v1/messages/merge_forward") => {
                            json!({"code": 0, "data": {"message": {"message_id": "om_merge_out"}}})
                        }
                        ("POST", "/open-apis/im/v1/threads/omt_1/forward") => {
                            json!({"code": 0, "data": {"message_id": "om_thread_out"}})
                        }
                        ("GET", "/open-apis/application/v6/scopes") => json!({
                            "code": 0,
                            "data": {
                                "scopes": [
                                    {"scope_name": "im:message", "grant_status": 1, "scope_type": "tenant"},
                                    {"scope_name": "im:message:recall", "grant_status": 0, "scope_type": "tenant"}
                                ],
                                "has_more": false
                            }
                        }),
                        _ => json!({"code": 404, "msg": format!("unmocked {method} {path}")}),
                    };
                    Ok::<_, hyper::Error>(json_ok(payload))
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });
    (format!("http://{addr}/open-apis"), task)
}

fn json_ok(val: Value) -> hyper::Response<Full<Bytes>> {
    hyper::Response::builder()
        .status(200)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(serde_json::to_vec(&val).unwrap())))
        .unwrap()
}

async fn spawn_admin_gateway_server(
    service: SharedImGatewayService,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let svc_clone = Arc::clone(&service);
            tokio::spawn(async move {
                let svc = service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                    let svc_clone = Arc::clone(&svc_clone);
                    async move {
                        let path = req.uri().path().to_string();
                        let stripped = path.strip_prefix("/_bifrost").unwrap_or(&path).to_string();
                        Ok::<_, hyper::Error>(
                            handle_im_gateway(req, Some(svc_clone), &stripped).await,
                        )
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });
    (format!("http://{addr}/_bifrost/api/im-gateway"), task)
}

fn setup_provider(service: &ImGatewayService, base_url: &str, allow_non_self: bool) {
    let provider = ImProviderConfig {
        id: "feishu-main".to_string(),
        provider_type: ImProviderType::Feishu,
        display_name: "Feishu Main".to_string(),
        enabled: true,
        base_url: Some(base_url.to_string()),
        app_id: Some("cli_admin_test".to_string()),
        secret_ref: Some("secret".to_string()),
        owner_open_id: Some("ou_owner".to_string()),
        owner_auth_enabled: true,
        non_owner_dm_policy: Default::default(),
        event_connection_enabled: false,
        event_types: Vec::new(),
        agent_config: Some(ImProviderAgentConfig {
            allow_non_self_recall: Some(allow_non_self),
            ..Default::default()
        }),
        group_thread_auto_follow: None,
        created_at: 0,
        updated_at: 0,
    };
    service.provider_store.add(provider).unwrap();
    service
        .target_store
        .add(ImTarget {
            id: "oncall".to_string(),
            provider_id: "feishu-main".to_string(),
            display_name: "Oncall".to_string(),
            receive_id_type: "chat_id".to_string(),
            receive_id: "oc_oncall".to_string(),
            default_msg_type: "interactive".to_string(),
            enabled: true,
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();
}

#[tokio::test]
async fn admin_http_recall_guardrails_and_error_mapping() {
    let _test_guard = IM_GATEWAY_TEST_ENV_LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await;
    let _loopback_guard = EnvVarGuard::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
    let (feishu_url, feishu_task) = spawn_mock_feishu_api().await;
    let temp = tempfile::tempdir().unwrap();
    let service = Arc::new(ImGatewayService::new(temp.path()));
    setup_provider(&service, &feishu_url, false);

    // Log one local outbound bot message and one local inbound user message
    service
        .message_log_store
        .add(ImMessageLog {
            id: "m1".to_string(),
            provider_id: "feishu-main".to_string(),
            direction: MessageDirection::Outbound,
            status: MessageStatus::Success,
            timestamp: 1_700_000_000_000,
            target_id: Some("oc_1".to_string()),
            target_name: None,
            message_id: Some("om_local_self".to_string()),
            msg_type: Some("post".to_string()),
            content_preview: Some("hi".to_string()),
            content: Some("hi".to_string()),
            trigger: None,
            error: None,
            sender_open_id: None,
            event_id: None,
            reaction_added: None,
        })
        .unwrap();
    service
        .message_log_store
        .add(ImMessageLog {
            id: "m2".to_string(),
            provider_id: "feishu-main".to_string(),
            direction: MessageDirection::Inbound,
            status: MessageStatus::Success,
            timestamp: 1_700_000_000_100,
            target_id: None,
            target_name: None,
            message_id: Some("om_local_inbound".to_string()),
            msg_type: Some("text".to_string()),
            content_preview: Some("user hi".to_string()),
            content: Some("user hi".to_string()),
            trigger: None,
            error: None,
            sender_open_id: Some("ou_human".to_string()),
            event_id: None,
            reaction_added: None,
        })
        .unwrap();
    // Seed outbound log for already_recalled and timeout error cases
    for mid in ["om_already_recalled", "om_recall_timeout"] {
        service
            .message_log_store
            .add(ImMessageLog {
                id: mid.to_string(),
                provider_id: "feishu-main".to_string(),
                direction: MessageDirection::Outbound,
                status: MessageStatus::Success,
                timestamp: 1_700_000_000_200,
                target_id: Some("oc_1".to_string()),
                target_name: None,
                message_id: Some(mid.to_string()),
                msg_type: Some("post".to_string()),
                content_preview: Some("x".to_string()),
                content: None,
                trigger: None,
                error: None,
                sender_open_id: None,
                event_id: None,
                reaction_added: None,
            })
            .unwrap();
    }

    let (admin_url, admin_task) = spawn_admin_gateway_server(Arc::clone(&service)).await;
    let client = reqwest::Client::new();

    // 1. Self outbound recall succeeds & marks local log recalled
    let resp = client
        .delete(format!(
            "{admin_url}/messages/om_local_self?provider_id=feishu-main"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["recalled"], true);
    assert_eq!(body["verified_sender"], "self_bot");
    let logs = service.message_log_store.list_by_provider("feishu-main");
    let recalled_entry = logs
        .iter()
        .find(|l| l.message_id.as_deref() == Some("om_local_self"))
        .unwrap();
    assert_eq!(recalled_entry.status, MessageStatus::Recalled);

    // 2. Remote self verification (app_id match & bot open_id match)
    for mid in ["om_remote_self_app", "om_remote_self_open_id"] {
        let resp = client
            .delete(format!("{admin_url}/messages/{mid}"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["verified_sender"], "self_bot");
    }

    // 3. Non-self messages rejected by default (both local inbound and remote user)
    for mid in ["om_local_inbound", "om_human_msg"] {
        let resp = client
            .delete(format!(
                "{admin_url}/messages/{mid}?provider_id=feishu-main"
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 403);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["recalled"], false);
        assert_eq!(body["status"], "rejected");
    }

    // 4. allow_non_self=true still rejected when provider config disables it
    let resp = client
        .delete(format!(
            "{admin_url}/messages/om_human_msg?provider_id=feishu-main&allow_non_self=true"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);

    // 5. Enable allow_non_self_recall in provider config -> override succeeds
    let mut cfg = service.provider_store.get("feishu-main").unwrap();
    cfg.agent_config.as_mut().unwrap().allow_non_self_recall = Some(true);
    service.provider_store.update(cfg).unwrap();
    let resp = client
        .delete(format!(
            "{admin_url}/messages/om_human_msg?provider_id=feishu-main&allow_non_self=true"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["verified_sender"], "non_self_override");

    // 6. Feishu 230011 (already recalled) & 230025 (timeout) -> structured 409
    let resp = client
        .delete(format!(
            "{admin_url}/messages/om_already_recalled?provider_id=feishu-main"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 409);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error_code"], 230011);
    assert_eq!(body["recalled"], false);

    let resp = client
        .delete(format!(
            "{admin_url}/messages/om_recall_timeout?provider_id=feishu-main"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 409);

    admin_task.abort();
    feishu_task.abort();
}

#[tokio::test]
async fn admin_http_edit_read_reactions_history_pins_chats_media_forward_scopes() {
    let _test_guard = IM_GATEWAY_TEST_ENV_LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await;
    let _loopback_guard = EnvVarGuard::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
    let (feishu_url, feishu_task) = spawn_mock_feishu_api().await;
    let temp = tempfile::tempdir().unwrap();
    let service = Arc::new(ImGatewayService::new(temp.path()));
    setup_provider(&service, &feishu_url, false);
    let (admin_url, admin_task) = spawn_admin_gateway_server(Arc::clone(&service)).await;
    let client = reqwest::Client::new();

    // Edit text, post, card, invalid kind
    for payload in [
        json!({"provider_id": "feishu-main", "kind": "text", "text": "new text"}),
        json!({"provider_id": "feishu-main", "kind": "post", "text": "**new post**"}),
        json!({"provider_id": "feishu-main", "kind": "card", "card": {"elements": []}}),
    ] {
        let resp = client
            .patch(format!("{admin_url}/messages/om_edit_1"))
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.json::<Value>().await.unwrap()["updated"], true);
    }
    let bad_edit = client
        .patch(format!("{admin_url}/messages/om_edit_1"))
        .json(&json!({"provider_id": "feishu-main", "kind": "video"}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_edit.status(), 400);

    // Read message expand_forward true/false
    let read_exp: Value = client
        .get(format!(
            "{admin_url}/messages/om_read_mf?expand_forward=true"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(read_exp["message"]["text"]
        .as_str()
        .unwrap()
        .contains("sub-item"));
    let read_noexp: Value = client
        .get(format!(
            "{admin_url}/messages/om_read_mf?expand_forward=false"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(read_noexp["message"]["text"]
        .as_str()
        .unwrap()
        .contains("未展开"));

    // Reactions: add, list (self_only), delete by reaction_id, delete by emoji
    let add_rx: Value = client
        .post(format!("{admin_url}/messages/om_rx/reactions"))
        .json(&json!({"provider_id": "feishu-main", "emoji_type": "EYES"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(add_rx["reaction_id"], "rx_new_1");

    let list_rx: Value = client
        .get(format!(
            "{admin_url}/messages/om_rx/reactions?emoji=EYES&self_only=true"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list_rx["items"].as_array().unwrap().len(), 1);
    assert_eq!(list_rx["items"][0]["reaction_id"], "rx_bot_1");

    let del_rx_id = client
        .delete(format!("{admin_url}/messages/om_rx/reactions/rx_bot_1"))
        .send()
        .await
        .unwrap();
    assert_eq!(del_rx_id.status(), 200);

    let del_rx_emoji: Value = client
        .delete(format!("{admin_url}/messages/om_rx/reactions?emoji=EYES"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(del_rx_emoji["deleted"], true);
    assert_eq!(del_rx_emoji["reaction_id"], "rx_bot_1");

    let del_rx_missing = client
        .delete(format!(
            "{admin_url}/messages/om_rx/reactions?emoji=THUMBSUP"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(del_rx_missing.status(), 404);

    // History messages (chat & thread) + limit 100 hard cap + timestamp validation
    let hist_chat: Value = client
        .get(format!(
            "{admin_url}/chats/oc_1/messages?limit=20&since=2023-11-14T22:00:00Z&until=1700003600&sort=desc"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hist_chat["messages"].as_array().unwrap().len(), 1);

    let hist_thread = client
        .get(format!(
            "{admin_url}/threads/omt_1/messages?limit=50&sort=asc"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(hist_thread.status(), 200);

    assert_eq!(
        client
            .get(format!("{admin_url}/chats/oc_1/messages?limit=101"))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        client
            .get(format!(
                "{admin_url}/chats/oc_1/messages?since=2000&until=1000"
            ))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        client
            .get(format!("{admin_url}/chats/oc_1/messages?since=not-a-date"))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );

    // Pins
    let pin_add: Value = client
        .post(format!("{admin_url}/pins"))
        .json(&json!({"message_id": "om_pin_1"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pin_add["pin"]["message_id"], "om_pin_1");
    let pin_list: Value = client
        .get(format!("{admin_url}/pins?chat_id=oc_1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pin_list["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        client
            .delete(format!("{admin_url}/pins/om_pin_1"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // Chats list / info / members
    let chats: Value = client
        .get(format!("{admin_url}/chats"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(chats["items"][0]["chat_id"], "oc_1");

    let chat_info: Value = client
        .get(format!("{admin_url}/chats/oc_1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(chat_info["chat"]["name"], "Ops");

    let members: Value = client
        .get(format!(
            "{admin_url}/chats/oc_1/members?limit=100&contains=ou_alice"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(members["is_member"], true);

    // Media download (image & file)
    let img_resp = client
        .get(format!(
            "{admin_url}/messages/om_img/resources/img_key_1?type=image"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(img_resp.status(), 200);
    assert_eq!(img_resp.headers()["content-type"], "image/png");
    assert_eq!(
        img_resp.bytes().await.unwrap(),
        Bytes::from_static(b"\x89PNGmockdata")
    );

    let file_resp = client
        .get(format!(
            "{admin_url}/messages/om_file/resources/file_key_1?type=file"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(file_resp.status(), 200);
    assert_eq!(
        file_resp.bytes().await.unwrap(),
        Bytes::from_static(b"%PDF-mock")
    );

    assert_eq!(
        client
            .get(format!(
                "{admin_url}/messages/om_file/resources/file_key_1?type=audio"
            ))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );

    // Forwards: single (target), merge (direct chat_id), thread (owner)
    let fwd_single: Value = client
        .post(format!("{admin_url}/messages/forward"))
        .json(&json!({
            "message_id": "om_fwd_1",
            "destination": {"mode": "target", "target_id": "oncall"}
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fwd_single["message_id"], "om_fwd_out");

    let fwd_merge: Value = client
        .post(format!("{admin_url}/messages/merge-forward"))
        .json(&json!({
            "message_ids": ["om_1", "om_2"],
            "destination": {"mode": "direct", "receive_id_type": "chat_id", "receive_id": "oc_dst"}
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fwd_merge["message_id"], "om_merge_out");

    let fwd_thread: Value = client
        .post(format!("{admin_url}/threads/omt_1/forward"))
        .json(&json!({"destination": {"mode": "owner"}}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fwd_thread["message_id"], "om_thread_out");

    // Provider scopes
    let scopes: Value = client
        .get(format!("{admin_url}/providers/feishu-main/scopes"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(scopes["granted_count"], 1);
    assert_eq!(scopes["ungranted_count"], 1);

    admin_task.abort();
    feishu_task.abort();
}

#[test]
fn lifecycle_sync_events_update_local_stores_without_llm_dispatch() {
    let temp = tempfile::tempdir().unwrap();
    let service = ImGatewayService::new(temp.path());
    setup_provider(&service, "http://127.0.0.1:9/open-apis", false);
    let provider = service.provider_store.get("feishu-main").unwrap();
    let client = service.provider_client(&provider);

    service
        .message_log_store
        .add(ImMessageLog {
            id: "log_sync".to_string(),
            provider_id: "feishu-main".to_string(),
            direction: MessageDirection::Outbound,
            status: MessageStatus::Success,
            timestamp: 1_700_000_000_000,
            target_id: Some("oc_1".to_string()),
            target_name: None,
            message_id: Some("om_sync_1".to_string()),
            msg_type: Some("post".to_string()),
            content_preview: Some("old".to_string()),
            content: Some("old".to_string()),
            trigger: None,
            error: None,
            sender_open_id: None,
            event_id: None,
            reaction_added: None,
        })
        .unwrap();

    let recalled = normalize_feishu_event(
        &json!({
            "header": {"event_id": "ev_r1", "event_type": "im.message.recalled_v1"},
            "event": {"message_id": "om_sync_1", "chat_id": "oc_1"}
        }),
        "feishu-main",
    )
    .unwrap();
    assert_eq!(recalled.event_type, MESSAGE_RECALLED_EVENT_TYPE);
    assert!(chat_ops::handle_feishu_lifecycle_sync_event(
        &client,
        &provider,
        &recalled,
        &service.event_store,
        &service.group_context_store,
        &service.message_log_store,
    ));
    assert_eq!(
        service.message_log_store.list_by_provider("feishu-main")[0].status,
        MessageStatus::Recalled
    );

    let reaction_del = normalize_feishu_event(
        &json!({
            "header": {"event_id": "ev_rd1", "event_type": "im.message.reaction.deleted_v1"},
            "event": {
                "message_id": "om_sync_1",
                "operator_type": "user",
                "user_id": {"open_id": "ou_alice"},
                "reaction_type": {"emoji_type": "OK"}
            }
        }),
        "feishu-main",
    )
    .unwrap();
    assert_eq!(reaction_del.event_type, MESSAGE_REACTION_DELETED_EVENT_TYPE);
    assert!(chat_ops::handle_feishu_lifecycle_sync_event(
        &client,
        &provider,
        &reaction_del,
        &service.event_store,
        &service.group_context_store,
        &service.message_log_store,
    ));

    let initial_msg = normalize_feishu_event(
        &json!({
            "header": {"event_id": "ev_seed_1", "event_type": "im.message.receive_v1"},
            "event": {
                "sender": {"sender_id": {"open_id": "ou_alice"}, "sender_type": "user"},
                "message": {
                    "message_id": "om_seed_1",
                    "chat_id": "oc_1",
                    "chat_type": "group",
                    "message_type": "text",
                    "content": "{\"text\":\"seed\"}"
                }
            }
        }),
        "feishu-main",
    )
    .unwrap();
    service
        .group_context_store
        .record_event(&initial_msg, "user")
        .unwrap();

    let chat_upd = normalize_feishu_event(
        &json!({
            "header": {"event_id": "ev_cu1", "event_type": "im.chat.updated_v1"},
            "event": {
                "chat_id": "oc_1",
                "operator_id": {"open_id": "ou_owner"},
                "after_change": {"name": "New Team Name"}
            }
        }),
        "feishu-main",
    )
    .unwrap();
    assert_eq!(chat_upd.event_type, CHAT_UPDATED_EVENT_TYPE);
    assert!(chat_ops::handle_feishu_lifecycle_sync_event(
        &client,
        &provider,
        &chat_upd,
        &service.event_store,
        &service.group_context_store,
        &service.message_log_store,
    ));
    assert_eq!(
        service
            .group_context_store
            .chat_name("feishu-main", "oc_1")
            .unwrap()
            .as_deref(),
        Some("New Team Name")
    );
    assert_eq!(service.event_store.list().len(), 3);
    assert!(!chat_ops::handle_feishu_lifecycle_sync_event(
        &client,
        &provider,
        &initial_msg,
        &service.event_store,
        &service.group_context_store,
        &service.message_log_store,
    ));
}

#[tokio::test]
async fn admin_http_validation_provider_resolution_and_method_errors() {
    let _test_guard = IM_GATEWAY_TEST_ENV_LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await;
    let _loopback_guard = EnvVarGuard::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
    let (feishu_url, feishu_task) = spawn_mock_feishu_api().await;
    let temp = tempfile::tempdir().unwrap();
    let service = Arc::new(ImGatewayService::new(temp.path()));
    let (admin_url, admin_task) = spawn_admin_gateway_server(Arc::clone(&service)).await;
    let client = reqwest::Client::new();

    // 0 Feishu providers -> 400; missing explicit -> 404
    assert_eq!(
        client
            .get(format!("{admin_url}/chats"))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        client
            .get(format!("{admin_url}/chats?provider_id=missing"))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );

    setup_provider(&service, &feishu_url, false);
    service
        .provider_store
        .add(ImProviderConfig {
            id: "feishu-disabled".to_string(),
            provider_type: ImProviderType::Feishu,
            display_name: "Disabled".to_string(),
            enabled: false,
            base_url: Some(feishu_url.clone()),
            app_id: Some("cli_dis".to_string()),
            secret_ref: Some("sec".to_string()),
            owner_open_id: None,
            owner_auth_enabled: true,
            non_owner_dm_policy: Default::default(),
            event_connection_enabled: false,
            event_types: Vec::new(),
            agent_config: None,
            group_thread_auto_follow: None,
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();
    service
        .provider_store
        .add(ImProviderConfig {
            id: "weixin-1".to_string(),
            provider_type: ImProviderType::Weixin,
            display_name: "Weixin".to_string(),
            enabled: true,
            base_url: None,
            app_id: None,
            secret_ref: None,
            owner_open_id: None,
            owner_auth_enabled: true,
            non_owner_dm_policy: Default::default(),
            event_connection_enabled: false,
            event_types: Vec::new(),
            agent_config: None,
            group_thread_auto_follow: None,
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();
    service
        .target_store
        .add(ImTarget {
            id: "disabled-target".to_string(),
            provider_id: "feishu-main".to_string(),
            display_name: "Disabled Target".to_string(),
            receive_id_type: "chat_id".to_string(),
            receive_id: "oc_x".to_string(),
            default_msg_type: "text".to_string(),
            enabled: false,
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();
    service
        .target_store
        .add(ImTarget {
            id: "other-provider-target".to_string(),
            provider_id: "weixin-1".to_string(),
            display_name: "Other".to_string(),
            receive_id_type: "open_id".to_string(),
            receive_id: "wx_1".to_string(),
            default_msg_type: "text".to_string(),
            enabled: true,
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();

    assert_eq!(
        client
            .get(format!("{admin_url}/chats?provider_id=feishu-disabled"))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        client
            .get(format!("{admin_url}/providers/weixin-1/scopes"))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        client
            .post(format!("{admin_url}/providers/feishu-main/scopes"))
            .send()
            .await
            .unwrap()
            .status(),
        405
    );

    // Edit validation errors
    for payload in [
        json!({"provider_id": "feishu-main", "kind": "text"}),
        json!({"provider_id": "feishu-main", "kind": "post", "text": "   "}),
        json!({"provider_id": "feishu-main", "kind": "card"}),
        json!({"provider_id": "feishu-main", "kind": "card", "card": "not-an-object"}),
    ] {
        assert_eq!(
            client
                .patch(format!("{admin_url}/messages/om_edit_1"))
                .json(&payload)
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
    }

    // Reaction validation errors
    assert_eq!(
        client
            .post(format!("{admin_url}/messages/om_rx/reactions"))
            .json(&json!({"provider_id": "feishu-main", "emoji_type": "  "}))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        client
            .get(format!("{admin_url}/messages/om_rx/reactions?page_size=99"))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        client
            .delete(format!("{admin_url}/messages/om_rx/reactions"))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );

    // Forward destination validation errors
    for payload in [
        json!({"message_id": "", "destination": {"mode": "owner"}}),
        json!({"message_id": "om_1"}),
        json!({"message_id": "om_1", "destination": {"mode": "target", "target_id": "missing"}}),
        json!({"message_id": "om_1", "destination": {"mode": "target", "target_id": "disabled-target"}}),
        json!({"message_id": "om_1", "destination": {"mode": "target", "target_id": "other-provider-target"}}),
        json!({"message_id": "om_1", "destination": {"mode": "direct", "receive_id_type": "", "receive_id": "oc_1"}}),
        json!({"message_id": "om_1", "destination": {"mode": "direct", "receive_id_type": "bogus", "receive_id": "oc_1"}}),
    ] {
        let st = client
            .post(format!("{admin_url}/messages/forward"))
            .json(&payload)
            .send()
            .await
            .unwrap()
            .status();
        assert!(st == 400 || st == 404, "expected 400/404, got {st}");
    }
    assert_eq!(
        client
            .post(format!("{admin_url}/messages/merge-forward"))
            .json(&json!({"message_ids": [], "destination": {"mode": "owner"}}))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        client
            .post(format!("{admin_url}/messages/forward"))
            .json(&json!({"message_id": "om_fwd_1", "target_id": "owner"}))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .post(format!("{admin_url}/messages/forward"))
            .json(&json!({"message_id": "om_fwd_1", "target_id": "oncall"}))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // Chat / Thread / Pin validation & 404 / 405
    assert_eq!(
        client
            .get(format!("{admin_url}/chats?page_size=200"))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        client
            .get(format!("{admin_url}/chats/oc_1/members?limit=999"))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        client
            .get(format!("{admin_url}/chats/oc_1/messages?sort=invalid"))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        client
            .get(format!("{admin_url}/pins"))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        client
            .get(format!("{admin_url}/pins?chat_id=oc_1&page_size=99"))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        client
            .post(format!("{admin_url}/pins"))
            .json(&json!({"message_id": "  "}))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    for (method_name, url) in [
        ("POST", format!("{admin_url}/chats")),
        ("POST", format!("{admin_url}/chats/oc_1")),
        ("POST", format!("{admin_url}/chats/oc_1/members")),
        ("POST", format!("{admin_url}/chats/oc_1/messages")),
        ("POST", format!("{admin_url}/threads/omt_1/messages")),
        ("GET", format!("{admin_url}/threads/omt_1/forward")),
        ("PUT", format!("{admin_url}/pins")),
        ("GET", format!("{admin_url}/pins/om_1")),
        ("GET", format!("{admin_url}/messages/forward")),
        ("GET", format!("{admin_url}/messages/merge-forward")),
        ("PUT", format!("{admin_url}/messages/om_1")),
        ("PUT", format!("{admin_url}/messages/om_1/reactions")),
        ("GET", format!("{admin_url}/messages/om_1/reactions/rx_1")),
        ("POST", format!("{admin_url}/messages/om_1/resources/fk_1")),
    ] {
        let req = client.request(
            reqwest::Method::from_bytes(method_name.as_bytes()).unwrap(),
            &url,
        );
        assert_eq!(
            req.send().await.unwrap().status(),
            405,
            "{method_name} {url}"
        );
    }
    for url in [
        format!("{admin_url}/chats/oc_1/unknown"),
        format!("{admin_url}/threads/omt_1/unknown"),
        format!("{admin_url}/pins/a/b"),
        format!("{admin_url}/messages/a/b/c/d"),
    ] {
        assert_eq!(
            client.get(&url).send().await.unwrap().status(),
            404,
            "{url}"
        );
    }

    // Multiple enabled Feishu providers -> 400 ambiguity
    service
        .provider_store
        .add(ImProviderConfig {
            id: "feishu-second".to_string(),
            provider_type: ImProviderType::Feishu,
            display_name: "Second".to_string(),
            enabled: true,
            base_url: Some(feishu_url),
            app_id: Some("cli_2".to_string()),
            secret_ref: Some("sec".to_string()),
            owner_open_id: None,
            owner_auth_enabled: true,
            non_owner_dm_policy: Default::default(),
            event_connection_enabled: false,
            event_types: Vec::new(),
            agent_config: None,
            group_thread_auto_follow: None,
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();
    assert_eq!(
        client
            .get(format!("{admin_url}/chats"))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );

    // Unverified remote sender -> 403
    assert_eq!(
        client
            .delete(format!(
                "{admin_url}/messages/om_unmocked_missing?provider_id=feishu-main"
            ))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );

    // Path/query injection via percent-encoded segments -> 400
    for bad_url in [
        format!("{admin_url}/messages/..%2Fsecret?provider_id=feishu-main"),
        format!(
            "{admin_url}/messages/om_1/resources/fk%3Fextra=1?provider_id=feishu-main&type=file"
        ),
        format!("{admin_url}/chats/oc%2F1?provider_id=feishu-main"),
        format!("{admin_url}/threads/omt%231/messages?provider_id=feishu-main"),
    ] {
        assert_eq!(
            client.get(&bad_url).send().await.unwrap().status(),
            400,
            "expected 400 for {bad_url}"
        );
    }

    admin_task.abort();
    feishu_task.abort();
}
