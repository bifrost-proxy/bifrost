use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::Mutex as AsyncMutex;
use tracing::{info, warn};

use crate::im_gateway::external_cli::ExternalCliRunStatus;
use crate::im_gateway::manager_store::{ManagerTask, ManagerTaskStatus};
use crate::im_gateway::manager_workspace::ensure_manager_workspace;
use crate::im_gateway::types::{
    ImEvent, ImEventMessage, ImEventSource, ImProviderConfig, ImTarget,
};

use super::super::*;

const DEFAULT_CALLBACK_DEBOUNCE_MS: u64 = 800;
const CALLBACK_DEBOUNCE_ENV: &str = "BIFROST_MANAGER_CALLBACK_DEBOUNCE_MS";
const DEFAULT_CALLBACK_TIMEOUT_SECS: u64 = 60;
const CALLBACK_TIMEOUT_ENV: &str = "BIFROST_MANAGER_CALLBACK_TIMEOUT_SECS";
const DEFAULT_CALLBACK_BUSY_WAIT_SECS: u64 = 180;
const CALLBACK_BUSY_WAIT_ENV: &str = "BIFROST_MANAGER_CALLBACK_BUSY_WAIT_SECS";
const CALLBACK_BUSY_POLL_INTERVAL_MS: u64 = 150;
const MAX_PREEMPT_RETRIES: u8 = 2;

#[derive(Debug, Clone)]
pub(crate) struct WorkerCallbackNotice {
    pub task_id: String,
    pub name: String,
    pub status: ManagerTaskStatus,
    pub runner_id: String,
    pub work_dir: String,
    pub worktree_branch: Option<String>,
    pub device_name: Option<String>,
    pub summary: Option<String>,
    pub error: Option<String>,
    pub pending_question: Option<String>,
    pub progress_card_message_id: Option<String>,
}

impl WorkerCallbackNotice {
    pub(crate) fn from_task(task: &ManagerTask) -> Self {
        Self {
            task_id: task.task_id.clone(),
            name: task.name.clone(),
            status: task.status,
            runner_id: task.runner_id.clone(),
            work_dir: task.work_dir.clone(),
            worktree_branch: task.worktree_branch.clone(),
            device_name: task.device_name.clone(),
            summary: task.summary.clone(),
            error: task.error.clone(),
            pending_question: task
                .pending_question
                .as_ref()
                .map(|q| format!("{} (options: {})", q.question, q.options.join(" / "))),
            progress_card_message_id: task.progress_card_message_id.clone(),
        }
    }
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
pub(super) struct CallbackBucketKey {
    pub(super) provider_id: String,
    pub(super) parent_session_key: String,
    pub(super) route: CallbackRoute,
}

#[derive(Debug, Clone, Default, Hash, PartialEq, Eq)]
pub(super) struct CallbackRoute {
    pub(super) im_receive_id_type: Option<String>,
    pub(super) im_receive_id: Option<String>,
    pub(super) im_reply_to_message_id: Option<String>,
    pub(super) im_thread_id: Option<String>,
}

impl CallbackRoute {
    pub(super) fn normalized(&self) -> Self {
        let trim_opt = |value: &Option<String>| {
            value
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(ToString::to_string)
        };
        let im_thread_id = trim_opt(&self.im_thread_id);
        let im_reply_to_message_id = if im_thread_id.is_some() {
            trim_opt(&self.im_reply_to_message_id)
        } else {
            None
        };
        Self {
            im_receive_id_type: trim_opt(&self.im_receive_id_type),
            im_receive_id: trim_opt(&self.im_receive_id),
            im_reply_to_message_id,
            im_thread_id,
        }
    }

    pub(super) fn thread_reply_target(&self) -> Option<&str> {
        let has_thread = self
            .im_thread_id
            .as_deref()
            .map(str::trim)
            .is_some_and(|v| !v.is_empty());
        if !has_thread {
            return None;
        }
        self.im_reply_to_message_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
    }
}

struct PendingCallbackBucket {
    route: CallbackRoute,
    notices: Vec<WorkerCallbackNotice>,
    draining: bool,
    last_enqueued_at: Instant,
    preempt_retries: u8,
}

#[derive(Default)]
pub struct ManagerCallbackDispatcher {
    buckets: AsyncMutex<HashMap<CallbackBucketKey, PendingCallbackBucket>>,
}

impl ManagerCallbackDispatcher {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) async fn enqueue_task_event(
        self: &Arc<Self>,
        service: SharedImGatewayService,
        task: &ManagerTask,
    ) {
        if !task.notify_parent {
            return;
        }
        if task.parent_session_key.trim().is_empty()
            || task
                .parent_session_key
                .starts_with(crate::im_gateway::WORKER_SESSION_KEY_PREFIX)
        {
            return;
        }

        let notice = WorkerCallbackNotice::from_task(task);
        let route = CallbackRoute {
            im_receive_id_type: task.im_receive_id_type.clone(),
            im_receive_id: task.im_receive_id.clone(),
            im_reply_to_message_id: task.im_reply_to_message_id.clone(),
            im_thread_id: task.im_thread_id.clone(),
        }
        .normalized();
        let key = CallbackBucketKey {
            provider_id: task.provider_id.clone(),
            parent_session_key: task.parent_session_key.clone(),
            route: route.clone(),
        };

        let should_spawn = {
            let mut guard = self.buckets.lock().await;
            let entry = guard
                .entry(key.clone())
                .or_insert_with(|| PendingCallbackBucket {
                    route: route.clone(),
                    notices: Vec::new(),
                    draining: false,
                    last_enqueued_at: Instant::now(),
                    preempt_retries: 0,
                });
            upsert_coalesced_notice(&mut entry.notices, notice);
            entry.last_enqueued_at = Instant::now();
            if !entry.draining {
                entry.draining = true;
                true
            } else {
                false
            }
        };

        if should_spawn {
            let dispatcher = Arc::clone(self);
            tokio::spawn(async move {
                dispatcher.drain_bucket_loop(service, key).await;
            });
        }
    }

    async fn drain_bucket_loop(
        self: Arc<Self>,
        service: SharedImGatewayService,
        key: CallbackBucketKey,
    ) {
        loop {
            // Trailing debounce: wait until no new notice has arrived for `debounce` ms.
            let debounce = callback_debounce_duration();
            loop {
                let remaining = {
                    let guard = self.buckets.lock().await;
                    let Some(bucket) = guard.get(&key) else {
                        return;
                    };
                    if bucket.notices.is_empty() {
                        None
                    } else {
                        let elapsed = bucket.last_enqueued_at.elapsed();
                        Some(debounce.saturating_sub(elapsed))
                    }
                };
                match remaining {
                    Some(wait) if !wait.is_zero() => tokio::time::sleep(wait).await,
                    _ => break,
                }
            }

            // Wait politely until the Manager session is idle in BOTH this process
            // (`agent_session_manager`) AND across processes (`external_cli` broker/worker
            // registry) so we never kill or race an active user turn and never lose a
            // callback to `queue_manager.clear_session()` at turn end.
            let wait_budget = callback_busy_wait_duration();
            let wait_started = Instant::now();
            let mut waited_busy = false;
            loop {
                let busy = is_manager_session_busy(&service, &key.parent_session_key);
                if !busy {
                    break;
                }
                if !waited_busy {
                    waited_busy = true;
                    info!(
                        provider_id = %key.provider_id,
                        session_key = %key.parent_session_key,
                        "manager session active; deferring worker callback until active turn completes"
                    );
                }
                if wait_started.elapsed() >= wait_budget {
                    warn!(
                        provider_id = %key.provider_id,
                        session_key = %key.parent_session_key,
                        wait_secs = wait_budget.as_secs(),
                        "timed out waiting for active manager turn; delivering direct fallback notice"
                    );
                    break;
                }
                tokio::time::sleep(Duration::from_millis(CALLBACK_BUSY_POLL_INTERVAL_MS)).await;
            }

            let drained = {
                let mut guard = self.buckets.lock().await;
                let Some(bucket) = guard.get_mut(&key) else {
                    return;
                };
                if bucket.notices.is_empty() {
                    guard.remove(&key);
                    return;
                }
                let notices = std::mem::take(&mut bucket.notices);
                let route = bucket.route.clone();
                let preempt_retries = bucket.preempt_retries;
                (route, notices, preempt_retries)
            };

            let (route, notices, preempt_retries) = drained;
            let outcome =
                dispatch_manager_callback_turn(&service, &key, &route, &notices, wait_budget).await;

            match outcome {
                CallbackTurnOutcome::Completed => {
                    let mut guard = self.buckets.lock().await;
                    if let Some(bucket) = guard.get_mut(&key) {
                        bucket.preempt_retries = 0;
                        if bucket.notices.is_empty() {
                            guard.remove(&key);
                            return;
                        }
                    } else {
                        return;
                    }
                }
                CallbackTurnOutcome::Preempted => {
                    let should_retry = preempt_retries < MAX_PREEMPT_RETRIES;
                    if should_retry {
                        info!(
                            provider_id = %key.provider_id,
                            session_key = %key.parent_session_key,
                            retry = preempt_retries + 1,
                            count = notices.len(),
                            "manager callback turn was preempted; re-queueing worker notices"
                        );
                        let mut guard = self.buckets.lock().await;
                        let entry =
                            guard
                                .entry(key.clone())
                                .or_insert_with(|| PendingCallbackBucket {
                                    route: route.clone(),
                                    notices: Vec::new(),
                                    draining: true,
                                    last_enqueued_at: Instant::now(),
                                    preempt_retries: 0,
                                });
                        let existing = std::mem::take(&mut entry.notices);
                        for notice in notices {
                            upsert_coalesced_notice(&mut entry.notices, notice);
                        }
                        for notice in existing {
                            upsert_coalesced_notice(&mut entry.notices, notice);
                        }
                        entry.preempt_retries = preempt_retries.saturating_add(1);
                        entry.last_enqueued_at = Instant::now();
                        drop(guard);
                        tokio::time::sleep(Duration::from_millis(CALLBACK_BUSY_POLL_INTERVAL_MS))
                            .await;
                    } else {
                        warn!(
                            provider_id = %key.provider_id,
                            session_key = %key.parent_session_key,
                            count = notices.len(),
                            "manager callback turn preempted repeatedly; sending direct fallback notice"
                        );
                        if let Some(provider) = service.provider_store.get(&key.provider_id) {
                            let fallback = format_fallback_user_notice(&notices);
                            deliver_manager_callback_to_im(
                                &service,
                                &provider,
                                &route,
                                &key.parent_session_key,
                                &notices,
                                &fallback,
                            )
                            .await;
                        }
                        let mut guard = self.buckets.lock().await;
                        if let Some(bucket) = guard.get_mut(&key) {
                            bucket.preempt_retries = 0;
                            if bucket.notices.is_empty() {
                                guard.remove(&key);
                                return;
                            }
                        } else {
                            return;
                        }
                    }
                }
            }
        }
    }
}

fn upsert_coalesced_notice(notices: &mut Vec<WorkerCallbackNotice>, notice: WorkerCallbackNotice) {
    if let Some(existing) = notices
        .iter_mut()
        .find(|item| item.task_id == notice.task_id && item.status == notice.status)
    {
        *existing = notice;
    } else {
        notices.push(notice);
    }
}

fn is_manager_session_busy(service: &SharedImGatewayService, session_key: &str) -> bool {
    service.agent_session_manager.is_session_active(session_key)
        || crate::im_gateway::external_cli::is_worker_session_active(session_key)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CallbackTurnOutcome {
    Completed,
    Preempted,
}

pub(crate) fn callback_debounce_duration() -> Duration {
    let ms = std::env::var(CALLBACK_DEBOUNCE_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_CALLBACK_DEBOUNCE_MS)
        .clamp(20, 10_000);
    Duration::from_millis(ms)
}

pub(crate) fn callback_timeout_duration() -> Duration {
    let secs = std::env::var(CALLBACK_TIMEOUT_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_CALLBACK_TIMEOUT_SECS)
        .clamp(5, 300);
    Duration::from_secs(secs)
}

pub(crate) fn callback_busy_wait_duration() -> Duration {
    let secs = std::env::var(CALLBACK_BUSY_WAIT_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_CALLBACK_BUSY_WAIT_SECS)
        .clamp(1, 600);
    Duration::from_secs(secs)
}

pub(crate) fn format_manager_callback_prompt(notices: &[WorkerCallbackNotice]) -> String {
    let mut lines = vec![
        "[Bifrost Manager Worker Event Notification — internal callback]".to_string(),
        "One or more managed background workers changed state. Respond promptly and concisely for the user using the structured summary below (avoid re-running heavy tools unless strictly required). Do not claim actions you have not verified.".to_string(),
    ];
    for notice in notices {
        lines.push(format!(
            "- Worker `{}` (`{}`): status=`{}`, runner=`{}`, work_dir=`{}`",
            notice.task_id,
            notice.name,
            notice.status.as_str(),
            notice.runner_id,
            notice.work_dir
        ));
        if let Some(branch) = notice.worktree_branch.as_deref() {
            lines.push(format!("  worktree_branch: `{branch}`"));
        }
        if let Some(device) = notice.device_name.as_deref() {
            lines.push(format!("  device: `{device}`"));
        }
        if let Some(card_id) = notice.progress_card_message_id.as_deref() {
            lines.push(format!("  progress_card_message_id: `{card_id}`"));
        }
        if let Some(question) = notice.pending_question.as_deref() {
            lines.push(format!("  needs_input: {question}"));
        }
        if let Some(summary) = notice
            .summary
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            lines.push(format!("  summary: {}", truncate_chars(summary, 600)));
        }
        if let Some(error) = notice
            .error
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            lines.push(format!("  error: {}", truncate_chars(error, 400)));
        }
    }
    lines.push("[End Bifrost Manager Worker Event Notification]".to_string());
    lines.join("\n")
}

fn build_synthetic_callback_event(
    provider: &ImProviderConfig,
    route: &CallbackRoute,
    parent_session_key: &str,
    prompt: &str,
) -> ImEvent {
    let receive_id = route
        .im_receive_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| {
            provider
                .owner_open_id
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
        })
        .map(ToString::to_string);
    let is_group = parent_session_key.contains(":group:");
    let chat_type = if is_group { "group" } else { "p2p" }.to_string();
    let user_id = provider.owner_open_id.clone().or_else(|| {
        if route.im_receive_id_type.as_deref() == Some("open_id") {
            receive_id.clone()
        } else {
            None
        }
    });
    let thread_id = route
        .im_thread_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string);
    let reply_to_message_id = route
        .im_reply_to_message_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string);
    ImEvent {
        event_id: format!("mgr-cb-{}", uuid_short()),
        provider_id: provider.id.clone(),
        provider_type: provider.provider_type,
        event_type: "manager.callback".to_string(),
        source: ImEventSource {
            chat_id: receive_id,
            chat_type: Some(chat_type),
            user_id,
            user_name: None,
            sender_type: Some("system".to_string()),
            message_id: reply_to_message_id.clone(),
        },
        message: Some(ImEventMessage {
            text: prompt.to_string(),
            raw_type: Some("text".to_string()),
            thread_id,
            root_id: reply_to_message_id,
            ..Default::default()
        }),
        received_at: now_ms(),
        raw_digest: None,
    }
}

pub(super) async fn dispatch_manager_callback_turn(
    service: &SharedImGatewayService,
    key: &CallbackBucketKey,
    route: &CallbackRoute,
    notices: &[WorkerCallbackNotice],
    wait_budget: Duration,
) -> CallbackTurnOutcome {
    if notices.is_empty() {
        return CallbackTurnOutcome::Completed;
    }
    let Some(provider) = service.provider_store.get(&key.provider_id) else {
        warn!(
            provider_id = %key.provider_id,
            "skipping manager callback because provider was not found"
        );
        return CallbackTurnOutcome::Completed;
    };
    let prompt = format_manager_callback_prompt(notices);

    let base_agent_config = service.agent_config_store.load();
    let provider_agent_config = effective_agent_config_for_provider(&base_agent_config, &provider);
    let external_config = service.external_cli_config_store.load();
    let configured_runner = configured_runner_id_for_im_session(
        &service.group_context_store,
        &key.parent_session_key,
        &provider_agent_config,
    );
    let effective = crate::im_gateway::external_cli::effective_config_for_provider_and_runner(
        &external_config,
        Some(&provider.id),
        configured_runner.as_deref(),
    );
    if !effective.settings.enabled {
        warn!(
            provider_id = %provider.id,
            runner_id = %effective.runner_id,
            "runner disabled during manager callback; delivering direct fallback notice"
        );
        let fallback = format_fallback_user_notice(notices);
        deliver_manager_callback_to_im(
            service,
            &provider,
            route,
            &key.parent_session_key,
            notices,
            &fallback,
        )
        .await;
        return CallbackTurnOutcome::Completed;
    }

    let work_dir = if provider.is_manager_mode() {
        ensure_manager_workspace(&service.data_dir, &provider)
            .unwrap_or_else(|_| provider_agent_config.resolve_work_dir())
    } else {
        provider_agent_config.resolve_work_dir()
    };

    // Acquire the session cleanly, retrying briefly if another turn just took it.
    let take_started = Instant::now();
    let mut session = loop {
        if !crate::im_gateway::external_cli::is_worker_session_active(&key.parent_session_key) {
            if let Some(taken) = service
                .agent_session_manager
                .try_take_session_with_work_dir(
                    &key.parent_session_key,
                    Some(work_dir.display().to_string()),
                )
            {
                break taken;
            }
        }
        if take_started.elapsed() >= wait_budget {
            warn!(
                provider_id = %provider.id,
                session_key = %key.parent_session_key,
                "manager session remained busy; delivering direct fallback notice without interrupting active turn"
            );
            let fallback = format_fallback_user_notice(notices);
            deliver_manager_callback_to_im(
                service,
                &provider,
                route,
                &key.parent_session_key,
                notices,
                &fallback,
            )
            .await;
            return CallbackTurnOutcome::Completed;
        }
        tokio::time::sleep(Duration::from_millis(CALLBACK_BUSY_POLL_INTERVAL_MS)).await;
    };

    let mut current_prompt = prompt;
    let mut current_route = route.clone();
    let mut is_callback_turn = true;
    let mut current_priority_worker_id: Option<String> = None;
    let mut outcome = CallbackTurnOutcome::Completed;

    loop {
        let persisted_state = crate::im_gateway::session_state::load_session_state(
            &key.parent_session_key,
            &effective.settings.adapter,
            Some(&effective.runner_id),
        );
        let mut request = crate::im_gateway::external_cli::run_request_from_settings(
            current_prompt.clone(),
            Some(provider.id.clone()),
            Some(key.parent_session_key.clone()),
            &effective.settings,
        );
        request.work_dir = Some(work_dir.clone());
        let mut allowed = vec![work_dir.display().to_string()];
        let default_target = effective_agent_work_dir_for_provider(&base_agent_config, &provider);
        if let Some(target_dir) = default_target.as_ref() {
            if target_dir.exists() {
                let target_str = target_dir.display().to_string();
                if !allowed.contains(&target_str) {
                    allowed.push(target_str);
                }
            }
        }
        request.allow_work_dirs = allowed;

        let mgr_ctx = if provider.is_manager_mode() {
            let priority_worker = current_priority_worker_id
                .as_deref()
                .and_then(|tid| service.manager_store.get_task(tid).ok().flatten());
            let thread_reply_to = current_route.thread_reply_target();
            let thread_id = thread_reply_to.and_then(|_| {
                current_route
                    .im_thread_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
            });
            super::render_manager_runtime_context(
                &service.data_dir,
                service.proxy_port,
                &service.manager_store,
                &provider,
                &key.parent_session_key,
                current_route
                    .im_receive_id_type
                    .as_deref()
                    .zip(current_route.im_receive_id.as_deref()),
                thread_reply_to,
                thread_id,
                default_target.as_deref(),
                priority_worker.as_ref(),
            )
        } else {
            None
        };
        let synthetic_event = build_synthetic_callback_event(
            &provider,
            &current_route,
            &key.parent_session_key,
            &current_prompt,
        );
        let client = service.provider_client(&provider);
        let outbound_context = build_im_agent_outbound_context_with_manager(
            &client,
            &provider,
            &synthetic_event,
            mgr_ctx.as_deref(),
        );
        request.instructions = crate::im_gateway::external_cli::
            compose_external_cli_message_instructions_with_channel_context(
                session.user_turn_count() == 0,
                provider_agent_config.base_instructions.as_deref(),
                provider_agent_config.developer_instructions.as_deref(),
                provider_agent_config.user_instructions.as_deref(),
                effective.settings.instructions.as_deref(),
                Some(&outbound_context),
            );

        if let Some(state) = persisted_state.as_ref() {
            crate::im_gateway::external_cli::apply_external_cli_session_overrides_to_run_request(
                &mut request,
                Some(state),
            );
            let metadata = crate::im_gateway::session_state::metadata_from_state(state);
            apply_external_cli_resume_metadata(&mut request, &metadata);
        }

        let runtime = crate::im_gateway::external_cli::ExternalCliRuntime::new(
            crate::im_gateway::external_cli::default_runs_root(),
        );
        let result = if is_callback_turn {
            match tokio::time::timeout(
                callback_timeout_duration(),
                runtime.run_with_progress(request, None),
            )
            .await
            {
                Ok(inner) => inner,
                Err(_) => Err(format!(
                    "manager callback timed out after {}s",
                    callback_timeout_duration().as_secs()
                )),
            }
        } else {
            runtime.run_with_progress(request, None).await
        };

        if let Ok(ref run_result) = result {
            if is_callback_turn && matches!(run_result.status, ExternalCliRunStatus::Stopped) {
                outcome = CallbackTurnOutcome::Preempted;
                break;
            }
        }

        session
            .history
            .push(bifrost_agent::ChatMessage::user(&current_prompt));

        let reply_text = match result {
            Ok(run_result) => {
                let text = run_result.response.trim().to_string();
                let effective_reply = if text.is_empty() && is_callback_turn {
                    format_fallback_user_notice(notices)
                } else {
                    text
                };
                if !effective_reply.is_empty() {
                    session
                        .history
                        .push(bifrost_agent::ChatMessage::assistant(&effective_reply));
                }
                let _ = crate::im_gateway::session_state::upsert_session_state(
                    &key.parent_session_key,
                    &effective.settings.adapter,
                    Some(&effective.runner_id),
                    |state| {
                        state.work_dir = Some(work_dir.display().to_string());
                        state.latest_run_id = Some(run_result.run_id.clone());
                        if let Some(conv) = run_result.metadata.get("conversationId") {
                            state.external_conversation_id = Some(conv.clone());
                        }
                        if let Some(thread) = run_result.metadata.get("threadId") {
                            state.external_thread_id = Some(thread.clone());
                        }
                        state.last_user_message = Some(current_prompt.clone());
                        if !effective_reply.is_empty() {
                            state.last_response = Some(effective_reply.clone());
                        }
                        state.status = Some(format!("{:?}", run_result.status).to_lowercase());
                    },
                );
                effective_reply
            }
            Err(error) => {
                warn!(
                    provider_id = %provider.id,
                    session_key = %key.parent_session_key,
                    error = %error,
                    "manager callback runner execution failed; falling back to direct notice"
                );
                if is_callback_turn {
                    format_fallback_user_notice(notices)
                } else {
                    String::new()
                }
            }
        };

        if !reply_text.trim().is_empty() {
            deliver_manager_callback_to_im(
                service,
                &provider,
                &current_route,
                &key.parent_session_key,
                if is_callback_turn { notices } else { &[] },
                &reply_text,
            )
            .await;
        }

        // Drain any inbound user messages queued while this Manager callback turn held the
        // session active so no inbound user message is ever orphaned in `queue_manager`.
        match service
            .queue_manager
            .pop_queue_item(&key.parent_session_key)
        {
            Some(next_item) => {
                is_callback_turn = false;
                current_prompt = next_item.message;
                if let Some(qctx) = next_item.context.as_ref() {
                    current_route.im_thread_id = qctx.thread_id.clone();
                    current_route.im_reply_to_message_id =
                        qctx.message_id.clone().or_else(|| qctx.root_id.clone());
                } else {
                    current_route.im_thread_id = None;
                    current_route.im_reply_to_message_id = None;
                }
                current_priority_worker_id = next_item.context.as_ref().and_then(|ctx| {
                    let event_id = ctx.event_id.as_str();
                    let orig = service
                        .event_store
                        .list_by_provider(&provider.id)
                        .into_iter()
                        .rev()
                        .find(|ev| ev.event_id == event_id)?;
                    let msg = orig.message.as_ref()?;
                    let mut cands = Vec::new();
                    if let Some(root) = msg.root_id.as_deref() {
                        cands.push(root);
                    }
                    if let Some(parent) = msg.parent_id.as_deref() {
                        cands.push(parent);
                    }
                    if let Some(reply_id) =
                        msg.reply_to.as_ref().and_then(|r| r.message_id.as_deref())
                    {
                        cands.push(reply_id);
                    }
                    service
                        .manager_store
                        .resolve_worker_anchor(&provider.id, &cands)
                        .ok()
                        .flatten()
                        .map(|(_, task)| task.task_id)
                });
            }
            None => break,
        }
    }
    service.agent_session_manager.return_session(session);
    outcome
}

fn format_fallback_user_notice(notices: &[WorkerCallbackNotice]) -> String {
    let mut lines = vec!["**Worker 任务状态更新**".to_string()];
    for notice in notices {
        let detail = notice
            .error
            .as_deref()
            .or(notice.summary.as_deref())
            .or(notice.pending_question.as_deref())
            .unwrap_or("-");
        lines.push(format!(
            "- `{}` ({}) → **{}**：{}",
            notice.task_id,
            notice.name,
            notice.status.as_str(),
            truncate_chars(detail, 240)
        ));
    }
    lines.join("\n")
}

async fn deliver_manager_callback_to_im(
    service: &SharedImGatewayService,
    provider: &ImProviderConfig,
    route: &CallbackRoute,
    parent_session_key: &str,
    notices: &[WorkerCallbackNotice],
    text: &str,
) {
    let Some(receive_id) = route
        .im_receive_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| {
            provider
                .owner_open_id
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
        })
    else {
        return;
    };
    let receive_id_type = route
        .im_receive_id_type
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or(if receive_id.starts_with("oc_") {
            "chat_id"
        } else {
            "open_id"
        });

    let target = ImTarget {
        id: "__manager_callback__".to_string(),
        provider_id: provider.id.clone(),
        display_name: "Manager Callback".to_string(),
        receive_id_type: receive_id_type.to_string(),
        receive_id: receive_id.to_string(),
        default_msg_type: "text".to_string(),
        enabled: true,
        created_at: 0,
        updated_at: 0,
    };
    let client = service.provider_client(provider);
    let send_result = match (provider.provider_type, client.feishu()) {
        (crate::im_gateway::types::ImProviderType::Feishu, Some(feishu)) => {
            let uuid = uuid::Uuid::new_v4().to_string();
            if let Some(reply_msg_id) = route.thread_reply_target() {
                match feishu
                    .reply_post_markdown(provider, reply_msg_id, text, true, Some(&uuid))
                    .await
                {
                    Ok(res) => Ok(res),
                    Err(reply_err) => {
                        warn!(
                            provider_id = %provider.id,
                            reply_to_message_id = %reply_msg_id,
                            error = %reply_err,
                            "Feishu thread callback reply failed; falling back to direct send"
                        );
                        feishu
                            .send_post_markdown(provider, &target, text, Some(&uuid))
                            .await
                    }
                }
            } else {
                feishu
                    .send_post_markdown(provider, &target, text, Some(&uuid))
                    .await
            }
        }
        _ => client.send_text(provider, &target, text).await,
    };
    let status = if send_result.is_ok() {
        MessageStatus::Success
    } else {
        MessageStatus::Failed
    };
    let message_id = send_result
        .as_ref()
        .ok()
        .and_then(|res| res.message_id.clone());
    if let (Some(msg_id), [single_notice]) = (message_id.as_deref(), notices) {
        if let Ok(Some(task)) = service.manager_store.get_task(&single_notice.task_id) {
            let _ = service.manager_store.upsert_worker_anchor(
                &crate::im_gateway::ManagerWorkerAnchor {
                    provider_id: provider.id.clone(),
                    message_id: msg_id.to_string(),
                    task_id: task.task_id,
                    chat_id: receive_id.to_string(),
                    worker_session_key: task.worker_session_key,
                    manager_session_key: parent_session_key.to_string(),
                    kind: "callback_summary".to_string(),
                    created_at: now_ms(),
                },
            );
        }
    }
    let error = send_result.err().map(|err| err.to_string());
    let _ = service.message_log_store.add(ImMessageLog {
        id: uuid_short(),
        provider_id: provider.id.clone(),
        direction: MessageDirection::Outbound,
        status,
        timestamp: now_ms(),
        target_id: Some(receive_id.to_string()),
        target_name: Some("Manager Callback".to_string()),
        message_id,
        msg_type: Some("manager_callback".to_string()),
        content_preview: Some(truncate_chars(text, 200)),
        content: Some(text.to_string()),
        trigger: Some("manager_callback".to_string()),
        error,
        sender_open_id: None,
        event_id: None,
        reaction_added: None,
    });
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_manager_callback_prompt_and_fallback_include_key_fields() {
        let notices = vec![WorkerCallbackNotice {
            task_id: "wt_abc".to_string(),
            name: "Fix tests".to_string(),
            status: ManagerTaskStatus::Completed,
            runner_id: "codex".to_string(),
            work_dir: "/tmp/repo".to_string(),
            worktree_branch: Some("bifrost-worker/wt_abc".to_string()),
            device_name: Some("sg-server".to_string()),
            summary: Some("All green".to_string()),
            error: None,
            pending_question: None,
            progress_card_message_id: Some("om_card_9".to_string()),
        }];
        let prompt = format_manager_callback_prompt(&notices);
        assert!(prompt.contains("[Bifrost Manager Worker Event Notification"));
        assert!(prompt.contains("wt_abc"));
        assert!(prompt.contains("bifrost-worker/wt_abc"));
        assert!(prompt.contains("sg-server"));
        assert!(prompt.contains("om_card_9"));
        assert!(prompt.contains("All green"));

        let fallback = format_fallback_user_notice(&notices);
        assert!(fallback.contains("wt_abc"));
        assert!(fallback.contains("completed"));
        assert!(fallback.contains("All green"));
    }

    #[test]
    fn upsert_coalesced_notice_deduplicates_same_task_and_status() {
        let mut notices = Vec::new();
        let make = |task_id: &str, status: ManagerTaskStatus, summary: &str| WorkerCallbackNotice {
            task_id: task_id.to_string(),
            name: "Task".to_string(),
            status,
            runner_id: "codex".to_string(),
            work_dir: "/tmp".to_string(),
            worktree_branch: None,
            device_name: None,
            summary: Some(summary.to_string()),
            error: None,
            pending_question: None,
            progress_card_message_id: None,
        };
        upsert_coalesced_notice(
            &mut notices,
            make("wt_1", ManagerTaskStatus::NeedsInput, "v1"),
        );
        upsert_coalesced_notice(
            &mut notices,
            make("wt_1", ManagerTaskStatus::NeedsInput, "v2"),
        );
        upsert_coalesced_notice(
            &mut notices,
            make("wt_1", ManagerTaskStatus::Completed, "done"),
        );
        upsert_coalesced_notice(
            &mut notices,
            make("wt_2", ManagerTaskStatus::Completed, "ok"),
        );
        assert_eq!(notices.len(), 3);
        assert_eq!(notices[0].summary.as_deref(), Some("v2"));
        assert_eq!(notices[1].status, ManagerTaskStatus::Completed);
        assert_eq!(notices[2].task_id, "wt_2");
    }

    #[test]
    fn callback_bucket_keys_isolate_distinct_threads_and_strip_non_thread_reply_id() {
        let thread_a = CallbackRoute {
            im_receive_id_type: Some(" chat_id ".to_string()),
            im_receive_id: Some("oc_1".to_string()),
            im_reply_to_message_id: Some("om_a".to_string()),
            im_thread_id: Some("omt_a".to_string()),
        }
        .normalized();
        let thread_b = CallbackRoute {
            im_receive_id_type: Some("chat_id".to_string()),
            im_receive_id: Some("oc_1".to_string()),
            im_reply_to_message_id: Some("om_b".to_string()),
            im_thread_id: Some("omt_b".to_string()),
        }
        .normalized();
        let main_chat_with_quote = CallbackRoute {
            im_receive_id_type: Some("chat_id".to_string()),
            im_receive_id: Some("oc_1".to_string()),
            im_reply_to_message_id: Some("om_quote".to_string()),
            im_thread_id: None,
        }
        .normalized();
        let main_chat_plain = CallbackRoute {
            im_receive_id_type: Some("chat_id".to_string()),
            im_receive_id: Some("oc_1".to_string()),
            im_reply_to_message_id: None,
            im_thread_id: Some("   ".to_string()),
        }
        .normalized();

        assert_ne!(thread_a, thread_b);
        assert_ne!(thread_a, main_chat_with_quote);
        assert_eq!(main_chat_with_quote, main_chat_plain);
        assert_eq!(main_chat_with_quote.thread_reply_target(), None);
        assert_eq!(thread_a.thread_reply_target(), Some("om_a"));
    }
}
