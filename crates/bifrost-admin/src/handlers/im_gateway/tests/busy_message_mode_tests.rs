use super::*;
use rusqlite::OptionalExtension;

fn busy_group_event(message_id: &str, text: &str, received_at: u64) -> ImEvent {
    ImEvent {
        event_id: format!("event-{message_id}"),
        provider_id: "feishu-main".to_string(),
        provider_type: ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: crate::im_gateway::types::ImEventSource {
            chat_id: Some("busy-group".to_string()),
            chat_type: Some("group".to_string()),
            user_id: Some("ou_sender".to_string()),
            user_name: Some("Alice".to_string()),
            sender_type: Some("user".to_string()),
            message_id: Some(message_id.to_string()),
        },
        message: Some(crate::im_gateway::types::ImEventMessage {
            text: text.to_string(),
            raw_type: Some("text".to_string()),
            create_time: Some(received_at),
            ..Default::default()
        }),
        received_at,
        raw_digest: None,
    }
}

fn busy_group_image_event(
    message_id: &str,
    text: &str,
    received_at: u64,
    bytes_base64: &str,
) -> ImEvent {
    let mut event = busy_group_event(message_id, text, received_at);
    let message = event.message.as_mut().expect("busy event message");
    message.raw_type = Some("image".to_string());
    message
        .images
        .push(crate::im_gateway::types::ImImageAttachment {
            file_key: format!("image-{message_id}"),
            mime_type: Some("image/png".to_string()),
            data_base64: Some(bytes_base64.to_string()),
            ..Default::default()
        });
    event
}

fn persisted_group_turn_status(store: &ImGroupContextStore, turn_id: &str) -> Option<String> {
    rusqlite::Connection::open(store.file_path())
        .unwrap()
        .query_row(
            "SELECT status FROM im_group_turns WHERE turn_id = ?1",
            rusqlite::params![turn_id],
            |row| row.get(0),
        )
        .optional()
        .unwrap()
}

fn runner_config(
    runner_id: &str,
    adapter: &str,
) -> crate::im_gateway::external_cli::ExternalCliGatewayConfig {
    let mut config = crate::im_gateway::external_cli::ExternalCliGatewayConfig::default();
    config.runners.insert(
        runner_id.to_string(),
        crate::im_gateway::external_cli::ExternalCliAgentSettings {
            enabled: true,
            adapter: adapter.to_string(),
            ..Default::default()
        },
    );
    config
}

#[test]
fn apply_busy_message_default_guides_messages_without_queueing() {
    let manager = SessionQueueManager::new();

    let result = apply_busy_message_default(
        &manager,
        "busy-default-guide",
        "继续看最新日志",
        BusyMessageDefaultMode::Guide,
    )
    .expect("guide default should be accepted");

    assert_eq!(result, BusyMessageDefaultResult::Guide { pending_count: 1 });
    assert_eq!(
        manager.guide_status("busy-default-guide"),
        vec!["继续看最新日志".to_string()]
    );
    assert!(manager.queue_status("busy-default-guide").is_empty());
}

#[test]
fn merge_pending_guide_messages_keeps_worker_guides_and_deduplicates_queue_guides() {
    let merged = merge_pending_guide_messages(
        &["worker-guide".to_string(), "shared-guide".to_string()],
        vec!["shared-guide".to_string(), "queue-guide".to_string()],
    );

    assert_eq!(
        merged,
        vec![
            "worker-guide".to_string(),
            "shared-guide".to_string(),
            "queue-guide".to_string()
        ]
    );
}

#[test]
fn apply_busy_message_default_queues_custom_runner_messages() {
    let manager = SessionQueueManager::new();

    let result = apply_busy_message_default(
        &manager,
        "busy-default-queue",
        "下一条给 Custom Runner",
        BusyMessageDefaultMode::Queue,
    )
    .expect("queue default should be accepted");

    match result {
        BusyMessageDefaultResult::Queue { items } => {
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].message, "下一条给 Custom Runner");
        }
        BusyMessageDefaultResult::Guide { .. } => panic!("custom runner default should queue"),
    }
    assert!(manager.guide_status("busy-default-queue").is_empty());
    assert_eq!(
        manager.pop_queue("busy-default-queue").as_deref(),
        Some("下一条给 Custom Runner")
    );
}

#[test]
fn queue_query_formats_empty_and_busy_thread_contents() {
    let manager = SessionQueueManager::new();
    let empty = format_queue_status("📋 当前线程排队消息", &manager.queue_status("queue-query"));
    assert!(empty.contains("当前线程排队消息"));
    assert!(empty.contains("排队已清空"));

    manager
        .push_queue("queue-query", "第一条等待处理的消息".to_string())
        .expect("queue first item");
    manager
        .push_queue("queue-query", "第二条等待处理的消息".to_string())
        .expect("queue second item");
    let busy = format_queue_status("📋 当前线程排队消息", &manager.queue_status("queue-query"));
    assert!(busy.contains("当前排队（2条）"));
    assert!(busy.contains("第一条等待处理的消息"));
    assert!(busy.contains("第二条等待处理的消息"));
}

#[tokio::test]
async fn busy_group_turns_complete_or_release_with_their_queue_outcome() {
    let temp = tempfile::tempdir().unwrap();
    let service = crate::handlers::im_gateway::ImGatewayService::new(temp.path());
    let provider = test_provider();
    let client = ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));
    let agent_config = service.agent_config_store.load();
    let session_key =
        crate::im_gateway::group_context::build_group_session_key(&provider.id, "busy-group");

    let completed_event = busy_group_event("complete", "guide", 1);
    service
        .group_context_store
        .record_event(&completed_event, "test")
        .unwrap();
    let completed_turn = service
        .group_context_store
        .prepare_turn(
            &completed_event,
            crate::im_gateway::group_context::GroupTriggerKind::Guide,
            "guide",
        )
        .unwrap();
    service
        .group_context_store
        .mark_turn_dispatched(&completed_turn.turn_id, 1)
        .unwrap();
    handle_busy_default_message(
        "guide",
        &session_key,
        &BusyMessageContext {
            queue_manager: &service.queue_manager,
            client: &client,
            provider: &provider,
            event: &completed_event,
            message_log_store: &service.message_log_store,
            agent_session_manager: &service.agent_session_manager,
            progress_registry: &service.progress_registry,
            external_cli_config_store: &service.external_cli_config_store,
            agent_config: &agent_config,
            group_context_store: &service.group_context_store,
            group_turn_id: Some(&completed_turn.turn_id),
            default_mode: BusyMessageDefaultMode::Guide,
            status_context: Default::default(),
            default_work_dir: None,
        },
    )
    .await;
    assert_eq!(
        persisted_group_turn_status(&service.group_context_store, &completed_turn.turn_id),
        Some("dispatched".to_string())
    );
    let deferred = service
        .queue_manager
        .pop_queue_item(&session_key)
        .expect("busy group guide should retain its turn in the queue");
    assert_eq!(deferred.message, "guide");
    assert_eq!(
        deferred.context.and_then(|context| context.group_turn_id),
        Some(completed_turn.turn_id.clone())
    );

    for index in 0..10 {
        service
            .queue_manager
            .push_queue(&session_key, format!("queued-{index}"))
            .unwrap();
    }
    for (message_id, text, guide_command, received_at) in [
        ("overflow", "overflow", false, 2),
        ("guide-overflow", "guide overflow", true, 3),
        ("empty", "empty", false, 4),
    ] {
        let event = busy_group_event(message_id, text, received_at);
        service
            .group_context_store
            .record_event(&event, "test")
            .unwrap();
        let turn = service
            .group_context_store
            .prepare_turn(
                &event,
                crate::im_gateway::group_context::GroupTriggerKind::Queue,
                text,
            )
            .unwrap();
        let context = BusyMessageContext {
            queue_manager: &service.queue_manager,
            client: &client,
            provider: &provider,
            event: &event,
            message_log_store: &service.message_log_store,
            agent_session_manager: &service.agent_session_manager,
            progress_registry: &service.progress_registry,
            external_cli_config_store: &service.external_cli_config_store,
            agent_config: &agent_config,
            group_context_store: &service.group_context_store,
            group_turn_id: Some(&turn.turn_id),
            default_mode: BusyMessageDefaultMode::Queue,
            status_context: Default::default(),
            default_work_dir: None,
        };
        if guide_command {
            handle_busy_guide_command(text, &session_key, &context).await;
        } else if message_id == "empty" {
            handle_busy_default_message("", &session_key, &context).await;
        } else {
            handle_busy_default_message(text, &session_key, &context).await;
        }
        assert_eq!(
            persisted_group_turn_status(&service.group_context_store, &turn.turn_id),
            None
        );
    }
}

#[tokio::test]
async fn external_busy_image_is_persisted_and_guided_into_the_active_runner() {
    let _external_cli_guard = crate::im_gateway::external_cli::external_cli_test_env_lock().await;
    let temp = tempfile::tempdir().unwrap();
    let _data_dir_guard = EnvGuard::set_data_dir(temp.path());
    let _worker_env = EnvVarGuard::remove("BIFROST_IM_GATEWAY_WORKER");
    let service = crate::handlers::im_gateway::ImGatewayService::new(temp.path());
    let provider = test_provider();
    let client = ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));
    let agent_config = service.agent_config_store.load();
    let session_key =
        crate::im_gateway::group_context::build_group_session_key(&provider.id, "image-guide");
    let event = busy_group_image_event(
        "image-guide-accepted",
        "请结合截图继续定位",
        10,
        "cG5nLWd1aWRlLWJ5dGVz",
    );
    let mut active =
        crate::im_gateway::external_cli::install_test_active_guide_session(&session_key);
    let response = tokio::spawn(async move { active.respond_next(true).await });

    handle_busy_default_message(
        "请结合截图继续定位",
        &session_key,
        &BusyMessageContext {
            queue_manager: &service.queue_manager,
            client: &client,
            provider: &provider,
            event: &event,
            message_log_store: &service.message_log_store,
            agent_session_manager: &service.agent_session_manager,
            progress_registry: &service.progress_registry,
            external_cli_config_store: &service.external_cli_config_store,
            agent_config: &agent_config,
            group_context_store: &service.group_context_store,
            group_turn_id: None,
            default_mode: BusyMessageDefaultMode::ExternalGuide,
            status_context: Default::default(),
            default_work_dir: None,
        },
    )
    .await;

    let (guide_id, prompt) = response
        .await
        .expect("join test active runner")
        .expect("respond to image guide");
    assert!(guide_id.starts_with("guide-"), "{guide_id}");
    assert!(prompt.contains("## Attached Images"), "{prompt}");
    assert!(prompt.ends_with("请结合截图继续定位\n"), "{prompt}");
    let image_path = prompt
        .lines()
        .find(|line| line.starts_with("1. `"))
        .and_then(|line| line.split('`').nth(1))
        .map(std::path::PathBuf::from)
        .expect("absolute image path in guide prompt");
    assert!(image_path.is_absolute(), "{}", image_path.display());
    assert_eq!(
        tokio::fs::read(&image_path).await.unwrap(),
        b"png-guide-bytes"
    );
    assert!(service.queue_manager.queue_status(&session_key).is_empty());
}

#[tokio::test]
async fn rejected_external_busy_image_keeps_original_text_and_bytes_in_fifo() {
    let _external_cli_guard = crate::im_gateway::external_cli::external_cli_test_env_lock().await;
    let temp = tempfile::tempdir().unwrap();
    let _data_dir_guard = EnvGuard::set_data_dir(temp.path());
    let _worker_env = EnvVarGuard::remove("BIFROST_IM_GATEWAY_WORKER");
    let service = crate::handlers::im_gateway::ImGatewayService::new(temp.path());
    let provider = test_provider();
    let client = ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));
    let agent_config = service.agent_config_store.load();
    let session_key =
        crate::im_gateway::group_context::build_group_session_key(&provider.id, "image-reject");
    let event = busy_group_image_event(
        "image-guide-rejected",
        "保留这张截图稍后处理",
        11,
        "cmVqZWN0ZWQtaW1hZ2UtYnl0ZXM=",
    );
    let mut active =
        crate::im_gateway::external_cli::install_test_active_guide_session(&session_key);
    let response = tokio::spawn(async move { active.respond_next(false).await });

    handle_busy_default_message(
        "保留这张截图稍后处理",
        &session_key,
        &BusyMessageContext {
            queue_manager: &service.queue_manager,
            client: &client,
            provider: &provider,
            event: &event,
            message_log_store: &service.message_log_store,
            agent_session_manager: &service.agent_session_manager,
            progress_registry: &service.progress_registry,
            external_cli_config_store: &service.external_cli_config_store,
            agent_config: &agent_config,
            group_context_store: &service.group_context_store,
            group_turn_id: None,
            default_mode: BusyMessageDefaultMode::ExternalGuide,
            status_context: Default::default(),
            default_work_dir: None,
        },
    )
    .await;

    let (_, prompt) = response
        .await
        .expect("join rejecting active runner")
        .expect("reject image guide");
    assert!(prompt.contains("保留这张截图稍后处理"), "{prompt}");
    let queued = service
        .queue_manager
        .pop_queue_item(&session_key)
        .expect("rejected image guide must be queued");
    assert_eq!(queued.message, "保留这张截图稍后处理");
    assert_eq!(queued.images.len(), 1);
    assert_eq!(queued.images[0].mime_type, "image/png");
    assert_eq!(queued.images[0].data, "cmVqZWN0ZWQtaW1hZ2UtYnl0ZXM=");

    for index in 0..10 {
        service
            .queue_manager
            .push_queue(&session_key, format!("already-full-{index}"))
            .unwrap();
    }
    let mut active =
        crate::im_gateway::external_cli::install_test_active_guide_session(&session_key);
    let response = tokio::spawn(async move { active.respond_next(false).await });
    handle_busy_default_message(
        "保留这张截图稍后处理",
        &session_key,
        &BusyMessageContext {
            queue_manager: &service.queue_manager,
            client: &client,
            provider: &provider,
            event: &event,
            message_log_store: &service.message_log_store,
            agent_session_manager: &service.agent_session_manager,
            progress_registry: &service.progress_registry,
            external_cli_config_store: &service.external_cli_config_store,
            agent_config: &agent_config,
            group_context_store: &service.group_context_store,
            group_turn_id: None,
            default_mode: BusyMessageDefaultMode::ExternalGuide,
            status_context: Default::default(),
            default_work_dir: None,
        },
    )
    .await;
    response
        .await
        .expect("join rejecting full-queue runner")
        .expect("reject image guide with full queue");
    assert_eq!(service.queue_manager.queue_status(&session_key).len(), 10);
}

#[tokio::test]
async fn external_busy_image_preparation_failure_keeps_original_attachment_in_fifo() {
    let _external_cli_guard = crate::im_gateway::external_cli::external_cli_test_env_lock().await;
    let temp = tempfile::tempdir().unwrap();
    let _data_dir_guard = EnvGuard::set_data_dir(temp.path());
    let _worker_env = EnvVarGuard::remove("BIFROST_IM_GATEWAY_WORKER");
    let service = crate::handlers::im_gateway::ImGatewayService::new(temp.path());
    let provider = test_provider();
    let client = ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));
    let agent_config = service.agent_config_store.load();
    let session_key = crate::im_gateway::group_context::build_group_session_key(
        &provider.id,
        "image-prepare-failure",
    );
    let event = busy_group_image_event(
        "image-guide-prepare-failure",
        "附件准备失败也不能丢",
        12,
        "cHJlcGFyZS1mYWlsdXJlLWJ5dGVz",
    );
    let blocked_data_dir = temp.path().join("not-a-directory");
    std::fs::write(&blocked_data_dir, b"block directory creation").unwrap();
    let _blocked_env = EnvVarGuard::set(
        "BIFROST_DATA_DIR",
        blocked_data_dir.to_str().expect("utf-8 blocked data dir"),
    );

    handle_busy_default_message(
        "附件准备失败也不能丢",
        &session_key,
        &BusyMessageContext {
            queue_manager: &service.queue_manager,
            client: &client,
            provider: &provider,
            event: &event,
            message_log_store: &service.message_log_store,
            agent_session_manager: &service.agent_session_manager,
            progress_registry: &service.progress_registry,
            external_cli_config_store: &service.external_cli_config_store,
            agent_config: &agent_config,
            group_context_store: &service.group_context_store,
            group_turn_id: None,
            default_mode: BusyMessageDefaultMode::ExternalGuide,
            status_context: Default::default(),
            default_work_dir: None,
        },
    )
    .await;

    let queued = service
        .queue_manager
        .pop_queue_item(&session_key)
        .expect("attachment preparation failure must queue the original input");
    assert_eq!(queued.message, "附件准备失败也不能丢");
    assert_eq!(queued.images.len(), 1);
    assert_eq!(queued.images[0].data, "cHJlcGFyZS1mYWlsdXJlLWJ5dGVz");
}

#[tokio::test]
async fn external_busy_missing_remote_attachment_is_rejected_without_empty_guide() {
    let temp = tempfile::tempdir().unwrap();
    let _data_dir_guard = EnvGuard::set_data_dir(temp.path());
    let service = crate::handlers::im_gateway::ImGatewayService::new(temp.path());
    let provider = test_provider();
    let client = ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));
    let agent_config = service.agent_config_store.load();
    let session_key = crate::im_gateway::group_context::build_group_session_key(
        &provider.id,
        "missing-remote-attachment",
    );
    let mut event = busy_group_event("missing-remote-attachment", "请看附件", 13);
    let message = event.message.as_mut().unwrap();
    message
        .images
        .push(crate::im_gateway::types::ImImageAttachment {
            file_key: "missing-image-key".to_string(),
            mime_type: Some("image/png".to_string()),
            ..Default::default()
        });

    handle_busy_default_message(
        "请看附件",
        &session_key,
        &BusyMessageContext {
            queue_manager: &service.queue_manager,
            client: &client,
            provider: &provider,
            event: &event,
            message_log_store: &service.message_log_store,
            agent_session_manager: &service.agent_session_manager,
            progress_registry: &service.progress_registry,
            external_cli_config_store: &service.external_cli_config_store,
            agent_config: &agent_config,
            group_context_store: &service.group_context_store,
            group_turn_id: None,
            default_mode: BusyMessageDefaultMode::ExternalGuide,
            status_context: Default::default(),
            default_work_dir: None,
        },
    )
    .await;

    assert!(service.queue_manager.queue_status(&session_key).is_empty());
    assert!(service.queue_manager.guide_status(&session_key).is_empty());
}

#[tokio::test]
async fn explicit_queue_mode_preserves_busy_images_and_reports_queue_overflow() {
    let temp = tempfile::tempdir().unwrap();
    let _data_dir_guard = EnvGuard::set_data_dir(temp.path());
    let service = crate::handlers::im_gateway::ImGatewayService::new(temp.path());
    let provider = test_provider();
    let client = ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));
    let agent_config = service.agent_config_store.load();
    let session_key =
        crate::im_gateway::group_context::build_group_session_key(&provider.id, "image-queue");
    let event = busy_group_image_event(
        "image-explicit-queue",
        "明确排队图片",
        13,
        "cXVldWVkLWltYWdlLWJ5dGVz",
    );
    let context = BusyMessageContext {
        queue_manager: &service.queue_manager,
        client: &client,
        provider: &provider,
        event: &event,
        message_log_store: &service.message_log_store,
        agent_session_manager: &service.agent_session_manager,
        progress_registry: &service.progress_registry,
        external_cli_config_store: &service.external_cli_config_store,
        agent_config: &agent_config,
        group_context_store: &service.group_context_store,
        group_turn_id: None,
        default_mode: BusyMessageDefaultMode::Queue,
        status_context: Default::default(),
        default_work_dir: None,
    };

    handle_busy_default_message("明确排队图片", &session_key, &context).await;
    let queued = service
        .queue_manager
        .pop_queue_item(&session_key)
        .expect("queue mode image");
    assert_eq!(queued.message, "明确排队图片");
    assert_eq!(queued.images[0].data, "cXVldWVkLWltYWdlLWJ5dGVz");

    for index in 0..10 {
        service
            .queue_manager
            .push_queue(&session_key, format!("full-{index}"))
            .unwrap();
    }
    handle_busy_default_message("溢出图片", &session_key, &context).await;
    assert_eq!(service.queue_manager.queue_status(&session_key).len(), 10);
}

#[test]
fn live_guide_group_turns_follow_the_external_run_outcome() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let queue_manager = SessionQueueManager::new();
    let session_key =
        crate::im_gateway::group_context::build_group_session_key("feishu-main", "busy-group");

    let success_event = busy_group_event("live-guide-success", "/g continue", 1);
    store.record_event(&success_event, "test").unwrap();
    let success_turn = store
        .prepare_turn(
            &success_event,
            crate::im_gateway::group_context::GroupTriggerKind::Guide,
            "continue",
        )
        .unwrap();
    store
        .mark_turn_dispatched(&success_turn.turn_id, 2)
        .unwrap();
    queue_manager.track_live_guide_turn(&session_key, success_turn.turn_id.clone());
    assert_eq!(
        persisted_group_turn_status(&store, &success_turn.turn_id).as_deref(),
        Some("dispatched")
    );
    finalize_live_guide_group_turns(&queue_manager, &store, &session_key, Ok(()));
    assert_eq!(
        persisted_group_turn_status(&store, &success_turn.turn_id).as_deref(),
        Some("completed")
    );

    let failed_event = busy_group_event("live-guide-failed", "/g fail", 3);
    store.record_event(&failed_event, "test").unwrap();
    let failed_turn = store
        .prepare_turn(
            &failed_event,
            crate::im_gateway::group_context::GroupTriggerKind::Guide,
            "fail",
        )
        .unwrap();
    store.mark_turn_dispatched(&failed_turn.turn_id, 4).unwrap();
    queue_manager.track_live_guide_turn(&session_key, failed_turn.turn_id.clone());
    finalize_live_guide_group_turns(&queue_manager, &store, &session_key, Err("runner failed"));
    assert_eq!(
        persisted_group_turn_status(&store, &failed_turn.turn_id).as_deref(),
        Some("failed")
    );
}

#[test]
fn ordinary_busy_messages_always_queue_without_creating_guides() {
    let manager = SessionQueueManager::new();

    assert_eq!(
        enqueue_busy_default_message(&manager, "empty", "   ", Vec::new()),
        Err("消息内容不能为空")
    );

    for session in ["builtin-busy", "external-busy", "web-busy"] {
        let items =
            enqueue_busy_default_message(&manager, session, "  下一条独立问题  ", Vec::new())
                .expect("ordinary busy message should queue");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].message, "下一条独立问题");
        assert!(manager.guide_status(session).is_empty());
    }
}

#[test]
fn codex_runner_metadata_resumes_queued_messages_after_current_run() {
    let mut request = crate::im_gateway::external_cli::ExternalCliRunRequest {
        images: Vec::new(),
        files: Vec::new(),
        message: "queued continuation".to_string(),
        operation: "chat".to_string(),
        params: serde_json::Value::Null,
        provider_id: Some("provider-a".to_string()),
        runner_id: Some("codex".to_string()),
        session_key: Some("im:provider-a:user-a".to_string()),
        runtime: "external_cli".to_string(),
        adapter: "codex".to_string(),
        work_dir: None,
        instructions: None,
        adapter_config: Default::default(),
        allow_work_dirs: Vec::new(),
        inject_bifrost_tools: true,
        skill_paths: Vec::new(),
    };
    let mut metadata = std::collections::BTreeMap::new();
    metadata.insert("threadId".to_string(), "thread-existing".to_string());

    apply_external_cli_resume_metadata(&mut request, &metadata);

    assert_eq!(
        request
            .params
            .get("threadId")
            .and_then(|value| value.as_str()),
        Some("thread-existing")
    );
}

#[test]
fn traex_runner_metadata_resumes_queued_messages_after_current_run() {
    let mut request = crate::im_gateway::external_cli::ExternalCliRunRequest {
        images: Vec::new(),
        files: Vec::new(),
        message: "queued continuation".to_string(),
        operation: "chat".to_string(),
        params: serde_json::Value::Null,
        provider_id: Some("provider-a".to_string()),
        runner_id: Some("traex".to_string()),
        session_key: Some("im:provider-a:user-a".to_string()),
        runtime: "external_cli".to_string(),
        adapter: crate::im_gateway::external_cli::TRAEX_ADAPTER.to_string(),
        work_dir: None,
        instructions: None,
        adapter_config: Default::default(),
        allow_work_dirs: Vec::new(),
        inject_bifrost_tools: true,
        skill_paths: Vec::new(),
    };
    let mut metadata = std::collections::BTreeMap::new();
    metadata.insert("threadId".to_string(), "trae-thread-existing".to_string());

    apply_external_cli_resume_metadata(&mut request, &metadata);

    assert_eq!(
        request
            .params
            .get("threadId")
            .and_then(|value| value.as_str()),
        Some("trae-thread-existing")
    );
}

#[test]
fn claude_code_runner_metadata_resumes_queued_messages_after_current_run() {
    let mut request = crate::im_gateway::external_cli::ExternalCliRunRequest {
        images: Vec::new(),
        files: Vec::new(),
        message: "queued continuation".to_string(),
        operation: "chat".to_string(),
        params: serde_json::Value::Null,
        provider_id: Some("provider-a".to_string()),
        runner_id: Some("claude-code".to_string()),
        session_key: Some("im:provider-a:user-a".to_string()),
        runtime: "external_cli".to_string(),
        adapter: crate::im_gateway::external_cli::CLAUDE_CODE_ADAPTER.to_string(),
        work_dir: None,
        instructions: None,
        adapter_config: Default::default(),
        allow_work_dirs: Vec::new(),
        inject_bifrost_tools: true,
        skill_paths: Vec::new(),
    };
    let mut metadata = std::collections::BTreeMap::new();
    metadata.insert(
        "threadId".to_string(),
        "claude-session-existing".to_string(),
    );

    apply_external_cli_resume_metadata(&mut request, &metadata);

    assert_eq!(
        request
            .params
            .get("threadId")
            .and_then(|value| value.as_str()),
        Some("claude-session-existing")
    );
}

#[test]
fn codex_runner_metadata_does_not_override_explicit_thread() {
    let mut request = crate::im_gateway::external_cli::ExternalCliRunRequest {
        images: Vec::new(),
        files: Vec::new(),
        message: "queued continuation".to_string(),
        operation: "chat".to_string(),
        params: serde_json::json!({ "threadId": "explicit-thread" }),
        provider_id: Some("provider-a".to_string()),
        runner_id: Some("codex".to_string()),
        session_key: Some("im:provider-a:user-a".to_string()),
        runtime: "external_cli".to_string(),
        adapter: "codex".to_string(),
        work_dir: None,
        instructions: None,
        adapter_config: Default::default(),
        allow_work_dirs: Vec::new(),
        inject_bifrost_tools: true,
        skill_paths: Vec::new(),
    };
    let mut metadata = std::collections::BTreeMap::new();
    metadata.insert("threadId".to_string(), "remembered-thread".to_string());

    apply_external_cli_resume_metadata(&mut request, &metadata);

    assert_eq!(
        request
            .params
            .get("threadId")
            .and_then(|value| value.as_str()),
        Some("explicit-thread")
    );
}

#[test]
pub(super) fn supported_external_runners_default_to_live_guide() {
    for adapter in ["codex", "traex", "claude_code", "custom_cli"] {
        let config = runner_config("runner", adapter);
        assert_eq!(
            busy_default_mode_for_agent_config(
                &bifrost_agent::AgentConfig::default(),
                &config,
                None,
            ),
            BusyMessageDefaultMode::ExternalGuide
        );
    }
}

fn busy_thread_event(
    message_id: &str,
    thread_id: Option<&str>,
    root_id: Option<&str>,
    text: &str,
    received_at: u64,
) -> ImEvent {
    let mut event = busy_group_event(message_id, text, received_at);
    if let Some(message) = event.message.as_mut() {
        message.thread_id = thread_id.map(ToString::to_string);
        message.root_id = root_id.map(ToString::to_string);
    }
    event
}

#[tokio::test]
async fn cross_thread_busy_messages_queue_instead_of_live_steering_main_chat_and_other_threads() {
    let temp = tempfile::tempdir().unwrap();
    let _data_dir_guard = EnvGuard::set_data_dir(temp.path());
    let service = crate::handlers::im_gateway::ImGatewayService::new(temp.path());
    let mut provider = test_provider();
    provider.base_url = Some("http://127.0.0.1:9/open-apis".to_string());
    let client = ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));
    let agent_config = service.agent_config_store.load();
    let session_key = "feishu-main:ou_sender";

    // Case 1: Active turn is in main chat (thread_id = None), follow-up arrives in thread B.
    service
        .queue_manager
        .set_active_turn_thread_id(session_key, None);
    let main_event = busy_thread_event("om_main_1", None, None, "main turn", 10);
    let thread_b_event = busy_thread_event(
        "om_child_b",
        Some("omt_B"),
        Some("om_root_b"),
        "follow-up in thread B",
        11,
    );

    // Direct apply_busy_message_default_with_context isolates Guide mode across threads too.
    let guide_result = apply_busy_message_default_with_context(
        &service.queue_manager,
        session_key,
        "thread B via guide default",
        BusyMessageDefaultMode::Guide,
        Some(crate::im_gateway::queue_manager::QueueItemContext {
            event_id: thread_b_event.event_id.clone(),
            message_id: thread_b_event.source.message_id.clone(),
            user_id: thread_b_event.source.user_id.clone(),
            user_name: thread_b_event.source.user_name.clone(),
            group_turn_id: None,
            thread_id: Some("omt_B".to_string()),
            root_id: Some("om_root_b".to_string()),
            ..Default::default()
        }),
    )
    .expect("cross-thread guide must fall back to queue");
    assert!(matches!(
        guide_result,
        BusyMessageDefaultResult::Queue { .. }
    ));
    assert!(service.queue_manager.guide_status(session_key).is_empty());
    let popped = service
        .queue_manager
        .pop_queue_item(session_key)
        .expect("queued thread-B item");
    let restored = super::event_loop::event_for_queue_item(&main_event, popped.context.as_ref());
    assert_eq!(
        event_thread_reply_context(&restored),
        Some(("omt_B", "om_child_b"))
    );
    assert_eq!(
        event_thread_reply_fallback_root_id(&restored, "om_child_b"),
        Some("om_root_b")
    );

    // ExternalGuide default mode with main-chat active -> thread B message queues instead of steering.
    handle_busy_default_message(
        "follow-up in thread B",
        session_key,
        &BusyMessageContext {
            queue_manager: &service.queue_manager,
            client: &client,
            provider: &provider,
            event: &thread_b_event,
            message_log_store: &service.message_log_store,
            agent_session_manager: &service.agent_session_manager,
            progress_registry: &service.progress_registry,
            external_cli_config_store: &service.external_cli_config_store,
            agent_config: &agent_config,
            group_context_store: &service.group_context_store,
            group_turn_id: None,
            default_mode: BusyMessageDefaultMode::ExternalGuide,
            status_context: Default::default(),
            default_work_dir: None,
        },
    )
    .await;
    let queued_b = service
        .queue_manager
        .pop_queue_item(session_key)
        .expect("thread-B message must be queued separately when main chat is active");
    assert_eq!(queued_b.message, "follow-up in thread B");
    assert_eq!(
        queued_b
            .context
            .as_ref()
            .and_then(|c| c.thread_id.as_deref()),
        Some("omt_B")
    );

    // Case 2: Active turn is in thread A; follow-up in thread B (both default & explicit /g) queues,
    // while same-thread A follow-up is NOT isolated.
    service
        .queue_manager
        .set_active_turn_thread_id(session_key, Some("omt_A"));
    let thread_a_followup = busy_thread_event(
        "om_child_a2",
        Some("omt_A"),
        Some("om_root_a"),
        "same thread A steer",
        12,
    );
    assert!(!should_isolate_cross_thread_busy_message(
        &service.queue_manager,
        session_key,
        &thread_a_followup,
    ));
    assert!(should_isolate_cross_thread_busy_message(
        &service.queue_manager,
        session_key,
        &thread_b_event,
    ));
    assert!(should_isolate_cross_thread_busy_message(
        &service.queue_manager,
        session_key,
        &main_event,
    ));

    // Same-thread Guide mode still injects guide directly without queueing.
    let same_thread_guide = apply_busy_message_default_with_context(
        &service.queue_manager,
        session_key,
        "same thread A guide",
        BusyMessageDefaultMode::Guide,
        Some(crate::im_gateway::queue_manager::QueueItemContext {
            event_id: thread_a_followup.event_id.clone(),
            message_id: thread_a_followup.source.message_id.clone(),
            user_id: thread_a_followup.source.user_id.clone(),
            user_name: thread_a_followup.source.user_name.clone(),
            group_turn_id: None,
            thread_id: Some("omt_A".to_string()),
            root_id: Some("om_root_a".to_string()),
            ..Default::default()
        }),
    )
    .expect("same-thread guide succeeds");
    assert_eq!(
        same_thread_guide,
        BusyMessageDefaultResult::Guide { pending_count: 1 }
    );

    // Explicit handle_busy_guide_command from thread B while thread A is active queues separately.
    handle_busy_guide_command(
        "thread B explicit guide",
        session_key,
        &BusyMessageContext {
            queue_manager: &service.queue_manager,
            client: &client,
            provider: &provider,
            event: &thread_b_event,
            message_log_store: &service.message_log_store,
            agent_session_manager: &service.agent_session_manager,
            progress_registry: &service.progress_registry,
            external_cli_config_store: &service.external_cli_config_store,
            agent_config: &agent_config,
            group_context_store: &service.group_context_store,
            group_turn_id: None,
            default_mode: BusyMessageDefaultMode::ExternalGuide,
            status_context: Default::default(),
            default_work_dir: None,
        },
    )
    .await;
    let queued_from_guide = service
        .queue_manager
        .pop_queue_item(session_key)
        .expect("cross-thread guide command must queue separately");
    assert_eq!(queued_from_guide.message, "thread B explicit guide");
    assert_eq!(
        queued_from_guide
            .context
            .as_ref()
            .and_then(|c| c.thread_id.as_deref()),
        Some("omt_B")
    );
    assert_eq!(
        queued_from_guide
            .context
            .as_ref()
            .and_then(|c| c.root_id.as_deref()),
        Some("om_root_b")
    );

    // Main-chat follow-up while thread A is active also queues and clears thread_id on restore.
    handle_busy_default_message(
        "main chat follow-up",
        session_key,
        &BusyMessageContext {
            queue_manager: &service.queue_manager,
            client: &client,
            provider: &provider,
            event: &main_event,
            message_log_store: &service.message_log_store,
            agent_session_manager: &service.agent_session_manager,
            progress_registry: &service.progress_registry,
            external_cli_config_store: &service.external_cli_config_store,
            agent_config: &agent_config,
            group_context_store: &service.group_context_store,
            group_turn_id: None,
            default_mode: BusyMessageDefaultMode::ExternalGuide,
            status_context: Default::default(),
            default_work_dir: None,
        },
    )
    .await;
    let queued_main = service
        .queue_manager
        .pop_queue_item(session_key)
        .expect("main chat message must queue when thread A is active");
    let restored_main =
        super::event_loop::event_for_queue_item(&thread_a_followup, queued_main.context.as_ref());
    assert_eq!(event_thread_reply_context(&restored_main), None);
}

#[tokio::test]
async fn feishu_thread_reply_falls_back_to_root_id_when_child_message_id_fails() {
    use http_body_util::{BodyExt, Full};
    use hyper::body::Bytes;
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use tokio::net::TcpListener;

    let recorded: Arc<std::sync::Mutex<Vec<(String, serde_json::Value)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded_srv = Arc::clone(&recorded);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let rec = Arc::clone(&recorded_srv);
            tokio::spawn(async move {
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(
                        TokioIo::new(stream),
                        service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                            let rec = Arc::clone(&rec);
                            async move {
                                let path = req.uri().path().to_string();
                                let bytes = req.collect().await.unwrap().to_bytes();
                                let body: serde_json::Value = serde_json::from_slice(&bytes)
                                    .unwrap_or(serde_json::Value::Null);
                                rec.lock().unwrap().push((path.clone(), body));

                                let (status, resp_json) =
                                    if path.ends_with("/auth/v3/tenant_access_token/internal") {
                                        (
                                            hyper::StatusCode::OK,
                                            serde_json::json!({
                                                "code": 0,
                                                "tenant_access_token": "t-mock-token",
                                                "expire": 7200
                                            }),
                                        )
                                    } else if path.contains("/im/v1/messages/om_child_fail/reply") {
                                        (
                                            hyper::StatusCode::BAD_REQUEST,
                                            serde_json::json!({
                                                "code": 230011,
                                                "msg": "cannot reply_in_thread to child message"
                                            }),
                                        )
                                    } else if path.contains("/im/v1/messages/om_root_ok/reply") {
                                        (
                                            hyper::StatusCode::OK,
                                            serde_json::json!({
                                                "code": 0,
                                                "data": { "message_id": "om_reply_via_root" }
                                            }),
                                        )
                                    } else {
                                        (
                                            hyper::StatusCode::BAD_REQUEST,
                                            serde_json::json!({
                                                "code": 230099,
                                                "msg": "unhandled reply target"
                                            }),
                                        )
                                    };

                                Ok::<_, hyper::Error>(
                                    hyper::Response::builder()
                                        .status(status)
                                        .header("content-type", "application/json")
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

    let temp = tempfile::tempdir().unwrap();
    let _data_dir_guard = EnvGuard::set_data_dir(temp.path());
    let service = crate::handlers::im_gateway::ImGatewayService::new(temp.path());
    let mut provider = test_provider();
    provider.base_url = Some(format!("http://127.0.0.1:{port}/open-apis"));
    let client = ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));

    let child_event = busy_thread_event(
        "om_child_fail",
        Some("omt_thread_1"),
        Some("om_root_ok"),
        "hello from child reply",
        20,
    );

    // 1. Manager natural reply retries against root_id when child message_id fails.
    let manager_msg_id = send_manager_natural_reply_from_work_dir(
        &client,
        &provider,
        &child_event,
        "Manager reply in thread",
        &service.message_log_store,
        None,
    )
    .await;
    assert_eq!(manager_msg_id.as_deref(), Some("om_reply_via_root"));

    // 2. Standard agent reply card retries against root_id when child message_id fails.
    let card_msg_id = send_agent_reply_from_work_dir(
        &client,
        &provider,
        &child_event,
        "Standard card reply in thread",
        &service.message_log_store,
        None,
    )
    .await;
    assert_eq!(card_msg_id.as_deref(), Some("om_reply_via_root"));

    // 3. External runner terminal card reply retries against root_id when child message_id fails.
    let terminal_msg_id = send_external_runner_terminal_reply_from_work_dir(
        &client,
        &provider,
        &child_event,
        ExternalRunnerTerminalReply {
            text: "Terminal card reply in thread",
            failed: false,
            progress_message_id: None,
            work_dir: None,
        },
        &service.message_log_store,
    )
    .await;
    assert_eq!(terminal_msg_id.as_deref(), Some("om_reply_via_root"));

    // 3b. External runner terminal card reply with explicit progress_message_id also falls back to root_id.
    let terminal_with_progress_id = send_external_runner_terminal_reply_from_work_dir(
        &client,
        &provider,
        &child_event,
        ExternalRunnerTerminalReply {
            text: "Terminal card with progress id",
            failed: false,
            progress_message_id: Some("om_child_fail"),
            work_dir: None,
        },
        &service.message_log_store,
    )
    .await;
    assert_eq!(
        terminal_with_progress_id.as_deref(),
        Some("om_reply_via_root")
    );

    // 3c. Interactive choice card patch failure falls back to reply card and retries against root_id.
    let mut callback_event = child_event.clone();
    if let Some(msg) = callback_event.message.as_mut() {
        msg.raw_type = Some("interactive_callback".to_string());
        msg.parent_id = Some("om_patch_fail".to_string());
    }
    let callback_msg_id = send_agent_reply_from_work_dir(
        &client,
        &provider,
        &callback_event,
        "Callback fallback card reply",
        &service.message_log_store,
        None,
    )
    .await;
    assert_eq!(callback_msg_id.as_deref(), Some("om_reply_via_root"));

    // Verify all 5 paths attempted child first and then fell back to root_id with reply_in_thread=true.
    {
        let calls = recorded.lock().unwrap();
        let child_attempts: Vec<_> = calls
            .iter()
            .filter(|(p, _)| p.contains("/im/v1/messages/om_child_fail/reply"))
            .collect();
        let root_attempts: Vec<_> = calls
            .iter()
            .filter(|(p, _)| p.contains("/im/v1/messages/om_root_ok/reply"))
            .collect();
        assert_eq!(child_attempts.len(), 5);
        assert_eq!(root_attempts.len(), 5);
        assert!(root_attempts
            .iter()
            .all(|(_, body)| body["reply_in_thread"] == serde_json::json!(true)));
    }

    // 4. When root_id equals message_id (or is missing), no duplicate fallback retry is attempted.
    let same_root_event = busy_thread_event(
        "om_child_fail",
        Some("omt_thread_1"),
        Some("om_child_fail"),
        "already root",
        21,
    );
    assert_eq!(
        event_thread_reply_fallback_root_id(&same_root_event, "om_child_fail"),
        None
    );
    assert!(send_manager_natural_reply_from_work_dir(
        &client,
        &provider,
        &same_root_event,
        "should fail without extra retry",
        &service.message_log_store,
        None,
    )
    .await
    .is_none());
    assert!(send_agent_reply_from_work_dir(
        &client,
        &provider,
        &same_root_event,
        "card should fail without extra retry",
        &service.message_log_store,
        None,
    )
    .await
    .is_none());
    assert!(send_external_runner_terminal_reply_from_work_dir(
        &client,
        &provider,
        &same_root_event,
        ExternalRunnerTerminalReply {
            text: "terminal should fail without extra retry",
            failed: true,
            progress_message_id: None,
            work_dir: None,
        },
        &service.message_log_store,
    )
    .await
    .is_none());

    server.abort();
}

#[tokio::test]
async fn busy_thread_bare_mention_sends_non_empty_guide_and_empty_guide_is_guarded() {
    let temp = tempfile::tempdir().unwrap();
    let _data_dir_guard = EnvGuard::set_data_dir(temp.path());
    let service = crate::handlers::im_gateway::ImGatewayService::new(temp.path());
    let mut provider = test_provider();
    provider.base_url = Some("http://127.0.0.1:9/open-apis".to_string());
    let client = ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));
    let agent_config = service.agent_config_store.load();
    let session_key = crate::im_gateway::group_context::build_group_thread_session_key(
        &provider.id,
        "oc_busy_thread",
        "omt_busy",
    );

    // 1. Defensive guard on empty guide text prevents "guide message cannot be empty"
    let empty_event = busy_thread_event("om_empty_guide", Some("omt_busy"), Some("om_root"), "", 1);
    handle_busy_guide_command(
        "   ",
        &session_key,
        &BusyMessageContext {
            queue_manager: &service.queue_manager,
            client: &client,
            provider: &provider,
            event: &empty_event,
            message_log_store: &service.message_log_store,
            agent_session_manager: &service.agent_session_manager,
            progress_registry: &service.progress_registry,
            external_cli_config_store: &service.external_cli_config_store,
            agent_config: &agent_config,
            group_context_store: &service.group_context_store,
            group_turn_id: None,
            default_mode: BusyMessageDefaultMode::ExternalGuide,
            status_context: Default::default(),
            default_work_dir: None,
        },
    )
    .await;
    assert!(service.queue_manager.queue_status(&session_key).is_empty());

    // 2. Hydrated bare @bot thread prompt delivers cleanly as a non-empty live guide
    let mut active =
        crate::im_gateway::external_cli::install_test_active_guide_session(&session_key);
    service
        .queue_manager
        .set_active_turn_thread_id(&session_key, Some("omt_busy"));
    let bare_event = busy_thread_event(
        "om_bare_busy",
        Some("omt_busy"),
        Some("om_root"),
        "@_user_1",
        2,
    );
    let prompt = crate::im_gateway::group_context::build_feishu_thread_history_prompt(
        &[crate::im_gateway::group_context::FeishuThreadHistoryEntry {
            message_id: "om_root".to_string(),
            sender_id: "ou_alice".to_string(),
            sender_name: Some("Alice".to_string()),
            sender_type: Some("user".to_string()),
            text: "请帮我检查这个报错".to_string(),
            mentions: Vec::new(),
            image_count: 0,
            file_names: Vec::new(),
            extra_attachment_count: 0,
        }],
        false,
        "ou_bob",
        Some("Bob"),
        "",
    );
    let guide_responder = tokio::spawn(async move { active.respond_next(true).await });
    handle_busy_message(
        &prompt,
        &session_key,
        BusyMessageContext {
            queue_manager: &service.queue_manager,
            client: &client,
            provider: &provider,
            event: &bare_event,
            message_log_store: &service.message_log_store,
            agent_session_manager: &service.agent_session_manager,
            progress_registry: &service.progress_registry,
            external_cli_config_store: &service.external_cli_config_store,
            agent_config: &agent_config,
            group_context_store: &service.group_context_store,
            group_turn_id: None,
            default_mode: BusyMessageDefaultMode::ExternalGuide,
            status_context: Default::default(),
            default_work_dir: None,
        },
    )
    .await;
    let (_guide_id, delivered) = guide_responder
        .await
        .expect("join active guide session")
        .expect("active guide session received non-empty hydrated prompt");
    assert!(delivered.contains("请帮我检查这个报错"));
    assert!(delivered
        .contains(crate::im_gateway::group_context::FEISHU_THREAD_BARE_MENTION_INSTRUCTION));
}

#[tokio::test]
async fn queued_external_session_enqueues_consecutive_text_and_image_messages_cleanly() {
    let _external_cli_guard = crate::im_gateway::external_cli::external_cli_test_env_lock().await;
    let temp = tempfile::tempdir().unwrap();
    let _data_dir_guard = EnvGuard::set_data_dir(temp.path());
    let _worker_env = EnvVarGuard::remove("BIFROST_IM_GATEWAY_WORKER");
    let service = crate::handlers::im_gateway::ImGatewayService::new(temp.path());
    let mut provider = test_provider();
    provider.agent_config = Some(crate::im_gateway::types::ImProviderAgentConfig {
        mode: Some(crate::im_gateway::types::ImProviderAgentMode::Direct),
        ..Default::default()
    });
    let client = ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));
    let agent_config = service.agent_config_store.load();
    let session_key =
        crate::im_gateway::group_context::build_group_session_key(&provider.id, "queued-followup");

    let _cancel_tx = crate::im_gateway::external_cli::test_mark_worker_session_queued(&session_key);
    assert!(crate::im_gateway::external_cli::is_worker_session_queued_only(&session_key));

    let text_event = busy_group_event("queued-followup-text", "先帮我看下这个日志", 20);
    handle_busy_default_message(
        "先帮我看下这个日志",
        &session_key,
        &BusyMessageContext {
            queue_manager: &service.queue_manager,
            client: &client,
            provider: &provider,
            event: &text_event,
            message_log_store: &service.message_log_store,
            agent_session_manager: &service.agent_session_manager,
            progress_registry: &service.progress_registry,
            external_cli_config_store: &service.external_cli_config_store,
            agent_config: &agent_config,
            group_context_store: &service.group_context_store,
            group_turn_id: None,
            default_mode: BusyMessageDefaultMode::ExternalGuide,
            status_context: Default::default(),
            default_work_dir: None,
        },
    )
    .await;

    let img_event = busy_group_image_event(
        "queued-followup-img",
        "补一张报错截图",
        21,
        "cXVldWVkLWltZy1ieXRlcw==",
    );
    handle_busy_default_message(
        "补一张报错截图",
        &session_key,
        &BusyMessageContext {
            queue_manager: &service.queue_manager,
            client: &client,
            provider: &provider,
            event: &img_event,
            message_log_store: &service.message_log_store,
            agent_session_manager: &service.agent_session_manager,
            progress_registry: &service.progress_registry,
            external_cli_config_store: &service.external_cli_config_store,
            agent_config: &agent_config,
            group_context_store: &service.group_context_store,
            group_turn_id: None,
            default_mode: BusyMessageDefaultMode::ExternalGuide,
            status_context: Default::default(),
            default_work_dir: None,
        },
    )
    .await;

    crate::im_gateway::external_cli::test_clear_worker_session_queued(&session_key);

    let first = service
        .queue_manager
        .pop_queue_item(&session_key)
        .expect("first follow-up queued");
    assert_eq!(first.message, "先帮我看下这个日志");
    assert!(first.images.is_empty());

    let second = service
        .queue_manager
        .pop_queue_item(&session_key)
        .expect("second follow-up with image queued");
    assert_eq!(second.message, "补一张报错截图");
    assert_eq!(second.images.len(), 1);
    assert_eq!(second.images[0].data, "cXVldWVkLWltZy1ieXRlcw==");
    assert!(service.queue_manager.queue_status(&session_key).is_empty());
}

mod weixin;
