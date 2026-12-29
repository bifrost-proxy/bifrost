use tracing::{info, warn};

use crate::im_gateway::manager_store::{ManagerTask, ManagerTaskStatus, ManagerWorkerAnchor};
use crate::im_gateway::progress_card::{ForceRolloverOptions, ProgressCardMessageInfo};
use crate::im_gateway::types::{ImProviderConfig, ImProviderType, ImTarget};

use super::super::{now_ms, ImGatewayService};

pub(super) const WORKER_CARD_FOOTER_HINT: &str =
    "💬 在此进度卡下回复或开话题，Manager 将优先把你的消息调度给此 Worker。";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WorkerCardRolloverReason {
    FollowUp,
    Steer,
    QueuedFollowUp,
    Retry,
    UserDecision,
}

impl WorkerCardRolloverReason {
    pub(super) fn freeze_notice(self) -> &'static str {
        match self {
            Self::FollowUp => "已收到新指令，本卡片已冻结，最新进度见下方新卡片",
            Self::Steer => "已收到实时引导指令，本卡片已冻结，最新进度见下方新卡片",
            Self::QueuedFollowUp => "上一轮已完成，排队的新指令已在下方新卡片继续执行",
            Self::Retry => "任务已发起重试，本卡片已冻结，最新进度见下方新卡片",
            Self::UserDecision => "已收到用户决策，本卡片已冻结，最新进度见下方新卡片",
        }
    }

    pub(super) fn new_card_notice(self) -> &'static str {
        match self {
            Self::FollowUp => "已收到新指令，继续执行中",
            Self::Steer => "已注入实时引导，继续执行中",
            Self::QueuedFollowUp => "开始执行排队的新指令",
            Self::Retry => "任务重试执行中",
            Self::UserDecision => "已收到用户决策，继续执行中",
        }
    }

    pub(super) fn preserve_runner_summary(self) -> bool {
        matches!(self, Self::Steer | Self::UserDecision)
    }
}

pub(super) fn worker_progress_card_title(task: &ManagerTask) -> String {
    let display_name = {
        let trimmed = task.name.trim();
        if trimmed.is_empty() {
            super::default_task_name(&task.prompt)
        } else {
            super::truncate_worker_title_text(trimmed, 48)
        }
    };
    let mut meta = Vec::new();
    let task_id = task.task_id.trim();
    if !task_id.is_empty() {
        meta.push(task_id);
    }
    if let Some(branch) = task
        .worktree_branch
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        meta.push(branch);
    } else if let Some(device) = task
        .device_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        meta.push(device);
    }
    if meta.is_empty() {
        display_name
    } else {
        format!("{display_name} · {}", meta.join(" · "))
    }
}

pub(super) fn format_worker_card_terminal_body(
    task: &ManagerTask,
    status: ManagerTaskStatus,
    content: &str,
) -> String {
    let mut header = format!(
        "**Worker `{}` ({})** · 状态：`{}` · Runner：`{}`",
        task.task_id,
        task.name,
        status.as_str(),
        task.runner_id
    );
    if let Some(branch) = task.worktree_branch.as_deref() {
        header.push_str(&format!(" · 分支：`{branch}`"));
    }
    if let Some(device) = task.device_name.as_deref() {
        header.push_str(&format!(" · 设备：`{device}`"));
    }
    let body = content.trim();
    if body.is_empty() {
        format!("{header}\n\n{WORKER_CARD_FOOTER_HINT}")
    } else {
        format!("{header}\n\n{body}\n\n---\n{WORKER_CARD_FOOTER_HINT}")
    }
}

/// Resolve thread-aware reply routing for Worker progress cards.
///
/// - When the Worker is bound to a Feishu thread (`im_thread_id` non-empty), keep `reply_in_thread = true`
///   and reply to `im_reply_to_message_id` (falling back to the existing `progress_card_message_id` if
///   the task was bound to a thread without an explicit trigger message ID).
/// - Otherwise keep `reply_in_thread = false` and preserve any explicit `im_reply_to_message_id`.
pub(super) fn resolve_worker_card_thread_routing(task: &ManagerTask) -> (Option<String>, bool) {
    let reply_in_thread = task.should_reply_in_thread();
    let explicit_reply_to = task
        .im_reply_to_message_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string);
    let reply_to_message_id = if reply_in_thread {
        explicit_reply_to.or_else(|| {
            task.progress_card_message_id
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(ToString::to_string)
        })
    } else {
        explicit_reply_to
    };
    (reply_to_message_id, reply_in_thread)
}

pub(super) fn persist_worker_progress_card_binding(
    service: &ImGatewayService,
    provider: &ImProviderConfig,
    task: &ManagerTask,
    message_id: &str,
) {
    let trimmed = message_id.trim();
    if trimmed.is_empty() {
        return;
    }
    let now = now_ms();
    if let Err(error) =
        service
            .manager_store
            .set_progress_card_message_id(&task.task_id, trimmed, now)
    {
        warn!(
            task_id = %task.task_id,
            message_id = trimmed,
            error = %error,
            "failed to update progress_card_message_id for managed worker"
        );
    }
    let anchor_chat_id = task
        .im_receive_id
        .clone()
        .unwrap_or_else(|| provider.id.clone());
    if let Err(error) = service
        .manager_store
        .upsert_worker_anchor(&ManagerWorkerAnchor {
            provider_id: provider.id.clone(),
            message_id: trimmed.to_string(),
            task_id: task.task_id.clone(),
            chat_id: anchor_chat_id,
            worker_session_key: task.worker_session_key.clone(),
            manager_session_key: task.parent_session_key.clone(),
            kind: "progress_card".to_string(),
            created_at: now,
        })
    {
        warn!(
            task_id = %task.task_id,
            message_id = trimmed,
            error = %error,
            "failed to upsert worker progress card anchor"
        );
    }
}

pub(super) fn capture_worker_card_thread_binding(
    service: &ImGatewayService,
    provider: &ImProviderConfig,
    task: &ManagerTask,
    thread_id: Option<&str>,
) {
    if !task.should_reply_in_thread() {
        return;
    }
    let Some(tid) = thread_id.map(str::trim).filter(|v| !v.is_empty()) else {
        return;
    };
    let now = now_ms();
    let _ = service
        .manager_store
        .set_im_thread_id(&task.task_id, tid, now);
    if let (Some(chat_id), Some(root_msg_id)) = (
        task.im_receive_id
            .as_deref()
            .filter(|_| task.im_receive_id_type.as_deref() == Some("chat_id")),
        task.im_reply_to_message_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty()),
    ) {
        let _ = super::super::persist_auto_thread_binding(
            &service.group_context_store,
            &provider.id,
            chat_id,
            tid,
            root_msg_id,
            Some(&task.parent_session_key),
            Some(&task.runner_id),
            Some(&task.adapter),
            None,
            now,
        );
    }
}

pub(super) fn sync_worker_progress_card_message_info(
    service: &ImGatewayService,
    task: &ManagerTask,
    info: &ProgressCardMessageInfo,
) {
    if let Some(provider) = service.provider_store.get(&task.provider_id) {
        capture_worker_card_thread_binding(service, &provider, task, info.thread_id.as_deref());
    }
    let Some(new_msg_id) = info
        .message_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    else {
        return;
    };
    let current_db_msg_id = service
        .manager_store
        .get_task(&task.task_id)
        .ok()
        .flatten()
        .and_then(|latest| latest.progress_card_message_id);
    if current_db_msg_id.as_deref() == Some(new_msg_id) {
        return;
    }
    if let Some(provider) = service.provider_store.get(&task.provider_id) {
        persist_worker_progress_card_binding(service, &provider, task, new_msg_id);
    }
}

pub(super) async fn finish_worker_feishu_progress_card(
    service: &ImGatewayService,
    task: &ManagerTask,
    status: ManagerTaskStatus,
    content: &str,
    failed: bool,
) {
    let has_card = task.progress_card_message_id.is_some()
        || service
            .progress_registry
            .message_info(&task.worker_session_key)
            .await
            .is_some();
    if !has_card {
        return;
    }
    let card_body = format_worker_card_terminal_body(task, status, content);
    if let Some(info) = service
        .progress_registry
        .finish(&task.worker_session_key, Some(card_body), failed)
        .await
    {
        sync_worker_progress_card_message_info(service, task, &info);
    }
}

pub(super) async fn rollover_worker_card_for_queued_follow_up(
    service: &ImGatewayService,
    task: &ManagerTask,
    previous_output: &str,
) -> Option<String> {
    if !task.show_progress_card {
        return None;
    }
    let previous_terminal_body = (!previous_output.trim().is_empty()).then(|| {
        format_worker_card_terminal_body(task, ManagerTaskStatus::Completed, previous_output)
    });
    rollover_worker_feishu_progress_card(
        service,
        task,
        WorkerCardRolloverReason::QueuedFollowUp,
        previous_terminal_body.as_deref(),
    )
    .await
}

pub(super) async fn start_worker_feishu_progress_card(
    service: &ImGatewayService,
    provider: &ImProviderConfig,
    task: &ManagerTask,
    activity_notice: Option<&str>,
) -> Option<String> {
    if provider.provider_type != ImProviderType::Feishu {
        return None;
    }
    let receive_id = task.im_receive_id.as_deref()?.trim();
    let receive_id_type = task.im_receive_id_type.as_deref()?.trim();
    if receive_id.is_empty() || receive_id_type.is_empty() {
        return None;
    }
    let feishu = service.provider_client(provider).feishu()?;
    let target = ImTarget {
        id: format!("worker-progress-{}", task.task_id),
        provider_id: provider.id.clone(),
        display_name: task.name.clone(),
        receive_id_type: receive_id_type.to_string(),
        receive_id: receive_id.to_string(),
        default_msg_type: "interactive".to_string(),
        enabled: true,
        created_at: 0,
        updated_at: 0,
    };
    let card_title = worker_progress_card_title(task);
    let (reply_to_message_id, reply_in_thread) = resolve_worker_card_thread_routing(task);
    let action_context = provider
        .owner_open_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(|owner_open_id| {
            let is_group = super::manager_task_targets_group_chat(service, task);
            crate::im_gateway::progress_card::ProgressCardActionContext {
                provider_id: provider.id.clone(),
                chat_id: if receive_id.starts_with("oc_") {
                    receive_id.to_string()
                } else {
                    String::new()
                },
                chat_type: if is_group {
                    "group".to_string()
                } else {
                    "p2p".to_string()
                },
                user_id: owner_open_id.to_string(),
                signing_secret: provider.secret_ref.clone(),
                worker_task_id: Some(task.task_id.clone()),
            }
        });
    let start_result = service
        .progress_registry
        .start_feishu_with_routing_and_action_context(
            &task.worker_session_key,
            feishu,
            provider.clone(),
            target,
            &card_title,
            reply_to_message_id.as_deref(),
            reply_in_thread,
            activity_notice,
            action_context,
        )
        .await;
    match start_result {
        Ok(session) => {
            let info = session.lock().await.message_info();
            if let Some(item) = info.as_ref() {
                capture_worker_card_thread_binding(
                    service,
                    provider,
                    task,
                    item.thread_id.as_deref(),
                );
            }
            info.and_then(|item| item.message_id)
        }
        Err(error) => {
            warn!(
                task_id = %task.task_id,
                provider_id = %provider.id,
                error = %error,
                "failed to start worker Feishu progress card; continuing worker in background"
            );
            None
        }
    }
}

pub(in crate::handlers::im_gateway) async fn start_and_bind_worker_progress_card(
    service: &ImGatewayService,
    provider: &ImProviderConfig,
    task: &mut ManagerTask,
) -> Option<String> {
    let message_id = start_worker_feishu_progress_card(service, provider, task, None).await?;
    task.progress_card_message_id = Some(message_id.clone());
    persist_worker_progress_card_binding(service, provider, task, &message_id);
    Some(message_id)
}

/// Freeze the previous Feishu progress card (if present in memory) and emit a brand-new progress
/// card at the bottom of the chat/thread whenever a managed Worker receives new input.
///
/// Updates `im_manager_tasks.progress_card_message_id` and inserts a new anchor in
/// `im_manager_worker_anchors` while retaining every historical anchor for `task_id`.
/// Gracefully degrades on transient Feishu API errors without blocking Worker execution.
pub(super) async fn rollover_worker_feishu_progress_card(
    service: &ImGatewayService,
    task: &ManagerTask,
    reason: WorkerCardRolloverReason,
    previous_output_override: Option<&str>,
) -> Option<String> {
    if !task.show_progress_card {
        return None;
    }
    let provider = service.provider_store.get(&task.provider_id)?;
    if provider.provider_type != ImProviderType::Feishu {
        return None;
    }
    let card_title = worker_progress_card_title(task);
    let (reply_to_message_id, reply_in_thread) = resolve_worker_card_thread_routing(task);

    match service
        .progress_registry
        .force_rollover_existing(
            &task.worker_session_key,
            ForceRolloverOptions {
                initial_message: &card_title,
                reply_to_message_id: reply_to_message_id.as_deref(),
                reply_in_thread,
                freeze_notice: reason.freeze_notice(),
                new_card_notice: Some(reason.new_card_notice()),
                previous_output_override,
                preserve_runner_summary: reason.preserve_runner_summary(),
            },
        )
        .await
    {
        Some(Ok(info)) => {
            if let Some(new_message_id) = info
                .message_id
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                persist_worker_progress_card_binding(service, &provider, task, new_message_id);
                info!(
                    task_id = %task.task_id,
                    provider_id = %provider.id,
                    reason = ?reason,
                    previous_message_id = task.progress_card_message_id.as_deref().unwrap_or(""),
                    new_message_id = new_message_id,
                    reply_in_thread,
                    "rolled over worker Feishu progress card to fresh bottom card"
                );
                return Some(new_message_id.to_string());
            }
            return None;
        }
        Some(Err(error)) => {
            warn!(
                task_id = %task.task_id,
                provider_id = %provider.id,
                reason = ?reason,
                error = %error,
                "failed to roll over worker Feishu progress card; preserving previous card session and continuing worker"
            );
            return None;
        }
        None => {}
    }

    // Cold registry fallback (e.g. after Bifrost restart, adopted task, or initial send failure):
    // emit a fresh progress card at the bottom and add its anchor without removing old anchors.
    let new_message_id =
        start_worker_feishu_progress_card(service, &provider, task, Some(reason.new_card_notice()))
            .await?;
    persist_worker_progress_card_binding(service, &provider, task, &new_message_id);
    info!(
        task_id = %task.task_id,
        provider_id = %provider.id,
        reason = ?reason,
        previous_message_id = task.progress_card_message_id.as_deref().unwrap_or(""),
        new_message_id = %new_message_id,
        reply_in_thread,
        "started fresh bottom worker Feishu progress card after cold registry rollover"
    );
    Some(new_message_id)
}
