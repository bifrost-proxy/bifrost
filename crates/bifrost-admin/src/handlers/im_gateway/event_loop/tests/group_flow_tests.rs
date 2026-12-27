use super::*;

#[tokio::test]
async fn feishu_new_group_command_text_accepts_direct_and_group_commands_only() {
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-new-command-routing".to_string();
    provider.provider_type = crate::im_gateway::types::ImProviderType::Feishu;

    let mut direct = group_test_event(&provider.id, "direct", " /new 发布群 ", false, 1);
    direct.source.chat_type = Some("p2p".to_string());
    assert_eq!(
        feishu_new_group_command_text(&client, &provider, &direct).await,
        Some("/new 发布群".to_string())
    );

    let group = group_test_event(&provider.id, "group", "/new 项目 群", false, 2);
    assert_eq!(
        feishu_new_group_command_text(&client, &provider, &group).await,
        Some("/new 项目 群".to_string())
    );

    let (base_url, identity_server) = spawn_group_lookup_server().await;
    provider.base_url = Some(base_url);
    provider.app_id = Some("cli_test".to_string());
    provider.secret_ref = Some("secret".to_string());
    let mentioned = group_test_event(&provider.id, "mentioned", "@_user_1 /new 讨论群", true, 3);
    assert_eq!(
        feishu_new_group_command_text(&client, &provider, &mentioned).await,
        Some("/new 讨论群".to_string())
    );
    identity_server.abort();

    let ordinary = group_test_event(&provider.id, "ordinary", "hello", false, 4);
    assert!(feishu_new_group_command_text(&client, &provider, &ordinary)
        .await
        .is_none());

    let mut empty = direct.clone();
    empty.message = None;
    assert!(feishu_new_group_command_text(&client, &provider, &empty)
        .await
        .is_none());

    let mut weixin_provider = provider.clone();
    weixin_provider.provider_type = crate::im_gateway::types::ImProviderType::Weixin;
    assert!(
        feishu_new_group_command_text(&client, &weixin_provider, &direct)
            .await
            .is_none()
    );
}

#[tokio::test]
async fn prepare_group_dispatch_covers_ambient_commands_triggers_and_duplicates() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-group-dispatch".to_string();
    provider.base_url = Some("http://127.0.0.1:9".to_string());
    provider.agent_config = Some(crate::im_gateway::types::ImProviderAgentConfig {
        group_reply_in_thread: Some(false),
        ..Default::default()
    });

    let ambient = group_test_event(&provider.id, "m1", "hello", false, 1);
    assert!(
        prepare_group_inbound_dispatch(&client, &provider, &ambient, &store, false)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store
            .chat_name(&provider.id, "oc_group")
            .unwrap()
            .as_deref(),
        Some("Engineering")
    );

    let clear = group_test_event(&provider.id, "m2", "/clear", false, 2);
    let clear_dispatch = prepare_group_inbound_dispatch(&client, &provider, &clear, &store, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(clear_dispatch.message_text, "/clear");
    assert!(clear_dispatch.group_turn_id.is_none());
    assert!(clear_dispatch.reset_group_context);

    let trigger = group_test_event(&provider.id, "m3", "@_user_1 investigate", true, 3);
    let dispatch = prepare_group_inbound_dispatch(&client, &provider, &trigger, &store, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        dispatch.session_key,
        crate::im_gateway::group_context::build_group_session_key(&provider.id, "oc_group")
    );
    assert!(dispatch.message_text.contains("investigate"));
    assert!(dispatch.message_text.contains("hello"));
    let turn_id = dispatch.group_turn_id.unwrap();
    store.mark_turn_completed(&turn_id, 4).unwrap();
    assert!(
        prepare_group_inbound_dispatch(&client, &provider, &trigger, &store, false)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn local_ready_topic_anchor_requires_current_bot_mention() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-local-topic-anchor".to_string();
    provider.base_url = Some("http://127.0.0.1:9".to_string());
    store
        .upsert_feishu_message_anchor(
            &crate::im_gateway::group_context::FeishuMessageAnchor {
                provider_id: provider.id.clone(),
                chat_id: "oc_group".to_string(),
                message_id: "root-card".to_string(),
                source_session_key: "source-session".to_string(),
                run_id: Some("run".to_string()),
                runner_id: "Codex".to_string(),
                adapter: "codex".to_string(),
                transport: "app_server".to_string(),
                external_thread_id: Some("codex-thread".to_string()),
                external_turn_id: Some("codex-turn".to_string()),
                checkpoint_thread_id: None,
                status: "ready".to_string(),
            },
            1,
        )
        .unwrap();
    let mut event = group_test_event(&provider.id, "topic-reply", "continue here", false, 2);
    let message = event.message.as_mut().unwrap();
    message.root_id = Some("root-card".to_string());
    message.parent_id = Some("root-card".to_string());
    message.thread_id = Some("topic-1".to_string());

    assert!(matches!(
        prepare_group_inbound_dispatch(&client, &provider, &event, &store, false)
            .await
            .unwrap(),
        GroupInboundDispatch::Ambient
    ));
    assert!(store
        .feishu_thread_binding(&provider.id, "oc_group", "topic-1")
        .unwrap()
        .is_none());

    let message = event.message.as_mut().unwrap();
    message.text = "@_user_1 continue here".to_string();
    message.mentions.push(crate::im_gateway::types::ImMention {
        key: "@_user_1".to_string(),
        open_id: Some("ou_bot".to_string()),
        name: Some("Bifrost".to_string()),
        tenant_key: None,
        is_bot: true,
    });
    let dispatch = prepare_group_inbound_dispatch(&client, &provider, &event, &store, false)
        .await
        .unwrap()
        .expect("an explicitly mentioned bot owns its anchored topic");
    assert_eq!(dispatch.message_text, "continue here");
    assert_eq!(
        dispatch.thread_anchor_message_id.as_deref(),
        Some("root-card")
    );
    assert!(dispatch.thread_fallback_message.is_none());
}

#[tokio::test]
async fn local_topic_commands_use_source_session_without_claiming_a_thread() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-local-topic-command".to_string();
    provider.base_url = Some("http://127.0.0.1:9".to_string());
    store
        .upsert_feishu_message_anchor(
            &crate::im_gateway::group_context::FeishuMessageAnchor {
                provider_id: provider.id.clone(),
                chat_id: "oc_group".to_string(),
                message_id: "root-command-card".to_string(),
                source_session_key: "source-session".to_string(),
                run_id: Some("run".to_string()),
                runner_id: "Codex".to_string(),
                adapter: "codex".to_string(),
                transport: "app_server".to_string(),
                external_thread_id: Some("codex-thread".to_string()),
                external_turn_id: Some("codex-turn".to_string()),
                checkpoint_thread_id: None,
                status: "ready".to_string(),
            },
            1,
        )
        .unwrap();

    let mut status = group_test_event(&provider.id, "topic-status", "@_user_1 /status", true, 2);
    let message = status.message.as_mut().unwrap();
    message.root_id = Some("root-command-card".to_string());
    message.parent_id = Some("root-command-card".to_string());
    message.thread_id = Some("topic-status".to_string());
    let dispatch = prepare_group_inbound_dispatch(&client, &provider, &status, &store, false)
        .await
        .unwrap()
        .expect("the command must target the source session");
    assert_eq!(dispatch.message_text, "/status");
    assert_eq!(dispatch.session_key, "source-session");
    assert!(dispatch.thread_anchor_message_id.is_none());
    assert!(store
        .feishu_thread_binding(&provider.id, "oc_group", "topic-status")
        .unwrap()
        .is_none());

    let mut queue = group_test_event(
        &provider.id,
        "topic-queue",
        "/q ask @_user_2 to review",
        false,
        3,
    );
    let message = queue.message.as_mut().unwrap();
    message.mentions.push(crate::im_gateway::types::ImMention {
        key: "@_user_2".to_string(),
        open_id: Some("ou_human".to_string()),
        name: Some("Reviewer".to_string()),
        tenant_key: None,
        is_bot: false,
    });
    message.root_id = Some("root-command-card".to_string());
    message.parent_id = Some("root-command-card".to_string());
    message.thread_id = Some("topic-queue".to_string());
    assert!(matches!(
        prepare_group_inbound_dispatch(&client, &provider, &queue, &store, false)
            .await
            .unwrap(),
        GroupInboundDispatch::Ambient
    ));
    assert!(store
        .feishu_thread_binding(&provider.id, "oc_group", "topic-queue")
        .unwrap()
        .is_none());

    let message = queue.message.as_mut().unwrap();
    message.text = "@_user_1 /q ask @_user_2 to review".to_string();
    message.mentions.push(crate::im_gateway::types::ImMention {
        key: "@_user_1".to_string(),
        open_id: Some("ou_bot".to_string()),
        name: Some("Bifrost".to_string()),
        tenant_key: None,
        is_bot: true,
    });
    let dispatch = prepare_group_inbound_dispatch(&client, &provider, &queue, &store, false)
        .await
        .unwrap()
        .expect("the command runs only after the current bot is mentioned");
    assert_eq!(
        dispatch.message_text,
        "/q ask <at id=ou_human>Reviewer</at> to review"
    );
    assert_eq!(dispatch.session_key, "source-session");
    assert!(dispatch.thread_anchor_message_id.is_none());
    assert!(store
        .feishu_thread_binding(&provider.id, "oc_group", "topic-queue")
        .unwrap()
        .is_none());

    let mut guide = group_test_event(
        &provider.id,
        "topic-guide",
        "@_user_1 /g ask @_user_2 to summarize",
        true,
        4,
    );
    let message = guide.message.as_mut().unwrap();
    message.mentions.push(crate::im_gateway::types::ImMention {
        key: "@_user_2".to_string(),
        open_id: Some("ou_human".to_string()),
        name: Some("Reviewer".to_string()),
        tenant_key: None,
        is_bot: false,
    });
    message.root_id = Some("root-command-card".to_string());
    message.parent_id = Some("root-command-card".to_string());
    message.thread_id = Some("topic-guide".to_string());
    let dispatch = prepare_group_inbound_dispatch(&client, &provider, &guide, &store, false)
        .await
        .unwrap()
        .expect("a guide command must stay on the source session");
    assert_eq!(
        dispatch.message_text,
        "/g ask <at id=ou_human>Reviewer</at> to summarize"
    );
    assert_eq!(dispatch.session_key, "source-session");
    assert!(dispatch.thread_anchor_message_id.is_none());
    assert!(store
        .feishu_thread_binding(&provider.id, "oc_group", "topic-guide")
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn bound_topic_does_not_capture_messages_addressed_to_another_bot() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let (base_url, identity_server) = spawn_group_lookup_server().await;
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-bound-topic-other-bot".to_string();
    provider.base_url = Some(base_url);
    provider.app_id = Some("cli_test".to_string());
    provider.secret_ref = Some("secret".to_string());
    let topic_session = crate::im_gateway::group_context::build_group_thread_session_key(
        &provider.id,
        "oc_group",
        "topic-1",
    );
    store
        .claim_feishu_thread_binding(
            &crate::im_gateway::group_context::FeishuThreadBinding {
                provider_id: provider.id.clone(),
                chat_id: "oc_group".to_string(),
                feishu_thread_id: "topic-1".to_string(),
                root_message_id: "root-card".to_string(),
                derived_session_key: topic_session,
                source_kind: "message_context".to_string(),
                source_message_id: "root-card".to_string(),
                source_adapter: None,
                source_thread_id: None,
                source_turn_id: None,
                trigger_message_id: "first".to_string(),
                initial_message: "first".to_string(),
                fallback_message: None,
                initial_event_json: None,
                state: "ready".to_string(),
                auto_follow: None,
                last_bot_active_at: None,
                last_observed_seq: 0,
            },
            1,
        )
        .unwrap();
    let mut event = group_test_event(
        &provider.id,
        "other-bot-message",
        "@_user_2 handle this",
        false,
        2,
    );
    let message = event.message.as_mut().unwrap();
    message.mentions.push(crate::im_gateway::types::ImMention {
        key: "@_user_2".to_string(),
        open_id: Some("ou_other_bot".to_string()),
        name: Some("Other Bot".to_string()),
        tenant_key: None,
        is_bot: true,
    });
    message.root_id = Some("root-card".to_string());
    message.parent_id = Some("root-card".to_string());
    message.thread_id = Some("topic-1".to_string());

    assert!(matches!(
        prepare_group_inbound_dispatch(&client, &provider, &event, &store, false)
            .await
            .unwrap(),
        GroupInboundDispatch::AddressedElsewhere
    ));
    assert_eq!(store.message_count(&provider.id, "oc_group").unwrap(), 0);

    let mut unmentioned = group_test_event(
        &provider.id,
        "unmentioned-bound-message",
        "continue without a mention",
        false,
        3,
    );
    let message = unmentioned.message.as_mut().unwrap();
    message.root_id = Some("root-card".to_string());
    message.parent_id = Some("root-card".to_string());
    message.thread_id = Some("topic-1".to_string());
    assert!(matches!(
        prepare_group_inbound_dispatch(&client, &provider, &unmentioned, &store, false)
            .await
            .unwrap(),
        GroupInboundDispatch::Ambient
    ));

    let mut current_bot = group_test_event(
        &provider.id,
        "current-bot-command",
        "@_user_1 /status",
        true,
        4,
    );
    let message = current_bot.message.as_mut().unwrap();
    message.root_id = Some("root-card".to_string());
    message.parent_id = Some("root-card".to_string());
    message.thread_id = Some("topic-1".to_string());
    let dispatch = prepare_group_inbound_dispatch(&client, &provider, &current_bot, &store, false)
        .await
        .unwrap()
        .expect("an existing topic keeps using its bound session");
    assert_eq!(dispatch.message_text, "/status");
    assert_eq!(
        dispatch.session_key,
        crate::im_gateway::group_context::build_group_thread_session_key(
            &provider.id,
            "oc_group",
            "topic-1",
        )
    );

    let non_feishu_client =
        ImProviderClient::Weixin(Arc::new(crate::im_gateway::weixin::WeixinProvider::new()));
    let mut event_without_resolved_identity = event.clone();
    let unresolved_message = event_without_resolved_identity.message.as_mut().unwrap();
    unresolved_message.text = "@_user_2 /help".to_string();
    unresolved_message.mentions[0].is_bot = false;
    assert!(matches!(
        prepare_group_inbound_dispatch(
            &non_feishu_client,
            &provider,
            &event_without_resolved_identity,
            &store,
            false
        )
        .await
        .unwrap(),
        GroupInboundDispatch::AddressedElsewhere
    ));
    identity_server.abort();
}

#[tokio::test]
async fn ordinary_topic_root_requires_mention_before_routing_command_to_group() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-topic-first-command".to_string();
    provider.base_url = Some("http://127.0.0.1:9".to_string());
    let mut event = group_test_event(&provider.id, "topic-help", "/help", false, 2);
    let message = event.message.as_mut().unwrap();
    message.root_id = Some("ordinary-root".to_string());
    message.parent_id = Some("ordinary-root".to_string());
    message.thread_id = Some("topic-help".to_string());

    assert!(matches!(
        prepare_group_inbound_dispatch(&client, &provider, &event, &store, false)
            .await
            .unwrap(),
        GroupInboundDispatch::Ambient
    ));
    let message = event.message.as_mut().unwrap();
    message.text = "@_user_1 /help".to_string();
    message.mentions.push(crate::im_gateway::types::ImMention {
        key: "@_user_1".to_string(),
        open_id: Some("ou_bot".to_string()),
        name: Some("Bifrost".to_string()),
        tenant_key: None,
        is_bot: true,
    });
    let dispatch = prepare_group_inbound_dispatch(&client, &provider, &event, &store, false)
        .await
        .unwrap()
        .expect("an explicitly addressed topic command must use the group session");
    assert_eq!(dispatch.message_text, "/help");
    assert_eq!(
        dispatch.session_key,
        crate::im_gateway::group_context::build_group_session_key(&provider.id, "oc_group")
    );
    assert!(dispatch.thread_anchor_message_id.is_none());
    assert!(store
        .feishu_thread_binding(&provider.id, "oc_group", "topic-help")
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn unknown_topic_rejects_ambient_and_other_bot_messages_before_initialization() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let client =
        ImProviderClient::Weixin(Arc::new(crate::im_gateway::weixin::WeixinProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-unknown-topic-routing".to_string();

    let mut ambient = group_test_event(&provider.id, "ambient-topic", "hello", false, 1);
    let ambient_message = ambient.message.as_mut().unwrap();
    ambient_message.root_id = Some("ordinary-root".to_string());
    ambient_message.parent_id = Some("ordinary-root".to_string());
    ambient_message.thread_id = Some("topic-routing".to_string());
    assert!(matches!(
        prepare_group_inbound_dispatch(&client, &provider, &ambient, &store, false)
            .await
            .unwrap(),
        GroupInboundDispatch::Ambient
    ));

    let mut other_bot = ambient;
    let other_bot_message = other_bot.message.as_mut().unwrap();
    other_bot_message.text = "@_user_2 /help".to_string();
    other_bot_message
        .mentions
        .push(crate::im_gateway::types::ImMention {
            key: "@_user_2".to_string(),
            open_id: Some("ou_other_bot".to_string()),
            name: Some("Other Bot".to_string()),
            tenant_key: None,
            is_bot: false,
        });
    assert!(matches!(
        prepare_group_inbound_dispatch(&client, &provider, &other_bot, &store, false)
            .await
            .unwrap(),
        GroupInboundDispatch::AddressedElsewhere
    ));
    assert!(store
        .feishu_thread_binding(&provider.id, "oc_group", "topic-routing")
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn topic_initialization_is_recovered_from_persisted_binding_after_restart() {
    let temp = tempfile::tempdir().unwrap();
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-topic-recovery".to_string();
    provider.base_url = Some("http://127.0.0.1:9".to_string());
    let mut event = group_test_event(
        &provider.id,
        "topic-trigger",
        "@_user_1 continue here",
        true,
        2,
    );
    let message = event.message.as_mut().unwrap();
    message.root_id = Some("root-card".to_string());
    message.parent_id = Some("root-card".to_string());
    message.thread_id = Some("topic-recovery".to_string());

    {
        let store = ImGroupContextStore::new(temp.path());
        store
            .upsert_feishu_message_anchor(
                &crate::im_gateway::group_context::FeishuMessageAnchor {
                    provider_id: provider.id.clone(),
                    chat_id: "oc_group".to_string(),
                    message_id: "root-card".to_string(),
                    source_session_key: "source-session".to_string(),
                    run_id: Some("run".to_string()),
                    runner_id: "Codex".to_string(),
                    adapter: "codex".to_string(),
                    transport: "app_server".to_string(),
                    external_thread_id: Some("codex-thread".to_string()),
                    external_turn_id: Some("codex-turn".to_string()),
                    checkpoint_thread_id: None,
                    status: "ready".to_string(),
                },
                1,
            )
            .unwrap();
        let first = prepare_group_inbound_dispatch(&client, &provider, &event, &store, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.message_text, "continue here");
    }

    let reopened = ImGroupContextStore::new(temp.path());
    let recovered = prepare_group_inbound_dispatch(&client, &provider, &event, &reopened, false)
        .await
        .unwrap()
        .expect("redelivered first topic event must recover initialization");
    assert_eq!(recovered.message_text, "continue here");
    assert_eq!(
        recovered.thread_anchor_message_id.as_deref(),
        Some("root-card")
    );
}

#[test]
fn startup_recovery_replays_persisted_pending_topic_trigger_without_feishu_redelivery() {
    let temp = tempfile::tempdir().unwrap();
    let group_store = ImGroupContextStore::new(temp.path());
    assert!(group_store
        .claim_pending_feishu_thread_bindings("provider", " ", 1)
        .unwrap_err()
        .contains("must not be empty"));
    assert!(group_store
        .release_feishu_thread_recovery_claims("provider", "", 1)
        .unwrap_err()
        .contains("must not be empty"));
    let provider_id = "feishu-startup-topic-recovery";
    let mut persisted_event = group_test_event(
        provider_id,
        "persisted-trigger",
        "@_user_1 continue",
        true,
        2,
    );
    let persisted_message = persisted_event.message.as_mut().unwrap();
    persisted_message.root_id = Some("root-card".to_string());
    persisted_message.parent_id = Some("root-card".to_string());
    persisted_message.thread_id = Some("topic-startup".to_string());
    persisted_message
        .images
        .push(crate::im_gateway::types::ImImageAttachment {
            file_key: "image-key".to_string(),
            mime_type: Some("image/png".to_string()),
            data_base64: Some("aW1hZ2U=".to_string()),
            ..Default::default()
        });
    persisted_message
        .files
        .push(crate::im_gateway::types::ImFileAttachment {
            file_key: "file-key".to_string(),
            name: Some("context.txt".to_string()),
            mime_type: Some("text/plain".to_string()),
            size_bytes: Some(4),
            data_base64: Some("ZmlsZQ==".to_string()),
            download_url: None,
            ..Default::default()
        });
    group_store
        .claim_feishu_thread_binding(
            &crate::im_gateway::group_context::FeishuThreadBinding {
                provider_id: provider_id.to_string(),
                chat_id: "oc_group".to_string(),
                feishu_thread_id: "topic-startup".to_string(),
                root_message_id: "root-card".to_string(),
                derived_session_key:
                    crate::im_gateway::group_context::build_group_thread_session_key(
                        provider_id,
                        "oc_group",
                        "topic-startup",
                    ),
                source_kind: "local_checkpoint".to_string(),
                source_message_id: "root-card".to_string(),
                source_adapter: Some("codex".to_string()),
                source_thread_id: Some("source-thread".to_string()),
                source_turn_id: Some("source-turn".to_string()),
                trigger_message_id: "persisted-trigger".to_string(),
                initial_message: "continue".to_string(),
                fallback_message: None,
                initial_event_json: Some(serde_json::to_string(&persisted_event).unwrap()),
                state: "initializing".to_string(),
                auto_follow: None,
                last_bot_active_at: None,
                last_observed_seq: 0,
            },
            2,
        )
        .unwrap();

    let recovered =
        recover_pending_feishu_thread_events(provider_id, &group_store, "loop-a").unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(
        recovered[0].source.message_id.as_deref(),
        Some("persisted-trigger")
    );
    let recovered_message = recovered[0].message.as_ref().unwrap();
    assert_eq!(recovered_message.mentions.len(), 1);
    assert_eq!(recovered_message.images[0].file_key, "image-key");
    assert_eq!(recovered_message.files[0].file_key, "file-key");
    assert!(
        recover_pending_feishu_thread_events("other-provider", &group_store, "loop-a")
            .unwrap()
            .is_empty()
    );
    assert!(
        recover_pending_feishu_thread_events(provider_id, &group_store, "loop-a")
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn startup_recovery_reconstructs_topic_event_when_persisted_json_is_invalid() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let provider_id = "feishu-startup-topic-fallback";
    store
        .claim_feishu_thread_binding(
            &crate::im_gateway::group_context::FeishuThreadBinding {
                provider_id: provider_id.to_string(),
                chat_id: "oc_group".to_string(),
                feishu_thread_id: "topic-fallback".to_string(),
                root_message_id: "root-card".to_string(),
                derived_session_key:
                    crate::im_gateway::group_context::build_group_thread_session_key(
                        provider_id,
                        "oc_group",
                        "topic-fallback",
                    ),
                source_kind: "message_context".to_string(),
                source_message_id: "root-card".to_string(),
                source_adapter: None,
                source_thread_id: None,
                source_turn_id: None,
                trigger_message_id: "topic-trigger".to_string(),
                initial_message: "root plus current".to_string(),
                fallback_message: None,
                initial_event_json: Some("{not-json".to_string()),
                state: "initializing".to_string(),
                auto_follow: None,
                last_bot_active_at: None,
                last_observed_seq: 0,
            },
            2,
        )
        .unwrap();

    let recovered = recover_pending_feishu_thread_events(provider_id, &store, "loop-a").unwrap();
    assert_eq!(recovered.len(), 1);
    let event = &recovered[0];
    assert_eq!(event.event_id, "recovered:topic-trigger");
    assert_eq!(event.source.chat_id.as_deref(), Some("oc_group"));
    assert_eq!(event.source.message_id.as_deref(), Some("topic-trigger"));
    assert_eq!(event.raw_digest.as_deref(), Some("startup_recovery"));
    let message = event.message.as_ref().unwrap();
    assert_eq!(message.text, "root plus current");
    assert_eq!(message.root_id.as_deref(), Some("root-card"));
    assert_eq!(message.parent_id.as_deref(), Some("root-card"));
    assert_eq!(message.thread_id.as_deref(), Some("topic-fallback"));

    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = provider_id.to_string();
    let dispatch = prepare_group_inbound_dispatch(&client, &provider, event, &store, false)
        .await
        .unwrap()
        .expect("a synthetic replay of an already claimed binding must resume");
    assert_eq!(dispatch.message_text, "root plus current");
    assert_eq!(
        dispatch.thread_anchor_message_id.as_deref(),
        Some("root-card")
    );
}

#[tokio::test]
async fn unknown_topic_root_uses_exactly_root_and_current_message_context() {
    use std::sync::atomic::Ordering;

    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let (base_url, message_reads, server) = spawn_reference_routing_server("oc_group").await;
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-unknown-topic-root".to_string();
    provider.base_url = Some(base_url);
    let mut event = group_test_event(
        &provider.id,
        "topic-current",
        "@_user_1 inspect only these two messages",
        true,
        3,
    );
    let message = event.message.as_mut().unwrap();
    message.root_id = Some("om_parent".to_string());
    message.parent_id = Some("om_parent".to_string());
    message.thread_id = Some("topic-unknown-root".to_string());

    let dispatch = prepare_group_inbound_dispatch(&client, &provider, &event, &store, false)
        .await
        .unwrap()
        .expect("an explicitly addressed unknown-root topic should start a session");
    assert!(dispatch.message_text.contains("quoted content"));
    assert!(dispatch
        .message_text
        .contains("inspect only these two messages"));
    assert!(!dispatch.message_text.contains("Engineering：hello"));
    assert!(dispatch.thread_anchor_message_id.is_none());
    assert!(dispatch.thread_fallback_message.is_none());
    assert_eq!(message_reads.load(Ordering::SeqCst), 1);
    let binding = store
        .feishu_thread_binding(&provider.id, "oc_group", "topic-unknown-root")
        .unwrap()
        .unwrap();
    assert_eq!(binding.source_kind, "message_context");
    assert_eq!(binding.initial_message, dispatch.message_text);
    assert_eq!(binding.state, "initializing");
    server.abort();
}

#[tokio::test]
async fn pending_local_topic_anchor_freezes_root_fallback_while_source_runs() {
    use std::sync::atomic::Ordering;

    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let (base_url, message_reads, server) = spawn_reference_routing_server("oc_group").await;
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-pending-topic-anchor".to_string();
    provider.base_url = Some(base_url);
    store
        .upsert_feishu_message_anchor(
            &crate::im_gateway::group_context::FeishuMessageAnchor {
                provider_id: provider.id.clone(),
                chat_id: "oc_group".to_string(),
                message_id: "om_parent".to_string(),
                source_session_key: "source-session".to_string(),
                run_id: Some("run".to_string()),
                runner_id: "Traex".to_string(),
                adapter: crate::im_gateway::external_cli::TRAEX_ADAPTER.to_string(),
                transport: "app_server".to_string(),
                external_thread_id: Some("traex-running".to_string()),
                external_turn_id: None,
                checkpoint_thread_id: None,
                status: "pending".to_string(),
            },
            1,
        )
        .unwrap();
    let mut event = group_test_event(
        &provider.id,
        "topic-current",
        "@_user_1 continue after completion",
        true,
        3,
    );
    let message = event.message.as_mut().unwrap();
    message.root_id = Some("om_parent".to_string());
    message.parent_id = Some("om_parent".to_string());
    message.thread_id = Some("topic-pending-root".to_string());

    let dispatch = prepare_group_inbound_dispatch(&client, &provider, &event, &store, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(dispatch.message_text, "continue after completion");
    assert_eq!(
        dispatch.thread_anchor_message_id.as_deref(),
        Some("om_parent")
    );
    let fallback = dispatch.thread_fallback_message.as_deref().unwrap();
    assert!(fallback.contains("quoted content"));
    assert!(fallback.contains("continue after completion"));
    assert_eq!(message_reads.load(Ordering::SeqCst), 1);
    let binding = store
        .feishu_thread_binding(&provider.id, "oc_group", "topic-pending-root")
        .unwrap()
        .unwrap();
    assert_eq!(binding.source_kind, "local_checkpoint");
    assert_eq!(binding.source_adapter.as_deref(), Some("traex"));
    assert_eq!(binding.source_thread_id.as_deref(), Some("traex-running"));
    assert_eq!(binding.state, "waiting_source");
    server.abort();
}

#[tokio::test]
async fn failed_topic_binding_uses_new_message_instead_of_replaying_old_instruction() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-failed-topic-retry".to_string();
    provider.base_url = Some("http://127.0.0.1:9".to_string());
    store
        .claim_feishu_thread_binding(
            &crate::im_gateway::group_context::FeishuThreadBinding {
                provider_id: provider.id.clone(),
                chat_id: "oc_group".to_string(),
                feishu_thread_id: "topic-failed".to_string(),
                root_message_id: "root-card".to_string(),
                derived_session_key:
                    crate::im_gateway::group_context::build_group_thread_session_key(
                        &provider.id,
                        "oc_group",
                        "topic-failed",
                    ),
                source_kind: "message_context".to_string(),
                source_message_id: "root-card".to_string(),
                source_adapter: None,
                source_thread_id: None,
                source_turn_id: None,
                trigger_message_id: "old-trigger".to_string(),
                initial_message: "old instruction".to_string(),
                fallback_message: Some("old root + old instruction".to_string()),
                initial_event_json: None,
                state: "failed".to_string(),
                auto_follow: None,
                last_bot_active_at: None,
                last_observed_seq: 0,
            },
            1,
        )
        .unwrap();
    let mut retry = group_test_event(
        &provider.id,
        "new-trigger",
        "@_user_1 retry with X",
        true,
        3,
    );
    let message = retry.message.as_mut().unwrap();
    message.root_id = Some("root-card".to_string());
    message.parent_id = Some("old-trigger".to_string());
    message.thread_id = Some("topic-failed".to_string());

    let dispatch = prepare_group_inbound_dispatch(&client, &provider, &retry, &store, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(dispatch.message_text, "retry with X");
    assert!(dispatch.thread_anchor_message_id.is_none());
}

#[tokio::test]
async fn prepare_group_dispatch_surfaces_quoted_message_read_failures() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-group-missing-quote".to_string();
    provider.base_url = Some("http://127.0.0.1:9".to_string());
    let mut trigger = group_test_event(&provider.id, "reply", "@_user_1", true, 1);
    trigger.message.as_mut().unwrap().parent_id = Some("invisible-parent".to_string());

    let error =
        match prepare_group_inbound_dispatch(&client, &provider, &trigger, &store, false).await {
            Err(error) => error,
            Ok(_) => panic!("authoritative Feishu read failure must be visible"),
        };
    assert!(error.contains("feishu token request failed"));
}

#[tokio::test]
async fn unmentioned_bot_neither_fetches_nor_records_addressed_reference() {
    use std::sync::atomic::Ordering;

    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let (base_url, message_reads, server) = spawn_reference_routing_server("oc_group").await;
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-unmentioned-reference".to_string();
    provider.base_url = Some(base_url);
    let mut event = group_test_event(
        &provider.id,
        "addressed-elsewhere",
        "@_user_1 /q inspect",
        true,
        1,
    );
    let message = event.message.as_mut().unwrap();
    message.parent_id = Some("om_parent".to_string());
    message.mentions[0].is_bot = false;
    message.mentions[0].open_id = Some("ou_other_bot".to_string());
    message.mentions[0].name = Some("Other Bot".to_string());

    assert!(
        prepare_group_inbound_dispatch(&client, &provider, &event, &store, false)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(message_reads.load(Ordering::SeqCst), 0);
    assert_eq!(store.message_count(&provider.id, "oc_group").unwrap(), 0);
    server.abort();
}

#[tokio::test]
async fn prepare_group_dispatch_rejects_cross_group_reference() {
    use std::sync::atomic::Ordering;

    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let (base_url, message_reads, server) = spawn_reference_routing_server("oc_other_group").await;
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-cross-group-reference".to_string();
    provider.base_url = Some(base_url);
    let mut event = group_test_event(&provider.id, "cross-group", "@_user_1 inspect", true, 1);
    event.message.as_mut().unwrap().parent_id = Some("om_parent".to_string());

    let error =
        match prepare_group_inbound_dispatch(&client, &provider, &event, &store, false).await {
            Err(error) => error,
            Ok(_) => panic!("cross-group reference must be rejected"),
        };
    assert!(error.contains("不属于当前群聊"));
    assert_eq!(message_reads.load(Ordering::SeqCst), 1);
    assert_eq!(store.message_count(&provider.id, "oc_group").unwrap(), 0);
    server.abort();
}

#[tokio::test]
async fn prepare_group_dispatch_records_same_group_reference_for_prompt() {
    use std::sync::atomic::Ordering;

    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let (base_url, message_reads, server) = spawn_reference_routing_server("oc_group").await;
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-same-group-reference".to_string();
    provider.base_url = Some(base_url);
    let mut event = group_test_event(&provider.id, "same-group", "@_user_1", true, 2);
    event.message.as_mut().unwrap().parent_id = Some("om_parent".to_string());

    let dispatch = prepare_group_inbound_dispatch(&client, &provider, &event, &store, false)
        .await
        .unwrap()
        .expect("same-group reference dispatch");
    assert!(dispatch
        .message_text
        .contains("<at id=ou_alice>Alice</at> quoted content"));
    assert_eq!(message_reads.load(Ordering::SeqCst), 1);
    assert_eq!(store.message_count(&provider.id, "oc_group").unwrap(), 2);
    server.abort();
}

#[tokio::test]
async fn prepare_group_dispatch_downloads_referenced_file_with_original_message_id() {
    use std::sync::atomic::Ordering;

    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let (base_url, message_reads, resource_reads, server) = spawn_referenced_file_server().await;
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-referenced-file".to_string();
    provider.base_url = Some(base_url);
    let mut event = group_test_event(&provider.id, "trigger-file", "@_user_1", true, 2);
    event.message.as_mut().unwrap().parent_id = Some("om_quoted_file".to_string());

    let dispatch = prepare_group_inbound_dispatch(&client, &provider, &event, &store, false)
        .await
        .unwrap()
        .expect("referenced file dispatch");
    assert_eq!(resource_reads.load(Ordering::SeqCst), 1);
    assert_eq!(message_reads.load(Ordering::SeqCst), 1);
    assert!(dispatch.referenced_images.is_empty());
    assert_eq!(dispatch.referenced_files.len(), 1);
    assert_eq!(dispatch.referenced_files[0].file_key, "file_v3_quoted");
    assert_eq!(
        dispatch.referenced_files[0].name.as_deref(),
        Some("quoted.md")
    );
    assert_eq!(
        dispatch.referenced_files[0].data_base64.as_deref(),
        Some("IyBxdW90ZWQgYXR0YWNobWVudA==")
    );
    assert!(dispatch.message_text.contains("[附件 1 个]"));

    drop(store);
    let reopened = ImGroupContextStore::new(temp.path());
    let recovered = prepare_group_inbound_dispatch(&client, &provider, &event, &reopened, false)
        .await
        .unwrap()
        .expect("referenced attachment turn should recover after restart");
    assert_eq!(message_reads.load(Ordering::SeqCst), 1);
    assert_eq!(resource_reads.load(Ordering::SeqCst), 2);
    assert_eq!(recovered.referenced_files.len(), 1);
    server.abort();
}

#[tokio::test]
async fn prepare_group_dispatch_downloads_referenced_image_with_original_message_id() {
    use std::sync::atomic::Ordering;

    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let (base_url, message_reads, resource_reads, server) =
        spawn_referenced_image_server(false).await;
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-referenced-image".to_string();
    provider.base_url = Some(base_url);
    let mut event = group_test_event(&provider.id, "trigger-image", "@_user_1", true, 2);
    event.message.as_mut().unwrap().parent_id = Some("om_quoted_image".to_string());

    let dispatch = prepare_group_inbound_dispatch(&client, &provider, &event, &store, false)
        .await
        .unwrap()
        .expect("referenced image dispatch");
    assert_eq!(message_reads.load(Ordering::SeqCst), 1);
    assert_eq!(resource_reads.load(Ordering::SeqCst), 1);
    assert_eq!(dispatch.referenced_images.len(), 1);
    assert!(dispatch.referenced_files.is_empty());
    assert_eq!(dispatch.referenced_images[0].file_key, "img_v3_quoted");
    assert_eq!(
        dispatch.referenced_images[0].mime_type.as_deref(),
        Some("image/png")
    );
    assert_eq!(
        dispatch.referenced_images[0].data_base64.as_deref(),
        Some("cXVvdGVkIGltYWdlIGJ5dGVz")
    );
    assert!(dispatch.message_text.contains("最前面的 1 张图片"));
    server.abort();
}

#[tokio::test]
async fn referenced_attachment_download_failure_reports_notice_and_continues_turn() {
    use std::sync::atomic::Ordering;

    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let (base_url, message_reads, resource_reads, server) =
        spawn_referenced_image_server(true).await;
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-referenced-image-failure".to_string();
    provider.base_url = Some(base_url);
    let mut event = group_test_event(&provider.id, "trigger-image-failure", "@_user_1", true, 2);
    event.message.as_mut().unwrap().parent_id = Some("om_quoted_image".to_string());

    let dispatch = prepare_group_inbound_dispatch(&client, &provider, &event, &store, false)
        .await
        .unwrap()
        .expect("failed referenced image download must not reject the turn");
    assert_eq!(message_reads.load(Ordering::SeqCst), 1);
    assert_eq!(resource_reads.load(Ordering::SeqCst), 1);
    assert!(dispatch.referenced_images.is_empty());
    assert_eq!(dispatch.attachment_notices.len(), 1);
    assert!(dispatch.attachment_notices[0].contains("下载失败"));
    assert!(dispatch.attachment_notices[0].contains("任务继续执行"));
    assert!(dispatch.message_text.contains("附件处理提示"));
    assert!(store
        .existing_turn(&provider.id, "trigger-image-failure")
        .unwrap()
        .is_some());
    server.abort();
}

#[tokio::test]
async fn prepare_group_dispatch_recovers_nonterminal_turn_after_restart() {
    let temp = tempfile::tempdir().unwrap();
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-group-recovery".to_string();
    provider.base_url = Some("http://127.0.0.1:9".to_string());
    let trigger = group_test_event(
        &provider.id,
        "recover-trigger",
        "@_user_1 resume this",
        true,
        1,
    );

    let first_turn_id = {
        let store = ImGroupContextStore::new(temp.path());
        let dispatch = prepare_group_inbound_dispatch(&client, &provider, &trigger, &store, false)
            .await
            .unwrap()
            .unwrap();
        let turn_id = dispatch.group_turn_id.unwrap();
        assert!(
            prepare_group_inbound_dispatch(&client, &provider, &trigger, &store, true)
                .await
                .unwrap()
                .is_none(),
            "an active process must still deduplicate its in-flight turn"
        );
        turn_id
    };

    let reopened = ImGroupContextStore::new(temp.path());
    let recovered = prepare_group_inbound_dispatch(&client, &provider, &trigger, &reopened, false)
        .await
        .unwrap()
        .expect("a redelivered nonterminal turn should resume after restart");
    assert_eq!(
        recovered.group_turn_id.as_deref(),
        Some(first_turn_id.as_str())
    );
    assert!(recovered.message_text.contains("resume this"));
}

#[tokio::test]
async fn prepare_group_dispatch_recovers_quoted_turn_without_refetching_after_restart() {
    use std::sync::atomic::Ordering;

    let temp = tempfile::tempdir().unwrap();
    let (base_url, message_reads, server) = spawn_reference_routing_server("oc_group").await;
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-quoted-recovery".to_string();
    provider.base_url = Some(base_url);
    let mut trigger = group_test_event(&provider.id, "quoted-recovery", "@_user_1", true, 2);
    trigger.message.as_mut().unwrap().parent_id = Some("om_parent".to_string());

    let first_turn_id = {
        let store = ImGroupContextStore::new(temp.path());
        prepare_group_inbound_dispatch(&client, &provider, &trigger, &store, false)
            .await
            .unwrap()
            .unwrap()
            .group_turn_id
            .unwrap()
    };
    assert_eq!(message_reads.load(Ordering::SeqCst), 1);
    server.abort();

    let reopened = ImGroupContextStore::new(temp.path());
    let recovered = prepare_group_inbound_dispatch(&client, &provider, &trigger, &reopened, false)
        .await
        .unwrap()
        .expect("frozen quoted turn must recover from SQLite while Feishu API is offline");
    assert_eq!(
        recovered.group_turn_id.as_deref(),
        Some(first_turn_id.as_str())
    );
    assert!(recovered
        .message_text
        .contains("<at id=ou_alice>Alice</at> quoted content"));
    assert_eq!(message_reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn prepare_group_dispatch_resolves_chat_and_bot_from_feishu_api() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let (base_url, server) = spawn_group_lookup_server().await;
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-group-api".to_string();
    provider.base_url = Some(base_url);
    let mut event = group_test_event(&provider.id, "api-trigger", "@_user_1 inspect", true, 1);
    let message = event.message.as_mut().unwrap();
    message.raw_content = Some(serde_json::json!({"text":"@_user_1 inspect"}));
    message.mentions[0].is_bot = false;

    let dispatch = prepare_group_inbound_dispatch(&client, &provider, &event, &store, false)
        .await
        .unwrap()
        .unwrap();
    assert!(dispatch.message_text.contains("API Engineering"));
    assert_eq!(
        store
            .chat_name(&provider.id, "oc_group")
            .unwrap()
            .as_deref(),
        Some("API Engineering")
    );
    server.abort();
}

#[tokio::test]
async fn prepare_group_dispatch_tolerates_feishu_lookup_failures() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-group-api-error".to_string();
    provider.base_url = Some("http://127.0.0.1:9".to_string());
    let mut event = group_test_event(&provider.id, "api-error", "@_user_1 inspect", true, 1);
    let message = event.message.as_mut().unwrap();
    message.raw_content = Some(serde_json::json!({"text":"@_user_1 inspect"}));
    message.mentions[0].is_bot = false;

    assert!(
        prepare_group_inbound_dispatch(&client, &provider, &event, &store, false)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn concurrent_group_dispatch_reports_malformed_group_context() {
    let temp = tempfile::tempdir().unwrap();
    let service = crate::handlers::im_gateway::ImGatewayService::new(temp.path());
    let (base_url, server) = spawn_group_lookup_server().await;
    let mut provider = recorder_test_provider();
    provider.id = "feishu-concurrent-malformed".to_string();
    provider.base_url = Some(base_url);
    service.provider_store.add(provider.clone()).unwrap();
    rusqlite::Connection::open(service.group_context_store.file_path())
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_concurrent_group_message
                 BEFORE INSERT ON im_group_messages
                 BEGIN SELECT RAISE(FAIL, 'test insert failure'); END;",
        )
        .unwrap();
    let event = group_test_event(
        &provider.id,
        "concurrent-malformed",
        "@_user_1 continue",
        true,
        1,
    );

    handle_concurrent_event_during_chat(
        &event,
        &provider,
        "active-session",
        &service.queue_manager,
        &ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider())),
        &service.message_log_store,
        &service.agent_session_manager,
        &service.progress_registry,
        &service.agent_config_store,
        &service.provider_store,
        &service.event_store,
        &service.group_context_store,
        &service.external_cli_config_store,
        BusyMessageDefaultMode::Guide,
    )
    .await;
    assert_eq!(service.event_store.list().len(), 1);
    server.abort();
}

#[test]
fn event_session_keys_separate_group_and_direct_conversations() {
    let group = group_test_event("provider-a", "group-message", "hello", false, 1);
    assert_eq!(
        session_key_for_event(&group),
        crate::im_gateway::group_context::build_group_session_key("provider-a", "oc_group")
    );

    let mut direct = group;
    direct.source.chat_type = Some("p2p".to_string());
    assert_eq!(
        session_key_for_event(&direct),
        build_session_key("provider-a", Some("ou_sender"))
    );
}

#[tokio::test]
async fn group_event_loop_records_ambient_and_releases_turn_when_agent_is_disabled() {
    let temp = tempfile::tempdir().unwrap();
    let _guard = crate::handlers::im_gateway::tests::EnvGuard::set_data_dir(temp.path());
    let service = crate::handlers::im_gateway::ImGatewayService::new(temp.path());
    let mut provider = recorder_test_provider();
    provider.id = "feishu-group-loop".to_string();
    provider.base_url = Some("http://127.0.0.1:9".to_string());
    service.provider_store.add(provider.clone()).unwrap();
    let mut agent_config = service.agent_config_store.load();
    agent_config.enabled = false;
    service.agent_config_store.save(&agent_config).unwrap();

    let (tx, rx) = mpsc::unbounded_channel();
    let handle = tokio::spawn(run_event_loop_with_options(
        rx,
        ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider())),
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
            owner_approval: None,
            thread_triage_evaluator: None,
        },
    ));
    let mut malformed = group_test_event(&provider.id, "malformed", "ignored", false, 0);
    malformed.message = None;
    tx.send(malformed).unwrap();
    tx.send(group_test_event(&provider.id, "ambient", "hello", false, 1))
        .unwrap();
    tx.send(group_test_event(
        &provider.id,
        "trigger",
        "@_user_1 run",
        true,
        2,
    ))
    .unwrap();
    drop(tx);
    tokio::time::timeout(std::time::Duration::from_secs(30), handle)
        .await
        .expect("group event loop timed out")
        .expect("group event loop panicked");

    let remaining_turns: i64 = rusqlite::Connection::open(service.group_context_store.file_path())
        .unwrap()
        .query_row("SELECT COUNT(*) FROM im_group_turns", [], |row| row.get(0))
        .unwrap();
    assert_eq!(remaining_turns, 0);

    assert_eq!(
        service
            .group_context_store
            .message_count(&provider.id, "oc_group")
            .unwrap(),
        2
    );
    let retry = group_test_event(&provider.id, "retry", "@_user_1 retry", true, 3);
    service
        .group_context_store
        .record_event(&retry, "test")
        .unwrap();
    let turn = service
        .group_context_store
        .prepare_turn(
            &retry,
            crate::im_gateway::group_context::GroupTriggerKind::Mention,
            "retry",
        )
        .unwrap();
    assert_eq!(turn.message_count, 3);
}

#[tokio::test]
async fn event_loop_exit_tolerates_topic_recovery_store_failure() {
    let temp = tempfile::tempdir().unwrap();
    let _guard = crate::handlers::im_gateway::tests::EnvGuard::set_data_dir(temp.path());
    let service = crate::handlers::im_gateway::ImGatewayService::new(temp.path());
    let mut provider = recorder_test_provider();
    provider.id = "feishu-recovery-store-failure".to_string();
    rusqlite::Connection::open(service.group_context_store.file_path())
        .unwrap()
        .execute_batch("DROP TABLE im_feishu_thread_bindings;")
        .unwrap();

    let (tx, rx) = mpsc::unbounded_channel();
    let handle = tokio::spawn(run_event_loop_with_options(
        rx,
        ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider())),
        provider,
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
            owner_approval: None,
            thread_triage_evaluator: None,
        },
    ));
    drop(tx);
    tokio::time::timeout(std::time::Duration::from_secs(5), handle)
        .await
        .expect("event loop exit timed out")
        .expect("event loop panicked");
}

#[tokio::test]
async fn new_group_command_event_loop_runs_before_dedup_and_runner_dispatch() {
    use std::sync::atomic::Ordering;
    let temp = tempfile::tempdir().unwrap();
    let _guard = crate::handlers::im_gateway::tests::EnvGuard::set_data_dir(temp.path());
    let service = crate::handlers::im_gateway::ImGatewayService::new(temp.path());
    let (base_url, creates, server) = spawn_new_group_event_loop_server().await;
    let mut provider = recorder_test_provider();
    provider.id = "feishu-new-group-loop".to_string();
    provider.base_url = Some(base_url);
    provider.app_id = Some("cli_test".to_string());
    provider.secret_ref = Some("secret".to_string());
    provider.owner_open_id = Some("ou_sender".to_string());

    let (tx, rx) = mpsc::unbounded_channel();
    let handle = tokio::spawn(run_event_loop_with_options(
        rx,
        ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider())),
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
            owner_approval: None,
            thread_triage_evaluator: None,
        },
    ));
    let event = group_test_event(&provider.id, "new-loop", "/new 事件循环群", false, 1);
    tx.send(event.clone()).unwrap();
    tx.send(event).unwrap();
    drop(tx);
    tokio::time::timeout(std::time::Duration::from_secs(20), handle)
        .await
        .expect("new group event loop timed out")
        .expect("new group event loop panicked");

    assert_eq!(creates.load(Ordering::SeqCst), 1);
    // The command handler still observes the provider redelivery, while the
    // durable event history keeps one record per provider event id.
    assert_eq!(service.event_store.list().len(), 1);
    assert!(service.message_log_store.list().iter().any(|log| log
        .content
        .as_deref()
        .is_some_and(|text| text.contains("未重复创建"))));
    server.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn group_clear_reports_baseline_persistence_failure_after_runtime_reset() {
    let temp = tempfile::tempdir().unwrap();
    let _guard = crate::handlers::im_gateway::tests::EnvGuard::set_data_dir(temp.path());
    let service = crate::handlers::im_gateway::ImGatewayService::new(temp.path());
    let (base_url, server) = spawn_group_lookup_server().await;
    let mut provider = recorder_test_provider();
    provider.id = "feishu-group-clear-failure".to_string();
    provider.base_url = Some(base_url);
    service.provider_store.add(provider.clone()).unwrap();

    let mut agent = service.agent_config_store.load();
    agent.enabled = true;
    agent.runner = Some(bifrost_agent::AgentRunnerMode::Custom("codex".to_string()));
    service.agent_config_store.save(&agent).unwrap();
    let mut cli = crate::im_gateway::external_cli::ExternalCliGatewayConfig::default();
    let runner = cli
        .runners
        .get_mut(crate::im_gateway::external_cli::DEFAULT_CODEX_RUNNER_ID)
        .unwrap();
    runner.enabled = true;
    runner.adapter = crate::im_gateway::external_cli::TRAEX_ADAPTER.to_string();
    service.external_cli_config_store.save(cli).unwrap();
    rusqlite::Connection::open(service.group_context_store.file_path())
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_group_baseline
             BEFORE UPDATE OF last_assigned_seq ON im_group_bindings
             BEGIN SELECT RAISE(FAIL, 'test baseline failure'); END;",
        )
        .unwrap();

    let (tx, rx) = mpsc::unbounded_channel();
    let handle = tokio::spawn(run_event_loop_with_options(
        rx,
        ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider())),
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
            owner_approval: None,
            thread_triage_evaluator: None,
        },
    ));
    tx.send(group_test_event(
        &provider.id,
        "before-clear",
        "keep this context",
        false,
        1,
    ))
    .unwrap();
    tx.send(group_test_event(
        &provider.id,
        "clear-failure",
        "/clear",
        false,
        2,
    ))
    .unwrap();
    drop(tx);
    tokio::time::timeout(std::time::Duration::from_secs(20), handle)
        .await
        .expect("group clear event loop timed out")
        .expect("group clear event loop panicked");

    let last_assigned_seq: u64 = rusqlite::Connection::open(service.group_context_store.file_path())
        .unwrap()
        .query_row(
            "SELECT last_assigned_seq FROM im_group_bindings WHERE provider_id = ?1 AND chat_id = 'oc_group'",
            rusqlite::params![provider.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(last_assigned_seq, 0);
    server.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn group_event_loop_uses_group_workdir_for_busy_default_and_route_paths() {
    let temp = tempfile::tempdir().unwrap();
    let _guard = crate::handlers::im_gateway::tests::EnvGuard::set_data_dir(temp.path());
    let service = crate::handlers::im_gateway::ImGatewayService::new(temp.path());
    let (base_url, server) = spawn_group_lookup_server().await;
    let mut provider = recorder_test_provider();
    provider.id = "feishu-group-busy-workdir".to_string();
    provider.base_url = Some(base_url);
    provider.agent_config = Some(crate::im_gateway::types::ImProviderAgentConfig {
        group_reply_in_thread: Some(false),
        ..Default::default()
    });
    service.provider_store.add(provider.clone()).unwrap();
    service
        .route_store
        .add(crate::im_gateway::types::ImRoute {
            id: "busy-group-agent-route".to_string(),
            provider_id: provider.id.clone(),
            name: "Busy group agent route".to_string(),
            enabled: true,
            event_type: crate::im_gateway::types::ImEventType::MessageReceive,
            matcher: crate::im_gateway::types::ImEventMatcher {
                chat_ids: vec!["oc_group".to_string()],
                user_ids: Vec::new(),
                keyword: Some("route".to_string()),
                regex: None,
            },
            action: crate::im_gateway::types::ImRouteAction::AgentChat {
                system_prompt: None,
                model: None,
                reply_target: crate::im_gateway::types::ReplyTarget::OriginalChat,
            },
            timeout_ms: 30_000,
            max_output_bytes: 1_048_576,
            created_at: now_ms(),
            updated_at: now_ms(),
        })
        .unwrap();
    let mut agent = service.agent_config_store.load();
    agent.enabled = true;
    agent.runner = Some(bifrost_agent::AgentRunnerMode::Custom("codex".to_string()));
    service.agent_config_store.save(&agent).unwrap();
    let session_key =
        crate::im_gateway::group_context::build_group_session_key(&provider.id, "oc_group");
    let bootstrap = group_test_event(
        &provider.id,
        "status-bootstrap",
        "@_user_1 bootstrap",
        true,
        0,
    );
    service
        .group_context_store
        .record_event(&bootstrap, "test")
        .unwrap();
    let bootstrap_turn = service
        .group_context_store
        .prepare_turn(
            &bootstrap,
            crate::im_gateway::group_context::GroupTriggerKind::Mention,
            "bootstrap",
        )
        .unwrap();
    service
        .group_context_store
        .release_turn(&bootstrap_turn.turn_id, "test setup", 0)
        .unwrap();
    assert!(service
        .group_context_store
        .set_work_dir_by_session(&session_key, temp.path().to_str().unwrap())
        .unwrap());
    let active_session = service
        .agent_session_manager
        .try_take_session_with_work_dir(&session_key, None)
        .unwrap();

    let (tx, rx) = mpsc::unbounded_channel();
    let handle = tokio::spawn(run_event_loop_with_options(
        rx,
        ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider())),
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
            owner_approval: None,
            thread_triage_evaluator: None,
        },
    ));
    tx.send(group_test_event(
        &provider.id,
        "busy-default",
        "@_user_1 first busy message",
        true,
        1,
    ))
    .unwrap();
    tx.send(group_test_event(
        &provider.id,
        "busy-route",
        "@_user_1 route busy message",
        true,
        2,
    ))
    .unwrap();
    drop(tx);
    tokio::time::timeout(std::time::Duration::from_secs(20), handle)
        .await
        .expect("busy group event loop timed out")
        .expect("busy group event loop panicked");
    service.agent_session_manager.return_session(active_session);
    server.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn group_event_loop_busy_session_falls_back_to_agent_workdir() {
    let temp = tempfile::tempdir().unwrap();
    let _guard = crate::handlers::im_gateway::tests::EnvGuard::set_data_dir(temp.path());
    let service = crate::handlers::im_gateway::ImGatewayService::new(temp.path());
    let (base_url, server) = spawn_group_lookup_server().await;
    let mut provider = recorder_test_provider();
    provider.id = "feishu-group-busy-fallback".to_string();
    provider.base_url = Some(base_url);
    provider.agent_config = Some(crate::im_gateway::types::ImProviderAgentConfig {
        group_reply_in_thread: Some(false),
        ..Default::default()
    });
    service.provider_store.add(provider.clone()).unwrap();
    let mut agent = service.agent_config_store.load();
    agent.enabled = true;
    agent.runner = Some(bifrost_agent::AgentRunnerMode::Custom("codex".to_string()));
    agent.work_dir = Some(temp.path().display().to_string());
    service.agent_config_store.save(&agent).unwrap();
    let session_key =
        crate::im_gateway::group_context::build_group_session_key(&provider.id, "oc_group");
    let active_session = service
        .agent_session_manager
        .try_take_session_with_work_dir(&session_key, None)
        .unwrap();

    let (tx, rx) = mpsc::unbounded_channel();
    let handle = tokio::spawn(run_event_loop_with_options(
        rx,
        ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider())),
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
            owner_approval: None,
            thread_triage_evaluator: None,
        },
    ));
    tx.send(group_test_event(
        &provider.id,
        "busy-fallback",
        "@_user_1 busy fallback",
        true,
        1,
    ))
    .unwrap();
    drop(tx);
    tokio::time::timeout(std::time::Duration::from_secs(30), handle)
        .await
        .expect("busy fallback event loop timed out")
        .expect("busy fallback event loop panicked");
    service.agent_session_manager.return_session(active_session);
    server.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn group_event_loop_status_uses_bound_group_workdir() {
    let temp = tempfile::tempdir().unwrap();
    let _guard = crate::handlers::im_gateway::tests::EnvGuard::set_data_dir(temp.path());
    let service = crate::handlers::im_gateway::ImGatewayService::new(temp.path());
    let (base_url, server) = spawn_group_lookup_server().await;
    let mut provider = recorder_test_provider();
    provider.id = "feishu-group-status".to_string();
    provider.base_url = Some(base_url);
    service.provider_store.add(provider.clone()).unwrap();
    let session_key =
        crate::im_gateway::group_context::build_group_session_key(&provider.id, "oc_group");
    let bootstrap = group_test_event(
        &provider.id,
        "status-bootstrap",
        "@_user_1 bootstrap",
        true,
        0,
    );
    service
        .group_context_store
        .record_event(&bootstrap, "test")
        .unwrap();
    let bootstrap_turn = service
        .group_context_store
        .prepare_turn(
            &bootstrap,
            crate::im_gateway::group_context::GroupTriggerKind::Mention,
            "bootstrap",
        )
        .unwrap();
    service
        .group_context_store
        .release_turn(&bootstrap_turn.turn_id, "test setup", 0)
        .unwrap();
    assert!(service
        .group_context_store
        .set_work_dir_by_session(&session_key, temp.path().to_str().unwrap())
        .unwrap());

    let (tx, rx) = mpsc::unbounded_channel();
    let handle = tokio::spawn(run_event_loop_with_options(
        rx,
        ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider())),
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
            owner_approval: None,
            thread_triage_evaluator: None,
        },
    ));
    tx.send(group_test_event(
        &provider.id,
        "group-status",
        "/status",
        false,
        1,
    ))
    .unwrap();
    drop(tx);
    tokio::time::timeout(std::time::Duration::from_secs(30), handle)
        .await
        .expect("group status event loop timed out")
        .expect("group status event loop panicked");
    assert_eq!(
        service
            .group_context_store
            .message_count(&provider.id, "oc_group")
            .unwrap(),
        2
    );
    server.abort();
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn group_event_loop_routes_concurrent_context_to_the_active_external_session() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let _guard = crate::handlers::im_gateway::tests::EnvGuard::set_data_dir(temp.path());
    let service = crate::handlers::im_gateway::ImGatewayService::new(temp.path());
    let runner_path = temp.path().join("slow-traex");
    std::fs::write(
            &runner_path,
            "#!/usr/bin/env sh\ncat >/dev/null\nprintf '%s\\n' '{\"type\":\"thread.started\",\"thread_id\":\"group-thread\"}'\nsleep 2\nprintf '%s\\n' '{\"type\":\"assistant_final\",\"content\":\"GROUP_RUNNER_OK\"}'\nprintf '%s\\n' '{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}'\n",
        )
        .unwrap();
    let mut permissions = std::fs::metadata(&runner_path).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&runner_path, permissions).unwrap();

    let mut agent = service.agent_config_store.load();
    agent.enabled = true;
    agent.runner = Some(bifrost_agent::AgentRunnerMode::Custom("codex".to_string()));
    service.agent_config_store.save(&agent).unwrap();
    let mut cli = crate::im_gateway::external_cli::ExternalCliGatewayConfig::default();
    let runner = cli
        .runners
        .get_mut(crate::im_gateway::external_cli::DEFAULT_CODEX_RUNNER_ID)
        .unwrap();
    runner.enabled = true;
    runner.adapter = crate::im_gateway::external_cli::TRAEX_ADAPTER.to_string();
    runner.inject_bifrost_tools = false;
    runner.adapter_config.executable = Some(runner_path.display().to_string());
    service.external_cli_config_store.save(cli).unwrap();

    let mut provider = recorder_test_provider();
    provider.id = "feishu-group-concurrent".to_string();
    provider.base_url = Some("http://127.0.0.1:9".to_string());
    provider.agent_config = Some(crate::im_gateway::types::ImProviderAgentConfig {
        group_reply_in_thread: Some(false),
        ..Default::default()
    });
    service.provider_store.add(provider.clone()).unwrap();
    let group_a_session =
        crate::im_gateway::group_context::build_group_session_key(&provider.id, "oc_group");
    let group_b_session =
        crate::im_gateway::group_context::build_group_session_key(&provider.id, "oc_group_b");
    let direct_a_session = build_session_key(&provider.id, Some("ou_direct_a"));
    let direct_b_session = build_session_key(&provider.id, Some("ou_direct_b"));

    let (tx, rx) = mpsc::unbounded_channel();
    let handle = tokio::spawn(run_event_loop_with_options(
        rx,
        ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider())),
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
            owner_approval: None,
            thread_triage_evaluator: None,
        },
    ));
    tx.send(group_test_event(
        &provider.id,
        "first-trigger",
        "@_user_1 start",
        true,
        1,
    ))
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if service
                .agent_session_manager
                .is_session_active(&group_a_session)
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("group runner did not become active");

    let mut group_b = group_test_event(
        &provider.id,
        "second-group-trigger",
        "@_user_1 start group B",
        true,
        2,
    );
    group_b.source.chat_id = Some("oc_group_b".to_string());
    tx.send(group_b).unwrap();

    let mut direct_a =
        group_test_event(&provider.id, "direct-a-trigger", "start direct A", false, 3);
    direct_a.source.chat_type = Some("p2p".to_string());
    direct_a.source.user_id = Some("ou_direct_a".to_string());
    tx.send(direct_a).unwrap();

    let mut direct_b =
        group_test_event(&provider.id, "direct-b-trigger", "start direct B", false, 4);
    direct_b.source.chat_type = Some("p2p".to_string());
    direct_b.source.user_id = Some("ou_direct_b".to_string());
    tx.send(direct_b).unwrap();

    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let all_active = [
                &group_a_session,
                &group_b_session,
                &direct_a_session,
                &direct_b_session,
            ]
            .into_iter()
            .all(|session_key| service.agent_session_manager.is_session_active(session_key));
            if all_active {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("group and direct runners did not become active independently");
    assert!(service
        .agent_session_manager
        .is_session_active(&group_a_session));

    tx.send(group_test_event(
        &provider.id,
        "ambient-during-run",
        "the deployment is red",
        false,
        5,
    ))
    .unwrap();
    let guide_during_run = group_test_event(
        &provider.id,
        "guide-during-run",
        "/g include the deployment failure",
        false,
        6,
    );
    tx.send(guide_during_run.clone()).unwrap();
    let mut duplicate_guide = guide_during_run;
    duplicate_guide.event_id = "redelivery-guide-during-run".to_string();
    tx.send(duplicate_guide).unwrap();
    tx.send(group_test_event(
        &provider.id,
        "cwd-during-run",
        &format!("/cwd {}", temp.path().display()),
        false,
        7,
    ))
    .unwrap();
    tx.send(group_test_event(
        &provider.id,
        "queue-during-run",
        "/q verify the queued follow-up",
        false,
        8,
    ))
    .unwrap();
    tx.send(group_test_event(
        &provider.id,
        "remove-queue-during-run",
        "/rq 1",
        false,
        9,
    ))
    .unwrap();
    let mut direct_follow_up = group_test_event(
        &provider.id,
        "direct-a-guide-during-run",
        "/g include the direct follow-up",
        false,
        10,
    );
    direct_follow_up.source.chat_type = Some("p2p".to_string());
    direct_follow_up.source.user_id = Some("ou_direct_a".to_string());
    tx.send(direct_follow_up.clone()).unwrap();
    let mut duplicate_direct_follow_up = direct_follow_up;
    duplicate_direct_follow_up.event_id = "redelivery-direct-a-guide-during-run".to_string();
    tx.send(duplicate_direct_follow_up).unwrap();

    // Full-workspace LLVM coverage instrumentation can make the four independent
    // runner processes take longer than the normal test build. Keep the final
    // state assertions unchanged, but allow enough time for an instrumented run.
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        loop {
            let any_active = [
                &group_a_session,
                &group_b_session,
                &direct_a_session,
                &direct_b_session,
            ]
            .into_iter()
            .any(|session_key| service.agent_session_manager.is_session_active(session_key));
            if !any_active {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("independent runners did not finish");
    drop(tx);
    tokio::time::timeout(std::time::Duration::from_secs(60), handle)
        .await
        .expect("group runner event loop timed out")
        .expect("group runner event loop panicked");

    assert_eq!(
        service
            .group_context_store
            .message_count(&provider.id, "oc_group")
            .unwrap(),
        6
    );
    assert_eq!(
        service
            .group_context_store
            .work_dir_by_session(&group_a_session)
            .unwrap()
            .as_deref(),
        Some(std::fs::canonicalize(temp.path()).unwrap().as_path())
    );
    assert!(service
        .queue_manager
        .queue_status(&group_a_session)
        .is_empty());
    let inbound_logs: Vec<_> = service
        .message_log_store
        .list_by_provider(&provider.id)
        .into_iter()
        .filter(|log| log.direction == MessageDirection::Inbound)
        .collect();
    for message_id in [
        "guide-during-run",
        "cwd-during-run",
        "queue-during-run",
        "remove-queue-during-run",
        "direct-a-guide-during-run",
    ] {
        let matching: Vec<_> = inbound_logs
            .iter()
            .filter(|log| log.message_id.as_deref() == Some(message_id))
            .collect();
        assert_eq!(matching.len(), 1, "inbound log for {message_id}");
        assert_eq!(matching[0].reaction_added, Some(false));
    }
    assert!(inbound_logs
        .iter()
        .all(|log| log.message_id.as_deref() != Some("ambient-during-run")));
    for message_id in ["guide-during-run", "direct-a-guide-during-run"] {
        assert_eq!(
            service
                .event_store
                .list()
                .iter()
                .filter(|event| event.source.message_id.as_deref() == Some(message_id))
                .count(),
            1,
            "deduplicated event history for {message_id}"
        );
    }
    for session_key in [
        group_a_session,
        group_b_session,
        direct_a_session,
        direct_b_session,
    ] {
        let detail = service
            .agent_session_manager
            .get_session_detail(&session_key)
            .expect("independent external runner session");
        assert!(detail
            .messages
            .iter()
            .any(|message| message.content == "GROUP_RUNNER_OK"));
    }
}

#[tokio::test]
async fn disabled_and_busy_external_runner_paths_preserve_group_queue_state() {
    let temp = tempfile::tempdir().unwrap();
    let _guard = crate::handlers::im_gateway::tests::EnvGuard::set_data_dir(temp.path());
    let service = crate::handlers::im_gateway::ImGatewayService::new(temp.path());
    let mut provider = recorder_test_provider();
    provider.id = "feishu-disabled-runner".to_string();
    service.provider_store.add(provider.clone()).unwrap();
    let mut external_cli_config = service.external_cli_config_store.load();
    let default_runner_id = external_cli_config.default_runner_id.clone();
    external_cli_config
        .runners
        .get_mut(&default_runner_id)
        .unwrap()
        .enabled = false;
    service
        .external_cli_config_store
        .save(external_cli_config)
        .unwrap();
    let event = group_test_event(
        &provider.id,
        "disabled-runner-trigger",
        "@_user_1 investigate",
        true,
        1,
    );
    service
        .group_context_store
        .record_event(&event, "test")
        .unwrap();
    let turn = service
        .group_context_store
        .prepare_turn(
            &event,
            crate::im_gateway::group_context::GroupTriggerKind::Mention,
            "investigate",
        )
        .unwrap();
    let session_key =
        crate::im_gateway::group_context::build_group_session_key(&provider.id, "oc_group");
    let mut reply_event = event.clone();
    reply_event.source.chat_id = None;
    reply_event.source.user_id = None;
    let client = ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));
    let (_tx, mut rx) = mpsc::unbounded_channel();
    run_external_cli_agent_chat(
        ExternalCliChatContext {
            rx: &mut rx,
            client: &client,
            provider: &provider,
            provider_store: &service.provider_store,
            event: &reply_event,
            message_log_store: &service.message_log_store,
            agent_config_store: &service.agent_config_store,
            external_cli_config_store: &service.external_cli_config_store,
            agent_session_manager: &service.agent_session_manager,
            queue_manager: &service.queue_manager,
            progress_registry: &service.progress_registry,
            event_store: &service.event_store,
            group_context_store: &service.group_context_store,
            manager_context: None,
            owner_approval: None,
        },
        ExternalCliChatInput {
            message_text: "investigate".to_string(),
            images: Vec::new(),
            files: Vec::new(),
            session_key: session_key.clone(),
            adapter_override: None,
            instructions_override: None,
            delivery_override: None,
            runner_id_override: None,
            runner_selected: false,
            group_turn_id: Some(turn.turn_id.clone()),
            reset_group_context: false,
            thread_anchor_message_id: None,
            thread_fallback_message: None,
            priority_worker_task_id: None,
            suppress_reactions: false,
            passive_auto_follow: false,
        },
    )
    .await;

    let remaining: i64 = rusqlite::Connection::open(service.group_context_store.file_path())
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM im_group_turns WHERE turn_id = ?1",
            rusqlite::params![turn.turn_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(remaining, 0);

    let mut external_cli_config = service.external_cli_config_store.load();
    let default_runner_id = external_cli_config.default_runner_id.clone();
    let default_runner = external_cli_config
        .runners
        .get_mut(&default_runner_id)
        .unwrap();
    default_runner.enabled = true;
    default_runner.adapter = "custom_cli".to_string();
    service
        .external_cli_config_store
        .save(external_cli_config)
        .unwrap();
    let held_session = service
        .agent_session_manager
        .try_take_session(&session_key)
        .unwrap();

    run_external_cli_agent_chat(
        ExternalCliChatContext {
            rx: &mut rx,
            client: &client,
            provider: &provider,
            provider_store: &service.provider_store,
            event: &reply_event,
            message_log_store: &service.message_log_store,
            agent_config_store: &service.agent_config_store,
            external_cli_config_store: &service.external_cli_config_store,
            agent_session_manager: &service.agent_session_manager,
            queue_manager: &service.queue_manager,
            progress_registry: &service.progress_registry,
            event_store: &service.event_store,
            group_context_store: &service.group_context_store,
            manager_context: None,
            owner_approval: None,
        },
        ExternalCliChatInput {
            message_text: "queued while busy".to_string(),
            images: Vec::new(),
            files: Vec::new(),
            session_key: session_key.clone(),
            adapter_override: None,
            instructions_override: None,
            delivery_override: None,
            runner_id_override: None,
            runner_selected: false,
            group_turn_id: None,
            reset_group_context: false,
            thread_anchor_message_id: None,
            thread_fallback_message: None,
            priority_worker_task_id: None,
            suppress_reactions: false,
            passive_auto_follow: false,
        },
    )
    .await;

    assert_eq!(service.queue_manager.queue_status(&session_key).len(), 1);
    service.agent_session_manager.return_session(held_session);
}

#[tokio::test]
async fn external_runner_reset_reports_stop_control_failure() {
    let temp = tempfile::tempdir().unwrap();
    let _guard = crate::handlers::im_gateway::tests::EnvGuard::set_data_dir(temp.path());
    let service = crate::handlers::im_gateway::ImGatewayService::new(temp.path());
    let mut provider = recorder_test_provider();
    provider.id = "feishu-reset-stop-error".to_string();
    service.provider_store.add(provider.clone()).unwrap();
    let event = group_test_event(&provider.id, "reset-stop-error", "/clear", true, 1);
    let client = ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));
    let (_tx, mut rx) = mpsc::unbounded_channel();

    run_external_cli_agent_chat(
        ExternalCliChatContext {
            rx: &mut rx,
            client: &client,
            provider: &provider,
            provider_store: &service.provider_store,
            event: &event,
            message_log_store: &service.message_log_store,
            agent_config_store: &service.agent_config_store,
            external_cli_config_store: &service.external_cli_config_store,
            agent_session_manager: &service.agent_session_manager,
            queue_manager: &service.queue_manager,
            progress_registry: &service.progress_registry,
            event_store: &service.event_store,
            group_context_store: &service.group_context_store,
            manager_context: None,
            owner_approval: None,
        },
        ExternalCliChatInput {
            message_text: "/clear".to_string(),
            images: Vec::new(),
            files: Vec::new(),
            session_key: String::new(),
            adapter_override: None,
            instructions_override: None,
            delivery_override: None,
            runner_id_override: None,
            runner_selected: false,
            group_turn_id: None,
            reset_group_context: false,
            thread_anchor_message_id: None,
            thread_fallback_message: None,
            priority_worker_task_id: None,
            suppress_reactions: false,
            passive_auto_follow: false,
        },
    )
    .await;

    assert!(service.message_log_store.list().iter().any(|entry| entry
        .content
        .as_deref()
        .is_some_and(|content| content.contains("重置会话前停止当前 Runner 失败"))));
}

async fn spawn_feishu_thread_history_server(
    thread_items_json: String,
    single_messages: std::collections::HashMap<String, String>,
) -> (String, tokio::task::JoinHandle<()>) {
    let single_messages = Arc::new(single_messages);
    let thread_items_json = Arc::new(thread_items_json);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let single_messages = Arc::clone(&single_messages);
            let thread_items_json = Arc::clone(&thread_items_json);
            tokio::spawn(async move {
                let service = hyper::service::service_fn(
                    move |request: hyper::Request<hyper::body::Incoming>| {
                        let single_messages = Arc::clone(&single_messages);
                        let thread_items_json = Arc::clone(&thread_items_json);
                        async move {
                            let path = request.uri().path();
                            let (content_type, body) = if path
                                .ends_with("/auth/v3/tenant_access_token/internal")
                            {
                                (
                                    "application/json",
                                    bytes::Bytes::from_static(
                                        br#"{"code":0,"tenant_access_token":"token","expire":7200}"#,
                                    ),
                                )
                            } else if path.ends_with("/bot/v3/info") {
                                (
                                    "application/json",
                                    bytes::Bytes::from_static(
                                        br#"{"code":0,"bot":{"open_id":"ou_bot","app_name":"Bifrost"}}"#,
                                    ),
                                )
                            } else if path.ends_with("/resources/img_root_1") {
                                ("image/png", bytes::Bytes::from_static(b"root-image-bytes"))
                            } else if path.ends_with("/im/v1/messages") {
                                (
                                    "application/json",
                                    bytes::Bytes::from(thread_items_json.as_str().to_owned()),
                                )
                            } else if let Some(msg_id) = path.rsplit("/im/v1/messages/").next() {
                                if let Some(payload) = single_messages.get(msg_id) {
                                    ("application/json", bytes::Bytes::from(payload.clone()))
                                } else {
                                    (
                                        "application/json",
                                        bytes::Bytes::from_static(
                                            br#"{"code":404,"msg":"not found"}"#,
                                        ),
                                    )
                                }
                            } else {
                                (
                                    "application/json",
                                    bytes::Bytes::from_static(
                                        br#"{"code":0,"data":{"name":"Engineering"}}"#,
                                    ),
                                )
                            };
                            Ok::<_, hyper::Error>(
                                hyper::Response::builder()
                                    .header("Content-Type", content_type)
                                    .body(http_body_util::Full::new(body))
                                    .unwrap(),
                            )
                        }
                    },
                );
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    (format!("http://{address}"), task)
}

#[tokio::test]
async fn bare_mention_in_new_unanchored_feishu_thread_hydrates_full_history_and_root_attachments() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let thread_response = serde_json::json!({
        "code": 0,
        "data": {
            "has_more": false,
            "items": [
                {
                    "message_id": "om_root_img",
                    "chat_id": "oc_group",
                    "msg_type": "post",
                    "sender": {"id": "ou_alice", "sender_type": "user"},
                    "body": {
                        "content": serde_json::json!({
                            "title": "线上报错",
                            "content": [
                                [{"tag": "text", "text": "帮看下这个报错截图"}],
                                [{"tag": "img", "image_key": "img_root_1"}]
                            ]
                        }).to_string()
                    },
                    "create_time": "100"
                },
                {
                    "message_id": "om_reply_1",
                    "chat_id": "oc_group",
                    "msg_type": "text",
                    "sender": {"id": "ou_bob", "sender_type": "user"},
                    "body": {"content": r#"{"text":"应该是数据库超时导致的"}"#},
                    "create_time": "200"
                },
                {
                    "message_id": "om_reply_2",
                    "chat_id": "oc_group",
                    "msg_type": "text",
                    "sender": {"id": "ou_carol", "sender_type": "user"},
                    "body": {"content": r#"{"text":"而且昨天刚改过连接池参数"}"#},
                    "create_time": "300"
                },
                {
                    "message_id": "om_bare_trigger",
                    "chat_id": "oc_group",
                    "msg_type": "text",
                    "sender": {"id": "ou_dave", "sender_type": "user"},
                    "mentions": [{"key": "@_user_1", "id": "ou_bot", "id_type": "open_id", "name": "Bifrost"}],
                    "body": {"content": r#"{"text":"@_user_1"}"#},
                    "create_time": "400"
                }
            ]
        }
    })
    .to_string();
    let (base_url, server) =
        spawn_feishu_thread_history_server(thread_response, Default::default()).await;
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-bare-new-thread".to_string();
    provider.base_url = Some(base_url);

    let mut event = group_test_event(&provider.id, "om_bare_trigger", "@_user_1", true, 400);
    let msg = event.message.as_mut().unwrap();
    msg.thread_id = Some("omt_bare_1".to_string());
    msg.root_id = Some("om_root_img".to_string());
    msg.parent_id = Some("om_root_img".to_string());

    let dispatch = prepare_group_inbound_dispatch(&client, &provider, &event, &store, false)
        .await
        .unwrap()
        .expect("bare mention in new unanchored thread must dispatch");
    assert!(!dispatch.message_text.trim().is_empty());
    assert!(dispatch.message_text.contains("帮看下这个报错截图"));
    assert!(dispatch.message_text.contains("应该是数据库超时导致的"));
    assert!(dispatch.message_text.contains("而且昨天刚改过连接池参数"));
    assert!(dispatch
        .message_text
        .contains(crate::im_gateway::group_context::FEISHU_THREAD_BARE_MENTION_INSTRUCTION));
    assert!(!dispatch.message_text.contains("@_user_1"));
    assert_eq!(dispatch.referenced_images.len(), 1);
    assert_eq!(dispatch.referenced_images[0].file_key, "img_root_1");

    let binding = store
        .feishu_thread_binding(&provider.id, "oc_group", "omt_bare_1")
        .unwrap()
        .expect("thread binding created");
    assert!(!binding.initial_message.trim().is_empty());
    assert!(binding.initial_message.contains("应该是数据库超时导致的"));

    // Also verify new thread with explicit request still includes intervening thread replies
    let mut explicit = group_test_event(
        &provider.id,
        "om_explicit_trigger",
        "@_user_1 帮我排查连接池配置",
        true,
        500,
    );
    let emsg = explicit.message.as_mut().unwrap();
    emsg.thread_id = Some("omt_explicit_2".to_string());
    emsg.root_id = Some("om_root_img".to_string());
    emsg.parent_id = Some("om_root_img".to_string());
    let explicit_dispatch =
        prepare_group_inbound_dispatch(&client, &provider, &explicit, &store, false)
            .await
            .unwrap()
            .expect("explicit request in new thread must dispatch");
    assert!(explicit_dispatch
        .message_text
        .contains("应该是数据库超时导致的"));
    assert!(explicit_dispatch
        .message_text
        .contains("帮我排查连接池配置"));
    server.abort();
}

#[tokio::test]
async fn bare_mention_in_new_anchored_feishu_thread_never_produces_empty_message() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let thread_response = serde_json::json!({
        "code": 0,
        "data": {
            "has_more": false,
            "items": [
                {
                    "message_id": "om_anchor_root",
                    "chat_id": "oc_group",
                    "msg_type": "text",
                    "sender": {"id": "cli_bot", "sender_type": "app"},
                    "body": {"content": r#"{"text":"已完成 PR 分析报告"}"#},
                    "create_time": "100"
                },
                {
                    "message_id": "om_anchor_reply",
                    "chat_id": "oc_group",
                    "msg_type": "text",
                    "sender": {"id": "ou_bob", "sender_type": "user"},
                    "body": {"content": r#"{"text":"我觉得第 2 个问题也要顺便修掉"}"#},
                    "create_time": "200"
                }
            ]
        }
    })
    .to_string();
    let (base_url, server) =
        spawn_feishu_thread_history_server(thread_response, Default::default()).await;
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-bare-anchored-thread".to_string();
    provider.base_url = Some(base_url);

    // 1. Ready anchor with bare @bot
    store
        .upsert_feishu_message_anchor(
            &crate::im_gateway::group_context::FeishuMessageAnchor {
                provider_id: provider.id.clone(),
                chat_id: "oc_group".to_string(),
                message_id: "om_anchor_root".to_string(),
                source_session_key: "source-session".to_string(),
                run_id: Some("run-1".to_string()),
                runner_id: "Codex".to_string(),
                adapter: "codex".to_string(),
                transport: "app_server".to_string(),
                external_thread_id: Some("ext-thread-1".to_string()),
                external_turn_id: Some("ext-turn-1".to_string()),
                checkpoint_thread_id: None,
                status: "ready".to_string(),
            },
            1,
        )
        .unwrap();
    let mut bare_ready = group_test_event(&provider.id, "om_bare_ready", "@_user_1", true, 300);
    let msg = bare_ready.message.as_mut().unwrap();
    msg.thread_id = Some("omt_anchor_ready".to_string());
    msg.root_id = Some("om_anchor_root".to_string());
    msg.parent_id = Some("om_anchor_root".to_string());

    let dispatch = prepare_group_inbound_dispatch(&client, &provider, &bare_ready, &store, false)
        .await
        .unwrap()
        .expect("bare mention in anchored ready thread must dispatch");
    assert!(!dispatch.message_text.trim().is_empty());
    assert!(dispatch.message_text.contains("已完成 PR 分析报告"));
    assert!(dispatch
        .message_text
        .contains("我觉得第 2 个问题也要顺便修掉"));
    assert!(dispatch
        .message_text
        .contains(crate::im_gateway::group_context::FEISHU_THREAD_BARE_MENTION_INSTRUCTION));
    assert_eq!(
        dispatch.thread_anchor_message_id.as_deref(),
        Some("om_anchor_root")
    );

    // 2. Pending anchor with bare @bot sets BOTH message_text and fallback_message non-empty
    store
        .upsert_feishu_message_anchor(
            &crate::im_gateway::group_context::FeishuMessageAnchor {
                provider_id: provider.id.clone(),
                chat_id: "oc_group".to_string(),
                message_id: "om_anchor_pending".to_string(),
                source_session_key: "source-session".to_string(),
                run_id: Some("run-2".to_string()),
                runner_id: "Traex".to_string(),
                adapter: crate::im_gateway::external_cli::TRAEX_ADAPTER.to_string(),
                transport: "app_server".to_string(),
                external_thread_id: Some("traex-1".to_string()),
                external_turn_id: None,
                checkpoint_thread_id: None,
                status: "pending".to_string(),
            },
            2,
        )
        .unwrap();
    let mut bare_pending = group_test_event(&provider.id, "om_bare_pending", "@_user_1", true, 301);
    let pmsg = bare_pending.message.as_mut().unwrap();
    pmsg.thread_id = Some("omt_anchor_pending".to_string());
    pmsg.root_id = Some("om_anchor_pending".to_string());
    pmsg.parent_id = None; // even without parent_id, thread_id/root_id triggers AgentTrigger

    let pending_dispatch =
        prepare_group_inbound_dispatch(&client, &provider, &bare_pending, &store, false)
            .await
            .unwrap()
            .expect("bare mention in pending anchored thread must dispatch");
    assert!(!pending_dispatch.message_text.trim().is_empty());
    let fallback = pending_dispatch
        .thread_fallback_message
        .as_deref()
        .expect("pending anchor fallback");
    assert!(!fallback.trim().is_empty());
    assert!(fallback.contains("我觉得第 2 个问题也要顺便修掉"));
    server.abort();
}

#[tokio::test]
async fn bare_mention_in_already_bound_thread_and_fallback_read_full_thread_context() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let provider_id = "feishu-bound-bare-mention";
    let topic_session = crate::im_gateway::group_context::build_group_thread_session_key(
        provider_id,
        "oc_group",
        "omt_bound",
    );
    store
        .claim_feishu_thread_binding(
            &crate::im_gateway::group_context::FeishuThreadBinding {
                provider_id: provider_id.to_string(),
                chat_id: "oc_group".to_string(),
                feishu_thread_id: "omt_bound".to_string(),
                root_message_id: "om_root".to_string(),
                derived_session_key: topic_session.clone(),
                source_kind: "message_context".to_string(),
                source_message_id: "om_root".to_string(),
                source_adapter: None,
                source_thread_id: None,
                source_turn_id: None,
                trigger_message_id: "om_first".to_string(),
                initial_message: "first turn".to_string(),
                fallback_message: None,
                initial_event_json: None,
                state: "ready".to_string(),
                auto_follow: None,
                last_bot_active_at: None,
                last_observed_seq: 0,
            },
            1,
        )
        .unwrap();

    // 1. Thread list API works -> returns root + intervening human replies
    let thread_response = serde_json::json!({
        "code": 0,
        "data": {
            "has_more": false,
            "items": [
                {
                    "message_id": "om_root",
                    "chat_id": "oc_group",
                    "msg_type": "text",
                    "sender": {"id": "ou_alice", "sender_type": "user"},
                    "body": {"content": r#"{"text":"原话题：发布 0.0.219"}"#},
                    "create_time": "10"
                },
                {
                    "message_id": "om_human_between",
                    "chat_id": "oc_group",
                    "msg_type": "text",
                    "sender": {"id": "ou_bob", "sender_type": "user"},
                    "body": {"content": r#"{"text":"我们改主意了，先只修 hotfix"}"#},
                    "create_time": "20"
                }
            ]
        }
    })
    .to_string();
    let (base_url, server) =
        spawn_feishu_thread_history_server(thread_response, Default::default()).await;
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = provider_id.to_string();
    provider.base_url = Some(base_url);

    // Ambient human message in bound thread gets recorded locally without dispatching
    let mut ambient =
        group_test_event(provider_id, "om_local_ambient", "本地记录的讨论", false, 25);
    let amsg = ambient.message.as_mut().unwrap();
    amsg.thread_id = Some("omt_bound".to_string());
    amsg.root_id = Some("om_root".to_string());
    amsg.parent_id = Some("om_root".to_string());
    assert!(matches!(
        prepare_group_inbound_dispatch(&client, &provider, &ambient, &store, false)
            .await
            .unwrap(),
        GroupInboundDispatch::Ambient
    ));

    // Bare @bot in already-bound thread hydrates full thread via Feishu API
    let mut bare_followup = group_test_event(provider_id, "om_bare_2", "@_user_1", true, 30);
    let fmsg = bare_followup.message.as_mut().unwrap();
    fmsg.thread_id = Some("omt_bound".to_string());
    fmsg.root_id = Some("om_root".to_string());
    fmsg.parent_id = Some("om_root".to_string());
    let dispatch =
        prepare_group_inbound_dispatch(&client, &provider, &bare_followup, &store, false)
            .await
            .unwrap()
            .expect("bare mention in bound thread must dispatch");
    assert_eq!(dispatch.session_key, topic_session);
    assert!(dispatch.message_text.contains("原话题：发布 0.0.219"));
    assert!(dispatch
        .message_text
        .contains("我们改主意了，先只修 hotfix"));
    assert!(dispatch
        .message_text
        .contains(crate::im_gateway::group_context::FEISHU_THREAD_BARE_MENTION_INSTRUCTION));
    server.abort();

    // 2. When thread list API returns permission error, degrades cleanly to fetch_message(root) + local ledger
    let mut singles = std::collections::HashMap::new();
    singles.insert(
        "om_root".to_string(),
        r#"{"code":0,"data":{"items":[{"message_id":"om_root","chat_id":"oc_group","msg_type":"text","sender":{"id":"ou_alice","sender_type":"user"},"body":{"content":"{\"text\":\"降级读取的根消息\"}"},"create_time":"10"}]}}"#
            .to_string(),
    );
    let (fallback_url, fallback_server) = spawn_feishu_thread_history_server(
        r#"{"code":230027,"msg":"Lack of necessary permissions"}"#.to_string(),
        singles,
    )
    .await;
    provider.base_url = Some(fallback_url);

    let mut bare_fallback = group_test_event(provider_id, "om_bare_3", "@_user_1", true, 40);
    let bmsg = bare_fallback.message.as_mut().unwrap();
    bmsg.thread_id = Some("omt_bound".to_string());
    bmsg.root_id = Some("om_root".to_string());
    bmsg.parent_id = Some("om_root".to_string());
    let degraded =
        prepare_group_inbound_dispatch(&client, &provider, &bare_fallback, &store, false)
            .await
            .unwrap()
            .expect("degraded fallback must still dispatch with non-empty context");
    assert!(degraded.message_text.contains("降级读取的根消息"));
    assert!(degraded.message_text.contains("本地记录的讨论"));
    assert!(degraded
        .message_text
        .contains(crate::im_gateway::group_context::FEISHU_THREAD_BARE_MENTION_INSTRUCTION));
    fallback_server.abort();

    // 3. Even with completely unreachable endpoint and empty thread ledger, bound bare @bot never produces empty string
    let temp_empty = tempfile::tempdir().unwrap();
    let empty_store = ImGroupContextStore::new(temp_empty.path());
    empty_store
        .claim_feishu_thread_binding(
            &crate::im_gateway::group_context::FeishuThreadBinding {
                provider_id: provider_id.to_string(),
                chat_id: "oc_group".to_string(),
                feishu_thread_id: "omt_offline".to_string(),
                root_message_id: "om_root".to_string(),
                derived_session_key: topic_session,
                source_kind: "message_context".to_string(),
                source_message_id: "om_root".to_string(),
                source_adapter: None,
                source_thread_id: None,
                source_turn_id: None,
                trigger_message_id: "om_first".to_string(),
                initial_message: String::new(),
                fallback_message: None,
                initial_event_json: None,
                state: "ready".to_string(),
                auto_follow: None,
                last_bot_active_at: None,
                last_observed_seq: 0,
            },
            1,
        )
        .unwrap();
    provider.base_url = Some("http://127.0.0.1:9".to_string());
    let mut offline_bare = group_test_event(provider_id, "om_bare_offline", "@_user_1", true, 50);
    let omsg = offline_bare.message.as_mut().unwrap();
    omsg.thread_id = Some("omt_offline".to_string());
    omsg.root_id = Some("om_root".to_string());
    omsg.parent_id = Some("om_root".to_string());
    let offline_dispatch =
        prepare_group_inbound_dispatch(&client, &provider, &offline_bare, &empty_store, false)
            .await
            .unwrap()
            .expect("offline bound bare mention must still produce non-empty instruction");
    assert!(offline_dispatch.message_text.contains(
        crate::im_gateway::group_context::FEISHU_THREAD_BARE_MENTION_NO_CONTEXT_INSTRUCTION
    ));
}

#[tokio::test]
async fn thread_history_rejects_cross_chat_messages_in_both_list_and_root_fallback() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-thread-cross-chat".to_string();

    // 1. Cross-chat item inside thread list response
    let leaked_list = serde_json::json!({
        "code": 0,
        "data": {
            "has_more": false,
            "items": [
                {
                    "message_id": "om_leak",
                    "chat_id": "oc_other_group",
                    "msg_type": "text",
                    "sender": {"id": "ou_other", "sender_type": "user"},
                    "body": {"content": r#"{"text":"secret"}"#}
                }
            ]
        }
    })
    .to_string();
    let (url1, server1) = spawn_feishu_thread_history_server(leaked_list, Default::default()).await;
    provider.base_url = Some(url1);
    let mut event = group_test_event(&provider.id, "om_trig_leak", "@_user_1", true, 10);
    let msg = event.message.as_mut().unwrap();
    msg.thread_id = Some("omt_leak".to_string());
    msg.root_id = Some("om_leak".to_string());
    msg.parent_id = Some("om_leak".to_string());
    let err = match prepare_group_inbound_dispatch(&client, &provider, &event, &store, false).await
    {
        Err(error) => error,
        Ok(_) => panic!("cross-chat thread messages must be rejected"),
    };
    assert!(err.contains("不属于当前群聊"));
    server1.abort();

    // 2. Thread list omits root, and single root fetch returns cross-chat message
    let list_without_root = serde_json::json!({
        "code": 0,
        "data": {
            "has_more": false,
            "items": [
                {
                    "message_id": "om_child",
                    "chat_id": "oc_group",
                    "msg_type": "text",
                    "sender": {"id": "ou_u", "sender_type": "user"},
                    "body": {"content": r#"{"text":"child"}"#}
                }
            ]
        }
    })
    .to_string();
    let mut singles = std::collections::HashMap::new();
    singles.insert(
        "om_missing_root".to_string(),
        r#"{"code":0,"data":{"items":[{"message_id":"om_missing_root","chat_id":"oc_other_group","msg_type":"text","sender":{"id":"ou_x","sender_type":"user"},"body":{"content":"{\"text\":\"secret root\"}"}}]}}"#
            .to_string(),
    );
    let (url2, server2) = spawn_feishu_thread_history_server(list_without_root, singles).await;
    provider.base_url = Some(url2);
    let mut event2 = group_test_event(&provider.id, "om_trig_leak2", "@_user_1", true, 11);
    let msg2 = event2.message.as_mut().unwrap();
    msg2.thread_id = Some("omt_leak_2".to_string());
    msg2.root_id = Some("om_missing_root".to_string());
    msg2.parent_id = Some("om_missing_root".to_string());
    let err2 =
        match prepare_group_inbound_dispatch(&client, &provider, &event2, &store, false).await {
            Err(error) => error,
            Ok(_) => panic!("cross-chat root message must be rejected"),
        };
    assert!(err2.contains("不属于当前群聊"));
    server2.abort();
}

#[tokio::test]
async fn non_thread_group_bare_mention_uses_recent_ambient_context_and_preserves_explicit_help() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-group-bare-ambient".to_string();
    provider.base_url = Some("http://127.0.0.1:9".to_string());

    // 1. Zero ambient messages -> bare @bot keeps /help command
    let bare_empty = group_test_event(&provider.id, "m0", "@_user_1", true, 1);
    let help_dispatch =
        prepare_group_inbound_dispatch(&client, &provider, &bare_empty, &store, false)
            .await
            .unwrap()
            .expect("bare mention without context returns /help");
    assert_eq!(help_dispatch.message_text, "/help");

    // 2. Ambient messages arrive -> explicit @bot /help still stays /help
    let ambient = group_test_event(
        &provider.id,
        "m1",
        "部署脚本在 macOS 上报错退出 1",
        false,
        2,
    );
    assert!(matches!(
        prepare_group_inbound_dispatch(&client, &provider, &ambient, &store, false)
            .await
            .unwrap(),
        GroupInboundDispatch::Ambient
    ));
    let explicit_help = group_test_event(&provider.id, "m2", "@_user_1 /help", true, 3);
    let explicit_help_dispatch =
        prepare_group_inbound_dispatch(&client, &provider, &explicit_help, &store, false)
            .await
            .unwrap()
            .expect("explicit /help must stay /help");
    assert_eq!(explicit_help_dispatch.message_text, "/help");

    // 3. Bare @bot with unassigned ambient messages -> upgrades to AgentTrigger with group context
    let bare_with_ctx = group_test_event(&provider.id, "m3", "@_user_1", true, 4);
    let ctx_dispatch =
        prepare_group_inbound_dispatch(&client, &provider, &bare_with_ctx, &store, false)
            .await
            .unwrap()
            .expect("bare mention with ambient context must dispatch to Agent");
    assert!(ctx_dispatch
        .message_text
        .contains("部署脚本在 macOS 上报错退出 1"));
    assert!(ctx_dispatch
        .message_text
        .contains(crate::im_gateway::group_context::FEISHU_GROUP_BARE_MENTION_INSTRUCTION));
    assert!(ctx_dispatch.group_turn_id.is_some());
}

#[tokio::test]
async fn worker_anchor_bare_mention_in_thread_hydrates_full_thread_context() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let session_manager = ImAgentSessionManager::new(300);
    let thread_response = serde_json::json!({
        "code": 0,
        "data": {
            "has_more": false,
            "items": [
                {
                    "message_id": "om_worker_card",
                    "chat_id": "oc_group",
                    "msg_type": "text",
                    "sender": {"id": "cli_bot", "sender_type": "app"},
                    "body": {"content": r#"{"text":"Worker wt_1 正在跑测试"}"#},
                    "create_time": "10"
                },
                {
                    "message_id": "om_worker_note",
                    "chat_id": "oc_group",
                    "msg_type": "text",
                    "sender": {"id": "ou_alice", "sender_type": "user"},
                    "body": {"content": r#"{"text":"顺便也检查下 Windows 编译"}"#},
                    "create_time": "20"
                }
            ]
        }
    })
    .to_string();
    let (base_url, server) =
        spawn_feishu_thread_history_server(thread_response, Default::default()).await;
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut provider = recorder_test_provider();
    provider.id = "feishu-worker-bare".to_string();
    provider.base_url = Some(base_url);

    let anchor = crate::im_gateway::ManagerWorkerAnchor {
        provider_id: provider.id.clone(),
        message_id: "om_worker_card".to_string(),
        task_id: "wt_1".to_string(),
        chat_id: "oc_group".to_string(),
        worker_session_key: "worker-session".to_string(),
        manager_session_key: "manager-session".to_string(),
        kind: "progress_card".to_string(),
        created_at: 1,
    };
    let task = crate::im_gateway::ManagerTask {
        task_id: "wt_1".to_string(),
        provider_id: provider.id.clone(),
        parent_session_key: "manager-session".to_string(),
        worker_session_key: "worker-session".to_string(),
        name: "fix".to_string(),
        role: crate::im_gateway::ManagerTaskRole::Worker,
        depth: 1,
        runner_id: "Codex".to_string(),
        adapter: "codex".to_string(),
        model: None,
        reasoning_effort: None,
        prompt: "p".to_string(),
        work_dir: "/tmp".to_string(),
        source_repo_dir: None,
        worktree_path: None,
        worktree_branch: None,
        device_selector: None,
        device_name: None,
        remote_call_id: None,
        status: crate::im_gateway::ManagerTaskStatus::Running,
        im_receive_id_type: None,
        im_receive_id: None,
        im_reply_to_message_id: None,
        im_reply_in_thread: false,
        im_thread_id: None,
        progress_card_message_id: Some("om_worker_card".to_string()),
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

    let mut bare = group_test_event(&provider.id, "om_worker_bare", "@_user_1", true, 30);
    let msg = bare.message.as_mut().unwrap();
    msg.thread_id = Some("omt_worker_1".to_string());
    msg.root_id = Some("om_worker_card".to_string());
    msg.parent_id = Some("om_worker_card".to_string());

    let dispatch = prepare_group_worker_anchor_dispatch(
        &client,
        &provider,
        &bare,
        &store,
        &session_manager,
        &anchor,
        &task,
    )
    .await
    .expect("worker anchor bare mention must dispatch with thread context");
    assert_eq!(dispatch.priority_worker_task_id.as_deref(), Some("wt_1"));
    assert!(dispatch.message_text.contains("Worker wt_1 正在跑测试"));
    assert!(dispatch.message_text.contains("顺便也检查下 Windows 编译"));
    assert!(dispatch
        .message_text
        .contains(crate::im_gateway::group_context::FEISHU_THREAD_BARE_MENTION_INSTRUCTION));

    // Human mention under worker card stays ambient and gets recorded locally
    let mut human_mention = group_test_event(
        &provider.id,
        "om_worker_human",
        "@_user_2 帮看一眼",
        false,
        31,
    );
    let hmsg = human_mention.message.as_mut().unwrap();
    hmsg.mentions.push(crate::im_gateway::types::ImMention {
        key: "@_user_2".to_string(),
        open_id: Some("ou_human".to_string()),
        name: Some("Alice".to_string()),
        tenant_key: None,
        is_bot: false,
    });
    hmsg.thread_id = Some("omt_worker_1".to_string());
    hmsg.root_id = Some("om_worker_card".to_string());
    assert!(matches!(
        prepare_group_worker_anchor_dispatch(
            &client,
            &provider,
            &human_mention,
            &store,
            &session_manager,
            &anchor,
            &task,
        )
        .await,
        GroupInboundDispatch::Ambient
    ));

    // Non-thread direct reply with bare @bot under worker card produces non-empty fallback
    let mut direct_reply = group_test_event(&provider.id, "om_worker_reply", "@_user_1", true, 32);
    direct_reply.message.as_mut().unwrap().parent_id = Some("om_worker_card".to_string());
    let direct_dispatch = prepare_group_worker_anchor_dispatch(
        &client,
        &provider,
        &direct_reply,
        &store,
        &session_manager,
        &anchor,
        &task,
    )
    .await
    .expect("direct worker reply bare mention must dispatch");
    assert!(direct_dispatch.message_text.contains(
        crate::im_gateway::group_context::FEISHU_THREAD_BARE_MENTION_NO_CONTEXT_INSTRUCTION
    ));
    server.abort();

    // Cross-chat leak in worker thread history falls back cleanly without leaking cross-chat content
    let cross_chat_list = serde_json::json!({
        "code": 0,
        "data": {
            "has_more": false,
            "items": [{
                "message_id": "om_leak",
                "chat_id": "oc_other_group",
                "msg_type": "text",
                "sender": {"id": "ou_x", "sender_type": "user"},
                "body": {"content": r#"{"text":"cross-chat secret"}"#}
            }]
        }
    })
    .to_string();
    let (leak_url, leak_server) =
        spawn_feishu_thread_history_server(cross_chat_list, Default::default()).await;
    provider.base_url = Some(leak_url);
    let safe_dispatch = prepare_group_worker_anchor_dispatch(
        &client,
        &provider,
        &bare,
        &store,
        &session_manager,
        &anchor,
        &task,
    )
    .await
    .expect("worker bare mention falls back safely on cross-chat rejection");
    assert!(!safe_dispatch.message_text.contains("cross-chat secret"));
    assert!(safe_dispatch.message_text.contains(
        crate::im_gateway::group_context::FEISHU_THREAD_BARE_MENTION_NO_CONTEXT_INSTRUCTION
    ));
    leak_server.abort();
}

#[tokio::test]
async fn thread_hydration_and_route_helpers_cover_missing_root_recovery_and_error_branches() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let mut provider = recorder_test_provider();
    provider.id = "feishu-edge-coverage".to_string();

    // 1. group_dispatch_session_key & resolve_route_agent_message_text
    let mut thread_evt = group_test_event(&provider.id, "m_key", "@_user_1", true, 1);
    thread_evt.message.as_mut().unwrap().thread_id = Some("omt_k".to_string());
    thread_evt.message.as_mut().unwrap().root_id = Some("om_r".to_string());
    assert_eq!(
        group_dispatch_session_key(&provider, &thread_evt).as_deref(),
        Some("im:feishu-edge-coverage:group:oc_group:thread:omt_k")
    );
    provider.agent_config = Some(crate::im_gateway::types::ImProviderAgentConfig {
        mode: Some(crate::im_gateway::types::ImProviderAgentMode::Direct),
        ..Default::default()
    });
    assert_eq!(
        group_dispatch_session_key(&provider, &thread_evt).as_deref(),
        Some("im:feishu-edge-coverage:direct:group:oc_group:thread:omt_k")
    );
    provider.agent_config = None;

    let mut prepared = PreparedInboundDispatch {
        message_text: "hydrated thread prompt".to_string(),
        session_key: "s".to_string(),
        group_turn_id: None,
        reset_group_context: false,
        direct_reply: None,
        thread_anchor_message_id: None,
        thread_fallback_message: None,
        referenced_images: Vec::new(),
        referenced_files: Vec::new(),
        attachment_notices: Vec::new(),
        priority_worker_task_id: None,
    };
    assert_eq!(
        resolve_route_agent_message_text(true, &provider, &thread_evt, &prepared, "").as_deref(),
        Some("hydrated thread prompt")
    );
    prepared.message_text = "   ".to_string();
    assert_eq!(
        resolve_route_agent_message_text(true, &provider, &thread_evt, &prepared, "@_user_1"),
        None
    );

    // 2. Recovering a legacy binding whose initial_message was empty yields non-empty prompt
    store
        .claim_feishu_thread_binding(
            &crate::im_gateway::group_context::FeishuThreadBinding {
                provider_id: provider.id.clone(),
                chat_id: "oc_group".to_string(),
                feishu_thread_id: "omt_legacy_empty".to_string(),
                root_message_id: "om_r".to_string(),
                derived_session_key: "derived-legacy".to_string(),
                source_kind: "local_checkpoint".to_string(),
                source_message_id: "om_r".to_string(),
                source_adapter: Some("codex".to_string()),
                source_thread_id: Some("t".to_string()),
                source_turn_id: Some("u".to_string()),
                trigger_message_id: "om_legacy_trig".to_string(),
                initial_message: String::new(),
                fallback_message: None,
                initial_event_json: None,
                state: "recovering".to_string(),
                auto_follow: None,
                last_bot_active_at: None,
                last_observed_seq: 0,
            },
            1,
        )
        .unwrap();
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let mut legacy_evt = group_test_event(&provider.id, "om_legacy_trig", "@_user_1", true, 2);
    legacy_evt.message.as_mut().unwrap().thread_id = Some("omt_legacy_empty".to_string());
    legacy_evt.message.as_mut().unwrap().root_id = Some("om_r".to_string());
    let recovered = prepare_group_inbound_dispatch(&client, &provider, &legacy_evt, &store, false)
        .await
        .unwrap()
        .expect("legacy empty initial_message recovery must dispatch");
    assert!(recovered.message_text.contains(
        crate::im_gateway::group_context::FEISHU_THREAD_BARE_MENTION_NO_CONTEXT_INSTRUCTION
    ));

    // 3. Thread list omits root -> fetches same-chat root (with image) and prepends it
    let child_only_list = serde_json::json!({
        "code": 0,
        "data": {
            "has_more": false,
            "items": [{
                "message_id": "om_child_1",
                "chat_id": "oc_group",
                "msg_type": "text",
                "sender": {"id": "ou_bob", "sender_type": "user"},
                "body": {"content": r#"{"text":"子回复内容"}"#},
                "create_time": "200"
            }]
        }
    })
    .to_string();
    let mut singles = std::collections::HashMap::new();
    singles.insert(
        "om_missing_root_ok".to_string(),
        r#"{"code":0,"data":{"items":[{"message_id":"om_missing_root_ok","chat_id":"oc_group","msg_type":"image","sender":{"id":"ou_alice","sender_type":"user"},"body":{"content":"{\"image_key\":\"img_root_1\"}"},"create_time":"100"}]}}"#
            .to_string(),
    );
    let (ok_url, ok_server) = spawn_feishu_thread_history_server(child_only_list, singles).await;
    provider.base_url = Some(ok_url);
    let mut prepend_evt = group_test_event(&provider.id, "om_trig_prepend", "@_user_1", true, 3);
    prepend_evt.message.as_mut().unwrap().thread_id = Some("omt_prepend".to_string());
    prepend_evt.message.as_mut().unwrap().root_id = Some("om_missing_root_ok".to_string());
    let prepend_dispatch =
        prepare_group_inbound_dispatch(&client, &provider, &prepend_evt, &store, false)
            .await
            .unwrap()
            .expect("missing root must be fetched and prepended");
    assert!(prepend_dispatch.message_text.contains("[图片]"));
    assert!(prepend_dispatch.message_text.contains("子回复内容"));
    assert_eq!(prepend_dispatch.referenced_images.len(), 1);
    ok_server.abort();

    // 4. Thread list returns only trigger message & missing root fetch fails -> surfaces error
    let self_only_list = serde_json::json!({
        "code": 0,
        "data": {
            "has_more": false,
            "items": [{
                "message_id": "om_only_self",
                "chat_id": "oc_group",
                "msg_type": "text",
                "sender": {"id": "ou_bob", "sender_type": "user"},
                "body": {"content": r#"{"text":"@_user_1"}"#}
            }]
        }
    })
    .to_string();
    let (self_url, self_server) =
        spawn_feishu_thread_history_server(self_only_list, Default::default()).await;
    provider.base_url = Some(self_url);
    let mut self_evt = group_test_event(&provider.id, "om_only_self", "@_user_1", true, 4);
    self_evt.message.as_mut().unwrap().thread_id = Some("omt_self_only".to_string());
    self_evt.message.as_mut().unwrap().root_id = Some("om_gone_root".to_string());
    assert!(
        prepare_group_inbound_dispatch(&client, &provider, &self_evt, &store, false)
            .await
            .is_err()
    );
    self_server.abort();

    // 5. Thread list fails -> root fetch returns cross-chat message -> rejects cross-chat
    let mut cross_singles = std::collections::HashMap::new();
    cross_singles.insert(
        "om_cross_fb".to_string(),
        r#"{"code":0,"data":{"items":[{"message_id":"om_cross_fb","chat_id":"oc_other","msg_type":"text","sender":{"id":"ou_x","sender_type":"user"},"body":{"content":"{\"text\":\"secret\"}"}}]}}"#
            .to_string(),
    );
    let (fb_url, fb_server) = spawn_feishu_thread_history_server(
        r#"{"code":230027,"msg":"no scope"}"#.to_string(),
        cross_singles,
    )
    .await;
    provider.base_url = Some(fb_url);
    let mut fb_evt = group_test_event(&provider.id, "om_fb_trig", "@_user_1", true, 5);
    fb_evt.message.as_mut().unwrap().thread_id = Some("omt_fb_cross".to_string());
    fb_evt.message.as_mut().unwrap().root_id = Some("om_cross_fb".to_string());
    let fb_err =
        match prepare_group_inbound_dispatch(&client, &provider, &fb_evt, &store, false).await {
            Err(error) => error,
            Ok(_) => panic!("cross-chat fallback root must be rejected"),
        };
    assert!(fb_err.contains("不属于当前群聊"));
    fb_server.abort();

    // 6. Both list & root fail with empty local ledger and require_root=true -> surfaces error
    provider.base_url = Some("http://127.0.0.1:9".to_string());
    let mut err_evt = group_test_event(&provider.id, "om_all_fail", "@_user_1", true, 6);
    err_evt.message.as_mut().unwrap().thread_id = Some("omt_all_fail".to_string());
    err_evt.message.as_mut().unwrap().root_id = Some("om_unreachable_root".to_string());
    assert!(
        prepare_group_inbound_dispatch(&client, &provider, &err_evt, &store, false)
            .await
            .is_err()
    );

    // 7. Non-Feishu client in hydrate_feishu_thread_history covers both require_root true & false
    let non_feishu =
        ImProviderClient::Weixin(Arc::new(crate::im_gateway::weixin::WeixinProvider::new()));
    assert!(hydrate_feishu_thread_history(
        &non_feishu,
        &provider,
        &store,
        "oc_group",
        "omt_wx",
        "om_r",
        None,
        10,
        true,
    )
    .await
    .is_err());
    let local_only = hydrate_feishu_thread_history(
        &non_feishu,
        &provider,
        &store,
        "oc_group",
        "omt_wx",
        "om_r",
        None,
        10,
        false,
    )
    .await
    .expect("non-feishu optional hydration falls back to local entries");
    assert!(local_only.entries.is_empty());
}
