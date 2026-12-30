use super::*;

/// Handle an inbound event while an external runner is active.
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) async fn handle_concurrent_event_during_chat(
    event: &ImEvent,
    provider: &ImProviderConfig,
    active_session_key: &str,
    queue_manager: &Arc<SessionQueueManager>,
    client: &ImProviderClient,
    message_log_store: &Arc<ImMessageLogStore>,
    agent_session_manager: &Arc<ImAgentSessionManager>,
    progress_registry: &Arc<ImAgentProgressRegistry>,
    agent_config_store: &Arc<ImAgentConfigStore>,
    provider_store: &Arc<ImProviderStore>,
    event_store: &Arc<ImEventStore>,
    group_context_store: &Arc<ImGroupContextStore>,
    external_cli_config_store: &Arc<crate::im_gateway::external_cli::ExternalCliConfigStore>,
    active_session_default_mode: BusyMessageDefaultMode,
) {
    handle_concurrent_event_during_chat_with_manager(
        event,
        provider,
        active_session_key,
        queue_manager,
        client,
        message_log_store,
        agent_session_manager,
        progress_registry,
        agent_config_store,
        provider_store,
        event_store,
        group_context_store,
        external_cli_config_store,
        active_session_default_mode,
        None,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_concurrent_event_during_chat_with_manager(
    event: &ImEvent,
    provider: &ImProviderConfig,
    active_session_key: &str,
    queue_manager: &Arc<SessionQueueManager>,
    client: &ImProviderClient,
    message_log_store: &Arc<ImMessageLogStore>,
    agent_session_manager: &Arc<ImAgentSessionManager>,
    progress_registry: &Arc<ImAgentProgressRegistry>,
    agent_config_store: &Arc<ImAgentConfigStore>,
    provider_store: &Arc<ImProviderStore>,
    event_store: &Arc<ImEventStore>,
    group_context_store: &Arc<ImGroupContextStore>,
    external_cli_config_store: &Arc<crate::im_gateway::external_cli::ExternalCliConfigStore>,
    active_session_default_mode: BusyMessageDefaultMode,
    manager_context: Option<&EventLoopManagerContext>,
) {
    handle_concurrent_event_during_chat_inner(
        event,
        provider,
        active_session_key,
        queue_manager,
        client,
        message_log_store,
        agent_session_manager,
        progress_registry,
        agent_config_store,
        provider_store,
        event_store,
        group_context_store,
        external_cli_config_store,
        active_session_default_mode,
        manager_context,
    )
    .await;
    if !queue_manager.contains_event(&event.event_id) {
        if let Err(error) = event_store.complete_pending(event) {
            error!(
                provider_id = %event.provider_id,
                event_id = %event.event_id,
                error = %error,
                "failed to complete concurrently handled durable pending event"
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_concurrent_event_during_chat_inner(
    event: &ImEvent,
    provider: &ImProviderConfig,
    active_session_key: &str,
    queue_manager: &Arc<SessionQueueManager>,
    client: &ImProviderClient,
    message_log_store: &Arc<ImMessageLogStore>,
    agent_session_manager: &Arc<ImAgentSessionManager>,
    progress_registry: &Arc<ImAgentProgressRegistry>,
    agent_config_store: &Arc<ImAgentConfigStore>,
    provider_store: &Arc<ImProviderStore>,
    event_store: &Arc<ImEventStore>,
    group_context_store: &Arc<ImGroupContextStore>,
    external_cli_config_store: &Arc<crate::im_gateway::external_cli::ExternalCliConfigStore>,
    active_session_default_mode: BusyMessageDefaultMode,
    manager_context: Option<&EventLoopManagerContext>,
) {
    let provider = provider_store
        .get(&event.provider_id)
        .unwrap_or_else(|| provider.clone());
    if !provider.enabled {
        return;
    }
    let is_group_event = crate::im_gateway::group_context::is_feishu_group_event(event);
    let is_doc_comment_event = is_feishu_doc_comment_event(event);
    if provider.provider_type == ImProviderType::Feishu
        && !is_group_event
        && !is_doc_comment_event
        && provider.effective_non_owner_dm_policy()
            != crate::im_gateway::types::NonOwnerDmPolicy::Allow
    {
        if let Some(owner_id) = provider
            .owner_open_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            if event.source.user_id.as_deref().map(str::trim).unwrap_or("") != owner_id {
                return;
            }
        }
    }
    let mut hydrated_event: Option<ImEvent> = None;
    let doc_dispatch = if is_doc_comment_event {
        let mut cloned = event.clone();
        let Some(prepared) =
            prepare_feishu_doc_comment_dispatch(client, &provider, &mut cloned).await
        else {
            return;
        };
        hydrated_event = Some(cloned);
        Some(prepared)
    } else if provider.provider_type == ImProviderType::Feishu
        && event.message.as_ref().is_some_and(|m| {
            matches!(
                m.raw_type.as_deref(),
                Some("merge_forward" | "interactive" | "card")
            )
        })
    {
        let mut cloned = event.clone();
        expand_inbound(client, &provider, &mut cloned).await;
        hydrated_event = Some(cloned);
        None
    } else {
        None
    };
    let event = hydrated_event.as_ref().unwrap_or(event);
    if !event.message.as_ref().is_some_and(|message| {
        !message.text.trim().is_empty() || !message.images.is_empty() || !message.files.is_empty()
    }) {
        return;
    }
    let matched_worker_anchor = if provider.is_manager_mode() && !is_doc_comment_event {
        resolve_worker_anchor_for_event(manager_context, &provider.id, event)
    } else {
        None
    };
    let dispatch = if let Some(prepared) = doc_dispatch {
        if let Err(error) = event_store.add(event.clone()) {
            error!(error = %error, "failed to store concurrent Feishu doc comment event");
        }
        prepared
    } else if is_group_event && event_loop::is_non_owner_dm_auto_group_event(event) {
        event_loop::prepare_auto_group_inbound_dispatch(&provider, event, group_context_store)
    } else if is_group_event {
        if let Some((ref worker_anchor, ref worker_task)) = matched_worker_anchor {
            match prepare_group_worker_anchor_dispatch(
                client,
                &provider,
                event,
                group_context_store,
                agent_session_manager,
                worker_anchor,
                worker_task,
            )
            .await
            {
                GroupInboundDispatch::Dispatch(dispatch) => *dispatch,
                GroupInboundDispatch::Ambient => {
                    if let Err(error) = event_store.add(event.clone()) {
                        error!(error = %error, "failed to store concurrent ambient worker-thread group event");
                    }
                    return;
                }
                GroupInboundDispatch::AddressedElsewhere => return,
            }
        } else {
            let session_busy =
                group_dispatch_session_key_with_store(&provider, event, group_context_store)
                    .as_deref()
                    .is_some_and(|key| agent_session_manager.is_session_active(key));
            match prepare_group_inbound_dispatch(
                client,
                &provider,
                event,
                group_context_store,
                session_busy,
            )
            .await
            {
                Ok(GroupInboundDispatch::Dispatch(dispatch)) => *dispatch,
                Ok(GroupInboundDispatch::Ambient) => {
                    if let Err(error) = event_store.add(event.clone()) {
                        error!(error = %error, "failed to store concurrent ambient group event");
                    }
                    return;
                }
                Ok(GroupInboundDispatch::AddressedElsewhere) => return,
                Err(error) => {
                    if let Err(store_error) = event_store.add(event.clone()) {
                        error!(error = %store_error, "failed to store rejected concurrent group trigger");
                    }
                    send_agent_reply(
                        client,
                        &provider,
                        event,
                        &format!("无法准备本次群聊上下文：{error}"),
                        message_log_store,
                    )
                    .await;
                    return;
                }
            }
        }
    } else {
        if let Err(error) = event_store.add(event.clone()) {
            error!(error = %error, "failed to store concurrent event");
        }
        prepare_p2p_dispatch(
            client,
            &provider,
            event,
            message_log_store,
            manager_context,
            matched_worker_anchor.as_ref(),
        )
        .await
    };
    if is_group_event {
        if let Err(error) = event_store.add(event.clone()) {
            error!(error = %error, "failed to store accepted concurrent group event");
        }
    }
    let mut event_with_referenced_attachments = event.clone();
    prepend_referenced_attachments(&mut event_with_referenced_attachments, &dispatch);
    let event = &event_with_referenced_attachments;
    let direct_reply = dispatch.direct_reply.clone();
    let message_text = dispatch.message_text;
    let session_key = dispatch.session_key;
    let group_turn_id = dispatch.group_turn_id;
    // Ambient group messages return above. Accepted triggers retain the same
    // acknowledgement and inbound audit side effects as the normal path even
    // though their session mailbox already has a runner in flight.
    acknowledge_and_log_inbound_event(client, &provider, event, message_log_store).await;
    if !dispatch.attachment_notices.is_empty() {
        let notice = attachment_notice_message(&dispatch.attachment_notices);
        send_agent_reply(client, &provider, event, &notice, message_log_store).await;
    }
    if let Some(reply) = direct_reply {
        send_agent_reply(client, &provider, event, &reply, message_log_store).await;
        if let Some(turn_id) = group_turn_id.as_deref() {
            if let Err(error) = group_context_store.mark_turn_completed(turn_id, now_ms()) {
                warn!(turn_id = %turn_id, error = %error, "failed to complete unavailable quoted-message turn");
            }
        }
        return;
    }
    let agent_config = effective_agent_config_for_provider(&agent_config_store.load(), &provider);
    if session_key == active_session_key {
        if message_text.trim() == "/help" {
            let config = external_cli_config_store.load();
            let response = build_im_help_text_for_agent_config(
                &agent_config,
                &config,
                Some(provider.id.as_str()),
                provider.provider_type,
            );
            send_agent_reply(client, &provider, event, &response, message_log_store).await;
            return;
        }
        handle_busy_message(
            &message_text,
            &session_key,
            BusyMessageContext {
                queue_manager,
                client,
                provider: &provider,
                event,
                message_log_store,
                agent_session_manager,
                progress_registry,
                external_cli_config_store,
                agent_config: &agent_config,
                group_context_store,
                group_turn_id: group_turn_id.as_deref(),
                default_mode: active_session_default_mode,
                status_context: status_context_from_agent_config(&agent_config),
                default_work_dir: group_context_store
                    .work_dir_by_session(&session_key)
                    .ok()
                    .flatten()
                    .map(|path| path.display().to_string())
                    .or_else(|| Some(agent_config.resolve_work_dir().display().to_string())),
            },
        )
        .await;
    } else if agent_session_manager.is_session_active(&session_key) {
        let busy_default_mode = busy_default_mode_for_agent_config(
            &agent_config,
            &external_cli_config_store.load(),
            Some(provider.id.as_str()),
        );
        handle_busy_message(
            &message_text,
            &session_key,
            BusyMessageContext {
                queue_manager,
                client,
                provider: &provider,
                event,
                message_log_store,
                agent_session_manager,
                progress_registry,
                external_cli_config_store,
                agent_config: &agent_config,
                group_context_store,
                group_turn_id: group_turn_id.as_deref(),
                default_mode: busy_default_mode,
                status_context: status_context_from_agent_config(&agent_config),
                default_work_dir: group_context_store
                    .work_dir_by_session(&session_key)
                    .ok()
                    .flatten()
                    .map(|path| path.display().to_string())
                    .or_else(|| Some(agent_config.resolve_work_dir().display().to_string())),
            },
        )
        .await;
    } else {
        let Some(message) = event.message.as_ref() else {
            return;
        };
        let images = resolve_event_images(client, &provider, event, &message.images).await;
        let files = resolve_event_files(client, &provider, event, &message.files).await;
        let context = Some(
            crate::im_gateway::queue_manager::QueueItemContext::from_event(
                event,
                group_turn_id.clone(),
            ),
        );
        let queued = queue_manager.push_queue_with_attachments_and_context(
            &session_key,
            message_text,
            images,
            files,
            context,
        );
        match queued {
            Ok(_) => {
                if client.should_acknowledge_busy_message(&provider) {
                    send_agent_reply(
                        client,
                        &provider,
                        event,
                        "⏳ 消息已排队，将在当前任务完成后处理。",
                        message_log_store,
                    )
                    .await;
                }
            }
            Err(error) => {
                if let Some(turn_id) = group_turn_id.as_deref() {
                    if let Err(release_error) =
                        group_context_store.release_turn(turn_id, error, now_ms())
                    {
                        warn!(
                            turn_id = %turn_id,
                            error = %release_error,
                            "failed to release group turn rejected by queue budget"
                        );
                    }
                }
                send_agent_reply(
                    client,
                    &provider,
                    event,
                    &format!("排队失败: {error}"),
                    message_log_store,
                )
                .await;
            }
        }
    }
}
