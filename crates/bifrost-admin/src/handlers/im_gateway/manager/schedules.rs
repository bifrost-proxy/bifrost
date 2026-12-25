use hyper::{body::Incoming, Method, Request, Response, StatusCode};
use serde::{Deserialize, Serialize};

use crate::handlers::{error_response, json_response, method_not_allowed, BoxBody};
use crate::im_gateway::external_cli::{
    effective_config_for_provider_and_runner, validate_supported_adapter,
};
use crate::im_gateway::manager_schedule_types::{
    schedule_max_per_provider, ManagerScheduleDeliveryMode, ManagerScheduleSessionMode,
    ScheduleManagerTask, ScheduleMisfirePolicy, SchedulePreflightCheck,
};
use crate::im_gateway::scheduler::ImScheduler;
use crate::im_gateway::types::{
    ConcurrencyPolicy, ImMessageChannelBinding, ImProviderConfig, ImSchedule, MessageTargetMode,
    RetryPolicy, ScheduleTaskType, ScheduleTrigger,
};

use super::super::schedules::{
    execute_manual_schedule, schedule_create_equivalent, validate_schedule_destination,
};
use super::super::*;

const CALLER_SESSION_HEADER: &str = "x-bifrost-session-key";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManagerScheduleCreateRequest {
    #[serde(default)]
    id: Option<String>,
    name: String,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default, alias = "idempotency_key")]
    idempotency_key: Option<String>,
    #[serde(default, alias = "provider_id")]
    provider_id: Option<String>,
    #[serde(default, alias = "target_id")]
    target_id: Option<String>,
    #[serde(default, alias = "target_mode")]
    target_mode: Option<MessageTargetMode>,
    #[serde(default, alias = "message_channel")]
    message_channel: Option<ImMessageChannelBinding>,
    trigger: ScheduleTrigger,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default, alias = "parent_session_key")]
    parent_session_key: Option<String>,
    #[serde(default, alias = "caller_session_key")]
    caller_session_key: Option<String>,
    #[serde(default, alias = "session_mode")]
    session_mode: Option<ManagerScheduleSessionMode>,
    #[serde(default, alias = "reset_session_each_run")]
    reset_session_each_run: Option<bool>,
    #[serde(default, alias = "delivery_mode")]
    delivery_mode: Option<ManagerScheduleDeliveryMode>,
    #[serde(default, alias = "runner_id")]
    runner_id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default, alias = "reasoning_effort", alias = "effort")]
    reasoning_effort: Option<String>,
    #[serde(default, alias = "work_dir", alias = "cwd")]
    work_dir: Option<String>,
    #[serde(default)]
    manager: Option<ScheduleManagerTask>,
    #[serde(default)]
    preflight: Option<SchedulePreflightCheck>,
    #[serde(default, alias = "check_cmd")]
    check_cmd: Option<String>,
    #[serde(default, alias = "check_script_file")]
    check_script_file: Option<String>,
    #[serde(default, alias = "check_cwd")]
    check_cwd: Option<String>,
    #[serde(default, alias = "check_timeout_secs")]
    check_timeout_secs: Option<u64>,
    #[serde(default, alias = "check_timeout_ms")]
    check_timeout_ms: Option<u64>,
    #[serde(default, alias = "check_max_output_bytes")]
    check_max_output_bytes: Option<u64>,
    #[serde(default, alias = "timeout_ms")]
    timeout_ms: Option<u64>,
    #[serde(default, alias = "max_output_bytes")]
    max_output_bytes: Option<u64>,
    #[serde(default, alias = "concurrency_policy")]
    concurrency_policy: Option<ConcurrencyPolicy>,
    #[serde(default, alias = "misfire_policy")]
    misfire_policy: Option<ScheduleMisfirePolicy>,
    #[serde(default, alias = "misfire_grace_ms")]
    misfire_grace_ms: Option<u64>,
    #[serde(default, alias = "max_runs")]
    max_runs: Option<u32>,
    #[serde(default, alias = "expires_at")]
    expires_at: Option<u64>,
    #[serde(default, alias = "max_consecutive_failures")]
    max_consecutive_failures: Option<u32>,
    #[serde(default)]
    retry: Option<RetryPolicy>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ManagerSchedulesSummary {
    total: usize,
    active: usize,
    paused: usize,
    auto_paused: usize,
    max_per_provider: usize,
}

pub(super) async fn handle_manager_schedules(
    req: Request<Incoming>,
    service: &SharedImGatewayService,
    rest: &str,
) -> Response<BoxBody> {
    let rest = rest.trim_end_matches('/');

    if rest == "/preview" {
        if req.method() != Method::POST {
            return method_not_allowed();
        }
        return handle_preview_manager_schedule(req, service).await;
    }

    if rest.is_empty() {
        return match *req.method() {
            Method::GET => handle_list_manager_schedules(&req, service),
            Method::POST => handle_create_manager_schedule(req, service).await,
            _ => method_not_allowed(),
        };
    }

    if let Some(id_and_rest) = rest.strip_prefix('/') {
        if let Some(id) = extract_segment_before(id_and_rest, "/pause") {
            return handle_pause_manager_schedule(&req, service, id);
        }
        if let Some(id) = extract_segment_before(id_and_rest, "/resume") {
            return handle_resume_manager_schedule(&req, service, id);
        }
        if let Some(id) = extract_segment_before(id_and_rest, "/run") {
            return handle_run_manager_schedule(&req, service, id).await;
        }
        if let Some(id) = extract_segment_before(id_and_rest, "/runs") {
            if req.method() != Method::GET {
                return method_not_allowed();
            }
            let Some(schedule) = service.schedule_store.get(id) else {
                return error_response(StatusCode::NOT_FOUND, "Schedule not found");
            };
            let runs = service.run_store.list_by_schedule(&schedule.id);
            return json_response(&serde_json::json!({
                "scheduleId": schedule.id,
                "runs": runs,
            }));
        }
        if !id_and_rest.contains('/') && !id_and_rest.is_empty() {
            return match *req.method() {
                Method::GET => handle_get_manager_schedule(service, id_and_rest),
                Method::PATCH => handle_update_manager_schedule(req, service, id_and_rest).await,
                Method::DELETE => handle_delete_manager_schedule(&req, service, id_and_rest),
                _ => method_not_allowed(),
            };
        }
    }

    error_response(
        StatusCode::NOT_FOUND,
        "Agent Manager schedule endpoint not found",
    )
}

fn header_caller_session(req: &Request<Incoming>) -> Option<String> {
    req.headers()
        .get(CALLER_SESSION_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
}

fn reject_if_worker_caller(
    service: &ImGatewayService,
    header_session: Option<&str>,
    body_session: Option<&str>,
) -> Option<Response<BoxBody>> {
    for candidate in [header_session, body_session].into_iter().flatten() {
        let trimmed = candidate.trim();
        if !trimmed.is_empty() && service.manager_store.is_worker_session(trimmed) {
            return Some(error_response(
                StatusCode::FORBIDDEN,
                "Background worker sessions are not permitted to create or modify Manager schedules",
            ));
        }
    }
    None
}

pub(crate) fn enforce_provider_schedule_quota(
    service: &ImGatewayService,
    provider_id: &str,
    exclude_schedule_id: Option<&str>,
) -> Result<(), String> {
    let limit = schedule_max_per_provider();
    let active_count = service
        .schedule_store
        .list()
        .into_iter()
        .filter(|schedule| {
            schedule.enabled
                && exclude_schedule_id != Some(schedule.id.as_str())
                && schedule
                    .message_channel
                    .as_ref()
                    .is_some_and(|channel| channel.provider_id == provider_id)
        })
        .count();
    if active_count >= limit {
        return Err(format!(
            "Provider '{provider_id}' reached the maximum active schedule quota ({limit})"
        ));
    }
    Ok(())
}

fn build_manager_schedule_from_request(
    service: &ImGatewayService,
    req: ManagerScheduleCreateRequest,
) -> Result<ImSchedule, String> {
    let mut manager = req.manager.unwrap_or_default();
    if let Some(prompt) = req.prompt {
        manager.prompt = prompt;
    }
    if let Some(parent_session_key) = req.parent_session_key {
        manager.parent_session_key = Some(parent_session_key);
    }
    if let Some(session_mode) = req.session_mode {
        manager.session_mode = session_mode;
    }
    if let Some(reset) = req.reset_session_each_run {
        manager.reset_session_each_run = reset;
    }
    if let Some(delivery_mode) = req.delivery_mode {
        manager.delivery_mode = delivery_mode;
    }
    if let Some(runner_id) = req.runner_id {
        manager.runner_id = Some(runner_id);
    }
    if let Some(model) = req.model {
        manager.model = Some(model);
    }
    if let Some(effort) = req.reasoning_effort {
        manager.reasoning_effort = Some(effort);
    }
    if let Some(work_dir) = req.work_dir {
        manager.work_dir = Some(work_dir);
    }
    if let Some(preflight) = req.preflight {
        manager.preflight = Some(preflight);
    }
    let has_check_cmd = req
        .check_cmd
        .as_deref()
        .is_some_and(|v| !v.trim().is_empty());
    let has_check_file = req
        .check_script_file
        .as_deref()
        .is_some_and(|v| !v.trim().is_empty());
    if has_check_cmd && has_check_file {
        return Err("cannot specify both checkCmd and checkScriptFile".to_string());
    }
    if req.check_cmd.is_some()
        || req.check_script_file.is_some()
        || req.check_cwd.is_some()
        || req.check_timeout_secs.is_some()
        || req.check_timeout_ms.is_some()
        || req.check_max_output_bytes.is_some()
    {
        let pf = manager
            .preflight
            .get_or_insert_with(SchedulePreflightCheck::default);
        if let Some(cmd) = req.check_cmd {
            pf.script_text = Some(cmd);
            if has_check_cmd {
                pf.script_file = None;
            }
        }
        if let Some(file) = req.check_script_file {
            pf.script_file = Some(file);
            if has_check_file {
                pf.script_text = None;
            }
        }
        if let Some(cwd) = req.check_cwd {
            pf.cwd = Some(cwd);
        }
        if let Some(timeout_ms) = req.check_timeout_ms {
            pf.timeout_ms = Some(timeout_ms);
        } else if let Some(timeout_secs) = req.check_timeout_secs {
            pf.timeout_ms = Some(timeout_secs.saturating_mul(1_000));
        }
        if let Some(max_output_bytes) = req.check_max_output_bytes {
            pf.max_output_bytes = Some(max_output_bytes);
        }
    }

    let message_channel = if let Some(channel) = req.message_channel {
        Some(channel)
    } else {
        let provider_id = req
            .provider_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                let providers = service.provider_store.list();
                providers
                    .iter()
                    .find(|provider| provider.enabled && provider.is_manager_mode())
                    .or_else(|| providers.first())
                    .map(|provider| provider.id.clone())
            })
            .ok_or_else(|| {
                "provider_id is required when no IM provider is configured".to_string()
            })?;
        let target_mode = req.target_mode.unwrap_or(if req.target_id.is_some() {
            MessageTargetMode::SourceThread
        } else {
            MessageTargetMode::Owner
        });
        let target_id = req
            .target_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| "owner".to_string());
        Some(ImMessageChannelBinding {
            provider_id,
            target_id,
            target_mode,
        })
    };

    let now = now_ms();
    let mut schedule = ImSchedule {
        id: req.id.unwrap_or_default(),
        name: req.name,
        enabled: req.enabled,
        idempotency_key: req.idempotency_key,
        message_channel,
        trigger: req.trigger,
        task_type: ScheduleTaskType::Manager,
        script: Default::default(),
        agent: None,
        manager: Some(manager),
        timeout_ms: req.timeout_ms.unwrap_or(300_000),
        max_output_bytes: req.max_output_bytes.unwrap_or(65_536),
        concurrency_policy: req.concurrency_policy.unwrap_or_default(),
        misfire_policy: req.misfire_policy,
        misfire_grace_ms: req.misfire_grace_ms,
        max_runs: req.max_runs,
        expires_at: req.expires_at,
        max_consecutive_failures: req.max_consecutive_failures,
        retry: req.retry.unwrap_or_default(),
        next_run_at: None,
        last_run_at: None,
        last_run_id: None,
        last_run_status: None,
        run_count: 0,
        consecutive_failures: 0,
        auto_paused_reason: None,
        created_at: now,
        updated_at: now,
    };
    crate::im_gateway::schedule_tools::normalize_schedule(&mut schedule)?;
    Ok(schedule)
}

pub(crate) fn validate_manager_schedule_runner_and_destination(
    service: &ImGatewayService,
    schedule: &ImSchedule,
) -> Result<(), String> {
    if let Some(manager) = schedule.manager.as_ref() {
        if let Some(parent_session_key) = manager.parent_session_key.as_deref() {
            if service.manager_store.is_worker_session(parent_session_key) {
                return Err(
                    "parent_session_key cannot reference a background worker session".to_string(),
                );
            }
        }
        let config = service.external_cli_config_store.load();
        let provider_id = schedule
            .message_channel
            .as_ref()
            .map(|channel| channel.provider_id.as_str());
        if let Some(runner_id) = manager.runner_id.as_deref() {
            if !config.runners.contains_key(runner_id) {
                return Err(format!("runner '{runner_id}' not found"));
            }
        }
        let effective = effective_config_for_provider_and_runner(
            &config,
            provider_id,
            manager.runner_id.as_deref(),
        );
        validate_supported_adapter(&effective.settings.adapter)?;
    }
    validate_schedule_destination(service, schedule)
}

fn handle_list_manager_schedules(
    req: &Request<Incoming>,
    service: &ImGatewayService,
) -> Response<BoxBody> {
    let query = req.uri().query().unwrap_or("");
    let mut provider_filter: Option<String> = None;
    let mut enabled_filter: Option<bool> = None;
    let mut task_type_filter: Option<String> = None;
    for pair in query.split('&').filter(|part| !part.is_empty()) {
        if let Some((key, value)) = pair.split_once('=') {
            let decoded = urlencoding::decode(value)
                .map(|cow| cow.into_owned())
                .unwrap_or_else(|_| value.to_string());
            match key {
                "provider_id" | "providerId" if !decoded.trim().is_empty() => {
                    provider_filter = Some(decoded.trim().to_string());
                }
                "enabled" => {
                    enabled_filter = match decoded.trim().to_ascii_lowercase().as_str() {
                        "true" | "1" => Some(true),
                        "false" | "0" => Some(false),
                        _ => None,
                    };
                }
                "task_type" | "taskType" if !decoded.trim().is_empty() => {
                    task_type_filter = Some(decoded.trim().to_ascii_lowercase());
                }
                _ => {}
            }
        }
    }

    let mut schedules: Vec<ImSchedule> = service
        .schedule_store
        .list()
        .into_iter()
        .filter(|schedule| {
            if let Some(pid) = provider_filter.as_deref() {
                if schedule
                    .message_channel
                    .as_ref()
                    .map(|c| c.provider_id.as_str())
                    != Some(pid)
                {
                    return false;
                }
            }
            if let Some(enabled) = enabled_filter {
                if schedule.enabled != enabled {
                    return false;
                }
            }
            match task_type_filter.as_deref() {
                Some("all") => true,
                Some("script") => schedule.task_type == ScheduleTaskType::Script,
                Some("agent") => schedule.task_type == ScheduleTaskType::Agent,
                Some("manager") | None => schedule.task_type == ScheduleTaskType::Manager,
                Some(_) => false,
            }
        })
        .collect();
    schedules.sort_by_key(|right| std::cmp::Reverse(right.updated_at));

    let active = schedules.iter().filter(|s| s.enabled).count();
    let auto_paused = schedules
        .iter()
        .filter(|s| !s.enabled && s.auto_paused_reason.is_some())
        .count();
    let summary = ManagerSchedulesSummary {
        total: schedules.len(),
        active,
        paused: schedules.len().saturating_sub(active),
        auto_paused,
        max_per_provider: schedule_max_per_provider(),
    };
    json_response(&serde_json::json!({
        "schedules": schedules,
        "summary": summary,
    }))
}

async fn handle_preview_manager_schedule(
    req: Request<Incoming>,
    service: &ImGatewayService,
) -> Response<BoxBody> {
    let header_session = header_caller_session(&req);
    let payload: ManagerScheduleCreateRequest = match read_body_json(req).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    if let Some(resp) = reject_if_worker_caller(
        service,
        header_session.as_deref(),
        payload
            .caller_session_key
            .as_deref()
            .or(payload.parent_session_key.as_deref()),
    ) {
        return resp;
    }
    let schedule = match build_manager_schedule_from_request(service, payload) {
        Ok(schedule) => schedule,
        Err(error) => return error_response(StatusCode::BAD_REQUEST, &error),
    };
    if let Err(error) = validate_manager_schedule_runner_and_destination(service, &schedule) {
        return error_response(StatusCode::BAD_REQUEST, &error);
    }
    if schedule.enabled {
        if let Some(provider_id) = schedule
            .message_channel
            .as_ref()
            .map(|c| c.provider_id.as_str())
        {
            if let Err(error) = enforce_provider_schedule_quota(service, provider_id, None) {
                return error_response(StatusCode::TOO_MANY_REQUESTS, &error);
            }
        }
    }
    let upcoming_run_times = match ImScheduler::preview_next_runs(&schedule.trigger, now_ms(), 3) {
        Ok(times) => times,
        Err(error) => return error_response(StatusCode::BAD_REQUEST, &error),
    };
    let mut warnings = Vec::new();
    if let Some(provider_id) = schedule
        .message_channel
        .as_ref()
        .map(|c| c.provider_id.as_str())
    {
        if let Some(provider) = service.provider_store.get(provider_id) {
            if !provider.is_manager_mode() {
                warnings.push(format!(
                    "Provider '{provider_id}' is currently in Direct mode; schedule will still execute inside its isolated Manager workspace."
                ));
            }
        }
    }
    json_response(&serde_json::json!({
        "schedule": schedule,
        "upcoming_run_times": upcoming_run_times,
        "warnings": warnings,
    }))
}

async fn handle_create_manager_schedule(
    req: Request<Incoming>,
    service: &ImGatewayService,
) -> Response<BoxBody> {
    let header_session = header_caller_session(&req);
    let payload: ManagerScheduleCreateRequest = match read_body_json(req).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    if let Some(resp) = reject_if_worker_caller(
        service,
        header_session.as_deref(),
        payload
            .caller_session_key
            .as_deref()
            .or(payload.parent_session_key.as_deref()),
    ) {
        return resp;
    }
    let schedule = match build_manager_schedule_from_request(service, payload) {
        Ok(schedule) => schedule,
        Err(error) => return error_response(StatusCode::BAD_REQUEST, &error),
    };
    if let Err(error) = validate_manager_schedule_runner_and_destination(service, &schedule) {
        return error_response(StatusCode::BAD_REQUEST, &error);
    }
    if let Some(key) = schedule.idempotency_key.as_deref() {
        if let Some(existing) = service.schedule_store.get_by_idempotency_key(key) {
            if schedule_create_equivalent(&existing, &schedule) {
                return json_response(&serde_json::json!({
                    "success": true,
                    "idempotentReplay": true,
                    "schedule": existing,
                }));
            }
            return error_response(
                StatusCode::CONFLICT,
                &format!(
                    "schedule idempotency key '{key}' was already used for a different request"
                ),
            );
        }
    }
    if schedule.enabled {
        if let Some(provider_id) = schedule
            .message_channel
            .as_ref()
            .map(|c| c.provider_id.as_str())
        {
            if let Err(error) = enforce_provider_schedule_quota(service, provider_id, None) {
                return error_response(StatusCode::TOO_MANY_REQUESTS, &error);
            }
        }
    }
    match service.schedule_store.add(schedule.clone()) {
        Ok(()) => {
            service.scheduler.notify_reschedule();
            json_response(&serde_json::json!({
                "success": true,
                "schedule": schedule,
            }))
        }
        Err(error) => error_response(StatusCode::BAD_REQUEST, &error.to_string()),
    }
}

fn handle_get_manager_schedule(service: &ImGatewayService, id: &str) -> Response<BoxBody> {
    let Some(schedule) = service.schedule_store.get(id) else {
        return error_response(StatusCode::NOT_FOUND, "Schedule not found");
    };
    let runs = service.run_store.list_by_schedule(&schedule.id);
    json_response(&serde_json::json!({
        "schedule": schedule,
        "runs": runs,
    }))
}

async fn handle_update_manager_schedule(
    req: Request<Incoming>,
    service: &ImGatewayService,
    id: &str,
) -> Response<BoxBody> {
    let header_session = header_caller_session(&req);
    let patch: serde_json::Value = match read_body_json(req).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let body_caller = patch
        .get("callerSessionKey")
        .or_else(|| patch.get("caller_session_key"))
        .and_then(serde_json::Value::as_str);
    if let Some(resp) = reject_if_worker_caller(service, header_session.as_deref(), body_caller) {
        return resp;
    }
    if patch.get("idempotency_key").is_some() || patch.get("idempotencyKey").is_some() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "schedule idempotency_key is immutable",
        );
    }
    let Some(mut existing) = service.schedule_store.get(id) else {
        return error_response(StatusCode::NOT_FOUND, "Schedule not found");
    };
    apply_schedule_patch(&mut existing, &patch);
    if let Err(error) = crate::im_gateway::schedule_tools::normalize_schedule(&mut existing) {
        return error_response(StatusCode::BAD_REQUEST, &error);
    }
    if let Err(error) = validate_manager_schedule_runner_and_destination(service, &existing) {
        return error_response(StatusCode::BAD_REQUEST, &error);
    }
    if existing.enabled {
        if let Some(provider_id) = existing
            .message_channel
            .as_ref()
            .map(|c| c.provider_id.as_str())
        {
            if let Err(error) =
                enforce_provider_schedule_quota(service, provider_id, Some(&existing.id))
            {
                return error_response(StatusCode::TOO_MANY_REQUESTS, &error);
            }
        }
    }
    match service.schedule_store.update(existing.clone()) {
        Ok(()) => {
            service.scheduler.notify_reschedule();
            json_response(&serde_json::json!({
                "success": true,
                "schedule": existing,
            }))
        }
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

fn handle_pause_manager_schedule(
    req: &Request<Incoming>,
    service: &ImGatewayService,
    id: &str,
) -> Response<BoxBody> {
    if req.method() != Method::POST {
        return method_not_allowed();
    }
    let header_session = header_caller_session(req);
    if let Some(resp) = reject_if_worker_caller(service, header_session.as_deref(), None) {
        return resp;
    }
    let Some(mut schedule) = service.schedule_store.get(id) else {
        return error_response(StatusCode::NOT_FOUND, "Schedule not found");
    };
    schedule.enabled = false;
    schedule.next_run_at = None;
    schedule.updated_at = now_ms();
    match service.schedule_store.update(schedule.clone()) {
        Ok(()) => {
            service.scheduler.notify_reschedule();
            json_response(&serde_json::json!({
                "success": true,
                "schedule": schedule,
            }))
        }
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

fn handle_resume_manager_schedule(
    req: &Request<Incoming>,
    service: &ImGatewayService,
    id: &str,
) -> Response<BoxBody> {
    if req.method() != Method::POST {
        return method_not_allowed();
    }
    let header_session = header_caller_session(req);
    if let Some(resp) = reject_if_worker_caller(service, header_session.as_deref(), None) {
        return resp;
    }
    let Some(mut schedule) = service.schedule_store.get(id) else {
        return error_response(StatusCode::NOT_FOUND, "Schedule not found");
    };
    if let Some(provider_id) = schedule
        .message_channel
        .as_ref()
        .map(|c| c.provider_id.as_str())
    {
        if let Err(error) =
            enforce_provider_schedule_quota(service, provider_id, Some(&schedule.id))
        {
            return error_response(StatusCode::TOO_MANY_REQUESTS, &error);
        }
    }
    let now = now_ms();
    if let ScheduleTrigger::Once { run_at } = &schedule.trigger {
        if *run_at <= now {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Cannot resume an expired one-shot schedule; update its trigger run_at to a future timestamp first",
            );
        }
    }
    schedule.enabled = true;
    schedule.consecutive_failures = 0;
    schedule.auto_paused_reason = None;
    schedule.updated_at = now;
    schedule.next_run_at = ImScheduler::compute_next_run_for_schedule(&schedule, now);
    match service.schedule_store.update(schedule.clone()) {
        Ok(()) => {
            service.scheduler.notify_reschedule();
            json_response(&serde_json::json!({
                "success": true,
                "schedule": schedule,
            }))
        }
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

async fn handle_run_manager_schedule(
    req: &Request<Incoming>,
    service: &ImGatewayService,
    id: &str,
) -> Response<BoxBody> {
    if req.method() != Method::POST {
        return method_not_allowed();
    }
    let header_session = header_caller_session(req);
    if let Some(resp) = reject_if_worker_caller(service, header_session.as_deref(), None) {
        return resp;
    }
    if !crate::worker_runtime::worker_execution_enabled(
        crate::worker_runtime::WorkerKind::ImGateway,
    ) {
        return match execute_manual_schedule(service, id).await {
            Ok(run) => json_response(&serde_json::json!({ "success": true, "run": run })),
            Err(error) if error.contains("not found") => {
                error_response(StatusCode::NOT_FOUND, &error)
            }
            Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &error),
        };
    }
    match crate::worker_runtime::im_gateway::run_schedule(id).await {
        Ok(run) => json_response(&serde_json::json!({ "success": true, "run": run })),
        Err(error) if error.contains("not found") => error_response(StatusCode::NOT_FOUND, &error),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &error),
    }
}

fn handle_delete_manager_schedule(
    req: &Request<Incoming>,
    service: &ImGatewayService,
    id: &str,
) -> Response<BoxBody> {
    let header_session = header_caller_session(req);
    if let Some(resp) = reject_if_worker_caller(service, header_session.as_deref(), None) {
        return resp;
    }
    match service.schedule_store.delete(id) {
        Ok(()) => {
            service.scheduler.notify_reschedule();
            json_response(&serde_json::json!({ "success": true }))
        }
        Err(error) => error_response(StatusCode::NOT_FOUND, &error.to_string()),
    }
}

/// Render active and auto-paused Manager schedules summary + CLI templates for Manager runtime context.
pub(super) fn render_manager_schedules_context(
    cli_prefix: &str,
    schedule_store: &crate::im_gateway::ImScheduleStore,
    provider: &ImProviderConfig,
    session_key: &str,
    im_route: Option<(&str, &str)>,
) -> Vec<String> {
    let mut lines = Vec::new();
    let provider_schedules: Vec<ImSchedule> = schedule_store
        .list()
        .into_iter()
        .filter(|schedule| {
            schedule.task_type == ScheduleTaskType::Manager
                && schedule
                    .message_channel
                    .as_ref()
                    .is_some_and(|channel| channel.provider_id == provider.id)
        })
        .collect();

    if provider_schedules.is_empty() {
        lines.push("Managed Schedules: none yet".to_string());
    } else {
        let active_count = provider_schedules.iter().filter(|s| s.enabled).count();
        lines.push(format!(
            "Managed Schedules ({} active / {} total):",
            active_count,
            provider_schedules.len()
        ));
        for schedule in provider_schedules.iter().take(8) {
            let trigger_desc = match &schedule.trigger {
                ScheduleTrigger::Cron { expr, timezone } => format!("cron `{expr}` ({timezone})"),
                ScheduleTrigger::Interval { every_ms } => format!("every {every_ms}ms"),
                ScheduleTrigger::Once { run_at } => format!("once @{run_at}"),
            };
            let state = if schedule.enabled {
                "enabled"
            } else if schedule.auto_paused_reason.is_some() {
                "auto_paused"
            } else {
                "paused"
            };
            let mode = schedule
                .manager
                .as_ref()
                .map(|m| {
                    let preflight_tag = if m.preflight.is_some() {
                        ", preflight"
                    } else {
                        ""
                    };
                    format!(
                        "{}/{}{preflight_tag}",
                        m.session_mode.as_str(),
                        m.delivery_mode.as_str()
                    )
                })
                .unwrap_or_else(|| "manager_session/auto".to_string());
            lines.push(format!(
                "- {} [{}] \"{}\" ({}, {}, runs={})",
                schedule.id, state, schedule.name, trigger_desc, mode, schedule.run_count
            ));
        }
    }

    let route_args = match im_route {
        Some((kind, id)) if !kind.trim().is_empty() && !id.trim().is_empty() => {
            let target_mode = if kind.trim() == "open_id" {
                "source_user"
            } else {
                "source_thread"
            };
            format!(" --target '{}' --target-mode '{}'", id.trim(), target_mode)
        }
        _ => " --target 'owner' --target-mode 'owner'".to_string(),
    };

    lines.extend([
        "Agent Manager Scheduled Wakeup CLI (schedule future or recurring Manager wakeups — never use external OS cron):".to_string(),
        format!(
            "- Preview / Create schedule: {cli_prefix} agent schedule <preview|add> \"<NAME>\" --provider '{}'{} --parent-session '{}' (--cron \"<EXPR>\" --timezone \"<IANA_TZ>\" | --every <DURATION_OR_MS> | --at <RFC3339_OR_MS> | --in <DURATION>) --prompt \"<INSTRUCTIONS>\" [--check-cmd \"<CMD>\" | --check-script-file <PATH>] [--check-timeout-secs <N>] [--session-mode manager_session|isolated_manager] [--delivery auto|always|on_failure_only|silent] [--misfire skip|coalesce_one] [--runner <RUNNER>] [--model <MODEL>] [--effort <LEVEL>] [--max-runs <N>] [--max-failures <N>] [--idempotency-key \"<KEY>\"] --json",
            provider.id, route_args, session_key
        ),
        format!(
            "- Manage schedules: {cli_prefix} agent schedule list --provider '{}' --json | get <ID> --json | update <ID> ... --json | pause <ID> | resume <ID> | run <ID> | logs <ID> --json | delete <ID>",
            provider.id
        ),
        "- Cost & noise hygiene: for polling/change-detection tasks, attach `--check-cmd \"<CMD>\"` (exit 0 with empty/`NO_ACTION` skips the LLM completely with 0 tokens; non-empty stdout is injected under `[Preflight Check Output]`). Otherwise prefer `--session-mode isolated_manager --delivery auto` with lightweight `--effort low` (reply `NO_ACTION` when healthy); use `--session-mode manager_session` for reminders or workflows that depend on the main conversation.".to_string(),
    ]);
    lines
}
