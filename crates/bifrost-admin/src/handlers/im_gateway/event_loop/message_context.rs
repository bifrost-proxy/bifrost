use super::*;
use crate::im_gateway::group_context::ReferencedGroupAttachments;

pub(in crate::handlers::im_gateway) async fn expand_inbound(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &mut ImEvent,
) {
    let (Some(message), Some(id), Some(chat)) = (
        event.message.as_mut(),
        event.source.message_id.as_deref(),
        event.source.chat_id.as_deref().filter(|id| !id.is_empty()),
    ) else {
        return;
    };
    let kind = message.raw_type.as_deref();
    if kind != Some("merge_forward")
        && !(matches!(kind, Some("interactive" | "card"))
            && (matches!(message.text.as_str(), "[interactive]" | "[card]")
                || message.text.starts_with("[飞书卡片] card_id=")))
    {
        return;
    }
    let Some(feishu) = client.feishu() else {
        return;
    };
    match feishu.fetch_message(provider, id).await {
        Ok(fetched) if fetched.chat_id == chat && Some(fetched.msg_type.as_str()) == kind => {
            message.text = fetched.text;
            message.raw_content = Some(fetched.raw_content);
            message.images = fetched.images;
            message.files = fetched.files;
        }
        Ok(_) => message.text.push_str(" [会话或消息类型不匹配，已拒绝展开]"),
        Err(error) => {
            warn!(%id,%error,"failed to expand inbound Feishu message");
            message
                .text
                .push_str(" [无法展开，请检查消息读取权限或重新发送]");
        }
    }
}

pub(super) async fn hydrate_quote(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    resources: Option<ReferencedGroupAttachments>,
    message_text: &mut String,
) -> (Vec<ImImageAttachment>, Vec<ImFileAttachment>, Vec<String>) {
    let Some(resources) = resources else {
        return Default::default();
    };
    let (images, files, notices) =
        hydrate_referenced_group_attachments(client, provider, resources).await;
    if !images.is_empty() || !files.is_empty() {
        message_text.push_str("\n\n");
        message_text.push_str(&referenced_attachment_prompt_note(
            images.len(),
            files.len(),
        ));
    }
    if !notices.is_empty() {
        message_text.push_str("\n\n");
        message_text.push_str(&attachment_notice_message(&notices));
    }
    (images, files, notices)
}

pub(super) struct HydratedFeishuThreadContext {
    pub(super) entries: Vec<crate::im_gateway::group_context::FeishuThreadHistoryEntry>,
    pub(super) truncated: bool,
    pub(super) root_resources: Option<ReferencedGroupAttachments>,
}

fn local_thread_history_entries(
    store: &ImGroupContextStore,
    provider_id: &str,
    chat_id: &str,
    thread_id: &str,
    root_message_id: &str,
    current_message_id: Option<&str>,
) -> Vec<crate::im_gateway::group_context::FeishuThreadHistoryEntry> {
    use crate::im_gateway::group_context::FeishuThreadHistoryEntry;
    let mut entries = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if let Ok(Some(root)) = store.message_by_id(provider_id, chat_id, root_message_id) {
        if Some(root.message_id.as_str()) != current_message_id
            && seen.insert(root.message_id.clone())
        {
            entries.push(FeishuThreadHistoryEntry::from_group_record(&root));
        }
    }
    if let Ok(records) = store.thread_messages(
        provider_id,
        chat_id,
        thread_id,
        crate::im_gateway::feishu::DEFAULT_THREAD_FETCH_MAX_MESSAGES,
    ) {
        for record in records {
            if Some(record.message_id.as_str()) == current_message_id {
                continue;
            }
            if seen.insert(record.message_id.clone()) {
                entries.push(FeishuThreadHistoryEntry::from_group_record(&record));
            }
        }
    }
    entries
}

fn capture_root_resources(
    store: &ImGroupContextStore,
    provider_id: &str,
    chat_id: &str,
    root: &crate::im_gateway::feishu::FeishuFetchedMessage,
    received_at: u64,
) -> Result<Option<ReferencedGroupAttachments>, String> {
    if root.images.is_empty() && root.files.is_empty() {
        return Ok(None);
    }
    store.record_fetched_message(provider_id, chat_id, root, received_at)?;
    Ok(Some(ReferencedGroupAttachments {
        message_id: root.message_id.clone(),
        images: root.images.clone(),
        files: root.files.clone(),
    }))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn hydrate_feishu_thread_history(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    store: &ImGroupContextStore,
    chat_id: &str,
    thread_id: &str,
    root_message_id: &str,
    current_message_id: Option<&str>,
    received_at: u64,
    require_root_on_failure: bool,
) -> Result<HydratedFeishuThreadContext, String> {
    use crate::im_gateway::group_context::FeishuThreadHistoryEntry;

    let Some(feishu) = client.feishu() else {
        if require_root_on_failure {
            return Err("Feishu topic root messages require a Feishu provider".to_string());
        }
        return Ok(HydratedFeishuThreadContext {
            entries: local_thread_history_entries(
                store,
                &provider.id,
                chat_id,
                thread_id,
                root_message_id,
                current_message_id,
            ),
            truncated: false,
            root_resources: None,
        });
    };

    match feishu
        .fetch_thread_messages(
            provider,
            thread_id,
            crate::im_gateway::feishu::DEFAULT_THREAD_FETCH_MAX_MESSAGES,
        )
        .await
    {
        Ok(fetched) if !fetched.messages.is_empty() => {
            if fetched
                .messages
                .iter()
                .any(|msg| !msg.chat_id.is_empty() && msg.chat_id != chat_id)
            {
                return Err("话题消息不属于当前群聊，已拒绝读取以避免跨群泄露。".to_string());
            }
            let mut entries = Vec::with_capacity(fetched.messages.len());
            let mut has_root = false;
            let mut root_resources = None;
            for msg in &fetched.messages {
                if msg.message_id == root_message_id {
                    has_root = true;
                    root_resources =
                        capture_root_resources(store, &provider.id, chat_id, msg, received_at)?;
                }
                if Some(msg.message_id.as_str()) != current_message_id {
                    entries.push(FeishuThreadHistoryEntry::from_fetched(msg));
                }
            }
            if !has_root {
                match feishu.fetch_message(provider, root_message_id).await {
                    Ok(root) => {
                        if root.chat_id != chat_id {
                            return Err(
                                "话题根消息不属于当前群聊，已拒绝读取以避免跨群泄露。".to_string()
                            );
                        }
                        root_resources = capture_root_resources(
                            store,
                            &provider.id,
                            chat_id,
                            &root,
                            received_at,
                        )?;
                        if Some(root.message_id.as_str()) != current_message_id {
                            entries.insert(0, FeishuThreadHistoryEntry::from_fetched(&root));
                        }
                    }
                    Err(error) => {
                        warn!(
                            provider_id = %provider.id,
                            thread_id = %thread_id,
                            root_message_id = %root_message_id,
                            error = %error,
                            "failed to fetch missing Feishu thread root message"
                        );
                        if entries.is_empty() && require_root_on_failure {
                            return Err(error.to_string());
                        }
                    }
                }
            }
            Ok(HydratedFeishuThreadContext {
                entries,
                truncated: fetched.truncated,
                root_resources,
            })
        }
        other => {
            if let Err(error) = other {
                warn!(
                    provider_id = %provider.id,
                    thread_id = %thread_id,
                    error = %error,
                    "failed to list Feishu thread messages; falling back to root message and local ledger"
                );
            }
            let mut entries = Vec::new();
            let mut seen = std::collections::HashSet::new();
            let mut root_resources = None;
            let mut root_error = None;
            match feishu.fetch_message(provider, root_message_id).await {
                Ok(root) => {
                    if root.chat_id != chat_id {
                        return Err(
                            "话题根消息不属于当前群聊，已拒绝读取以避免跨群泄露。".to_string()
                        );
                    }
                    root_resources =
                        capture_root_resources(store, &provider.id, chat_id, &root, received_at)?;
                    if Some(root.message_id.as_str()) != current_message_id
                        && seen.insert(root.message_id.clone())
                    {
                        entries.push(FeishuThreadHistoryEntry::from_fetched(&root));
                    }
                }
                Err(error) => {
                    warn!(
                        provider_id = %provider.id,
                        thread_id = %thread_id,
                        root_message_id = %root_message_id,
                        error = %error,
                        "failed to fetch Feishu thread root message"
                    );
                    root_error = Some(error.to_string());
                }
            }
            for local in local_thread_history_entries(
                store,
                &provider.id,
                chat_id,
                thread_id,
                root_message_id,
                current_message_id,
            ) {
                if seen.insert(local.message_id.clone()) {
                    entries.push(local);
                }
            }
            if entries.is_empty() {
                if let Some(error) = root_error.filter(|_| require_root_on_failure) {
                    return Err(error);
                }
            }
            Ok(HydratedFeishuThreadContext {
                entries,
                truncated: false,
                root_resources,
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(in crate::handlers::im_gateway) async fn resolve_p2p_quoted_message_and_tasks(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    message_log_store: &Arc<ImMessageLogStore>,
    manager_context: Option<&EventLoopManagerContext>,
    matched_worker_anchor: Option<&(
        crate::im_gateway::ManagerWorkerAnchor,
        crate::im_gateway::ManagerTask,
    )>,
) -> (String, Option<String>, Option<ReferencedGroupAttachments>) {
    let Some(message) = event.message.as_ref() else {
        return (
            String::new(),
            matched_worker_anchor.map(|(_, task)| task.task_id.clone()),
            None,
        );
    };
    let current = agent_message_text(message);
    if current.trim_start().starts_with('/') {
        return (
            current,
            matched_worker_anchor.map(|(_, task)| task.task_id.clone()),
            None,
        );
    }

    let current_msg_id = event
        .source
        .message_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty());
    // A supplied inline quote without a platform parent is already complete.
    // Keep its native rendering for queued and direct events.
    if message.parent_id.is_none()
        && message.root_id.is_none()
        && message
            .reply_to
            .as_ref()
            .and_then(|r| r.text.as_deref())
            .is_some_and(|t| !t.trim().is_empty())
        && manager_context.is_none()
    {
        return (
            agent_message_text_with_reference(
                message,
                &event.provider_id,
                event.source.user_id.as_deref(),
                current_msg_id,
                message_log_store,
            ),
            matched_worker_anchor.map(|(_, task)| task.task_id.clone()),
            None,
        );
    }
    let quoted_msg_id = message
        .parent_id
        .as_deref()
        .or_else(|| {
            message
                .reply_to
                .as_ref()
                .and_then(|r| r.message_id.as_deref())
        })
        .or(message.root_id.as_deref())
        .map(str::trim)
        .filter(|v| !v.is_empty() && Some(*v) != current_msg_id);

    let Some(quoted_id) = quoted_msg_id else {
        // Non-Feishu providers (e.g. Weixin) may provide timestamp/text reply_to without message_id.
        let text = agent_message_text_with_reference(
            message,
            &event.provider_id,
            event.source.user_id.as_deref(),
            current_msg_id,
            message_log_store,
        );
        return (
            text,
            matched_worker_anchor.map(|(_, task)| task.task_id.clone()),
            None,
        );
    };

    // 1. Resolve quoted text from local message log store first, then Feishu OpenAPI fallback.
    let lookup_ref =
        message
            .reply_to
            .clone()
            .unwrap_or(crate::im_gateway::types::ImMessageReference {
                message_id: Some(quoted_id.to_string()),
                created_at_ms: None,
                text: None,
            });
    let mut quoted_text = message_log_store
        .resolve_reference_text(
            &event.provider_id,
            event.source.chat_id.as_deref(),
            current_msg_id,
            &lookup_ref,
        )
        .or_else(|| {
            message_log_store.resolve_reference_text(
                &event.provider_id,
                event.source.user_id.as_deref(),
                current_msg_id,
                &lookup_ref,
            )
        });
    let mut resources = None;
    // Outbound bot responses can be reconstructed locally. Inbound previews
    // can be stale, clipped, or missing all resource metadata.
    if let Some(feishu) = client.feishu().filter(|_| {
        quoted_text.is_none() || message_log_store.is_inbound(&event.provider_id, quoted_id)
    }) {
        match feishu.fetch_message(provider, quoted_id).await {
            Ok(fetched)
                if !fetched.chat_id.is_empty()
                    && event.source.chat_id.as_deref() == Some(&fetched.chat_id) =>
            {
                quoted_text = Some(crate::im_gateway::group_context::render_message_mentions(
                    &fetched.text,
                    &fetched.mentions,
                ));
                resources = Some(ReferencedGroupAttachments {
                    message_id: fetched.message_id,
                    images: fetched.images,
                    files: fetched.files,
                });
            }
            Ok(_) => quoted_text = Some("[引用消息会话不匹配，已拒绝读取]".into()),
            Err(error) => {
                warn!(%quoted_id,%error,"failed to read Feishu direct quote");
                quoted_text
                    .get_or_insert_with(|| "[无法读取引用消息，请检查消息权限或重新发送]".into());
            }
        }
    }

    // 2. Collect related Worker tasks from direct anchor hit + `wt_*` task IDs inside the quoted text.
    let mut related_tasks: Vec<crate::im_gateway::ManagerTask> = Vec::new();
    if let Some((_, task)) = matched_worker_anchor {
        related_tasks.push(task.clone());
    }
    if let (Some(mctx), Some(qtext)) = (manager_context, quoted_text.as_deref()) {
        for task_id in extract_worker_task_ids_from_text(qtext) {
            if related_tasks.iter().any(|t| t.task_id == task_id) {
                continue;
            }
            if let Ok(Some(task)) = mctx.manager_store.get_task(&task_id) {
                if task.provider_id == provider.id {
                    related_tasks.push(task);
                }
            }
        }
    }

    let priority_task_id = matched_worker_anchor
        .map(|(_, task)| task.task_id.clone())
        .or_else(|| {
            if related_tasks.len() == 1 {
                Some(related_tasks[0].task_id.clone())
            } else {
                None
            }
        });

    let mut header_lines = vec![format!("- Message ID: {quoted_id}")];
    if !related_tasks.is_empty() {
        header_lines.push("- Related Worker Tasks:".to_string());
        for task in &related_tasks {
            let mut details = vec![format!("runner={}", task.runner_id)];
            if let Some(model) = task.model.as_deref() {
                details.push(format!("model={model}"));
            }
            if let Some(effort) = task.reasoning_effort.as_deref() {
                details.push(format!("effort={effort}"));
            }
            details.push(format!("cwd={}", task.work_dir));
            header_lines.push(format!(
                "  - {} [{}] \"{}\" ({})",
                task.task_id,
                task.status.as_str(),
                task.name,
                details.join(", ")
            ));
        }
    }
    if let Some(qtext) = quoted_text
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        let truncated = bifrost_core::text::truncate_chars_with_ellipsis(qtext, 16000);
        header_lines.push(format!("- Content:\n{truncated}"));
    }

    let formatted = format!(
        "【引用消息（仅作为上下文）】\n{}\n\n【当前消息】\n{}",
        header_lines.join("\n"),
        current.trim()
    );
    (formatted, priority_task_id, resources)
}

pub(in crate::handlers::im_gateway) async fn prepare_p2p_dispatch(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    message_log_store: &Arc<ImMessageLogStore>,
    manager_context: Option<&EventLoopManagerContext>,
    matched_worker_anchor: Option<&(
        crate::im_gateway::ManagerWorkerAnchor,
        crate::im_gateway::ManagerTask,
    )>,
) -> PreparedInboundDispatch {
    let (mut message_text, priority_worker_task_id, resources) =
        resolve_p2p_quoted_message_and_tasks(
            client,
            provider,
            event,
            message_log_store,
            manager_context,
            matched_worker_anchor,
        )
        .await;
    let (referenced_images, referenced_files, attachment_notices) =
        hydrate_quote(client, provider, resources, &mut message_text).await;
    PreparedInboundDispatch {
        message_text,
        session_key: if should_route_to_primary_manager_session(provider, event) {
            manager_primary_session_key(provider, event.source.user_id.as_deref())
        } else {
            matched_worker_anchor
                .map(|(anchor, _)| anchor.manager_session_key.clone())
                .unwrap_or_else(|| session_key_for_provider_event(provider, event))
        },
        group_turn_id: None,
        reset_group_context: false,
        direct_reply: None,
        thread_anchor_message_id: None,
        thread_fallback_message: None,
        referenced_images,
        referenced_files,
        attachment_notices,
        priority_worker_task_id,
    }
}
