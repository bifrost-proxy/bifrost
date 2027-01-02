use super::*;

// ---------------------------------------------------------------------------

/// Time-windowed event deduplication filter.
///
/// During reconnection, the Feishu server may re-deliver events that were
/// already processed. This filter uses a bounded queue of recently-seen
/// event_ids with a TTL to efficiently discard duplicates.
pub(super) struct EventDedup {
    /// Ordered queue of (event_id, first_seen_at) for TTL expiry.
    window: VecDeque<(String, Instant)>,
    /// Maximum number of event_ids to retain.
    max_entries: usize,
    /// Events older than this duration are evicted.
    ttl: std::time::Duration,
}

#[derive(Clone)]
pub(super) struct EventLoopManagerContext {
    pub(super) data_dir: PathBuf,
    pub(super) proxy_port: Option<u16>,
    pub(super) manager_store: Arc<crate::im_gateway::ImManagerStore>,
    pub(super) service: Option<SharedImGatewayService>,
}

#[derive(Clone)]
pub(super) struct EventLoopOptions {
    pub(super) send_online_notification: bool,
    pub(super) manager_context: Option<EventLoopManagerContext>,
    pub(super) owner_approval: Option<Arc<crate::im_gateway::OwnerApprovalCoordinator>>,
    pub(super) thread_triage_evaluator:
        Option<Arc<dyn super::thread_auto_follow::ThreadTriageEvaluator>>,
}

impl Default for EventLoopOptions {
    fn default() -> Self {
        Self {
            send_online_notification: true,
            manager_context: None,
            owner_approval: None,
            thread_triage_evaluator: None,
        }
    }
}

pub(super) fn is_feishu_doc_comment_event(event: &ImEvent) -> bool {
    event.event_type == crate::im_gateway::feishu::DOC_COMMENT_NOTICE_EVENT_TYPE
        || event.source.chat_type.as_deref() == Some("doc_comment")
        || event
            .message
            .as_ref()
            .and_then(|msg| msg.doc_comment.as_ref())
            .is_some()
}

/// Hydrate a `drive.notice.comment_add_v1` event by fetching the comment and reply thread from
/// Feishu Drive Comment API, enforcing bot-loop protection and `@bot` / thread-participation
/// trigger semantics, and building a structured prompt for the Manager/Agent.
pub(super) async fn prepare_feishu_doc_comment_dispatch(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &mut ImEvent,
) -> Option<PreparedInboundDispatch> {
    let doc_ctx = event.message.as_ref()?.doc_comment.clone()?;
    if event
        .source
        .sender_type
        .as_deref()
        .is_some_and(|st| st.eq_ignore_ascii_case("bot"))
    {
        debug!(
            provider_id = %provider.id,
            event_id = %event.event_id,
            comment_id = %doc_ctx.comment_id,
            "ignoring doc comment notice authored by a bot"
        );
        return None;
    }

    let feishu = client.feishu()?;
    let bot_open_id = feishu
        .fetch_bot_identity(provider)
        .await
        .ok()
        .map(|id| id.open_id)
        .filter(|v| !v.trim().is_empty());
    if let (Some(sender), Some(bot_id)) = (event.source.user_id.as_deref(), bot_open_id.as_deref())
    {
        if sender == bot_id {
            debug!(
                provider_id = %provider.id,
                event_id = %event.event_id,
                comment_id = %doc_ctx.comment_id,
                "ignoring doc comment notice authored by self bot"
            );
            return None;
        }
    }

    let comment = match feishu
        .fetch_drive_comment(
            provider,
            &doc_ctx.file_token,
            &doc_ctx.file_type,
            &doc_ctx.comment_id,
        )
        .await
    {
        Ok(Some(c)) => Some(c),
        Ok(None) => None,
        Err(error) => {
            warn!(
                provider_id = %provider.id,
                file_token = %doc_ctx.file_token,
                file_type = %doc_ctx.file_type,
                comment_id = %doc_ctx.comment_id,
                error = %error,
                "failed to fetch Feishu drive comment details"
            );
            None
        }
    };

    let target_bot_id = bot_open_id.as_deref().or(doc_ctx.to_open_id.as_deref());
    let thread_mentions_bot = comment.as_ref().is_some_and(|c| {
        c.replies.iter().any(|r| {
            target_bot_id.is_some_and(|bid| {
                r.mentioned_user_ids.iter().any(|m| m == bid) || r.user_id.as_deref() == Some(bid)
            })
        })
    });
    if !doc_ctx.is_mentioned && !thread_mentions_bot {
        debug!(
            provider_id = %provider.id,
            event_id = %event.event_id,
            comment_id = %doc_ctx.comment_id,
            "ignoring doc comment notice because bot was neither mentioned nor participating in thread"
        );
        return None;
    }

    let mut is_whole = doc_ctx.is_whole;
    let mut quote = doc_ctx.quote.clone();
    let mut latest_text = String::new();
    let mut thread_history = Vec::new();
    if let Some(ref c) = comment {
        is_whole = c.is_whole;
        if c.quote.is_some() {
            quote = c.quote.clone();
        }
        let target_reply = doc_ctx
            .reply_id
            .as_deref()
            .and_then(|rid| c.replies.iter().find(|r| r.reply_id == rid))
            .or_else(|| c.replies.last());
        if let Some(reply) = target_reply {
            let mut cleaned = reply.text.clone();
            if let Some(bid) = target_bot_id {
                cleaned = cleaned.replace(&format!("@{bid}"), "").trim().to_string();
            }
            latest_text = cleaned;
        }
        for reply in &c.replies {
            let is_bot_author =
                target_bot_id.is_some_and(|bid| reply.user_id.as_deref() == Some(bid));
            let author = if is_bot_author {
                "Bot".to_string()
            } else {
                reply.user_id.clone().unwrap_or_else(|| "User".to_string())
            };
            let mut line_text = reply.text.clone();
            if let Some(bid) = target_bot_id {
                line_text = line_text
                    .replace(&format!("@{bid}"), "@Bot")
                    .trim()
                    .to_string();
            }
            if !line_text.is_empty() {
                thread_history.push(format!("- [{author}]: {line_text}"));
            }
        }
    }

    if let Some(msg) = event.message.as_mut() {
        if let Some(dc) = msg.doc_comment.as_mut() {
            dc.is_whole = is_whole;
            dc.quote = quote.clone();
        }
    }

    let doc_kind_label = match doc_ctx.file_type.as_str() {
        "bitable" => "飞书多维表格 (Base/Bitable)",
        "sheet" => "飞书电子表格 (Sheet)",
        "slides" => "飞书幻灯片 (Slides)",
        "docx" | "doc" => "飞书云文档 (Docx)",
        other => other,
    };
    let mut prompt_lines = vec![
        "[飞书文档评论 @机器人通知]".to_string(),
        format!("文档类型: {doc_kind_label} (`{}`)", doc_ctx.file_type),
        format!("文档 Token: `{}`", doc_ctx.file_token),
        format!("评论 ID: `{}`", doc_ctx.comment_id),
    ];
    if let Some(rid) = doc_ctx.reply_id.as_deref() {
        prompt_lines.push(format!("触发回复 ID: `{rid}`"));
    }
    if let Some(ref q) = quote {
        prompt_lines.push(format!("划词引用原文:\n> {q}"));
    }
    if thread_history.len() > 1 {
        prompt_lines.push(format!(
            "当前评论线程历史（共 {} 条）:\n{}",
            thread_history.len(),
            thread_history.join("\n")
        ));
    }
    // Also fetch recent open comments on the same document (best-effort) so the
    // Manager/Agent knows surrounding discussions and avoids repeating existing points.
    if let Ok(other_comments) = feishu
        .list_drive_comments(provider, &doc_ctx.file_token, &doc_ctx.file_type, 10)
        .await
    {
        let mut sibling_summaries = Vec::new();
        for item in other_comments
            .iter()
            .filter(|c| c.comment_id != doc_ctx.comment_id)
            .take(5)
        {
            let first_text = item
                .replies
                .first()
                .map(|r| truncate_str(r.text.trim(), 120))
                .unwrap_or_default();
            let q_preview = item
                .quote
                .as_deref()
                .map(|q| format!("（引用「{}」）", truncate_str(q, 50)))
                .unwrap_or_default();
            if !first_text.is_empty() || !q_preview.is_empty() {
                sibling_summaries.push(format!(
                    "- 评论 `{}`{}（共 {} 条回复）：{}",
                    item.comment_id,
                    q_preview,
                    item.replies.len(),
                    first_text
                ));
            }
        }
        if !sibling_summaries.is_empty() {
            prompt_lines.push(format!(
                "同文档其他未解决评论参考:\n{}",
                sibling_summaries.join("\n")
            ));
        }
    }
    if latest_text.is_empty() {
        prompt_lines.push(
            "用户在评论中 @了你（暂未附加额外文字）。请结合上述划词引用或文档上下文简要回应，询问需要怎么协助或给出初步观察。".to_string(),
        );
    } else {
        prompt_lines.push(format!("用户最新评论内容:\n{latest_text}"));
    }
    let prompt = prompt_lines.join("\n");
    if let Some(msg) = event.message.as_mut() {
        msg.text = prompt.clone();
    }

    Some(PreparedInboundDispatch {
        message_text: prompt,
        session_key: session_key_for_provider_event(provider, event),
        group_turn_id: None,
        reset_group_context: false,
        direct_reply: None,
        thread_anchor_message_id: None,
        thread_fallback_message: None,
        referenced_images: Vec::new(),
        referenced_files: Vec::new(),
        attachment_notices: Vec::new(),
        priority_worker_task_id: None,
    })
}

/// Returns `true` when an inbound event should be processed by the provider's
/// unified Agent Manager primary session rather than spawning a detached
/// per-source session.
///
/// Security boundary: when `owner_auth_enabled` is active on a Feishu provider
/// and the sender is a non-owner in a group chat or shared doc comment
/// (`is_non_owner_group_event`), the turn stays in an isolated session so
/// Owner's private Manager history, memory, workspace, and worker inventory
/// are never leaked.
pub(in crate::handlers::im_gateway) fn should_route_to_primary_manager_session(
    provider: &ImProviderConfig,
    event: &ImEvent,
) -> bool {
    provider.is_manager_mode()
        && !provider.is_per_conversation_manager_scope()
        && !crate::im_gateway::owner_auth::is_non_owner_group_event(provider, event)
        && !crate::im_gateway::owner_auth::is_confirmed_feishu_non_owner_event(provider, event)
}

/// Store-aware primary Manager routing check. In addition to blocking non-owner
/// turns, keeps auto-created non-owner DM collaboration groups strictly isolated
/// from the Owner's private primary Agent Manager session even when the Owner
/// later follows up inside that group.
pub(in crate::handlers::im_gateway) fn should_route_to_primary_manager_session_with_store(
    provider: &ImProviderConfig,
    event: &ImEvent,
    store: &ImGroupContextStore,
) -> bool {
    if !should_route_to_primary_manager_session(provider, event) {
        return false;
    }
    if provider.provider_type == ImProviderType::Feishu
        && crate::im_gateway::group_context::is_feishu_group_event(event)
    {
        if let Some(chat_id) = event.source.chat_id.as_deref() {
            if store.is_non_owner_dm_group(&provider.id, chat_id) {
                return false;
            }
        }
    }
    true
}

/// Canonical primary Agent Manager session key for `provider`.
///
/// All authorized inbound sources (P2P, Feishu doc comments, Owner group/thread
/// messages, etc.) converge onto `{provider_id}:{owner_open_id}` (or fall back
/// to `{provider_id}:{sender_user_id}` when `owner_open_id` is unset).
pub(in crate::handlers::im_gateway) fn manager_primary_session_key(
    provider: &ImProviderConfig,
    fallback_user_id: Option<&str>,
) -> String {
    let owner = provider
        .owner_open_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let fallback = fallback_user_id
        .map(str::trim)
        .filter(|value| !value.is_empty());
    build_session_key(&provider.id, owner.or(fallback))
}

/// Resolve effective non-sensitive model / reasoning_effort / service_tier
/// overrides for `session_key`.
///
/// In Manager mode, when an isolated secondary session (for example a non-owner
/// group or doc-comment session) has no explicit override of its own, inherit
/// ONLY the non-sensitive model/effort/service_tier overrides from the
/// provider's primary Manager session — never inheriting conversation history
/// or external thread IDs.
pub(in crate::handlers::im_gateway) fn load_effective_session_override_state(
    provider: &ImProviderConfig,
    session_key: &str,
    adapter: &str,
    runner_id: Option<&str>,
) -> Option<crate::im_gateway::session_state::ImAgentSessionState> {
    let own = crate::im_gateway::session_state::load_session_state(session_key, adapter, runner_id);
    if !provider.is_manager_mode() {
        return own;
    }
    let has_owner = provider
        .owner_open_id
        .as_deref()
        .map(str::trim)
        .is_some_and(|value| !value.is_empty());
    if !has_owner {
        return own;
    }
    let primary_key = manager_primary_session_key(provider, None);
    if primary_key == session_key {
        return own;
    }
    let Some(primary) =
        crate::im_gateway::session_state::load_session_state(&primary_key, adapter, runner_id)
    else {
        return own;
    };
    let has_primary_overrides = primary.model_override.is_some()
        || primary.reasoning_effort_override.is_some()
        || primary.service_tier_override.is_some();
    if !has_primary_overrides {
        return own;
    }
    let mut merged = own.unwrap_or_else(|| crate::im_gateway::session_state::ImAgentSessionState {
        session_key: session_key.to_string(),
        adapter: adapter.to_string(),
        runner_id: runner_id.map(ToString::to_string),
        ..Default::default()
    });
    if merged.model_override.is_none() && primary.model_override.is_some() {
        merged.model_override = primary.model_override;
        merged.model_override_source = primary
            .model_override_source
            .or_else(|| Some("manager session default".to_string()));
    }
    if merged.reasoning_effort_override.is_none() && primary.reasoning_effort_override.is_some() {
        merged.reasoning_effort_override = primary.reasoning_effort_override;
        merged.reasoning_effort_override_source = primary
            .reasoning_effort_override_source
            .or_else(|| Some("manager session default".to_string()));
    }
    if merged.service_tier_override.is_none() && primary.service_tier_override.is_some() {
        merged.service_tier_override = primary.service_tier_override;
        merged.service_tier_override_source = primary
            .service_tier_override_source
            .or_else(|| Some("manager session default".to_string()));
    }
    Some(merged)
}

/// Build an isolation key representing the exact outbound reply channel for
/// `event` (independent of provider config). Used to prevent live-steering a
/// busy Manager turn from a different channel (e.g. P2P vs doc comment vs group
/// vs distinct thread).
pub(in crate::handlers::im_gateway) fn reply_route_isolation_key_for_event(
    event: &ImEvent,
) -> String {
    if let Some(doc) = event
        .message
        .as_ref()
        .and_then(|message| message.doc_comment.as_ref())
    {
        return format!(
            "doc:{}:{}:{}",
            doc.file_type, doc.file_token, doc.comment_id
        );
    }
    let chat_id = event
        .source
        .chat_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let thread_id = event
        .message
        .as_ref()
        .and_then(|message| message.thread_id.as_deref())
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let chat_type = event
        .source
        .chat_type
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("p2p");
    if chat_type == "group" {
        let cid = chat_id.unwrap_or("unknown");
        if let Some(tid) = thread_id {
            return format!("group:{cid}:thread:{tid}");
        }
        return format!("group:{cid}");
    }
    let peer = chat_id
        .or_else(|| {
            event
                .source
                .user_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
        .unwrap_or("unknown");
    if let Some(tid) = thread_id {
        format!("{chat_type}:{peer}:thread:{tid}")
    } else {
        format!("{chat_type}:{peer}")
    }
}

/// Provider-aware reply-route isolation key. When a Feishu group has
/// `group_reply_in_thread = true`, each main-chat `@bot` message creates its
/// own thread around `message_id`, so distinct main-chat triggers are isolated
/// onto separate turns instead of live-steering into another message's thread.
pub(in crate::handlers::im_gateway) fn reply_route_isolation_key(
    provider: &ImProviderConfig,
    event: &ImEvent,
) -> String {
    if is_feishu_group_auto_thread_event(provider, event) {
        let cid = event
            .source
            .chat_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("unknown");
        let mid = event
            .source
            .message_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("unknown");
        return format!("group:{cid}:auto_thread:{mid}");
    }
    reply_route_isolation_key_for_event(event)
}

pub(super) fn group_dispatch_session_key_with_store(
    provider: &ImProviderConfig,
    event: &ImEvent,
    store: &ImGroupContextStore,
) -> Option<String> {
    if should_route_to_primary_manager_session_with_store(provider, event, store) {
        return Some(manager_primary_session_key(
            provider,
            event.source.user_id.as_deref(),
        ));
    }
    let chat_id = event.source.chat_id.as_deref()?;
    let thread_id_opt = crate::im_gateway::group_context::feishu_thread_parts(event)
        .map(|(tid, _)| tid)
        .or_else(|| {
            event
                .message
                .as_ref()
                .and_then(|msg| msg.thread_id.as_deref())
                .map(str::trim)
                .filter(|tid| !tid.is_empty())
        });
    let base = if let Some(thread_id) = thread_id_opt {
        if let Ok(Some(binding)) =
            store.feishu_thread_binding(&event.provider_id, chat_id, thread_id)
        {
            binding.derived_session_key
        } else {
            crate::im_gateway::group_context::build_group_thread_session_key(
                &event.provider_id,
                chat_id,
                thread_id,
            )
        }
    } else if is_feishu_group_auto_thread_event(provider, event) {
        let root_msg_id = event.source.message_id.as_deref()?;
        crate::im_gateway::group_context::build_group_auto_thread_session_key(
            &event.provider_id,
            chat_id,
            root_msg_id,
        )
    } else {
        crate::im_gateway::group_context::build_group_session_key(&event.provider_id, chat_id)
    };
    Some(apply_group_session_key_scope_prefix_with_store(
        provider,
        event,
        Some(store),
        base,
    ))
}

fn should_use_owner_group_session_namespace(
    provider: &ImProviderConfig,
    event: &ImEvent,
    store: Option<&ImGroupContextStore>,
) -> bool {
    if provider.provider_type != ImProviderType::Feishu
        || !provider.is_per_conversation_manager_scope()
        || !provider.owner_auth_enabled
    {
        return false;
    }
    let has_owner = provider
        .owner_open_id
        .as_deref()
        .map(str::trim)
        .is_some_and(|v| !v.is_empty());
    if !has_owner {
        return false;
    }
    if crate::im_gateway::owner_auth::is_non_owner_group_event(provider, event)
        || crate::im_gateway::owner_auth::is_confirmed_feishu_non_owner_event(provider, event)
    {
        return false;
    }
    if let (Some(group_store), Some(chat_id)) = (store, event.source.chat_id.as_deref()) {
        if group_store.is_non_owner_dm_group(&provider.id, chat_id) {
            return false;
        }
    }
    true
}

fn apply_group_session_key_scope_prefix_with_store(
    provider: &ImProviderConfig,
    event: &ImEvent,
    store: Option<&ImGroupContextStore>,
    base_key: String,
) -> String {
    let canonical = crate::im_gateway::group_context::canonical_group_session_key(&base_key);
    if !provider.is_manager_mode() {
        return apply_provider_mode_session_key_prefix(provider, canonical);
    }
    if should_use_owner_group_session_namespace(provider, event, store) {
        if let Some(rest) = canonical.strip_prefix("im:") {
            if let Some((pid, suffix)) = rest.split_once(':') {
                if suffix.starts_with("group:") {
                    return format!("im:{pid}:owner:{suffix}");
                }
            }
        }
    }
    canonical
}

#[cfg(test)]
pub(super) fn group_dispatch_session_key(
    provider: &ImProviderConfig,
    event: &ImEvent,
) -> Option<String> {
    if should_route_to_primary_manager_session(provider, event) {
        return Some(manager_primary_session_key(
            provider,
            event.source.user_id.as_deref(),
        ));
    }
    let chat_id = event.source.chat_id.as_deref()?;
    let base = if let Some((thread_id, _)) =
        crate::im_gateway::group_context::feishu_thread_parts(event)
    {
        crate::im_gateway::group_context::build_group_thread_session_key(
            &event.provider_id,
            chat_id,
            thread_id,
        )
    } else if is_feishu_group_auto_thread_event(provider, event) {
        let root_msg_id = event.source.message_id.as_deref()?;
        crate::im_gateway::group_context::build_group_auto_thread_session_key(
            &event.provider_id,
            chat_id,
            root_msg_id,
        )
    } else {
        crate::im_gateway::group_context::build_group_session_key(&event.provider_id, chat_id)
    };
    Some(apply_group_session_key_scope_prefix_with_store(
        provider, event, None, base,
    ))
}

pub(super) fn resolve_route_agent_message_text(
    is_group_event: bool,
    provider: &ImProviderConfig,
    event: &ImEvent,
    inbound_dispatch: &PreparedInboundDispatch,
    raw_message_text: &str,
) -> Option<String> {
    let has_attachments = event
        .message
        .as_ref()
        .is_some_and(|message| !message.images.is_empty() || !message.files.is_empty());
    let message_text = if is_group_event || provider.provider_type == ImProviderType::Feishu {
        inbound_dispatch.message_text.clone()
    } else {
        event
            .message
            .as_ref()
            .map(agent_message_text)
            .unwrap_or_else(|| raw_message_text.to_string())
    };
    if message_text.trim().is_empty() && !has_attachments {
        None
    } else {
        Some(message_text)
    }
}

pub(super) fn session_key_for_provider_event(
    provider: &ImProviderConfig,
    event: &ImEvent,
) -> String {
    if should_route_to_primary_manager_session(provider, event) {
        return manager_primary_session_key(provider, event.source.user_id.as_deref());
    }
    let is_non_owner = crate::im_gateway::owner_auth::is_non_owner_group_event(provider, event)
        || crate::im_gateway::owner_auth::is_confirmed_feishu_non_owner_event(provider, event);
    if provider.is_per_conversation_manager_scope() && !is_non_owner {
        let auto_thread_root = is_feishu_group_auto_thread_event(provider, event)
            .then_some(event.source.message_id.as_deref())
            .flatten();
        let resolved = crate::im_gateway::resolve_per_conversation_session_key(
            provider,
            event,
            auto_thread_root,
        );
        return apply_group_session_key_scope_prefix_with_store(provider, event, None, resolved);
    }
    let base = session_key_for_event(event);
    if provider.is_manager_mode() {
        base
    } else if let Some(rest) = base.strip_prefix("im:") {
        if let Some((pid, suffix)) = rest.split_once(':') {
            format!("im:{pid}:direct:{suffix}")
        } else {
            format!("direct:{base}")
        }
    } else {
        format!("direct:{base}")
    }
}

pub(super) async fn prepare_group_worker_anchor_dispatch(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    group_context_store: &ImGroupContextStore,
    agent_session_manager: &ImAgentSessionManager,
    worker_anchor: &crate::im_gateway::ManagerWorkerAnchor,
    worker_task: &crate::im_gateway::ManagerTask,
) -> GroupInboundDispatch {
    let Some(msg) = event.message.as_ref() else {
        return GroupInboundDispatch::Ambient;
    };
    if msg.mentions.is_empty() {
        let _ = group_context_store.record_event(event, "worker_card_thread");
        return GroupInboundDispatch::Ambient;
    }
    let bot_identity = match client.feishu() {
        Some(feishu) => feishu.fetch_bot_identity(provider).await.ok(),
        None => None,
    };
    let group_busy = agent_session_manager.is_session_active(&worker_anchor.manager_session_key);
    let disposition = crate::im_gateway::group_context::classify_group_message(
        msg,
        bot_identity.as_ref(),
        group_busy,
    );
    if !crate::im_gateway::group_context::message_mentions_current_bot(msg, bot_identity.as_ref()) {
        return if matches!(
            disposition,
            crate::im_gateway::group_context::GroupMessageDisposition::AddressedElsewhere
        ) {
            GroupInboundDispatch::AddressedElsewhere
        } else {
            let _ = group_context_store.record_event(event, "worker_card_thread");
            GroupInboundDispatch::Ambient
        };
    }
    if matches!(
        disposition,
        crate::im_gateway::group_context::GroupMessageDisposition::AddressedElsewhere
    ) {
        return GroupInboundDispatch::AddressedElsewhere;
    }
    let mut rendered_text = match disposition {
        crate::im_gateway::group_context::GroupMessageDisposition::AgentTrigger {
            active_request,
            ..
        } => crate::im_gateway::group_context::render_message_mentions(
            &active_request,
            &msg.mentions,
        ),
        crate::im_gateway::group_context::GroupMessageDisposition::SystemCommand {
            command,
            ..
        } => command,
        _ => agent_message_text(msg),
    };
    let _ = group_context_store.record_event(event, "worker_card_thread");
    if rendered_text.trim().is_empty() {
        let sender_id = event.source.user_id.as_deref().unwrap_or("unknown");
        let sender_name = event.source.user_name.as_deref();
        rendered_text = if let (Some(chat_id), Some((thread_id, root_message_id))) = (
            event.source.chat_id.as_deref(),
            crate::im_gateway::group_context::feishu_thread_parts(event),
        ) {
            match hydrate_feishu_thread_history(
                client,
                provider,
                group_context_store,
                chat_id,
                thread_id,
                root_message_id,
                event.source.message_id.as_deref(),
                event.received_at,
                false,
            )
            .await
            {
                Ok(hydrated) => {
                    crate::im_gateway::group_context::build_feishu_thread_history_prompt(
                        &hydrated.entries,
                        hydrated.truncated,
                        sender_id,
                        sender_name,
                        "",
                    )
                }
                Err(error) => {
                    warn!(error = %error, "rejected Feishu worker-thread history hydration");
                    crate::im_gateway::group_context::build_feishu_thread_history_prompt(
                        &[],
                        false,
                        sender_id,
                        sender_name,
                        "",
                    )
                }
            }
        } else {
            crate::im_gateway::group_context::build_feishu_thread_history_prompt(
                &[],
                false,
                sender_id,
                sender_name,
                "",
            )
        };
    }
    let session_key =
        if should_route_to_primary_manager_session_with_store(provider, event, group_context_store)
        {
            manager_primary_session_key(provider, event.source.user_id.as_deref())
        } else if worker_anchor.manager_session_key.contains(":group:") {
            worker_anchor.manager_session_key.clone()
        } else {
            group_dispatch_session_key_with_store(provider, event, group_context_store)
                .unwrap_or_else(|| session_key_for_provider_event(provider, event))
        };
    GroupInboundDispatch::Dispatch(Box::new(PreparedInboundDispatch {
        message_text: rendered_text,
        session_key,
        group_turn_id: None,
        reset_group_context: false,
        direct_reply: None,
        thread_anchor_message_id: None,
        thread_fallback_message: None,
        referenced_images: Vec::new(),
        referenced_files: Vec::new(),
        attachment_notices: Vec::new(),
        priority_worker_task_id: Some(worker_task.task_id.clone()),
    }))
}

pub(super) fn resolve_worker_anchor_for_event(
    manager_context: Option<&EventLoopManagerContext>,
    provider_id: &str,
    event: &ImEvent,
) -> Option<(
    crate::im_gateway::ManagerWorkerAnchor,
    crate::im_gateway::ManagerTask,
)> {
    let mctx = manager_context?;
    let message = event.message.as_ref()?;
    let mut candidates = Vec::new();
    if let Some(root_id) = message
        .root_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        candidates.push(root_id);
    }
    if let Some(parent_id) = message
        .parent_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        if !candidates.contains(&parent_id) {
            candidates.push(parent_id);
        }
    }
    if let Some(reply_id) = message
        .reply_to
        .as_ref()
        .and_then(|r| r.message_id.as_deref())
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        if !candidates.contains(&reply_id) {
            candidates.push(reply_id);
        }
    }
    if candidates.is_empty() {
        return None;
    }
    let (anchor, task) = mctx
        .manager_store
        .resolve_worker_anchor(provider_id, &candidates)
        .ok()
        .flatten()?;
    if event.source.chat_type.as_deref() == Some("group") {
        let current_chat_id = event
            .source
            .chat_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())?;
        let anchor_belongs_to_group_chat = anchor.chat_id.trim() == current_chat_id
            && task.im_receive_id_type.as_deref() == Some("chat_id")
            && task.im_receive_id.as_deref().map(str::trim) == Some(current_chat_id);
        if !anchor_belongs_to_group_chat
            && !manager::manager_task_belongs_to_group_chat(&task, current_chat_id)
        {
            return None;
        }
    }
    Some((anchor, task))
}

pub(super) fn maybe_revoke_owner_session_grants_for_command(
    owner_approval: Option<&Arc<crate::im_gateway::OwnerApprovalCoordinator>>,
    provider_id: &str,
    event: &ImEvent,
    session_key: &str,
    command_text: &str,
) {
    let is_session_reset = matches!(command_text.trim(), "/clear" | "/reset")
        || matches!(
            crate::im_gateway::external_cli::parse_external_cli_resume_slash_command(command_text),
            Some(Ok(
                crate::im_gateway::external_cli::ExternalCliResumeSlashCommand::New
            ))
        );
    if !is_session_reset {
        return;
    }
    let Some(coordinator) = owner_approval else {
        return;
    };
    let thread_scope_key =
        crate::im_gateway::owner_auth::build_thread_scope_key(provider_id, event, session_key);
    if let Err(error) = coordinator.grant_store().revoke_session_grants(
        provider_id,
        session_key,
        Some(&thread_scope_key),
    ) {
        warn!(
            provider_id,
            session_key,
            error = %error,
            "failed to revoke Owner session grants on session reset command"
        );
    }
}

pub(super) fn extract_worker_task_ids_from_text(text: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 3 < bytes.len() {
        if bytes[i] == b'w'
            && bytes[i + 1] == b't'
            && bytes[i + 2] == b'_'
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
        {
            let mut end = i + 3;
            while end < bytes.len() && bytes[end].is_ascii_alphanumeric() {
                end += 1;
            }
            let suffix_len = end - (i + 3);
            if (4..=32).contains(&suffix_len) {
                let candidate = text[i..end].to_string();
                if !ids.contains(&candidate) {
                    ids.push(candidate);
                }
            }
            i = end;
            continue;
        }
        i += 1;
    }
    ids
}

mod feishu_ux;
mod message_context;
#[cfg(test)]
pub(super) use message_context::resolve_p2p_quoted_message_and_tasks;
pub(super) use message_context::{expand_inbound, prepare_p2p_dispatch};
use message_context::{hydrate_feishu_thread_history, hydrate_quote};

// A detached operator simulation may switch its own mode, but must
// never become a live ingress. Reconnect after changing a live mode.
fn same_pipeline(initial: &ImProviderConfig, current: &ImProviderConfig) -> bool {
    initial.id == current.id
        && initial.provider_type == current.provider_type
        && initial.event_connection_enabled == current.event_connection_enabled
        && (!initial.event_connection_enabled
            || initial.is_manager_mode() == current.is_manager_mode())
}

#[test]
fn detached_mode_switch_never_adopts_a_live_connection() {
    let mut p = super::tests::test_provider();
    let mut q = p.clone();
    q.agent_config = Some(crate::im_gateway::types::ImProviderAgentConfig {
        mode: Some(crate::im_gateway::types::ImProviderAgentMode::Direct),
        ..Default::default()
    });
    assert!(!same_pipeline(&p, &q));
    p.event_connection_enabled = false;
    assert!(!same_pipeline(&p, &q));
    assert!(!same_pipeline(&q, &p));
    q.event_connection_enabled = false;
    assert!(same_pipeline(&p, &q));
    q.id.push('2');
    assert!(!same_pipeline(&p, &q));
}

impl EventDedup {
    pub(super) fn new() -> Self {
        Self {
            window: VecDeque::with_capacity(512),
            max_entries: 2048,
            ttl: std::time::Duration::from_secs(300), // 5 minutes
        }
    }

    pub(super) fn contains(&mut self, event_id: &str) -> bool {
        self.evict_expired();
        self.window.iter().any(|(id, _)| id == event_id)
    }

    pub(super) fn record(&mut self, event_id: &str) {
        if self.window.len() >= self.max_entries {
            self.window.pop_front();
        }
        self.window
            .push_back((event_id.to_string(), Instant::now()));
    }

    pub(super) fn remove(&mut self, event_id: &str) {
        self.window.retain(|(id, _)| id != event_id);
    }

    pub(super) fn evict_expired(&mut self) {
        let Some(cutoff) = Instant::now().checked_sub(self.ttl) else {
            return;
        };
        while let Some((_, ts)) = self.window.front() {
            if *ts < cutoff {
                self.window.pop_front();
            } else {
                break;
            }
        }
    }
}

/// Event processing loop: receives events from the long connection and processes them.
///
/// Security: Feishu messages are limited to the configured bot owner.
/// Weixin is an inbound IM channel and does not apply owner filtering.
/// After provider-specific checks, matches routes and executes actions.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_event_loop(
    rx: mpsc::UnboundedReceiver<ImEvent>,
    client: ImProviderClient,
    provider: ImProviderConfig,
    event_store: Arc<ImEventStore>,
    message_log_store: Arc<ImMessageLogStore>,
    group_context_store: Arc<ImGroupContextStore>,
    feishu_group_permission_store: Arc<crate::im_gateway::FeishuGroupPermissionStore>,
    route_store: Arc<ImRouteStore>,
    provider_store: Arc<ImProviderStore>,
    agent_config_store: Arc<ImAgentConfigStore>,
    schedule_store: Arc<ImScheduleStore>,
    scheduler: Arc<ImScheduler>,
    target_store: Arc<ImTargetStore>,
    connection_manager: Arc<ImConnectionManager>,
    agent_session_manager: Arc<ImAgentSessionManager>,
    external_cli_config_store: Arc<crate::im_gateway::external_cli::ExternalCliConfigStore>,
    queue_manager: Arc<SessionQueueManager>,
    progress_registry: Arc<ImAgentProgressRegistry>,
) {
    run_event_loop_with_options(
        rx,
        client,
        provider,
        event_store,
        message_log_store,
        group_context_store,
        feishu_group_permission_store,
        route_store,
        provider_store,
        agent_config_store,
        schedule_store,
        scheduler,
        target_store,
        connection_manager,
        agent_session_manager,
        external_cli_config_store,
        queue_manager,
        progress_registry,
        EventLoopOptions::default(),
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_event_loop_with_options(
    mut rx: mpsc::UnboundedReceiver<ImEvent>,
    client: ImProviderClient,
    provider: ImProviderConfig,
    event_store: Arc<ImEventStore>,
    message_log_store: Arc<ImMessageLogStore>,
    group_context_store: Arc<ImGroupContextStore>,
    feishu_group_permission_store: Arc<crate::im_gateway::FeishuGroupPermissionStore>,
    route_store: Arc<ImRouteStore>,
    provider_store: Arc<ImProviderStore>,
    agent_config_store: Arc<ImAgentConfigStore>,
    schedule_store: Arc<ImScheduleStore>,
    _scheduler: Arc<ImScheduler>,
    _target_store: Arc<ImTargetStore>,
    _connection_manager: Arc<ImConnectionManager>,
    agent_session_manager: Arc<ImAgentSessionManager>,
    external_cli_config_store: Arc<crate::im_gateway::external_cli::ExternalCliConfigStore>,
    queue_manager: Arc<SessionQueueManager>,
    progress_registry: Arc<ImAgentProgressRegistry>,
    options: EventLoopOptions,
) {
    info!(
        provider_id = %provider.id,
        owner_open_id = ?provider.owner_open_id,
        "event processing loop started"
    );

    // Initialize MCP manager from agent config (TOML + JSON merged)
    let init_config = agent_config_store.load();

    // Cleanup expired session files on startup if retention policy is active
    if let Some(ref history) = init_config.history {
        if history.persistence == bifrost_agent::config::HistoryPersistence::Last90Days {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let cutoff = now.saturating_sub(90 * 24 * 3600);
            let data_dir = bifrost_agent::config::agent_home_dir();
            let removed = bifrost_agent::persistence::cleanup_expired_sessions(&data_dir, cutoff);
            if removed > 0 {
                info!(removed, "cleaned up expired session files (>90 days)");
            }
        }
    }

    // Send online notification to owner on connect
    if options.send_online_notification && !client.channel_capabilities(&provider).compact() {
        if let Some(ref owner_open_id) = provider.owner_open_id {
            let online_target = ImTarget {
                id: "__online_notify__".to_string(),
                provider_id: provider.id.clone(),
                display_name: "Owner".to_string(),
                enabled: true,
                receive_id_type: "open_id".to_string(),
                receive_id: owner_open_id.clone(),
                default_msg_type: "text".to_string(),
                created_at: 0,
                updated_at: 0,
            };

            let online_context = build_online_notification_agent_context(
                &provider,
                &agent_config_store.load(),
                &external_cli_config_store.load(),
                &agent_session_manager,
            );
            let online_msg = build_online_notification_message_with_context(
                &provider,
                &current_device_name(),
                Some(&online_context),
            );
            let send_result = client
                .send_text(&provider, &online_target, &online_msg)
                .await;

            // Record outbound message log
            let (status, message_id, error_msg) = match &send_result {
                Ok(r) => (MessageStatus::Success, r.message_id.clone(), None),
                Err(e) => (MessageStatus::Failed, None, Some(e.to_string())),
            };
            let log = ImMessageLog {
                id: uuid_short(),
                provider_id: provider.id.clone(),
                direction: MessageDirection::Outbound,
                status,
                timestamp: now_ms(),
                target_id: Some(owner_open_id.clone()),
                target_name: Some("Owner".to_string()),
                message_id,
                msg_type: Some(outbound_log_msg_type(&provider, "text")),
                content_preview: Some(online_msg.to_string()),
                content: Some(online_msg.to_string()),
                trigger: Some("online".to_string()),
                error: error_msg,
                sender_open_id: None,
                event_id: None,
                reaction_added: None,
            };
            let _ = message_log_store.add(log);

            if let Err(e) = &send_result {
                error!(provider_id = %provider.id, error = %e, "failed to send online notification");
            } else {
                info!(provider_id = %provider.id, owner_open_id = %owner_open_id, "online notification sent");
            }
        }
    }

    let mut dedup = EventDedup::new();
    let mut session_mailboxes = SessionMailboxRegistry::new();
    let non_owner_dm_locks = options
        .manager_context
        .as_ref()
        .and_then(|mctx| mctx.service.as_ref())
        .map(|svc| Arc::clone(&svc.non_owner_dm_locks))
        .unwrap_or_else(|| Arc::new(NonOwnerDmLocks::default()));
    let mut thread_debouncer = super::thread_auto_follow::ThreadAutoFollowDebouncer::new();
    let triage_evaluator: Arc<dyn super::thread_auto_follow::ThreadTriageEvaluator> = options
        .thread_triage_evaluator
        .clone()
        .unwrap_or_else(|| Arc::new(super::thread_auto_follow::ExternalCliThreadTriageEvaluator));
    let recovery_owner = uuid::Uuid::new_v4().to_string();
    let mut recovered_session_events = match recover_pending_feishu_thread_events(
        &provider.id,
        &group_context_store,
        &recovery_owner,
    ) {
        Ok(events) => events,
        Err(error) => {
            error!(provider_id = %provider.id, error = %error, "failed to claim pending Feishu topic recoveries");
            VecDeque::new()
        }
    };
    let mut inbound_open = true;

    loop {
        // Process any due L1 debounced Feishu group thread batches before waiting.
        let due_batches = thread_debouncer.pop_due(Instant::now(), |sk| {
            session_mailboxes.is_active(sk) || agent_session_manager.is_session_active(sk)
        });
        for batch in due_batches {
            let latest_provider = provider_store
                .get(&batch.key.provider_id)
                .unwrap_or_else(|| provider.clone());
            let agent_config = agent_config_store.load();
            if !same_pipeline(&provider, &latest_provider)
                || !latest_provider.enabled
                || !agent_config.enabled
            {
                continue;
            }
            let external_cli_config = external_cli_config_store.load();
            let manager_store_ref = options
                .manager_context
                .as_ref()
                .map(|mctx| mctx.manager_store.as_ref());
            if let Some(plan) = super::thread_auto_follow::evaluate_due_thread_batch(
                &latest_provider,
                batch,
                &group_context_store,
                manager_store_ref,
                &message_log_store,
                &agent_config,
                &external_cli_config,
                triage_evaluator.as_ref(),
            )
            .await
            {
                info!(
                    provider_id = %latest_provider.id,
                    session_key = %plan.session_key,
                    trigger = %plan.trigger_label,
                    reason = %plan.reason,
                    "dispatching passive group thread auto-follow turn"
                );
                let effective_agent_config =
                    effective_agent_config_for_provider(&agent_config, &latest_provider);
                let runner_id = group_context_store
                    .runner_id_by_session(&plan.session_key)
                    .ok()
                    .flatten()
                    .or_else(|| {
                        effective_agent_config
                            .runner
                            .as_ref()
                            .and_then(|runner| runner.custom_runner_id())
                            .map(ToString::to_string)
                    });
                let (images, files) = resolve_initial_external_cli_attachments(
                    &client,
                    &latest_provider,
                    &plan.latest_event,
                )
                .await;
                spawn_external_cli_agent_chat(
                    &mut session_mailboxes,
                    ExternalCliChatTaskContext {
                        client: client.clone(),
                        provider: latest_provider,
                        provider_store: Arc::clone(&provider_store),
                        event: plan.latest_event,
                        message_log_store: Arc::clone(&message_log_store),
                        agent_config_store: Arc::clone(&agent_config_store),
                        external_cli_config_store: Arc::clone(&external_cli_config_store),
                        agent_session_manager: Arc::clone(&agent_session_manager),
                        queue_manager: Arc::clone(&queue_manager),
                        progress_registry: Arc::clone(&progress_registry),
                        event_store: Arc::clone(&event_store),
                        group_context_store: Arc::clone(&group_context_store),
                        manager_context: options.manager_context.clone(),
                        owner_approval: options.owner_approval.clone(),
                    },
                    ExternalCliChatInput {
                        message_text: plan.message_text,
                        images,
                        files,
                        session_key: plan.session_key,
                        adapter_override: None,
                        instructions_override: None,
                        delivery_override: None,
                        runner_id_override: runner_id.clone(),
                        runner_selected: runner_id.is_some(),
                        group_turn_id: None,
                        reset_group_context: false,
                        thread_anchor_message_id: None,
                        thread_fallback_message: None,
                        priority_worker_task_id: plan.priority_worker_task_id,
                        suppress_reactions: plan.suppress_reactions,
                        passive_auto_follow: true,
                    },
                );
            }
        }

        if !inbound_open
            && session_mailboxes.is_empty()
            && recovered_session_events.is_empty()
            && thread_debouncer.is_empty()
        {
            break;
        }
        let next_debounce_deadline = thread_debouncer.next_deadline();
        let mut event = match recovered_session_events.pop_front() {
            Some(event) => event,
            None if inbound_open => {
                tokio::select! {
                    event = rx.recv() => match event {
                        Some(event) => event,
                        None => {
                            inbound_open = false;
                            continue;
                        },
                    },
                    completion = session_mailboxes.recv_completion() => {
                        if let Some(completion) = completion {
                            let completed_session = completion.session_key.clone();
                            recover_session_completion(
                                &mut session_mailboxes,
                                &mut dedup,
                                &mut recovered_session_events,
                                completion,
                            );
                            thread_debouncer.on_session_completed(&completed_session, Instant::now());
                        }
                        continue;
                    },
                    _ = async {
                        match next_debounce_deadline {
                            Some(deadline) => {
                                tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
                            }
                            None => std::future::pending::<()>().await,
                        }
                    } => {
                        continue;
                    }
                }
            }
            None => {
                tokio::select! {
                    completion = session_mailboxes.recv_completion(), if !session_mailboxes.is_empty() => {
                        if let Some(completion) = completion {
                            let completed_session = completion.session_key.clone();
                            recover_session_completion(
                                &mut session_mailboxes,
                                &mut dedup,
                                &mut recovered_session_events,
                                completion,
                            );
                            thread_debouncer.on_session_completed(&completed_session, Instant::now());
                        }
                        continue;
                    },
                    _ = async {
                        match next_debounce_deadline {
                            Some(deadline) => {
                                tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
                            }
                            None => std::future::pending::<()>().await,
                        }
                    } => {
                        continue;
                    }
                }
            }
        };
        let mut pending_completion = event_store.pending_completion(&event);
        let initial_provider = &provider;
        let provider = provider_store
            .get(&event.provider_id)
            .unwrap_or_else(|| provider.clone());

        if !same_pipeline(initial_provider, &provider) || !provider.enabled {
            info!(
                provider_id = %event.provider_id,
                event_id = %event.event_id,
                "dropping inbound event because provider is disabled"
            );
            pending_completion.complete();
            continue;
        }

        if event.event_type == crate::im_gateway::feishu_group_permission::BOT_JOINED_EVENT_TYPE {
            if event
                .source
                .chat_id
                .as_deref()
                .is_some_and(|cid| group_context_store.is_non_owner_dm_group(&provider.id, cid))
            {
                pending_completion.complete();
                continue;
            }
            let outcome = handle_feishu_group_permission_check_detailed(
                &client,
                &provider,
                &event,
                &feishu_group_permission_store,
                &message_log_store,
                false,
            )
            .await;
            if outcome == FeishuGroupPermissionOutcome::FreshlyGranted {
                feishu_ux::send_feishu_group_onboarding_card(
                    &client,
                    &provider,
                    &event,
                    &group_context_store,
                    &message_log_store,
                )
                .await;
            }
            if outcome.is_completed() {
                pending_completion.complete();
            }
            continue;
        }

        if event.event_type == crate::im_gateway::feishu::P2P_CHAT_ENTERED_EVENT_TYPE {
            feishu_ux::handle_feishu_p2p_entered_event(
                &client,
                &provider,
                &event,
                &group_context_store,
                &agent_config_store,
                &external_cli_config_store,
                &message_log_store,
                options.manager_context.as_ref(),
            )
            .await;
            pending_completion.complete();
            continue;
        }

        if event.event_type == crate::im_gateway::feishu::GROUP_MEMBER_ADDED_EVENT_TYPE {
            if event
                .source
                .chat_id
                .as_deref()
                .is_some_and(|cid| group_context_store.is_non_owner_dm_group(&provider.id, cid))
            {
                pending_completion.complete();
                continue;
            }
            feishu_ux::handle_feishu_group_member_added_event(
                &client,
                &provider,
                &event,
                &group_context_store,
                &message_log_store,
            )
            .await;
            pending_completion.complete();
            continue;
        }

        if event.event_type == crate::im_gateway::feishu::CHAT_LIFECYCLE_CLEANUP_EVENT_TYPE {
            if let Some(chat_id) = event.source.chat_id.as_deref() {
                let group_sk = crate::im_gateway::group_context::build_group_session_key(
                    &provider.id,
                    chat_id,
                );
                let direct_group_sk = format!("im:{}:direct:group:{chat_id}", provider.id);
                queue_manager.clear_session(&group_sk);
                queue_manager.clear_session(&direct_group_sk);
                agent_session_manager.clear_session(&group_sk);
                agent_session_manager.clear_session(&direct_group_sk);
                info!(provider_id = %provider.id, chat_id = %chat_id, "cleaned up Feishu group session state");
            }
            pending_completion.complete();
            continue;
        }

        if super::chat_ops::handle_feishu_lifecycle_sync_event(
            &client,
            &provider,
            &event,
            &event_store,
            &group_context_store,
            &message_log_store,
        ) {
            pending_completion.complete();
            continue;
        }

        // P0-4: Refresh persistent `p2p_chat_id` cache and backfill `bot.menu` events.
        feishu_ux::refresh_or_backfill_p2p_chat_id(&mut event, &provider, &group_context_store);

        // Deduplication: per Feishu docs, use message_id for idempotency
        // ("如有幂等需求请使用 message_id 去重，不要依赖 event_id").
        // Falls back to event_id for non-message events.
        let dedup_key = event_dedup_key(&event).to_string();
        let new_group_command = feishu_new_group_command_text(&client, &provider, &event).await;
        let is_new_group_command = new_group_command.is_some();
        if !is_new_group_command && !dedup_key.is_empty() && dedup.contains(&dedup_key) {
            debug!(
                provider_id = %event.provider_id,
                event_id = %event.event_id,
                message_id = ?event.source.message_id,
                "dropping duplicate event"
            );
            let dedup_mailbox_key =
                group_dispatch_session_key_with_store(&provider, &event, &group_context_store)
                    .unwrap_or_else(|| session_key_for_provider_event(&provider, &event));
            if session_mailboxes.contains(&dedup_mailbox_key) {
                pending_completion.defer();
            } else {
                pending_completion.complete();
            }
            continue;
        }

        // P1-5: Deterministic reaction handling (hydrates true chat_id/chat_type,
        // filters out non-bot messages, handles CrossMark/NO/PIN/THUMBSUP without LLM).
        if event.event_type == crate::im_gateway::feishu::MESSAGE_REACTION_CREATED_EVENT_TYPE {
            if !dedup_key.is_empty() {
                dedup.record(&dedup_key);
            }
            feishu_ux::handle_feishu_reaction_event(
                &client,
                &provider,
                &mut event,
                &group_context_store,
                &message_log_store,
                &agent_session_manager,
                &progress_registry,
                options.manager_context.as_ref(),
            )
            .await;
            pending_completion.complete();
            continue;
        }

        // P0-3: Auto-delete ephemeral choice card once clicked.
        feishu_ux::cleanup_ephemeral_card_if_needed(&client, &provider, &event).await;

        // Intercept Owner authorization approval/revoke/stop card callbacks
        // BEFORE session mailbox dispatch so decisions resolve suspended turns immediately.
        if let Some(owner_cmd) = event
            .message
            .as_ref()
            .and_then(|msg| owner_approval::parse_owner_approval_command(&msg.text))
        {
            if !dedup_key.is_empty() {
                dedup.record(&dedup_key);
            }
            owner_approval::handle_owner_approval_callback_command(
                owner_cmd,
                &client,
                &provider,
                &provider_store,
                &event,
                options.owner_approval.as_ref(),
                &message_log_store,
            )
            .await;
            pending_completion.complete();
            continue;
        }

        // Enforce Feishu non-owner P2P DM policy BEFORE command handlers and
        // mailbox dispatch so denied or fail-closed messages never touch Owner's
        // session, and `create_group` rewrites the event into its isolated group.
        let latest_provider_for_dm = provider_store
            .get(&event.provider_id)
            .unwrap_or_else(|| provider.clone());
        let dm_policy_outcome = handle_non_owner_dm_policy(
            &NonOwnerDmRoutingContext {
                client: &client,
                provider: &latest_provider_for_dm,
                group_context_store: &group_context_store,
                feishu_group_permission_store: &feishu_group_permission_store,
                message_log_store: &message_log_store,
                locks: &non_owner_dm_locks,
                burst_reuse_window_ms: AUTO_GROUP_BURST_REUSE_WINDOW_MS,
            },
            &mut event,
        )
        .await;
        if dm_policy_outcome == NonOwnerDmOutcome::Blocked {
            if !dedup_key.is_empty() {
                dedup.record(&dedup_key);
            }
            pending_completion.complete();
            continue;
        }

        // P0-1: Intercept `/task_stop <task_id>` from Worker progress card buttons.
        if let Some(task_id) = event
            .message
            .as_ref()
            .and_then(|msg| manager::parse_task_stop_command(&msg.text))
        {
            if !dedup_key.is_empty() {
                dedup.record(&dedup_key);
            }
            feishu_ux::handle_task_stop_command(
                &client,
                &provider,
                &event,
                &task_id,
                options.manager_context.as_ref(),
                &message_log_store,
            )
            .await;
            pending_completion.complete();
            continue;
        }

        // Intercept `/uir_answer <prompt_id> <index>` emitted by native
        // `item/tool/requestUserInput` (AskUserQuestion) Feishu Choice Cards.
        let uir_answer_cmd = event
            .message
            .as_ref()
            .and_then(|msg| parse_uir_answer_command(&msg.text));
        if let Some((prompt_id, option_index)) = uir_answer_cmd {
            if !dedup_key.is_empty() {
                dedup.record(&dedup_key);
            }
            if let Some(entry) = take_bound_user_input(
                &prompt_id,
                &provider,
                event.source.user_id.as_deref(),
                option_index,
            ) {
                if entry.provider_id == provider.id {
                    if let Some(choice) = entry.options.get(option_index).cloned() {
                        let guide_payload =
                            crate::im_gateway::external_cli::format_user_input_answer_guide(
                                &entry.prompt_id,
                                &choice,
                            );
                        let delivered =
                            crate::im_gateway::external_cli::request_managed_session_guide(
                                &entry.session_key,
                                format!("uir-{}", uuid_short()),
                                guide_payload,
                            )
                            .await;
                        if let (Some(task_id), Some(mctx)) =
                            (entry.task_id.as_deref(), options.manager_context.as_ref())
                        {
                            let now = now_ms();
                            let _ = mctx.manager_store.set_pending_question(
                                task_id,
                                None,
                                Some(crate::im_gateway::ManagerTaskStatus::Running),
                                now,
                            );
                            let _ = mctx.manager_store.append_task_event(
                                task_id,
                                "user_decision",
                                None,
                                &choice,
                                now,
                            );
                        }
                        let fallback = match delivered {
                            Ok(res)
                                if res.accepted
                                    && client.channel_capabilities(&provider).compact() =>
                            {
                                pending_completion.complete();
                                continue;
                            }
                            Ok(res) if res.accepted => format!("✅ 已选择：**{choice}**"),
                            Ok(res) => format!(
                                "⚠️ 选项「{choice}」未能送达运行中的会话：{}",
                                res.reason.as_deref().unwrap_or("会话已结束")
                            ),
                            Err(err) => format!("❌ 提交选择失败：{err}"),
                        };
                        patch_choice_card_settled_or_reply(
                            &client,
                            &provider,
                            &event,
                            entry.card_message_id.as_deref(),
                            &entry.card_markdown,
                            &choice,
                            &fallback,
                            &message_log_store,
                        )
                        .await;
                    } else {
                        send_agent_reply(
                            &client,
                            &provider,
                            &event,
                            "❌ 该选项已失效或不存在。",
                            &message_log_store,
                        )
                        .await;
                    }
                }
            } else {
                send_agent_reply(
                    &client,
                    &provider,
                    &event,
                    "⚠️ 该确认请求已处理、已过期或不可用。",
                    &message_log_store,
                )
                .await;
            }
            pending_completion.complete();
            continue;
        }

        // Intercept `/manager_choice <task_id> <index>` emitted by Feishu Worker Choice Cards.
        let manager_choice_cmd = event
            .message
            .as_ref()
            .and_then(|msg| manager::parse_manager_choice_command(&msg.text));
        if let Some((task_id, option_index)) = manager_choice_cmd {
            if client.channel_capabilities(&provider).compact() {
                let task = options
                    .manager_context
                    .as_ref()
                    .and_then(|m| m.manager_store.get_task(&task_id).ok().flatten());
                let sender = event.source.user_id.as_deref();
                if !task.is_some_and(|t| {
                    t.provider_id == provider.id
                        && sender.is_some_and(|user| {
                            client.weixin().is_none_or(|wx| {
                                wx.worker_binding(&provider, user, &task_id, false)
                                    .unwrap_or(false)
                            })
                        })
                        && t.im_receive_id
                            .as_deref()
                            .or(provider.owner_open_id.as_deref())
                            == sender
                        && (!provider.owner_auth_enabled
                            || provider.owner_open_id.as_deref() == sender)
                }) {
                    pending_completion.complete();
                    continue;
                }
            }
            if !dedup_key.is_empty() {
                dedup.record(&dedup_key);
            }
            let existing_card_info = options.manager_context.as_ref().and_then(|mctx| {
                mctx.manager_store
                    .get_task(&task_id)
                    .ok()
                    .flatten()
                    .and_then(|t| {
                        let pq = t.pending_question?;
                        let md = format!(
                            "**Worker 需要你的确认 · {} (`{}`)**\n\n{}",
                            t.name, t.task_id, pq.question
                        );
                        Some((pq.choice_card_message_id, md))
                    })
            });
            let outcome: Result<(String, String), String> = if let Some(mctx) =
                options.manager_context.as_ref()
            {
                if let Some(service) = mctx.service.as_ref() {
                    match manager::resolve_and_forward_worker_answer(
                        service,
                        &task_id,
                        Some(option_index),
                        None,
                    )
                    .await
                    {
                        Ok(payload) => {
                            let choice = payload["choice"].as_str().unwrap_or_default().to_string();
                            let fallback = format!(
                                "✅ 已将决策「{}」转发给 Worker `{}`（{}）。",
                                choice,
                                task_id,
                                payload["taskName"].as_str().unwrap_or(&task_id)
                            );
                            Ok((choice, fallback))
                        }
                        Err((_, err)) => Err(format!("❌ 转发 Worker 决策失败：{err}")),
                    }
                } else if let Some(port) = mctx.proxy_port {
                    let url = format!(
                        "http://127.0.0.1:{port}/_bifrost/api/im-gateway/manager/tasks/{}/answer",
                        urlencoding::encode(&task_id)
                    );
                    let http = reqwest::Client::builder()
                        .no_proxy()
                        .timeout(std::time::Duration::from_secs(15))
                        .build();
                    match http {
                        Ok(client) => match client
                            .post(&url)
                            .json(&serde_json::json!({ "optionIndex": option_index }))
                            .send()
                            .await
                        {
                            Ok(resp) => {
                                let status = resp.status();
                                let body =
                                    resp.json::<serde_json::Value>().await.unwrap_or_default();
                                if status.is_success() {
                                    let choice =
                                        body["choice"].as_str().unwrap_or_default().to_string();
                                    let fallback = format!(
                                        "✅ 已将决策「{}」转发给 Worker `{}`（{}）。",
                                        choice,
                                        task_id,
                                        body["taskName"].as_str().unwrap_or(&task_id)
                                    );
                                    Ok((choice, fallback))
                                } else {
                                    let err = body["error"]
                                        .as_str()
                                        .or_else(|| body["message"].as_str())
                                        .unwrap_or("answer request rejected");
                                    Err(format!("❌ 转发 Worker 决策失败：{err}"))
                                }
                            }
                            Err(err) => Err(format!("❌ 转发 Worker 决策失败：{err}")),
                        },
                        Err(err) => Err(format!("❌ 初始化 HTTP 客户端失败：{err}")),
                    }
                } else {
                    match mctx.manager_store.get_task(&task_id) {
                        Ok(Some(task)) => {
                            if let Some(choice) = task
                                .pending_question
                                .as_ref()
                                .and_then(|q| q.options.get(option_index))
                                .cloned()
                            {
                                let now = now_ms();
                                let _ = mctx.manager_store.set_pending_question(
                                    &task.task_id,
                                    None,
                                    Some(crate::im_gateway::ManagerTaskStatus::Running),
                                    now,
                                );
                                let _ = mctx.manager_store.append_task_event(
                                    &task.task_id,
                                    "user_decision",
                                    None,
                                    &choice,
                                    now,
                                );
                                let _ = crate::im_gateway::external_cli::request_managed_session_guide(
                                        &task.worker_session_key,
                                        format!("mgr-choice-{}", uuid_short()),
                                        format!("用户已做出决策选择：{choice}\n请基于该决定继续执行任务。"),
                                    )
                                    .await;
                                let fallback = format!(
                                    "✅ 已将决策「{choice}」转发给 Worker `{}`（{}）。",
                                    task.task_id, task.name
                                );
                                Ok((choice, fallback))
                            } else {
                                Err("❌ 该决策卡片选项已失效或不存在。".to_string())
                            }
                        }
                        Ok(None) => Err(format!("❌ 未找到 Worker 任务 `{task_id}`。")),
                        Err(err) => Err(format!("❌ 读取 Worker 任务失败：{err}")),
                    }
                }
            } else {
                Err("❌ 当前事件循环未启用 Agent Manager 上下文。".to_string())
            };
            match outcome {
                Ok(_) if client.channel_capabilities(&provider).compact() => {}
                Ok((choice, fallback)) => {
                    let (card_msg_id, orig_md) = existing_card_info
                        .unwrap_or_else(|| (None, format!("**Worker 决策 · `{task_id}`**")));
                    patch_choice_card_settled_or_reply(
                        &client,
                        &provider,
                        &event,
                        card_msg_id.as_deref(),
                        &orig_md,
                        &choice,
                        &fallback,
                        &message_log_store,
                    )
                    .await;
                }
                Err(reply) => {
                    send_agent_reply(&client, &provider, &event, &reply, &message_log_store).await;
                }
            }
            pending_completion.complete();
            continue;
        }

        if is_new_group_command {
            if !dedup_key.is_empty() {
                dedup.record(&dedup_key);
            }
            if let Err(error) = event_store.add(event.clone()) {
                error!(error = %error, "failed to store /new event");
            }
            handle_im_new_group_command(
                new_group_command.as_deref().unwrap_or_default(),
                &client,
                &provider,
                &event,
                &group_context_store,
                &message_log_store,
            )
            .await;
            pending_completion.complete();
            continue;
        }

        let matched_worker_anchor = if provider.is_manager_mode() {
            resolve_worker_anchor_for_event(options.manager_context.as_ref(), &provider.id, &event)
        } else {
            None
        };
        let mailbox_session_key = if should_route_to_primary_manager_session_with_store(
            &latest_provider_for_dm,
            &event,
            &group_context_store,
        ) {
            manager_primary_session_key(&latest_provider_for_dm, event.source.user_id.as_deref())
        } else {
            matched_worker_anchor
                .as_ref()
                .filter(|(anchor, _)| anchor.manager_session_key.contains(":group:"))
                .map(|(anchor, _)| anchor.manager_session_key.clone())
                .or_else(|| {
                    if crate::im_gateway::group_context::is_feishu_group_event(&event) {
                        group_dispatch_session_key_with_store(
                            &provider,
                            &event,
                            &group_context_store,
                        )
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| session_key_for_provider_event(&provider, &event))
        };
        // Bot/App anti-loop guard for Feishu group messages: never loop on bot/app messages.
        if crate::im_gateway::group_context::is_feishu_group_event(&event)
            && super::thread_auto_follow::is_bot_or_app_sender(&event, None)
        {
            if !dedup_key.is_empty() {
                dedup.record(&dedup_key);
            }
            super::thread_auto_follow::record_thread_auto_follow_log(
                &message_log_store,
                &provider.id,
                &event,
                super::thread_auto_follow::TRIGGER_THREAD_AUTO_IGNORED,
                "bot_or_app_sender",
            );
            pending_completion.complete();
            continue;
        }

        // If this is an unmentioned reply inside an active/busy Feishu group thread,
        // persist context and buffer into L1 debouncer instead of dropping via concurrent handler
        // so it will be merged & evaluated once the active Manager turn completes.
        if crate::im_gateway::group_context::is_feishu_group_event(&event)
            && session_mailboxes.is_active(&mailbox_session_key)
            && crate::im_gateway::group_context::feishu_thread_parts(&event).is_some()
            && event
                .message
                .as_ref()
                .is_some_and(|m| m.mentions.is_empty())
        {
            let _ = group_context_store.record_event(&event, "event");
            let l0 = super::thread_auto_follow::evaluate_l0_auto_follow(
                &provider,
                &event,
                None,
                &group_context_store,
                options
                    .manager_context
                    .as_ref()
                    .map(|mctx| mctx.manager_store.as_ref()),
                matched_worker_anchor.as_ref(),
                now_ms(),
            );
            match l0 {
                super::thread_auto_follow::L0FilterResult::Enqueue(candidate) => {
                    let debounce_ms = provider.effective_group_thread_auto_follow().debounce_ms;
                    thread_debouncer.enqueue(*candidate, debounce_ms, Instant::now());
                    if let Err(error) = event_store.add(event.clone()) {
                        error!(error = %error, "failed to store busy-buffered thread event");
                    }
                }
                super::thread_auto_follow::L0FilterResult::AddressedElsewhere { reason }
                | super::thread_auto_follow::L0FilterResult::DisabledByPolicy {
                    reason: reason @ "thread_muted",
                }
                | super::thread_auto_follow::L0FilterResult::DormantTtlExpired { reason }
                | super::thread_auto_follow::L0FilterResult::DropBotLoop { reason } => {
                    super::thread_auto_follow::record_thread_auto_follow_log(
                        &message_log_store,
                        &provider.id,
                        &event,
                        super::thread_auto_follow::TRIGGER_THREAD_AUTO_IGNORED,
                        reason,
                    );
                }
                _ => {}
            }
            if !dedup_key.is_empty() {
                dedup.record(&dedup_key);
            }
            pending_completion.complete();
            continue;
        }

        // If an explicit @mention arrives in a Feishu group thread while the session is busy,
        // cancel any stale pending passive debounce batch for this thread so it won't double-fire.
        if crate::im_gateway::group_context::is_feishu_group_event(&event)
            && session_mailboxes.is_active(&mailbox_session_key)
        {
            if let (Some(chat_id), Some((thread_id, _))) = (
                event.source.chat_id.as_deref(),
                crate::im_gateway::group_context::feishu_thread_parts(&event),
            ) {
                if event
                    .message
                    .as_ref()
                    .is_some_and(|m| !m.mentions.is_empty())
                {
                    let key = super::thread_auto_follow::ThreadAutoFollowKey::new(
                        provider.id.clone(),
                        chat_id,
                        thread_id,
                    );
                    let _ = thread_debouncer.flush_for_explicit_mention(&key);
                }
            }
        }

        let dispatch_result = session_mailboxes.dispatch_for_session(&mailbox_session_key, event);
        let Some(mut event) = dispatch_result.unrouted_event else {
            pending_completion.defer();
            if dispatch_result.delivered && !dedup_key.is_empty() {
                dedup.record(&dedup_key);
            }
            continue;
        };
        if !dedup_key.is_empty() {
            dedup.record(&dedup_key);
        }

        let is_group_event = crate::im_gateway::group_context::is_feishu_group_event(&event);
        let is_doc_comment_event = is_feishu_doc_comment_event(&event);
        let is_auto_dm_group_event = is_non_owner_dm_auto_group_event(&event);
        if is_group_event
            && !event
                .source
                .chat_id
                .as_deref()
                .is_some_and(|cid| group_context_store.is_non_owner_dm_group(&provider.id, cid))
        {
            handle_feishu_group_permission_check(
                &client,
                &provider,
                &event,
                &feishu_group_permission_store,
                &message_log_store,
                true,
            )
            .await;
        }
        if !is_auto_dm_group_event {
            expand_inbound(&client, &provider, &mut event).await;
        }
        info!(
            provider_id = %event.provider_id,
            event_id = %event.event_id,
            event_type = %event.event_type,
            message_type = ?event.message.as_ref().and_then(|m| m.raw_type.as_deref()),
            message_text_len = event.message.as_ref().map(|m| m.text.len()).unwrap_or(0),
            image_count = event.message.as_ref().map(|m| m.images.len()).unwrap_or(0),
            has_text = event.message.as_ref().is_some_and(|m| !m.text.trim().is_empty()),
            "received inbound event from owner"
        );

        let mut inbound_dispatch = if is_doc_comment_event {
            match prepare_feishu_doc_comment_dispatch(&client, &provider, &mut event).await {
                Some(dispatch) => {
                    info!(provider_id = %event.provider_id, event_id = %event.event_id, session_key = %dispatch.session_key, hydrated_text_len = dispatch.message_text.len(), "hydrated Feishu doc comment notice");
                    if let Err(error) = event_store.add(event.clone()) {
                        error!(error = %error, "failed to store Feishu doc comment event");
                    }
                    dispatch
                }
                None => {
                    pending_completion.complete();
                    continue;
                }
            }
        } else if is_group_event && is_auto_dm_group_event {
            if let Err(error) = event_store.add(event.clone()) {
                error!(error = %error, "failed to store auto-group routed non-owner DM event");
            }
            prepare_auto_group_inbound_dispatch(
                &latest_provider_for_dm,
                &event,
                &group_context_store,
            )
        } else if is_group_event {
            // Priority check: when a user replies or starts a thread under a Manager Worker's
            // Feishu progress card in a group, route to the Manager session with Priority Worker
            // Context instead of creating a detached thread/fork session (while keeping @Bot gate).
            if let Some((ref worker_anchor, ref worker_task)) = matched_worker_anchor {
                match prepare_group_worker_anchor_dispatch(
                    &client,
                    &provider,
                    &event,
                    &group_context_store,
                    &agent_session_manager,
                    worker_anchor,
                    worker_task,
                )
                .await
                {
                    GroupInboundDispatch::Dispatch(dispatch) => *dispatch,
                    GroupInboundDispatch::Ambient => {
                        if let Err(error) = event_store.add(event.clone()) {
                            error!(error = %error, "failed to store ambient worker-thread group event");
                        }
                        let l0 = super::thread_auto_follow::evaluate_l0_auto_follow(
                            &provider,
                            &event,
                            None,
                            &group_context_store,
                            options
                                .manager_context
                                .as_ref()
                                .map(|mctx| mctx.manager_store.as_ref()),
                            matched_worker_anchor.as_ref(),
                            now_ms(),
                        );
                        match l0 {
                            super::thread_auto_follow::L0FilterResult::Enqueue(candidate) => {
                                let debounce_ms =
                                    provider.effective_group_thread_auto_follow().debounce_ms;
                                thread_debouncer.enqueue(*candidate, debounce_ms, Instant::now());
                            }
                            super::thread_auto_follow::L0FilterResult::AddressedElsewhere {
                                reason,
                            }
                            | super::thread_auto_follow::L0FilterResult::DisabledByPolicy {
                                reason: reason @ "thread_muted",
                            }
                            | super::thread_auto_follow::L0FilterResult::DormantTtlExpired {
                                reason,
                            }
                            | super::thread_auto_follow::L0FilterResult::DropBotLoop { reason } => {
                                super::thread_auto_follow::record_thread_auto_follow_log(
                                    &message_log_store,
                                    &provider.id,
                                    &event,
                                    super::thread_auto_follow::TRIGGER_THREAD_AUTO_IGNORED,
                                    reason,
                                );
                            }
                            _ => {}
                        }
                        pending_completion.complete();
                        continue;
                    }
                    GroupInboundDispatch::AddressedElsewhere => {
                        pending_completion.complete();
                        continue;
                    }
                }
            } else {
                let group_session_key =
                    group_dispatch_session_key_with_store(&provider, &event, &group_context_store);
                let session_busy = group_session_key
                    .as_deref()
                    .is_some_and(|key| agent_session_manager.is_session_active(key));
                match prepare_group_inbound_dispatch(
                    &client,
                    &provider,
                    &event,
                    &group_context_store,
                    session_busy,
                )
                .await
                {
                    Ok(GroupInboundDispatch::Dispatch(dispatch)) => *dispatch,
                    Ok(GroupInboundDispatch::Ambient) => {
                        if let Err(error) = event_store.add(event.clone()) {
                            error!(error = %error, "failed to store ambient group event");
                        }
                        let l0 = super::thread_auto_follow::evaluate_l0_auto_follow(
                            &provider,
                            &event,
                            None,
                            &group_context_store,
                            options
                                .manager_context
                                .as_ref()
                                .map(|mctx| mctx.manager_store.as_ref()),
                            None,
                            now_ms(),
                        );
                        match l0 {
                            super::thread_auto_follow::L0FilterResult::Enqueue(candidate) => {
                                let debounce_ms =
                                    provider.effective_group_thread_auto_follow().debounce_ms;
                                thread_debouncer.enqueue(*candidate, debounce_ms, Instant::now());
                            }
                            super::thread_auto_follow::L0FilterResult::AddressedElsewhere {
                                reason,
                            }
                            | super::thread_auto_follow::L0FilterResult::DisabledByPolicy {
                                reason: reason @ "thread_muted",
                            }
                            | super::thread_auto_follow::L0FilterResult::DormantTtlExpired {
                                reason,
                            }
                            | super::thread_auto_follow::L0FilterResult::DropBotLoop { reason } => {
                                super::thread_auto_follow::record_thread_auto_follow_log(
                                    &message_log_store,
                                    &provider.id,
                                    &event,
                                    super::thread_auto_follow::TRIGGER_THREAD_AUTO_IGNORED,
                                    reason,
                                );
                            }
                            super::thread_auto_follow::L0FilterResult::NotParticipating {
                                reason,
                            }
                            | super::thread_auto_follow::L0FilterResult::DisabledByPolicy {
                                reason,
                            } => {
                                debug!(
                                    provider_id = %provider.id,
                                    reason,
                                    "group ambient message skipped by thread auto-follow L0"
                                );
                                let log = ImMessageLog {
                                    id: uuid_short(),
                                    provider_id: event.provider_id.clone(),
                                    direction: MessageDirection::Inbound,
                                    status: MessageStatus::Success,
                                    timestamp: now_ms(),
                                    target_id: event.source.chat_id.clone(),
                                    target_name: None,
                                    message_id: event.source.message_id.clone(),
                                    msg_type: event
                                        .message
                                        .as_ref()
                                        .and_then(|m| m.raw_type.clone()),
                                    content_preview: event
                                        .message
                                        .as_ref()
                                        .map(inbound_message_preview),
                                    content: event
                                        .message
                                        .as_ref()
                                        .map(|message| message.text.clone()),
                                    trigger: Some("group_context".to_string()),
                                    error: None,
                                    sender_open_id: event.source.user_id.clone(),
                                    event_id: Some(event.event_id.clone()),
                                    reaction_added: None,
                                };
                                let _ = message_log_store.add(log);
                            }
                        }
                        pending_completion.complete();
                        continue;
                    }
                    Ok(GroupInboundDispatch::AddressedElsewhere) => {
                        pending_completion.complete();
                        continue;
                    }
                    Err(error) => {
                        if let Err(store_error) = event_store.add(event.clone()) {
                            error!(error = %store_error, "failed to store rejected group trigger");
                        }
                        error!(
                            provider_id = %event.provider_id,
                            event_id = %event.event_id,
                            error = %error,
                            "failed to prepare Feishu group agent turn"
                        );
                        send_agent_reply_and_capture_auto_thread(
                            &client,
                            &provider,
                            &event,
                            &format!("无法准备本次群聊上下文：{error}"),
                            &message_log_store,
                            &group_context_store,
                            None,
                        )
                        .await;
                        pending_completion.complete();
                        continue;
                    }
                }
            }
        } else {
            if let Err(error) = event_store.add(event.clone()) {
                error!(error = %error, "failed to store event");
            }
            prepare_p2p_dispatch(
                &client,
                &provider,
                &event,
                &message_log_store,
                options.manager_context.as_ref(),
                matched_worker_anchor.as_ref(),
            )
            .await
        };
        if inbound_dispatch.priority_worker_task_id.is_none() && provider.is_manager_mode() {
            if let Some(mctx) = options.manager_context.as_ref() {
                let current_group_chat_id = is_group_event.then(|| {
                    event
                        .source
                        .chat_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                });
                let matched_ids: Vec<String> =
                    extract_worker_task_ids_from_text(&inbound_dispatch.message_text)
                        .into_iter()
                        .filter(|tid| {
                            mctx.manager_store
                                .get_task(tid)
                                .ok()
                                .flatten()
                                .is_some_and(|t| {
                                    if t.provider_id != provider.id {
                                        return false;
                                    }
                                    let owner_group_allowed =
                                        !crate::im_gateway::owner_auth::is_non_owner_group_event(
                                            &provider, &event,
                                        );
                                    match current_group_chat_id {
                                        Some(Some(cid)) => {
                                            manager::manager_task_belongs_to_group_chat(&t, cid)
                                                || (owner_group_allowed
                                                    && t.im_receive_id_type.as_deref()
                                                        == Some("chat_id")
                                                    && t.im_receive_id.as_deref().map(str::trim)
                                                        == Some(cid))
                                        }
                                        Some(None) => false,
                                        None => true,
                                    }
                                })
                        })
                        .collect();
                if matched_ids.len() == 1 {
                    inbound_dispatch.priority_worker_task_id = matched_ids.into_iter().next();
                }
            }
        }
        if is_group_event
            && !should_route_to_primary_manager_session_with_store(
                &provider,
                &event,
                &group_context_store,
            )
        {
            inbound_dispatch.session_key = apply_group_session_key_scope_prefix_with_store(
                &provider,
                &event,
                Some(&group_context_store),
                inbound_dispatch.session_key,
            );
        }

        if is_group_event {
            if let Err(error) = event_store.add(event.clone()) {
                error!(error = %error, "failed to store accepted group event");
            }
            if let (Some(chat_id), Some((thread_id, _))) = (
                event.source.chat_id.as_deref(),
                crate::im_gateway::group_context::feishu_thread_parts(&event),
            ) {
                let key = super::thread_auto_follow::ThreadAutoFollowKey::new(
                    provider.id.clone(),
                    chat_id,
                    thread_id,
                );
                if let Some(flushed) = thread_debouncer.flush_for_explicit_mention(&key) {
                    if inbound_dispatch.direct_reply.is_none()
                        && !inbound_dispatch.message_text.trim_start().starts_with('/')
                    {
                        if let Some(prefix) =
                            super::thread_auto_follow::format_flushed_debounce_context_prefix(
                                &provider, &flushed,
                            )
                        {
                            inbound_dispatch.message_text =
                                format!("{prefix}\n{}", inbound_dispatch.message_text);
                        }
                    }
                }
                let latest_seq = group_context_store
                    .latest_thread_message_seq(&provider.id, chat_id, thread_id)
                    .ok();
                let _ = group_context_store.touch_feishu_thread_bot_active(
                    &provider.id,
                    chat_id,
                    thread_id,
                    now_ms(),
                    latest_seq,
                );
            }
        }

        prepend_referenced_attachments(&mut event, &inbound_dispatch);

        acknowledge_and_log_inbound_event(&client, &provider, &event, &message_log_store).await;
        if !inbound_dispatch.attachment_notices.is_empty() {
            let notice = attachment_notice_message(&inbound_dispatch.attachment_notices);
            send_agent_reply_and_capture_auto_thread(
                &client,
                &provider,
                &event,
                &notice,
                &message_log_store,
                &group_context_store,
                Some(&inbound_dispatch.session_key),
            )
            .await;
        }
        if let Some(reply) = inbound_dispatch.direct_reply.as_deref() {
            send_agent_reply_and_capture_auto_thread(
                &client,
                &provider,
                &event,
                reply,
                &message_log_store,
                &group_context_store,
                Some(&inbound_dispatch.session_key),
            )
            .await;
            if let Some(turn_id) = inbound_dispatch.group_turn_id.as_deref() {
                if let Err(error) = group_context_store.mark_turn_completed(turn_id, now_ms()) {
                    warn!(turn_id = %turn_id, error = %error, "failed to complete unavailable quoted-message turn");
                }
            }
            pending_completion.complete();
            continue;
        }

        // --- Route matching & action execution ---
        let routes = route_store.list();
        // Group Agent semantics are deliberately deterministic: ambient
        // messages have already returned above, while triggers and slash
        // commands must use the same Agent command path as direct messages.
        // Legacy regex/script routes remain a p2p/event automation feature.
        let matches = if is_group_event {
            Vec::new()
        } else {
            ImEventRouter::match_routes(&event, &routes)
        };
        if !is_group_event
            && !is_doc_comment_event
            && provider.is_manager_mode()
            && inbound_dispatch.priority_worker_task_id.is_none()
            && matched_worker_anchor.is_none()
            && matches
                .first()
                .is_none_or(|m| matches!(m.route.action, ImRouteAction::AgentChat { .. }))
            && agent_config_store.load().enabled
        {
            if let Some(context) = options.manager_context.as_ref() {
                if plugin_reply::handle_private(
                    &context.data_dir,
                    &client,
                    &provider,
                    &event,
                    &inbound_dispatch.session_key,
                    &message_log_store,
                )
                .await
                {
                    pending_completion.complete();
                    continue;
                }
            }
        }
        if matches.is_empty() {
            // No route matched — try default agent chat if agent is enabled
            let agent_config = agent_config_store.load();
            if agent_config.enabled {
                if let Some(ref msg) = event.message {
                    if !msg.text.trim().is_empty()
                        || !msg.images.is_empty()
                        || !msg.files.is_empty()
                        || !inbound_dispatch.message_text.trim().is_empty()
                    {
                        let session_key = inbound_dispatch.session_key.clone();
                        let agent_message = inbound_dispatch.message_text.clone();
                        let effective_agent_config =
                            effective_agent_config_for_provider(&agent_config, &provider);
                        let busy_default_mode = busy_default_mode_for_agent_config(
                            &effective_agent_config,
                            &external_cli_config_store.load(),
                            Some(provider.id.as_str()),
                        );

                        if feishu_ux::handle_manager_quick_list_command(
                            agent_message.trim(),
                            &client,
                            &provider,
                            &event,
                            options.manager_context.as_ref(),
                            &schedule_store,
                            &message_log_store,
                        )
                        .await
                        {
                            pending_completion.complete();
                            continue;
                        }

                        if super::thread_auto_follow::handle_thread_auto_follow_command(
                            agent_message.trim(),
                            &client,
                            &provider,
                            &event,
                            &session_key,
                            &group_context_store,
                            &message_log_store,
                            &mut thread_debouncer,
                        )
                        .await
                        {
                            pending_completion.complete();
                            continue;
                        }

                        // ── Owner in-thread takeover: promote active/pending non-owner approvals ──
                        let session_active = agent_session_manager.is_session_active(&session_key);
                        if owner_approval::handle_owner_in_thread_takeover_if_applicable(
                            &provider,
                            &provider_store,
                            &event,
                            &session_key,
                            &agent_message,
                            session_active,
                            options.owner_approval.as_ref(),
                        )
                        .await
                        {
                            if let Some(turn_id) = inbound_dispatch.group_turn_id.as_deref() {
                                let _ = group_context_store.mark_turn_completed(turn_id, now_ms());
                            }
                            pending_completion.complete();
                            continue;
                        }

                        // ── Guide/Queue mode: check if session is busy ──
                        if session_active {
                            handle_busy_message(
                                &agent_message,
                                &session_key,
                                BusyMessageContext {
                                    queue_manager: &queue_manager,
                                    client: &client,
                                    provider: &provider,
                                    event: &event,
                                    message_log_store: &message_log_store,
                                    agent_session_manager: &agent_session_manager,
                                    progress_registry: &progress_registry,
                                    external_cli_config_store: &external_cli_config_store,
                                    agent_config: &effective_agent_config,
                                    group_context_store: &group_context_store,
                                    group_turn_id: inbound_dispatch.group_turn_id.as_deref(),
                                    default_mode: busy_default_mode,
                                    status_context: status_context_from_agent_config(
                                        &effective_agent_config,
                                    ),
                                    default_work_dir: group_context_store
                                        .work_dir_by_session(&session_key)
                                        .ok()
                                        .flatten()
                                        .map(|path| path.display().to_string())
                                        .or_else(|| {
                                            Some(
                                                effective_agent_config
                                                    .resolve_work_dir()
                                                    .display()
                                                    .to_string(),
                                            )
                                        }),
                                },
                            )
                            .await;
                            pending_completion.complete();
                            continue;
                        }

                        if handle_idle_im_command(
                            &agent_message,
                            &session_key,
                            &effective_agent_config,
                            IdleImCommandContext {
                                client: &client,
                                provider: &provider,
                                provider_store: &provider_store,
                                group_context_store: &group_context_store,
                                external_cli_config_store: &external_cli_config_store,
                                event: &event,
                                message_log_store: &message_log_store,
                                agent_session_manager: &agent_session_manager,
                                queue_manager: &queue_manager,
                            },
                        )
                        .await
                        {
                            maybe_revoke_owner_session_grants_for_command(
                                options.owner_approval.as_ref(),
                                &provider.id,
                                &event,
                                &session_key,
                                &agent_message,
                            );
                            external_runner::finalize_current_feishu_thread_binding(
                                &group_context_store,
                                &provider.id,
                                &event,
                                "ready",
                            );
                            pending_completion.complete();
                            continue;
                        }

                        let runner_id = group_context_store
                            .runner_id_by_session(&session_key)
                            .ok()
                            .flatten()
                            .or_else(|| {
                                effective_agent_config
                                    .runner
                                    .as_ref()
                                    .and_then(|runner| runner.custom_runner_id())
                                    .map(ToString::to_string)
                            });
                        let (images, files) =
                            resolve_initial_external_cli_attachments(&client, &provider, &event)
                                .await;
                        pending_completion.defer();
                        spawn_external_cli_agent_chat(
                            &mut session_mailboxes,
                            ExternalCliChatTaskContext {
                                client: client.clone(),
                                provider: provider.clone(),
                                provider_store: Arc::clone(&provider_store),
                                event: event.clone(),
                                message_log_store: Arc::clone(&message_log_store),
                                agent_config_store: Arc::clone(&agent_config_store),
                                external_cli_config_store: Arc::clone(&external_cli_config_store),
                                agent_session_manager: Arc::clone(&agent_session_manager),
                                queue_manager: Arc::clone(&queue_manager),
                                progress_registry: Arc::clone(&progress_registry),
                                event_store: Arc::clone(&event_store),
                                group_context_store: Arc::clone(&group_context_store),
                                manager_context: options.manager_context.clone(),
                                owner_approval: options.owner_approval.clone(),
                            },
                            ExternalCliChatInput {
                                message_text: agent_message,
                                images,
                                files,
                                session_key: session_key.clone(),
                                adapter_override: None,
                                instructions_override: None,
                                delivery_override: None,
                                runner_id_override: runner_id.clone(),
                                runner_selected: runner_id.is_some(),
                                group_turn_id: inbound_dispatch.group_turn_id.clone(),
                                reset_group_context: inbound_dispatch.reset_group_context,
                                thread_anchor_message_id: inbound_dispatch
                                    .thread_anchor_message_id
                                    .clone(),
                                thread_fallback_message: inbound_dispatch
                                    .thread_fallback_message
                                    .clone(),
                                priority_worker_task_id: inbound_dispatch
                                    .priority_worker_task_id
                                    .clone(),
                                suppress_reactions: false,
                                passive_auto_follow: false,
                            },
                        );
                        continue;
                    }
                }
            } else if let Some(turn_id) = inbound_dispatch.group_turn_id.as_deref() {
                if let Err(error) =
                    group_context_store.release_turn(turn_id, "IM Agent is disabled", now_ms())
                {
                    warn!(turn_id = %turn_id, error = %error, "failed to release undispatched group turn");
                }
            }
            pending_completion.complete();
            continue;
        }

        // Execute first matched route
        let route_match = &matches[0];
        info!(
            route_id = %route_match.route.id,
            route_name = %route_match.route.name,
            "executing matched route action"
        );

        match &route_match.route.action {
            ImRouteAction::RunScriptAndReply { .. } => {
                // Script execution (existing logic, kept as-is for this route type)
                info!(route_id = %route_match.route.id, "RunScriptAndReply action matched (execution handled by task executor)");
            }
            ImRouteAction::AgentChat { .. } => {
                let raw_message_text = route_match.message_text.as_deref().unwrap_or("");
                let Some(message_text) = resolve_route_agent_message_text(
                    is_group_event,
                    &provider,
                    &event,
                    &inbound_dispatch,
                    raw_message_text,
                ) else {
                    pending_completion.complete();
                    continue;
                };
                let session_key = inbound_dispatch.session_key.clone();
                let agent_config =
                    effective_agent_config_for_provider(&agent_config_store.load(), &provider);
                let busy_default_mode = busy_default_mode_for_agent_config(
                    &agent_config,
                    &external_cli_config_store.load(),
                    Some(provider.id.as_str()),
                );

                if feishu_ux::handle_manager_quick_list_command(
                    message_text.trim(),
                    &client,
                    &provider,
                    &event,
                    options.manager_context.as_ref(),
                    &schedule_store,
                    &message_log_store,
                )
                .await
                {
                    pending_completion.complete();
                    continue;
                }

                // ── Owner in-thread takeover: promote active/pending non-owner approvals ──
                let session_active = agent_session_manager.is_session_active(&session_key);
                if owner_approval::handle_owner_in_thread_takeover_if_applicable(
                    &provider,
                    &provider_store,
                    &event,
                    &session_key,
                    &message_text,
                    session_active,
                    options.owner_approval.as_ref(),
                )
                .await
                {
                    if let Some(turn_id) = inbound_dispatch.group_turn_id.as_deref() {
                        let _ = group_context_store.mark_turn_completed(turn_id, now_ms());
                    }
                    pending_completion.complete();
                    continue;
                }

                // ── Guide/Queue mode: check if session is busy ──
                if session_active {
                    handle_busy_message(
                        &message_text,
                        &session_key,
                        BusyMessageContext {
                            queue_manager: &queue_manager,
                            client: &client,
                            provider: &provider,
                            event: &event,
                            message_log_store: &message_log_store,
                            agent_session_manager: &agent_session_manager,
                            progress_registry: &progress_registry,
                            external_cli_config_store: &external_cli_config_store,
                            agent_config: &agent_config,
                            group_context_store: &group_context_store,
                            group_turn_id: inbound_dispatch.group_turn_id.as_deref(),
                            default_mode: busy_default_mode,
                            status_context: status_context_from_agent_config(&agent_config),
                            default_work_dir: group_context_store
                                .work_dir_by_session(&session_key)
                                .ok()
                                .flatten()
                                .map(|path| path.display().to_string())
                                .or_else(|| {
                                    Some(agent_config.resolve_work_dir().display().to_string())
                                }),
                        },
                    )
                    .await;
                    pending_completion.complete();
                    continue;
                }

                if handle_idle_im_command(
                    &message_text,
                    &session_key,
                    &agent_config,
                    IdleImCommandContext {
                        client: &client,
                        provider: &provider,
                        provider_store: &provider_store,
                        group_context_store: &group_context_store,
                        external_cli_config_store: &external_cli_config_store,
                        event: &event,
                        message_log_store: &message_log_store,
                        agent_session_manager: &agent_session_manager,
                        queue_manager: &queue_manager,
                    },
                )
                .await
                {
                    maybe_revoke_owner_session_grants_for_command(
                        options.owner_approval.as_ref(),
                        &provider.id,
                        &event,
                        &session_key,
                        &message_text,
                    );
                    external_runner::finalize_current_feishu_thread_binding(
                        &group_context_store,
                        &provider.id,
                        &event,
                        "ready",
                    );
                    pending_completion.complete();
                    continue;
                }

                let runner_id = group_context_store
                    .runner_id_by_session(&session_key)
                    .ok()
                    .flatten()
                    .or_else(|| {
                        agent_config
                            .runner
                            .as_ref()
                            .and_then(|runner| runner.custom_runner_id())
                            .map(ToString::to_string)
                    });
                let (images, files) =
                    resolve_initial_external_cli_attachments(&client, &provider, &event).await;
                pending_completion.defer();
                spawn_external_cli_agent_chat(
                    &mut session_mailboxes,
                    ExternalCliChatTaskContext {
                        client: client.clone(),
                        provider: provider.clone(),
                        provider_store: Arc::clone(&provider_store),
                        event: event.clone(),
                        message_log_store: Arc::clone(&message_log_store),
                        agent_config_store: Arc::clone(&agent_config_store),
                        external_cli_config_store: Arc::clone(&external_cli_config_store),
                        agent_session_manager: Arc::clone(&agent_session_manager),
                        queue_manager: Arc::clone(&queue_manager),
                        progress_registry: Arc::clone(&progress_registry),
                        event_store: Arc::clone(&event_store),
                        group_context_store: Arc::clone(&group_context_store),
                        manager_context: options.manager_context.clone(),
                        owner_approval: options.owner_approval.clone(),
                    },
                    ExternalCliChatInput {
                        message_text,
                        images,
                        files,
                        session_key: session_key.clone(),
                        adapter_override: None,
                        instructions_override: None,
                        delivery_override: None,
                        runner_id_override: runner_id.clone(),
                        runner_selected: runner_id.is_some(),
                        group_turn_id: inbound_dispatch.group_turn_id.clone(),
                        reset_group_context: inbound_dispatch.reset_group_context,
                        thread_anchor_message_id: inbound_dispatch.thread_anchor_message_id.clone(),
                        thread_fallback_message: inbound_dispatch.thread_fallback_message.clone(),
                        priority_worker_task_id: inbound_dispatch.priority_worker_task_id.clone(),
                        suppress_reactions: false,
                        passive_auto_follow: false,
                    },
                );
                continue;
            }
            ImRouteAction::ExternalCliAgentChat {
                adapter,
                instructions,
                delivery_mode,
                ..
            } => {
                let raw_message_text = route_match.message_text.as_deref().unwrap_or("");
                let Some(message_text) = resolve_route_agent_message_text(
                    is_group_event,
                    &provider,
                    &event,
                    &inbound_dispatch,
                    raw_message_text,
                ) else {
                    pending_completion.complete();
                    continue;
                };
                let session_key = inbound_dispatch.session_key.clone();

                if matches!(message_text.trim(), "/q" | "/pwd")
                    || parse_im_runner_command(&message_text).is_some()
                {
                    let agent_config =
                        effective_agent_config_for_provider(&agent_config_store.load(), &provider);
                    if handle_idle_im_command(
                        &message_text,
                        &session_key,
                        &agent_config,
                        IdleImCommandContext {
                            client: &client,
                            provider: &provider,
                            provider_store: &provider_store,
                            group_context_store: &group_context_store,
                            external_cli_config_store: &external_cli_config_store,
                            event: &event,
                            message_log_store: &message_log_store,
                            agent_session_manager: &agent_session_manager,
                            queue_manager: &queue_manager,
                        },
                    )
                    .await
                    {
                        external_runner::finalize_current_feishu_thread_binding(
                            &group_context_store,
                            &provider.id,
                            &event,
                            "ready",
                        );
                        pending_completion.complete();
                        continue;
                    }
                }

                let (images, files) =
                    resolve_initial_external_cli_attachments(&client, &provider, &event).await;
                pending_completion.defer();
                spawn_external_cli_agent_chat(
                    &mut session_mailboxes,
                    ExternalCliChatTaskContext {
                        client: client.clone(),
                        provider: provider.clone(),
                        provider_store: Arc::clone(&provider_store),
                        event: event.clone(),
                        message_log_store: Arc::clone(&message_log_store),
                        agent_config_store: Arc::clone(&agent_config_store),
                        external_cli_config_store: Arc::clone(&external_cli_config_store),
                        agent_session_manager: Arc::clone(&agent_session_manager),
                        queue_manager: Arc::clone(&queue_manager),
                        progress_registry: Arc::clone(&progress_registry),
                        event_store: Arc::clone(&event_store),
                        group_context_store: Arc::clone(&group_context_store),
                        manager_context: options.manager_context.clone(),
                        owner_approval: options.owner_approval.clone(),
                    },
                    ExternalCliChatInput {
                        message_text,
                        images,
                        files,
                        session_key: session_key.clone(),
                        adapter_override: adapter.clone(),
                        instructions_override: instructions.clone(),
                        delivery_override: *delivery_mode,
                        runner_id_override: None,
                        runner_selected: false,
                        group_turn_id: inbound_dispatch.group_turn_id.clone(),
                        reset_group_context: inbound_dispatch.reset_group_context,
                        thread_anchor_message_id: inbound_dispatch.thread_anchor_message_id.clone(),
                        thread_fallback_message: inbound_dispatch.thread_fallback_message.clone(),
                        priority_worker_task_id: inbound_dispatch.priority_worker_task_id.clone(),
                        suppress_reactions: false,
                        passive_auto_follow: false,
                    },
                );
            }
        }
        pending_completion.complete();
    }

    if let Err(error) = group_context_store.release_feishu_thread_recovery_claims(
        &provider.id,
        &recovery_owner,
        now_ms(),
    ) {
        warn!(provider_id = %provider.id, error = %error, "failed to release Feishu topic recovery claims on event-loop exit");
    }
    info!(
        provider_id = %provider.id,
        "event processing loop ended"
    );
}

async fn feishu_new_group_command_text(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
) -> Option<String> {
    if provider.provider_type != ImProviderType::Feishu {
        return None;
    }
    let message = event.message.as_ref()?;
    if !crate::im_gateway::group_context::is_feishu_group_event(event) {
        return parse_im_new_group_command(&message.text)
            .is_some()
            .then(|| message.text.trim().to_string());
    }
    let bot_identity = if message.mentions.is_empty() {
        None
    } else {
        client.feishu()?.fetch_bot_identity(provider).await.ok()
    };
    match crate::im_gateway::group_context::classify_group_message(
        message,
        bot_identity.as_ref(),
        false,
    ) {
        crate::im_gateway::group_context::GroupMessageDisposition::SystemCommand {
            command,
            ..
        } if parse_im_new_group_command(&command).is_some() => Some(command),
        _ => None,
    }
}

fn event_dedup_key(event: &ImEvent) -> &str {
    if event.event_type == crate::im_gateway::feishu::MESSAGE_REACTION_CREATED_EVENT_TYPE
        || event.event_type == crate::im_gateway::feishu::BOT_MENU_EVENT_TYPE
    {
        return &event.event_id;
    }
    event
        .source
        .message_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .unwrap_or(&event.event_id)
}

fn recover_session_completion(
    session_mailboxes: &mut SessionMailboxRegistry,
    dedup: &mut EventDedup,
    recovered_session_events: &mut VecDeque<ImEvent>,
    completion: SessionTaskCompletion,
) {
    for event in session_mailboxes.finish(completion) {
        let dedup_key = event_dedup_key(&event).to_string();
        if !dedup_key.is_empty() {
            dedup.remove(&dedup_key);
        }
        recovered_session_events.push_back(event);
    }
}

fn recover_pending_feishu_thread_events(
    provider_id: &str,
    group_context_store: &ImGroupContextStore,
    recovery_owner: &str,
) -> Result<VecDeque<ImEvent>, String> {
    let events = group_context_store
        .claim_pending_feishu_thread_bindings(provider_id, recovery_owner, now_ms())?
        .into_iter()
        .map(|binding| {
            if let Some(event_json) = binding.initial_event_json.as_deref() {
                if let Ok(event) = serde_json::from_str::<ImEvent>(event_json) {
                    return event;
                }
            }
            ImEvent {
                event_id: format!("recovered:{}", binding.trigger_message_id),
                provider_id: binding.provider_id,
                provider_type: ImProviderType::Feishu,
                event_type: "message.recovered".to_string(),
                source: crate::im_gateway::types::ImEventSource {
                    chat_id: Some(binding.chat_id),
                    chat_type: Some("group".to_string()),
                    user_id: None,
                    user_name: None,
                    sender_type: Some("user".to_string()),
                    message_id: Some(binding.trigger_message_id),
                },
                message: Some(crate::im_gateway::types::ImEventMessage {
                    text: binding.initial_message,
                    mentions: Vec::new(),
                    images: Vec::new(),
                    files: Vec::new(),
                    reply_to: None,
                    raw_type: Some("text".to_string()),
                    raw_content: None,
                    create_time: None,
                    update_time: None,
                    root_id: Some(binding.root_message_id.clone()),
                    parent_id: Some(binding.root_message_id),
                    thread_id: Some(binding.feishu_thread_id),
                    doc_comment: None,
                }),
                received_at: now_ms(),
                raw_digest: Some("startup_recovery".to_string()),
            }
        })
        .collect::<VecDeque<_>>();
    Ok(events)
}

pub(super) async fn acknowledge_and_log_inbound_event(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    message_log_store: &Arc<ImMessageLogStore>,
) {
    let mut reaction_added = None;
    if is_feishu_doc_comment_event(event) {
        if let (Some(feishu), Some(doc_ctx)) = (
            client.feishu(),
            event.message.as_ref().and_then(|m| m.doc_comment.as_ref()),
        ) {
            if let Some(reply_id) = doc_ctx
                .reply_id
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                match feishu
                    .update_drive_comment_reply_reaction(
                        provider,
                        &doc_ctx.file_token,
                        &doc_ctx.file_type,
                        reply_id,
                        "add",
                        "OK",
                    )
                    .await
                {
                    Ok(()) => reaction_added = Some(true),
                    Err(error) => {
                        debug!(error = %error, "failed to add OK reaction to Feishu doc comment");
                        reaction_added = Some(false);
                    }
                }
            }
        }
    } else if event.event_type != crate::im_gateway::feishu::MESSAGE_REACTION_CREATED_EVENT_TYPE
        && event.event_type != crate::im_gateway::feishu::BOT_MENU_EVENT_TYPE
    {
        if let Some(ref message_id) = event.source.message_id {
            match client.add_reaction(provider, message_id, "OK").await {
                Ok(true) => {
                    info!(message_id = %message_id, "added OK reaction to message");
                    reaction_added = Some(true);
                }
                Ok(false) => {
                    reaction_added = None;
                }
                Err(error) => {
                    error!(message_id = %message_id, error = %error, "failed to add OK reaction");
                    reaction_added = Some(false);
                }
            }
        }
    }

    let log = ImMessageLog {
        id: uuid_short(),
        provider_id: event.provider_id.clone(),
        direction: MessageDirection::Inbound,
        status: MessageStatus::Success,
        timestamp: now_ms(),
        target_id: None,
        target_name: None,
        message_id: event.source.message_id.clone(),
        msg_type: event
            .message
            .as_ref()
            .and_then(|message| message.raw_type.clone()),
        content_preview: event.message.as_ref().map(inbound_message_preview),
        content: event.message.as_ref().map(|message| message.text.clone()),
        trigger: Some("websocket".to_string()),
        error: None,
        sender_open_id: event.source.user_id.clone(),
        event_id: Some(event.event_id.clone()),
        reaction_added,
    };
    if let Err(error) = message_log_store.add(log) {
        error!(error = %error, "failed to store inbound message log");
    }
}

// ---------------------------------------------------------------------------

struct ExternalCliChatContext<'a> {
    rx: &'a mut mpsc::UnboundedReceiver<ImEvent>,
    client: &'a ImProviderClient,
    provider: &'a ImProviderConfig,
    provider_store: &'a Arc<ImProviderStore>,
    event: &'a ImEvent,
    message_log_store: &'a Arc<ImMessageLogStore>,
    agent_config_store: &'a Arc<ImAgentConfigStore>,
    external_cli_config_store: &'a Arc<crate::im_gateway::external_cli::ExternalCliConfigStore>,
    agent_session_manager: &'a Arc<ImAgentSessionManager>,
    queue_manager: &'a Arc<SessionQueueManager>,
    progress_registry: &'a Arc<ImAgentProgressRegistry>,
    event_store: &'a Arc<ImEventStore>,
    group_context_store: &'a Arc<ImGroupContextStore>,
    manager_context: Option<&'a EventLoopManagerContext>,
    owner_approval: Option<&'a Arc<crate::im_gateway::OwnerApprovalCoordinator>>,
}

struct ExternalCliChatInput {
    message_text: String,
    images: Vec<crate::im_gateway::external_cli::ExternalCliImageInput>,
    files: Vec<crate::im_gateway::external_cli::ExternalCliFileInput>,
    session_key: String,
    adapter_override: Option<String>,
    instructions_override: Option<String>,
    delivery_override: Option<crate::im_gateway::external_cli::ExternalCliDeliveryMode>,
    runner_id_override: Option<String>,
    runner_selected: bool,
    group_turn_id: Option<String>,
    reset_group_context: bool,
    thread_anchor_message_id: Option<String>,
    thread_fallback_message: Option<String>,
    priority_worker_task_id: Option<String>,
    suppress_reactions: bool,
    passive_auto_follow: bool,
}

async fn resolve_initial_external_cli_attachments(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
) -> (
    Vec<crate::im_gateway::external_cli::ExternalCliImageInput>,
    Vec<crate::im_gateway::external_cli::ExternalCliFileInput>,
) {
    // Weixin often emits the caption and media as adjacent events. Register the
    // session mailbox before doing any CDN I/O so the companion event can be
    // collected while the first attachment is downloading/decrypting.
    if provider.provider_type == ImProviderType::Weixin {
        return (Vec::new(), Vec::new());
    }
    let Some(message) = event.message.as_ref() else {
        return (Vec::new(), Vec::new());
    };
    let (images, files) = tokio::join!(
        resolve_event_images(client, provider, event, &message.images),
        resolve_event_files(client, provider, event, &message.files),
    );
    (external_cli_images_from_chat_images(images), files)
}

pub(super) struct PreparedInboundDispatch {
    pub(super) message_text: String,
    pub(super) session_key: String,
    pub(super) group_turn_id: Option<String>,
    pub(super) reset_group_context: bool,
    pub(super) direct_reply: Option<String>,
    pub(super) thread_anchor_message_id: Option<String>,
    pub(super) thread_fallback_message: Option<String>,
    pub(super) referenced_images: Vec<ImImageAttachment>,
    pub(super) referenced_files: Vec<ImFileAttachment>,
    pub(super) attachment_notices: Vec<String>,
    pub(super) priority_worker_task_id: Option<String>,
}

pub(super) fn prepend_referenced_attachments(
    event: &mut ImEvent,
    dispatch: &PreparedInboundDispatch,
) {
    if dispatch.referenced_images.is_empty() && dispatch.referenced_files.is_empty() {
        return;
    }
    let Some(message) = event.message.as_mut() else {
        return;
    };
    let mut images = dispatch.referenced_images.clone();
    images.append(&mut message.images);
    message.images = images;
    let mut files = dispatch.referenced_files.clone();
    files.append(&mut message.files);
    message.files = files;
}

fn referenced_attachment_prompt_note(image_count: usize, file_count: usize) -> String {
    format!("引用附件已下载到本地；Attached Images/Files 列表最前面的 {image_count} 张图片和 {file_count} 个文件来自引用消息，请优先使用这些绝对路径。")
}

pub(super) fn attachment_notice_message(notices: &[String]) -> String {
    let notices = notices.join("\n- ");
    format!("附件处理提示（不影响任务继续执行）：\n- {notices}")
}

pub(super) enum GroupInboundDispatch {
    Dispatch(Box<PreparedInboundDispatch>),
    Ambient,
    AddressedElsewhere,
}

#[cfg(test)]
impl GroupInboundDispatch {
    fn is_none(&self) -> bool {
        !matches!(self, Self::Dispatch(_))
    }

    fn unwrap(self) -> PreparedInboundDispatch {
        match self {
            Self::Dispatch(dispatch) => *dispatch,
            Self::Ambient => panic!("expected dispatch, got ambient message"),
            Self::AddressedElsewhere => {
                panic!("expected dispatch, got addressed-elsewhere message")
            }
        }
    }

    fn expect(self, message: &str) -> PreparedInboundDispatch {
        match self {
            Self::Dispatch(dispatch) => *dispatch,
            _ => panic!("{message}"),
        }
    }
}

fn topic_command_dispatch(
    disposition: &crate::im_gateway::group_context::GroupMessageDisposition,
    message: &crate::im_gateway::types::ImEventMessage,
) -> Option<(String, bool)> {
    use crate::im_gateway::group_context::{GroupMessageDisposition, GroupTriggerKind};

    match disposition {
        GroupMessageDisposition::SystemCommand {
            command,
            reset_context,
        } => Some((
            crate::im_gateway::group_context::render_message_mentions(command, &message.mentions),
            *reset_context,
        )),
        GroupMessageDisposition::AgentTrigger {
            kind: GroupTriggerKind::Guide | GroupTriggerKind::Queue | GroupTriggerKind::Slash,
            active_request,
            command_prefix,
        } => {
            let command = command_prefix
                .map(|prefix| format!("{prefix} {active_request}"))
                .unwrap_or_else(|| active_request.clone());
            Some((
                crate::im_gateway::group_context::render_message_mentions(
                    &command,
                    &message.mentions,
                ),
                false,
            ))
        }
        _ => None,
    }
}

pub(super) async fn prepare_group_inbound_dispatch(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    store: &ImGroupContextStore,
    session_busy: bool,
) -> Result<GroupInboundDispatch, String> {
    use crate::im_gateway::group_context::{classify_group_message, GroupMessageDisposition};

    let message = event
        .message
        .as_ref()
        .ok_or_else(|| "group message event has no message body".to_string())?;
    let chat_id = event
        .source
        .chat_id
        .as_deref()
        .ok_or_else(|| "group event is missing chat_id".to_string())?;

    if let Some((thread_id, root_message_id)) =
        crate::im_gateway::group_context::feishu_thread_parts(event)
    {
        let session_key = crate::im_gateway::group_context::build_group_thread_session_key(
            &event.provider_id,
            chat_id,
            thread_id,
        );
        let binding = store.feishu_thread_binding(&event.provider_id, chat_id, thread_id)?;
        let synthetic_startup_recovery = binding.as_ref().is_some_and(|binding| {
            event.raw_digest.as_deref() == Some("startup_recovery")
                && event.event_id == format!("recovered:{}", binding.trigger_message_id)
                && event.source.message_id.as_deref() == Some(binding.trigger_message_id.as_str())
                && matches!(binding.state.as_str(), "recovering" | "initializing")
        });
        if message.mentions.is_empty() && !synthetic_startup_recovery {
            let _ = store.record_event(event, "event");
            return Ok(GroupInboundDispatch::Ambient);
        }
        let bot_identity = if !message.mentions.is_empty() {
            match client.feishu() {
                Some(feishu) => feishu.fetch_bot_identity(provider).await.ok(),
                None => None,
            }
        } else {
            None
        };
        let disposition = classify_group_message(message, bot_identity.as_ref(), session_busy);
        if !synthetic_startup_recovery
            && !crate::im_gateway::group_context::message_mentions_current_bot(
                message,
                bot_identity.as_ref(),
            )
        {
            return Ok(
                if matches!(disposition, GroupMessageDisposition::AddressedElsewhere) {
                    GroupInboundDispatch::AddressedElsewhere
                } else {
                    let _ = store.record_event(event, "event");
                    GroupInboundDispatch::Ambient
                },
            );
        }
        if matches!(disposition, GroupMessageDisposition::AddressedElsewhere) {
            return Ok(GroupInboundDispatch::AddressedElsewhere);
        }
        let topic_command = topic_command_dispatch(&disposition, message);
        let current_sender_id = event.source.user_id.as_deref().unwrap_or("unknown");
        let current_sender_name = event.source.user_name.as_deref();
        let current_message_id = event.source.message_id.as_deref();
        if let Some(binding) = binding {
            store.record_event(event, "event")?;
            let recovering = current_message_id == Some(binding.trigger_message_id.as_str())
                && matches!(
                    binding.state.as_str(),
                    "waiting_source" | "initializing" | "recovering"
                );
            let mut initial_message = binding.initial_message.clone();
            if recovering && initial_message.trim().is_empty() {
                initial_message =
                    crate::im_gateway::group_context::build_feishu_thread_history_prompt(
                        &[],
                        false,
                        current_sender_id,
                        current_sender_name,
                        "",
                    );
            }
            let resources = if recovering && binding.source_kind == "message_context" {
                store.referenced_attachments_for_trigger(
                    &event.provider_id,
                    &binding.trigger_message_id,
                )?
            } else {
                None
            };
            let (referenced_images, referenced_files, attachment_notices) =
                hydrate_quote(client, provider, resources, &mut initial_message).await;
            let message_text = if recovering {
                initial_message
            } else if let Some((command, _)) = topic_command.as_ref() {
                command.clone()
            } else {
                let rendered = match &disposition {
                    GroupMessageDisposition::AgentTrigger { active_request, .. } => {
                        crate::im_gateway::group_context::render_message_mentions(
                            active_request,
                            &message.mentions,
                        )
                    }
                    _ => agent_message_text(message),
                };
                if rendered.trim().is_empty() {
                    let hydrated = hydrate_feishu_thread_history(
                        client,
                        provider,
                        store,
                        chat_id,
                        thread_id,
                        root_message_id,
                        current_message_id,
                        event.received_at,
                        false,
                    )
                    .await?;
                    crate::im_gateway::group_context::build_feishu_thread_history_prompt(
                        &hydrated.entries,
                        hydrated.truncated,
                        current_sender_id,
                        current_sender_name,
                        "",
                    )
                } else {
                    rendered
                }
            };
            let route_to_manager =
                should_route_to_primary_manager_session_with_store(provider, event, store);
            let dispatch_session_key = if route_to_manager {
                manager_primary_session_key(provider, event.source.user_id.as_deref())
            } else {
                binding.derived_session_key
            };
            return Ok(GroupInboundDispatch::Dispatch(Box::new(
                PreparedInboundDispatch {
                    message_text,
                    session_key: dispatch_session_key,
                    group_turn_id: None,
                    reset_group_context: topic_command
                        .as_ref()
                        .is_some_and(|(_, reset_context)| *reset_context),
                    direct_reply: None,
                    thread_anchor_message_id: (!route_to_manager && recovering)
                        .then_some(binding.source_message_id.clone()),
                    thread_fallback_message: binding.fallback_message,
                    referenced_images,
                    referenced_files,
                    attachment_notices,
                    priority_worker_task_id: None,
                },
            )));
        }

        let anchor = store
            .feishu_message_anchor(&event.provider_id, root_message_id)?
            .filter(|anchor| anchor.chat_id == chat_id && anchor.is_derivable());
        if let Some((command, reset_context)) = topic_command {
            store.record_event(event, "event")?;
            let command_session_key =
                if should_route_to_primary_manager_session_with_store(provider, event, store) {
                    manager_primary_session_key(provider, event.source.user_id.as_deref())
                } else {
                    anchor
                        .as_ref()
                        .map(|anchor| anchor.source_session_key.clone())
                        .unwrap_or_else(|| {
                            crate::im_gateway::group_context::build_group_session_key(
                                &event.provider_id,
                                chat_id,
                            )
                        })
                };
            return Ok(GroupInboundDispatch::Dispatch(Box::new(
                PreparedInboundDispatch {
                    message_text: command,
                    session_key: command_session_key,
                    group_turn_id: None,
                    reset_group_context: reset_context,
                    direct_reply: None,
                    thread_anchor_message_id: None,
                    thread_fallback_message: None,
                    referenced_images: Vec::new(),
                    referenced_files: Vec::new(),
                    attachment_notices: Vec::new(),
                    priority_worker_task_id: None,
                },
            )));
        }
        let active_request = match disposition {
            GroupMessageDisposition::AgentTrigger { active_request, .. } => {
                crate::im_gateway::group_context::render_message_mentions(
                    &active_request,
                    &message.mentions,
                )
            }
            GroupMessageDisposition::Ambient => return Ok(GroupInboundDispatch::Ambient),
            GroupMessageDisposition::SystemCommand { .. }
            | GroupMessageDisposition::AddressedElsewhere => unreachable!(
                "topic commands and messages addressed elsewhere return before derivation"
            ),
        };
        store.record_event(event, "event")?;
        let mut resources = None;
        let (
            mut message_text,
            fallback_message,
            source_kind,
            source_adapter,
            source_thread_id,
            source_turn_id,
        ) = if let Some(anchor) = anchor.as_ref() {
            let bare_mention = active_request.trim().is_empty();
            let require_root = anchor.status == "pending" && !bare_mention;
            let hydrated = hydrate_feishu_thread_history(
                client,
                provider,
                store,
                chat_id,
                thread_id,
                root_message_id,
                current_message_id,
                event.received_at,
                require_root,
            )
            .await?;
            let has_intervening_replies = hydrated
                .entries
                .iter()
                .any(|entry| entry.message_id != root_message_id);
            let hydrated_prompt =
                crate::im_gateway::group_context::build_feishu_thread_history_prompt(
                    &hydrated.entries,
                    hydrated.truncated,
                    current_sender_id,
                    current_sender_name,
                    &active_request,
                );
            if bare_mention {
                resources = hydrated.root_resources;
            }
            let message_text = if bare_mention || has_intervening_replies {
                hydrated_prompt.clone()
            } else {
                active_request
            };
            let fallback_message = (anchor.status == "pending").then_some(hydrated_prompt);
            (
                message_text,
                fallback_message,
                "local_checkpoint".to_string(),
                Some(anchor.adapter.clone()),
                anchor
                    .checkpoint_thread_id
                    .clone()
                    .or_else(|| anchor.external_thread_id.clone()),
                anchor.external_turn_id.clone(),
            )
        } else {
            let hydrated = hydrate_feishu_thread_history(
                client,
                provider,
                store,
                chat_id,
                thread_id,
                root_message_id,
                current_message_id,
                event.received_at,
                true,
            )
            .await?;
            resources = hydrated.root_resources;
            (
                crate::im_gateway::group_context::build_feishu_thread_history_prompt(
                    &hydrated.entries,
                    hydrated.truncated,
                    current_sender_id,
                    current_sender_name,
                    &active_request,
                ),
                None,
                "message_context".to_string(),
                None,
                None,
                None,
            )
        };
        let binding =
            store.claim_feishu_thread_binding(
                &crate::im_gateway::group_context::FeishuThreadBinding {
                    provider_id: event.provider_id.clone(),
                    chat_id: chat_id.to_string(),
                    feishu_thread_id: thread_id.to_string(),
                    root_message_id: root_message_id.to_string(),
                    derived_session_key: session_key.clone(),
                    source_kind,
                    source_message_id: root_message_id.to_string(),
                    source_adapter,
                    source_thread_id,
                    source_turn_id,
                    trigger_message_id: event.source.message_id.clone().unwrap_or_default(),
                    initial_message: message_text.clone(),
                    fallback_message: fallback_message.clone(),
                    initial_event_json: Some(serde_json::to_string(event).map_err(|error| {
                        format!("serialize Feishu topic recovery event: {error}")
                    })?),
                    state: if anchor
                        .as_ref()
                        .is_some_and(|value| value.status == "pending")
                    {
                        "waiting_source".to_string()
                    } else {
                        "initializing".to_string()
                    },
                    auto_follow: None,
                    last_bot_active_at: Some(event.received_at),
                    last_observed_seq: 0,
                },
                event.received_at,
            )?;
        store.initialize_feishu_thread_session_settings(
            &event.provider_id,
            chat_id,
            &binding.derived_session_key,
            anchor.as_ref().map(|anchor| anchor.runner_id.as_str()),
            event.received_at,
        )?;
        let (referenced_images, referenced_files, attachment_notices) =
            hydrate_quote(client, provider, resources, &mut message_text).await;
        let route_to_manager =
            should_route_to_primary_manager_session_with_store(provider, event, store);
        let dispatch_session_key = if route_to_manager {
            manager_primary_session_key(provider, event.source.user_id.as_deref())
        } else {
            binding.derived_session_key
        };
        return Ok(GroupInboundDispatch::Dispatch(Box::new(
            PreparedInboundDispatch {
                message_text,
                session_key: dispatch_session_key,
                group_turn_id: None,
                reset_group_context: false,
                direct_reply: None,
                thread_anchor_message_id: (!route_to_manager)
                    .then(|| anchor.map(|_| root_message_id.to_string()))
                    .flatten(),
                thread_fallback_message: fallback_message,
                referenced_images,
                referenced_files,
                attachment_notices,
                priority_worker_task_id: None,
            },
        )));
    }
    let needs_identity =
        !message.mentions.is_empty() && !message.mentions.iter().any(|mention| mention.is_bot);
    let bot_identity = if needs_identity {
        match client.feishu() {
            Some(feishu) => match feishu.fetch_bot_identity(provider).await {
                Ok(identity) => Some(identity),
                Err(error) => {
                    warn!(
                        provider_id = %provider.id,
                        error = %error,
                        "failed to resolve Feishu bot identity for group mention"
                    );
                    None
                }
            },
            None => None,
        }
    } else {
        None
    };
    let mut disposition = classify_group_message(message, bot_identity.as_ref(), session_busy);
    if matches!(disposition, GroupMessageDisposition::AddressedElsewhere) {
        return Ok(GroupInboundDispatch::AddressedElsewhere);
    }
    if matches!(
        &disposition,
        GroupMessageDisposition::SystemCommand { command, .. } if command == "/help"
    ) && crate::im_gateway::group_context::is_bare_bot_mention(message, bot_identity.as_ref())
        && store.has_unassigned_ambient_messages(&event.provider_id, chat_id)?
    {
        disposition = GroupMessageDisposition::AgentTrigger {
            kind: crate::im_gateway::group_context::GroupTriggerKind::Mention,
            active_request: String::new(),
            command_prefix: None,
        };
    }
    // Only the addressed bot resolves a referenced message. Every provider may
    // run on a different machine, so the Feishu message API is authoritative;
    // the local group ledger is only a per-provider cache for prompt assembly.
    let existing_turn = if matches!(disposition, GroupMessageDisposition::AgentTrigger { .. }) {
        let trigger_message_id = event
            .source
            .message_id
            .as_deref()
            .ok_or_else(|| "group event is missing message_id".to_string())?;
        store.existing_turn(&event.provider_id, trigger_message_id)?
    } else {
        None
    };
    if existing_turn.is_none()
        && matches!(disposition, GroupMessageDisposition::AgentTrigger { .. })
    {
        if let Some(parent_id) = message
            .parent_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            let feishu = client
                .feishu()
                .ok_or_else(|| "referenced group messages require a Feishu provider".to_string())?;
            let referenced = feishu
                .fetch_message(provider, parent_id)
                .await
                .map_err(|error| error.to_string())?;
            if referenced.chat_id != chat_id {
                return Err("被引用消息不属于当前群聊，已拒绝读取以避免跨群泄露。".to_string());
            }
            store.record_fetched_message(
                &event.provider_id,
                chat_id,
                &referenced,
                event.received_at,
            )?;
        }
    }
    store.record_event(event, "event")?;
    let supplied_chat_name = message
        .raw_content
        .as_ref()
        .and_then(|content| content.get("_bifrost_debug_chat_name"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(chat_name) = supplied_chat_name {
        store.set_chat_name(&event.provider_id, chat_id, chat_name, event.received_at)?;
    } else if store.chat_name(&event.provider_id, chat_id)?.is_none() {
        if let Some(feishu) = client.feishu() {
            if !store.begin_chat_name_lookup(&event.provider_id, chat_id, now_ms()) {
                debug!(
                    provider_id = %provider.id,
                    chat_id = %chat_id,
                    "skipping Feishu group name lookup during failure backoff"
                );
            } else {
                match feishu.fetch_chat_name(provider, chat_id).await {
                    Ok(chat_name) => {
                        store.set_chat_name(
                            &event.provider_id,
                            chat_id,
                            &chat_name,
                            event.received_at,
                        )?;
                    }
                    Err(error) => {
                        warn!(
                            provider_id = %provider.id,
                            chat_id = %chat_id,
                            error = %error,
                            "failed to resolve Feishu group name"
                        );
                    }
                }
            }
        }
    }
    match disposition {
        GroupMessageDisposition::Ambient => Ok(GroupInboundDispatch::Ambient),
        GroupMessageDisposition::AddressedElsewhere => Ok(GroupInboundDispatch::AddressedElsewhere),
        GroupMessageDisposition::SystemCommand {
            command,
            reset_context,
        } => Ok(GroupInboundDispatch::Dispatch(Box::new(
            PreparedInboundDispatch {
                message_text: command,
                session_key: if should_route_to_primary_manager_session_with_store(
                    provider, event, store,
                ) {
                    manager_primary_session_key(provider, event.source.user_id.as_deref())
                } else {
                    crate::im_gateway::group_context::build_group_session_key(
                        &event.provider_id,
                        chat_id,
                    )
                },
                group_turn_id: None,
                reset_group_context: reset_context,
                direct_reply: None,
                thread_anchor_message_id: None,
                thread_fallback_message: None,
                referenced_images: Vec::new(),
                referenced_files: Vec::new(),
                attachment_notices: Vec::new(),
                priority_worker_task_id: None,
            },
        ))),
        GroupMessageDisposition::AgentTrigger {
            kind,
            active_request,
            command_prefix,
        } => {
            if let Some(existing) = existing_turn.as_ref() {
                let recoverable = matches!(existing.status.as_str(), "prepared" | "dispatched");
                if session_busy || !recoverable {
                    return Ok(GroupInboundDispatch::Ambient);
                }
                warn!(
                    turn_id = %existing.turn_id,
                    status = %existing.status,
                    "recovering nonterminal group turn from a redelivered event"
                );
            }
            let trigger_message_id = existing_turn
                .as_ref()
                .map(|turn| turn.trigger_message_id.as_str())
                .or(event.source.message_id.as_deref())
                .ok_or_else(|| "group event is missing message_id".to_string())?;
            let resources =
                store.referenced_attachments_for_trigger(&event.provider_id, trigger_message_id)?;
            let route_to_manager =
                should_route_to_primary_manager_session_with_store(provider, event, store);
            let turn_session_key_override = if route_to_manager {
                Some(manager_primary_session_key(
                    provider,
                    event.source.user_id.as_deref(),
                ))
            } else {
                is_feishu_group_auto_thread_event(provider, event).then(|| {
                    crate::im_gateway::group_context::build_group_auto_thread_session_key(
                        &event.provider_id,
                        chat_id,
                        trigger_message_id,
                    )
                })
            };
            let prepared = match existing_turn {
                Some(mut existing) => {
                    existing.duplicate = true;
                    existing
                }
                None => store.prepare_turn_with_session_key(
                    event,
                    kind,
                    &active_request,
                    turn_session_key_override.as_deref(),
                )?,
            };
            store.mark_turn_dispatched(&prepared.turn_id, now_ms())?;
            let mut message_text = prepared.delivery_message(command_prefix);
            let (referenced_images, referenced_files, attachment_notices) =
                hydrate_quote(client, provider, resources, &mut message_text).await;
            let dispatch_session_key = if route_to_manager {
                manager_primary_session_key(provider, event.source.user_id.as_deref())
            } else {
                prepared.session_key
            };
            Ok(GroupInboundDispatch::Dispatch(Box::new(PreparedInboundDispatch {
                message_text,
                session_key: dispatch_session_key,
                group_turn_id: Some(prepared.turn_id),
                reset_group_context: false,
                direct_reply: prepared.quoted_message_missing.then(|| {
                    "我无法看到你引用的这条消息内容，请重新发送这条消息，或把内容补充到 @ 后面。"
                        .to_string()
                }),
                thread_anchor_message_id: None,
                thread_fallback_message: None,
                referenced_images,
                referenced_files,
                attachment_notices,
                priority_worker_task_id: None,
            })))
        }
    }
}

#[cfg(test)]
#[cfg(test)]
pub(crate) use external_runner::{
    attach_manager_plugin_lease_and_instructions,
    attach_manager_plugin_lease_and_instructions_with_owner,
};
#[cfg(test)]
pub(super) use external_runner::{
    resolve_external_cli_queue_priority, should_inject_manager_runtime_context,
};
mod external_runner;
use external_runner::*;
mod non_owner_dm;
pub(super) use non_owner_dm::*;
mod session_dispatch;
#[allow(unused_imports)]
pub(super) use external_runner::{
    apply_external_cli_resume_metadata, event_for_queue_item, external_cli_images_from_chat_images,
    external_cli_progress_runner_summary, finalize_live_guide_group_turns,
    resolve_external_cli_delivery_mode, should_inject_manager_runtime_context_with_store,
};
use session_dispatch::*;
#[cfg(test)]
#[path = "event_loop/tests.rs"]
mod tests;
