use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use tracing::{info, warn};

use crate::im_gateway::external_cli::{
    apply_external_cli_session_overrides_to_run_request,
    compose_external_cli_message_instructions_with_channel_context, default_runs_root,
    effective_config_for_provider_and_runner, is_worker_session_active, run_request_from_settings,
    ExternalCliRunStatus, ExternalCliRuntime,
};
use crate::im_gateway::manager_schedule_types::{
    is_no_action_response, ManagerScheduleDeliveryMode, ManagerScheduleSessionMode,
    ScheduleManagerTask, DELIVERY_STATUS_PREFLIGHT_NO_CHANGE, DELIVERY_STATUS_SILENT_ON_SUCCESS,
};
use crate::im_gateway::task_executor::{
    sha1_hex, truncate_preview, ImTaskExecutor, MatchContext, ScriptExecutionError,
};
use crate::im_gateway::types::{
    script_task_input_preview, ImEvent, ImEventMessage, ImEventSource, ImMessageLog,
    ImProviderConfig, ImProviderType, ImSchedule, ImTarget, ImTaskRun, MessageDirection,
    MessageStatus, ScheduleTaskType, TaskRunStatus, TriggerSource,
};

use super::super::schedules::{
    finish_failed_run, resolve_schedule_message_target,
    schedule_conversation_ref_from_external_result,
};
use super::super::*;

const MANAGER_SCHEDULE_BUSY_POLL_MS: u64 = 150;
const MANAGER_SCHEDULE_BUSY_WAIT_SECS: u64 = 120;

/// Evaluate misfire and lifecycle limits before spawning a due schedule.
/// Returns `Some(misfired)` if the schedule should execute now, or `None` if it was skipped/disabled.
pub(crate) fn prepare_due_schedule_run(
    service: &ImGatewayService,
    schedule: &ImSchedule,
    now: u64,
) -> Option<bool> {
    match crate::im_gateway::scheduler::ImScheduler::evaluate_due_schedule(schedule, now) {
        crate::im_gateway::scheduler::DueScheduleAction::Run { misfired } => Some(misfired),
        crate::im_gateway::scheduler::DueScheduleAction::SkipMissed => {
            let mut advanced = schedule.clone();
            advanced.next_run_at =
                crate::im_gateway::scheduler::ImScheduler::compute_next_run_for_schedule(
                    &advanced, now,
                );
            advanced.updated_at = now;
            if let Err(error) = service.schedule_store.update(advanced) {
                warn!(
                    schedule_id = %schedule.id,
                    error = %error,
                    "failed to advance skipped misfired schedule"
                );
            } else {
                info!(
                    schedule_id = %schedule.id,
                    scheduled_for_at = ?schedule.next_run_at,
                    "skipped missed schedule tick under misfire_policy=skip"
                );
            }
            None
        }
        crate::im_gateway::scheduler::DueScheduleAction::DisableExpired(reason) => {
            let mut disabled = schedule.clone();
            disabled.enabled = false;
            disabled.next_run_at = None;
            disabled.auto_paused_reason = Some(reason.to_string());
            disabled.updated_at = now;
            if let Err(error) = service.schedule_store.update(disabled) {
                warn!(
                    schedule_id = %schedule.id,
                    error = %error,
                    "failed to disable expired schedule"
                );
            } else {
                info!(
                    schedule_id = %schedule.id,
                    reason,
                    "disabled schedule after lifecycle/misfire expiration"
                );
            }
            None
        }
    }
}

pub(crate) async fn execute_manager_schedule_once(
    service: &ImGatewayService,
    schedule: &ImSchedule,
    run_id: String,
    trigger_source: TriggerSource,
    misfired: bool,
    scheduled_for_at: Option<u64>,
) -> ImTaskRun {
    let now = now_ms();
    let (target, provider) = resolve_schedule_message_target(service, schedule);
    let mut run = ImTaskRun {
        run_id,
        trigger_source,
        route_id: None,
        schedule_id: Some(schedule.id.clone()),
        provider_id: provider.as_ref().map(|p| p.id.clone()),
        target_id: target.as_ref().map(|t| t.id.clone()),
        status: TaskRunStatus::Running,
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
        task_type: Some(ScheduleTaskType::Manager),
        runner_id: schedule.manager.as_ref().and_then(|m| m.runner_id.clone()),
        agent_final_response: None,
        agent_tool_calls: Vec::new(),
        agent_plan_steps: None,
        delivery_status: None,
        misfired: misfired.then_some(true),
        scheduled_for_at,
    };

    let Some(manager_task) = schedule.manager.as_ref() else {
        finish_failed_run(
            &mut run,
            "manager schedule missing manager config".to_string(),
        );
        return run;
    };
    if manager_task.prompt.trim().is_empty() {
        finish_failed_run(
            &mut run,
            "manager schedule prompt cannot be empty".to_string(),
        );
        return run;
    }
    let Some(target) = target else {
        finish_failed_run(&mut run, "manager schedule target not found".to_string());
        return run;
    };
    let Some(provider) = provider else {
        finish_failed_run(&mut run, "manager schedule provider not found".to_string());
        return run;
    };

    let base_agent_config = service.agent_config_store.load();
    let provider_agent_config = effective_agent_config_for_provider(&base_agent_config, &provider);
    let canonical_manager_session =
        resolve_canonical_manager_session_key(service, &provider, &target, manager_task);
    let exec_session_key = match manager_task.session_mode {
        ManagerScheduleSessionMode::ManagerSession => canonical_manager_session.clone(),
        ManagerScheduleSessionMode::IsolatedManager => {
            format!("mgr-schedule:{}:{}", provider.id, schedule.id)
        }
    };

    let external_config = service.external_cli_config_store.load();
    let configured_runner = manager_task
        .runner_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            configured_runner_id_for_im_session(
                &service.group_context_store,
                &canonical_manager_session,
                &provider_agent_config,
            )
        });
    let effective = effective_config_for_provider_and_runner(
        &external_config,
        Some(&provider.id),
        configured_runner.as_deref(),
    );
    let codex = managed_instructions::enabled_for_settings(&effective.settings);
    let workspace_dir = crate::im_gateway::manager_workspace::ensure_workspace_for_runner(
        &service.data_dir,
        &provider,
        codex,
    )
    .unwrap_or_else(|_| provider_agent_config.resolve_work_dir());
    let default_target_dir = manager_task
        .work_dir
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| effective_agent_work_dir_for_provider(&base_agent_config, &provider));

    // Zero-token preflight check gate: execute OS script before acquiring the Manager session
    // or invoking any LLM runner. When exit code is 0 and stdout is empty / NO_ACTION, short-circuit
    // cleanly with 0 tokens consumed and 0 IM notifications sent.
    let mut preflight_output: Option<String> = None;
    if let Some(preflight) = manager_task.preflight.as_ref().filter(|pf| !pf.is_empty()) {
        let default_preflight_cwd = manager_task
            .work_dir
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty() && std::path::Path::new(v).exists())
            .map(ToString::to_string)
            .unwrap_or_else(|| workspace_dir.display().to_string());
        let preflight_script = preflight.to_task_script(Some(default_preflight_cwd));
        let mut extra_env = BTreeMap::new();
        extra_env.insert("BIFROST_SCHEDULE_ID".to_string(), schedule.id.clone());
        extra_env.insert("BIFROST_SCHEDULE_NAME".to_string(), schedule.name.clone());
        extra_env.insert(
            "BIFROST_MANAGER_WORKSPACE".to_string(),
            workspace_dir.display().to_string(),
        );
        run.input_preview = Some(format!(
            "[Preflight Check]\n{}",
            script_task_input_preview(&preflight_script)
        ));

        let timeout_ms = preflight.effective_timeout_ms();
        let max_output_bytes = preflight.effective_max_output_bytes(schedule.max_output_bytes);
        let match_ctx = MatchContext::default();
        match ImTaskExecutor::execute_raw(
            &preflight_script,
            &provider.id,
            trigger_source,
            timeout_ms,
            max_output_bytes,
            &match_ctx,
            &extra_env,
        )
        .await
        {
            Ok(pf_res) if pf_res.exit_code == 0 => {
                let trimmed = pf_res.stdout.trim();
                if is_no_action_response(trimmed) {
                    let ended = now_ms();
                    run.runner_id = None;
                    run.status = TaskRunStatus::Success;
                    run.exit_code = Some(0);
                    run.delivery_status = Some(DELIVERY_STATUS_PREFLIGHT_NO_CHANGE.to_string());
                    run.stdout_preview = Some("NO_ACTION (preflight skipped LLM)".to_string());
                    run.stderr_preview = truncate_preview(&pf_res.stderr, 4096);
                    run.stdout_digest =
                        (!pf_res.stdout.is_empty()).then(|| sha1_hex(&pf_res.stdout));
                    run.stderr_digest =
                        (!pf_res.stderr.is_empty()).then(|| sha1_hex(&pf_res.stderr));
                    run.ended_at = Some(ended);
                    run.duration_ms = Some(ended.saturating_sub(run.started_at));
                    info!(
                        schedule_id = %schedule.id,
                        run_id = %run.run_id,
                        duration_ms = pf_res.duration_ms,
                        "manager schedule preflight returned no change; skipped LLM invocation (0 tokens)"
                    );
                    return run;
                }
                preflight_output = Some(trimmed.to_string());
            }
            Ok(pf_res) => {
                let ended = now_ms();
                run.runner_id = None;
                run.status = TaskRunStatus::Failed;
                run.exit_code = Some(pf_res.exit_code);
                run.stdout_preview = truncate_preview(&pf_res.stdout, 4096);
                run.stderr_preview = truncate_preview(&pf_res.stderr, 4096);
                run.stdout_digest = (!pf_res.stdout.is_empty()).then(|| sha1_hex(&pf_res.stdout));
                run.stderr_digest = (!pf_res.stderr.is_empty()).then(|| sha1_hex(&pf_res.stderr));
                let detail_source = if !pf_res.stderr.trim().is_empty() {
                    pf_res.stderr.trim()
                } else {
                    pf_res.stdout.trim()
                };
                let detail = truncate_str(detail_source, 500);
                run.error = Some(if detail.is_empty() {
                    format!("preflight check failed with exit code {}", pf_res.exit_code)
                } else {
                    format!(
                        "preflight check failed with exit code {}: {}",
                        pf_res.exit_code, detail
                    )
                });
                run.ended_at = Some(ended);
                run.duration_ms = Some(ended.saturating_sub(run.started_at));
                warn!(
                    schedule_id = %schedule.id,
                    run_id = %run.run_id,
                    exit_code = pf_res.exit_code,
                    "manager schedule preflight failed; skipping LLM invocation"
                );
                return run;
            }
            Err(ScriptExecutionError::Timeout { timeout_ms, .. }) => {
                let ended = now_ms();
                run.runner_id = None;
                run.status = TaskRunStatus::Timeout;
                run.error = Some(format!("preflight check timed out after {timeout_ms}ms"));
                run.ended_at = Some(ended);
                run.duration_ms = Some(ended.saturating_sub(run.started_at));
                warn!(
                    schedule_id = %schedule.id,
                    run_id = %run.run_id,
                    timeout_ms,
                    "manager schedule preflight timed out; skipping LLM invocation"
                );
                return run;
            }
            Err(
                ScriptExecutionError::Preparation(error) | ScriptExecutionError::Execution(error),
            ) => {
                run.runner_id = None;
                finish_failed_run(&mut run, format!("preflight check error: {error}"));
                warn!(
                    schedule_id = %schedule.id,
                    run_id = %run.run_id,
                    error = %error,
                    "manager schedule preflight errored; skipping LLM invocation"
                );
                return run;
            }
        }
    }

    if let Some(explicit) = manager_task
        .runner_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        if !external_config.runners.contains_key(explicit) {
            finish_failed_run(&mut run, format!("runner '{explicit}' not found"));
            return run;
        }
    }
    if !effective.settings.enabled {
        finish_failed_run(
            &mut run,
            format!("runner '{}' is disabled", effective.runner_id),
        );
        return run;
    }
    run.runner_id = Some(effective.runner_id.clone());

    let wakeup_prompt = format_manager_schedule_wakeup_prompt(
        schedule,
        manager_task,
        trigger_source,
        misfired,
        scheduled_for_at,
        now,
        preflight_output.as_deref(),
        codex,
    );
    run.input_preview = Some(wakeup_prompt.clone());

    let mut held_session = if manager_task.session_mode
        == ManagerScheduleSessionMode::ManagerSession
    {
        let wait_started = Instant::now();
        let wait_budget = Duration::from_secs(MANAGER_SCHEDULE_BUSY_WAIT_SECS);
        loop {
            if !is_worker_session_active(&exec_session_key) {
                if let Some(taken) = service
                    .agent_session_manager
                    .try_take_session_with_work_dir(
                        &exec_session_key,
                        Some(workspace_dir.display().to_string()),
                    )
                {
                    break Some(taken);
                }
            }
            if wait_started.elapsed() >= wait_budget {
                finish_failed_run(
                        &mut run,
                        format!(
                            "manager session '{}' remained busy for {}s; skipped scheduled wakeup without interrupting user turn",
                            exec_session_key,
                            wait_budget.as_secs()
                        ),
                    );
                return run;
            }
            tokio::time::sleep(Duration::from_millis(MANAGER_SCHEDULE_BUSY_POLL_MS)).await;
        }
    } else {
        None
    };

    let mut settings = effective.settings.clone();
    if let Some(model) = manager_task
        .model
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        settings.adapter_config.model = Some(model.to_string());
    }
    if let Some(effort) = manager_task
        .reasoning_effort
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        settings.adapter_config.reasoning_effort = Some(effort.to_string());
    }

    let mut request = run_request_from_settings(
        wakeup_prompt.clone(),
        Some(provider.id.clone()),
        Some(exec_session_key.clone()),
        &settings,
    );
    request.runner_id = Some(effective.runner_id.clone());
    request.work_dir = Some(workspace_dir.clone());
    let mut allow_dirs = vec![workspace_dir.display().to_string()];
    if let Some(target_dir) = default_target_dir.as_ref() {
        if target_dir.exists() {
            let text = target_dir.display().to_string();
            if !allow_dirs.contains(&text) {
                allow_dirs.push(text);
            }
        }
    }
    request.allow_work_dirs = allow_dirs;

    let mut synthetic_event = build_synthetic_schedule_event(
        &provider,
        &target,
        &canonical_manager_session,
        &schedule.id,
        &wakeup_prompt,
    );
    if codex {
        synthetic_event.source.user_id = None;
    }
    let client = service.provider_client(&provider);
    let use_persisted_state = match manager_task.session_mode {
        ManagerScheduleSessionMode::ManagerSession => true,
        ManagerScheduleSessionMode::IsolatedManager => !manager_task.reset_session_each_run,
    };
    let persisted_state = if use_persisted_state {
        crate::im_gateway::session_state::load_session_state(
            &exec_session_key,
            &settings.adapter,
            Some(&effective.runner_id),
        )
    } else {
        None
    };

    let include_first_turn_instructions = match manager_task.session_mode {
        ManagerScheduleSessionMode::ManagerSession => held_session
            .as_ref()
            .is_none_or(|session| session.user_turn_count() == 0),
        ManagerScheduleSessionMode::IsolatedManager => {
            manager_task.reset_session_each_run || persisted_state.is_none()
        }
    };
    if let Some(state) = persisted_state.as_ref() {
        apply_external_cli_session_overrides_to_run_request(&mut request, Some(state));
        let metadata = crate::im_gateway::session_state::metadata_from_state(state);
        apply_external_cli_resume_metadata(&mut request, &metadata);
    } else if manager_task.session_mode == ManagerScheduleSessionMode::IsolatedManager
        && !manager_task.reset_session_each_run
    {
        if let Some(conv_ref) = manager_task.conversation_ref.as_ref() {
            if conv_ref.adapter == settings.adapter {
                if let Some(thread_id) = conv_ref
                    .thread_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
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
    }
    let mgr_ctx = super::render_manager_runtime_context_for_source(
        &service.data_dir,
        service.proxy_port,
        &service.manager_store,
        &provider,
        &canonical_manager_session,
        Some((target.receive_id_type.as_str(), target.receive_id.as_str())),
        None,
        None,
        default_target_dir.as_deref(),
        None,
        canonical_manager_session.contains(":group:"),
        managed_instructions::mode(&request),
    );
    let outbound_context = build_im_agent_outbound_context_for_request(
        &client,
        &provider,
        &synthetic_event,
        mgr_ctx.as_deref(),
        Some(&mut request),
    );

    request.instructions = if managed_instructions::manager(&request) {
        Some(managed_instructions::compose_manager(
            &mut request,
            &provider_agent_config,
            settings.instructions.as_deref(),
            outbound_context,
            managed_instructions::Source::Scheduler,
        ))
    } else {
        compose_external_cli_message_instructions_with_channel_context(
            include_first_turn_instructions,
            provider_agent_config.base_instructions.as_deref(),
            provider_agent_config.developer_instructions.as_deref(),
            provider_agent_config.user_instructions.as_deref(),
            settings.instructions.as_deref(),
            Some(&outbound_context),
        )
    };

    crate::im_gateway::external_cli::set_external_cli_queue_priority(
        &mut request,
        crate::im_gateway::external_cli::ExternalCliQueuePriority::Background,
    );
    crate::im_gateway::external_cli::set_external_cli_chat_max_concurrency(
        &mut request,
        provider.configured_chat_max_concurrency(),
    );

    let runtime = ExternalCliRuntime::new(default_runs_root());
    let timeout = Duration::from_millis(schedule.timeout_ms.max(5_000));
    let enforcement =
        super::codex_turn::enforce(service, &provider, &synthetic_event, &mut request);
    let handler = enforcement
        .as_ref()
        .and_then(|guard| guard.app_server_approval_handler.clone());
    let exec_result = tokio::time::timeout(
        timeout,
        runtime.run_with_progress_and_approval(request, None, handler),
    )
    .await;
    drop(enforcement);

    let ended = now_ms();
    run.ended_at = Some(ended);
    run.duration_ms = Some(ended.saturating_sub(run.started_at));

    match exec_result {
        Ok(Ok(result)) => {
            run.status = match result.status {
                ExternalCliRunStatus::Succeeded => TaskRunStatus::Success,
                ExternalCliRunStatus::TimedOut => TaskRunStatus::Timeout,
                ExternalCliRunStatus::Stopped => TaskRunStatus::Cancelled,
                ExternalCliRunStatus::Failed => TaskRunStatus::Failed,
            };
            run.exit_code = result.exit_code;
            let trimmed_response = result.response.trim().to_string();
            run.stdout_preview = Some(truncate_str(
                &trimmed_response,
                schedule.max_output_bytes.min(4096) as usize,
            ));
            run.agent_final_response = Some(trimmed_response.clone());
            if run.status != TaskRunStatus::Success {
                run.error = Some(format!(
                    "manager runner finished with status {:?}",
                    run.status
                ));
            }

            if let Some(session) = held_session.as_mut() {
                session
                    .history
                    .push(bifrost_agent::ChatMessage::user(&wakeup_prompt));
                if !trimmed_response.is_empty() {
                    session
                        .history
                        .push(bifrost_agent::ChatMessage::assistant(&trimmed_response));
                }
            }

            if use_persisted_state {
                let _ = crate::im_gateway::session_state::upsert_session_state(
                    &exec_session_key,
                    &settings.adapter,
                    Some(&effective.runner_id),
                    |state| {
                        state.work_dir = Some(workspace_dir.display().to_string());
                        state.latest_run_id = Some(result.run_id.clone());
                        if let Some(conv) = result.metadata.get("conversationId") {
                            state.external_conversation_id = Some(conv.clone());
                        }
                        if let Some(thread) = result.metadata.get("threadId") {
                            state.external_thread_id = Some(thread.clone());
                        }
                        state.last_user_message = Some(wakeup_prompt.clone());
                        if !trimmed_response.is_empty() {
                            state.last_response = Some(trimmed_response.clone());
                        }
                        state.status = Some(format!("{:?}", result.status).to_lowercase());
                    },
                );
                if manager_task.session_mode == ManagerScheduleSessionMode::IsolatedManager {
                    if let Some(conv_ref) =
                        schedule_conversation_ref_from_external_result(&settings.adapter, &result)
                    {
                        persist_manager_schedule_conversation_ref(service, &schedule.id, conv_ref);
                    }
                }
            }
        }
        Ok(Err(error)) => {
            finish_failed_run(&mut run, error);
        }
        Err(_) => {
            run.status = TaskRunStatus::Timeout;
            run.error = Some(format!("timeout after {}ms", schedule.timeout_ms));
        }
    }

    if let Some(mut session) = held_session {
        // Drain any inbound user messages queued while this scheduled wakeup held the Manager
        // session so user messages are never orphaned in `queue_manager`.
        if codex {
            super::codex_turn::drain_queued(
                service,
                &provider.id,
                &exec_session_key,
                &effective.runner_id,
                &effective.settings,
                &mut session,
            )
            .await;
        } else {
            while let Some(next_item) = service.queue_manager.pop_queue_item(&exec_session_key) {
                let mut follow_req = run_request_from_settings(
                    next_item.message.clone(),
                    Some(provider.id.clone()),
                    Some(exec_session_key.clone()),
                    &settings,
                );
                follow_req.runner_id = Some(effective.runner_id.clone());
                follow_req.work_dir = Some(workspace_dir.clone());
                follow_req.allow_work_dirs = vec![workspace_dir.display().to_string()];
                if let Some(state) = crate::im_gateway::session_state::load_session_state(
                    &exec_session_key,
                    &settings.adapter,
                    Some(&effective.runner_id),
                ) {
                    apply_external_cli_session_overrides_to_run_request(
                        &mut follow_req,
                        Some(&state),
                    );
                    let metadata = crate::im_gateway::session_state::metadata_from_state(&state);
                    apply_external_cli_resume_metadata(&mut follow_req, &metadata);
                }
                crate::im_gateway::external_cli::set_external_cli_queue_priority(
                    &mut follow_req,
                    crate::im_gateway::external_cli::ExternalCliQueuePriority::OwnerP2p,
                );
                crate::im_gateway::external_cli::set_external_cli_chat_max_concurrency(
                    &mut follow_req,
                    provider.configured_chat_max_concurrency(),
                );
                if let Ok(follow_res) = runtime.run_with_progress(follow_req, None).await {
                    let text = follow_res.response.trim().to_string();
                    session
                        .history
                        .push(bifrost_agent::ChatMessage::user(&next_item.message));
                    if !text.is_empty() {
                        session
                            .history
                            .push(bifrost_agent::ChatMessage::assistant(&text));
                        let _ = send_manager_schedule_bubble(
                            service,
                            schedule,
                            &text,
                            "manager_schedule_queued_followup",
                        )
                        .await;
                    }
                }
            }
        }
        service.agent_session_manager.return_session(session);
    }

    run
}

/// Deliver Manager schedule output using native Feishu `post` bubbles (or channel text),
/// honoring `delivery_mode` and the Codex-style `NO_ACTION` silence protocol.
pub(crate) async fn deliver_manager_schedule_result(
    service: &ImGatewayService,
    schedule: &ImSchedule,
    task_run: &mut ImTaskRun,
) {
    if task_run.delivery_status.as_deref() == Some(DELIVERY_STATUS_PREFLIGHT_NO_CHANGE) {
        let _ = service.run_store.update(task_run.clone());
        return;
    }

    let delivery_mode = schedule
        .manager
        .as_ref()
        .map(|m| m.delivery_mode)
        .unwrap_or(ManagerScheduleDeliveryMode::Auto);

    if delivery_mode == ManagerScheduleDeliveryMode::Silent {
        task_run.delivery_status = Some("silent_policy".to_string());
        let _ = service.run_store.update(task_run.clone());
        return;
    }

    if task_run.status == TaskRunStatus::Success
        && delivery_mode == ManagerScheduleDeliveryMode::OnFailureOnly
    {
        info!(
            schedule_id = %schedule.id,
            run_id = %task_run.run_id,
            "manager schedule succeeded under delivery=on_failure_only; suppressing IM notification"
        );
        task_run.delivery_status = Some(DELIVERY_STATUS_SILENT_ON_SUCCESS.to_string());
        let _ = service.run_store.update(task_run.clone());
        return;
    }

    let response = task_run
        .agent_final_response
        .as_deref()
        .unwrap_or("")
        .trim();

    if task_run.status == TaskRunStatus::Success
        && delivery_mode == ManagerScheduleDeliveryMode::Auto
        && is_no_action_response(response)
    {
        info!(
            schedule_id = %schedule.id,
            run_id = %task_run.run_id,
            "manager schedule completed with NO_ACTION; suppressing IM notification"
        );
        task_run.delivery_status = Some("silent_no_action".to_string());
        let _ = service.run_store.update(task_run.clone());
        return;
    }

    let message_text = if task_run.status == TaskRunStatus::Success {
        if response.is_empty() {
            format!("定时任务 **{}** 已执行完成。", schedule.name)
        } else {
            response.to_string()
        }
    } else {
        let err = task_run
            .error
            .as_deref()
            .unwrap_or("unknown execution error");
        format!(
            "⚠️ 定时任务 **{}** (`{}`) 执行失败（状态：`{:?}`）：\n{}",
            schedule.name, schedule.id, task_run.status, err
        )
    };

    let delivered =
        send_manager_schedule_bubble(service, schedule, &message_text, "manager_schedule").await;
    task_run.delivery_status = Some(delivered.to_owned());
    let _ = service.run_store.update(task_run.clone());
}

/// Send a one-time circuit-breaker alert when a schedule is auto-paused due to consecutive failures.
pub(crate) async fn send_schedule_auto_paused_alert(
    service: &ImGatewayService,
    schedule: &ImSchedule,
    reason: &str,
) {
    let text = format!(
        "🛑 **定时任务已自动熔断暂停**\n\n- 任务：**{}** (`{}`)\n- 原因：{}\n- 恢复方式：排查后使用 `bifrost agent schedule resume {}` 或在 WebUI Agent Manager 中一键恢复。",
        schedule.name, schedule.id, reason, schedule.id
    );
    let _ =
        send_manager_schedule_bubble(service, schedule, &text, "manager_schedule_circuit_breaker")
            .await;
}

async fn send_manager_schedule_bubble(
    service: &ImGatewayService,
    schedule: &ImSchedule,
    text: &str,
    trigger_tag: &str,
) -> &'static str {
    let (target, provider) = resolve_schedule_message_target(service, schedule);
    let (Some(provider), Some(target)) = (provider, target) else {
        return "failed";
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

fn persist_manager_schedule_conversation_ref(
    service: &ImGatewayService,
    schedule_id: &str,
    conversation_ref: crate::im_gateway::types::ScheduleConversationRef,
) {
    let Some(mut latest) = service.schedule_store.get(schedule_id) else {
        return;
    };
    let Some(manager) = latest.manager.as_mut() else {
        return;
    };
    if manager.conversation_ref.as_ref() == Some(&conversation_ref) {
        return;
    }
    manager.conversation_ref = Some(conversation_ref);
    latest.updated_at = now_ms();
    if let Err(error) = service.schedule_store.update(latest) {
        warn!(
            schedule_id = %schedule_id,
            error = %error,
            "failed to persist manager schedule conversation reference"
        );
    }
}

pub(crate) fn resolve_canonical_manager_session_key(
    service: &ImGatewayService,
    provider: &ImProviderConfig,
    target: &ImTarget,
    manager_task: &ScheduleManagerTask,
) -> String {
    if let Some(explicit) = manager_task
        .parent_session_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty() && !service.manager_store.is_worker_session(value))
    {
        return explicit.to_string();
    }
    if target.receive_id_type == "open_id" {
        return format!("{}:{}", provider.id, target.receive_id);
    }
    let group_key =
        crate::im_gateway::group_context::build_group_session_key(&provider.id, &target.receive_id);
    if service
        .group_context_store
        .message_count(&provider.id, &target.receive_id)
        .unwrap_or(0)
        > 0
    {
        return group_key;
    }
    if let Some(owner) = provider
        .owner_open_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return format!("{}:{owner}", provider.id);
    }
    group_key
}

fn build_synthetic_schedule_event(
    provider: &ImProviderConfig,
    target: &ImTarget,
    canonical_session_key: &str,
    schedule_id: &str,
    prompt: &str,
) -> ImEvent {
    let is_group = canonical_session_key.contains(":group:");
    let chat_type = if is_group { "group" } else { "p2p" }.to_string();
    let user_id = if target.receive_id_type == "open_id" {
        Some(target.receive_id.clone())
    } else {
        provider.owner_open_id.clone()
    };
    ImEvent {
        event_id: format!("mgr-sched-{schedule_id}-{}", uuid_short()),
        provider_id: provider.id.clone(),
        provider_type: provider.provider_type,
        event_type: "manager.schedule".to_string(),
        source: ImEventSource {
            chat_id: Some(target.receive_id.clone()),
            chat_type: Some(chat_type),
            user_id,
            user_name: None,
            sender_type: Some("scheduler".to_string()),
            message_id: None,
        },
        message: Some(ImEventMessage {
            text: prompt.to_string(),
            raw_type: Some("text".to_string()),
            ..Default::default()
        }),
        received_at: now_ms(),
        raw_digest: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn format_manager_schedule_wakeup_prompt(
    schedule: &ImSchedule,
    manager_task: &ScheduleManagerTask,
    trigger_source: TriggerSource,
    misfired: bool,
    scheduled_for_at: Option<u64>,
    fired_at: u64,
    preflight_output: Option<&str>,
    codex: bool,
) -> String {
    let mut lines = vec![
        "[Bifrost Manager Scheduled Wakeup]".to_string(),
        format!("Schedule ID: {}", schedule.id),
        format!("Schedule Name: {}", schedule.name),
        format!("Trigger Source: {:?}", trigger_source),
        format!("Session Mode: {}", manager_task.session_mode.as_str()),
        format!("Delivery Mode: {}", manager_task.delivery_mode.as_str()),
        format!("Run Number: {}", schedule.run_count.saturating_add(1)),
    ];
    if let Some(max_runs) = schedule.max_runs {
        lines.push(format!("Max Runs: {max_runs}"));
    }
    if let Some(scheduled) = scheduled_for_at {
        lines.push(format!("Scheduled For (ms): {scheduled}"));
    }
    lines.push(format!("Actual Wakeup (ms): {fired_at}"));
    if misfired {
        lines.push(
            "Misfire Notice: This run was delayed after sleep/downtime and coalesced into a single catch-up execution."
                .to_string(),
        );
    }
    if schedule.consecutive_failures > 0 {
        lines.push(format!(
            "Previous Consecutive Failures: {}",
            schedule.consecutive_failures
        ));
    }
    if codex {
        lines.push(
            match manager_task.delivery_mode {
                ManagerScheduleDeliveryMode::Auto => {
                    "Reply exactly NO_ACTION when no attention is needed."
                }
                ManagerScheduleDeliveryMode::Always => "Give a concise update.",
                ManagerScheduleDeliveryMode::OnFailureOnly => {
                    "History only. Gateway notifies on failure."
                }
                ManagerScheduleDeliveryMode::Silent => "History only. Do not post.",
            }
            .into(),
        );
        if let Some(output) = preflight_output {
            lines.push(format!("Preflight data: {}", serde_json::json!(output)));
        }
        lines.push(format!("Task: {}", manager_task.prompt.trim()));
        return lines.join("\n");
    }
    lines.extend([
        "Operating Guidelines for Scheduled Wakeup:".to_string(),
        "- Handle lightweight checks directly; delegate heavy coding, builds, or multi-step investigations asynchronously via `bifrost agent spawn` so this turn finishes cleanly.".to_string(),
        match manager_task.delivery_mode {
            ManagerScheduleDeliveryMode::Auto => {
                "- Delivery policy is `auto`: if everything is normal and nothing requires user attention, reply with exact `NO_ACTION` to stay silent. Otherwise write a concise Markdown summary (Bifrost delivers your final reply automatically — do not duplicate it via `bifrost im send`).".to_string()
            }
            ManagerScheduleDeliveryMode::Always => {
                "- Delivery policy is `always`: write a concise, actionable Markdown update for the user (delivered automatically as your final reply).".to_string()
            }
            ManagerScheduleDeliveryMode::OnFailureOnly => {
                "- Delivery policy is `on_failure_only`: your normal final reply is recorded in schedule run history without posting to IM; notifications are only sent automatically if this run fails or times out.".to_string()
            }
            ManagerScheduleDeliveryMode::Silent => {
                "- Delivery policy is `silent`: your final reply is recorded only in schedule run history. Only call `bifrost im send` if you discover an urgent issue that explicitly warrants interrupting the user.".to_string()
            }
        },
    ]);
    if let Some(pf_output) = preflight_output
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        lines.push(
            "- A zero-token preflight check script already ran and produced actionable output below under `[Preflight Check Output]`. Consume it directly without re-running the check script unless fresh verification is explicitly required."
                .to_string(),
        );
        lines.push(String::new());
        lines.push("[Preflight Check Output]".to_string());
        lines.push(pf_output.to_string());
        lines.push(String::new());
        lines.push("[Scheduled Task Instructions]".to_string());
        lines.push(manager_task.prompt.trim().to_string());
        lines.push("[End Bifrost Manager Scheduled Wakeup]".to_string());
    } else {
        lines.extend([
            String::new(),
            "Scheduled Task Instructions:".to_string(),
            manager_task.prompt.trim().to_string(),
            "[End Bifrost Manager Scheduled Wakeup]".to_string(),
        ]);
    }
    lines.join("\n")
}
