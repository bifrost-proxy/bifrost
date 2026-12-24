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
    if provider.provider_type == ImProviderType::Feishu && !is_group_event && !is_doc_comment_event
    {
        if let Some(ref owner_id) = provider.owner_open_id {
            if event.source.user_id.as_deref().unwrap_or("") != owner_id {
                return;
            }
        }
    }
    let mut hydrated_doc_event: Option<ImEvent> = None;
    let doc_dispatch = if is_doc_comment_event {
        let mut cloned = event.clone();
        let Some(prepared) =
            prepare_feishu_doc_comment_dispatch(client, &provider, &mut cloned).await
        else {
            return;
        };
        hydrated_doc_event = Some(cloned);
        Some(prepared)
    } else {
        None
    };
    let event = hydrated_doc_event.as_ref().unwrap_or(event);
    let message = match event.message.as_ref() {
        Some(message)
            if !message.text.trim().is_empty()
                || !message.images.is_empty()
                || !message.files.is_empty() =>
        {
            message
        }
        _ => return,
    };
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
            match prepare_group_inbound_dispatch(
                client,
                &provider,
                event,
                group_context_store,
                agent_session_manager.is_session_active(
                    &crate::im_gateway::group_context::build_group_session_key(
                        &event.provider_id,
                        event.source.chat_id.as_deref().unwrap_or_default(),
                    ),
                ),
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
        let mut hydrated_mf_event = event.clone();
        hydrate_feishu_merge_forward_event(client, &provider, &mut hydrated_mf_event).await;
        let effective_msg = hydrated_mf_event.message.as_ref().unwrap_or(message);
        if let Err(error) = event_store.add(hydrated_mf_event.clone()) {
            error!(error = %error, "failed to store concurrent event");
        }
        PreparedInboundDispatch {
            message_text: agent_message_text_with_reference(
                effective_msg,
                &hydrated_mf_event.provider_id,
                hydrated_mf_event.source.user_id.as_deref(),
                hydrated_mf_event.source.message_id.as_deref(),
                message_log_store,
            ),
            session_key: matched_worker_anchor
                .as_ref()
                .map(|(anchor, _)| anchor.manager_session_key.clone())
                .unwrap_or_else(|| session_key_for_provider_event(&provider, &hydrated_mf_event)),
            group_turn_id: None,
            reset_group_context: false,
            direct_reply: None,
            thread_anchor_message_id: None,
            thread_fallback_message: None,
            referenced_images: Vec::new(),
            referenced_files: Vec::new(),
            attachment_notices: Vec::new(),
            priority_worker_task_id: matched_worker_anchor
                .as_ref()
                .map(|(_, task)| task.task_id.clone()),
        }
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
        let images = resolve_event_images(client, &provider, event, &message.images).await;
        let files = resolve_event_files(client, &provider, event, &message.files).await;
        let context = group_turn_id.clone().map(|group_turn_id| {
            crate::im_gateway::queue_manager::QueueItemContext {
                event_id: event.event_id.clone(),
                message_id: event.source.message_id.clone(),
                user_id: event.source.user_id.clone(),
                user_name: event.source.user_name.clone(),
                group_turn_id: Some(group_turn_id),
            }
        });
        let queued = queue_manager.push_queue_with_attachments_and_context(
            &session_key,
            message_text,
            images,
            files,
            context,
        );
        match queued {
            Ok(_) => {
                if !provider.is_manager_mode() {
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
