use super::*;

impl ImProviderClient {
    // Queue and guide state remains queryable even without a progress card.
    // A fallback bubble would spend a send reserved for actual replies.
    pub(super) fn should_acknowledge_busy_message(&self, config: &ImProviderConfig) -> bool {
        !config.is_manager_mode() && !self.channel_capabilities(config).compact()
    }
}

/// Handle an incoming message when the target session is already busy.
pub(super) struct BusyMessageContext<'a> {
    pub(super) queue_manager: &'a Arc<SessionQueueManager>,
    pub(super) client: &'a ImProviderClient,
    pub(super) provider: &'a ImProviderConfig,
    pub(super) event: &'a ImEvent,
    pub(super) message_log_store: &'a Arc<ImMessageLogStore>,
    pub(super) agent_session_manager: &'a Arc<ImAgentSessionManager>,
    pub(super) progress_registry: &'a Arc<ImAgentProgressRegistry>,
    pub(super) external_cli_config_store:
        &'a Arc<crate::im_gateway::external_cli::ExternalCliConfigStore>,
    pub(super) agent_config: &'a crate::im_gateway::agent::ImAgentConfig,
    pub(super) group_context_store: &'a Arc<ImGroupContextStore>,
    pub(super) group_turn_id: Option<&'a str>,
    pub(super) default_mode: BusyMessageDefaultMode,
    pub(super) status_context: bifrost_agent::StatusRuntimeContext,
    pub(super) default_work_dir: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BusyMessageDefaultMode {
    Guide,
    ExternalGuide,
    #[allow(dead_code)] // Explicit queue paths and tests retain this mode.
    Queue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum BusyMessageDefaultResult {
    Guide {
        pending_count: usize,
    },
    Queue {
        items: Vec<crate::im_gateway::queue_manager::QueueItem>,
    },
}

pub(super) fn busy_default_mode_for_agent_config(
    agent_config: &crate::im_gateway::agent::ImAgentConfig,
    external_cli_config: &crate::im_gateway::external_cli::ExternalCliGatewayConfig,
    provider_id: Option<&str>,
) -> BusyMessageDefaultMode {
    let runner_id = agent_config
        .runner
        .as_ref()
        .and_then(|runner| runner.custom_runner_id());
    let effective = crate::im_gateway::external_cli::effective_config_for_provider_and_runner(
        external_cli_config,
        provider_id,
        runner_id,
    );
    busy_default_mode_for_external_adapter(&effective.settings.adapter)
}

pub(super) fn busy_default_mode_for_external_adapter(_adapter: &str) -> BusyMessageDefaultMode {
    BusyMessageDefaultMode::ExternalGuide
}

fn reply_route_isolation_key_from_queue_context(
    ctx: &crate::im_gateway::queue_manager::QueueItemContext,
) -> Option<String> {
    if let Some(doc) = ctx.doc_comment.as_ref() {
        return Some(format!(
            "doc:{}:{}:{}",
            doc.file_type, doc.file_token, doc.comment_id
        ));
    }
    let chat_type = ctx
        .chat_type
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    let chat_id = ctx
        .chat_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let thread_id = ctx
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if chat_type == "group" {
        let cid = chat_id.unwrap_or("unknown");
        return Some(if let Some(tid) = thread_id {
            format!("group:{cid}:thread:{tid}")
        } else {
            format!("group:{cid}")
        });
    }
    let peer = chat_id
        .or_else(|| {
            ctx.user_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
        .unwrap_or("unknown");
    Some(if let Some(tid) = thread_id {
        format!("{chat_type}:{peer}:thread:{tid}")
    } else {
        format!("{chat_type}:{peer}")
    })
}

#[cfg(test)]
pub(super) fn should_isolate_cross_thread_busy_message(
    queue_manager: &SessionQueueManager,
    session_key: &str,
    event: &ImEvent,
) -> bool {
    let incoming_thread_id = event
        .message
        .as_ref()
        .and_then(|message| message.thread_id.as_deref());
    queue_manager.is_cross_thread_message(session_key, incoming_thread_id)
        || queue_manager
            .is_cross_route_message(session_key, &reply_route_isolation_key_for_event(event))
}

pub(super) fn should_isolate_cross_route_busy_message(
    queue_manager: &SessionQueueManager,
    provider: &ImProviderConfig,
    session_key: &str,
    event: &ImEvent,
) -> bool {
    let incoming_thread_id = event
        .message
        .as_ref()
        .and_then(|message| message.thread_id.as_deref());
    queue_manager.is_cross_thread_message(session_key, incoming_thread_id)
        || queue_manager
            .is_cross_route_message(session_key, &reply_route_isolation_key(provider, event))
}

#[cfg(test)]
pub(super) fn apply_busy_message_default(
    queue_manager: &SessionQueueManager,
    session_key: &str,
    message: &str,
    mode: BusyMessageDefaultMode,
) -> Result<BusyMessageDefaultResult, &'static str> {
    apply_busy_message_default_with_context(queue_manager, session_key, message, mode, None)
}

pub(super) fn apply_busy_message_default_with_context(
    queue_manager: &SessionQueueManager,
    session_key: &str,
    message: &str,
    mode: BusyMessageDefaultMode,
    context: Option<crate::im_gateway::queue_manager::QueueItemContext>,
) -> Result<BusyMessageDefaultResult, &'static str> {
    let message = message.trim();
    if message.is_empty() {
        return Err("消息内容不能为空");
    }

    let incoming_thread_id = context.as_ref().and_then(|ctx| ctx.thread_id.as_deref());
    let incoming_route_key = context
        .as_ref()
        .and_then(reply_route_isolation_key_from_queue_context);
    if queue_manager.is_cross_thread_message(session_key, incoming_thread_id)
        || incoming_route_key
            .as_deref()
            .is_some_and(|key| queue_manager.is_cross_route_message(session_key, key))
    {
        return queue_manager
            .push_queue_with_images_and_context(
                session_key,
                message.to_string(),
                Vec::new(),
                context,
            )
            .map(|items| BusyMessageDefaultResult::Queue { items });
    }

    match mode {
        // A persisted group turn cannot be considered complete merely because
        // its guide entered this process's in-memory channel. Keep its reply
        // context and turn ID on the deferred queue so the eventual run owns
        // the terminal status transition.
        BusyMessageDefaultMode::Guide
            if context
                .as_ref()
                .and_then(|context| context.group_turn_id.as_deref())
                .is_some() =>
        {
            queue_manager
                .push_queue_with_images_and_context(
                    session_key,
                    message.to_string(),
                    Vec::new(),
                    context,
                )
                .map(|items| BusyMessageDefaultResult::Queue { items })
        }
        BusyMessageDefaultMode::Guide => {
            let pending_count = queue_manager.inject_guide(session_key, message.to_string());
            Ok(BusyMessageDefaultResult::Guide { pending_count })
        }
        BusyMessageDefaultMode::ExternalGuide | BusyMessageDefaultMode::Queue => queue_manager
            .push_queue_with_images_and_context(
                session_key,
                message.to_string(),
                Vec::new(),
                context,
            )
            .map(|items| BusyMessageDefaultResult::Queue { items }),
    }
}

#[cfg(test)]
pub(super) fn enqueue_busy_default_message(
    queue_manager: &SessionQueueManager,
    session_key: &str,
    message: &str,
    images: Vec<bifrost_agent::ChatImageInput>,
) -> Result<Vec<crate::im_gateway::queue_manager::QueueItem>, &'static str> {
    let message = message.trim();
    if message.is_empty() {
        return Err("消息内容不能为空");
    }
    queue_manager.push_queue_with_images(session_key, message.to_string(), images)
}

pub(super) fn queue_item_context(
    ctx: &BusyMessageContext<'_>,
) -> crate::im_gateway::queue_manager::QueueItemContext {
    crate::im_gateway::queue_manager::QueueItemContext::from_event(
        ctx.event,
        ctx.group_turn_id.map(ToString::to_string),
    )
}

pub(super) fn release_busy_group_turn(ctx: &BusyMessageContext<'_>, reason: &str) {
    let Some(turn_id) = ctx.group_turn_id else {
        return;
    };
    if let Err(error) = ctx
        .group_context_store
        .release_turn(turn_id, reason, now_ms())
    {
        warn!(turn_id = %turn_id, error = %error, "failed to release rejected busy group turn");
    }
}

pub(super) async fn handle_busy_guide_command(
    guide_text: &str,
    session_key: &str,
    ctx: &BusyMessageContext<'_>,
) {
    handle_busy_guide_command_with_attachments(
        guide_text,
        session_key,
        ctx,
        Vec::new(),
        Vec::new(),
    )
    .await;
}

async fn handle_busy_guide_command_with_attachments(
    guide_text: &str,
    session_key: &str,
    ctx: &BusyMessageContext<'_>,
    images: Vec<bifrost_agent::ChatImageInput>,
    files: Vec<crate::im_gateway::external_cli::ExternalCliFileInput>,
) {
    let guide_text = guide_text.trim();
    if guide_text.is_empty() && images.is_empty() && files.is_empty() {
        release_busy_group_turn(ctx, "guide message is empty");
        send_agent_reply(
            ctx.client,
            ctx.provider,
            ctx.event,
            "用法: /g <引导内容>",
            ctx.message_log_store,
        )
        .await;
        return;
    }
    if should_isolate_cross_route_busy_message(
        ctx.queue_manager,
        ctx.provider,
        session_key,
        ctx.event,
    ) {
        info!(session_key = %session_key, "busy guide arrived from a different channel/thread; queueing separately");
        return queue_busy_guide_with_attachments(
            guide_text,
            session_key,
            ctx,
            images,
            files,
            None,
            false,
        )
        .await;
    }

    let mut queued_for_concurrency = false;
    if ctx.default_mode == BusyMessageDefaultMode::ExternalGuide {
        // When the session is still waiting in the global concurrency queue and
        // has not spawned an active external runner yet, skip live-guide
        // attachment materialization and queue the follow-up cleanly in FIFO.
        if !crate::worker_runtime::im_gateway::is_im_gateway_worker_process()
            && crate::im_gateway::external_cli::is_worker_session_queued_only(session_key)
        {
            queued_for_concurrency = true;
            info!(
                session_key = %session_key,
                guide_msg_len = guide_text.len(),
                "session is queued for a concurrency slot; queueing follow-up message in order"
            );
        } else {
            let guide_id = format!("guide-{}", uuid::Uuid::new_v4());
            let guide_payload = if images.is_empty() && files.is_empty() {
                guide_text.to_string()
            } else {
                match crate::im_gateway::external_cli::prepare_live_guide_prompt(
                    session_key,
                    &guide_id,
                    guide_text,
                    &images,
                    &files,
                )
                .await
                {
                    Ok(prompt) => prompt,
                    Err(error) => {
                        warn!(
                            session_key = %session_key,
                            error = %error,
                            "failed to prepare live guide attachments; falling back to queue"
                        );
                        return queue_busy_guide_with_attachments(
                            guide_text,
                            session_key,
                            ctx,
                            images,
                            files,
                            Some(format!("实时引导附件准备失败：{error}")),
                            false,
                        )
                        .await;
                    }
                }
            };
            match crate::im_gateway::external_cli::request_managed_session_guide(
                session_key,
                guide_id,
                guide_payload,
            )
            .await
            {
                Ok(result) if result.accepted => {
                    if let Some(turn_id) = ctx.group_turn_id {
                        ctx.queue_manager
                            .track_live_guide_turn(session_key, turn_id.to_string());
                    }
                    info!(
                        session_key = %session_key,
                        thread_id = ?result.thread_id,
                        turn_id = ?result.turn_id,
                        guide_msg_len = guide_text.len(),
                        "guide message delivered to active external runner session"
                    );
                    let reply = "🔀 已发送到当前 Runner session，将按 Runner 的实时引导语义生效";
                    let updated = ctx
                        .progress_registry
                        .update_queue_state(
                            session_key,
                            ctx.queue_manager.queue_status(session_key),
                            false,
                            Some(format!("已收到引导：{}", truncate_str(guide_text, 48))),
                        )
                        .await;
                    if !updated && ctx.client.should_acknowledge_busy_message(ctx.provider) {
                        send_agent_reply(
                            ctx.client,
                            ctx.provider,
                            ctx.event,
                            reply,
                            ctx.message_log_store,
                        )
                        .await;
                    }
                    return;
                }
                Ok(result)
                    if result.reason.as_deref()
                        == Some(
                            crate::im_gateway::external_cli::EXTERNAL_CLI_GUIDE_SESSION_QUEUED_REASON,
                        ) =>
                {
                    queued_for_concurrency = true;
                    info!(
                        session_key = %session_key,
                        guide_msg_len = guide_text.len(),
                        "session is queued for a concurrency slot; queueing follow-up message in order"
                    );
                }
                Ok(result) => {
                    warn!(
                        session_key = %session_key,
                        reason = ?result.reason,
                        "active external runner rejected guide; falling back to queue"
                    );
                }
                Err(error) => {
                    warn!(
                        session_key = %session_key,
                        error = %error,
                        "active external runner guide request failed"
                    );
                    release_busy_group_turn(ctx, "external runner guide control failed");
                    send_agent_reply(
                        ctx.client,
                        ctx.provider,
                        ctx.event,
                        &format!("❌ 发送实时引导失败：{error}"),
                        ctx.message_log_store,
                    )
                    .await;
                    return;
                }
            }
        }
    }
    if !images.is_empty() || !files.is_empty() {
        return queue_busy_guide_with_attachments(
            guide_text,
            session_key,
            ctx,
            images,
            files,
            None,
            queued_for_concurrency,
        )
        .await;
    }
    match apply_busy_message_default_with_context(
        ctx.queue_manager,
        session_key,
        guide_text,
        ctx.default_mode,
        Some(queue_item_context(ctx)),
    ) {
        Ok(BusyMessageDefaultResult::Guide {
            pending_count: pending_guide_count,
        }) => {
            let reply = if pending_guide_count > 1 {
                format!(
                    "🔀 已追加引导消息（当前 {} 条尚未进入 loop，将合并后生效）",
                    pending_guide_count
                )
            } else {
                "🔀 已注入引导消息，将在当前工具调用完成后生效".to_string()
            };
            info!(
                session_key = %session_key,
                guide_msg_len = guide_text.len(),
                pending_guide_count = pending_guide_count,
                "guide message injected via IM /g command"
            );
            let updated = ctx
                .progress_registry
                .update_queue_state(
                    session_key,
                    ctx.queue_manager.queue_status(session_key),
                    true,
                    Some(format!("已收到引导：{}", truncate_str(guide_text, 48))),
                )
                .await;
            if !updated && ctx.client.should_acknowledge_busy_message(ctx.provider) {
                send_agent_reply(
                    ctx.client,
                    ctx.provider,
                    ctx.event,
                    &reply,
                    ctx.message_log_store,
                )
                .await;
            }
        }
        Ok(BusyMessageDefaultResult::Queue { items }) => {
            info!(
                session_key = %session_key,
                guide_msg_len = guide_text.len(),
                queue_len = items.len(),
                queued_for_concurrency,
                "follow-up message queued for busy/queued external runner session"
            );
            let guide_pending = !ctx.queue_manager.guide_status(session_key).is_empty();
            let (status_line, reply) = if queued_for_concurrency {
                (
                    format!("当前任务排队中，后续消息已排队：{}", truncate_str(guide_text, 48)),
                    format!(
                        "⏳ 当前任务正在排队等待空闲槽位，你的后续消息已按顺序加入排队（排队 {} 条）",
                        items.len()
                    ),
                )
            } else {
                (
                    format!(
                        "Runner 不支持运行中引导，已排队：{}",
                        truncate_str(guide_text, 48)
                    ),
                    format!(
                        "⚠️ 当前 Runner 不支持运行中引导，已作为排队消息处理（排队 {} 条）",
                        items.len()
                    ),
                )
            };
            let updated = ctx
                .progress_registry
                .update_queue_state(session_key, items.clone(), guide_pending, Some(status_line))
                .await;
            if !updated && ctx.client.should_acknowledge_busy_message(ctx.provider) {
                send_agent_reply(
                    ctx.client,
                    ctx.provider,
                    ctx.event,
                    &reply,
                    ctx.message_log_store,
                )
                .await;
            }
        }
        Err(err) => {
            release_busy_group_turn(ctx, err);
            send_agent_reply(
                ctx.client,
                ctx.provider,
                ctx.event,
                &format!("❌ {err}"),
                ctx.message_log_store,
            )
            .await;
        }
    }
}

async fn queue_busy_guide_with_attachments(
    guide_text: &str,
    session_key: &str,
    ctx: &BusyMessageContext<'_>,
    images: Vec<bifrost_agent::ChatImageInput>,
    files: Vec<crate::im_gateway::external_cli::ExternalCliFileInput>,
    preparation_error: Option<String>,
    queued_for_concurrency: bool,
) {
    match ctx.queue_manager.push_queue_with_attachments_and_context(
        session_key,
        guide_text.to_string(),
        images,
        files,
        Some(queue_item_context(ctx)),
    ) {
        Ok(items) => {
            let guide_pending = !ctx.queue_manager.guide_status(session_key).is_empty();
            let has_preparation_error = preparation_error.is_some();
            let (status, reply) = match preparation_error {
                Some(error) => (
                    format!(
                        "{error}，已保留附件并排队：{}",
                        truncate_str(guide_text, 48)
                    ),
                    format!("⚠️ {error}，已保留附件并排队（排队 {} 条）", items.len()),
                ),
                None if queued_for_concurrency => (
                    format!(
                        "当前任务排队中，已保留附件并排队：{}",
                        truncate_str(guide_text, 48)
                    ),
                    format!(
                        "⏳ 当前任务正在排队等待空闲槽位，已保留附件并按顺序加入排队（排队 {} 条）",
                        items.len()
                    ),
                ),
                None => (
                    format!(
                        "Runner 未接受附件引导，已保留附件并排队：{}",
                        truncate_str(guide_text, 48)
                    ),
                    format!(
                        "⚠️ Runner 未接受运行中附件引导，已保留附件并排队（排队 {} 条）",
                        items.len()
                    ),
                ),
            };
            let updated = ctx
                .progress_registry
                .update_queue_state(session_key, items.clone(), guide_pending, Some(status))
                .await;
            if !updated
                && (ctx.client.should_acknowledge_busy_message(ctx.provider)
                    || has_preparation_error)
            {
                send_agent_reply(
                    ctx.client,
                    ctx.provider,
                    ctx.event,
                    &reply,
                    ctx.message_log_store,
                )
                .await;
            }
        }
        Err(error) => {
            release_busy_group_turn(ctx, error);
            send_agent_reply(
                ctx.client,
                ctx.provider,
                ctx.event,
                &format!("排队失败: {error}"),
                ctx.message_log_store,
            )
            .await;
        }
    }
}

pub(super) async fn handle_busy_default_message(
    message: &str,
    session_key: &str,
    ctx: &BusyMessageContext<'_>,
) {
    let message = message.trim();
    if message.is_empty() {
        release_busy_group_turn(ctx, "queued message is empty");
        send_agent_reply(
            ctx.client,
            ctx.provider,
            ctx.event,
            "排队失败: 消息内容不能为空",
            ctx.message_log_store,
        )
        .await;
        return;
    }
    let effective_mode = if should_isolate_cross_route_busy_message(
        ctx.queue_manager,
        ctx.provider,
        session_key,
        ctx.event,
    ) {
        info!(session_key = %session_key, "busy default message arrived from a different channel/thread; queueing separately");
        BusyMessageDefaultMode::Queue
    } else {
        ctx.default_mode
    };
    if effective_mode == BusyMessageDefaultMode::ExternalGuide
        && ctx.event.message.as_ref().is_none_or(|event_message| {
            event_message.images.is_empty() && event_message.files.is_empty()
        })
    {
        handle_busy_guide_command(message, session_key, ctx).await;
        return;
    }
    if matches!(
        effective_mode,
        BusyMessageDefaultMode::ExternalGuide | BusyMessageDefaultMode::Queue
    ) {
        let images = match ctx.event.message.as_ref() {
            Some(event_message) if !event_message.images.is_empty() => {
                resolve_event_images(ctx.client, ctx.provider, ctx.event, &event_message.images)
                    .await
            }
            _ => Vec::new(),
        };
        let files = match ctx.event.message.as_ref() {
            Some(event_message) if !event_message.files.is_empty() => {
                resolve_event_files(ctx.client, ctx.provider, ctx.event, &event_message.files).await
            }
            _ => Vec::new(),
        };
        if effective_mode == BusyMessageDefaultMode::ExternalGuide {
            let source_has_attachments = ctx.event.message.as_ref().is_some_and(|event_message| {
                !event_message.images.is_empty() || !event_message.files.is_empty()
            });
            if source_has_attachments && images.is_empty() && files.is_empty() {
                release_busy_group_turn(ctx, "IM attachments could not be downloaded");
                send_agent_reply(
                    ctx.client,
                    ctx.provider,
                    ctx.event,
                    "❌ 图片或附件下载失败，未发送运行中引导，请重新发送。",
                    ctx.message_log_store,
                )
                .await;
                return;
            }
            handle_busy_guide_command_with_attachments(message, session_key, ctx, images, files)
                .await;
            return;
        }
        match ctx.queue_manager.push_queue_with_attachments_and_context(
            session_key,
            message.to_string(),
            images,
            files,
            Some(queue_item_context(ctx)),
        ) {
            Ok(items) => {
                let guide_pending = !ctx.queue_manager.guide_status(session_key).is_empty();
                let status_message = format!("消息已排队：{}", truncate_str(message, 48));
                let updated = ctx
                    .progress_registry
                    .update_queue_state(
                        session_key,
                        items.clone(),
                        guide_pending,
                        Some(status_message),
                    )
                    .await;
                if !updated && ctx.client.should_acknowledge_busy_message(ctx.provider) {
                    let reply = format!(
                        "✅ 消息已收到，将在当前任务完成后处理（排队 {} 条）",
                        items.len()
                    );
                    send_agent_reply(
                        ctx.client,
                        ctx.provider,
                        ctx.event,
                        &reply,
                        ctx.message_log_store,
                    )
                    .await;
                }
            }
            Err(err) => {
                release_busy_group_turn(ctx, err);
                send_agent_reply(
                    ctx.client,
                    ctx.provider,
                    ctx.event,
                    &format!("排队失败: {err}"),
                    ctx.message_log_store,
                )
                .await;
            }
        }
        return;
    }

    match apply_busy_message_default_with_context(
        ctx.queue_manager,
        session_key,
        message,
        ctx.default_mode,
        Some(queue_item_context(ctx)),
    ) {
        Ok(BusyMessageDefaultResult::Guide { pending_count }) => {
            let reply = if pending_count > 1 {
                format!(
                    "🔀 已追加引导消息（当前 {} 条尚未进入 loop，将合并后生效）",
                    pending_count
                )
            } else {
                "🔀 已注入引导消息，将在当前工具调用完成后生效".to_string()
            };
            let updated = ctx
                .progress_registry
                .update_queue_state(
                    session_key,
                    ctx.queue_manager.queue_status(session_key),
                    true,
                    Some(format!("已收到引导：{}", truncate_str(message, 48))),
                )
                .await;
            if !updated && ctx.client.should_acknowledge_busy_message(ctx.provider) {
                send_agent_reply(
                    ctx.client,
                    ctx.provider,
                    ctx.event,
                    &reply,
                    ctx.message_log_store,
                )
                .await;
            }
        }
        Ok(BusyMessageDefaultResult::Queue { items }) => {
            let guide_pending = !ctx.queue_manager.guide_status(session_key).is_empty();
            let updated = ctx
                .progress_registry
                .update_queue_state(
                    session_key,
                    items.clone(),
                    guide_pending,
                    Some(format!("消息已排队：{}", truncate_str(message, 48))),
                )
                .await;
            if !updated && ctx.client.should_acknowledge_busy_message(ctx.provider) {
                let reply = format!(
                    "✅ 消息已收到，将在当前任务完成后处理（排队 {} 条）",
                    items.len()
                );
                send_agent_reply(
                    ctx.client,
                    ctx.provider,
                    ctx.event,
                    &reply,
                    ctx.message_log_store,
                )
                .await;
            }
        }
        Err(err) => {
            release_busy_group_turn(ctx, err);
            send_agent_reply(
                ctx.client,
                ctx.provider,
                ctx.event,
                &format!("排队失败: {err}"),
                ctx.message_log_store,
            )
            .await;
        }
    }
}

/// Format queue status as a user-friendly string.
pub(super) fn format_queue_status(
    header: &str,
    items: &[crate::im_gateway::queue_manager::QueueItem],
) -> String {
    let mut text = header.to_string();
    if items.is_empty() {
        text.push_str("\n\n📋 排队已清空");
    } else {
        text.push_str(&format!("\n\n📋 当前排队（{}条）：", items.len()));
        for item in items {
            let preview = truncate_str(&item.message, 60);
            text.push_str(&format!(
                "\n{}. [#{}] {}",
                items.iter().position(|i| i.seq == item.seq).unwrap_or(0) + 1,
                item.seq,
                preview
            ));
        }
    }
    text
}

pub(super) fn format_pending_guide_status(guides: &[String]) -> String {
    if guides.is_empty() {
        return "- 引导消息: 无".to_string();
    }

    let mut text = format!("- 引导消息: {} 条尚未进入 loop", guides.len());
    for (idx, guide) in guides.iter().enumerate() {
        text.push_str(&format!("\n  {}. {}", idx + 1, truncate_str(guide, 80)));
    }
    text
}

pub(super) fn merge_pending_guide_messages(
    active_guides: &[String],
    queue_guides: Vec<String>,
) -> Vec<String> {
    let mut merged = active_guides.to_vec();
    for guide in queue_guides {
        if !merged.iter().any(|existing| existing == &guide) {
            merged.push(guide);
        }
    }
    merged
}
