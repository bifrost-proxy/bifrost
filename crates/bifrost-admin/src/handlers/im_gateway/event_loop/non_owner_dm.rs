use std::sync::Arc;

use dashmap::DashMap;
use sha2::Digest as _;
use tokio::sync::Mutex;
use tracing::{debug, error, info, warn};

use super::*;
use crate::im_gateway::feishu::FeishuCreateChatRequest;
use crate::im_gateway::group_context::{
    build_group_session_key, is_feishu_group_event, NonOwnerDmGroupRecord,
};
use crate::im_gateway::types::{ImProviderType, NonOwnerDmPolicy};

/// Default short-window burst reuse duration (2 minutes): rapid follow-up DMs
/// from the same non-owner reuse the freshly created collaboration group
/// instead of creating duplicate groups.
pub(in crate::handlers::im_gateway) const AUTO_GROUP_BURST_REUSE_WINDOW_MS: u64 = 120_000;

/// Internal `raw_digest` marker identifying an inbound event rewritten from a
/// non-owner Feishu P2P DM into its isolated auto-created collaboration group.
pub(in crate::handlers::im_gateway) const NON_OWNER_DM_AUTO_GROUP_DIGEST: &str =
    "non_owner_dm_auto_group";

const MAX_AUTO_GROUP_NAME_CHARS: usize = 60;
const MAX_SUMMARY_PREVIEW_CHARS: usize = 200;

const DENY_REPLY_ZH: &str =
    "当前机器人仅限管理员私聊使用，未开放非管理员私聊。如需协助，请在共同群聊中 @机器人，或联系管理员调整私聊策略。";
const CREATE_GROUP_MISSING_OWNER_REPLY_ZH: &str =
    "当前机器人已启用「非管理员私聊自动建群」策略，但尚未配置管理员（owner_open_id）。出于隐私保护，已拒绝在私聊中直接执行，请联系管理员完成配置后重试。";
const CREATE_GROUP_MISSING_SENDER_REPLY_ZH: &str =
    "出于隐私保护，无法识别当前私聊发起人身份，已停止本次执行。";
const CREATE_GROUP_FAILED_REPLY_ZH: &str =
    "出于隐私保护，当前机器人需要将非管理员私聊自动拉入协作群处理，但自动建群失败，已停止本次私聊执行。请联系管理员检查飞书应用的建群权限（im:chat / im:chat:create）或网络配置后重试。";

/// Per-`(provider_id, sender_open_id)` async lock registry preventing concurrent
/// burst messages from the same non-owner user from racing to create duplicate groups.
#[derive(Default)]
pub(in crate::handlers::im_gateway) struct NonOwnerDmLocks {
    locks: DashMap<(String, String), Arc<Mutex<()>>>,
}

impl NonOwnerDmLocks {
    pub(in crate::handlers::im_gateway) fn lock_for(
        &self,
        provider_id: &str,
        sender_open_id: &str,
    ) -> Arc<Mutex<()>> {
        self.locks
            .entry((provider_id.to_string(), sender_open_id.to_string()))
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }
}

pub(in crate::handlers::im_gateway) struct NonOwnerDmRoutingContext<'a> {
    pub(in crate::handlers::im_gateway) client: &'a ImProviderClient,
    pub(in crate::handlers::im_gateway) provider: &'a ImProviderConfig,
    pub(in crate::handlers::im_gateway) group_context_store: &'a Arc<ImGroupContextStore>,
    pub(in crate::handlers::im_gateway) feishu_group_permission_store:
        &'a Arc<crate::im_gateway::FeishuGroupPermissionStore>,
    pub(in crate::handlers::im_gateway) message_log_store: &'a Arc<ImMessageLogStore>,
    pub(in crate::handlers::im_gateway) locks: &'a NonOwnerDmLocks,
    pub(in crate::handlers::im_gateway) burst_reuse_window_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::handlers::im_gateway) enum NonOwnerDmOutcome {
    /// Normal event processing proceeds unchanged.
    PassThrough,
    /// Non-owner DM was rejected (`deny`) or fail-closed (`create_group` failure).
    /// Caller must complete the event and must NOT trigger any Agent/Worker or
    /// write to the Owner's primary session.
    Blocked,
    /// Non-owner DM was redirected into an isolated private group (`chat_id`).
    /// `event` has been rewritten in-place to target that group.
    RoutedToAutoGroup {
        chat_id: String,
        group_name: String,
        reused_existing: bool,
        opening_message_id: Option<String>,
    },
}

pub(in crate::handlers::im_gateway) fn is_non_owner_dm_auto_group_event(event: &ImEvent) -> bool {
    event.raw_digest.as_deref() == Some(NON_OWNER_DM_AUTO_GROUP_DIGEST)
}

/// Evaluate and enforce `ImProviderConfig::non_owner_dm_policy` for Feishu P2P
/// inbound events before mailbox dispatch or any Agent/Worker execution.
pub(in crate::handlers::im_gateway) async fn handle_non_owner_dm_policy(
    ctx: &NonOwnerDmRoutingContext<'_>,
    event: &mut ImEvent,
) -> NonOwnerDmOutcome {
    if ctx.provider.provider_type != ImProviderType::Feishu
        || is_feishu_group_event(event)
        || is_feishu_doc_comment_event(event)
    {
        return NonOwnerDmOutcome::PassThrough;
    }

    let owner_id = ctx
        .provider
        .owner_open_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let sender_id = event
        .source
        .user_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);

    // Owner DM always passes through regardless of `non_owner_dm_policy`.
    if let (Some(owner), Some(sender)) = (owner_id, sender_id.as_deref()) {
        if owner == sender {
            return NonOwnerDmOutcome::PassThrough;
        }
    }

    match ctx.provider.effective_non_owner_dm_policy() {
        NonOwnerDmPolicy::Allow => NonOwnerDmOutcome::PassThrough,
        NonOwnerDmPolicy::Deny => {
            // Preserve first-time initialization when `owner_open_id` has not been bound yet.
            let Some(owner) = owner_id else {
                return NonOwnerDmOutcome::PassThrough;
            };
            let sender = sender_id.as_deref().unwrap_or("");
            info!(
                provider_id = %event.provider_id,
                event_id = %event.event_id,
                sender_open_id = %sender,
                owner_open_id = %owner,
                "rejecting P2P message from non-owner user (non_owner_dm_policy=deny)"
            );
            record_rejected_dm_log(
                ctx.message_log_store,
                event,
                sender,
                format!("rejected: sender {sender} is not owner (non_owner_dm_policy=deny)"),
            );
            send_agent_reply(
                ctx.client,
                ctx.provider,
                event,
                DENY_REPLY_ZH,
                ctx.message_log_store,
            )
            .await;
            NonOwnerDmOutcome::Blocked
        }
        NonOwnerDmPolicy::CreateGroup => {
            let Some(owner) = owner_id else {
                warn!(
                    provider_id = %event.provider_id,
                    event_id = %event.event_id,
                    sender_open_id = ?sender_id,
                    "fail-closed: non_owner_dm_policy=create_group requires owner_open_id"
                );
                record_rejected_dm_log(
                    ctx.message_log_store,
                    event,
                    sender_id.as_deref().unwrap_or(""),
                    "fail-closed: non_owner_dm_policy=create_group requires owner_open_id"
                        .to_string(),
                );
                send_agent_reply(
                    ctx.client,
                    ctx.provider,
                    event,
                    CREATE_GROUP_MISSING_OWNER_REPLY_ZH,
                    ctx.message_log_store,
                )
                .await;
                return NonOwnerDmOutcome::Blocked;
            };
            let Some(sender) = sender_id.as_deref() else {
                warn!(
                    provider_id = %event.provider_id,
                    event_id = %event.event_id,
                    "fail-closed: non_owner_dm_policy=create_group missing sender open_id"
                );
                record_rejected_dm_log(
                    ctx.message_log_store,
                    event,
                    "",
                    "fail-closed: non_owner_dm_policy=create_group missing sender open_id"
                        .to_string(),
                );
                send_agent_reply(
                    ctx.client,
                    ctx.provider,
                    event,
                    CREATE_GROUP_MISSING_SENDER_REPLY_ZH,
                    ctx.message_log_store,
                )
                .await;
                return NonOwnerDmOutcome::Blocked;
            };
            handle_create_group_dm(ctx, event, owner, sender).await
        }
    }
}

async fn handle_create_group_dm(
    ctx: &NonOwnerDmRoutingContext<'_>,
    event: &mut ImEvent,
    owner_open_id: &str,
    sender_open_id: &str,
) -> NonOwnerDmOutcome {
    // Expand merge_forward / interactive card while the event still carries its
    // original P2P chat_id & message_id.
    expand_inbound(ctx.client, ctx.provider, event).await;

    let original_p2p_event = event.clone();
    let source_message_id = event
        .source
        .message_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(event.event_id.as_str())
        .to_string();

    let (resolved_name, display_name) =
        resolve_requester_display_name(ctx.client, ctx.provider, event, sender_open_id).await;

    let sender_lock = ctx.locks.lock_for(&ctx.provider.id, sender_open_id);
    let (chat_id, group_name, reused_existing) = {
        let _guard = sender_lock.lock().await;
        let now = now_ms();

        // 1. Exact idempotency check by triggering message ID.
        let existing = match ctx
            .group_context_store
            .non_owner_dm_group_by_source_message(&ctx.provider.id, &source_message_id)
        {
            Ok(Some(record)) => Some(record),
            Ok(None) => {
                // 2. Short-window burst reuse for rapid sequential DMs from the same sender.
                let since_ms = now.saturating_sub(ctx.burst_reuse_window_ms);
                match ctx.group_context_store.recent_non_owner_dm_group(
                    &ctx.provider.id,
                    sender_open_id,
                    since_ms,
                ) {
                    Ok(record) => record,
                    Err(error) => {
                        warn!(
                            provider_id = %ctx.provider.id,
                            sender_open_id,
                            error = %error,
                            "failed to query recent non-owner DM auto-group"
                        );
                        None
                    }
                }
            }
            Err(error) => {
                warn!(
                    provider_id = %ctx.provider.id,
                    sender_open_id,
                    error = %error,
                    "failed to query non-owner DM auto-group idempotency record"
                );
                None
            }
        };

        if let Some(record) = existing {
            let _ = ctx.group_context_store.touch_non_owner_dm_group(
                &ctx.provider.id,
                &record.chat_id,
                now,
            );
            (record.chat_id, record.group_name, true)
        } else {
            let planned_name = build_auto_group_name(&display_name);
            let digest = sha2::Sha256::digest(format!(
                "{}:non_owner_dm:{}",
                ctx.provider.id, source_message_id
            ));
            let uuid = format!("bifrost-dm-{}", &format!("{digest:x}")[..32]);
            let mut create_req = FeishuCreateChatRequest::private_group(
                planned_name,
                owner_open_id,
                vec![owner_open_id.to_string(), sender_open_id.to_string()],
                Some(uuid),
            );
            create_req.description = Some(format!(
                "由 {display_name} 通过私聊发起的隔离协作任务群（已自动拉入管理员以保护隐私）"
            ));

            let created = match ctx
                .client
                .create_feishu_chat(ctx.provider, &create_req)
                .await
            {
                Ok(created) => created,
                Err(error) => {
                    error!(
                        provider_id = %ctx.provider.id,
                        event_id = %event.event_id,
                        sender_open_id,
                        owner_open_id,
                        error = %error,
                        "fail-closed: Feishu create_chat failed for non-owner DM"
                    );
                    record_rejected_dm_log(
                        ctx.message_log_store,
                        &original_p2p_event,
                        sender_open_id,
                        format!("fail-closed: auto create_group failed: {error}"),
                    );
                    send_agent_reply(
                        ctx.client,
                        ctx.provider,
                        &original_p2p_event,
                        CREATE_GROUP_FAILED_REPLY_ZH,
                        ctx.message_log_store,
                    )
                    .await;
                    return NonOwnerDmOutcome::Blocked;
                }
            };

            let record = NonOwnerDmGroupRecord {
                provider_id: ctx.provider.id.clone(),
                chat_id: created.chat_id.clone(),
                requester_open_id: sender_open_id.to_string(),
                owner_open_id: owner_open_id.to_string(),
                source_message_id: source_message_id.clone(),
                group_name: created.name.clone(),
                created_at: now,
                updated_at: now,
            };
            if let Err(error) = ctx.group_context_store.save_non_owner_dm_group(&record) {
                warn!(
                    provider_id = %ctx.provider.id,
                    chat_id = %created.chat_id,
                    error = %error,
                    "failed to persist non-owner DM auto-group mapping"
                );
            }
            // Auto-allow the newly created collaboration group in feishu_group_permission
            // so it is never intercepted or spammed with missing-scope warnings.
            let perm_key = ctx
                .feishu_group_permission_store
                .legacy_check_key(&ctx.provider.id, &created.chat_id);
            if let Err(error) = ctx.feishu_group_permission_store.mark_granted(
                &perm_key,
                &ctx.provider.id,
                &created.chat_id,
                "non-owner-dm-auto-group",
            ) {
                warn!(
                    provider_id = %ctx.provider.id,
                    chat_id = %created.chat_id,
                    error = %error,
                    "failed to mark auto-created group allowed in permission store"
                );
            }

            info!(
                provider_id = %ctx.provider.id,
                chat_id = %created.chat_id,
                group_name = %created.name,
                sender_open_id,
                owner_open_id,
                "created isolated Feishu collaboration group for non-owner DM"
            );
            (created.chat_id, created.name, false)
        }
    };

    // Send opening / context-handoff message inside the collaboration group.
    let request_summary = summarize_dm_request(event);
    let opening_text = if reused_existing {
        format!(
            "收到 <at id=\"{sender_open_id}\"></at> 通过私聊补充的后续消息，已同步至本协作群继续处理：\n> {request_summary}"
        )
    } else {
        format!(
            "已由 <at id=\"{sender_open_id}\"></at>（{display_name}）通过私聊发起协作任务。出于隐私保护，已自动创建独立协作群并邀请管理员 <at id=\"{owner_open_id}\"></at> 加入知晓。\n\n**原始需求摘要**：\n> {request_summary}\n\n机器人已在本群直接启动独立任务对话，处理结果将回复在本群内。"
        )
    };
    let group_target = ImTarget {
        id: format!("__non_owner_dm_group__:{chat_id}"),
        provider_id: ctx.provider.id.clone(),
        display_name: group_name.clone(),
        receive_id_type: "chat_id".to_string(),
        receive_id: chat_id.clone(),
        default_msg_type: "interactive".to_string(),
        enabled: true,
        created_at: 0,
        updated_at: 0,
    };
    let opening_send = ctx
        .client
        .send_text(ctx.provider, &group_target, &opening_text)
        .await;
    let opening_message_id = match &opening_send {
        Ok(res) => res.message_id.clone(),
        Err(error) => {
            warn!(
                provider_id = %ctx.provider.id,
                chat_id = %chat_id,
                error = %error,
                "failed to send opening handoff message to auto-created group"
            );
            None
        }
    };
    let _ = ctx.message_log_store.add(ImMessageLog {
        id: uuid_short(),
        provider_id: ctx.provider.id.clone(),
        direction: MessageDirection::Outbound,
        status: if opening_send.is_ok() {
            MessageStatus::Success
        } else {
            MessageStatus::Failed
        },
        timestamp: now_ms(),
        target_id: Some(chat_id.clone()),
        target_name: Some(group_name.clone()),
        message_id: opening_message_id.clone(),
        msg_type: Some(outbound_log_msg_type(ctx.provider, "text")),
        content_preview: Some(opening_text.clone()),
        content: Some(opening_text),
        trigger: Some("non_owner_dm_auto_group_opening".to_string()),
        error: opening_send.err().map(|e| e.to_string()),
        sender_open_id: None,
        event_id: Some(original_p2p_event.event_id.clone()),
        reaction_added: None,
    });

    // Notify the requester in the original P2P chat to move to the new group.
    let p2p_guidance = if reused_existing {
        format!(
            "已将您的后续消息同步至协作群「{group_name}」继续处理，请移步群聊查看回复与继续沟通。"
        )
    } else {
        format!("出于隐私保护，已自动创建协作群「{group_name}」并拉入管理员，您的任务已在新群中开始处理，请移步群聊继续沟通。")
    };
    send_agent_reply(
        ctx.client,
        ctx.provider,
        &original_p2p_event,
        &p2p_guidance,
        ctx.message_log_store,
    )
    .await;

    // Rewrite `event` in-place to route the original request (text + images/files)
    // directly into the isolated collaboration group without leaking into Owner DM.
    event.source.chat_id = Some(chat_id.clone());
    event.source.chat_type = Some("group".to_string());
    // Clear the P2P message_id so outbound replies post directly to the new group
    // chat_id instead of attempting to reply to the P2P message.
    event.source.message_id = None;
    if event
        .source
        .user_name
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
    {
        if let Some(name) = resolved_name {
            event.source.user_name = Some(name);
        }
    }
    if let Some(message) = event.message.as_mut() {
        message.parent_id = None;
        message.root_id = None;
        message.thread_id = None;
    }
    event.raw_digest = Some(NON_OWNER_DM_AUTO_GROUP_DIGEST.to_string());

    // Record the routed request in the group's message ledger using a synthetic
    // group-scoped message ID so subsequent group turns see the initial context.
    let mut ledger_event = event.clone();
    ledger_event.source.message_id = Some(
        opening_message_id
            .clone()
            .unwrap_or_else(|| format!("dm-handoff-{source_message_id}")),
    );
    if let Err(error) = ctx
        .group_context_store
        .record_event(&ledger_event, "non_owner_dm_auto_group")
    {
        debug!(
            provider_id = %ctx.provider.id,
            chat_id = %chat_id,
            error = %error,
            "failed to record routed non-owner DM in group ledger"
        );
    }
    let _ =
        ctx.group_context_store
            .set_chat_name(&ctx.provider.id, &chat_id, &group_name, now_ms());

    NonOwnerDmOutcome::RoutedToAutoGroup {
        chat_id,
        group_name,
        reused_existing,
        opening_message_id,
    }
}

/// Build an isolated group `PreparedInboundDispatch` for an event rewritten from
/// a non-owner DM into an auto-created collaboration group (no manual `@bot` needed).
pub(in crate::handlers::im_gateway) fn prepare_auto_group_inbound_dispatch(
    provider: &ImProviderConfig,
    event: &ImEvent,
    group_context_store: &ImGroupContextStore,
) -> PreparedInboundDispatch {
    let chat_id = event.source.chat_id.as_deref().unwrap_or("unknown");
    let group_name = group_context_store
        .chat_name(&provider.id, chat_id)
        .ok()
        .flatten()
        .unwrap_or_else(|| chat_id.to_string());
    let sender_id = event.source.user_id.as_deref().unwrap_or("unknown");
    let sender_name = event
        .source
        .user_name
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or("");
    let raw_text = event
        .message
        .as_ref()
        .map(agent_message_text)
        .unwrap_or_default();
    let trimmed_raw = raw_text.trim();
    let message_text = if trimmed_raw.starts_with('/') {
        trimmed_raw.to_string()
    } else {
        let attributed_line = format!("<at id={sender_id}>{sender_name}</at>：{raw_text}");
        format!(
            "当前群聊：{group_name}（{chat_id}）\n当前用户指令（由非管理员私聊自动转入隔离协作群）：\n{attributed_line}"
        )
    };
    let session_key = apply_provider_mode_session_key_prefix(
        provider,
        build_group_session_key(&provider.id, chat_id),
    );
    PreparedInboundDispatch {
        message_text,
        session_key,
        group_turn_id: None,
        reset_group_context: false,
        direct_reply: None,
        thread_anchor_message_id: None,
        thread_fallback_message: None,
        referenced_images: Vec::new(),
        referenced_files: Vec::new(),
        attachment_notices: Vec::new(),
        priority_worker_task_id: None,
    }
}

async fn resolve_requester_display_name(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    sender_open_id: &str,
) -> (Option<String>, String) {
    if let Some(name) = event
        .source
        .user_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return (Some(name.to_string()), name.to_string());
    }
    if let Some(feishu) = client.feishu() {
        match feishu
            .fetch_user_display_name(provider, sender_open_id)
            .await
        {
            Ok(Some(name)) => return (Some(name.clone()), name),
            Ok(None) => {}
            Err(error) => {
                debug!(
                    provider_id = %provider.id,
                    sender_open_id,
                    error = %error,
                    "best-effort Feishu user display name lookup failed; falling back to open_id"
                );
            }
        }
    }
    (None, abbreviate_open_id(sender_open_id))
}

pub(in crate::handlers::im_gateway) fn abbreviate_open_id(open_id: &str) -> String {
    let trimmed = open_id.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 12 {
        return trimmed.to_string();
    }
    let prefix: String = chars[..6].iter().collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}…{suffix}")
}

pub(in crate::handlers::im_gateway) fn build_auto_group_name(display_name: &str) -> String {
    let clean: String = display_name
        .chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>()
        .trim()
        .to_string();
    let label = if clean.is_empty() {
        "成员".to_string()
    } else {
        clean
    };
    let full = format!("协作任务 · {label}");
    if full.chars().count() <= MAX_AUTO_GROUP_NAME_CHARS {
        full
    } else {
        let truncated: String = full.chars().take(MAX_AUTO_GROUP_NAME_CHARS - 1).collect();
        format!("{truncated}…")
    }
}

fn summarize_dm_request(event: &ImEvent) -> String {
    let Some(message) = event.message.as_ref() else {
        return "（无文本内容）".to_string();
    };
    let single_line = message
        .text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if !single_line.is_empty() {
        if single_line.chars().count() <= MAX_SUMMARY_PREVIEW_CHARS {
            single_line
        } else {
            let truncated: String = single_line
                .chars()
                .take(MAX_SUMMARY_PREVIEW_CHARS - 1)
                .collect();
            format!("{truncated}…")
        }
    } else if !message.images.is_empty() || !message.files.is_empty() {
        format!(
            "（包含 {} 张图片、{} 个附件）",
            message.images.len(),
            message.files.len()
        )
    } else {
        "（无文本内容）".to_string()
    }
}

fn record_rejected_dm_log(
    message_log_store: &Arc<ImMessageLogStore>,
    event: &ImEvent,
    sender_open_id: &str,
    error_message: String,
) {
    let log = ImMessageLog {
        id: uuid_short(),
        provider_id: event.provider_id.clone(),
        direction: MessageDirection::Inbound,
        status: MessageStatus::Rejected,
        timestamp: now_ms(),
        target_id: event.source.chat_id.clone(),
        target_name: None,
        message_id: event.source.message_id.clone(),
        msg_type: event.message.as_ref().and_then(|m| m.raw_type.clone()),
        content_preview: event.message.as_ref().map(inbound_message_preview),
        content: event.message.as_ref().map(|message| message.text.clone()),
        trigger: Some("websocket".to_string()),
        error: Some(error_message),
        sender_open_id: (!sender_open_id.is_empty()).then(|| sender_open_id.to_string()),
        event_id: Some(event.event_id.clone()),
        reaction_added: None,
    };
    let _ = message_log_store.add(log);
}
