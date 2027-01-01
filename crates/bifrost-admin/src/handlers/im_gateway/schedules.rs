use super::*;

// ---------------------------------------------------------------------------

pub(super) async fn handle_schedules(
    req: Request<Incoming>,
    service: &ImGatewayService,
    rest: &str,
) -> Response<BoxBody> {
    let rest = rest.trim_end_matches('/');

    if rest == "/preview" {
        if req.method() != Method::POST {
            return method_not_allowed();
        }
        let mut schedule: ImSchedule = match read_body_json(req).await {
            Ok(value) => value,
            Err(response) => return response,
        };
        if let Err(error) = crate::im_gateway::schedule_tools::normalize_schedule(&mut schedule) {
            return error_response(StatusCode::BAD_REQUEST, &error);
        }
        if let Err(error) = validate_schedule_destination(service, &schedule) {
            return error_response(StatusCode::BAD_REQUEST, &error);
        }
        let upcoming_run_times = match crate::im_gateway::scheduler::ImScheduler::preview_next_runs(
            &schedule.trigger,
            now_ms(),
            3,
        ) {
            Ok(times) => times,
            Err(error) => return error_response(StatusCode::BAD_REQUEST, &error),
        };
        return json_response(&serde_json::json!({
            "schedule": schedule,
            "upcoming_run_times": upcoming_run_times,
        }));
    }

    // GET /schedules  |  POST /schedules
    if rest.is_empty() {
        return match *req.method() {
            Method::GET => {
                let schedules = service.schedule_store.list();
                json_response(&schedules)
            }
            Method::POST => {
                let mut schedule: ImSchedule = match read_body_json(req).await {
                    Ok(v) => v,
                    Err(resp) => return resp,
                };
                let now = now_ms();
                if schedule.created_at == 0 {
                    schedule.created_at = now;
                }
                schedule.updated_at = now;
                if let Err(e) = crate::im_gateway::schedule_tools::normalize_schedule(&mut schedule)
                {
                    return error_response(StatusCode::BAD_REQUEST, &e);
                }
                if let Err(error) = validate_schedule_destination(service, &schedule) {
                    return error_response(StatusCode::BAD_REQUEST, &error);
                }
                if let Some(key) = schedule.idempotency_key.as_deref() {
                    if let Some(existing) = service.schedule_store.get_by_idempotency_key(key) {
                        if schedule_create_equivalent(&existing, &schedule) {
                            return json_response(&existing);
                        }
                        return error_response(
                            StatusCode::CONFLICT,
                            &format!("schedule idempotency key '{key}' was already used for a different request"),
                        );
                    }
                }
                match service.schedule_store.add(schedule.clone()) {
                    Ok(()) => {
                        service.scheduler.notify_reschedule();
                        json_response(&schedule)
                    }
                    Err(e) => {
                        if let Some(key) = schedule.idempotency_key.as_deref() {
                            if let Some(existing) =
                                service.schedule_store.get_by_idempotency_key(key)
                            {
                                if schedule_create_equivalent(&existing, &schedule) {
                                    return json_response(&existing);
                                }
                                return error_response(
                                    StatusCode::CONFLICT,
                                    &format!("schedule idempotency key '{key}' was already used for a different request"),
                                );
                            }
                        }
                        error_response(StatusCode::BAD_REQUEST, &e.to_string())
                    }
                }
            }
            _ => method_not_allowed(),
        };
    }

    // Sub-paths: /:id, /:id/pause, /:id/resume, /:id/run, /:id/runs
    if let Some(id_and_rest) = rest.strip_prefix('/') {
        // /:id/pause
        if let Some(id) = extract_segment_before(id_and_rest, "/pause") {
            return handle_schedule_pause(req, service, id).await;
        }
        // /:id/resume
        if let Some(id) = extract_segment_before(id_and_rest, "/resume") {
            return handle_schedule_resume(req, service, id).await;
        }
        // /:id/run
        if let Some(id) = extract_segment_before(id_and_rest, "/run") {
            return handle_schedule_run(req, service, id).await;
        }
        // /:id/runs
        if let Some(id) = extract_segment_before(id_and_rest, "/runs") {
            return handle_schedule_runs(&req, service, id);
        }
        // /:id
        let id = id_and_rest.split('/').next().unwrap_or(id_and_rest);
        if !id.is_empty() && !id.contains('/') {
            return handle_schedule_by_id(req, service, id).await;
        }
    }

    error_response(StatusCode::NOT_FOUND, "Schedule endpoint not found")
}

pub(super) async fn handle_schedule_by_id(
    req: Request<Incoming>,
    service: &ImGatewayService,
    id: &str,
) -> Response<BoxBody> {
    match *req.method() {
        Method::PATCH => {
            let patch: serde_json::Value = match read_body_json(req).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            if patch.get("idempotency_key").is_some() {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "schedule idempotency_key is immutable",
                );
            }
            let Some(mut existing) = service.schedule_store.get(id) else {
                return error_response(StatusCode::NOT_FOUND, "Schedule not found");
            };
            apply_schedule_patch(&mut existing, &patch);
            if let Err(e) = crate::im_gateway::schedule_tools::normalize_schedule(&mut existing) {
                return error_response(StatusCode::BAD_REQUEST, &e);
            }
            if let Err(error) = validate_schedule_destination(service, &existing) {
                return error_response(StatusCode::BAD_REQUEST, &error);
            }
            match service.schedule_store.update(existing.clone()) {
                Ok(()) => {
                    service.scheduler.notify_reschedule();
                    json_response(&existing)
                }
                Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
            }
        }
        Method::DELETE => match service.schedule_store.delete(id) {
            Ok(()) => {
                service.scheduler.notify_reschedule();
                json_response(&serde_json::json!({"success": true}))
            }
            Err(e) => error_response(StatusCode::NOT_FOUND, &e.to_string()),
        },
        _ => method_not_allowed(),
    }
}

pub(super) fn validate_schedule_destination(
    service: &ImGatewayService,
    schedule: &ImSchedule,
) -> Result<(), String> {
    if let Some(agent) = schedule.agent.as_ref() {
        let config = service.external_cli_config_store.load();
        let effective = crate::im_gateway::external_cli::effective_config_for_provider_and_runner(
            &config,
            None,
            agent.runner_id.as_deref(),
        );
        crate::im_gateway::external_cli::validate_supported_adapter(&effective.settings.adapter)?;
    }
    if let Some(manager) = schedule.manager.as_ref() {
        let config = service.external_cli_config_store.load();
        let provider_id = schedule
            .message_channel
            .as_ref()
            .map(|c| c.provider_id.as_str());
        let effective = crate::im_gateway::external_cli::effective_config_for_provider_and_runner(
            &config,
            provider_id,
            manager.runner_id.as_deref(),
        );
        crate::im_gateway::external_cli::validate_supported_adapter(&effective.settings.adapter)?;
    }
    crate::im_gateway::schedule_tools::validate_schedule_destination(
        schedule,
        |provider_id| {
            service.provider_store.get(provider_id).map(|provider| {
                provider
                    .owner_open_id
                    .as_deref()
                    .is_some_and(|owner| !owner.trim().is_empty())
            })
        },
        |target_id| {
            service
                .target_store
                .get(target_id)
                .map(|target| (target.provider_id, target.enabled))
        },
    )
}

pub(super) fn schedule_create_equivalent(existing: &ImSchedule, requested: &ImSchedule) -> bool {
    let mut existing = existing.clone();
    let mut requested = requested.clone();
    for schedule in [&mut existing, &mut requested] {
        schedule.id.clear();
        schedule.next_run_at = None;
        schedule.last_run_at = None;
        schedule.last_run_id = None;
        schedule.last_run_status = None;
        schedule.run_count = 0;
        schedule.consecutive_failures = 0;
        schedule.auto_paused_reason = None;
        schedule.created_at = 0;
        schedule.updated_at = 0;
        if let Some(agent) = schedule.agent.as_mut() {
            agent.conversation_ref = None;
        }
        if let Some(manager) = schedule.manager.as_mut() {
            manager.conversation_ref = None;
        }
    }
    serde_json::to_value(existing).ok() == serde_json::to_value(requested).ok()
}

pub(super) async fn handle_schedule_pause(
    req: Request<Incoming>,
    service: &ImGatewayService,
    id: &str,
) -> Response<BoxBody> {
    if req.method() != Method::POST {
        return method_not_allowed();
    }
    let Some(mut schedule) = service.schedule_store.get(id) else {
        return error_response(StatusCode::NOT_FOUND, "Schedule not found");
    };
    schedule.enabled = false;
    schedule.updated_at = now_ms();
    match service.schedule_store.update(schedule.clone()) {
        Ok(()) => {
            service.scheduler.notify_reschedule();
            json_response(&schedule)
        }
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

pub(super) async fn handle_schedule_resume(
    req: Request<Incoming>,
    service: &ImGatewayService,
    id: &str,
) -> Response<BoxBody> {
    if req.method() != Method::POST {
        return method_not_allowed();
    }
    let Some(mut schedule) = service.schedule_store.get(id) else {
        return error_response(StatusCode::NOT_FOUND, "Schedule not found");
    };
    schedule.enabled = true;
    schedule.consecutive_failures = 0;
    schedule.auto_paused_reason = None;
    schedule.updated_at = now_ms();
    schedule.next_run_at = crate::im_gateway::scheduler::ImScheduler::compute_next_run_for_schedule(
        &schedule,
        schedule.updated_at,
    );
    match service.schedule_store.update(schedule.clone()) {
        Ok(()) => {
            service.scheduler.notify_reschedule();
            json_response(&schedule)
        }
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

pub(super) async fn handle_schedule_run(
    req: Request<Incoming>,
    service: &ImGatewayService,
    id: &str,
) -> Response<BoxBody> {
    if req.method() != Method::POST {
        return method_not_allowed();
    }
    if !crate::worker_runtime::worker_execution_enabled(
        crate::worker_runtime::WorkerKind::ImGateway,
    ) {
        return match execute_manual_schedule(service, id).await {
            Ok(task_run) => json_response(&task_run),
            Err(error) if error.contains("not found") => {
                error_response(StatusCode::NOT_FOUND, &error)
            }
            Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &error),
        };
    }
    match crate::worker_runtime::im_gateway::run_schedule(id).await {
        Ok(task_run) => json_response(&task_run),
        Err(error) if error.contains("not found") => error_response(StatusCode::NOT_FOUND, &error),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &error),
    }
}

pub(crate) async fn execute_manual_schedule(
    service: &ImGatewayService,
    id: &str,
) -> Result<crate::im_gateway::types::ImTaskRun, String> {
    let schedule = service
        .schedule_store
        .get(id)
        .ok_or_else(|| format!("Schedule '{id}' not found"))?;
    let (mut task_run, auto_paused_reason) = execute_schedule_with_retry_ex(
        service,
        &schedule,
        crate::im_gateway::types::TriggerSource::ManualRun,
        false,
        None,
    )
    .await?;
    send_schedule_run_notification(service, &schedule, &mut task_run).await;
    if let Some(reason) = auto_paused_reason {
        super::manager::schedule_exec::send_schedule_auto_paused_alert(service, &schedule, &reason)
            .await;
    }
    Ok(task_run)
}

#[allow(dead_code)]
pub(super) async fn execute_schedule_with_retry(
    service: &ImGatewayService,
    schedule: &ImSchedule,
    trigger_source: crate::im_gateway::types::TriggerSource,
) -> Result<crate::im_gateway::types::ImTaskRun, String> {
    execute_schedule_with_retry_ex(service, schedule, trigger_source, false, None)
        .await
        .map(|(run, _)| run)
}

pub(super) async fn execute_schedule_with_retry_ex(
    service: &ImGatewayService,
    schedule: &ImSchedule,
    trigger_source: crate::im_gateway::types::TriggerSource,
    misfired: bool,
    scheduled_for_at: Option<u64>,
) -> Result<(crate::im_gateway::types::ImTaskRun, Option<String>), String> {
    let mut attempt = 0_u32;
    loop {
        let task_run = execute_schedule_once_ex(
            service,
            schedule,
            uuid_short(),
            trigger_source,
            misfired,
            scheduled_for_at,
        )
        .await;
        service
            .run_store
            .add(task_run.clone())
            .map_err(|error| format!("persist schedule run: {error}"))?;

        let should_retry = matches!(
            task_run.status,
            crate::im_gateway::types::TaskRunStatus::Failed
                | crate::im_gateway::types::TaskRunStatus::Timeout
        ) && attempt < schedule.retry.max_retries;
        if !should_retry {
            let auto_paused_reason = update_schedule_run_state(service, schedule, &task_run);
            return Ok((task_run, auto_paused_reason));
        }

        attempt += 1;
        warn!(
            schedule_id = %schedule.id,
            attempt,
            max_retries = schedule.retry.max_retries,
            delay_ms = schedule.retry.delay_ms,
            status = ?task_run.status,
            "retrying failed schedule execution"
        );
        if schedule.retry.delay_ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(schedule.retry.delay_ms)).await;
        }
    }
}

pub(super) fn update_schedule_run_state(
    service: &ImGatewayService,
    schedule: &ImSchedule,
    task_run: &crate::im_gateway::types::ImTaskRun,
) -> Option<String> {
    let mut current = service.schedule_store.get(&schedule.id)?;
    let now = now_ms();
    current.last_run_at = Some(task_run.started_at);
    current.last_run_id = Some(task_run.run_id.clone());
    current.last_run_status = Some(task_run.status);
    if task_run.status != crate::im_gateway::types::TaskRunStatus::Rejected {
        current.run_count = current.run_count.saturating_add(1);
    }
    current.consecutive_failures = match task_run.status {
        crate::im_gateway::types::TaskRunStatus::Success => 0,
        crate::im_gateway::types::TaskRunStatus::Failed
        | crate::im_gateway::types::TaskRunStatus::Timeout => {
            current.consecutive_failures.saturating_add(1)
        }
        _ => current.consecutive_failures,
    };

    let mut auto_paused_reason: Option<String> = None;
    if let Some(limit) = current.effective_max_consecutive_failures() {
        if current.enabled && current.consecutive_failures >= limit {
            let reason = format!(
                "auto-paused after {} consecutive failures (limit: {})",
                current.consecutive_failures, limit
            );
            current.enabled = false;
            current.next_run_at = None;
            current.auto_paused_reason = Some(reason.clone());
            auto_paused_reason = Some(reason);
        }
    }

    if current.enabled {
        let reached_once = matches!(
            current.trigger,
            crate::im_gateway::types::ScheduleTrigger::Once { .. }
        );
        let reached_max_runs = current
            .max_runs
            .is_some_and(|max| current.run_count >= max as u64);
        let reached_expiry = current.expires_at.is_some_and(|exp| now >= exp);
        if reached_once || reached_max_runs || reached_expiry {
            current.enabled = false;
            current.next_run_at = None;
        }
    }

    current.updated_at = now;
    if let Err(error) = service.schedule_store.update(current) {
        warn!(
            schedule_id = %schedule.id,
            error = %error,
            "failed to persist schedule run state"
        );
    }
    auto_paused_reason
}

#[allow(dead_code)]
pub(super) async fn execute_schedule_once(
    service: &ImGatewayService,
    schedule: &ImSchedule,
    run_id: String,
    trigger_source: crate::im_gateway::types::TriggerSource,
) -> crate::im_gateway::types::ImTaskRun {
    execute_schedule_once_ex(service, schedule, run_id, trigger_source, false, None).await
}

pub(super) async fn execute_schedule_once_ex(
    service: &ImGatewayService,
    schedule: &ImSchedule,
    run_id: String,
    trigger_source: crate::im_gateway::types::TriggerSource,
    misfired: bool,
    scheduled_for_at: Option<u64>,
) -> crate::im_gateway::types::ImTaskRun {
    match schedule.task_type {
        crate::im_gateway::types::ScheduleTaskType::Script => {
            let mut run =
                execute_script_schedule_once(service, schedule, run_id, trigger_source).await;
            run.misfired = misfired.then_some(true);
            run.scheduled_for_at = scheduled_for_at;
            run
        }
        crate::im_gateway::types::ScheduleTaskType::Agent => {
            let mut run =
                execute_agent_schedule_once(service, schedule, run_id, trigger_source).await;
            run.misfired = misfired.then_some(true);
            run.scheduled_for_at = scheduled_for_at;
            run
        }
        crate::im_gateway::types::ScheduleTaskType::Manager => {
            super::manager::schedule_exec::execute_manager_schedule_once(
                service,
                schedule,
                run_id,
                trigger_source,
                misfired,
                scheduled_for_at,
            )
            .await
        }
    }
}

pub(super) async fn execute_script_schedule_once(
    service: &ImGatewayService,
    schedule: &ImSchedule,
    run_id: String,
    trigger_source: crate::im_gateway::types::TriggerSource,
) -> crate::im_gateway::types::ImTaskRun {
    let (target, provider) = resolve_schedule_message_target(service, schedule);
    let Some(target) = target else {
        return failed_schedule_run(
            run_id,
            trigger_source,
            &schedule.id,
            None,
            schedule
                .message_channel
                .as_ref()
                .map(|channel| channel.target_id.clone()),
            "schedule target not found".to_string(),
        );
    };
    let Some(provider) = provider else {
        return failed_schedule_run(
            run_id,
            trigger_source,
            &schedule.id,
            Some(target.provider_id.clone()),
            Some(target.id.clone()),
            format!("Provider '{}' not found", target.provider_id),
        );
    };

    let request = crate::im_gateway::types::ImTaskExecutionRequest {
        provider_id: provider.id.clone(),
        trigger_source,
        policy_id: None,
        script_policy_binding: None,
        script: schedule.script.clone(),
        timeout_ms: schedule.timeout_ms,
        max_output_bytes: schedule.max_output_bytes,
    };

    let match_ctx = crate::im_gateway::task_executor::MatchContext::default();
    let mut task_run = crate::im_gateway::task_executor::ImTaskExecutor::execute(
        &request,
        run_id,
        None,
        Some(schedule.id.clone()),
        &match_ctx,
    )
    .await;
    task_run.target_id = Some(target.id);
    task_run
}

pub(super) fn resolve_schedule_message_target(
    service: &ImGatewayService,
    schedule: &ImSchedule,
) -> (Option<ImTarget>, Option<ImProviderConfig>) {
    if let Some(channel) = schedule.message_channel.as_ref() {
        let provider = service.provider_store.get(&channel.provider_id);
        let Some(provider) = provider else {
            return (None, None);
        };
        let target = match channel.target_mode {
            crate::im_gateway::types::MessageTargetMode::ConfiguredTarget => {
                if channel.target_id == "__owner__" || channel.target_id == "owner" {
                    owner_schedule_target(&provider)
                } else {
                    service.target_store.get(&channel.target_id)
                }
            }
            crate::im_gateway::types::MessageTargetMode::Owner => owner_schedule_target(&provider),
            crate::im_gateway::types::MessageTargetMode::SourceThread => {
                Some(transient_schedule_target(
                    &provider,
                    "__source_thread__",
                    "Source Thread",
                    if provider.provider_type == ImProviderType::Feishu {
                        "chat_id"
                    } else {
                        "open_id"
                    },
                    &channel.target_id,
                ))
            }
            crate::im_gateway::types::MessageTargetMode::SourceUser => {
                Some(transient_schedule_target(
                    &provider,
                    "__source_user__",
                    "Source User",
                    "open_id",
                    &channel.target_id,
                ))
            }
        };
        return (target, Some(provider));
    }

    (None, None)
}

fn owner_schedule_target(provider: &ImProviderConfig) -> Option<ImTarget> {
    let owner_id = provider
        .owner_open_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    Some(transient_schedule_target(
        provider,
        "__owner__",
        "Owner",
        "open_id",
        owner_id,
    ))
}

fn transient_schedule_target(
    provider: &ImProviderConfig,
    id: &str,
    display_name: &str,
    receive_id_type: &str,
    receive_id: &str,
) -> ImTarget {
    ImTarget {
        id: id.to_string(),
        provider_id: provider.id.clone(),
        display_name: display_name.to_string(),
        enabled: true,
        receive_id_type: receive_id_type.to_string(),
        receive_id: receive_id.to_string(),
        default_msg_type: "text".to_string(),
        created_at: 0,
        updated_at: 0,
    }
}

pub(super) async fn execute_agent_schedule_once(
    service: &ImGatewayService,
    schedule: &ImSchedule,
    run_id: String,
    trigger_source: crate::im_gateway::types::TriggerSource,
) -> crate::im_gateway::types::ImTaskRun {
    let now = now_ms();
    let (target, provider) = resolve_schedule_message_target(service, schedule);
    let mut run = crate::im_gateway::types::ImTaskRun {
        run_id,
        trigger_source,
        route_id: None,
        schedule_id: Some(schedule.id.clone()),
        provider_id: provider.as_ref().map(|provider| provider.id.clone()),
        target_id: target.as_ref().map(|target| target.id.clone()),
        status: crate::im_gateway::types::TaskRunStatus::Running,
        started_at: now,
        ended_at: None,
        duration_ms: None,
        exit_code: None,
        input_preview: None,
        stdout_preview: None,
        stderr_preview: None,
        stdout_digest: None,
        stderr_digest: None,
        error: None,
        task_type: Some(crate::im_gateway::types::ScheduleTaskType::Agent),
        runner_id: schedule
            .agent
            .as_ref()
            .and_then(|agent| normalize_schedule_runner_id(agent.runner_id.as_deref())),
        agent_final_response: None,
        agent_tool_calls: Vec::new(),
        agent_plan_steps: None,
        delivery_status: None,
        misfired: None,
        scheduled_for_at: None,
    };

    let Some(agent_task) = schedule.agent.as_ref() else {
        finish_failed_run(&mut run, "agent schedule missing agent config".to_string());
        return run;
    };
    if agent_task.prompt.trim().is_empty() {
        finish_failed_run(
            &mut run,
            "agent schedule prompt cannot be empty".to_string(),
        );
        return run;
    }
    run.input_preview = Some(agent_schedule_input_preview(
        agent_task.initial_prompt.as_deref(),
        &agent_task.prompt,
    ));

    let Some(target) = target else {
        finish_failed_run(&mut run, "agent schedule target not found".to_string());
        return run;
    };
    let Some(provider) = provider else {
        finish_failed_run(&mut run, "agent schedule provider not found".to_string());
        return run;
    };
    run.provider_id = Some(provider.id.clone());
    run.target_id = Some(target.id.clone());

    let runner_id = normalize_schedule_runner_id(agent_task.runner_id.as_deref())
        .unwrap_or_else(|| service.external_cli_config_store.load().default_runner_id);
    run.runner_id = Some(runner_id.clone());
    execute_external_runner_schedule_once(service, schedule, agent_task, run, &runner_id).await
}

fn normalize_schedule_runner_id(runner_id: Option<&str>) -> Option<String> {
    runner_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

async fn execute_external_runner_schedule_once(
    service: &ImGatewayService,
    schedule: &ImSchedule,
    agent_task: &crate::im_gateway::types::ScheduleAgentTask,
    mut run: crate::im_gateway::types::ImTaskRun,
    runner_id: &str,
) -> crate::im_gateway::types::ImTaskRun {
    let config = service.external_cli_config_store.load();
    if !config.runners.contains_key(runner_id) {
        finish_failed_run(&mut run, format!("runner '{runner_id}' not found"));
        return run;
    }
    let effective = crate::im_gateway::external_cli::effective_config_for_provider_and_runner(
        &config,
        run.provider_id.as_deref(),
        Some(runner_id),
    );
    let mut settings = effective.settings;
    if let Some(adapter_config) = agent_task.adapter_config.as_ref() {
        merge_schedule_adapter_config(&mut settings.adapter_config, adapter_config);
    }
    let schedule_work_dir = external_schedule_effective_work_dir(service, agent_task, &run);
    let initial_prompt = agent_task
        .initial_prompt
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());

    if let Some(initial_prompt) = initial_prompt {
        settings.instructions = match settings.instructions.take() {
            Some(existing) if !existing.trim().is_empty() => {
                Some(format!("{}\n\n{}", existing.trim(), initial_prompt))
            }
            _ => Some(initial_prompt.to_string()),
        };
    }

    if let Some(system_prompt) = agent_task
        .system_prompt
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        settings.instructions = match settings.instructions.take() {
            Some(existing) if !existing.trim().is_empty() => {
                Some(format!("{}\n\n{}", existing.trim(), system_prompt))
            }
            _ => Some(system_prompt.to_string()),
        };
    }
    let session_key = agent_task
        .session_key
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("schedule:{}", schedule.id));
    let schedule_conversation_ref = schedule_conversation_ref_for_adapter(
        &settings.adapter,
        agent_task.conversation_ref.as_ref(),
    );
    let initialized = schedule_conversation_ref.is_some();
    let messages = schedule_external_runner_messages(
        &settings.adapter,
        initial_prompt,
        initialized,
        &agent_task.prompt,
    );
    let base_agent_config = service.agent_config_store.load();
    let schedule_agent_config = run
        .provider_id
        .as_deref()
        .and_then(|provider_id| service.provider_store.get(provider_id))
        .map(|provider| effective_agent_config_for_provider(&base_agent_config, &provider))
        .unwrap_or(base_agent_config);
    let preview_instructions =
        crate::im_gateway::external_cli::compose_external_cli_message_instructions(
            !initialized,
            schedule_agent_config.base_instructions.as_deref(),
            schedule_agent_config.developer_instructions.as_deref(),
            schedule_agent_config.user_instructions.as_deref(),
            settings.instructions.as_deref(),
        );
    run.input_preview = Some(external_schedule_input_preview(
        preview_instructions.as_deref(),
        &messages,
    ));
    let runtime = crate::im_gateway::external_cli::ExternalCliRuntime::new(
        crate::im_gateway::external_cli::default_runs_root(),
    );
    let mut final_result = None;
    for (idx, message) in messages.iter().enumerate() {
        let mut request = external_schedule_run_request(ExternalScheduleRunRequestParams {
            message: message.clone(),
            provider_id: run.provider_id.clone(),
            session_key: Some(session_key.clone()),
            runner_id: &effective.runner_id,
            settings: &settings,
            work_dir: schedule_work_dir.as_deref(),
            schedule_id: &schedule.id,
            conversation_ref: schedule_conversation_ref,
        });
        request.instructions =
            crate::im_gateway::external_cli::compose_external_cli_message_instructions(
                !initialized && idx == 0,
                schedule_agent_config.base_instructions.as_deref(),
                schedule_agent_config.developer_instructions.as_deref(),
                schedule_agent_config.user_instructions.as_deref(),
                settings.instructions.as_deref(),
            );
        let run_future = Box::pin(runtime.run(request));
        let result = tokio::time::timeout(
            std::time::Duration::from_millis(schedule.timeout_ms),
            run_future,
        )
        .await;
        match result {
            Ok(Ok(result)) if idx + 1 < messages.len() => {
                if result.status != crate::im_gateway::external_cli::ExternalCliRunStatus::Succeeded
                {
                    finish_failed_run(
                        &mut run,
                        format!(
                            "runner initial prompt finished with status {:?}",
                            result.status
                        ),
                    );
                    return run;
                }
                if let Some(conversation_ref) =
                    schedule_conversation_ref_from_external_result(&settings.adapter, &result)
                {
                    persist_schedule_conversation_ref(service, &schedule.id, conversation_ref);
                }
            }
            other => {
                final_result = Some(other);
                break;
            }
        }
    }

    match final_result {
        None => finish_failed_run(&mut run, "runner did not produce a result".to_string()),
        Some(Ok(Ok(result))) => {
            if let Some(conversation_ref) =
                schedule_conversation_ref_from_external_result(&settings.adapter, &result)
            {
                persist_schedule_conversation_ref(service, &schedule.id, conversation_ref);
            }
            let ended = now_ms();
            run.status = match result.status {
                crate::im_gateway::external_cli::ExternalCliRunStatus::Succeeded => {
                    crate::im_gateway::types::TaskRunStatus::Success
                }
                crate::im_gateway::external_cli::ExternalCliRunStatus::TimedOut => {
                    crate::im_gateway::types::TaskRunStatus::Timeout
                }
                crate::im_gateway::external_cli::ExternalCliRunStatus::Stopped => {
                    crate::im_gateway::types::TaskRunStatus::Cancelled
                }
                crate::im_gateway::external_cli::ExternalCliRunStatus::Failed => {
                    crate::im_gateway::types::TaskRunStatus::Failed
                }
            };
            run.exit_code = result.exit_code;
            run.stdout_preview = Some(truncate_str(
                &result.response,
                schedule.max_output_bytes.min(4096) as usize,
            ));
            run.agent_final_response = Some(result.response);
            run.ended_at = Some(ended);
            run.duration_ms = Some(ended.saturating_sub(run.started_at));
            if run.status != crate::im_gateway::types::TaskRunStatus::Success {
                run.error = Some(format!("runner finished with status {:?}", run.status));
            }
        }
        Some(Ok(Err(error))) => finish_failed_run(&mut run, error),
        Some(Err(_)) => {
            let ended = now_ms();
            run.status = crate::im_gateway::types::TaskRunStatus::Timeout;
            run.error = Some(format!("timeout after {}ms", schedule.timeout_ms));
            run.ended_at = Some(ended);
            run.duration_ms = Some(ended.saturating_sub(run.started_at));
        }
    }

    run
}

fn external_schedule_effective_work_dir(
    service: &ImGatewayService,
    agent_task: &crate::im_gateway::types::ScheduleAgentTask,
    run: &crate::im_gateway::types::ImTaskRun,
) -> Option<String> {
    if let Some(work_dir) = agent_task
        .work_dir
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Some(work_dir.to_string());
    }
    let provider_id = run.provider_id.as_deref()?;
    let provider = service.provider_store.get(provider_id)?;
    effective_agent_config_for_provider(&service.agent_config_store.load(), &provider)
        .work_dir
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn merge_schedule_adapter_config(
    base: &mut crate::im_gateway::external_cli::ExternalCliAdapterConfig,
    override_config: &crate::im_gateway::external_cli::ExternalCliAdapterConfig,
) {
    if override_config.executable.is_some() {
        base.executable.clone_from(&override_config.executable);
    }
    if !override_config.args.is_empty() {
        base.args.clone_from(&override_config.args);
    }
    if !override_config.env.is_empty() {
        base.env.extend(override_config.env.clone());
    }
    if override_config.profile.is_some() {
        base.profile.clone_from(&override_config.profile);
    }
    if override_config.profile_v2.is_some() {
        base.profile_v2.clone_from(&override_config.profile_v2);
    }
    if override_config.model.is_some() {
        base.model.clone_from(&override_config.model);
    }
    if override_config.sandbox.is_some() {
        base.sandbox.clone_from(&override_config.sandbox);
    }
    if override_config.approval_policy.is_some() {
        base.approval_policy
            .clone_from(&override_config.approval_policy);
    }
    if override_config.reasoning_effort.is_some() {
        base.reasoning_effort
            .clone_from(&override_config.reasoning_effort);
    }
    if override_config.reasoning_summary.is_some() {
        base.reasoning_summary
            .clone_from(&override_config.reasoning_summary);
    }
    if override_config.danger_full_access.is_some() {
        base.danger_full_access = override_config.danger_full_access;
    }
    if override_config.dangerously_bypass_hook_trust.is_some() {
        base.dangerously_bypass_hook_trust = override_config.dangerously_bypass_hook_trust;
    }
    if override_config.strict_config.is_some() {
        base.strict_config = override_config.strict_config;
    }
    if override_config.skip_git_repo_check.is_some() {
        base.skip_git_repo_check = override_config.skip_git_repo_check;
    }
    if override_config.ignore_user_config.is_some() {
        base.ignore_user_config = override_config.ignore_user_config;
    }
    if override_config.ignore_rules.is_some() {
        base.ignore_rules = override_config.ignore_rules;
    }
    if override_config.oss.is_some() {
        base.oss = override_config.oss;
    }
    if override_config.local_provider.is_some() {
        base.local_provider
            .clone_from(&override_config.local_provider);
    }
    if override_config.output_schema.is_some() {
        base.output_schema
            .clone_from(&override_config.output_schema);
    }
    if override_config.color.is_some() {
        base.color.clone_from(&override_config.color);
    }
    if !override_config.add_dirs.is_empty() {
        base.add_dirs.clone_from(&override_config.add_dirs);
    }
    if !override_config.config_overrides.is_empty() {
        base.config_overrides
            .clone_from(&override_config.config_overrides);
    }
    if !override_config.enable_features.is_empty() {
        base.enable_features
            .clone_from(&override_config.enable_features);
    }
    if !override_config.disable_features.is_empty() {
        base.disable_features
            .clone_from(&override_config.disable_features);
    }
    if override_config.search.is_some() {
        base.search = override_config.search;
    }
    if override_config.ephemeral.is_some() {
        base.ephemeral = override_config.ephemeral;
    }
    if override_config.timeout_secs.is_some() {
        base.timeout_secs = override_config.timeout_secs;
    }
    if !override_config.extra.is_empty() {
        base.extra.extend(override_config.extra.clone());
    }
}

pub(super) fn schedule_external_runner_messages(
    _adapter: &str,
    _initial_prompt: Option<&str>,
    _initialized: bool,
    prompt: &str,
) -> Vec<String> {
    let prompt = prompt.trim().to_string();

    vec![prompt]
}

fn agent_schedule_input_preview(initial_prompt: Option<&str>, prompt: &str) -> String {
    let mut parts = Vec::new();
    if let Some(initial_prompt) = initial_prompt
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        parts.push(format!("First-round Prompt:\n{initial_prompt}"));
    }
    parts.push(format!("Preset Prompt:\n{}", prompt.trim()));
    parts.join("\n\n")
}

fn external_schedule_input_preview(instructions: Option<&str>, messages: &[String]) -> String {
    let mut parts = Vec::new();
    if let Some(instructions) = instructions
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        parts.push(format!("Instructions:\n{instructions}"));
    }
    parts.extend(
        messages
            .iter()
            .enumerate()
            .map(|(idx, message)| format!("Message {}:\n{}", idx + 1, message.trim())),
    );
    parts.join("\n\n")
}

pub(super) struct ExternalScheduleRunRequestParams<'a> {
    pub(super) message: String,
    pub(super) provider_id: Option<String>,
    pub(super) session_key: Option<String>,
    pub(super) runner_id: &'a str,
    pub(super) settings: &'a crate::im_gateway::external_cli::ExternalCliAgentSettings,
    pub(super) work_dir: Option<&'a str>,
    pub(super) schedule_id: &'a str,
    pub(super) conversation_ref: Option<&'a crate::im_gateway::types::ScheduleConversationRef>,
}

pub(super) fn external_schedule_run_request(
    params: ExternalScheduleRunRequestParams<'_>,
) -> crate::im_gateway::external_cli::ExternalCliRunRequest {
    let mut request = crate::im_gateway::external_cli::run_request_from_settings(
        params.message,
        params.provider_id,
        params.session_key,
        params.settings,
    );
    request.runner_id = Some(params.runner_id.to_string());
    crate::im_gateway::external_cli::set_external_cli_queue_priority(
        &mut request,
        crate::im_gateway::external_cli::ExternalCliQueuePriority::Background,
    );
    apply_schedule_conversation_ref_to_request(
        &mut request,
        &params.settings.adapter,
        params.conversation_ref,
    );
    if let Some(work_dir) = params
        .work_dir
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        request.work_dir = Some(PathBuf::from(work_dir));
    }
    if request.allow_work_dirs.is_empty() {
        if let Some(work_dir) = request.work_dir.as_ref() {
            request.allow_work_dirs = vec![work_dir.display().to_string()];
        }
    }
    if let Some(work_dir) = request.work_dir.as_ref() {
        tracing::debug!(
            work_dir = %work_dir.display(),
            schedule_id = %params.schedule_id,
            runner_id = %params.runner_id,
            "schedule external runner will execute from configured work_dir"
        );
    }
    request
}

fn schedule_conversation_ref_for_adapter<'a>(
    adapter: &str,
    conversation_ref: Option<&'a crate::im_gateway::types::ScheduleConversationRef>,
) -> Option<&'a crate::im_gateway::types::ScheduleConversationRef> {
    let conversation_ref = conversation_ref?;
    if conversation_ref.adapter != adapter {
        return None;
    }

    if matches!(
        adapter,
        "codex"
            | crate::im_gateway::external_cli::TRAEX_ADAPTER
            | crate::im_gateway::external_cli::CLAUDE_CODE_ADAPTER
    ) {
        return conversation_ref
            .thread_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|_| conversation_ref);
    }
    None
}

fn apply_schedule_conversation_ref_to_request(
    request: &mut crate::im_gateway::external_cli::ExternalCliRunRequest,
    adapter: &str,
    conversation_ref: Option<&crate::im_gateway::types::ScheduleConversationRef>,
) {
    let Some(conversation_ref) = schedule_conversation_ref_for_adapter(adapter, conversation_ref)
    else {
        return;
    };
    if matches!(
        adapter,
        "codex"
            | crate::im_gateway::external_cli::TRAEX_ADAPTER
            | crate::im_gateway::external_cli::CLAUDE_CODE_ADAPTER
    ) {
        if let Some(thread_id) = conversation_ref
            .thread_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            if !request.params.is_object() {
                request.params = serde_json::json!({});
            }
            if let Some(params) = request.params.as_object_mut() {
                params.insert(
                    "threadId".to_string(),
                    serde_json::Value::String(thread_id.to_string()),
                );
            }
        }
    }
}

pub(super) fn schedule_conversation_ref_from_external_result(
    adapter: &str,
    result: &crate::im_gateway::external_cli::ExternalCliRunResult,
) -> Option<crate::im_gateway::types::ScheduleConversationRef> {
    let now = now_ms();

    if matches!(
        adapter,
        "codex"
            | crate::im_gateway::external_cli::TRAEX_ADAPTER
            | crate::im_gateway::external_cli::CLAUDE_CODE_ADAPTER
    ) {
        let thread_id = result_string_field(result, &["threadId", "thread_id"])?;
        return Some(crate::im_gateway::types::ScheduleConversationRef {
            adapter: adapter.to_string(),
            conversation_id: None,
            thread_id: Some(thread_id),
            updated_at: now,
        });
    }
    None
}

fn result_string_field(
    result: &crate::im_gateway::external_cli::ExternalCliRunResult,
    keys: &[&str],
) -> Option<String> {
    for key in keys {
        if let Some(value) = result
            .metadata
            .get(*key)
            .map(String::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            return Some(value.to_string());
        }
    }
    result.events.iter().find_map(|event| {
        keys.iter().find_map(|key| {
            event
                .raw
                .get(*key)
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        })
    })
}

fn persist_schedule_conversation_ref(
    service: &ImGatewayService,
    schedule_id: &str,
    conversation_ref: crate::im_gateway::types::ScheduleConversationRef,
) {
    let Some(mut latest) = service.schedule_store.get(schedule_id) else {
        return;
    };
    let Some(agent) = latest.agent.as_mut() else {
        return;
    };
    if agent.conversation_ref.as_ref() == Some(&conversation_ref) {
        return;
    }
    agent.conversation_ref = Some(conversation_ref);
    latest.updated_at = now_ms();
    if let Err(error) = service.schedule_store.update(latest) {
        tracing::warn!(
            schedule_id = %schedule_id,
            error = %error,
            "failed to persist schedule conversation reference"
        );
    }
}

pub(super) fn failed_schedule_run(
    run_id: String,
    trigger_source: crate::im_gateway::types::TriggerSource,
    schedule_id: &str,
    provider_id: Option<String>,
    target_id: Option<String>,
    error: String,
) -> crate::im_gateway::types::ImTaskRun {
    let now = now_ms();
    crate::im_gateway::types::ImTaskRun {
        run_id,
        trigger_source,
        route_id: None,
        schedule_id: Some(schedule_id.to_string()),
        provider_id,
        target_id,
        status: crate::im_gateway::types::TaskRunStatus::Failed,
        started_at: now,
        ended_at: Some(now),
        duration_ms: Some(0),
        exit_code: None,
        input_preview: None,
        stdout_preview: None,
        stderr_preview: None,
        stdout_digest: None,
        stderr_digest: None,
        error: Some(error),
        task_type: None,
        runner_id: None,
        agent_final_response: None,
        agent_tool_calls: Vec::new(),
        agent_plan_steps: None,
        delivery_status: None,
        misfired: None,
        scheduled_for_at: None,
    }
}

pub(super) fn finish_failed_run(run: &mut crate::im_gateway::types::ImTaskRun, error: String) {
    let ended = now_ms();
    run.status = crate::im_gateway::types::TaskRunStatus::Failed;
    run.error = Some(error);
    run.ended_at = Some(ended);
    run.duration_ms = Some(ended.saturating_sub(run.started_at));
}

mod schedule_reply;

pub(super) async fn send_schedule_bubble(
    service: &ImGatewayService,
    schedule: &ImSchedule,
    text: &str,
    trigger_tag: &str,
) -> &'static str {
    let (target, provider) = resolve_schedule_message_target(service, schedule);
    let (Some(provider), Some(target)) = (provider, target) else {
        return "failed";
    };
    let rendered;
    let text = if matches!(
        provider.provider_type,
        ImProviderType::Weixin | ImProviderType::WeChat
    ) {
        rendered = schedule_reply::weixin_text(text);
        rendered.as_str()
    } else {
        text
    };
    let client = service.provider_client(&provider);
    let send_result = match (provider.provider_type, client.feishu()) {
        (ImProviderType::Feishu, Some(feishu)) => {
            let uuid = uuid::Uuid::new_v4().to_string();
            feishu
                .send_post_markdown(&provider, &target, text, Some(&uuid))
                .await
        }
        _ => {
            client
                .send_intent(
                    &provider,
                    &target,
                    text,
                    None,
                    crate::im_gateway::delivery::Intent::Scheduled,
                )
                .await
        }
    };
    let (status, message_id, error_msg) = match &send_result {
        Ok(res) => (MessageStatus::Success, res.message_id.clone(), None),
        Err(err) => (MessageStatus::from_error(err), None, Some(err.to_string())),
    };
    let _ = service.message_log_store.add(ImMessageLog {
        id: uuid_short(),
        provider_id: provider.id.clone(),
        direction: MessageDirection::Outbound,
        status,
        timestamp: now_ms(),
        target_id: Some(target.id),
        target_name: Some(target.display_name),
        message_id,
        msg_type: Some(if provider.provider_type == ImProviderType::Feishu {
            "post".to_string()
        } else {
            outbound_log_msg_type(&provider, "text")
        }),
        content_preview: Some(truncate_str(text, 200)),
        content: Some(text.to_string()),
        trigger: Some(format!("{trigger_tag}:{}", schedule.id)),
        error: error_msg,
        sender_open_id: None,
        event_id: None,
        reaction_added: None,
    });
    match status {
        MessageStatus::Success => "delivered",
        MessageStatus::Deferred => "deferred",
        _ => "failed",
    }
}

pub(super) async fn send_schedule_run_notification(
    service: &ImGatewayService,
    schedule: &ImSchedule,
    task_run: &mut crate::im_gateway::types::ImTaskRun,
) {
    if schedule.task_type == crate::im_gateway::types::ScheduleTaskType::Manager {
        super::manager::schedule_exec::deliver_manager_schedule_result(service, schedule, task_run)
            .await;
        return;
    }

    if schedule.task_type == crate::im_gateway::types::ScheduleTaskType::Agent {
        let body = schedule_reply::agent_body(
            &schedule.name,
            task_run.status,
            task_run.agent_final_response.as_deref(),
            task_run.stdout_preview.as_deref(),
            schedule.max_output_bytes.min(4096) as usize,
        );
        let delivery = send_schedule_bubble(service, schedule, &body, "schedule").await;
        task_run.delivery_status = Some(delivery.to_owned());
        let _ = service.run_store.update(task_run.clone());
        return;
    }

    if schedule.task_type == crate::im_gateway::types::ScheduleTaskType::Script {
        let delivery_mode = schedule
            .script
            .delivery_mode
            .unwrap_or(crate::im_gateway::ManagerScheduleDeliveryMode::Always);
        if delivery_mode == crate::im_gateway::ManagerScheduleDeliveryMode::Silent {
            task_run.delivery_status = Some("silent_policy".to_string());
            let _ = service.run_store.update(task_run.clone());
            return;
        }
        if matches!(
            delivery_mode,
            crate::im_gateway::ManagerScheduleDeliveryMode::Auto
                | crate::im_gateway::ManagerScheduleDeliveryMode::OnFailureOnly
        ) {
            let stdout = task_run.stdout_preview.as_deref().unwrap_or("").trim();
            if task_run.status == crate::im_gateway::types::TaskRunStatus::Success
                && delivery_mode == crate::im_gateway::ManagerScheduleDeliveryMode::OnFailureOnly
            {
                info!(
                    schedule_id = %schedule.id,
                    run_id = %task_run.run_id,
                    "script schedule succeeded under delivery=on_failure_only; suppressing IM notification"
                );
                task_run.delivery_status =
                    Some(crate::im_gateway::DELIVERY_STATUS_SILENT_ON_SUCCESS.to_string());
                let _ = service.run_store.update(task_run.clone());
                return;
            }
            if task_run.status == crate::im_gateway::types::TaskRunStatus::Success
                && crate::im_gateway::is_no_action_response(stdout)
            {
                info!(
                    schedule_id = %schedule.id,
                    run_id = %task_run.run_id,
                    "script schedule completed with empty/NO_ACTION stdout under delivery=auto; suppressing IM notification"
                );
                task_run.delivery_status = Some("silent_no_action".to_string());
                let _ = service.run_store.update(task_run.clone());
                return;
            }
            let (target, provider) = resolve_schedule_message_target(service, schedule);
            let (Some(provider), Some(target)) = (provider, target) else {
                return;
            };
            let msg = if task_run.status == crate::im_gateway::types::TaskRunStatus::Success {
                truncate_str(stdout, schedule.max_output_bytes.min(4096) as usize)
            } else {
                let err_detail = task_run
                    .error
                    .as_deref()
                    .or(task_run.stderr_preview.as_deref())
                    .or(task_run.stdout_preview.as_deref())
                    .unwrap_or("unknown execution error");
                format!(
                    "⚠️ 定时脚本 **{}** (`{}`) 执行失败（状态：`{:?}`）：\n{}",
                    schedule.name,
                    schedule.id,
                    task_run.status,
                    truncate_str(err_detail.trim(), 1000)
                )
            };
            let client = service.provider_client(&provider);
            let (send_result, msg_type) = match (provider.provider_type, client.feishu()) {
                (ImProviderType::Feishu, Some(feishu)) => {
                    let uuid = uuid::Uuid::new_v4().to_string();
                    (
                        feishu
                            .send_post_markdown(&provider, &target, &msg, Some(&uuid))
                            .await,
                        "post".to_string(),
                    )
                }
                _ => (
                    client
                        .send_intent(
                            &provider,
                            &target,
                            &msg,
                            None,
                            crate::im_gateway::delivery::Intent::Scheduled,
                        )
                        .await,
                    outbound_log_msg_type(&provider, "text"),
                ),
            };
            let (status, message_id, error_msg) = match &send_result {
                Ok(r) => (MessageStatus::Success, r.message_id.clone(), None),
                Err(e) => (MessageStatus::from_error(e), None, Some(e.to_string())),
            };
            task_run.delivery_status = Some(
                if status == MessageStatus::Deferred {
                    "deferred"
                } else if send_result.is_ok() {
                    "delivered"
                } else {
                    "failed"
                }
                .to_string(),
            );
            let _ = service.run_store.update(task_run.clone());
            let log = ImMessageLog {
                id: uuid_short(),
                provider_id: provider.id.clone(),
                direction: MessageDirection::Outbound,
                status,
                timestamp: now_ms(),
                target_id: Some(target.id),
                target_name: Some(target.display_name),
                message_id,
                msg_type: Some(msg_type),
                content_preview: Some(truncate_str(&msg, 200)),
                content: Some(msg),
                trigger: Some(format!("schedule:{}", schedule.id)),
                error: error_msg,
                sender_open_id: None,
                event_id: None,
                reaction_added: None,
            };
            if let Err(e) = service.message_log_store.add(log) {
                error!(error = %e, "failed to store schedule outbound message log");
            }
            return;
        }
    }

    let (target, provider) = resolve_schedule_message_target(service, schedule);
    let Some(provider) = provider else {
        return;
    };
    let Some(target) = target else {
        return;
    };

    let output = task_run
        .agent_final_response
        .as_deref()
        .or(task_run.stdout_preview.as_deref())
        .unwrap_or("(no output)");
    let output = truncate_str(output, schedule.max_output_bytes.min(4096) as usize);
    let status_label = if task_run.status == crate::im_gateway::types::TaskRunStatus::Success {
        "SUCCESS"
    } else {
        "FAILED"
    };
    let msg = format!(
        "**Schedule `{}` executed**\n\n- **Status**: {} ({:?})\n- **Duration**: {} ms\n\n**Output**\n```text\n{}\n```",
        schedule.id,
        status_label,
        task_run.status,
        task_run.duration_ms.unwrap_or(0),
        output
    );
    let client = service.provider_client(&provider);
    let send_result = client
        .send_intent(
            &provider,
            &target,
            &msg,
            None,
            crate::im_gateway::delivery::Intent::Scheduled,
        )
        .await;

    let (status, message_id, error_msg) = match &send_result {
        Ok(r) => (MessageStatus::Success, r.message_id.clone(), None),
        Err(e) => (MessageStatus::from_error(e), None, Some(e.to_string())),
    };
    task_run.delivery_status = Some(
        if status == MessageStatus::Deferred {
            "deferred"
        } else if send_result.is_ok() {
            "delivered"
        } else {
            "failed"
        }
        .to_string(),
    );
    let _ = service.run_store.update(task_run.clone());
    let log = ImMessageLog {
        id: uuid_short(),
        provider_id: provider.id.clone(),
        direction: MessageDirection::Outbound,
        status,
        timestamp: now_ms(),
        target_id: Some(target.id),
        target_name: Some(target.display_name),
        message_id,
        msg_type: Some(outbound_log_msg_type(&provider, "text")),
        content_preview: Some(truncate_str(&msg, 200)),
        content: Some(msg.clone()),
        trigger: Some(format!("schedule:{}", schedule.id)),
        error: error_msg,
        sender_open_id: None,
        event_id: None,
        reaction_added: None,
    };
    if let Err(e) = service.message_log_store.add(log) {
        error!(error = %e, "failed to store schedule outbound message log");
    }
}

pub(super) fn handle_schedule_runs(
    req: &Request<Incoming>,
    service: &ImGatewayService,
    id: &str,
) -> Response<BoxBody> {
    if req.method() != Method::GET {
        return method_not_allowed();
    }
    let runs = service.run_store.list_by_schedule(id);
    json_response(&runs)
}

// ---------------------------------------------------------------------------
