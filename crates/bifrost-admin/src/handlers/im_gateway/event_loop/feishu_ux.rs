use super::*;

pub(super) const WELCOME_COOLDOWN_MS: u64 = 24 * 60 * 60 * 1000;
const BOT_JOIN_COOLDOWN_USER_KEY: &str = "__bot_join__";
const MAX_NEW_MEMBER_WELCOMES_PER_EVENT: usize = 5;

/// Refresh the persistent `p2p_chat_id` cache on P2P events and backfill
/// `event.source.chat_id` for `application.bot.menu_v6` events that omit it.
pub(super) fn refresh_or_backfill_p2p_chat_id(
    event: &mut ImEvent,
    provider: &ImProviderConfig,
    group_context_store: &ImGroupContextStore,
) {
    if provider.provider_type != ImProviderType::Feishu {
        return;
    }
    if event.source.chat_type.as_deref() != Some("p2p") {
        return;
    }
    let user_id = event
        .source
        .user_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string);
    let chat_id = event
        .source
        .chat_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string);

    match (user_id, chat_id) {
        (Some(open_id), Some(p2p_chat_id)) => {
            if let Err(error) = group_context_store.upsert_feishu_p2p_chat(
                &provider.id,
                &open_id,
                &p2p_chat_id,
                now_ms(),
            ) {
                warn!(
                    provider_id = %provider.id,
                    open_id = %open_id,
                    error = %error,
                    "failed to persist Feishu p2p_chat_id cache"
                );
            }
        }
        (Some(open_id), None)
            if event.event_type == crate::im_gateway::feishu::BOT_MENU_EVENT_TYPE =>
        {
            match group_context_store.feishu_p2p_chat_id(&provider.id, &open_id) {
                Ok(Some(cached_chat_id)) => {
                    debug!(
                        provider_id = %provider.id,
                        open_id = %open_id,
                        chat_id = %cached_chat_id,
                        "backfilled cached p2p_chat_id for Feishu bot.menu event"
                    );
                    event.source.chat_id = Some(cached_chat_id);
                }
                Ok(None) => {}
                Err(error) => {
                    warn!(
                        provider_id = %provider.id,
                        open_id = %open_id,
                        error = %error,
                        "failed to read cached Feishu p2p_chat_id"
                    );
                }
            }
        }
        _ => {}
    }
}

/// Delete an ephemeral Feishu card after the user clicks an option on it so
/// group chats stay completely clutter-free.
pub(super) async fn cleanup_ephemeral_card_if_needed(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
) {
    if provider.provider_type != ImProviderType::Feishu
        || !crate::im_gateway::feishu::card_action::is_ephemeral_card_callback_event(event)
    {
        return;
    }
    let Some(feishu) = client.feishu() else {
        return;
    };
    let Some(card_msg_id) = event
        .message
        .as_ref()
        .and_then(|msg| msg.parent_id.as_deref())
        .map(str::trim)
        .filter(|v| !v.is_empty())
    else {
        return;
    };
    if let Err(error) = feishu.delete_ephemeral_card(provider, card_msg_id).await {
        debug!(
            provider_id = %provider.id,
            message_id = card_msg_id,
            error = %error,
            "best-effort delete_ephemeral_card failed after callback"
        );
    }
}

/// Handle `/task_stop <task_id>` emitted from Worker progress card buttons or
/// slash commands without waking an LLM turn.
pub(super) async fn handle_task_stop_command(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    task_id: &str,
    manager_context: Option<&EventLoopManagerContext>,
    message_log_store: &Arc<ImMessageLogStore>,
) {
    if let Some(owner_id) = provider
        .owner_open_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        if event.source.user_id.as_deref().map(str::trim) != Some(owner_id) {
            send_agent_ephemeral_or_reply(
                client,
                provider,
                event,
                "仅当前 Provider 的 owner 可停止 Worker 任务。",
                message_log_store,
                None,
            )
            .await;
            return;
        }
    }
    let reply = stop_worker_task_with_context(provider, task_id, manager_context).await;
    send_agent_ephemeral_or_reply(client, provider, event, &reply, message_log_store, None).await;
}

async fn stop_worker_task_with_context(
    provider: &ImProviderConfig,
    task_id: &str,
    manager_context: Option<&EventLoopManagerContext>,
) -> String {
    let Some(mctx) = manager_context else {
        return "❌ 当前事件循环未启用 Agent Manager 上下文。".to_string();
    };
    match mctx.manager_store.get_task(task_id) {
        Ok(Some(task)) if task.provider_id != provider.id => {
            return format!("❌ 任务 `{task_id}` 不属于当前 Provider。");
        }
        Ok(None) => return format!("❌ 未找到 Worker 任务 `{task_id}`。"),
        Err(error) => return format!("❌ 读取 Worker 任务失败：{error}"),
        Ok(Some(_)) => {}
    }

    if let Some(service) = mctx.service.as_ref() {
        return match manager::stop_manager_task_by_id(service, task_id).await {
            Ok((_, _, task)) => format!("🛑 已停止 Worker `{}`（{}）。", task.task_id, task.name),
            Err((_, error)) => format!("❌ 停止 Worker `{task_id}` 失败：{error}"),
        };
    }

    if let Ok(Some(task)) = mctx.manager_store.get_task(task_id) {
        let _ = crate::im_gateway::external_cli::request_managed_session_stop(
            crate::im_gateway::external_cli::default_runs_root(),
            &task.worker_session_key,
        )
        .await;
        let now = now_ms();
        let _ = mctx.manager_store.update_task_state(
            &task.task_id,
            crate::im_gateway::ManagerTaskStatus::Stopped,
            None,
            None,
            None,
            Some("Stopped by user"),
            None,
            Some(now),
            now,
        );
        return format!("🛑 已请求停止 Worker `{}`（{}）。", task.task_id, task.name);
    }
    format!("❌ 未找到 Worker 任务 `{task_id}`。")
}

/// Deterministic fast-path for `/tasks` and `/schedules` (triggered by Feishu
/// bot floating menu or slash command) without consuming LLM tokens.
pub(super) async fn handle_manager_quick_list_command(
    trimmed: &str,
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    manager_context: Option<&EventLoopManagerContext>,
    schedule_store: &Arc<ImScheduleStore>,
    message_log_store: &Arc<ImMessageLogStore>,
) -> bool {
    if trimmed == "/tasks" {
        let reply = format_manager_tasks_summary(provider, manager_context);
        send_agent_ephemeral_or_reply(
            client,
            provider,
            event,
            &reply,
            message_log_store,
            Some(FollowUpContext::Status),
        )
        .await;
        return true;
    }
    if trimmed == "/schedules" {
        let reply = format_provider_schedules_summary(provider, schedule_store);
        send_agent_ephemeral_or_reply(
            client,
            provider,
            event,
            &reply,
            message_log_store,
            Some(FollowUpContext::Status),
        )
        .await;
        return true;
    }
    false
}

fn format_manager_tasks_summary(
    provider: &ImProviderConfig,
    manager_context: Option<&EventLoopManagerContext>,
) -> String {
    let Some(mctx) = manager_context else {
        return "📋 当前未启用 Agent Manager 任务列表。".to_string();
    };
    let filter = crate::im_gateway::ManagerTaskFilter {
        provider_id: Some(provider.id.clone()),
        limit: Some(15),
        ..Default::default()
    };
    let tasks = match mctx.manager_store.list_tasks(&filter) {
        Ok(tasks) => tasks,
        Err(error) => return format!("❌ 读取 Worker 任务列表失败：{error}"),
    };
    if tasks.is_empty() {
        return "📋 当前没有记录中的 Worker 任务。".to_string();
    }
    let active_count = tasks.iter().filter(|t| t.status.is_active()).count();
    let mut lines = vec![format!(
        "**📋 Worker 任务列表**（活跃 {} / 最近 {} 条）",
        active_count,
        tasks.len()
    )];
    for task in tasks.iter().take(10) {
        let icon = match task.status {
            crate::im_gateway::ManagerTaskStatus::Queued => "🕒",
            crate::im_gateway::ManagerTaskStatus::Running => "🔄",
            crate::im_gateway::ManagerTaskStatus::NeedsInput => "❓",
            crate::im_gateway::ManagerTaskStatus::Completed => "✅",
            crate::im_gateway::ManagerTaskStatus::Failed => "❌",
            crate::im_gateway::ManagerTaskStatus::Stopped => "⏹",
            crate::im_gateway::ManagerTaskStatus::Archived => "📦",
        };
        lines.push(format!(
            "- {icon} `{}` · {} · `{}`",
            task.task_id,
            truncate_str(&task.name, 40),
            task.status.as_str()
        ));
    }
    lines.join("\n")
}

fn format_provider_schedules_summary(
    provider: &ImProviderConfig,
    schedule_store: &Arc<ImScheduleStore>,
) -> String {
    let schedules: Vec<_> = schedule_store
        .list()
        .into_iter()
        .filter(|s| {
            s.message_channel.as_ref().map(|ch| ch.provider_id.as_str())
                == Some(provider.id.as_str())
                || s.manager
                    .as_ref()
                    .and_then(|m| m.parent_session_key.as_deref())
                    .is_some_and(|sk| sk.starts_with(&format!("im:{}:", provider.id)))
        })
        .collect();
    if schedules.is_empty() {
        return "⏰ 当前 Provider 下暂无定时任务。".to_string();
    }
    let enabled_count = schedules.iter().filter(|s| s.enabled).count();
    let mut lines = vec![format!(
        "**⏰ 定时任务列表**（启用 {} / 共 {} 条）",
        enabled_count,
        schedules.len()
    )];
    for sched in schedules.iter().take(15) {
        let icon = if sched.enabled { "🟢" } else { "⚪" };
        let trigger_desc = match &sched.trigger {
            crate::im_gateway::types::ScheduleTrigger::Cron { expr, timezone } => {
                format!("cron `{expr}` ({timezone})")
            }
            crate::im_gateway::types::ScheduleTrigger::Interval { every_ms } => {
                format!("每 {}s", every_ms / 1000)
            }
            crate::im_gateway::types::ScheduleTrigger::Once { run_at } => {
                format!("单次 @{run_at}")
            }
        };
        lines.push(format!(
            "- {icon} **{}** (`{}`) · {}",
            truncate_str(&sched.name, 40),
            sched.id,
            trigger_desc
        ));
    }
    lines.join("\n")
}

// ---------------------------------------------------------------------------
// P1-5: Deterministic Reaction Handler
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReactionActionOutcome {
    IgnoredNotBotMessage,
    IgnoredUnauthorized,
    StoppedWorker,
    StoppedSession,
    NoActiveTaskToStop,
    Pinned,
    PinDegraded,
    LoggedFeedbackOnly,
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_feishu_reaction_event(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &mut ImEvent,
    group_context_store: &Arc<ImGroupContextStore>,
    message_log_store: &Arc<ImMessageLogStore>,
    agent_session_manager: &Arc<ImAgentSessionManager>,
    progress_registry: &Arc<ImAgentProgressRegistry>,
    manager_context: Option<&EventLoopManagerContext>,
) -> ReactionActionOutcome {
    let Some(feishu) = client.feishu() else {
        return ReactionActionOutcome::IgnoredNotBotMessage;
    };
    let Some(message_id) = event
        .source
        .message_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string)
    else {
        return ReactionActionOutcome::IgnoredNotBotMessage;
    };
    let emoji_type = event
        .message
        .as_ref()
        .and_then(|msg| msg.raw_content.as_ref())
        .and_then(|raw| raw.pointer("/reaction_type/emoji_type"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or_default()
        .to_string();
    let operator_open_id = event
        .source
        .user_id
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_string();

    // 1. Hydrate target message via cached OpenAPI lookup + local evidence.
    let fetched = feishu
        .fetch_message_cached(provider, &message_id)
        .await
        .ok();
    let local_anchor = group_context_store
        .feishu_message_anchor(&provider.id, &message_id)
        .ok()
        .flatten();
    let worker_anchor = manager_context.and_then(|mctx| {
        mctx.manager_store
            .resolve_worker_anchor(&provider.id, &[message_id.as_str()])
            .ok()
            .flatten()
    });
    let (active_progress_session, progress_initiator) = match progress_registry
        .session_and_initiator_for_feishu_message(&message_id)
        .await
    {
        Some((sk, initiator)) => (Some(sk), initiator),
        None => (None, None),
    };
    let outbound_log_match = message_log_store.list().into_iter().any(|log| {
        log.provider_id == provider.id
            && log.direction == MessageDirection::Outbound
            && log.message_id.as_deref() == Some(message_id.as_str())
    });

    // Determine whether the reacted message belongs to THIS bot.
    let is_own_bot_message = if local_anchor.is_some()
        || worker_anchor.is_some()
        || active_progress_session.is_some()
        || outbound_log_match
    {
        true
    } else if let Some(ref msg) = fetched {
        let is_app_sender = msg
            .sender_type
            .as_deref()
            .is_some_and(|st| st.eq_ignore_ascii_case("app"));
        if !is_app_sender {
            false
        } else {
            let app_id = provider.app_id.as_deref().unwrap_or_default().trim();
            let bot_open_id = feishu
                .fetch_bot_identity(provider)
                .await
                .ok()
                .map(|id| id.open_id);
            (!app_id.is_empty() && msg.sender_id == app_id)
                || bot_open_id
                    .as_deref()
                    .is_some_and(|bid| !bid.is_empty() && msg.sender_id == bid)
        }
    } else {
        false
    };

    if !is_own_bot_message {
        debug!(
            provider_id = %provider.id,
            message_id = %message_id,
            emoji_type = %emoji_type,
            operator_open_id = %operator_open_id,
            "ignoring reaction on message not sent by this bot"
        );
        return ReactionActionOutcome::IgnoredNotBotMessage;
    }

    // 2. Backfill real chat_id & chat_type (no hardcoded `p2p`).
    let resolved_chat_id = fetched
        .as_ref()
        .map(|m| m.chat_id.trim())
        .filter(|v| !v.is_empty())
        .map(ToString::to_string)
        .or_else(|| local_anchor.as_ref().map(|a| a.chat_id.clone()));
    if let Some(ref chat_id) = resolved_chat_id {
        event.source.chat_id = Some(chat_id.clone());
        let resolved_chat_type = match feishu.fetch_chat_info(provider, chat_id).await {
            Ok(info) => match info.chat_mode.as_deref() {
                Some("p2p") => "p2p".to_string(),
                Some(_) => "group".to_string(),
                None => infer_chat_type_from_local_state(
                    provider,
                    chat_id,
                    &operator_open_id,
                    group_context_store,
                    local_anchor.as_ref(),
                ),
            },
            Err(_) => infer_chat_type_from_local_state(
                provider,
                chat_id,
                &operator_open_id,
                group_context_store,
                local_anchor.as_ref(),
            ),
        };
        event.source.chat_type = Some(resolved_chat_type);
    }

    let is_owner = provider
        .owner_open_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .is_none_or(|owner| owner == operator_open_id);

    let is_owner_or_initiator = is_owner
        || progress_initiator
            .as_deref()
            .is_some_and(|initiator| !initiator.is_empty() && initiator == operator_open_id);

    // 3. Deterministic quick-action semantics (zero LLM tokens).
    let upper = emoji_type.to_ascii_uppercase();
    match upper.as_str() {
        "CROSSMARK" | "NO" | "STOP" => {
            if !is_owner_or_initiator {
                debug!(
                    provider_id = %provider.id,
                    message_id = %message_id,
                    operator_open_id = %operator_open_id,
                    "ignoring stop reaction from non-owner/non-initiator"
                );
                return ReactionActionOutcome::IgnoredUnauthorized;
            }
            if let Some((_, worker_task)) = worker_anchor {
                let reply =
                    stop_worker_task_with_context(provider, &worker_task.task_id, manager_context)
                        .await;
                send_agent_ephemeral_or_reply(
                    client,
                    provider,
                    event,
                    &reply,
                    message_log_store,
                    None,
                )
                .await;
                return ReactionActionOutcome::StoppedWorker;
            }
            let target_session_key = active_progress_session
                .or_else(|| local_anchor.as_ref().map(|a| a.source_session_key.clone()));
            if let Some(session_key) = target_session_key {
                match request_agent_stop(agent_session_manager, &session_key).await {
                    Ok(true) => {
                        send_agent_ephemeral_or_reply(
                            client,
                            provider,
                            event,
                            "🛑 已通过表情指令请求停止当前任务。",
                            message_log_store,
                            None,
                        )
                        .await;
                        return ReactionActionOutcome::StoppedSession;
                    }
                    Ok(false) => {
                        return ReactionActionOutcome::NoActiveTaskToStop;
                    }
                    Err(error) => {
                        warn!(
                            provider_id = %provider.id,
                            session_key = %session_key,
                            error = %error,
                            "failed to stop session from reaction"
                        );
                        return ReactionActionOutcome::NoActiveTaskToStop;
                    }
                }
            }
            ReactionActionOutcome::NoActiveTaskToStop
        }
        "PIN" => {
            if event.source.chat_type.as_deref() == Some("p2p") && !is_owner {
                return ReactionActionOutcome::IgnoredUnauthorized;
            }
            match feishu.create_pin(provider, &message_id).await {
                Ok(_) => {
                    info!(
                        provider_id = %provider.id,
                        chat_id = ?event.source.chat_id,
                        message_id = %message_id,
                        operator_open_id = %operator_open_id,
                        "pinned bot message via PIN reaction"
                    );
                    ReactionActionOutcome::Pinned
                }
                Err(error) => {
                    warn!(
                        provider_id = %provider.id,
                        chat_id = ?event.source.chat_id,
                        message_id = %message_id,
                        error = %error,
                        "PIN reaction could not pin message (missing scope or admin role); degrading gracefully"
                    );
                    ReactionActionOutcome::PinDegraded
                }
            }
        }
        "THUMBSUP" | "THUMBSDOWN" | "THUMB_UP" | "THUMB_DOWN" => {
            info!(
                provider_id = %provider.id,
                chat_id = ?event.source.chat_id,
                chat_type = ?event.source.chat_type,
                message_id = %message_id,
                operator_open_id = %operator_open_id,
                emoji_type = %emoji_type,
                "recorded user feedback reaction on bot message (not forwarded to LLM)"
            );
            ReactionActionOutcome::LoggedFeedbackOnly
        }
        _ => {
            debug!(
                provider_id = %provider.id,
                chat_id = ?event.source.chat_id,
                message_id = %message_id,
                emoji_type = %emoji_type,
                "ignoring non-actionable reaction on bot message"
            );
            ReactionActionOutcome::LoggedFeedbackOnly
        }
    }
}

fn infer_chat_type_from_local_state(
    provider: &ImProviderConfig,
    chat_id: &str,
    operator_open_id: &str,
    group_context_store: &ImGroupContextStore,
    anchor: Option<&crate::im_gateway::group_context::FeishuMessageAnchor>,
) -> String {
    if let Some(a) = anchor {
        if a.source_session_key.contains(":group:") {
            return "group".to_string();
        }
    }
    if group_context_store
        .feishu_p2p_chat_id(&provider.id, operator_open_id)
        .ok()
        .flatten()
        .as_deref()
        == Some(chat_id)
    {
        return "p2p".to_string();
    }
    if group_context_store
        .chat_name(&provider.id, chat_id)
        .ok()
        .flatten()
        .is_some()
    {
        return "group".to_string();
    }
    "group".to_string()
}

// ---------------------------------------------------------------------------
// P1-6: Welcome Cards (P2P Enter / Bot Joined Group / New Group Member)
// ---------------------------------------------------------------------------

/// Build a zero-LLM-token P2P welcome card showing current Runner, Model,
/// Work Dir, Active Worker count, and a compact quick-action button bar.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_feishu_p2p_welcome_card(
    provider: &ImProviderConfig,
    chat_id: &str,
    user_id: &str,
    runner_label: &str,
    model_label: &str,
    work_dir: &str,
    active_workers: usize,
    now: u64,
) -> serde_json::Value {
    let mut lines = vec![
        "**👋 欢迎回到 Bifrost AI**".to_string(),
        String::new(),
        format!("- **当前 Runner**：`{runner_label}`"),
        format!("- **当前模型**：`{model_label}`"),
        format!("- **工作目录**：`{work_dir}`"),
    ];
    if provider.is_manager_mode() {
        lines.push(format!("- **活跃 Worker**：`{active_workers}` 个"));
    }
    lines.push(String::new());
    lines.push("直接发消息即可开始对话，或使用下方快捷按钮：".to_string());
    let markdown =
        crate::im_gateway::markdown_converter::convert_to_feishu_markdown(&lines.join("\n"));

    let mut elements = vec![serde_json::json!({
        "tag": "markdown",
        "element_id": "welcome_summary",
        "content": markdown
    })];
    let binding = crate::im_gateway::feishu::card_action::FeishuChoiceCardBinding {
        provider_id: provider.id.clone(),
        chat_id: chat_id.to_string(),
        chat_type: "p2p".to_string(),
        user_id: user_id.to_string(),
    };
    if let Some(bar) = crate::im_gateway::feishu::card_action::build_feishu_quick_action_bar(
        "welcome_actions",
        &binding,
        &[
            crate::im_gateway::feishu::card_action::FeishuQuickActionButton {
                label: "📊 状态".to_string(),
                command: "/status".to_string(),
                danger: false,
            },
            crate::im_gateway::feishu::card_action::FeishuQuickActionButton {
                label: "🔄 切模型".to_string(),
                command: "/model".to_string(),
                danger: false,
            },
            crate::im_gateway::feishu::card_action::FeishuQuickActionButton {
                label: "❓ 帮助".to_string(),
                command: "/help".to_string(),
                danger: false,
            },
        ],
        now,
        provider.secret_ref.as_deref(),
    ) {
        elements.push(bar);
    }

    serde_json::json!({
        "schema": "2.0",
        "config": {
            "width_mode": "default",
            "update_multi": true
        },
        "body": {
            "elements": elements
        }
    })
}

pub(super) fn build_feishu_group_onboarding_card() -> serde_json::Value {
    let md = "**🤖 Bifrost AI 群聊上手指南**\n\n\
              - **发起对话**：在群内 `@机器人` + 你的问题或任务\n\
              - **常用指令**：`/status`（状态）、`/model`（切模型）、`/effort`（思考强度）、`/resume`（恢复会话）、`/help`（完整帮助）\n\
              - **防刷屏保护**：群内配置与帮助卡片默认仅对触发人可见（临时卡片），选完自动收起\n\
              - **话题协作**：在机器人进度卡下直接回复或开话题，可持续跟进同一上下文";
    crate::im_gateway::feishu::build_markdown_card(md)
}

pub(super) fn build_feishu_member_welcome_card(member_name: Option<&str>) -> serde_json::Value {
    let greeting = member_name
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|name| format!("**👋 欢迎 {name} 加入本群！**"))
        .unwrap_or_else(|| "**👋 欢迎加入本群！**".to_string());
    let md = format!(
        "{greeting}\n\n\
         本群已接入 Bifrost AI，随时 `@机器人` 即可协作：\n\
         - 发送 `@机器人 /help` 查看可用命令（仅你可见，不会打扰群成员）\n\
         - 在进度卡下回复或开话题可继续追问当前任务"
    );
    crate::im_gateway::feishu::build_markdown_card(&md)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_feishu_p2p_entered_event(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    group_context_store: &Arc<ImGroupContextStore>,
    agent_config_store: &Arc<ImAgentConfigStore>,
    external_cli_config_store: &Arc<crate::im_gateway::external_cli::ExternalCliConfigStore>,
    message_log_store: &Arc<ImMessageLogStore>,
    manager_context: Option<&EventLoopManagerContext>,
) -> bool {
    if provider.provider_type != ImProviderType::Feishu {
        return false;
    }
    let Some(chat_id) = event
        .source
        .chat_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    else {
        return false;
    };
    let Some(user_id) = event
        .source
        .user_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    else {
        return false;
    };
    let now = now_ms();
    let _ = group_context_store.upsert_feishu_p2p_chat(&provider.id, user_id, chat_id, now);

    // Owner boundary: do not welcome non-owner users in P2P.
    if let Some(owner_id) = provider
        .owner_open_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        if user_id != owner_id {
            return false;
        }
    }

    // Skip if user already had inbound P2P interaction within the last 24h
    // (ignoring unrelated group messages so group activity never suppresses P2P welcome).
    let recent_inbound = message_log_store.list().into_iter().any(|log| {
        log.provider_id == provider.id
            && log.direction == MessageDirection::Inbound
            && log.sender_open_id.as_deref() == Some(user_id)
            && (log.target_id.is_none() || log.target_id.as_deref() == Some(chat_id))
            && now.saturating_sub(log.timestamp) < WELCOME_COOLDOWN_MS
    });
    if recent_inbound {
        return false;
    }

    match group_context_store.try_claim_welcome_cooldown(
        &provider.id,
        chat_id,
        user_id,
        WELCOME_COOLDOWN_MS,
        now,
    ) {
        Ok(true) => {}
        Ok(false) => return false,
        Err(error) => {
            warn!(provider_id = %provider.id, error = %error, "failed to check P2P welcome cooldown");
            return false;
        }
    }

    let agent_config = effective_agent_config_for_provider(&agent_config_store.load(), provider);
    let ext_config = external_cli_config_store.load();
    let session_key = session_key_for_provider_event(provider, event);
    let runner_override = group_context_store
        .runner_id_by_session(&session_key)
        .ok()
        .flatten();
    let status_ctx = resolve_im_status_runtime_context(
        &agent_config,
        &ext_config,
        &provider.id,
        &session_key,
        runner_override.as_deref(),
    );
    let runner_label = status_ctx
        .runner_id
        .as_deref()
        .or(status_ctx.runner_type.as_deref())
        .unwrap_or("default");
    let model_label = status_ctx.model.as_deref().unwrap_or("Runner 默认");
    let work_dir = group_context_store
        .work_dir_by_session(&session_key)
        .ok()
        .flatten()
        .unwrap_or_else(|| agent_config.resolve_work_dir())
        .display()
        .to_string();
    let active_workers = manager_context
        .and_then(|mctx| {
            mctx.manager_store
                .list_tasks(&crate::im_gateway::ManagerTaskFilter {
                    provider_id: Some(provider.id.clone()),
                    limit: Some(50),
                    ..Default::default()
                })
                .ok()
        })
        .map(|tasks| tasks.iter().filter(|t| t.status.is_active()).count())
        .unwrap_or(0);

    let card = build_feishu_p2p_welcome_card(
        provider,
        chat_id,
        user_id,
        runner_label,
        model_label,
        &work_dir,
        active_workers,
        now,
    );
    let target = ImTarget {
        id: format!("__welcome_p2p__:{chat_id}"),
        provider_id: provider.id.clone(),
        display_name: "P2P Welcome".to_string(),
        receive_id_type: "chat_id".to_string(),
        receive_id: chat_id.to_string(),
        default_msg_type: "interactive".to_string(),
        enabled: true,
        created_at: now,
        updated_at: now,
    };
    match client
        .send_card(
            provider,
            &target,
            card,
            crate::im_gateway::types::SendOptions::default(),
        )
        .await
    {
        Ok(res) => {
            let _ = message_log_store.add(ImMessageLog {
                id: uuid_short(),
                provider_id: provider.id.clone(),
                direction: MessageDirection::Outbound,
                status: MessageStatus::Success,
                timestamp: now,
                target_id: Some(chat_id.to_string()),
                target_name: Some("P2P Welcome".to_string()),
                message_id: res.message_id.clone(),
                msg_type: Some("interactive".to_string()),
                content_preview: Some("欢迎回到 Bifrost AI".to_string()),
                content: Some("欢迎回到 Bifrost AI".to_string()),
                trigger: Some("welcome_p2p".to_string()),
                error: None,
                sender_open_id: None,
                event_id: Some(event.event_id.clone()),
                reaction_added: None,
            });
            push_feishu_follow_up_best_effort(
                client,
                provider,
                event,
                res.message_id.as_deref(),
                FollowUpContext::Welcome,
            )
            .await;
            true
        }
        Err(error) => {
            debug!(
                provider_id = %provider.id,
                chat_id,
                error = %error,
                "failed to send P2P welcome card"
            );
            false
        }
    }
}

/// Send a concise group onboarding card once permission self-check passes on
/// `im.chat.member.bot.added_v1` (protected by 24h persistent cooldown).
pub(super) async fn send_feishu_group_onboarding_card(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    group_context_store: &Arc<ImGroupContextStore>,
    message_log_store: &Arc<ImMessageLogStore>,
) -> bool {
    if provider.provider_type != ImProviderType::Feishu {
        return false;
    }
    let Some(chat_id) = event
        .source
        .chat_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    else {
        return false;
    };
    let now = now_ms();
    match group_context_store.try_claim_welcome_cooldown(
        &provider.id,
        chat_id,
        BOT_JOIN_COOLDOWN_USER_KEY,
        WELCOME_COOLDOWN_MS,
        now,
    ) {
        Ok(true) => {}
        Ok(false) => return false,
        Err(error) => {
            warn!(provider_id = %provider.id, chat_id, error = %error, "failed to check group onboarding cooldown");
            return false;
        }
    }
    let target = ImTarget {
        id: format!("__group_onboarding__:{chat_id}"),
        provider_id: provider.id.clone(),
        display_name: "Group Onboarding".to_string(),
        receive_id_type: "chat_id".to_string(),
        receive_id: chat_id.to_string(),
        default_msg_type: "interactive".to_string(),
        enabled: true,
        created_at: now,
        updated_at: now,
    };
    let card = build_feishu_group_onboarding_card();
    match client
        .send_card(
            provider,
            &target,
            card,
            crate::im_gateway::types::SendOptions::default(),
        )
        .await
    {
        Ok(res) => {
            let _ = message_log_store.add(ImMessageLog {
                id: uuid_short(),
                provider_id: provider.id.clone(),
                direction: MessageDirection::Outbound,
                status: MessageStatus::Success,
                timestamp: now,
                target_id: Some(chat_id.to_string()),
                target_name: Some("Group Onboarding".to_string()),
                message_id: res.message_id,
                msg_type: Some("interactive".to_string()),
                content_preview: Some("Bifrost AI 群聊上手指南".to_string()),
                content: Some("Bifrost AI 群聊上手指南".to_string()),
                trigger: Some("welcome_group_bot_added".to_string()),
                error: None,
                sender_open_id: None,
                event_id: Some(event.event_id.clone()),
                reaction_added: None,
            });
            true
        }
        Err(error) => {
            debug!(
                provider_id = %provider.id,
                chat_id,
                error = %error,
                "failed to send group onboarding card"
            );
            false
        }
    }
}

/// Send an ephemeral welcome card visible ONLY to each newly joined member in a
/// standard / thread-style group. Pure `topic` groups and ephemeral failures
/// are skipped silently to guarantee zero group spam.
pub(super) async fn handle_feishu_group_member_added_event(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    group_context_store: &Arc<ImGroupContextStore>,
    message_log_store: &Arc<ImMessageLogStore>,
) -> usize {
    if provider.provider_type != ImProviderType::Feishu {
        return 0;
    }
    let Some(feishu) = client.feishu() else {
        return 0;
    };
    let Some(chat_id) = event
        .source
        .chat_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    else {
        return 0;
    };
    if !feishu_group_allows_ephemeral(&feishu, provider, chat_id).await {
        debug!(
            provider_id = %provider.id,
            chat_id,
            "skipping member welcome card in pure topic group"
        );
        return 0;
    }

    let mut members: Vec<(String, Option<String>)> = Vec::new();
    if let Some(users) = event
        .message
        .as_ref()
        .and_then(|msg| msg.raw_content.as_ref())
        .and_then(|raw| raw.get("users"))
        .and_then(serde_json::Value::as_array)
    {
        for user in users {
            let open_id = user
                .pointer("/user_id/open_id")
                .or_else(|| user.pointer("/user_id/user_id"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty());
            if let Some(id) = open_id {
                let name = user
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(ToString::to_string);
                if !members.iter().any(|(existing, _)| existing == id) {
                    members.push((id.to_string(), name));
                }
            }
        }
    }
    if members.is_empty() {
        if let Some(id) = event
            .source
            .user_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            members.push((id.to_string(), event.source.user_name.clone()));
        }
    }

    let now = now_ms();
    let mut sent = 0usize;
    for (open_id, name) in members.into_iter().take(MAX_NEW_MEMBER_WELCOMES_PER_EVENT) {
        let allowed = match group_context_store.try_claim_welcome_cooldown(
            &provider.id,
            chat_id,
            &open_id,
            WELCOME_COOLDOWN_MS,
            now,
        ) {
            Ok(allowed) => allowed,
            Err(error) => {
                warn!(provider_id = %provider.id, chat_id, open_id, error = %error, "failed to check member welcome cooldown");
                false
            }
        };
        if !allowed {
            continue;
        }
        let card = build_feishu_member_welcome_card(name.as_deref());
        match feishu
            .send_ephemeral_card(provider, chat_id, &open_id, card)
            .await
        {
            Ok(res) => {
                sent += 1;
                let _ = message_log_store.add(ImMessageLog {
                    id: uuid_short(),
                    provider_id: provider.id.clone(),
                    direction: MessageDirection::Outbound,
                    status: MessageStatus::Success,
                    timestamp: now,
                    target_id: Some(chat_id.to_string()),
                    target_name: Some("Member Welcome (Ephemeral)".to_string()),
                    message_id: res.message_id,
                    msg_type: Some("ephemeral_interactive".to_string()),
                    content_preview: Some("欢迎加入本群".to_string()),
                    content: Some("欢迎加入本群".to_string()),
                    trigger: Some("welcome_group_member_added".to_string()),
                    error: None,
                    sender_open_id: Some(open_id),
                    event_id: Some(event.event_id.clone()),
                    reaction_added: None,
                });
            }
            Err(error) => {
                debug!(
                    provider_id = %provider.id,
                    chat_id,
                    open_id,
                    error = %error,
                    "ephemeral member welcome failed; skipping to avoid group spam"
                );
            }
        }
    }
    sent
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::{BodyExt, Full};
    use hyper::{body::Bytes, service::service_fn, Request, Response};
    use hyper_util::rt::TokioIo;
    use std::sync::Mutex as StdMutex;

    struct MockFeishuServer {
        base_url: String,
        calls: Arc<StdMutex<Vec<(String, String, serde_json::Value)>>>,
        handle: tokio::task::JoinHandle<()>,
    }

    impl Drop for MockFeishuServer {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    async fn spawn_ux_mock_server(pin_code: i64) -> MockFeishuServer {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}/open-apis");
        let calls = Arc::new(StdMutex::new(
            Vec::<(String, String, serde_json::Value)>::new(),
        ));
        let rec = Arc::clone(&calls);

        let handle = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let rec = Arc::clone(&rec);
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(
                            io,
                            service_fn(move |req: Request<hyper::body::Incoming>| {
                                let rec = Arc::clone(&rec);
                                async move {
                                    let method = req.method().as_str().to_string();
                                    let path = req
                                        .uri()
                                        .path_and_query()
                                        .map(|pq| pq.as_str().to_string())
                                        .unwrap_or_default();
                                    let bytes = req
                                        .into_body()
                                        .collect()
                                        .await
                                        .map(|c| c.to_bytes())
                                        .unwrap_or_default();
                                    let body: serde_json::Value =
                                        serde_json::from_slice(&bytes).unwrap_or_default();
                                    rec.lock().unwrap().push((method.clone(), path.clone(), body));

                                    let resp = if path.contains("/auth/v3/tenant_access_token") {
                                        serde_json::json!({"code": 0, "tenant_access_token": "tok", "expire": 7200})
                                    } else if path.contains("/bot/v3/info") {
                                        serde_json::json!({"code": 0, "bot": {"open_id": "ou_bot_self", "app_name": "Bifrost"}})
                                    } else if path.contains("/im/v1/chats/oc_group_std?") {
                                        serde_json::json!({"code": 0, "data": {"chat_id": "oc_group_std", "name": "Std", "chat_mode": "group"}})
                                    } else if path.contains("/im/v1/chats/oc_group_topic?") {
                                        serde_json::json!({"code": 0, "data": {"chat_id": "oc_group_topic", "name": "Topic", "chat_mode": "topic"}})
                                    } else if path.contains("/im/v1/chats/oc_p2p_1?") {
                                        serde_json::json!({"code": 0, "data": {"chat_id": "oc_p2p_1", "chat_mode": "p2p"}})
                                    } else if path.contains("/im/v1/messages/om_bot_msg") && method == "GET" {
                                        serde_json::json!({
                                            "code": 0,
                                            "data": {"items": [{
                                                "message_id": "om_bot_msg",
                                                "chat_id": "oc_group_std",
                                                "msg_type": "interactive",
                                                "sender": {"id": "cli_ux", "sender_type": "app"},
                                                "body": {"content": "{}"}
                                            }]}
                                        })
                                    } else if path.contains("/im/v1/messages/om_human_msg") && method == "GET" {
                                        serde_json::json!({
                                            "code": 0,
                                            "data": {"items": [{
                                                "message_id": "om_human_msg",
                                                "chat_id": "oc_group_std",
                                                "msg_type": "text",
                                                "sender": {"id": "ou_colleague", "sender_type": "user"},
                                                "body": {"content": "{\"text\":\"hi\"}"}
                                            }]}
                                        })
                                    } else if path.ends_with("/ephemeral/v1/send") {
                                        serde_json::json!({"code": 0, "data": {"message_id": "om_eph_sent"}})
                                    } else if path.ends_with("/ephemeral/v1/delete")
                                        || path.contains("/push_follow_up")
                                    {
                                        serde_json::json!({"code": 0})
                                    } else if path.ends_with("/im/v1/pins") && method == "POST" {
                                        if pin_code == 0 {
                                            serde_json::json!({"code": 0, "data": {"pin": {"message_id": "om_bot_msg"}}})
                                        } else {
                                            serde_json::json!({"code": pin_code, "msg": "permission denied"})
                                        }
                                    } else if path.contains("/im/v1/messages") && method == "POST" {
                                        serde_json::json!({"code": 0, "data": {"message_id": "om_reply_1"}})
                                    } else {
                                        serde_json::json!({"code": 0})
                                    };
                                    Ok::<_, hyper::Error>(Response::new(Full::new(Bytes::from(
                                        resp.to_string(),
                                    ))))
                                }
                            }),
                        )
                        .await;
                });
            }
        });

        MockFeishuServer {
            base_url,
            calls,
            handle,
        }
    }

    fn test_provider(base_url: &str) -> ImProviderConfig {
        let mut p = crate::handlers::im_gateway::tests::test_provider();
        p.id = "feishu-ux-test".to_string();
        p.base_url = Some(base_url.to_string());
        p.app_id = Some("cli_ux".to_string());
        p.secret_ref = Some("secret-ux".to_string());
        p.owner_open_id = Some("ou_owner".to_string());
        p
    }

    #[tokio::test]
    async fn bot_menu_backfills_p2p_chat_id_and_supports_open_id_choice_card_fallback() {
        let server = spawn_ux_mock_server(0).await;
        let temp = tempfile::tempdir().unwrap();
        let service = ImGatewayService::new(temp.path());
        let provider = test_provider(&server.base_url);
        let client =
            ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));

        // 1. Without cached p2p_chat_id: bot.menu choice card sends via open_id
        let mut menu_evt = ImEvent {
            event_id: "evt_menu_1".to_string(),
            provider_id: provider.id.clone(),
            provider_type: ImProviderType::Feishu,
            event_type: crate::im_gateway::feishu::BOT_MENU_EVENT_TYPE.to_string(),
            source: crate::im_gateway::types::ImEventSource {
                chat_id: None,
                chat_type: Some("p2p".to_string()),
                user_id: Some("ou_owner".to_string()),
                sender_type: Some("user".to_string()),
                ..Default::default()
            },
            message: Some(crate::im_gateway::types::ImEventMessage {
                text: "/model".to_string(),
                raw_type: Some("bot_menu".to_string()),
                ..Default::default()
            }),
            received_at: now_ms(),
            raw_digest: None,
        };
        refresh_or_backfill_p2p_chat_id(&mut menu_evt, &provider, &service.group_context_store);
        assert_eq!(menu_evt.source.chat_id, None);
        assert!(
            send_feishu_choice_card(
                &client,
                &provider,
                &menu_evt,
                "请选择模型",
                vec![
                    crate::im_gateway::feishu::card_action::FeishuChoiceCardOption {
                        label: "Sonnet".to_string(),
                        command: "/model sonnet".to_string(),
                    }
                ],
                &service.message_log_store,
            )
            .await
        );
        {
            let calls = server.calls.lock().unwrap();
            let send = calls
                .iter()
                .find(|(m, p, _)| m == "POST" && p.contains("receive_id_type=open_id"))
                .expect("open_id choice card send");
            assert_eq!(send.2["receive_id"], "ou_owner");
        }

        // 2. Receiving a normal P2P message caches p2p_chat_id, then bot.menu backfills it
        let mut p2p_msg = menu_evt.clone();
        p2p_msg.event_type = "message.receive".to_string();
        p2p_msg.source.chat_id = Some("oc_p2p_1".to_string());
        refresh_or_backfill_p2p_chat_id(&mut p2p_msg, &provider, &service.group_context_store);

        let mut menu_evt_2 = menu_evt;
        refresh_or_backfill_p2p_chat_id(&mut menu_evt_2, &provider, &service.group_context_store);
        assert_eq!(menu_evt_2.source.chat_id.as_deref(), Some("oc_p2p_1"));
    }

    #[tokio::test]
    async fn ephemeral_group_cards_delete_on_callback_and_fallback_in_topic_groups() {
        let server = spawn_ux_mock_server(0).await;
        let temp = tempfile::tempdir().unwrap();
        let service = ImGatewayService::new(temp.path());
        let provider = test_provider(&server.base_url);
        let client =
            ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));

        // Standard group -> uses ephemeral for choice card and /help
        let std_event = ImEvent {
            event_id: "evt_grp_1".to_string(),
            provider_id: provider.id.clone(),
            provider_type: ImProviderType::Feishu,
            event_type: "message.receive".to_string(),
            source: crate::im_gateway::types::ImEventSource {
                chat_id: Some("oc_group_std".to_string()),
                chat_type: Some("group".to_string()),
                user_id: Some("ou_owner".to_string()),
                message_id: Some("om_src_1".to_string()),
                ..Default::default()
            },
            message: None,
            received_at: now_ms(),
            raw_digest: None,
        };
        assert!(
            send_feishu_choice_card(
                &client,
                &provider,
                &std_event,
                "请选择",
                vec![
                    crate::im_gateway::feishu::card_action::FeishuChoiceCardOption {
                        label: "GPT".to_string(),
                        command: "/model gpt-5.4".to_string(),
                    }
                ],
                &service.message_log_store,
            )
            .await
        );
        send_agent_ephemeral_or_reply(
            &client,
            &provider,
            &std_event,
            "帮助信息",
            &service.message_log_store,
            Some(FollowUpContext::Help),
        )
        .await;

        // Clicking the ephemeral card calls delete_ephemeral_card
        let cb_event = ImEvent {
            message: Some(crate::im_gateway::types::ImEventMessage {
                text: "/model gpt-5.4".to_string(),
                raw_type: Some("interactive_callback".to_string()),
                raw_content: Some(serde_json::json!({"ephemeral": true})),
                parent_id: Some("om_eph_sent".to_string()),
                ..Default::default()
            }),
            ..std_event.clone()
        };
        cleanup_ephemeral_card_if_needed(&client, &provider, &cb_event).await;

        // Topic group -> skips ephemeral, uses regular reply
        let mut topic_event = std_event;
        topic_event.source.chat_id = Some("oc_group_topic".to_string());
        send_agent_ephemeral_or_reply(
            &client,
            &provider,
            &topic_event,
            "话题群帮助",
            &service.message_log_store,
            None,
        )
        .await;

        let calls = server.calls.lock().unwrap();
        let eph_sends = calls
            .iter()
            .filter(|(_, p, _)| p.ends_with("/ephemeral/v1/send"))
            .count();
        assert_eq!(eph_sends, 2);
        assert!(calls.iter().any(|(_, p, body)| {
            p.ends_with("/ephemeral/v1/delete") && body["message_id"] == "om_eph_sent"
        }));
        assert!(calls.iter().any(|(m, p, _)| {
            m == "POST" && (p.contains("/reply") || p.contains("receive_id_type=chat_id"))
        }));
        // Group chat must never trigger push_follow_up
        assert!(!calls.iter().any(|(_, p, _)| p.contains("push_follow_up")));
    }

    #[tokio::test]
    async fn reaction_handler_filters_non_bot_messages_and_runs_deterministic_shortcuts() {
        let server = spawn_ux_mock_server(0).await;
        let temp = tempfile::tempdir().unwrap();
        let service = Arc::new(ImGatewayService::new(temp.path()));
        let provider = test_provider(&server.base_url);
        let client =
            ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));
        let mctx = EventLoopManagerContext {
            data_dir: temp.path().to_path_buf(),
            proxy_port: None,
            manager_store: Arc::clone(&service.manager_store),
            service: Some(Arc::clone(&service)),
        };

        let make_react = |msg_id: &str, emoji: &str, user: &str| ImEvent {
            event_id: format!("ev_{msg_id}_{emoji}_{user}"),
            provider_id: provider.id.clone(),
            provider_type: ImProviderType::Feishu,
            event_type: crate::im_gateway::feishu::MESSAGE_REACTION_CREATED_EVENT_TYPE.to_string(),
            source: crate::im_gateway::types::ImEventSource {
                chat_id: None,
                chat_type: None,
                user_id: Some(user.to_string()),
                message_id: Some(msg_id.to_string()),
                ..Default::default()
            },
            message: Some(crate::im_gateway::types::ImEventMessage {
                text: format!("[reaction] {emoji}"),
                raw_type: Some("reaction".to_string()),
                raw_content: Some(serde_json::json!({
                    "message_id": msg_id,
                    "reaction_type": { "emoji_type": emoji }
                })),
                parent_id: Some(msg_id.to_string()),
                ..Default::default()
            }),
            received_at: now_ms(),
            raw_digest: None,
        };

        // 1. Reaction on human message is ignored (never sent to LLM)
        let mut human_react = make_react("om_human_msg", "THUMBSUP", "ou_owner");
        assert_eq!(
            handle_feishu_reaction_event(
                &client,
                &provider,
                &mut human_react,
                &service.group_context_store,
                &service.message_log_store,
                &service.agent_session_manager,
                &service.progress_registry,
                Some(&mctx),
            )
            .await,
            ReactionActionOutcome::IgnoredNotBotMessage
        );

        // 2. Non-owner CrossMark on bot message is ignored
        let mut intruder_stop = make_react("om_bot_msg", "CrossMark", "ou_colleague");
        assert_eq!(
            handle_feishu_reaction_event(
                &client,
                &provider,
                &mut intruder_stop,
                &service.group_context_store,
                &service.message_log_store,
                &service.agent_session_manager,
                &service.progress_registry,
                Some(&mctx),
            )
            .await,
            ReactionActionOutcome::IgnoredUnauthorized
        );
        // True group ownership was hydrated!
        assert_eq!(
            intruder_stop.source.chat_id.as_deref(),
            Some("oc_group_std")
        );
        assert_eq!(intruder_stop.source.chat_type.as_deref(), Some("group"));

        // 3. THUMBSUP on bot message logs feedback only (zero LLM calls)
        let mut thumb = make_react("om_bot_msg", "THUMBSUP", "ou_owner");
        assert_eq!(
            handle_feishu_reaction_event(
                &client,
                &provider,
                &mut thumb,
                &service.group_context_store,
                &service.message_log_store,
                &service.agent_session_manager,
                &service.progress_registry,
                Some(&mctx),
            )
            .await,
            ReactionActionOutcome::LoggedFeedbackOnly
        );

        // 4. PIN on bot message pins it
        let mut pin = make_react("om_bot_msg", "PIN", "ou_owner");
        assert_eq!(
            handle_feishu_reaction_event(
                &client,
                &provider,
                &mut pin,
                &service.group_context_store,
                &service.message_log_store,
                &service.agent_session_manager,
                &service.progress_registry,
                Some(&mctx),
            )
            .await,
            ReactionActionOutcome::Pinned
        );

        // 5. Missing permission on PIN degrades gracefully
        let denied_server = spawn_ux_mock_server(232055).await;
        let denied_provider = test_provider(&denied_server.base_url);
        let mut pin_denied = make_react("om_bot_msg", "PIN", "ou_owner");
        assert_eq!(
            handle_feishu_reaction_event(
                &client,
                &denied_provider,
                &mut pin_denied,
                &service.group_context_store,
                &service.message_log_store,
                &service.agent_session_manager,
                &service.progress_registry,
                Some(&mctx),
            )
            .await,
            ReactionActionOutcome::PinDegraded
        );
    }

    #[tokio::test]
    async fn welcome_cards_enforce_cooldown_push_follow_up_and_skip_topic_group() {
        let server = spawn_ux_mock_server(0).await;
        let temp = tempfile::tempdir().unwrap();
        let service = ImGatewayService::new(temp.path());
        let provider = test_provider(&server.base_url);
        let client =
            ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));

        // 1. P2P entered -> sends welcome card + follow-up, caches p2p_chat_id, second enter suppressed
        let p2p_enter = ImEvent {
            event_id: "evt_p2p_1".to_string(),
            provider_id: provider.id.clone(),
            provider_type: ImProviderType::Feishu,
            event_type: crate::im_gateway::feishu::P2P_CHAT_ENTERED_EVENT_TYPE.to_string(),
            source: crate::im_gateway::types::ImEventSource {
                chat_id: Some("oc_p2p_1".to_string()),
                chat_type: Some("p2p".to_string()),
                user_id: Some("ou_owner".to_string()),
                ..Default::default()
            },
            message: None,
            received_at: now_ms(),
            raw_digest: None,
        };
        assert!(
            handle_feishu_p2p_entered_event(
                &client,
                &provider,
                &p2p_enter,
                &service.group_context_store,
                &service.agent_config_store,
                &service.external_cli_config_store,
                &service.message_log_store,
                None,
            )
            .await
        );
        assert_eq!(
            service
                .group_context_store
                .feishu_p2p_chat_id(&provider.id, "ou_owner")
                .unwrap()
                .as_deref(),
            Some("oc_p2p_1")
        );
        // Immediate re-enter is suppressed by 24h cooldown
        assert!(
            !handle_feishu_p2p_entered_event(
                &client,
                &provider,
                &p2p_enter,
                &service.group_context_store,
                &service.agent_config_store,
                &service.external_cli_config_store,
                &service.message_log_store,
                None,
            )
            .await
        );

        // 2. Group member added in standard group -> ephemeral welcome per member
        let member_evt = ImEvent {
            event_id: "evt_mem_1".to_string(),
            provider_id: provider.id.clone(),
            provider_type: ImProviderType::Feishu,
            event_type: crate::im_gateway::feishu::GROUP_MEMBER_ADDED_EVENT_TYPE.to_string(),
            source: crate::im_gateway::types::ImEventSource {
                chat_id: Some("oc_group_std".to_string()),
                chat_type: Some("group".to_string()),
                user_id: Some("ou_new_1".to_string()),
                ..Default::default()
            },
            message: Some(crate::im_gateway::types::ImEventMessage {
                raw_content: Some(serde_json::json!({
                    "chat_id": "oc_group_std",
                    "users": [
                        { "user_id": { "open_id": "ou_new_1" }, "name": "Alice" },
                        { "user_id": { "open_id": "ou_new_2" }, "name": "Bob" }
                    ]
                })),
                ..Default::default()
            }),
            received_at: now_ms(),
            raw_digest: None,
        };
        assert_eq!(
            handle_feishu_group_member_added_event(
                &client,
                &provider,
                &member_evt,
                &service.group_context_store,
                &service.message_log_store,
            )
            .await,
            2
        );
        // Same members within 24h -> 0
        assert_eq!(
            handle_feishu_group_member_added_event(
                &client,
                &provider,
                &member_evt,
                &service.group_context_store,
                &service.message_log_store,
            )
            .await,
            0
        );

        // 3. Pure topic group member added -> 0 (no spam)
        let mut topic_member_evt = member_evt;
        topic_member_evt.source.chat_id = Some("oc_group_topic".to_string());
        assert_eq!(
            handle_feishu_group_member_added_event(
                &client,
                &provider,
                &topic_member_evt,
                &service.group_context_store,
                &service.message_log_store,
            )
            .await,
            0
        );

        // Verify follow_up was pushed for P2P welcome card
        let calls = server.calls.lock().unwrap();
        assert!(calls
            .iter()
            .any(|(_, p, _)| p.contains("om_reply_1/push_follow_up")));
    }

    #[test]
    fn new_group_thread_parser_and_follow_up_suggestions_and_task_stop_parser() {
        assert_eq!(
            parse_im_new_group_command_options("/new --thread 项目话题群"),
            Some(Ok(ParsedNewGroupCommand {
                name: "项目话题群".to_string(),
                thread_mode: true,
            }))
        );
        assert_eq!(
            parse_im_new_group_command_options("/new 普通群"),
            Some(Ok(ParsedNewGroupCommand {
                name: "普通群".to_string(),
                thread_mode: false,
            }))
        );
        assert!(parse_im_new_group_command_options("/new --thread")
            .unwrap()
            .is_err());

        assert_eq!(
            manager::parse_task_stop_command("/task_stop wt_abc123"),
            Some("wt_abc123".to_string())
        );
        assert_eq!(manager::parse_task_stop_command("/task_stop ../bad"), None);
        assert_eq!(manager::parse_task_stop_command("/task_stop"), None);

        for ctx in [
            FollowUpContext::Help,
            FollowUpContext::Status,
            FollowUpContext::Welcome,
            FollowUpContext::TaskCompleted { failed: false },
            FollowUpContext::TaskCompleted { failed: true },
            FollowUpContext::NormalReply,
        ] {
            let items = follow_up_suggestions(ctx);
            assert!(!items.is_empty() && items.len() <= 3);
        }
        assert!(parse_im_new_group_command_options("/new --thread-team")
            .unwrap()
            .is_ok_and(|p| !p.thread_mode && p.name == "--thread-team"));
        assert!(parse_im_new_group_command_options("/new --thread   ")
            .unwrap()
            .is_err());
    }

    #[tokio::test]
    async fn task_stop_quick_lists_reaction_stop_and_event_loop_ux_wiring() {
        let server = spawn_ux_mock_server(0).await;
        let temp = tempfile::tempdir().unwrap();
        let service = Arc::new(ImGatewayService::new(temp.path()));
        let provider = test_provider(&server.base_url);
        let client =
            ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));
        let mctx = EventLoopManagerContext {
            data_dir: temp.path().to_path_buf(),
            proxy_port: None,
            manager_store: Arc::clone(&service.manager_store),
            service: Some(Arc::clone(&service)),
        };

        let base_event = ImEvent {
            event_id: "evt_mgr_cmd".to_string(),
            provider_id: provider.id.clone(),
            provider_type: ImProviderType::Feishu,
            event_type: "message.receive".to_string(),
            source: crate::im_gateway::types::ImEventSource {
                chat_id: Some("oc_p2p_1".to_string()),
                chat_type: Some("p2p".to_string()),
                user_id: Some("ou_owner".to_string()),
                ..Default::default()
            },
            message: Some(crate::im_gateway::types::ImEventMessage {
                text: "/tasks".to_string(),
                raw_type: Some("text".to_string()),
                ..Default::default()
            }),
            received_at: now_ms(),
            raw_digest: None,
        };

        // 1. Empty /tasks & /schedules
        assert!(
            handle_manager_quick_list_command(
                "/tasks",
                &client,
                &provider,
                &base_event,
                Some(&mctx),
                &service.schedule_store,
                &service.message_log_store,
            )
            .await
        );
        assert!(
            handle_manager_quick_list_command(
                "/schedules",
                &client,
                &provider,
                &base_event,
                Some(&mctx),
                &service.schedule_store,
                &service.message_log_store,
            )
            .await
        );
        assert!(
            !handle_manager_quick_list_command(
                "/other",
                &client,
                &provider,
                &base_event,
                Some(&mctx),
                &service.schedule_store,
                &service.message_log_store,
            )
            .await
        );

        // 2. Seed Manager tasks & schedules, then test /tasks, /schedules, /task_stop, and CrossMark reaction
        let now = now_ms();
        let make_task =
            |id: &str, status: crate::im_gateway::ManagerTaskStatus, card_msg: Option<&str>| {
                crate::im_gateway::ManagerTask {
                    task_id: id.to_string(),
                    provider_id: provider.id.clone(),
                    parent_session_key: format!("im:{}:ou_owner", provider.id),
                    worker_session_key: format!("im:{}:worker:{id}", provider.id),
                    name: format!("Task {id}"),
                    role: crate::im_gateway::ManagerTaskRole::Worker,
                    depth: 1,
                    runner_id: "codex".to_string(),
                    adapter: "codex".to_string(),
                    model: None,
                    reasoning_effort: None,
                    prompt: "do work".to_string(),
                    work_dir: "/tmp".to_string(),
                    source_repo_dir: None,
                    worktree_path: None,
                    worktree_branch: None,
                    device_selector: None,
                    device_name: None,
                    remote_call_id: None,
                    status,
                    im_receive_id_type: Some("chat_id".to_string()),
                    im_receive_id: Some("oc_p2p_1".to_string()),
                    im_reply_to_message_id: None,
                    im_reply_in_thread: false,
                    im_thread_id: None,
                    progress_card_message_id: card_msg.map(ToString::to_string),
                    show_progress_card: true,
                    notify_parent: true,
                    pending_question: None,
                    latest_run_id: None,
                    summary: None,
                    error: None,
                    last_event_summary: None,
                    adopted_external_session_id: None,
                    created_at: now,
                    updated_at: now,
                    started_at: Some(now),
                    finished_at: None,
                }
            };
        for (id, st, card) in [
            (
                "wt_run_1",
                crate::im_gateway::ManagerTaskStatus::Running,
                Some("om_worker_card_1"),
            ),
            ("wt_q_2", crate::im_gateway::ManagerTaskStatus::Queued, None),
            (
                "wt_need_3",
                crate::im_gateway::ManagerTaskStatus::NeedsInput,
                None,
            ),
            (
                "wt_done_4",
                crate::im_gateway::ManagerTaskStatus::Completed,
                None,
            ),
            (
                "wt_fail_5",
                crate::im_gateway::ManagerTaskStatus::Failed,
                None,
            ),
            (
                "wt_stop_6",
                crate::im_gateway::ManagerTaskStatus::Stopped,
                None,
            ),
            (
                "wt_arch_7",
                crate::im_gateway::ManagerTaskStatus::Archived,
                None,
            ),
        ] {
            let task = make_task(id, st, card);
            service.manager_store.create_task(&task).unwrap();
            if let Some(mid) = card {
                service
                    .manager_store
                    .upsert_worker_anchor(&crate::im_gateway::ManagerWorkerAnchor {
                        provider_id: provider.id.clone(),
                        message_id: mid.to_string(),
                        task_id: id.to_string(),
                        chat_id: "oc_p2p_1".to_string(),
                        worker_session_key: task.worker_session_key.clone(),
                        manager_session_key: task.parent_session_key.clone(),
                        kind: "progress_card".to_string(),
                        created_at: now,
                    })
                    .unwrap();
            }
        }

        for (sid, trigger, enabled) in [
            (
                "sched_cron",
                crate::im_gateway::types::ScheduleTrigger::Cron {
                    expr: "0 9 * * *".to_string(),
                    timezone: "Asia/Shanghai".to_string(),
                },
                true,
            ),
            (
                "sched_int",
                crate::im_gateway::types::ScheduleTrigger::Interval { every_ms: 60_000 },
                false,
            ),
            (
                "sched_once",
                crate::im_gateway::types::ScheduleTrigger::Once { run_at: now + 1000 },
                true,
            ),
        ] {
            let _ = service
                .schedule_store
                .add(crate::im_gateway::types::ImSchedule {
                    id: sid.to_string(),
                    name: format!("Schedule {sid}"),
                    enabled,
                    idempotency_key: None,
                    message_channel: Some(crate::im_gateway::types::ImMessageChannelBinding {
                        provider_id: provider.id.clone(),
                        target_mode: crate::im_gateway::types::MessageTargetMode::Owner,
                        target_id: String::new(),
                    }),
                    trigger,
                    task_type: Default::default(),
                    script: Default::default(),
                    agent: None,
                    manager: None,
                    timeout_ms: 60_000,
                    max_output_bytes: 1024,
                    concurrency_policy: Default::default(),
                    misfire_policy: None,
                    misfire_grace_ms: None,
                    max_runs: None,
                    expires_at: None,
                    max_consecutive_failures: None,
                    retry: Default::default(),
                    next_run_at: None,
                    last_run_at: None,
                    last_run_id: None,
                    last_run_status: None,
                    run_count: 0,
                    consecutive_failures: 0,
                    auto_paused_reason: None,
                    created_at: now,
                    updated_at: now,
                });
        }

        assert!(
            handle_manager_quick_list_command(
                "/tasks",
                &client,
                &provider,
                &base_event,
                Some(&mctx),
                &service.schedule_store,
                &service.message_log_store,
            )
            .await
        );
        assert!(
            handle_manager_quick_list_command(
                "/schedules",
                &client,
                &provider,
                &base_event,
                Some(&mctx),
                &service.schedule_store,
                &service.message_log_store,
            )
            .await
        );

        // 3. /task_stop: non-owner rejected, unknown task, and owner stops wt_run_1
        let mut non_owner_evt = base_event.clone();
        non_owner_evt.source.user_id = Some("ou_intruder".to_string());
        handle_task_stop_command(
            &client,
            &provider,
            &non_owner_evt,
            "wt_run_1",
            Some(&mctx),
            &service.message_log_store,
        )
        .await;
        handle_task_stop_command(
            &client,
            &provider,
            &base_event,
            "wt_missing",
            Some(&mctx),
            &service.message_log_store,
        )
        .await;
        handle_task_stop_command(
            &client,
            &provider,
            &base_event,
            "wt_run_1",
            Some(&mctx),
            &service.message_log_store,
        )
        .await;
        assert_eq!(
            service
                .manager_store
                .get_task("wt_run_1")
                .unwrap()
                .unwrap()
                .status,
            crate::im_gateway::ManagerTaskStatus::Stopped
        );

        // 4. CrossMark reaction on Worker anchor stops worker; fallback stop without service; non-actionable emoji
        let mut worker_react = ImEvent {
            event_id: "ev_stop_worker".to_string(),
            provider_id: provider.id.clone(),
            provider_type: ImProviderType::Feishu,
            event_type: crate::im_gateway::feishu::MESSAGE_REACTION_CREATED_EVENT_TYPE.to_string(),
            source: crate::im_gateway::types::ImEventSource {
                chat_id: None,
                chat_type: None,
                user_id: Some("ou_owner".to_string()),
                message_id: Some("om_worker_card_1".to_string()),
                ..Default::default()
            },
            message: Some(crate::im_gateway::types::ImEventMessage {
                raw_type: Some("reaction".to_string()),
                raw_content: Some(serde_json::json!({
                    "message_id": "om_worker_card_1",
                    "reaction_type": { "emoji_type": "CrossMark" }
                })),
                ..Default::default()
            }),
            received_at: now,
            raw_digest: None,
        };
        assert_eq!(
            handle_feishu_reaction_event(
                &client,
                &provider,
                &mut worker_react,
                &service.group_context_store,
                &service.message_log_store,
                &service.agent_session_manager,
                &service.progress_registry,
                Some(&mctx),
            )
            .await,
            ReactionActionOutcome::StoppedWorker
        );

        let mut no_active_react = worker_react.clone();
        no_active_react.source.message_id = Some("om_bot_msg".to_string());
        no_active_react.message.as_mut().unwrap().raw_content = Some(serde_json::json!({
            "message_id": "om_bot_msg",
            "reaction_type": { "emoji_type": "NO" }
        }));
        assert_eq!(
            handle_feishu_reaction_event(
                &client,
                &provider,
                &mut no_active_react,
                &service.group_context_store,
                &service.message_log_store,
                &service.agent_session_manager,
                &service.progress_registry,
                Some(&mctx),
            )
            .await,
            ReactionActionOutcome::NoActiveTaskToStop
        );

        let mut laugh_react = no_active_react.clone();
        laugh_react.message.as_mut().unwrap().raw_content = Some(serde_json::json!({
            "message_id": "om_bot_msg",
            "reaction_type": { "emoji_type": "LAUGH" }
        }));
        assert_eq!(
            handle_feishu_reaction_event(
                &client,
                &provider,
                &mut laugh_react,
                &service.group_context_store,
                &service.message_log_store,
                &service.agent_session_manager,
                &service.progress_registry,
                Some(&mctx),
            )
            .await,
            ReactionActionOutcome::LoggedFeedbackOnly
        );

        // 5. Ephemeral callback reply in group uses send_ephemeral_card
        let eph_cb_evt = ImEvent {
            event_id: "evt_eph_cb_reply".to_string(),
            provider_id: provider.id.clone(),
            provider_type: ImProviderType::Feishu,
            event_type: "message.receive".to_string(),
            source: crate::im_gateway::types::ImEventSource {
                chat_id: Some("oc_group_std".to_string()),
                chat_type: Some("group".to_string()),
                user_id: Some("ou_owner".to_string()),
                ..Default::default()
            },
            message: Some(crate::im_gateway::types::ImEventMessage {
                text: "/model sonnet".to_string(),
                raw_type: Some("interactive_callback".to_string()),
                raw_content: Some(serde_json::json!({"ephemeral": true})),
                parent_id: Some("om_eph_sent".to_string()),
                ..Default::default()
            }),
            received_at: now,
            raw_digest: None,
        };
        send_agent_reply(
            &client,
            &provider,
            &eph_cb_evt,
            "已切换模型",
            &service.message_log_store,
        )
        .await;
        assert!(service
            .message_log_store
            .list()
            .iter()
            .any(|l| l.msg_type.as_deref() == Some("ephemeral_interactive")));

        // 6. Drive full run_event_loop_with_options through P2P enter, member added, reaction, /task_stop, /tasks
        let (tx, rx) = mpsc::unbounded_channel();
        let mut p2p_enter_evt = base_event.clone();
        p2p_enter_evt.event_id = "ev_loop_p2p".to_string();
        p2p_enter_evt.event_type =
            crate::im_gateway::feishu::P2P_CHAT_ENTERED_EVENT_TYPE.to_string();
        p2p_enter_evt.message = None;

        let mut mem_add_evt = base_event.clone();
        mem_add_evt.event_id = "ev_loop_mem".to_string();
        mem_add_evt.event_type =
            crate::im_gateway::feishu::GROUP_MEMBER_ADDED_EVENT_TYPE.to_string();
        mem_add_evt.source.chat_id = Some("oc_group_std".to_string());
        mem_add_evt.source.chat_type = Some("group".to_string());
        mem_add_evt.source.user_id = Some("ou_fresh_member".to_string());
        mem_add_evt.message = None;

        let mut stop_cmd_evt = base_event.clone();
        stop_cmd_evt.event_id = "ev_loop_tstop".to_string();
        stop_cmd_evt.message.as_mut().unwrap().text = "/task_stop wt_q_2".to_string();

        let mut tasks_cmd_evt = base_event.clone();
        tasks_cmd_evt.event_id = "ev_loop_tasks".to_string();
        tasks_cmd_evt.message.as_mut().unwrap().text = "/tasks".to_string();

        let loop_handle = tokio::spawn(run_event_loop_with_options(
            rx,
            client.clone(),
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
                manager_context: Some(mctx.clone()),
                owner_approval: None,
                thread_triage_evaluator: None,
            },
        ));
        tx.send(p2p_enter_evt).unwrap();
        tx.send(mem_add_evt).unwrap();
        tx.send(laugh_react).unwrap();
        tx.send(stop_cmd_evt).unwrap();
        tx.send(tasks_cmd_evt).unwrap();
        drop(tx);
        tokio::time::timeout(std::time::Duration::from_secs(10), loop_handle)
            .await
            .expect("event loop timeout")
            .expect("event loop panic");

        assert_eq!(
            service
                .manager_store
                .get_task("wt_q_2")
                .unwrap()
                .unwrap()
                .status,
            crate::im_gateway::ManagerTaskStatus::Stopped
        );

        // 7. Busy /help command works in group via ephemeral card
        let busy_cfg = service.agent_config_store.load();
        handle_busy_message(
            "/help",
            "im:feishu-ux-test:ou_owner",
            BusyMessageContext {
                queue_manager: &service.queue_manager,
                client: &client,
                provider: &provider,
                event: &base_event,
                message_log_store: &service.message_log_store,
                agent_session_manager: &service.agent_session_manager,
                progress_registry: &service.progress_registry,
                external_cli_config_store: &service.external_cli_config_store,
                agent_config: &busy_cfg,
                group_context_store: &service.group_context_store,
                group_turn_id: None,
                default_mode: BusyMessageDefaultMode::ExternalGuide,
                status_context: status_context_from_agent_config(&busy_cfg),
                default_work_dir: None,
            },
        )
        .await;
    }

    #[tokio::test]
    async fn feishu_ux_edge_branches_cover_fallback_stop_local_chat_type_and_guards() {
        let server = spawn_ux_mock_server(0).await;
        let temp = tempfile::tempdir().unwrap();
        let service = Arc::new(ImGatewayService::new(temp.path()));
        let provider = test_provider(&server.base_url);
        let client =
            ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));
        let now = now_ms();

        // 1. stop_worker_task_with_context: None manager_context, wrong provider, and service=None direct fallback
        assert!(stop_worker_task_with_context(&provider, "wt_1", None)
            .await
            .contains("未启用"));
        let mctx_no_service = EventLoopManagerContext {
            data_dir: temp.path().to_path_buf(),
            proxy_port: None,
            manager_store: Arc::clone(&service.manager_store),
            service: None,
        };
        let other_task = crate::im_gateway::ManagerTask {
            task_id: "wt_other_prov".to_string(),
            provider_id: "other-provider".to_string(),
            parent_session_key: "im:other-provider:ou_1".to_string(),
            worker_session_key: "im:other-provider:worker:wt_other_prov".to_string(),
            name: "Other".to_string(),
            role: crate::im_gateway::ManagerTaskRole::Worker,
            depth: 1,
            runner_id: "codex".to_string(),
            adapter: "codex".to_string(),
            model: None,
            reasoning_effort: None,
            prompt: "x".to_string(),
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
            progress_card_message_id: None,
            show_progress_card: false,
            notify_parent: false,
            pending_question: None,
            latest_run_id: None,
            summary: None,
            error: None,
            last_event_summary: None,
            adopted_external_session_id: None,
            created_at: now,
            updated_at: now,
            started_at: Some(now),
            finished_at: None,
        };
        service.manager_store.create_task(&other_task).unwrap();
        assert!(
            stop_worker_task_with_context(&provider, "wt_other_prov", Some(&mctx_no_service))
                .await
                .contains("不属于")
        );

        let own_task = crate::im_gateway::ManagerTask {
            task_id: "wt_fallback_stop".to_string(),
            provider_id: provider.id.clone(),
            parent_session_key: format!("im:{}:ou_owner", provider.id),
            worker_session_key: format!("im:{}:worker:wt_fallback_stop", provider.id),
            ..other_task
        };
        service.manager_store.create_task(&own_task).unwrap();
        let stop_msg =
            stop_worker_task_with_context(&provider, "wt_fallback_stop", Some(&mctx_no_service))
                .await;
        assert!(stop_msg.contains("已请求停止"), "{stop_msg}");
        assert_eq!(
            service
                .manager_store
                .get_task("wt_fallback_stop")
                .unwrap()
                .unwrap()
                .status,
            crate::im_gateway::ManagerTaskStatus::Stopped
        );

        // 2. infer_chat_type_from_local_state covers anchor, p2p cache, group chat_name, default
        let grp_anchor = crate::im_gateway::group_context::FeishuMessageAnchor {
            provider_id: provider.id.clone(),
            chat_id: "oc_a1".to_string(),
            message_id: "om_a1".to_string(),
            source_session_key: format!("im:{}:group:oc_a1", provider.id),
            run_id: None,
            runner_id: "codex".to_string(),
            adapter: "codex".to_string(),
            transport: "exec".to_string(),
            external_thread_id: None,
            external_turn_id: None,
            checkpoint_thread_id: None,
            status: "ready".to_string(),
        };
        assert_eq!(
            infer_chat_type_from_local_state(
                &provider,
                "oc_a1",
                "ou_owner",
                &service.group_context_store,
                Some(&grp_anchor),
            ),
            "group"
        );
        service
            .group_context_store
            .upsert_feishu_p2p_chat(&provider.id, "ou_owner", "oc_p2p_local", now)
            .unwrap();
        assert_eq!(
            infer_chat_type_from_local_state(
                &provider,
                "oc_p2p_local",
                "ou_owner",
                &service.group_context_store,
                None,
            ),
            "p2p"
        );
        assert_eq!(
            infer_chat_type_from_local_state(
                &provider,
                "oc_unknown",
                "ou_owner",
                &service.group_context_store,
                None,
            ),
            "group"
        );

        // 3. P2P entered: non-owner rejected; recent P2P inbound suppresses welcome
        let mut p2p_non_owner = ImEvent {
            event_id: "ev_non_owner".to_string(),
            provider_id: provider.id.clone(),
            provider_type: ImProviderType::Feishu,
            event_type: crate::im_gateway::feishu::P2P_CHAT_ENTERED_EVENT_TYPE.to_string(),
            source: crate::im_gateway::types::ImEventSource {
                chat_id: Some("oc_p2p_other".to_string()),
                chat_type: Some("p2p".to_string()),
                user_id: Some("ou_stranger".to_string()),
                ..Default::default()
            },
            message: None,
            received_at: now,
            raw_digest: None,
        };
        assert!(
            !handle_feishu_p2p_entered_event(
                &client,
                &provider,
                &p2p_non_owner,
                &service.group_context_store,
                &service.agent_config_store,
                &service.external_cli_config_store,
                &service.message_log_store,
                None,
            )
            .await
        );
        p2p_non_owner.source.user_id = Some("ou_owner".to_string());
        p2p_non_owner.source.chat_id = Some("oc_p2p_recent".to_string());
        let _ = service.message_log_store.add(ImMessageLog {
            id: uuid_short(),
            provider_id: provider.id.clone(),
            direction: MessageDirection::Inbound,
            status: MessageStatus::Success,
            timestamp: now,
            target_id: None,
            target_name: None,
            message_id: Some("om_recent_in".to_string()),
            msg_type: Some("text".to_string()),
            content_preview: Some("hi".to_string()),
            content: Some("hi".to_string()),
            trigger: Some("websocket".to_string()),
            error: None,
            sender_open_id: Some("ou_owner".to_string()),
            event_id: Some("ev_in_recent".to_string()),
            reaction_added: None,
        });
        assert!(
            !handle_feishu_p2p_entered_event(
                &client,
                &provider,
                &p2p_non_owner,
                &service.group_context_store,
                &service.agent_config_store,
                &service.external_cli_config_store,
                &service.message_log_store,
                None,
            )
            .await
        );

        // 4. Group onboarding card sends once and is suppressed on repeat within 24h
        let bot_join_evt = ImEvent {
            event_id: "ev_bot_join_card".to_string(),
            provider_id: provider.id.clone(),
            provider_type: ImProviderType::Feishu,
            event_type: crate::im_gateway::feishu_group_permission::BOT_JOINED_EVENT_TYPE
                .to_string(),
            source: crate::im_gateway::types::ImEventSource {
                chat_id: Some("oc_group_std".to_string()),
                chat_type: Some("group".to_string()),
                ..Default::default()
            },
            message: None,
            received_at: now,
            raw_digest: None,
        };
        assert!(
            send_feishu_group_onboarding_card(
                &client,
                &provider,
                &bot_join_evt,
                &service.group_context_store,
                &service.message_log_store,
            )
            .await
        );
        assert!(
            !send_feishu_group_onboarding_card(
                &client,
                &provider,
                &bot_join_evt,
                &service.group_context_store,
                &service.message_log_store,
            )
            .await
        );

        // 5. Reaction on P2P message from non-owner PIN is unauthorized; missing message_id ignored;
        // reaction when fetch_chat_info fails falls back to local chat_type inference
        let mut empty_react = bot_join_evt.clone();
        empty_react.event_type =
            crate::im_gateway::feishu::MESSAGE_REACTION_CREATED_EVENT_TYPE.to_string();
        empty_react.source.message_id = None;
        assert_eq!(
            handle_feishu_reaction_event(
                &client,
                &provider,
                &mut empty_react,
                &service.group_context_store,
                &service.message_log_store,
                &service.agent_session_manager,
                &service.progress_registry,
                None,
            )
            .await,
            ReactionActionOutcome::IgnoredNotBotMessage
        );

        let p2p_anchor = crate::im_gateway::group_context::FeishuMessageAnchor {
            provider_id: provider.id.clone(),
            chat_id: "oc_p2p_1".to_string(),
            message_id: "om_p2p_anchor_1".to_string(),
            source_session_key: format!("im:{}:ou_owner", provider.id),
            run_id: None,
            runner_id: "codex".to_string(),
            adapter: "codex".to_string(),
            transport: "exec".to_string(),
            external_thread_id: None,
            external_turn_id: None,
            checkpoint_thread_id: None,
            status: "ready".to_string(),
        };
        service
            .group_context_store
            .upsert_feishu_message_anchor(&p2p_anchor, now)
            .unwrap();
        let mut p2p_pin_non_owner = ImEvent {
            event_id: "ev_p2p_pin_stranger".to_string(),
            provider_id: provider.id.clone(),
            provider_type: ImProviderType::Feishu,
            event_type: crate::im_gateway::feishu::MESSAGE_REACTION_CREATED_EVENT_TYPE.to_string(),
            source: crate::im_gateway::types::ImEventSource {
                chat_id: None,
                chat_type: None,
                user_id: Some("ou_stranger".to_string()),
                message_id: Some("om_p2p_anchor_1".to_string()),
                ..Default::default()
            },
            message: Some(crate::im_gateway::types::ImEventMessage {
                raw_type: Some("reaction".to_string()),
                raw_content: Some(serde_json::json!({
                    "message_id": "om_p2p_anchor_1",
                    "reaction_type": { "emoji_type": "PIN" }
                })),
                ..Default::default()
            }),
            received_at: now,
            raw_digest: None,
        };
        assert_eq!(
            handle_feishu_reaction_event(
                &client,
                &provider,
                &mut p2p_pin_non_owner,
                &service.group_context_store,
                &service.message_log_store,
                &service.agent_session_manager,
                &service.progress_registry,
                None,
            )
            .await,
            ReactionActionOutcome::IgnoredUnauthorized
        );

        let mut offline_anchor = p2p_anchor;
        offline_anchor.chat_id = "oc_p2p_recent".to_string();
        offline_anchor.message_id = "om_offline_anchor".to_string();
        service
            .group_context_store
            .upsert_feishu_message_anchor(&offline_anchor, now)
            .unwrap();
        let mut offline_provider = provider.clone();
        offline_provider.base_url = Some("http://127.0.0.1:9/open-apis".to_string());
        let mut offline_thumb = p2p_pin_non_owner;
        offline_thumb.source.user_id = Some("ou_owner".to_string());
        offline_thumb.source.message_id = Some("om_offline_anchor".to_string());
        offline_thumb.message.as_mut().unwrap().raw_content = Some(serde_json::json!({
            "message_id": "om_offline_anchor",
            "reaction_type": { "emoji_type": "THUMBSUP" }
        }));
        assert_eq!(
            handle_feishu_reaction_event(
                &client,
                &offline_provider,
                &mut offline_thumb,
                &service.group_context_store,
                &service.message_log_store,
                &service.agent_session_manager,
                &service.progress_registry,
                None,
            )
            .await,
            ReactionActionOutcome::LoggedFeedbackOnly
        );
        assert_eq!(offline_thumb.source.chat_type.as_deref(), Some("p2p"));

        // 6. format_manager_tasks_summary with None manager_context
        assert!(format_manager_tasks_summary(&provider, None).contains("未启用"));
    }

    #[tokio::test]
    async fn event_loop_owner_open_id_hot_reloads_from_provider_store() {
        use crate::handlers::im_gateway::tests::{EnvVarGuard, IM_GATEWAY_TEST_ENV_LOCK};

        // The event loop re-reads the normalized provider for each message.
        // Keep both replies on the mock instead of retrying a blocked SaaS endpoint.
        let _test_guard = IM_GATEWAY_TEST_ENV_LOCK
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await;
        let _loopback_guard = EnvVarGuard::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
        let server = spawn_ux_mock_server(0).await;
        let temp = tempfile::tempdir().unwrap();
        let service = Arc::new(ImGatewayService::new(temp.path()));
        let mut initial_provider = test_provider(&server.base_url);
        initial_provider.owner_open_id = Some("ou_old_owner".to_string());
        service
            .provider_store
            .add(initial_provider.clone())
            .unwrap();

        // Hot-update owner_open_id in provider_store (as PATCH /providers/:id does)
        // while the event loop still holds `initial_provider` from startup.
        let mut updated_provider = initial_provider.clone();
        updated_provider.owner_open_id = Some("ou_new_owner".to_string());
        service.provider_store.update(updated_provider).unwrap();

        let stored = service.provider_store.get(&initial_provider.id).unwrap();
        assert_eq!(stored.base_url.as_deref(), Some(server.base_url.as_str()));

        let client =
            ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider()));
        let (tx, rx) = mpsc::unbounded_channel();
        let loop_handle = tokio::spawn(run_event_loop_with_options(
            rx,
            client,
            initial_provider.clone(),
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

        let make_msg = |event_id: &str, sender: &str, text: &str| ImEvent {
            event_id: event_id.to_string(),
            provider_id: initial_provider.id.clone(),
            provider_type: ImProviderType::Feishu,
            event_type: "message.receive".to_string(),
            source: crate::im_gateway::types::ImEventSource {
                chat_id: Some("oc_p2p_1".to_string()),
                chat_type: Some("p2p".to_string()),
                user_id: Some(sender.to_string()),
                message_id: Some(format!("om_{event_id}")),
                ..Default::default()
            },
            message: Some(crate::im_gateway::types::ImEventMessage {
                text: text.to_string(),
                raw_type: Some("text".to_string()),
                ..Default::default()
            }),
            received_at: now_ms(),
            raw_digest: None,
        };

        tx.send(make_msg("ev_old", "ou_old_owner", "/help"))
            .unwrap();
        tx.send(make_msg("ev_new", "ou_new_owner", "/help"))
            .unwrap();
        drop(tx);
        tokio::time::timeout(std::time::Duration::from_secs(10), loop_handle)
            .await
            .expect("owner hot-reload event loop timeout")
            .expect("owner hot-reload event loop panic");

        let logs = service.message_log_store.list();
        assert!(logs.iter().any(|l| {
            l.event_id.as_deref() == Some("ev_old") && l.status == MessageStatus::Rejected
        }));
        assert!(logs.iter().any(|l| {
            l.event_id.as_deref() == Some("ev_new")
                && l.direction == MessageDirection::Inbound
                && l.status == MessageStatus::Success
        }));

        let calls = server.calls.lock().unwrap();
        for message_id in ["om_ev_old", "om_ev_new"] {
            let reply = format!("/open-apis/im/v1/messages/{message_id}/reply");
            assert!(
                calls
                    .iter()
                    .any(|(method, path, _)| method == "POST" && path == &reply),
                "mock did not receive the reply to {message_id}"
            );
        }
    }
}
