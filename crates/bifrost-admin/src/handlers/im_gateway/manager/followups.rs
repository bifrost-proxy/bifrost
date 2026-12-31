use std::collections::HashSet;

use hyper::{body::Incoming, Method, Request, Response, StatusCode};
use serde::{Deserialize, Serialize};

use crate::handlers::{error_response, json_response, method_not_allowed, BoxBody};
use crate::im_gateway::manager_store::{ManagerTask, ManagerTaskFilter, ManagerTaskStatus};
use crate::im_gateway::types::ImSchedule;
use crate::im_gateway::{ImManagerStore, ImScheduleStore};

use super::super::*;
use super::callbacks::WorkerCallbackNotice;

pub(crate) const MAX_SMART_FOLLOW_UPS: usize = 3;
pub(crate) const DEFAULT_FOLLOW_UP_TTL_SECS: u64 = 300;
const MAX_FOLLOW_UP_TTL_SECS: u64 = 3_600;
const MAX_MANUAL_FOLLOW_UP_CHARS: usize = 100;
const MAX_DYNAMIC_FOLLOW_UP_CHARS: usize = 28;
const DEFAULT_RECOMMEND_TASK_LIMIT: usize = 8;
const MAX_RECOMMEND_TASK_LIMIT: usize = 30;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetFollowUpsRequest {
    #[serde(default, alias = "provider_id")]
    provider_id: String,
    #[serde(default, alias = "session_key", alias = "session")]
    session_key: String,
    #[serde(default, alias = "items", alias = "follow_ups", alias = "followUps")]
    suggestions: Vec<String>,
    #[serde(default, alias = "ttl_secs")]
    ttl_secs: Option<u64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SetFollowUpsResponse {
    ok: bool,
    provider_id: String,
    session_key: String,
    suggestions: Vec<String>,
    ttl_secs: u64,
    created_at: u64,
    expires_at: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RecommendTaskSummary {
    task_id: String,
    name: String,
    status: String,
    runner_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pending_question: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    updated_at: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RecommendTaskCounts {
    needs_input: usize,
    running: usize,
    failed: usize,
    completed: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RecommendScheduleSummary {
    id: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_run_at: Option<u64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RecommendFollowUpsResponse {
    provider_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_key: Option<String>,
    recent_tasks: Vec<RecommendTaskSummary>,
    task_counts: RecommendTaskCounts,
    active_schedules: Vec<RecommendScheduleSummary>,
    suggested_follow_ups: Vec<String>,
}

fn collapse_single_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_to_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        if max_chars == 1 {
            "…".to_string()
        } else {
            let shortened: String = prefix.chars().take(max_chars - 1).collect();
            format!("{shortened}…")
        }
    } else {
        prefix
    }
}

/// Normalize caller-supplied follow-up items: collapse whitespace, drop empties,
/// deduplicate preserving order, safely truncate to Feishu's 100-char ceiling,
/// and keep at most 3 entries.
pub(crate) fn normalize_manual_follow_ups(raw: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(MAX_SMART_FOLLOW_UPS);
    for item in raw {
        let cleaned = collapse_single_line(item);
        if cleaned.is_empty() {
            continue;
        }
        let truncated = truncate_to_chars(&cleaned, MAX_MANUAL_FOLLOW_UP_CHARS);
        if seen.insert(truncated.clone()) {
            out.push(truncated);
            if out.len() >= MAX_SMART_FOLLOW_UPS {
                break;
            }
        }
    }
    out
}

fn format_task_follow_up(prefix: &str, raw_name: &str, suffix: &str) -> String {
    let name = collapse_single_line(raw_name);
    let effective_name = if name.is_empty() {
        "当前任务"
    } else {
        name.as_str()
    };
    let fixed_chars = prefix.chars().count() + suffix.chars().count();
    let budget = MAX_DYNAMIC_FOLLOW_UP_CHARS.saturating_sub(fixed_chars);
    let short_name = truncate_to_chars(effective_name, budget.max(1));
    format!("{prefix}{short_name}{suffix}")
}

fn push_dynamic_suggestion(out: &mut Vec<String>, seen: &mut HashSet<String>, candidate: String) {
    if out.len() >= MAX_SMART_FOLLOW_UPS {
        return;
    }
    let cleaned = collapse_single_line(&candidate);
    if cleaned.is_empty() {
        return;
    }
    let bounded = truncate_to_chars(&cleaned, MAX_DYNAMIC_FOLLOW_UP_CHARS);
    if seen.insert(bounded.clone()) {
        out.push(bounded);
    }
}

/// Dynamically synthesize 3 concise, natural Chinese follow-up suggestions
/// (each <= 28 chars) based on recent Worker tasks, active schedules, and any
/// just-arrived callback notices.
pub(in crate::handlers::im_gateway) fn generate_dynamic_follow_up_suggestions(
    tasks: &[ManagerTask],
    active_schedules: &[ImSchedule],
    callback_notices: &[WorkerCallbackNotice],
    ctx: FollowUpContext,
) -> Vec<String> {
    match ctx {
        FollowUpContext::ExplicitOnly => return vec![],
        FollowUpContext::Help => {
            return vec![
                "/status".to_string(),
                "/model".to_string(),
                "/resume".to_string(),
            ];
        }
        FollowUpContext::Status => {
            return vec![
                "/model".to_string(),
                "/effort".to_string(),
                "/resume".to_string(),
            ];
        }
        FollowUpContext::Welcome
        | FollowUpContext::TaskCompleted { .. }
        | FollowUpContext::NormalReply => {}
    }

    let mut out = Vec::with_capacity(MAX_SMART_FOLLOW_UPS);
    let mut seen = HashSet::new();
    let mut suggested_failure = false;

    // 0. Prioritize tasks from the current Worker callback turn (if any).
    for status_tier in [
        ManagerTaskStatus::NeedsInput,
        ManagerTaskStatus::Failed,
        ManagerTaskStatus::Running,
        ManagerTaskStatus::Queued,
        ManagerTaskStatus::Completed,
        ManagerTaskStatus::Stopped,
    ] {
        for notice in callback_notices
            .iter()
            .filter(|notice| notice.status == status_tier)
        {
            match notice.status {
                ManagerTaskStatus::NeedsInput => push_dynamic_suggestion(
                    &mut out,
                    &mut seen,
                    format_task_follow_up("回复「", &notice.name, "」的确认问题"),
                ),
                ManagerTaskStatus::Failed => {
                    suggested_failure = true;
                    push_dynamic_suggestion(
                        &mut out,
                        &mut seen,
                        format_task_follow_up("分析「", &notice.name, "」失败原因并重试"),
                    );
                }
                ManagerTaskStatus::Running | ManagerTaskStatus::Queued => push_dynamic_suggestion(
                    &mut out,
                    &mut seen,
                    format_task_follow_up("查看「", &notice.name, "」的最新进展"),
                ),
                ManagerTaskStatus::Completed => {
                    let suffix = if notice.worktree_branch.is_some() {
                        "」的改动摘要"
                    } else {
                        "」的执行结果"
                    };
                    push_dynamic_suggestion(
                        &mut out,
                        &mut seen,
                        format_task_follow_up("查看「", &notice.name, suffix),
                    );
                }
                ManagerTaskStatus::Stopped => push_dynamic_suggestion(
                    &mut out,
                    &mut seen,
                    format_task_follow_up("重试「", &notice.name, "」任务"),
                ),
                ManagerTaskStatus::Archived => {}
            }
        }
    }

    let non_archived: Vec<&ManagerTask> = tasks
        .iter()
        .filter(|task| task.status != ManagerTaskStatus::Archived)
        .collect();

    // 1. needs_input workers
    for task in non_archived
        .iter()
        .filter(|task| task.status == ManagerTaskStatus::NeedsInput)
    {
        push_dynamic_suggestion(
            &mut out,
            &mut seen,
            format_task_follow_up("回复「", &task.name, "」的确认问题"),
        );
    }

    // 2. running / queued workers (primary progress check)
    let running_tasks: Vec<&&ManagerTask> = non_archived
        .iter()
        .filter(|task| {
            matches!(
                task.status,
                ManagerTaskStatus::Running | ManagerTaskStatus::Queued
            )
        })
        .collect();
    for task in &running_tasks {
        push_dynamic_suggestion(
            &mut out,
            &mut seen,
            format_task_follow_up("查看「", &task.name, "」的最新进展"),
        );
    }

    // 3. failed workers
    for task in non_archived
        .iter()
        .filter(|task| task.status == ManagerTaskStatus::Failed)
    {
        suggested_failure = true;
        push_dynamic_suggestion(
            &mut out,
            &mut seen,
            format_task_follow_up("分析「", &task.name, "」失败原因并重试"),
        );
    }

    // 4. completed (unarchived) workers
    let completed_tasks: Vec<&&ManagerTask> = non_archived
        .iter()
        .filter(|task| task.status == ManagerTaskStatus::Completed)
        .collect();
    for task in &completed_tasks {
        let suffix = if task.worktree_branch.is_some() {
            "」的改动摘要"
        } else {
            "」的执行结果"
        };
        push_dynamic_suggestion(
            &mut out,
            &mut seen,
            format_task_follow_up("查看「", &task.name, suffix),
        );
    }

    // Secondary task actions when slots remain: stop a running worker / archive completed tasks.
    if let Some(running) = running_tasks.first() {
        push_dynamic_suggestion(
            &mut out,
            &mut seen,
            format_task_follow_up("停止「", &running.name, "」"),
        );
    }
    let has_completed = !completed_tasks.is_empty()
        || callback_notices
            .iter()
            .any(|notice| notice.status == ManagerTaskStatus::Completed);
    if has_completed {
        push_dynamic_suggestion(&mut out, &mut seen, "清理并归档已完成任务".to_string());
    }

    // 5. Active schedules
    if active_schedules.iter().any(|schedule| schedule.enabled) {
        push_dynamic_suggestion(
            &mut out,
            &mut seen,
            "查看定时任务列表和下次执行时间".to_string(),
        );
    }

    // 6. Contextual & natural Chinese defaults to always pad up to 3 suggestions.
    if matches!(ctx, FollowUpContext::TaskCompleted { failed: true }) && !suggested_failure {
        push_dynamic_suggestion(&mut out, &mut seen, "分析刚才失败的原因并重试".to_string());
    }
    for fallback in [
        "看看今天有哪些待办和未合入 MR",
        "创建一个定时巡检或提醒任务",
        "查看当前工作区与运行状态",
    ] {
        push_dynamic_suggestion(&mut out, &mut seen, fallback.to_string());
    }

    out
}

pub(crate) fn active_provider_schedules(
    schedule_store: &ImScheduleStore,
    provider_id: &str,
) -> Vec<ImSchedule> {
    let provider_id = provider_id.trim();
    schedule_store
        .list()
        .into_iter()
        .filter(|schedule| {
            schedule.enabled
                && schedule
                    .message_channel
                    .as_ref()
                    .is_some_and(|channel| channel.provider_id == provider_id)
        })
        .collect()
}

/// Resolve the final 1..=3 smart follow-up suggestions for an outbound Manager
/// reply:
/// 1. Explicit slash commands (`/help`, `/status`) keep slash-focused items
///    without consuming pending Manager follow-ups.
/// 2. When `consume_pending` is true, atomically consumes pending follow-ups
///    registered via `POST /manager/followups` (SQLite-backed, cross-process).
/// 3. Falls back to dynamic task- & schedule-aware suggestions.
#[allow(clippy::too_many_arguments)]
pub(in crate::handlers::im_gateway) fn resolve_smart_follow_ups(
    manager_store: Option<&ImManagerStore>,
    schedule_store: Option<&ImScheduleStore>,
    provider_id: &str,
    session_key: Option<&str>,
    callback_notices: &[WorkerCallbackNotice],
    ctx: FollowUpContext,
    consume_pending: bool,
) -> Vec<String> {
    if matches!(ctx, FollowUpContext::Help | FollowUpContext::Status) {
        return generate_dynamic_follow_up_suggestions(&[], &[], &[], ctx);
    }

    if consume_pending {
        if let (Some(store), Some(sk)) = (
            manager_store,
            session_key.map(str::trim).filter(|v| !v.is_empty()),
        ) {
            if let Ok(Some(pending)) = store.take_pending_followups(provider_id, sk, now_ms()) {
                let normalized = normalize_manual_follow_ups(&pending.suggestions);
                if !normalized.is_empty() {
                    return normalized;
                }
            }
        }
    }

    if ctx == FollowUpContext::ExplicitOnly {
        return vec![];
    }
    let tasks = manager_store
        .and_then(|store| {
            store
                .list_tasks(&ManagerTaskFilter {
                    provider_id: Some(provider_id.to_string()),
                    include_archived: false,
                    limit: Some(12),
                    ..Default::default()
                })
                .ok()
        })
        .unwrap_or_default();
    let schedules = schedule_store
        .map(|store| active_provider_schedules(store, provider_id))
        .unwrap_or_default();

    generate_dynamic_follow_up_suggestions(&tasks, &schedules, callback_notices, ctx)
}

pub(super) async fn handle_manager_followups(
    req: Request<Incoming>,
    service: &SharedImGatewayService,
    rest: &str,
) -> Response<BoxBody> {
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() {
        return match *req.method() {
            Method::POST => handle_set_followups(req, service).await,
            _ => method_not_allowed(),
        };
    }
    if rest == "/recommend" {
        return match *req.method() {
            Method::GET => handle_recommend_followups(&req, service),
            _ => method_not_allowed(),
        };
    }
    error_response(
        StatusCode::NOT_FOUND,
        "Manager followups endpoint not found",
    )
}

async fn handle_set_followups(
    req: Request<Incoming>,
    service: &SharedImGatewayService,
) -> Response<BoxBody> {
    let body: SetFollowUpsRequest = match read_body_json(req).await {
        Ok(value) => value,
        Err(resp) => return resp,
    };
    let provider_id = body.provider_id.trim();
    if provider_id.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "provider_id is required");
    }
    if service.provider_store.get(provider_id).is_none() {
        return error_response(StatusCode::NOT_FOUND, "Provider not found");
    }
    let session_key = body.session_key.trim();
    if session_key.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "session_key is required");
    }
    let ttl_secs = match body.ttl_secs {
        Some(0) => {
            return error_response(StatusCode::BAD_REQUEST, "ttl_secs must be greater than 0");
        }
        Some(secs) => secs.clamp(1, MAX_FOLLOW_UP_TTL_SECS),
        None => DEFAULT_FOLLOW_UP_TTL_SECS,
    };
    let suggestions = normalize_manual_follow_ups(&body.suggestions);
    if suggestions.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "at least one non-empty follow-up suggestion is required",
        );
    }

    let created_at = now_ms();
    let expires_at = created_at.saturating_add(ttl_secs.saturating_mul(1_000));
    match service.manager_store.set_pending_followups(
        provider_id,
        session_key,
        &suggestions,
        created_at,
        expires_at,
    ) {
        Ok(saved) => json_response(&SetFollowUpsResponse {
            ok: true,
            provider_id: saved.provider_id,
            session_key: saved.session_key,
            suggestions: saved.suggestions,
            ttl_secs,
            created_at: saved.created_at,
            expires_at: saved.expires_at,
        }),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &error),
    }
}

fn handle_recommend_followups(
    req: &Request<Incoming>,
    service: &SharedImGatewayService,
) -> Response<BoxBody> {
    let query = req.uri().query().unwrap_or_default();
    let mut provider_id: Option<String> = None;
    let mut session_key: Option<String> = None;
    let mut limit = DEFAULT_RECOMMEND_TASK_LIMIT;

    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            continue;
        }
        match key.as_ref() {
            "provider_id" | "providerId" => provider_id = Some(trimmed.to_string()),
            "session_key" | "sessionKey" | "session" => session_key = Some(trimmed.to_string()),
            "limit" => {
                if let Ok(parsed) = trimmed.parse::<usize>() {
                    limit = parsed.clamp(1, MAX_RECOMMEND_TASK_LIMIT);
                }
            }
            _ => {}
        }
    }

    let Some(provider_id) = provider_id else {
        return error_response(StatusCode::BAD_REQUEST, "provider_id is required");
    };
    if service.provider_store.get(&provider_id).is_none() {
        return error_response(StatusCode::NOT_FOUND, "Provider not found");
    }

    let tasks = match service.manager_store.list_tasks(&ManagerTaskFilter {
        provider_id: Some(provider_id.clone()),
        include_archived: false,
        limit: Some(limit),
        ..Default::default()
    }) {
        Ok(tasks) => tasks,
        Err(error) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error),
    };
    let active_schedules = active_provider_schedules(&service.schedule_store, &provider_id);
    let suggested_follow_ups = generate_dynamic_follow_up_suggestions(
        &tasks,
        &active_schedules,
        &[],
        FollowUpContext::NormalReply,
    );

    let mut counts = RecommendTaskCounts {
        needs_input: 0,
        running: 0,
        failed: 0,
        completed: 0,
    };
    let mut recent_tasks = Vec::with_capacity(tasks.len());
    for task in &tasks {
        match task.status {
            ManagerTaskStatus::NeedsInput => counts.needs_input += 1,
            ManagerTaskStatus::Running | ManagerTaskStatus::Queued => counts.running += 1,
            ManagerTaskStatus::Failed => counts.failed += 1,
            ManagerTaskStatus::Completed => counts.completed += 1,
            ManagerTaskStatus::Stopped | ManagerTaskStatus::Archived => {}
        }
        recent_tasks.push(RecommendTaskSummary {
            task_id: task.task_id.clone(),
            name: task.name.clone(),
            status: task.status.as_str().to_string(),
            runner_id: task.runner_id.clone(),
            worktree_branch: task.worktree_branch.clone(),
            pending_question: task.pending_question.as_ref().map(|q| q.question.clone()),
            summary: task.summary.as_deref().map(|s| truncate_to_chars(s, 180)),
            error: task.error.as_deref().map(|e| truncate_to_chars(e, 180)),
            updated_at: task.updated_at,
        });
    }

    let schedule_summaries = active_schedules
        .iter()
        .take(8)
        .map(|schedule| RecommendScheduleSummary {
            id: schedule.id.clone(),
            name: schedule.name.clone(),
            next_run_at: schedule.next_run_at,
        })
        .collect();

    json_response(&RecommendFollowUpsResponse {
        provider_id,
        session_key,
        recent_tasks,
        task_counts: counts,
        active_schedules: schedule_summaries,
        suggested_follow_ups,
    })
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::sync::Arc;

    use bytes::Bytes;
    use http_body_util::{BodyExt, Full};
    use hyper::body::Incoming;
    use hyper::server::conn::http1;
    use hyper::service::service_fn;
    use hyper::{Request, Response, StatusCode};
    use hyper_util::rt::TokioIo;
    use serde_json::{json, Value};

    use crate::handlers::im_gateway::handle_im_gateway;
    use crate::im_gateway::manager_store::{ManagerTaskRole, PendingWorkerQuestion};
    use crate::im_gateway::types::{
        ImEvent, ImEventMessage, ImEventSource, ImMessageChannelBinding, ImProviderConfig,
        ImProviderType, ImSchedule, MessageTargetMode, ScheduleTaskType, ScheduleTrigger,
    };

    use super::*;

    fn sample_task(
        task_id: &str,
        name: &str,
        status: ManagerTaskStatus,
        branch: Option<&str>,
    ) -> ManagerTask {
        ManagerTask {
            task_id: task_id.to_string(),
            provider_id: "feishu-main".to_string(),
            parent_session_key: "feishu-main:ou_owner".to_string(),
            worker_session_key: format!("mgr-worker:feishu-main:{task_id}"),
            name: name.to_string(),
            role: ManagerTaskRole::Worker,
            depth: 1,
            runner_id: "codex".to_string(),
            adapter: "codex".to_string(),
            model: None,
            reasoning_effort: None,
            prompt: "work".to_string(),
            work_dir: "/tmp/repo".to_string(),
            source_repo_dir: None,
            worktree_path: None,
            worktree_branch: branch.map(ToString::to_string),
            device_selector: None,
            device_name: None,
            remote_call_id: None,
            status,
            im_receive_id_type: Some("open_id".to_string()),
            im_receive_id: Some("ou_owner".to_string()),
            im_reply_to_message_id: None,
            im_reply_in_thread: false,
            im_thread_id: None,
            progress_card_message_id: None,
            show_progress_card: true,
            notify_parent: true,
            pending_question: (status == ManagerTaskStatus::NeedsInput).then(|| {
                PendingWorkerQuestion {
                    input_prompt_id: None,
                    question: "是否继续发布？".to_string(),
                    options: vec!["是".to_string(), "否".to_string()],
                    choice_card_message_id: None,
                    created_at: 100,
                }
            }),
            latest_run_id: None,
            summary: Some("已完成主要改动".to_string()),
            error: (status == ManagerTaskStatus::Failed).then(|| "test failed".to_string()),
            last_event_summary: None,
            adopted_external_session_id: None,
            created_at: 100,
            updated_at: 200,
            started_at: Some(100),
            finished_at: None,
        }
    }

    fn sample_schedule(id: &str, provider_id: &str, enabled: bool) -> ImSchedule {
        ImSchedule {
            id: id.to_string(),
            name: "每日巡检".to_string(),
            enabled,
            idempotency_key: None,
            message_channel: Some(ImMessageChannelBinding {
                provider_id: provider_id.to_string(),
                target_id: "__owner__".to_string(),
                target_mode: MessageTargetMode::Owner,
            }),
            trigger: ScheduleTrigger::Interval { every_ms: 60_000 },
            task_type: ScheduleTaskType::Manager,
            script: Default::default(),
            agent: None,
            manager: None,
            timeout_ms: 30_000,
            max_output_bytes: 1024,
            concurrency_policy: Default::default(),
            misfire_policy: None,
            misfire_grace_ms: None,
            max_runs: None,
            expires_at: None,
            max_consecutive_failures: None,
            retry: Default::default(),
            next_run_at: Some(999_000),
            last_run_at: None,
            last_run_id: None,
            last_run_status: None,
            run_count: 0,
            consecutive_failures: 0,
            auto_paused_reason: None,
            created_at: 100,
            updated_at: 100,
        }
    }

    fn sample_provider(id: &str, base_url: &str) -> ImProviderConfig {
        ImProviderConfig {
            id: id.to_string(),
            provider_type: ImProviderType::Feishu,
            display_name: "Feishu Test".to_string(),
            enabled: true,
            base_url: Some(base_url.to_string()),
            app_id: Some("cli_test".to_string()),
            secret_ref: Some("secret_test".to_string()),
            owner_open_id: Some("ou_owner".to_string()),
            owner_auth_enabled: true,
            non_owner_dm_policy: Default::default(),
            event_connection_enabled: false,
            event_types: Vec::new(),
            agent_config: None,
            group_thread_auto_follow: None,
            created_at: 100,
            updated_at: 100,
        }
    }

    async fn spawn_test_admin_server(
        service: SharedImGatewayService,
    ) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test admin");
        let addr = listener.local_addr().expect("local addr");
        let handle = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let svc = Arc::clone(&service);
                tokio::spawn(async move {
                    let handler = service_fn(move |req: Request<Incoming>| {
                        let svc = Arc::clone(&svc);
                        async move {
                            let raw_path = req.uri().path().to_string();
                            let path = raw_path
                                .strip_prefix("/_bifrost")
                                .unwrap_or(&raw_path)
                                .to_string();
                            let resp = handle_im_gateway(req, Some(svc), &path).await;
                            Ok::<_, std::convert::Infallible>(resp)
                        }
                    });
                    let _ = http1::Builder::new()
                        .keep_alive(false)
                        .serve_connection(TokioIo::new(stream), handler)
                        .await;
                });
            }
        });
        (addr, handle)
    }

    async fn spawn_mock_feishu_server(
        chat_mode_for_group: &'static str,
    ) -> (
        String,
        Arc<parking_lot::Mutex<Vec<(String, Value)>>>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock feishu");
        let addr = listener.local_addr().expect("mock feishu addr");
        let captured = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let captured_srv = Arc::clone(&captured);
        let seq = Arc::new(std::sync::atomic::AtomicUsize::new(1));
        let handle = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let captured = Arc::clone(&captured_srv);
                let seq = Arc::clone(&seq);
                tokio::spawn(async move {
                    let handler = service_fn(move |req: Request<Incoming>| {
                        let captured = Arc::clone(&captured);
                        let seq = Arc::clone(&seq);
                        async move {
                            let path = req.uri().path().to_string();
                            let bytes = req
                                .into_body()
                                .collect()
                                .await
                                .map(|c| c.to_bytes())
                                .unwrap_or_default();
                            let payload: Value =
                                serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
                            captured.lock().push((path.clone(), payload));

                            let body = if path.ends_with("/auth/v3/tenant_access_token/internal") {
                                json!({"code": 0, "tenant_access_token": "tok_test", "expire": 7200})
                            } else if path.contains("/im/v1/chats/") {
                                let mode = if path.contains("oc_group_chat") {
                                    chat_mode_for_group
                                } else {
                                    "p2p"
                                };
                                json!({"code": 0, "data": {"chat_id": "oc_x", "chat_mode": mode, "external": false}})
                            } else if path.ends_with("/push_follow_up") {
                                json!({"code": 0, "msg": "ok"})
                            } else {
                                let id = seq.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                json!({"code": 0, "data": {"message_id": format!("om_feishu_{id}")}})
                            };
                            Ok::<_, std::convert::Infallible>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header("content-type", "application/json")
                                    .body(Full::new(Bytes::from(body.to_string())))
                                    .unwrap(),
                            )
                        }
                    });
                    let _ = http1::Builder::new()
                        .keep_alive(false)
                        .serve_connection(TokioIo::new(stream), handler)
                        .await;
                });
            }
        });
        (format!("http://{addr}/open-apis"), captured, handle)
    }

    async fn http_json_req(
        addr: SocketAddr,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let client = reqwest::Client::new();
        let url = format!("http://{addr}{path}");
        let mut req = client.request(method.parse().expect("method"), url);
        if let Some(payload) = body {
            req = req.json(&payload);
        }
        let resp = req.send().await.expect("send http request");
        let status = resp.status().as_u16();
        let value = resp.json::<Value>().await.unwrap_or_else(|_| json!({}));
        (status, value)
    }

    #[test]
    fn normalize_manual_follow_ups_trims_dedups_truncates_and_caps_at_three() {
        let long = "a".repeat(120);
        let raw = vec![
            "   ".to_string(),
            "  第一条\n  问题  ".to_string(),
            "第一条 问题".to_string(),
            long,
            "第三条".to_string(),
            "第四条被截断丢弃".to_string(),
        ];
        let normalized = normalize_manual_follow_ups(&raw);
        assert_eq!(normalized.len(), 3);
        assert_eq!(normalized[0], "第一条 问题");
        assert_eq!(normalized[1].chars().count(), MAX_MANUAL_FOLLOW_UP_CHARS);
        assert!(normalized[1].ends_with('…'));
        assert_eq!(normalized[2], "第三条");
        assert_eq!(truncate_to_chars("hello", 0), "");
        assert_eq!(truncate_to_chars("hello", 1), "…");
    }

    #[test]
    fn dynamic_suggestions_cover_all_priority_tiers_truncation_and_defaults() {
        // 1. Slash command contexts stay slash-focused
        assert_eq!(
            generate_dynamic_follow_up_suggestions(&[], &[], &[], FollowUpContext::Help),
            vec!["/status", "/model", "/resume"]
        );
        assert_eq!(
            generate_dynamic_follow_up_suggestions(&[], &[], &[], FollowUpContext::Status),
            vec!["/model", "/effort", "/resume"]
        );

        // 2. Empty state -> 3 natural Chinese defaults (no old static /status /model)
        let empty =
            generate_dynamic_follow_up_suggestions(&[], &[], &[], FollowUpContext::NormalReply);
        assert_eq!(empty.len(), 3);
        assert!(empty
            .iter()
            .all(|s| s.chars().count() <= MAX_DYNAMIC_FOLLOW_UP_CHARS));
        assert!(!empty
            .iter()
            .any(|s| s == "继续展开说明" || s == "/status" || s == "/model"));

        // 3. Failed turn with no task records injects failure analysis default
        let failed_turn = generate_dynamic_follow_up_suggestions(
            &[],
            &[],
            &[],
            FollowUpContext::TaskCompleted { failed: true },
        );
        assert_eq!(failed_turn.len(), 3);
        assert_eq!(failed_turn[0], "分析刚才失败的原因并重试");

        // 4. Priority ordering across needs_input + running + failed + completed + archived
        let tasks = vec![
            sample_task("wt_arch", "旧归档任务", ManagerTaskStatus::Archived, None),
            sample_task(
                "wt_done",
                "修复配置",
                ManagerTaskStatus::Completed,
                Some("fix/cfg"),
            ),
            sample_task("wt_fail", "单测排查", ManagerTaskStatus::Failed, None),
            sample_task("wt_run", "构建前端", ManagerTaskStatus::Running, None),
            sample_task("wt_ask", "发布审批", ManagerTaskStatus::NeedsInput, None),
        ];
        let prioritized =
            generate_dynamic_follow_up_suggestions(&tasks, &[], &[], FollowUpContext::NormalReply);
        assert_eq!(prioritized.len(), 3);
        assert!(prioritized[0].contains("回复「发布审批」的确认问题"));
        assert!(prioritized[1].contains("查看「构建前端」的最新进展"));
        assert!(prioritized[2].contains("分析「单测排查」失败原因并重试"));

        // 5. Running-only offers progress + stop + fallback
        let running_only = vec![sample_task(
            "wt_r1",
            "这是一个非常非常非常非常长的后台构建和回归验证任务标题",
            ManagerTaskStatus::Running,
            None,
        )];
        let running_items = generate_dynamic_follow_up_suggestions(
            &running_only,
            &[],
            &[],
            FollowUpContext::NormalReply,
        );
        assert_eq!(running_items.len(), 3);
        assert!(running_items[0].starts_with("查看「"));
        assert!(running_items[1].starts_with("停止「"));
        assert!(running_items
            .iter()
            .all(|s| s.chars().count() <= MAX_DYNAMIC_FOLLOW_UP_CHARS));

        // 6. Completed with branch vs without branch + active schedule
        let completed_branch = vec![sample_task(
            "wt_c1",
            "智能推荐",
            ManagerTaskStatus::Completed,
            Some("feat/smart-followups"),
        )];
        let schedules = vec![
            sample_schedule("sched_off", "feishu-main", false),
            sample_schedule("sched_on", "feishu-main", true),
        ];
        let completed_items = generate_dynamic_follow_up_suggestions(
            &completed_branch,
            &schedules,
            &[],
            FollowUpContext::NormalReply,
        );
        assert_eq!(completed_items.len(), 3);
        assert_eq!(completed_items[0], "查看「智能推荐」的改动摘要");
        assert_eq!(completed_items[1], "清理并归档已完成任务");
        assert_eq!(completed_items[2], "查看定时任务列表和下次执行时间");

        let completed_no_branch = vec![sample_task(
            "wt_c2",
            "  ",
            ManagerTaskStatus::Completed,
            None,
        )];
        let no_branch_items = generate_dynamic_follow_up_suggestions(
            &completed_no_branch,
            &[],
            &[],
            FollowUpContext::NormalReply,
        );
        assert_eq!(no_branch_items[0], "查看「当前任务」的执行结果");

        // 7. Callback notices take precedence over generic task list (all status variants)
        let notices_a = vec![
            WorkerCallbackNotice::from_task(&sample_task(
                "wt_cb_ask",
                "需要确认任务",
                ManagerTaskStatus::NeedsInput,
                None,
            )),
            WorkerCallbackNotice::from_task(&sample_task(
                "wt_cb_run",
                "运行中任务",
                ManagerTaskStatus::Running,
                None,
            )),
            WorkerCallbackNotice::from_task(&sample_task(
                "wt_cb_done_plain",
                "普通完成任务",
                ManagerTaskStatus::Completed,
                None,
            )),
        ];
        let cb_a = generate_dynamic_follow_up_suggestions(
            &[],
            &[],
            &notices_a,
            FollowUpContext::NormalReply,
        );
        assert_eq!(cb_a.len(), 3);
        assert!(cb_a[0].contains("需要确认任务"));
        assert!(cb_a[1].contains("运行中任务"));
        assert_eq!(cb_a[2], "查看「普通完成任务」的执行结果");

        let notices = vec![
            WorkerCallbackNotice::from_task(&sample_task(
                "wt_cb_stop",
                "被停止任务",
                ManagerTaskStatus::Stopped,
                None,
            )),
            WorkerCallbackNotice::from_task(&sample_task(
                "wt_cb_done",
                "完成任务",
                ManagerTaskStatus::Completed,
                Some("feat/done"),
            )),
            WorkerCallbackNotice::from_task(&sample_task(
                "wt_cb_fail",
                "失败任务",
                ManagerTaskStatus::Failed,
                None,
            )),
        ];
        let cb_items = generate_dynamic_follow_up_suggestions(
            &[],
            &[],
            &notices,
            FollowUpContext::NormalReply,
        );
        assert_eq!(cb_items.len(), 3);
        assert!(cb_items[0].contains("失败任务"));
        assert!(cb_items[1].contains("完成任务"));
        assert!(cb_items[2].contains("被停止任务"));

        // 8. resolve_smart_follow_ups keeps slash items for Help/Status without store access
        assert_eq!(
            resolve_smart_follow_ups(
                None,
                None,
                "feishu-main",
                Some("feishu-main:ou_owner"),
                &[],
                FollowUpContext::Help,
                true,
            ),
            vec!["/status", "/model", "/resume"]
        );
    }

    #[tokio::test]
    async fn followups_http_api_p2p_delivery_callbacks_and_im_send_work_end_to_end() {
        let _env_guard = super::super::super::tests::IM_GATEWAY_TEST_ENV_LOCK
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await;
        let prev_allow = std::env::var_os("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL");
        std::env::set_var("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");

        let (feishu_url, captured, feishu_handle) = spawn_mock_feishu_server("group").await;
        let temp = tempfile::tempdir().expect("temp dir");
        let service = Arc::new(ImGatewayService::new(temp.path()));
        let provider = sample_provider("feishu-main", &feishu_url);
        service.provider_store.add(provider.clone()).unwrap();
        service
            .manager_store
            .create_task(&sample_task(
                "wt_run_1",
                "构建验证",
                ManagerTaskStatus::Running,
                None,
            ))
            .unwrap();
        service
            .manager_store
            .create_task(&sample_task(
                "wt_ask_1",
                "确认发布",
                ManagerTaskStatus::NeedsInput,
                None,
            ))
            .unwrap();
        service
            .manager_store
            .create_task(&sample_task(
                "wt_fail_1",
                "单测失败",
                ManagerTaskStatus::Failed,
                None,
            ))
            .unwrap();
        service
            .manager_store
            .create_task(&sample_task(
                "wt_done_1",
                "代码重构",
                ManagerTaskStatus::Completed,
                Some("feat/refactor"),
            ))
            .unwrap();
        service
            .manager_store
            .create_task(&sample_task(
                "wt_stop_1",
                "已停止任务",
                ManagerTaskStatus::Stopped,
                None,
            ))
            .unwrap();
        service
            .schedule_store
            .add(sample_schedule("sched_1", "feishu-main", true))
            .unwrap();

        let (addr, admin_handle) = spawn_test_admin_server(Arc::clone(&service)).await;

        // 1. Validation & error responses on HTTP API
        let (st, _) = http_json_req(
            addr,
            "GET",
            "/_bifrost/api/im-gateway/manager/followups",
            None,
        )
        .await;
        assert_eq!(st, 405);
        let (st, _) = http_json_req(
            addr,
            "POST",
            "/_bifrost/api/im-gateway/manager/followups/recommend",
            Some(json!({})),
        )
        .await;
        assert_eq!(st, 405);
        let (st, _) = http_json_req(
            addr,
            "GET",
            "/_bifrost/api/im-gateway/manager/followups/unknown",
            None,
        )
        .await;
        assert_eq!(st, 404);
        let (st, _) = http_json_req(
            addr,
            "POST",
            "/_bifrost/api/im-gateway/manager/followups",
            Some(json!({"providerId":"","sessionKey":"s","suggestions":["a"]})),
        )
        .await;
        assert_eq!(st, 400);
        let (st, _) = http_json_req(
            addr,
            "POST",
            "/_bifrost/api/im-gateway/manager/followups",
            Some(json!({"providerId":"missing","sessionKey":"s","suggestions":["a"]})),
        )
        .await;
        assert_eq!(st, 404);
        let (st, _) = http_json_req(
            addr,
            "POST",
            "/_bifrost/api/im-gateway/manager/followups",
            Some(json!({"providerId":"feishu-main","sessionKey":" ","suggestions":["a"]})),
        )
        .await;
        assert_eq!(st, 400);
        let (st, _) = http_json_req(addr, "POST", "/_bifrost/api/im-gateway/manager/followups", Some(json!({"providerId":"feishu-main","sessionKey":"s","suggestions":["a"],"ttlSecs":0}))).await;
        assert_eq!(st, 400);
        let (st, _) = http_json_req(
            addr,
            "POST",
            "/_bifrost/api/im-gateway/manager/followups",
            Some(json!({"providerId":"feishu-main","sessionKey":"s","suggestions":["  "]})),
        )
        .await;
        assert_eq!(st, 400);
        let (st, _) = http_json_req(
            addr,
            "GET",
            "/_bifrost/api/im-gateway/manager/followups/recommend",
            None,
        )
        .await;
        assert_eq!(st, 400);
        let (st, _) = http_json_req(
            addr,
            "GET",
            "/_bifrost/api/im-gateway/manager/followups/recommend?provider_id=missing",
            None,
        )
        .await;
        assert_eq!(st, 404);

        // 2. GET /recommend returns task summary, counts, schedules & 3 dynamic suggestions
        let (st, rec) = http_json_req(
            addr,
            "GET",
            "/_bifrost/api/im-gateway/manager/followups/recommend?provider_id=feishu-main&session_key=feishu-main:ou_owner&limit=10&unused=&extra=1",
            None,
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(rec["providerId"], "feishu-main");
        assert_eq!(rec["taskCounts"]["needsInput"], 1);
        assert_eq!(rec["taskCounts"]["running"], 1);
        assert_eq!(rec["taskCounts"]["failed"], 1);
        assert_eq!(rec["taskCounts"]["completed"], 1);
        assert_eq!(rec["activeSchedules"].as_array().unwrap().len(), 1);
        let suggested = rec["suggestedFollowUps"].as_array().unwrap();
        assert_eq!(suggested.len(), 3);
        assert!(suggested[0].as_str().unwrap().contains("确认发布"));

        // 3. POST /followups stores normalized suggestions
        let (st, saved) = http_json_req(
            addr,
            "POST",
            "/_bifrost/api/im-gateway/manager/followups",
            Some(json!({
                "providerId": "feishu-main",
                "sessionKey": "feishu-main:ou_owner",
                "suggestions": ["  查看 PR 变更  ", "查看 PR 变更", "检查 CI 状态", "合并前自查", "第四条忽略"],
                "ttlSecs": 120
            })),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(saved["ok"], true);
        assert_eq!(saved["ttlSecs"], 120);
        assert_eq!(
            saved["suggestions"],
            json!(["查看 PR 变更", "检查 CI 状态", "合并前自查"])
        );

        // 4. Normal P2P reply consumes pending follow-ups once, then falls back to dynamic
        let client = service.provider_client(&provider);
        let mctx = EventLoopManagerContext {
            data_dir: temp.path().to_path_buf(),
            proxy_port: None,
            manager_store: Arc::clone(&service.manager_store),
            service: Some(Arc::clone(&service)),
        };
        let p2p_event = ImEvent {
            event_id: "evt_p2p".to_string(),
            provider_id: "feishu-main".to_string(),
            provider_type: ImProviderType::Feishu,
            event_type: "message.receive".to_string(),
            source: ImEventSource {
                chat_id: Some("oc_p2p".to_string()),
                chat_type: Some("p2p".to_string()),
                user_id: Some("ou_owner".to_string()),
                user_name: None,
                sender_type: Some("user".to_string()),
                message_id: Some("om_in_1".to_string()),
            },
            message: Some(ImEventMessage {
                text: "hi".to_string(),
                ..Default::default()
            }),
            received_at: now_ms(),
            raw_digest: None,
        };
        push_feishu_smart_follow_up_best_effort(
            &client,
            &provider,
            &p2p_event,
            Some("om_out_1"),
            Some(&mctx),
            Some("feishu-main:ou_owner"),
            FollowUpContext::NormalReply,
            true,
        )
        .await;
        // Second call without new set -> dynamic task-aware fallback!
        push_feishu_smart_follow_up_best_effort(
            &client,
            &provider,
            &p2p_event,
            Some("om_out_2"),
            Some(&mctx),
            Some("feishu-main:ou_owner"),
            FollowUpContext::NormalReply,
            true,
        )
        .await;
        // Group chat never calls push_follow_up
        let mut group_event = p2p_event.clone();
        group_event.source.chat_type = Some("group".to_string());
        push_feishu_smart_follow_up_best_effort(
            &client,
            &provider,
            &group_event,
            Some("om_group_1"),
            Some(&mctx),
            Some("im:feishu-main:group:oc_grp"),
            FollowUpContext::NormalReply,
            true,
        )
        .await;

        // 5. Manager callback P2P consumes pending if set, falls back to notice-aware dynamic, and skips group/thread
        let (st, _) = http_json_req(
            addr,
            "POST",
            "/_bifrost/api/im-gateway/manager/followups",
            Some(json!({
                "providerId": "feishu-main",
                "sessionKey": "feishu-main:ou_owner",
                "suggestions": ["回调推荐1", "回调推荐2", "回调推荐3"]
            })),
        )
        .await;
        assert_eq!(st, 200);
        let p2p_route = super::super::callbacks::CallbackRoute {
            im_receive_id_type: Some("open_id".to_string()),
            im_receive_id: Some("ou_owner".to_string()),
            im_reply_to_message_id: None,
            im_reply_in_thread: false,
            im_thread_id: None,
        };
        let cb_notice = WorkerCallbackNotice::from_task(&sample_task(
            "wt_run_1",
            "构建验证",
            ManagerTaskStatus::Completed,
            Some("feat/build"),
        ));
        // Direct fallback (consume_pending=false) MUST NOT eat Manager's pending suggestions
        super::super::callbacks::deliver_manager_callback_to_im(
            &service,
            &provider,
            &p2p_route,
            "feishu-main:ou_owner",
            std::slice::from_ref(&cb_notice),
            "Direct fallback notice",
            false,
        )
        .await;
        // Manager turn callback (consume_pending=true) consumes Manager's registered suggestions
        super::super::callbacks::deliver_manager_callback_to_im(
            &service,
            &provider,
            &p2p_route,
            "feishu-main:ou_owner",
            std::slice::from_ref(&cb_notice),
            "Manager callback summary",
            true,
        )
        .await;
        // Group callback MUST NOT push follow-ups
        let group_route = super::super::callbacks::CallbackRoute {
            im_receive_id_type: Some("chat_id".to_string()),
            im_receive_id: Some("oc_group_chat".to_string()),
            im_reply_to_message_id: None,
            im_reply_in_thread: false,
            im_thread_id: None,
        };
        super::super::callbacks::deliver_manager_callback_to_im(
            &service,
            &provider,
            &group_route,
            "im:feishu-main:group:oc_group_chat",
            &[cb_notice],
            "Group callback summary",
            true,
        )
        .await;

        // 6. im send with follow_ups: P2P attaches, group chat_id skips, reply_in_thread skips
        let send_p2p_req =
            serde_json::from_value::<crate::handlers::im_gateway::SendMessageRequest>(json!({
                "provider_id": "feishu-main",
                "destination": { "mode": "owner" },
                "parts": [{ "type": "post", "text": "独立气泡消息" }],
                "follow_ups": ["气泡后续1", "气泡后续2"]
            }))
            .unwrap();
        let resp =
            crate::handlers::im_gateway::handle_messages_send_body(&service, send_p2p_req).await;
        assert_eq!(resp.status(), StatusCode::OK);

        let send_group_req = serde_json::from_value::<crate::handlers::im_gateway::SendMessageRequest>(
            json!({
                "provider_id": "feishu-main",
                "destination": { "mode": "direct", "receive_id_type": "chat_id", "receive_id": "oc_group_chat" },
                "parts": [{ "type": "post", "text": "群消息" }],
                "follow_ups": ["群聊不应发送"]
            }),
        )
        .unwrap();
        let resp =
            crate::handlers::im_gateway::handle_messages_send_body(&service, send_group_req).await;
        assert_eq!(resp.status(), StatusCode::OK);

        // Legacy single-message P2P send attaches follow_ups; reply_in_thread skips
        let send_legacy_req =
            serde_json::from_value::<crate::handlers::im_gateway::SendMessageRequest>(json!({
                "provider_id": "feishu-main",
                "target_id": "__owner__",
                "msg_type": "text",
                "text": "Legacy P2P message",
                "follow_ups": ["Legacy后续1"]
            }))
            .unwrap();
        let resp =
            crate::handlers::im_gateway::handle_messages_send_body(&service, send_legacy_req).await;
        assert_eq!(resp.status(), StatusCode::OK);

        let send_thread_req =
            serde_json::from_value::<crate::handlers::im_gateway::SendMessageRequest>(json!({
                "provider_id": "feishu-main",
                "destination": { "mode": "owner" },
                "parts": [{ "type": "post", "text": "话题回复" }],
                "reply_to_message_id": "om_parent",
                "reply_in_thread": true,
                "follow_ups": ["话题不应发送"]
            }))
            .unwrap();
        let resp =
            crate::handlers::im_gateway::handle_messages_send_body(&service, send_thread_req).await;
        assert_eq!(resp.status(), StatusCode::OK);

        let follow_up_calls: Vec<(String, Value)> = captured
            .lock()
            .iter()
            .filter(|(path, _)| path.ends_with("/push_follow_up"))
            .cloned()
            .collect();
        // Expect 6 push_follow_up calls:
        // 1) om_out_1 -> Manager custom 3 items
        // 2) om_out_2 -> Dynamic task-aware 3 items
        // 3) callback fallback (consume_pending=false) -> Dynamic notice-aware 3 items
        // 4) callback manager turn (consume_pending=true) -> Manager callback custom 3 items
        // 5) im send P2P owner bundle -> ["气泡后续1", "气泡后续2"]
        // 6) im send P2P owner legacy -> ["Legacy后续1"]
        assert_eq!(follow_up_calls.len(), 6, "calls: {follow_up_calls:?}");
        assert!(follow_up_calls[0].0.contains("om_out_1"));
        assert_eq!(
            follow_up_calls[0].1["follow_ups"],
            json!([
                {"content": "查看 PR 变更"},
                {"content": "检查 CI 状态"},
                {"content": "合并前自查"}
            ])
        );
        assert!(follow_up_calls[1].0.contains("om_out_2"));
        assert!(follow_up_calls[1].1["follow_ups"][0]["content"]
            .as_str()
            .unwrap()
            .contains("确认发布"));
        assert!(follow_up_calls[2].1["follow_ups"][0]["content"]
            .as_str()
            .unwrap()
            .contains("查看「构建验证」的改动摘要"));
        assert_eq!(
            follow_up_calls[3].1["follow_ups"],
            json!([
                {"content": "回调推荐1"},
                {"content": "回调推荐2"},
                {"content": "回调推荐3"}
            ])
        );
        assert_eq!(
            follow_up_calls[4].1["follow_ups"],
            json!([
                {"content": "气泡后续1"},
                {"content": "气泡后续2"}
            ])
        );

        admin_handle.abort();
        feishu_handle.abort();
        match prev_allow {
            Some(v) => std::env::set_var("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", v),
            None => std::env::remove_var("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL"),
        }
    }
}
