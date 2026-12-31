use super::*;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct AgentReplyImageCacheKey {
    provider_id: String,
    path: PathBuf,
    len: u64,
    modified_ms: u128,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct AgentReplyLocalImage {
    pub(super) alt: String,
    pub(super) path: PathBuf,
}

/// Unified interactive `NO_ACTION` silence check aligned with `schedule_exec.rs`.
/// Returns true when the model output is a `NO_ACTION` sentinel (or empty) that must
/// suppress sending any outbound IM bubble.
pub(super) fn should_suppress_no_action_reply(reply_text: &str) -> bool {
    let trimmed = reply_text.trim();
    !trimmed.is_empty() && crate::im_gateway::is_no_action_response(trimmed)
}

pub(super) fn maybe_redact_outbound_reply_for_event<'a>(
    provider: &ImProviderConfig,
    event: &ImEvent,
    text: &'a str,
) -> std::borrow::Cow<'a, str> {
    if !crate::im_gateway::owner_auth::is_non_owner_group_event(provider, event) {
        return std::borrow::Cow::Borrowed(text);
    }
    let extras: Vec<&str> = provider.secret_ref.as_deref().into_iter().collect();
    crate::im_gateway::owner_auth::redact_outbound_credentials(text, &extras)
}

/// Convert agent Markdown before it is placed into a Feishu card.
///
/// Local image references such as `![chart](./chart.png)` or `![chart](/tmp/chart.png)`
/// are uploaded once per provider/file fingerprint and rewritten to Feishu's
/// `![chart](image_key)` form. The later Markdown converter preserves image_key
/// references so Feishu cards can render them as inline images.
pub(super) async fn render_agent_markdown_for_feishu(
    feishu: &crate::im_gateway::feishu::FeishuProvider,
    provider: &ImProviderConfig,
    markdown: &str,
    base_dir: Option<&Path>,
) -> String {
    render_agent_markdown_for_feishu_with_policy(feishu, provider, markdown, base_dir, false).await
}

pub(super) async fn render_agent_markdown_for_feishu_with_policy(
    feishu: &crate::im_gateway::feishu::FeishuProvider,
    provider: &ImProviderConfig,
    markdown: &str,
    base_dir: Option<&Path>,
    restrict_local_to_workspace: bool,
) -> String {
    let policy = crate::im_gateway::progress_card::feishu_markdown::MarkdownImagePolicy {
        restrict_local_to_workspace,
        allowed_local_roots: base_dir.iter().map(|p| p.to_path_buf()).collect(),
        #[cfg(test)]
        allow_loopback_remote_for_test: false,
    };
    crate::im_gateway::progress_card::feishu_markdown::render_markdown_images_with_policy(
        feishu, provider, markdown, base_dir, &policy,
    )
    .await
}

pub(super) async fn upload_agent_reply_image_for_im(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    image_path: &Path,
) -> bifrost_core::Result<String> {
    let metadata = tokio::fs::metadata(image_path).await.map_err(|error| {
        bifrost_core::BifrostError::Io(std::io::Error::new(
            error.kind(),
            format!(
                "failed to stat agent reply image '{}': {}",
                image_path.display(),
                error
            ),
        ))
    })?;
    if !metadata.is_file() {
        return Err(bifrost_core::BifrostError::Config(format!(
            "agent reply image is not a file: {}",
            image_path.display()
        )));
    }
    if metadata.len() > MAX_AGENT_REPLY_IMAGE_BYTES {
        return Err(bifrost_core::BifrostError::Config(format!(
            "agent reply image exceeds {} bytes: {}",
            MAX_AGENT_REPLY_IMAGE_BYTES,
            image_path.display()
        )));
    }

    let cache_key = AgentReplyImageCacheKey {
        provider_id: provider.id.clone(),
        path: image_path
            .canonicalize()
            .unwrap_or_else(|_| image_path.to_path_buf()),
        len: metadata.len(),
        modified_ms: metadata
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_millis())
            .unwrap_or_default(),
    };

    if let Some(image_key) = agent_reply_image_cache()
        .lock()
        .ok()
        .and_then(|cache| cache.get(&cache_key).cloned())
    {
        return Ok(image_key);
    }

    let bytes = tokio::fs::read(image_path).await.map_err(|error| {
        bifrost_core::BifrostError::Io(std::io::Error::new(
            error.kind(),
            format!(
                "failed to read agent reply image '{}': {}",
                image_path.display(),
                error
            ),
        ))
    })?;
    let file_name = image_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("agent-reply-image.png");
    let uploaded = client
        .upload_image(
            provider,
            "message",
            file_name,
            bytes,
            mime_type_for_image_path(image_path),
        )
        .await?;
    let image_key = uploaded.image_key;

    if let Ok(mut cache) = agent_reply_image_cache().lock() {
        cache.insert(cache_key, image_key.clone());
    }
    Ok(image_key)
}

pub(super) fn agent_reply_image_cache() -> &'static Mutex<HashMap<AgentReplyImageCacheKey, String>>
{
    AGENT_REPLY_IMAGE_UPLOAD_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn provider_agent_work_dir(provider: &ImProviderConfig) -> Option<PathBuf> {
    provider
        .agent_config
        .as_ref()
        .and_then(|config| config.work_dir.as_deref())
        .map(str::trim)
        .filter(|work_dir| !work_dir.is_empty())
        .map(PathBuf::from)
}

pub(super) fn mime_type_for_image_path(path: &Path) -> Option<&'static str> {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FollowUpContext {
    ExplicitOnly,
    Help,
    Status,
    Welcome,
    TaskCompleted { failed: bool },
    NormalReply,
}

#[cfg(test)]
pub(super) fn follow_up_suggestions(ctx: FollowUpContext) -> Vec<String> {
    manager::followups::generate_dynamic_follow_up_suggestions(&[], &[], &[], ctx)
}

/// Best-effort P2P follow-up suggestion bubbles (`push_follow_up`).
/// Never runs for group chats or doc-comment replies and never blocks or fails
/// the primary reply.
pub(super) async fn push_feishu_follow_up_best_effort(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    message_id: Option<&str>,
    ctx: FollowUpContext,
) {
    push_feishu_smart_follow_up_best_effort(
        client, provider, event, message_id, None, None, ctx, false,
    )
    .await;
}

/// Best-effort P2P smart follow-up suggestion bubbles (`push_follow_up`).
///
/// Priority:
/// 1. Explicit slash commands (`/help`, `/status`) keep slash-relevant hints.
/// 2. When `consume_pending` is true and a Manager registered turn-specific
///    follow-up suggestions via `POST /manager/followups`, atomically consumes
///    and pushes them.
/// 3. Otherwise dynamically synthesizes 3 task- and schedule-aware Chinese
///    follow-up questions from `manager_context`.
///
/// Never runs for group chats or doc-comment replies and never blocks or fails
/// the primary reply.
#[allow(clippy::too_many_arguments)]
pub(super) async fn push_feishu_smart_follow_up_best_effort(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    message_id: Option<&str>,
    manager_context: Option<&EventLoopManagerContext>,
    session_key: Option<&str>,
    ctx: FollowUpContext,
    consume_pending: bool,
) {
    if provider.provider_type != ImProviderType::Feishu {
        return;
    }
    if event.source.chat_type.as_deref() == Some("group")
        || is_feishu_doc_comment_event(event)
        || event_thread_reply_context(event).is_some()
    {
        return;
    }
    let Some(msg_id) = message_id.map(str::trim).filter(|v| !v.is_empty()) else {
        return;
    };
    if msg_id.starts_with("dry-run-") {
        return;
    }
    let Some(feishu) = client.feishu() else {
        return;
    };
    let owned_schedule_store = manager_context
        .filter(|mctx| mctx.service.is_none())
        .map(|mctx| crate::im_gateway::ImScheduleStore::new(&mctx.data_dir));
    let schedule_store_ref = manager_context
        .and_then(|mctx| mctx.service.as_ref().map(|svc| svc.schedule_store.as_ref()))
        .or(owned_schedule_store.as_ref());
    let suggestions = manager::followups::resolve_smart_follow_ups(
        manager_context.map(|mctx| mctx.manager_store.as_ref()),
        schedule_store_ref,
        &provider.id,
        session_key,
        &[],
        ctx,
        consume_pending,
    );
    if suggestions.is_empty() {
        return;
    }
    if let Err(error) = feishu.push_follow_up(provider, msg_id, &suggestions).await {
        debug!(
            provider_id = %provider.id,
            message_id = msg_id,
            error = %error,
            "best-effort Feishu push_follow_up failed; ignoring"
        );
    }
}

/// Check whether a Feishu group chat supports ephemeral cards (`chat_mode != "topic"`).
/// When `fetch_chat_info` succeeds and reports `chat_mode == "topic"`, returns
/// `false` so callers fall back directly to ordinary replies; when `fetch_chat_info`
/// fails (e.g. missing optional `im:chat:readonly` scope), returns `true` so callers
/// can still attempt ephemeral delivery and fall back gracefully on send error.
pub(super) async fn feishu_group_allows_ephemeral(
    feishu: &crate::im_gateway::feishu::FeishuProvider,
    provider: &ImProviderConfig,
    chat_id: &str,
) -> bool {
    match feishu.fetch_chat_info(provider, chat_id).await {
        Ok(info) => info.supports_ephemeral(),
        Err(error) => {
            debug!(
                provider_id = %provider.id,
                chat_id,
                error = %error,
                "fetch_chat_info unavailable; attempting ephemeral card with fallback"
            );
            true
        }
    }
}

/// Send an ephemeral card visible only to the triggering user in Feishu groups
/// (except pure `topic` groups), falling back to a normal reply in P2P chats,
/// topic groups, non-Feishu providers, or when the ephemeral API fails.
pub(super) async fn send_agent_ephemeral_or_reply(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    reply_text: &str,
    message_log_store: &Arc<ImMessageLogStore>,
    follow_up_ctx: Option<FollowUpContext>,
) -> Option<String> {
    let redacted_reply = maybe_redact_outbound_reply_for_event(provider, event, reply_text);
    let reply_text = redacted_reply.as_ref();
    if provider.provider_type == ImProviderType::Feishu
        && event.source.chat_type.as_deref() == Some("group")
    {
        if let (Some(feishu), Some(chat_id), Some(open_id)) = (
            client.feishu(),
            event
                .source
                .chat_id
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty()),
            event
                .source
                .user_id
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty()),
        ) {
            if feishu_group_allows_ephemeral(&feishu, provider, chat_id).await {
                let card = crate::im_gateway::feishu::build_markdown_card(reply_text);
                match feishu
                    .send_ephemeral_card(provider, chat_id, open_id, card)
                    .await
                {
                    Ok(res) => {
                        let _ = message_log_store.add(ImMessageLog {
                            id: uuid_short(),
                            provider_id: provider.id.clone(),
                            direction: MessageDirection::Outbound,
                            status: MessageStatus::Success,
                            timestamp: now_ms(),
                            target_id: Some(chat_id.to_string()),
                            target_name: Some("Ephemeral Reply".to_string()),
                            message_id: res.message_id.clone(),
                            msg_type: Some("ephemeral_interactive".to_string()),
                            content_preview: Some(truncate_str(reply_text, 200)),
                            content: Some(reply_text.to_string()),
                            trigger: Some("agent".to_string()),
                            error: None,
                            sender_open_id: Some(open_id.to_string()),
                            event_id: Some(event.event_id.clone()),
                            reaction_added: None,
                        });
                        return res.message_id;
                    }
                    Err(error) => {
                        debug!(
                            provider_id = %provider.id,
                            chat_id,
                            open_id,
                            error = %error,
                            "ephemeral reply failed; falling back to normal group reply"
                        );
                    }
                }
            }
        }
    }

    let message_id = send_agent_reply_from_work_dir(
        client,
        provider,
        event,
        reply_text,
        message_log_store,
        None,
    )
    .await;
    if let Some(ctx) = follow_up_ctx {
        push_feishu_follow_up_best_effort(client, provider, event, message_id.as_deref(), ctx)
            .await;
    }
    message_id
}

/// Send an agent reply text via Feishu card and log the outbound message.
///
/// Extracted helper to share between the main turn loop and session-free command fast path.
pub(super) async fn send_agent_reply(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    reply_text: &str,
    message_log_store: &Arc<ImMessageLogStore>,
) {
    send_agent_reply_with_title(client, provider, event, reply_text, message_log_store, None).await;
}

pub(super) async fn send_agent_reply_from_work_dir_with_receipt(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    reply_text: &str,
    message_log_store: &Arc<ImMessageLogStore>,
    work_dir: Option<&Path>,
) -> AgentReplyReceipt {
    send_agent_reply_with_title_and_base_dir_receipt(
        client,
        provider,
        event,
        reply_text,
        message_log_store,
        work_dir,
        AgentReplyCardKind::Standard { title: None },
    )
    .await
}

pub(super) async fn send_agent_reply_from_work_dir(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    reply_text: &str,
    message_log_store: &Arc<ImMessageLogStore>,
    work_dir: Option<&Path>,
) -> Option<String> {
    send_agent_reply_from_work_dir_with_receipt(
        client,
        provider,
        event,
        reply_text,
        message_log_store,
        work_dir,
    )
    .await
    .message_id
}

/// Send a concise natural-language reply for Agent Manager mode.
///
/// On Feishu, Manager replies use native `post` rich-text Markdown bubbles
/// (`msg_type = "post"` with `{"tag": "md"}`) so the Manager feels conversational
/// with adaptive bubble width and rich formatting, while only background Workers
/// render heavy interactive Feishu progress cards. Files and images are NOT
/// auto-extracted from reply text; agents explicitly invoke `bifrost im send`
/// when they want to deliver files or images.
async fn send_feishu_doc_comment_reply_if_applicable(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    reply_text: &str,
    message_log_store: &Arc<ImMessageLogStore>,
) -> Option<Option<String>> {
    let doc_comment = event.message.as_ref()?.doc_comment.as_ref()?;
    if provider.provider_type != ImProviderType::Feishu {
        return None;
    }
    let feishu = client.feishu()?;
    let redacted_reply = maybe_redact_outbound_reply_for_event(provider, event, reply_text);
    let trimmed = redacted_reply.trim();
    if trimmed.is_empty() {
        return Some(None);
    }
    let send_res = feishu
        .reply_drive_comment(
            provider,
            &doc_comment.file_token,
            &doc_comment.file_type,
            &doc_comment.comment_id,
            trimmed,
            doc_comment.is_whole,
        )
        .await;
    let (status, message_id, error) = match send_res {
        Ok(res) => (MessageStatus::Success, res.message_id, None),
        Err(err) => {
            error!(
                provider_id = %provider.id,
                file_token = %doc_comment.file_token,
                comment_id = %doc_comment.comment_id,
                error = %err,
                "failed to reply to Feishu drive comment"
            );
            (MessageStatus::Failed, None, Some(err.to_string()))
        }
    };
    let _ = message_log_store.add(ImMessageLog {
        id: uuid_short(),
        provider_id: provider.id.clone(),
        direction: MessageDirection::Outbound,
        status,
        timestamp: now_ms(),
        target_id: Some(format!(
            "doc:{}:{}:{}",
            doc_comment.file_type, doc_comment.file_token, doc_comment.comment_id
        )),
        target_name: Some("Feishu Doc Comment Reply".to_string()),
        message_id: message_id.clone(),
        msg_type: Some("doc_comment_reply".to_string()),
        content_preview: Some(truncate_str(trimmed, 200)),
        content: Some(trimmed.to_string()),
        trigger: Some("doc_comment".to_string()),
        error,
        sender_open_id: None,
        event_id: Some(event.event_id.clone()),
        reaction_added: None,
    });
    Some(message_id)
}

pub(super) fn event_thread_reply_context(event: &ImEvent) -> Option<(&str, &str)> {
    let thread_id = event
        .message
        .as_ref()
        .and_then(|message| message.thread_id.as_deref())
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    let reply_msg_id = event
        .source
        .message_id
        .as_deref()
        .or_else(|| event.message.as_ref().and_then(|m| m.root_id.as_deref()))
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    Some((thread_id, reply_msg_id))
}

pub(super) fn event_thread_reply_fallback_root_id<'a>(
    event: &'a ImEvent,
    attempted_message_id: &str,
) -> Option<&'a str> {
    let attempted = attempted_message_id.trim();
    event
        .message
        .as_ref()
        .and_then(|message| message.root_id.as_deref())
        .map(str::trim)
        .filter(|root_id| !root_id.is_empty() && *root_id != attempted)
}

fn log_feishu_thread_root_fallback(
    provider: &ImProviderConfig,
    event: &ImEvent,
    attempted_id: &str,
    root_id: &str,
    error: &bifrost_core::BifrostError,
) {
    warn!(provider_id = %provider.id, event_id = %event.event_id, message_id = %attempted_id, root_id = %root_id, error = %error, "Feishu thread reply to child message_id failed; retrying against root_id");
}

async fn send_reply_card_with_thread_fallback(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    reply_target: &ImTarget,
    reply_to_message_id: Option<&str>,
    reply_in_thread: bool,
    card: serde_json::Value,
) -> bifrost_core::Result<crate::im_gateway::types::SendResult> {
    let primary = client
        .send_reply_card_with_thread(
            provider,
            reply_target,
            reply_to_message_id,
            reply_in_thread,
            card.clone(),
            crate::im_gateway::types::SendOptions::default(),
        )
        .await;
    let Err(primary_err) = primary else {
        return primary;
    };
    let Some(root_id) = reply_in_thread
        .then_some(reply_to_message_id)
        .flatten()
        .and_then(|attempted_id| {
            event_thread_reply_fallback_root_id(event, attempted_id)
                .map(|root_id| (attempted_id, root_id))
        })
    else {
        return Err(primary_err);
    };
    log_feishu_thread_root_fallback(provider, event, root_id.0, root_id.1, &primary_err);
    client
        .send_reply_card_with_thread(
            provider,
            reply_target,
            Some(root_id.1),
            true,
            card,
            crate::im_gateway::types::SendOptions::default(),
        )
        .await
}

async fn reply_feishu_card_preserving_header_in_thread_with_fallback(
    feishu: &Arc<crate::im_gateway::feishu::FeishuProvider>,
    provider: &ImProviderConfig,
    event: &ImEvent,
    message_id: &str,
    card: serde_json::Value,
) -> bifrost_core::Result<crate::im_gateway::types::SendResult> {
    let primary = feishu
        .reply_card_preserving_header_in_thread(provider, message_id, card.clone(), None)
        .await;
    let Err(primary_err) = primary else {
        return primary;
    };
    let Some(root_id) = event_thread_reply_fallback_root_id(event, message_id) else {
        return Err(primary_err);
    };
    log_feishu_thread_root_fallback(provider, event, message_id, root_id, &primary_err);
    feishu
        .reply_card_preserving_header_in_thread(provider, root_id, card, None)
        .await
}

#[cfg(test)]
pub(super) async fn send_manager_natural_reply_from_work_dir(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    reply_text: &str,
    message_log_store: &Arc<ImMessageLogStore>,
    work_dir: Option<&Path>,
) -> Option<String> {
    send_manager_natural_reply_with_receipt(
        client,
        provider,
        event,
        reply_text,
        message_log_store,
        work_dir,
    )
    .await
    .message_id
}

pub(super) async fn send_manager_natural_reply_with_receipt(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    reply_text: &str,
    message_log_store: &Arc<ImMessageLogStore>,
    work_dir: Option<&Path>,
) -> AgentReplyReceipt {
    if should_suppress_no_action_reply(reply_text) {
        debug!(
            provider_id = %provider.id,
            event_id = %event.event_id,
            "suppressing manager natural reply due to NO_ACTION sentinel"
        );
        return AgentReplyReceipt::default();
    }
    if let Some(comment_reply_id) = send_feishu_doc_comment_reply_if_applicable(
        client,
        provider,
        event,
        reply_text,
        message_log_store,
    )
    .await
    {
        return AgentReplyReceipt {
            message_id: comment_reply_id,
            thread_id: None,
        };
    }
    if provider.provider_type != ImProviderType::Feishu {
        return send_agent_reply_from_work_dir_with_receipt(
            client,
            provider,
            event,
            reply_text,
            message_log_store,
            work_dir,
        )
        .await;
    }
    let Some(feishu) = client.feishu() else {
        return send_agent_reply_from_work_dir_with_receipt(
            client,
            provider,
            event,
            reply_text,
            message_log_store,
            work_dir,
        )
        .await;
    };
    let Some(reply_target) = build_agent_reply_target(
        provider,
        event,
        "__manager_reply__",
        "Manager Reply",
        "post",
    ) else {
        return AgentReplyReceipt::default();
    };
    let redacted_reply = maybe_redact_outbound_reply_for_event(provider, event, reply_text);
    let text_to_send = redacted_reply.trim().to_string();
    let mut receipt = AgentReplyReceipt::default();
    if !text_to_send.is_empty() {
        let thread_reply_msg_id =
            resolve_event_thread_reply_target(provider, event).map(|t| t.reply_to_message_id);
        let fallback_root_id = thread_reply_msg_id
            .and_then(|msg_id| event_thread_reply_fallback_root_id(event, msg_id));
        let guide_message = "📄 回复内容较长（已超过飞书单条消息上限），已将完整 Markdown 作为文档 `reply.md` 发送，请点击上方附件查看完整内容。";
        let (status, message_id, thread_id, msg_type, error) = match feishu
            .send_post_markdown_or_file(
                provider,
                &reply_target,
                &text_to_send,
                crate::im_gateway::feishu::FeishuMarkdownOverflowOptions {
                    file_name: "reply.md",
                    guide_message,
                    reply_to_message_id: thread_reply_msg_id,
                    reply_in_thread: thread_reply_msg_id.is_some(),
                    fallback_reply_to_root_id: fallback_root_id,
                },
            )
            .await
        {
            Ok(delivery) => (
                MessageStatus::Success,
                delivery.primary_message_id().map(ToString::to_string),
                delivery.primary_thread_id().map(ToString::to_string),
                if delivery.delivered_as_file() {
                    "file"
                } else {
                    "post"
                },
                None,
            ),
            Err(err) => (
                MessageStatus::Failed,
                None,
                None,
                "post",
                Some(err.to_string()),
            ),
        };
        receipt = AgentReplyReceipt {
            message_id: message_id.clone(),
            thread_id,
        };
        let _ = message_log_store.add(ImMessageLog {
            id: uuid_short(),
            provider_id: provider.id.clone(),
            direction: MessageDirection::Outbound,
            status,
            timestamp: now_ms(),
            target_id: Some(reply_target.receive_id.clone()),
            target_name: Some("Manager Reply".to_string()),
            message_id,
            msg_type: Some(msg_type.to_string()),
            content_preview: Some(truncate_str(&text_to_send, 200)),
            content: Some(text_to_send),
            trigger: Some("agent_manager".to_string()),
            error,
            sender_open_id: None,
            event_id: Some(event.event_id.clone()),
            reaction_added: None,
        });
    }
    receipt
}

pub(super) struct ExternalRunnerTerminalReply<'a> {
    pub(super) text: &'a str,
    pub(super) failed: bool,
    pub(super) progress_message_id: Option<&'a str>,
    pub(super) work_dir: Option<&'a Path>,
}

pub(super) async fn send_external_runner_terminal_reply_with_receipt(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    terminal_reply: ExternalRunnerTerminalReply<'_>,
    message_log_store: &Arc<ImMessageLogStore>,
) -> AgentReplyReceipt {
    send_agent_reply_with_title_and_base_dir_receipt(
        client,
        provider,
        event,
        terminal_reply.text,
        message_log_store,
        terminal_reply.work_dir,
        AgentReplyCardKind::ExternalRunnerTerminal(ExternalRunnerTerminalReplyOptions {
            failed: terminal_reply.failed,
            progress_message_id: terminal_reply.progress_message_id,
        }),
    )
    .await
}

#[cfg(test)]
pub(super) async fn send_external_runner_terminal_reply_from_work_dir(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    terminal_reply: ExternalRunnerTerminalReply<'_>,
    message_log_store: &Arc<ImMessageLogStore>,
) -> Option<String> {
    send_external_runner_terminal_reply_with_receipt(
        client,
        provider,
        event,
        terminal_reply,
        message_log_store,
    )
    .await
    .message_id
}

/// Send an agent reply card. The Feishu provider strips the root title before
/// delivery, while other providers keep their existing card semantics.
pub(super) async fn send_agent_reply_with_title(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    reply_text: &str,
    message_log_store: &Arc<ImMessageLogStore>,
    title: Option<&str>,
) {
    let _ = send_agent_reply_with_title_and_base_dir_receipt(
        client,
        provider,
        event,
        reply_text,
        message_log_store,
        None,
        AgentReplyCardKind::Standard { title },
    )
    .await;
}

pub(super) fn agent_reply_base_dir(
    provider: &ImProviderConfig,
    work_dir: Option<&Path>,
) -> Option<PathBuf> {
    work_dir
        .map(Path::to_path_buf)
        .or_else(|| provider_agent_work_dir(provider))
}

async fn send_agent_reply_with_title_and_base_dir_receipt(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    reply_text: &str,
    message_log_store: &Arc<ImMessageLogStore>,
    work_dir: Option<&Path>,
    card_kind: AgentReplyCardKind<'_>,
) -> AgentReplyReceipt {
    if should_suppress_no_action_reply(reply_text) {
        debug!(
            provider_id = %provider.id,
            event_id = %event.event_id,
            "suppressing agent reply due to NO_ACTION sentinel"
        );
        return AgentReplyReceipt::default();
    }
    if let Some(comment_reply_id) = send_feishu_doc_comment_reply_if_applicable(
        client,
        provider,
        event,
        reply_text,
        message_log_store,
    )
    .await
    {
        return AgentReplyReceipt {
            message_id: comment_reply_id,
            thread_id: None,
        };
    }
    let redacted_reply = maybe_redact_outbound_reply_for_event(provider, event, reply_text);
    let reply_text = redacted_reply.as_ref();
    let non_owner_group = crate::im_gateway::owner_auth::is_non_owner_group_event(provider, event);
    let image_base_dir = agent_reply_base_dir(provider, work_dir);
    let reply_text_for_card = if let Some(feishu) = client.feishu() {
        render_agent_markdown_for_feishu_with_policy(
            &feishu,
            provider,
            reply_text,
            image_base_dir.as_deref(),
            non_owner_group,
        )
        .await
    } else {
        reply_text.to_string()
    };

    let Some(reply_target) = build_agent_reply_target(
        provider,
        event,
        "__agent_reply__",
        "Agent Reply",
        "interactive",
    ) else {
        error!("no reply target to send agent reply");
        return AgentReplyReceipt::default();
    };

    let converted_text =
        crate::im_gateway::markdown_converter::convert_to_feishu_markdown(&reply_text_for_card);
    let card = match card_kind {
        AgentReplyCardKind::ExternalRunnerTerminal(options) => {
            build_external_runner_terminal_card(&converted_text, options.failed)
        }
        AgentReplyCardKind::Standard { title } => {
            let card_title = title.unwrap_or("Bifrost AI");
            serde_json::json!({
                "schema": "2.0",
                "config": {
                    "width_mode": "default",
                    "update_multi": true
                },
                "header": {
                    "template": "blue",
                    "title": {
                        "tag": "plain_text",
                        "content": card_title
                    }
                },
                "body": {
                    "elements": [
                        {
                            "tag": "markdown",
                            "content": converted_text,
                            "element_id": "agent_reply"
                        }
                    ]
                }
            })
        }
    };

    let is_ephemeral_callback =
        crate::im_gateway::feishu::card_action::is_ephemeral_card_callback_event(event);
    let interactive_callback_card_id = (!is_ephemeral_callback)
        .then(|| {
            event
                .message
                .as_ref()
                .filter(|m| m.raw_type.as_deref() == Some("interactive_callback"))
                .and_then(|m| m.parent_id.as_deref())
                .map(str::trim)
                .filter(|id| !id.is_empty())
        })
        .flatten();

    // Ephemeral card callbacks in groups already deleted the temporary card;
    // deliver the command confirmation privately via ephemeral card as well
    // (falling back to a normal reply if ephemeral is unavailable).
    if is_ephemeral_callback
        && matches!(card_kind, AgentReplyCardKind::Standard { .. })
        && event.source.chat_type.as_deref() == Some("group")
    {
        if let (Some(feishu), Some(chat_id), Some(open_id)) = (
            client.feishu(),
            event
                .source
                .chat_id
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty()),
            event
                .source
                .user_id
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty()),
        ) {
            if let Ok(res) = feishu
                .send_ephemeral_card(provider, chat_id, open_id, card.clone())
                .await
            {
                let _ = message_log_store.add(ImMessageLog {
                    id: uuid_short(),
                    provider_id: provider.id.clone(),
                    direction: MessageDirection::Outbound,
                    status: MessageStatus::Success,
                    timestamp: now_ms(),
                    target_id: Some(chat_id.to_string()),
                    target_name: Some("Ephemeral Reply".to_string()),
                    message_id: res.message_id.clone(),
                    msg_type: Some("ephemeral_interactive".to_string()),
                    content_preview: Some(truncate_str(&reply_text_for_card, 200)),
                    content: Some(reply_text_for_card.clone()),
                    trigger: Some("agent".to_string()),
                    error: None,
                    sender_open_id: Some(open_id.to_string()),
                    event_id: Some(event.event_id.clone()),
                    reaction_added: None,
                });
                return AgentReplyReceipt {
                    message_id: res.message_id,
                    thread_id: res.thread_id,
                };
            }
        }
    }

    let thread_reply = resolve_event_thread_reply_target(provider, event);
    let reply_in_thread = thread_reply.is_some();
    let reply_to_message_id = match card_kind {
        AgentReplyCardKind::ExternalRunnerTerminal(options) => options
            .progress_message_id
            .or_else(|| thread_reply.map(|t| t.reply_to_message_id)),
        AgentReplyCardKind::Standard { .. } => thread_reply
            .map(|t| t.reply_to_message_id)
            .or(event.source.message_id.as_deref()),
    };
    let fallback_root_id =
        reply_to_message_id.and_then(|msg_id| event_thread_reply_fallback_root_id(event, msg_id));
    let mut delivered_as_md_file = false;
    let mut send_result = if client.channel_capabilities(provider).compact() {
        let id = format!(
            "reply-{}",
            blake3::hash(format!("{}\0{}", event.event_id, reply_text).as_bytes()).to_hex()
        );
        client
            .send_intent(
                provider,
                &reply_target,
                reply_text,
                Some(&id),
                crate::im_gateway::delivery::Intent::Final,
            )
            .await
    } else if let (Some(feishu), true) = (
        client.feishu(),
        provider.provider_type == ImProviderType::Feishu
            && crate::im_gateway::feishu::feishu_card_exceeds_limit(&card),
    ) {
        send_feishu_reply_as_md_file(
            &feishu,
            provider,
            &reply_target,
            reply_text,
            reply_to_message_id,
            reply_in_thread,
            fallback_root_id,
            &mut delivered_as_md_file,
        )
        .await
    } else if let (AgentReplyCardKind::Standard { .. }, Some(feishu), Some(card_msg_id)) =
        (card_kind, client.feishu(), interactive_callback_card_id)
    {
        match feishu.patch_card(provider, card_msg_id, card.clone()).await {
            Ok(()) => Ok(crate::im_gateway::types::SendResult {
                message_id: Some(card_msg_id.to_string()),
                request_id: None,
                thread_id: None,
            }),
            Err(error) => {
                debug!(
                    provider_id = %provider.id,
                    card_message_id = %card_msg_id,
                    error = %error,
                    "failed to patch interactive choice card in place; falling back to new reply card"
                );
                send_reply_card_with_thread_fallback(
                    client,
                    provider,
                    event,
                    &reply_target,
                    reply_to_message_id,
                    reply_in_thread,
                    card,
                )
                .await
            }
        }
    } else if matches!(card_kind, AgentReplyCardKind::ExternalRunnerTerminal(_)) {
        match (client.feishu(), reply_to_message_id) {
            (Some(feishu), Some(message_id)) => {
                if reply_in_thread {
                    reply_feishu_card_preserving_header_in_thread_with_fallback(
                        &feishu, provider, event, message_id, card,
                    )
                    .await
                } else {
                    feishu
                        .reply_card_preserving_header(provider, message_id, card, None)
                        .await
                }
            }
            (Some(feishu), None) if reply_in_thread => {
                match thread_reply.map(|t| t.reply_to_message_id) {
                    Some(message_id) => {
                        reply_feishu_card_preserving_header_in_thread_with_fallback(
                            &feishu, provider, event, message_id, card,
                        )
                        .await
                    }
                    None => Err(bifrost_core::BifrostError::Config(
                        "Feishu topic terminal reply has no message target".to_string(),
                    )),
                }
            }
            (Some(feishu), None) => {
                feishu
                    .send_card_preserving_header(
                        provider,
                        &reply_target,
                        card,
                        crate::im_gateway::types::SendOptions::default(),
                    )
                    .await
            }
            _ => {
                client
                    .send_reply_card_with_thread(
                        provider,
                        &reply_target,
                        reply_to_message_id,
                        reply_in_thread,
                        card,
                        crate::im_gateway::types::SendOptions::default(),
                    )
                    .await
            }
        }
    } else {
        send_reply_card_with_thread_fallback(
            client,
            provider,
            event,
            &reply_target,
            reply_to_message_id,
            reply_in_thread,
            card,
        )
        .await
    };
    if let (Err(err), Some(feishu)) = (&send_result, client.feishu()) {
        if provider.provider_type == ImProviderType::Feishu
            && crate::im_gateway::feishu::is_feishu_message_oversize_error(err)
        {
            warn!(provider_id = %provider.id, error = %err, "Feishu rejected reply card as oversized; retrying as .md file attachment");
            send_result = send_feishu_reply_as_md_file(
                &feishu,
                provider,
                &reply_target,
                reply_text,
                reply_to_message_id,
                reply_in_thread,
                fallback_root_id,
                &mut delivered_as_md_file,
            )
            .await;
        }
    }

    let (status, message_id, thread_id, error_msg) = match &send_result {
        Ok(r) => (
            MessageStatus::Success,
            r.message_id.clone(),
            r.thread_id.clone(),
            None,
        ),
        Err(e) => (
            MessageStatus::from_error(e),
            None,
            None,
            Some(e.to_string()),
        ),
    };
    let log = ImMessageLog {
        id: uuid_short(),
        provider_id: provider.id.clone(),
        direction: MessageDirection::Outbound,
        status,
        timestamp: now_ms(),
        target_id: Some(reply_target.receive_id.clone()),
        target_name: Some(reply_target.display_name.clone()),
        message_id: message_id.clone(),
        msg_type: Some(if client.channel_capabilities(provider).compact() {
            "text".to_string()
        } else if delivered_as_md_file {
            "file".to_string()
        } else {
            "interactive".to_string()
        }),
        content_preview: Some(truncate_str(&reply_text_for_card, 200)),
        content: Some(reply_text_for_card.clone()),
        trigger: Some("agent".to_string()),
        error: error_msg,
        sender_open_id: None,
        event_id: Some(event.event_id.clone()),
        reaction_added: None,
    };
    if let Err(e) = message_log_store.add(log) {
        error!(error = %e, "failed to store agent outbound message log");
    }

    match send_result {
        Ok(_) => debug!("agent reply sent successfully"),
        Err(e) => error!(error = %e, "failed to send agent reply"),
    }

    AgentReplyReceipt {
        message_id,
        thread_id,
    }
}

#[allow(clippy::too_many_arguments)]
async fn send_feishu_reply_as_md_file(
    feishu: &crate::im_gateway::feishu::FeishuProvider,
    provider: &ImProviderConfig,
    reply_target: &ImTarget,
    reply_text: &str,
    reply_to_message_id: Option<&str>,
    reply_in_thread: bool,
    fallback_reply_to_root_id: Option<&str>,
    delivered_as_md_file: &mut bool,
) -> bifrost_core::Result<crate::im_gateway::types::SendResult> {
    let guide_message = "📄 回复内容较长（已超过飞书单条消息上限），已将完整 Markdown 作为文档 `reply.md` 发送，请点击上方附件查看完整内容。";
    let delivery = feishu
        .send_markdown_as_file_attachment(
            provider,
            reply_target,
            reply_text,
            crate::im_gateway::feishu::FeishuMarkdownOverflowOptions {
                file_name: "reply.md",
                guide_message,
                reply_to_message_id,
                reply_in_thread,
                fallback_reply_to_root_id,
            },
        )
        .await?;
    *delivered_as_md_file = delivery.delivered_as_file();
    Ok(crate::im_gateway::types::SendResult {
        message_id: delivery.primary_message_id().map(ToString::to_string),
        request_id: None,
        thread_id: delivery.primary_thread_id().map(ToString::to_string),
    })
}

#[derive(Clone, Copy)]
enum AgentReplyCardKind<'a> {
    Standard { title: Option<&'a str> },
    ExternalRunnerTerminal(ExternalRunnerTerminalReplyOptions<'a>),
}

#[derive(Clone, Copy)]
struct ExternalRunnerTerminalReplyOptions<'a> {
    failed: bool,
    progress_message_id: Option<&'a str>,
}

fn build_external_runner_terminal_card(converted_text: &str, failed: bool) -> serde_json::Value {
    let (default_title, template, i18n_content) = if failed {
        (
            "Task failed",
            "red",
            serde_json::json!({
                "zh_cn": "任务执行失败",
                "en_us": "Task failed",
                "ja_jp": "タスク実行失敗",
                "zh_hk": "任務執行失敗",
                "zh_tw": "任務執行失敗",
                "id_id": "Tugas gagal",
                "vi_vn": "Tác vụ thất bại",
                "th_th": "งานล้มเหลว",
                "pt_br": "Falha na tarefa",
                "es_es": "Tarea fallida",
                "ko_kr": "작업 실패",
                "de_de": "Aufgabe fehlgeschlagen",
                "fr_fr": "Échec de la tâche",
                "it_it": "Attività non riuscita",
                "ru_ru": "Ошибка выполнения задачи",
                "ms_my": "Tugasan gagal"
            }),
        )
    } else {
        (
            "Task completed",
            "green",
            serde_json::json!({
                "zh_cn": "任务执行结束",
                "en_us": "Task completed",
                "ja_jp": "タスク実行完了",
                "zh_hk": "任務執行完成",
                "zh_tw": "任務執行完成",
                "id_id": "Tugas selesai",
                "vi_vn": "Tác vụ đã hoàn tất",
                "th_th": "งานเสร็จสิ้น",
                "pt_br": "Tarefa concluída",
                "es_es": "Tarea completada",
                "ko_kr": "작업 완료",
                "de_de": "Aufgabe abgeschlossen",
                "fr_fr": "Tâche terminée",
                "it_it": "Attività completata",
                "ru_ru": "Задача завершена",
                "ms_my": "Tugasan selesai"
            }),
        )
    };
    let content = if converted_text.trim().is_empty() {
        "—"
    } else {
        converted_text
    };

    serde_json::json!({
        "schema": "2.0",
        "config": {
            "width_mode": "default",
            "update_multi": true
        },
        "header": {
            "template": template,
            "title": {
                "tag": "plain_text",
                "content": default_title,
                "i18n_content": i18n_content
            }
        },
        "body": {
            "elements": [{
                "tag": "markdown",
                "content": content,
                "element_id": "terminal_reply"
            }]
        }
    })
}

pub(super) async fn send_agent_reply_images(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    reply_target: &crate::im_gateway::types::ImTarget,
    images: &[AgentReplyLocalImage],
    message_log_store: &Arc<ImMessageLogStore>,
) {
    let image_target = crate::im_gateway::types::ImTarget {
        default_msg_type: "image".to_string(),
        ..reply_target.clone()
    };
    for image in images {
        let file_name = image
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("agent-reply-image")
            .to_string();
        let send_uuid = uuid_short();
        let send_result = match upload_agent_reply_image_for_im(client, provider, &image.path).await
        {
            Ok(image_key) => {
                client
                    .send_image(provider, &image_target, &image_key, Some(&send_uuid))
                    .await
            }
            Err(error) => Err(error),
        };

        let (status, message_id, error_msg) = match &send_result {
            Ok(r) => (MessageStatus::Success, r.message_id.clone(), None),
            Err(e) => (MessageStatus::Failed, None, Some(e.to_string())),
        };
        let label = if image.alt.trim().is_empty() {
            file_name.clone()
        } else {
            format!("{} ({})", image.alt.trim(), file_name)
        };
        let log = ImMessageLog {
            id: uuid_short(),
            provider_id: provider.id.clone(),
            direction: MessageDirection::Outbound,
            status,
            timestamp: now_ms(),
            target_id: Some(image_target.receive_id.clone()),
            target_name: Some(image_target.display_name.clone()),
            message_id,
            msg_type: Some("image".to_string()),
            content_preview: Some(format!("[image:{label}]")),
            content: Some(format!("[image:{label}]")),
            trigger: Some("agent".to_string()),
            error: error_msg,
            sender_open_id: None,
            event_id: Some(event.event_id.clone()),
            reaction_added: None,
        };
        if let Err(e) = message_log_store.add(log) {
            error!(error = %e, "failed to store agent outbound image message log");
        }

        match send_result {
            Ok(_) => debug!(path = %image.path.display(), "agent reply image sent successfully"),
            Err(e) => {
                error!(path = %image.path.display(), error = %e, "failed to send agent reply image")
            }
        }
    }
}

/// Send an agent reply with plan progress and tool calls panel (for goal continuation).
/// This sends a card similar to the final response rendering but can be called mid-continuation.
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub(super) async fn send_agent_reply_with_plan(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    reply_text: &str,
    plan_steps: Option<&[PlanStep]>,
    tool_calls_log: &[ToolCallLog],
    title: Option<&str>,
    message_log_store: &Arc<ImMessageLogStore>,
) {
    let image_base_dir = provider_agent_work_dir(provider);
    let reply_text_for_card = if let Some(feishu) = client.feishu() {
        render_agent_markdown_for_feishu(&feishu, provider, reply_text, image_base_dir.as_deref())
            .await
    } else {
        reply_text.to_string()
    };
    let Some(reply_target) = build_agent_reply_target(
        provider,
        event,
        "__agent_reply__",
        "Agent Reply",
        "interactive",
    ) else {
        error!("no reply target to send agent reply");
        return;
    };

    let converted_text =
        crate::im_gateway::markdown_converter::convert_to_feishu_markdown(&reply_text_for_card);
    let mut elements = vec![serde_json::json!({
        "tag": "markdown",
        "content": converted_text,
        "element_id": "agent_reply"
    })];

    // Add plan progress panel if present
    if let Some(steps) = plan_steps {
        let completed = steps
            .iter()
            .filter(|s| matches!(s.status, bifrost_agent::PlanStepStatus::Completed))
            .count();
        let total = steps.len();
        let mut plan_md = String::new();
        for s in steps {
            plan_md.push_str(&format!("{} {}\n", s.status.emoji(), s.step));
        }
        elements.push(serde_json::json!({
            "tag": "collapsible_panel",
            "expanded": true,
            "background_color": "grey",
            "header": {
                "title": {
                    "tag": "plain_text",
                    "content": format!("📋 任务计划（{}/{}）", completed, total)
                }
            },
            "vertical_spacing": "2px",
            "padding": "4px 8px 4px 8px",
            "elements": [{
                "tag": "markdown",
                "content": plan_md
            }]
        }));
    }

    // Add tool calls panel if present
    if !tool_calls_log.is_empty() {
        let mut tool_md = String::new();
        for log in tool_calls_log {
            let icon = if log.success { "✅" } else { "❌" };
            tool_md.push_str(&format!("{} `{}`\n", icon, log.tool_name));
            let result_preview = truncate_str(&log.result, 500);
            tool_md.push_str(&format!("```\n{}\n```\n", result_preview));
        }
        elements.push(serde_json::json!({
            "tag": "collapsible_panel",
            "expanded": false,
            "background_color": "grey",
            "header": {
                "title": {
                    "tag": "plain_text",
                    "content": format!("🔧 工具调用记录（{}次）", tool_calls_log.len())
                }
            },
            "vertical_spacing": "2px",
            "padding": "4px 8px 4px 8px",
            "elements": [{
                "tag": "markdown",
                "content": tool_md
            }]
        }));
    }

    let card_title = title.unwrap_or("Bifrost AI");
    let card = serde_json::json!({
        "schema": "2.0",
        "config": {
            "width_mode": "default",
            "update_multi": true
        },
        "header": {
            "template": "blue",
            "title": {
                "tag": "plain_text",
                "content": card_title
            }
        },
        "body": {
            "elements": elements
        }
    });

    let thread_reply = resolve_event_thread_reply_target(provider, event);
    let send_result = send_reply_card_with_thread_fallback(
        client,
        provider,
        event,
        &reply_target,
        thread_reply
            .map(|t| t.reply_to_message_id)
            .or(event.source.message_id.as_deref()),
        thread_reply.is_some(),
        card,
    )
    .await;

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
        target_id: Some(reply_target.receive_id.clone()),
        target_name: Some(reply_target.display_name.clone()),
        message_id,
        msg_type: Some("interactive".to_string()),
        content_preview: Some(truncate_str(&reply_text_for_card, 200)),
        content: Some(reply_text_for_card.clone()),
        trigger: Some("agent_continuation".to_string()),
        error: error_msg,
        sender_open_id: None,
        event_id: Some(event.event_id.clone()),
        reaction_added: None,
    };
    if let Err(e) = message_log_store.add(log) {
        error!(error = %e, "failed to store agent outbound message log");
    }

    match send_result {
        Ok(_) => debug!("agent reply with plan sent successfully"),
        Err(e) => error!(error = %e, "failed to send agent reply with plan"),
    }
}

/// Best-effort helper to send an error notification card to the provider owner.
#[allow(dead_code)]
pub(super) async fn send_error_card_to_owner(
    feishu: &Arc<crate::im_gateway::feishu::FeishuProvider>,
    provider: &ImProviderConfig,
    error_message: &str,
) {
    let target_open_id = match provider.owner_open_id.as_deref() {
        Some(id) if !id.is_empty() => id,
        _ => return,
    };

    let target = crate::im_gateway::types::ImTarget {
        id: "__error_notify__".to_string(),
        provider_id: provider.id.clone(),
        display_name: "Error Notify".to_string(),
        enabled: true,
        receive_id_type: "open_id".to_string(),
        receive_id: target_open_id.to_string(),
        default_msg_type: "interactive".to_string(),
        created_at: 0,
        updated_at: 0,
    };

    let converted_error =
        crate::im_gateway::markdown_converter::convert_to_feishu_markdown(error_message);
    let card = serde_json::json!({
        "schema": "2.0",
        "config": { "width_mode": "default" },
        "header": {
            "template": "red",
            "title": { "tag": "plain_text", "content": "Agent Runner Error" }
        },
        "body": {
            "elements": [{
                "tag": "markdown",
                "content": converted_error
            }]
        }
    });

    if let Err(e) = feishu
        .send_card(
            provider,
            &target,
            card,
            crate::im_gateway::types::SendOptions::default(),
        )
        .await
    {
        warn!(error = %e, "failed to send error card to owner");
    }
}

pub(super) async fn handle_provider_policy(
    req: Request<Incoming>,
    service: &ImGatewayService,
    id: &str,
) -> Response<BoxBody> {
    match *req.method() {
        Method::GET => {
            let Some(_provider) = service.provider_store.get(id) else {
                return error_response(StatusCode::NOT_FOUND, "Provider not found");
            };
            // Return policy placeholder — policy store will be integrated in future
            json_response(&serde_json::json!({
                "provider_id": id,
                "permissions": [],
                "script_policy_binding": null,
            }))
        }
        Method::PATCH => {
            let _patch: serde_json::Value = match read_body_json(req).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            let Some(_provider) = service.provider_store.get(id) else {
                return error_response(StatusCode::NOT_FOUND, "Provider not found");
            };
            // Policy update placeholder
            json_response(&serde_json::json!({"success": true}))
        }
        _ => method_not_allowed(),
    }
}

pub(super) async fn handle_provider_policy_bind_shell(
    req: Request<Incoming>,
    service: &ImGatewayService,
    id: &str,
) -> Response<BoxBody> {
    if req.method() != Method::POST {
        return method_not_allowed();
    }
    let _body: serde_json::Value = match read_body_json(req).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let Some(_provider) = service.provider_store.get(id) else {
        return error_response(StatusCode::NOT_FOUND, "Provider not found");
    };
    // Bind-shell placeholder
    json_response(&serde_json::json!({"success": true}))
}
