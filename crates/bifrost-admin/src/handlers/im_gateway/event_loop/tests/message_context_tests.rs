use super::*;

#[tokio::test]
async fn feishu_expands_current_message_and_denies_other_chats() {
    let (base_url, _, _, server) = spawn_referenced_file_server().await;
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.base_url = Some(base_url);
    let mut event = group_test_event(&provider.id, "om_forward", "[合并转发]", false, 1);
    event.message.as_mut().unwrap().raw_type = Some("merge_forward".into());
    let mut foreign = event.clone();
    foreign.source.chat_id = Some("oc_other".into());
    expand_inbound(&client, &provider, &mut foreign).await;
    assert!(foreign.message.unwrap().text.contains("拒绝展开"));
    expand_inbound(&client, &provider, &mut event).await;
    let message = event.message.as_ref().unwrap();
    assert!(message.text.contains("review now"));
    assert_eq!(message.images[0].file_key, "img_new");
    assert!(message.mentions.is_empty());
    event.source.message_id = Some("missing".into());
    expand_inbound(&client, &provider, &mut event).await;
    assert!(event.message.unwrap().text.contains("无法展开"));
    server.abort();
}

#[tokio::test]
async fn feishu_direct_quote_downloads_original_resources_and_reports_errors() {
    let temp = tempfile::tempdir().unwrap();
    let store = Arc::new(ImMessageLogStore::new(temp.path()));
    let (base_url, _, _, server) = spawn_referenced_file_server().await;
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.base_url = Some(base_url);
    let mut event = group_test_event(&provider.id, "trigger", "inspect", false, 1);
    event.source.chat_type = Some("p2p".into());
    event.message.as_mut().unwrap().parent_id = Some("om_quoted_file".into());
    store
        .add(ImMessageLog {
            id: "old".into(),
            provider_id: provider.id.clone(),
            direction: MessageDirection::Inbound,
            status: MessageStatus::Success,
            timestamp: now_ms(),
            target_id: None,
            target_name: None,
            message_id: Some("om_quoted_file".into()),
            msg_type: Some("file".into()),
            content_preview: Some("stale".into()),
            content: None,
            trigger: None,
            error: None,
            sender_open_id: event.source.user_id.clone(),
            event_id: None,
            reaction_added: None,
        })
        .unwrap();
    let (mut text, _, resources) =
        resolve_p2p_quoted_message_and_tasks(&client, &provider, &event, &store, None, None).await;
    let (_, files, notices) = hydrate_quote(&client, &provider, resources, &mut text).await;
    assert!(notices.is_empty() && files[0].data_base64.is_some());
    assert!(!text.contains("stale"));
    assert!(text.contains("inspect") && text.contains("1 个文件"));
    event.source.chat_id = Some("other".into());
    let (text, _, resources) =
        resolve_p2p_quoted_message_and_tasks(&client, &provider, &event, &store, None, None).await;
    assert!(resources.is_none() && text.contains("拒绝读取"));
    event.message.as_mut().unwrap().parent_id = Some("missing".into());
    let (text, _, resources) =
        resolve_p2p_quoted_message_and_tasks(&client, &provider, &event, &store, None, None).await;
    assert!(resources.is_none() && text.contains("无法读取"));
    server.abort();
}

#[tokio::test]
async fn feishu_topic_root_file_rehydrates_after_redelivery() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let (base_url, reads, downloads, server) = spawn_referenced_file_server().await;
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.base_url = Some(base_url);
    let mut event = group_test_event(&provider.id, "trigger", "@_user_1 inspect", true, 1);
    let msg = event.message.as_mut().unwrap();
    msg.thread_id = Some("thread".into());
    msg.root_id = Some("om_quoted_file".into());
    msg.parent_id = Some("other".into());
    for _ in 0..2 {
        let dispatch = prepare_group_inbound_dispatch(&client, &provider, &event, &store, false)
            .await
            .unwrap()
            .unwrap();
        assert!(dispatch.message_text.contains("1 个文件"));
        assert!(dispatch.referenced_files[0].data_base64.is_some());
    }
    let mut next = group_test_event(&provider.id, "next", "@_user_1", true, 2);
    next.message.as_mut().unwrap().files.push(ImFileAttachment {
        file_key: "file_next".into(),
        ..Default::default()
    });
    let next_dispatch = prepare_group_inbound_dispatch(&client, &provider, &next, &store, false)
        .await
        .unwrap()
        .unwrap();
    assert!(next_dispatch.message_text.contains("请阅读附件"));
    assert_eq!(
        store
            .existing_turn(&provider.id, "next")
            .unwrap()
            .unwrap()
            .message_count,
        1
    );
    assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(downloads.load(std::sync::atomic::Ordering::SeqCst), 2);
    server.abort();
}

async fn spawn_merge_forward_fixture_server() -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let service = hyper::service::service_fn(
                    |request: hyper::Request<hyper::body::Incoming>| async move {
                        let path = request.uri().path();
                        let (status, content_type, body) = if path
                            .ends_with("/auth/v3/tenant_access_token/internal")
                        {
                            (
                                hyper::StatusCode::OK,
                                "application/json",
                                bytes::Bytes::from_static(
                                    br#"{"code":0,"tenant_access_token":"token","expire":7200}"#,
                                ),
                            )
                        } else if path.ends_with("/im/v1/messages/om_mf_inbound")
                            || path.ends_with("/im/v1/messages/om_mf_quoted")
                        {
                            let msg_id = if path.ends_with("om_mf_inbound") {
                                "om_mf_inbound"
                            } else {
                                "om_mf_quoted"
                            };
                            let chat_id = if path.ends_with("om_mf_inbound") {
                                "oc_p2p"
                            } else {
                                "oc_group"
                            };
                            let payload = serde_json::json!({
                                "code": 0,
                                "data": {
                                    "items": [
                                        {
                                            "message_id": msg_id,
                                            "chat_id": chat_id,
                                            "msg_type": "merge_forward",
                                            "sender": {"id": "ou_owner", "sender_type": "user"},
                                            "body": {"content": "Merged and Forwarded Message"},
                                            "create_time": "1710000010000"
                                        },
                                        {
                                            "message_id": "om_mf_sub_text",
                                            "upper_message_id": msg_id,
                                            "chat_id": chat_id,
                                            "msg_type": "text",
                                            "sender": {"id": "ou_alice", "sender_type": "user"},
                                            "body": {"content": r#"{"text":"请排查这个线上报警"}"#},
                                            "create_time": "1710000001000"
                                        },
                                        {
                                            "message_id": "om_mf_sub_img",
                                            "upper_message_id": msg_id,
                                            "chat_id": chat_id,
                                            "msg_type": "image",
                                            "sender": {"id": "ou_alice", "sender_type": "user"},
                                            "body": {"content": r#"{"image_key":"img_sub_1"}"#},
                                            "create_time": "1710000002000"
                                        }
                                    ]
                                }
                            });
                            (
                                hyper::StatusCode::OK,
                                "application/json",
                                bytes::Bytes::from(payload.to_string()),
                            )
                        } else if path
                            .ends_with("/im/v1/messages/om_mf_inbound/resources/img_sub_1")
                            || path.ends_with("/im/v1/messages/om_mf_quoted/resources/img_sub_1")
                        {
                            (
                                hyper::StatusCode::OK,
                                "image/png",
                                bytes::Bytes::from_static(b"png-bytes"),
                            )
                        } else if path.ends_with("/bot/v3/info") {
                            (
                                hyper::StatusCode::OK,
                                "application/json",
                                bytes::Bytes::from_static(
                                    br#"{"code":0,"bot":{"open_id":"ou_bot","app_name":"Bifrost"}}"#,
                                ),
                            )
                        } else if path.ends_with("/im/v1/messages/om_mf_fail") {
                            (
                                hyper::StatusCode::OK,
                                "application/json",
                                bytes::Bytes::from_static(
                                    br#"{"code":230027,"msg":"Lack of necessary permissions"}"#,
                                ),
                            )
                        } else {
                            (
                                hyper::StatusCode::OK,
                                "application/json",
                                bytes::Bytes::from_static(
                                    br#"{"code":0,"data":{"name":"Engineering"}}"#,
                                ),
                            )
                        };
                        Ok::<_, hyper::Error>(
                            hyper::Response::builder()
                                .status(status)
                                .header("Content-Type", content_type)
                                .body(http_body_util::Full::new(body))
                                .unwrap(),
                        )
                    },
                );
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    (format!("http://{address}/open-apis"), task)
}

#[tokio::test]
async fn hydrate_feishu_inbound_merge_forward_expands_children_and_falls_back_on_error() {
    let (base_url, server) = spawn_merge_forward_fixture_server().await;
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.base_url = Some(base_url);

    let mut inbound = ImEvent {
        event_id: "evt_mf_1".to_string(),
        provider_id: provider.id.clone(),
        provider_type: crate::im_gateway::types::ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: crate::im_gateway::types::ImEventSource {
            chat_id: Some("oc_p2p".to_string()),
            chat_type: Some("p2p".to_string()),
            user_id: Some("ou_owner".to_string()),
            user_name: None,
            sender_type: Some("user".to_string()),
            message_id: Some("om_mf_inbound".to_string()),
        },
        message: Some(crate::im_gateway::types::ImEventMessage {
            text: String::new(),
            raw_type: Some("merge_forward".to_string()),
            raw_content: Some(serde_json::json!({"content": "Merged and Forwarded Message"})),
            ..Default::default()
        }),
        received_at: 1,
        raw_digest: None,
    };

    expand_inbound(&client, &provider, &mut inbound).await;
    let msg = inbound.message.as_ref().unwrap();
    assert!(msg.text.contains("[合并转发消息（共 2 条子消息）]"));
    assert!(msg.text.contains("请排查这个线上报警"));
    assert_eq!(msg.images.len(), 1);
    assert_eq!(msg.images[0].file_key, "img_sub_1");
    assert_eq!(
        msg.images[0].source_message_id.as_deref(),
        Some("om_mf_sub_img")
    );

    let resolved_images = resolve_event_images(&client, &provider, &inbound, &msg.images).await;
    assert_eq!(resolved_images.len(), 1);
    assert_eq!(resolved_images[0].mime_type, "image/png");

    let mut failing = inbound.clone();
    failing.source.message_id = Some("om_mf_fail".to_string());
    failing.message.as_mut().unwrap().text.clear();
    failing.message.as_mut().unwrap().images.clear();
    expand_inbound(&client, &provider, &mut failing).await;
    assert!(failing.message.as_ref().unwrap().text.contains("无法展开"));

    server.abort();
}

#[tokio::test]
async fn p2p_and_group_quoting_merge_forward_expands_text_and_child_attachments() {
    let (base_url, server) = spawn_merge_forward_fixture_server().await;
    let temp = tempfile::tempdir().unwrap();
    let service = crate::handlers::im_gateway::ImGatewayService::new(temp.path());
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.base_url = Some(base_url);

    let p2p_quote = ImEvent {
        event_id: "evt_p2p_quote_mf".to_string(),
        provider_id: provider.id.clone(),
        provider_type: crate::im_gateway::types::ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: crate::im_gateway::types::ImEventSource {
            chat_id: Some("oc_p2p".to_string()),
            chat_type: Some("p2p".to_string()),
            user_id: Some("ou_owner".to_string()),
            message_id: Some("om_p2p_reply".to_string()),
            ..Default::default()
        },
        message: Some(crate::im_gateway::types::ImEventMessage {
            text: "请总结上面这段聊天记录".to_string(),
            parent_id: Some("om_mf_inbound".to_string()),
            raw_type: Some("text".to_string()),
            ..Default::default()
        }),
        received_at: 2,
        raw_digest: None,
    };
    let resolved = prepare_p2p_dispatch(
        &client,
        &provider,
        &p2p_quote,
        &service.message_log_store,
        None,
        None,
    )
    .await;
    assert!(resolved
        .message_text
        .contains("[合并转发消息（共 2 条子消息）]"));
    assert!(resolved.message_text.contains("请排查这个线上报警"));
    assert!(resolved.message_text.contains("请总结上面这段聊天记录"));
    assert_eq!(resolved.referenced_images.len(), 1);
    assert_eq!(resolved.referenced_images[0].file_key, "img_sub_1");
    assert!(resolved.referenced_images[0].data_base64.is_some());

    let mut group_quote =
        group_test_event(&provider.id, "om_grp_reply", "@_user_1 帮我分析", true, 3);
    group_quote.message.as_mut().unwrap().parent_id = Some("om_mf_quoted".to_string());
    let dispatch = prepare_group_inbound_dispatch(
        &client,
        &provider,
        &group_quote,
        &service.group_context_store,
        false,
    )
    .await
    .expect("group quote merge_forward")
    .unwrap();
    assert!(dispatch.message_text.contains("请排查这个线上报警"));
    assert_eq!(dispatch.referenced_images.len(), 1);
    assert_eq!(dispatch.referenced_images[0].file_key, "img_sub_1");
    assert!(dispatch.referenced_images[0].data_base64.is_some());

    let mut topic_reply = group_test_event(
        &provider.id,
        "om_topic_mf_reply",
        "@_user_1 展开看下",
        true,
        4,
    );
    {
        let msg = topic_reply.message.as_mut().unwrap();
        msg.root_id = Some("om_mf_quoted".to_string());
        msg.parent_id = Some("om_mf_quoted".to_string());
        msg.thread_id = Some("omt_mf_topic".to_string());
    }
    let topic_dispatch = prepare_group_inbound_dispatch(
        &client,
        &provider,
        &topic_reply,
        &service.group_context_store,
        false,
    )
    .await
    .expect("topic root merge_forward")
    .unwrap();
    assert!(topic_dispatch.message_text.contains("请排查这个线上报警"));
    assert_eq!(topic_dispatch.referenced_images.len(), 1);
    assert_eq!(topic_dispatch.referenced_images[0].file_key, "img_sub_1");

    let mut wx_provider = provider.clone();
    wx_provider.provider_type = crate::im_gateway::types::ImProviderType::Weixin;
    let mut no_op_event = p2p_quote.clone();
    expand_inbound(&client, &wx_provider, &mut no_op_event).await;
    no_op_event.source.message_id = None;
    expand_inbound(&client, &provider, &mut no_op_event).await;

    let mut wrong_chat = ImEvent {
        event_id: "evt_wrong_chat".to_string(),
        provider_id: provider.id.clone(),
        provider_type: crate::im_gateway::types::ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: crate::im_gateway::types::ImEventSource {
            chat_id: Some("oc_other_chat".to_string()),
            chat_type: Some("p2p".to_string()),
            user_id: Some("ou_owner".to_string()),
            message_id: Some("om_mf_inbound".to_string()),
            ..Default::default()
        },
        message: Some(crate::im_gateway::types::ImEventMessage {
            text: String::new(),
            raw_type: Some("merge_forward".to_string()),
            ..Default::default()
        }),
        received_at: 5,
        raw_digest: None,
    };
    expand_inbound(&client, &provider, &mut wrong_chat).await;
    assert!(wrong_chat
        .message
        .as_ref()
        .unwrap()
        .text
        .contains("拒绝展开"));

    let session_key = session_key_for_provider_event(&provider, &p2p_quote);
    let active = service.agent_session_manager.take_session(&session_key);
    handle_concurrent_event_during_chat(
        &p2p_quote,
        &provider,
        &session_key,
        &service.queue_manager,
        &client,
        &service.message_log_store,
        &service.agent_session_manager,
        &service.progress_registry,
        &service.agent_config_store,
        &service.provider_store,
        &service.event_store,
        &service.group_context_store,
        &service.external_cli_config_store,
        BusyMessageDefaultMode::Queue,
    )
    .await;
    let queued = service.queue_manager.queue_status(&session_key);
    assert_eq!(queued.len(), 1);
    assert!(queued[0].message.contains("请排查这个线上报警"));

    let concurrent_mf = ImEvent {
        event_id: "evt_concurrent_mf".to_string(),
        provider_id: provider.id.clone(),
        provider_type: crate::im_gateway::types::ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: crate::im_gateway::types::ImEventSource {
            chat_id: Some("oc_p2p".to_string()),
            chat_type: Some("p2p".to_string()),
            user_id: Some("ou_owner".to_string()),
            message_id: Some("om_mf_inbound".to_string()),
            ..Default::default()
        },
        message: Some(crate::im_gateway::types::ImEventMessage {
            text: String::new(),
            raw_type: Some("merge_forward".to_string()),
            ..Default::default()
        }),
        received_at: 6,
        raw_digest: None,
    };
    handle_concurrent_event_during_chat(
        &concurrent_mf,
        &provider,
        &session_key,
        &service.queue_manager,
        &client,
        &service.message_log_store,
        &service.agent_session_manager,
        &service.progress_registry,
        &service.agent_config_store,
        &service.provider_store,
        &service.event_store,
        &service.group_context_store,
        &service.external_cli_config_store,
        BusyMessageDefaultMode::Queue,
    )
    .await;
    let queued_after = service.queue_manager.queue_status(&session_key);
    assert_eq!(queued_after.len(), 2);
    assert!(queued_after[1].message.contains("请排查这个线上报警"));
    service.agent_session_manager.return_session(active);

    server.abort();
}
