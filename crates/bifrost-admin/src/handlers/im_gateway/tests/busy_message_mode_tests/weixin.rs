use super::*;

#[tokio::test]
async fn delivery_policy_busy_weixin_keeps_the_queue_without_an_ack_or_card() {
    use crate::im_gateway::{
        types::{ImProviderAgentConfig, ImProviderAgentMode},
        weixin::weixin_tests::delivery_mock,
    };
    let temp = tempfile::tempdir().unwrap();
    let service = ImGatewayService::new(temp.path());
    let (mut provider, requests) = delivery_mock().await;
    provider.agent_config = Some(ImProviderAgentConfig {
        mode: Some(ImProviderAgentMode::Direct),
        ..Default::default()
    });
    let client = service.provider_client(&provider);
    let wx = client.weixin().unwrap();
    let user = provider.owner_open_id.as_deref().unwrap();
    wx.store_context_for_test(&provider, user, "context")
        .unwrap();
    let session_key = build_session_key(&provider.id, Some(user));
    let mut event = busy_group_event("busy", "follow up", 1);
    event.provider_id = provider.id.clone();
    event.provider_type = ImProviderType::Weixin;
    event.source.chat_id = Some(user.to_string());
    event.source.chat_type = Some("p2p".into());
    event.source.user_id = Some(user.to_string());
    let agent_config = service.agent_config_store.load();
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
    handle_busy_default_message("follow up", &session_key, &context).await;
    let queued = service.queue_manager.pop_queue_item(&session_key).unwrap();
    assert_eq!(queued.message, "follow up");
    assert!(requests.lock().is_empty());
    assert_eq!(wx.estimate(&provider)["attempts"], 0);
    assert_eq!(wx.estimate(&provider)["pending"], 0);
}
