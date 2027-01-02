use super::*;

// ---------------------------------------------------------------------------

pub(super) fn handle_history(
    req: &Request<Incoming>,
    service: &ImGatewayService,
    rest: &str,
) -> Response<BoxBody> {
    if req.method() != Method::GET {
        return method_not_allowed();
    }

    let rest = rest.trim_end_matches('/');
    match rest {
        "/events" | "/events/" => {
            let events = service.event_store.list();
            json_response(&events)
        }
        "/runs" | "/runs/" => {
            let runs = service.run_store.list();
            json_response(&runs)
        }
        _ => error_response(StatusCode::NOT_FOUND, "History endpoint not found"),
    }
}

pub(super) async fn handle_attachment(req: Request<Incoming>, rest: &str) -> Response<BoxBody> {
    if req.method() != Method::GET {
        return method_not_allowed();
    }

    let relative = rest.trim_start_matches('/');
    let relative = match urlencoding::decode(relative) {
        Ok(value) => value.to_string(),
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "invalid attachment path"),
    };
    let Some(path) = resolve_attachment_path(&relative) else {
        return error_response(StatusCode::BAD_REQUEST, "invalid attachment path");
    };
    let bytes = match tokio::fs::read(&path).await {
        Ok(bytes) => bytes,
        Err(_) => return error_response(StatusCode::NOT_FOUND, "attachment not found"),
    };
    let content_type = mime_guess::from_path(&path)
        .first_or_octet_stream()
        .to_string();
    Response::builder()
        .status(StatusCode::OK)
        .header("Content-Type", content_type)
        .header("Cache-Control", "private, max-age=3600")
        .body(full_body(bytes))
        .unwrap()
}

fn resolve_attachment_path(relative: &str) -> Option<PathBuf> {
    let relative = Path::new(relative);
    if relative.is_absolute()
        || relative.components().any(|part| {
            matches!(
                part,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
    {
        return None;
    }
    Some(
        bifrost_agent::config::agent_home_dir()
            .join("im_gateway")
            .join("attachments")
            .join(relative),
    )
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

pub(super) async fn read_body_json<T: serde::de::DeserializeOwned>(
    req: Request<Incoming>,
) -> std::result::Result<T, Response<BoxBody>> {
    let body = req.collect().await.map_err(|e| {
        error_response(
            StatusCode::BAD_REQUEST,
            &format!("Failed to read request body: {e}"),
        )
    })?;
    serde_json::from_slice(&body.to_bytes()).map_err(|e| {
        error_response(
            StatusCode::BAD_REQUEST,
            &format!("Invalid request body: {e}"),
        )
    })
}

pub(super) async fn request_agent_stop(
    manager: &bifrost_agent::AgentSessionManager,
    session_key: &str,
) -> Result<bool, String> {
    request_agent_stop_with_runs_root(
        manager,
        session_key,
        crate::im_gateway::external_cli::default_runs_root(),
    )
    .await
}

pub(super) async fn request_agent_stop_with_runs_root(
    manager: &bifrost_agent::AgentSessionManager,
    session_key: &str,
    runs_root: impl AsRef<Path>,
) -> Result<bool, String> {
    let internal_stopped = manager.request_stop(session_key);
    let external_stopped =
        crate::im_gateway::external_cli::request_managed_session_stop(runs_root, session_key)
            .await?;
    Ok(internal_stopped || external_stopped)
}

pub(super) fn agent_stop_error_response(action: &str, error: &str) -> Response<BoxBody> {
    error_response(
        StatusCode::SERVICE_UNAVAILABLE,
        &format!("failed to stop active session before {action}: {error}"),
    )
}

/// Extract a path segment that appears before a known suffix.
/// E.g., `extract_segment_before("abc/status", "/status")` returns `Some("abc")`.
pub(super) fn extract_segment_before<'a>(path: &'a str, suffix: &str) -> Option<&'a str> {
    let without_trailing = path.trim_end_matches('/');
    if let Some(id) = without_trailing.strip_suffix(suffix) {
        if !id.is_empty() && !id.contains('/') {
            return Some(id);
        }
    }
    None
}

pub(super) fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis() as u64
}

pub(super) fn uuid_short() -> String {
    let id = uuid::Uuid::new_v4();
    id.to_string()[..8].to_string()
}

fn clean_device_name(value: &str) -> Option<String> {
    value
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
}

fn device_name_from_command(program: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(program)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()
        .and_then(|value| clean_device_name(&value))
}

fn macos_computer_name() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        device_name_from_command("scutil", &["--get", "ComputerName"])
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

pub(super) fn current_device_name() -> String {
    ["BIFROST_DEVICE_NAME", "COMPUTERNAME"]
        .into_iter()
        .find_map(|key| {
            std::env::var(key)
                .ok()
                .and_then(|value| clean_device_name(&value))
        })
        .or_else(macos_computer_name)
        .or_else(|| {
            std::env::var("HOSTNAME")
                .ok()
                .and_then(|value| clean_device_name(&value))
        })
        .or_else(|| device_name_from_command("hostname", &[]))
        .unwrap_or_else(|| "unknown".to_string())
}

fn online_notification_work_dir(provider: &ImProviderConfig) -> String {
    let configured = provider
        .agent_config
        .as_ref()
        .and_then(|config| config.work_dir.as_deref());
    bifrost_core::resolve_default_work_dir_opt(configured)
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OnlineNotificationAgentContext {
    pub(super) runner_type: String,
    pub(super) runner_id: Option<String>,
    pub(super) model: Option<String>,
    pub(super) model_provider: Option<String>,
    pub(super) model_reasoning_effort: Option<String>,
    pub(super) model_reasoning_summary: Option<String>,
    pub(super) session_key: String,
    pub(super) user_turn_count: u32,
}

pub(super) fn build_online_notification_agent_context(
    provider: &ImProviderConfig,
    base_agent_config: &crate::im_gateway::agent::ImAgentConfig,
    external_cli_config: &crate::im_gateway::external_cli::ExternalCliGatewayConfig,
    agent_session_manager: &bifrost_agent::AgentSessionManager,
) -> OnlineNotificationAgentContext {
    let effective_agent_config = effective_agent_config_for_provider(base_agent_config, provider);
    let runner_override = effective_agent_config
        .runner
        .as_ref()
        .and_then(|runner| runner.custom_runner_id());
    let (runner_type, runner_id, model_config) = {
        let external = crate::im_gateway::external_cli::effective_config_for_provider_and_runner(
            external_cli_config,
            Some(provider.id.as_str()),
            runner_override,
        );
        let model_config =
            crate::im_gateway::external_cli::resolve_external_cli_status_model_config(
                &external.settings.adapter,
                &external.settings.adapter_config,
            );
        (
            external.settings.adapter,
            Some(external.runner_id),
            Some(model_config),
        )
    };
    let session_key = build_session_key(&provider.id, provider.owner_open_id.as_deref());
    let user_turn_count = online_notification_user_turn_count(agent_session_manager, &session_key);

    OnlineNotificationAgentContext {
        runner_type,
        runner_id,
        model: model_config
            .as_ref()
            .and_then(|config| config.model.clone()),
        model_provider: model_config.as_ref().and_then(|config| {
            config
                .model_provider
                .clone()
                .or_else(|| config.model_source.clone())
        }),
        model_reasoning_effort: model_config
            .as_ref()
            .and_then(|config| config.reasoning_effort.clone()),
        model_reasoning_summary: model_config
            .as_ref()
            .and_then(|config| config.reasoning_summary.clone()),
        session_key,
        user_turn_count,
    }
}

fn online_notification_user_turn_count(
    agent_session_manager: &bifrost_agent::AgentSessionManager,
    session_key: &str,
) -> u32 {
    if let Some(detail) = agent_session_manager.get_session_detail(session_key) {
        return u32::try_from(detail.user_turn_count).unwrap_or(u32::MAX);
    }
    if let Some(active) = agent_session_manager.get_active_turn_status(session_key) {
        return u32::try_from(active.user_turn_count).unwrap_or(u32::MAX);
    }

    let data_dir = bifrost_agent::config::agent_home_dir();
    bifrost_agent::persistence::list_conversations(&data_dir, Some(session_key))
        .into_iter()
        .rev()
        .map(|path| bifrost_agent::persistence::scan_session_summary(&path).user_turns)
        .find(|count| *count > 0)
        .unwrap_or(0)
}

#[cfg(test)]
pub(super) fn build_online_notification_message_with_device_name(
    provider: &ImProviderConfig,
    device_name: &str,
) -> String {
    build_online_notification_message_with_context(provider, device_name, None)
}

pub(super) fn build_online_notification_message_with_context(
    provider: &ImProviderConfig,
    device_name: &str,
    agent_context: Option<&OnlineNotificationAgentContext>,
) -> String {
    let device_name = clean_device_name(device_name).unwrap_or_else(|| "unknown".to_string());
    let work_dir = online_notification_work_dir(provider);
    let runner_type = agent_context
        .map(|context| context.runner_type.as_str())
        .unwrap_or("external");
    let runner_id = agent_context
        .and_then(|context| context.runner_id.as_deref())
        .unwrap_or("N/A");
    let session_key = agent_context
        .map(|context| context.session_key.as_str())
        .unwrap_or("N/A");
    let model_text = agent_context
        .map(|context| {
            bifrost_agent::format_model_ref(
                context.model.as_deref(),
                context.model_provider.as_deref(),
            )
        })
        .unwrap_or_else(|| "N/A".to_string());
    let reasoning_effort_text = bifrost_agent::format_optional_status_text(
        agent_context.and_then(|context| context.model_reasoning_effort.as_deref()),
    );
    let reasoning_summary_text = bifrost_agent::format_optional_status_text(
        agent_context.and_then(|context| context.model_reasoning_summary.as_deref()),
    );
    let user_turn_count = agent_context
        .map(|context| context.user_turn_count)
        .unwrap_or(0);

    let mut message = format!(
        "**Bifrost is online**\n\n- **Provider**: {} (`{}`)\n- **Device**: {device_name}\n- **Workspace**: `{work_dir}`\n- **Runner Type**: `{runner_type}`\n- **Runner ID**: `{runner_id}`\n- **Model**: `{model_text}`\n- **Reasoning Effort**: `{reasoning_effort_text}`\n- **Reasoning Summary**: `{reasoning_summary_text}`\n- **Bound Session**: `{session_key}`\n- **Completed User Turns**: {user_turn_count}\n- **Status**: Ready",
        provider.display_name, provider.id
    );
    let runner_kind = agent_context
        .map(|context| ImHelpRunnerKind::from_runner_type(&context.runner_type))
        .unwrap_or_else(|| ImHelpRunnerKind::External {
            adapter: "codex".to_string(),
        });
    message.push_str("\n\n");
    message.push_str(&build_im_startup_help_for_runner(
        &runner_kind,
        provider.provider_type,
    ));
    message
}

pub(super) fn outbound_log_msg_type(
    provider: &ImProviderConfig,
    requested_msg_type: &str,
) -> String {
    if provider.provider_type == ImProviderType::Feishu && requested_msg_type == "text" {
        "interactive".to_string()
    } else {
        requested_msg_type.to_string()
    }
}

/// Build a Feishu Card 2.0 JSON for real-time plan progress display.
///
/// Used by the plan listener task: first call creates a new card via send_card,
/// subsequent calls update the same card via patch_card.
/// Shows detailed status if session exists, otherwise shows a "new session" placeholder.
#[rustfmt::skip] pub(super) fn build_im_status_text(detail: Option<&SessionDetail>, context: &bifrost_agent::StatusRuntimeContext, default_work_dir: Option<&str>, channel: &ImStatusChannelContext<'_>) -> String {
    match detail {
        Some(d) => {
            let real = d
                .total_tokens_used
                .map(bifrost_agent::format_status_metric_count)
                .unwrap_or_else(|| "N/A".to_string());
            let agent_type = d
                .agent_type
                .as_ref()
                .or(context.agent_type.as_ref())
                .map(String::as_str)
                .unwrap_or("External Runner Agent");
            let runner_type = d
                .runner_type
                .as_ref()
                .or(context.runner_type.as_ref())
                .map(String::as_str)
                .unwrap_or("external");
            let runner_id = d
                .runner_id
                .as_ref()
                .or(context.runner_id.as_ref())
                .map(String::as_str)
                .unwrap_or("N/A");
            let model_text = bifrost_agent::format_model_ref(d.model.as_ref().or(context.model.as_ref()).map(String::as_str), d.model_provider.as_ref().or(context.model_provider.as_ref()).map(String::as_str));
            let reasoning_effort_text = bifrost_agent::format_optional_status_text(d.model_reasoning_effort.as_ref().or(context.model_reasoning_effort.as_ref()).map(String::as_str));
            let reasoning_summary_text = bifrost_agent::format_optional_status_text(d.model_reasoning_summary.as_ref().or(context.model_reasoning_summary.as_ref()).map(String::as_str));
            let conversation_ref = bifrost_agent::format_conversation_ref(d.external_thread_id.as_ref().or(context.external_thread_id.as_ref()).map(String::as_str), d.external_conversation_id.as_ref().or(context.external_conversation_id.as_ref()).map(String::as_str));
            let goal_info = match (&d.goal_status, &d.goal_objective) {
                (Some(status), Some(objective)) => {
                    let obj_preview = truncate_str(objective, 80);
                    format!("\n- 目标状态: {status}\n- 目标: {obj_preview}")
                }
                _ => String::new(),
            };
            let work_dir = d.work_dir.as_deref().or(default_work_dir).unwrap_or("N/A");
            let context_management_text = bifrost_agent::format_context_management_status(d.message_count);
            let external_session_id = external_session_id(d.external_thread_id.as_deref().or(context.external_thread_id.as_deref()), d.external_conversation_id.as_deref().or(context.external_conversation_id.as_deref()));
            let overview = build_im_status_overview(channel, &ImStatusOverview { work_dir, runner_type, runner_id, model_text: &model_text, reasoning_effort_text: &reasoning_effort_text, reasoning_summary_text: &reasoning_summary_text, external_session_id, user_turn_count: d.user_turn_count, status: channel.status });
            format!("{overview}\n\n会话诊断:\n- Agent 类型: {}\n- Runner 类型: {}\n- Runner ID: {}\n- 模型: {}\n- 思考强度: {}\n- 思考摘要: {}\n- 外部会话: {}\n- 历史对话轮次: {}\n- 消息数: {}\n- 估算 token: ~{}\n- API 累计 token: {}\n- 显式压缩次数: {}\n- 上下文管理: {}\n- 历史版本: {}{}", agent_type, runner_type, runner_id, model_text, reasoning_effort_text, reasoning_summary_text, conversation_ref, d.user_turn_count, d.message_count, bifrost_agent::format_status_metric_count(d.estimated_tokens.into()), real, d.compaction_count, context_management_text, d.history_version, goal_info)
        }
        None => {
            let work_dir = default_work_dir.unwrap_or("N/A");
            let runner_type = context.runner_type.as_deref().unwrap_or("external");
            let runner_id = context.runner_id.as_deref().unwrap_or("N/A");
            let model_text = bifrost_agent::format_model_ref(context.model.as_deref(), context.model_provider.as_deref());
            let reasoning_effort_text = bifrost_agent::format_optional_status_text(context.model_reasoning_effort.as_deref());
            let reasoning_summary_text = bifrost_agent::format_optional_status_text(context.model_reasoning_summary.as_deref());
            let overview = build_im_status_overview(channel, &ImStatusOverview { work_dir, runner_type, runner_id, model_text: &model_text, reasoning_effort_text: &reasoning_effort_text, reasoning_summary_text: &reasoning_summary_text, external_session_id: external_session_id(context.external_thread_id.as_deref(), context.external_conversation_id.as_deref()), user_turn_count: 0, status: if channel.status == "Ready" { "Ready（新会话）" } else { channel.status } });
            overview + "\n\n会话诊断:\n- 消息数: 0\n- 上下文管理: 尚未创建本地会话历史\n\n提示: 发送消息即可开始对话。"
        } } }
#[rustfmt::skip] pub(super) struct ImStatusChannelContext<'a> { pub(super) provider: &'a ImProviderConfig, pub(super) device_name: &'a str, pub(super) session_key: &'a str, pub(super) queue_info: &'a str, pub(super) status: &'a str }
#[rustfmt::skip] pub(super) fn build_active_im_status_text(status: &bifrost_agent::ActiveTurnStatus, context: &bifrost_agent::StatusRuntimeContext, default_work_dir: Option<&str>, channel: &ImStatusChannelContext<'_>) -> String {
    let work_dir = status
        .work_dir
        .as_deref()
        .or(default_work_dir)
        .unwrap_or("N/A");
    let runner_type = status
        .runner_type
        .as_deref()
        .or(context.runner_type.as_deref())
        .unwrap_or("external");
    let runner_id = status
        .runner_id
        .as_deref()
        .or(context.runner_id.as_deref())
        .unwrap_or("N/A");
    let model_text = bifrost_agent::format_model_ref(status.model.as_deref().or(context.model.as_deref()), status.model_provider.as_deref().or(context.model_provider.as_deref()));
    let reasoning_effort_text = bifrost_agent::format_optional_status_text(status.model_reasoning_effort.as_deref().or(context.model_reasoning_effort.as_deref()));
    let reasoning_summary_text = bifrost_agent::format_optional_status_text(status.model_reasoning_summary.as_deref().or(context.model_reasoning_summary.as_deref()));
    let external_session_id = external_session_id(status.external_thread_id.as_deref().or(context.external_thread_id.as_deref()), status.external_conversation_id.as_deref().or(context.external_conversation_id.as_deref()));
    let overview = build_im_status_overview(channel, &ImStatusOverview { work_dir, runner_type, runner_id, model_text: &model_text, reasoning_effort_text: &reasoning_effort_text, reasoning_summary_text: &reasoning_summary_text, external_session_id, user_turn_count: status.user_turn_count, status: channel.status });
    let diagnostics = bifrost_agent::format_active_turn_status_text_with_context(status, context);
    format!("{overview}\n\n{diagnostics}")
}
#[rustfmt::skip] struct ImStatusOverview<'a> { work_dir: &'a str, runner_type: &'a str, runner_id: &'a str, model_text: &'a str, reasoning_effort_text: &'a str, reasoning_summary_text: &'a str, external_session_id: &'a str, user_turn_count: usize, status: &'a str }
#[rustfmt::skip] fn build_im_status_overview(channel: &ImStatusChannelContext<'_>, overview: &ImStatusOverview<'_>) -> String {
    format!("**Bifrost status**\n\n- **Provider**: {} (`{}`)\n- **Device**: {}\n- **Workspace**: `{}`\n- **Runner Type**: `{}`\n- **Runner ID**: `{}`\n- **Model**: `{}`\n- **Reasoning Effort**: `{}`\n- **Reasoning Summary**: `{}`\n- **Bound Session**: `{}`\n- **External Session ID**: `{}`\n- **Completed User Turns**: {}\n- **Queue**: {}\n- **Status**: {}", inline_status_value(&channel.provider.display_name), inline_status_value(&channel.provider.id), inline_status_value(channel.device_name), inline_status_value(overview.work_dir), inline_status_value(overview.runner_type), inline_status_value(overview.runner_id), inline_status_value(overview.model_text), inline_status_value(overview.reasoning_effort_text), inline_status_value(overview.reasoning_summary_text), inline_status_value(channel.session_key), inline_status_value(overview.external_session_id), overview.user_turn_count, channel.queue_info, overview.status)
}
#[rustfmt::skip] fn external_session_id<'a>(external_thread_id: Option<&'a str>, external_conversation_id: Option<&'a str>) -> &'a str {
    external_thread_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            external_conversation_id
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
        .unwrap_or("N/A")
}
fn inline_status_value(value: &str) -> String {
    let single_line = value.trim().replace(['\r', '\n'], " ");
    bifrost_core::text::truncate_chars_with_ellipsis(&single_line, 160).replace('`', "\\`")
}
#[rustfmt::skip] pub(super) fn resolve_im_status_runtime_context(agent_config: &crate::im_gateway::agent::ImAgentConfig, external_cli_config: &crate::im_gateway::external_cli::ExternalCliGatewayConfig, provider_id: &str, session_key: &str, runner_id_override: Option<&str>) -> bifrost_agent::StatusRuntimeContext {
    let configured_runner_id = runner_id_override.or_else(|| agent_config.runner.as_ref().and_then(|runner| runner.custom_runner_id()));
    let effective = crate::im_gateway::external_cli::effective_config_for_provider_and_runner(external_cli_config, Some(provider_id), configured_runner_id);
    let mut model_config = crate::im_gateway::external_cli::resolve_external_cli_status_model_config(&effective.settings.adapter, &effective.settings.adapter_config);
    let state = crate::im_gateway::session_state::load_session_state(session_key, &effective.settings.adapter, Some(&effective.runner_id));
    if let Some(state) = state.as_ref() {
        if let Some(model) = state.model_override.as_deref().map(str::trim).filter(|value| !value.is_empty()) {
            model_config.model = Some(model.to_string());
            model_config.model_provider = state.model_override_source.clone();
        }
        if let Some(effort) = state.reasoning_effort_override.as_deref().map(str::trim).filter(|value| !value.is_empty()) {
            model_config.reasoning_effort = Some(effort.to_string());
        }
    }
    bifrost_agent::StatusRuntimeContext { agent_type: Some("External Runner Agent".to_string()), runner_type: Some(effective.settings.adapter), runner_id: Some(effective.runner_id), model: model_config.model, model_provider: model_config.model_provider.or(model_config.model_source), model_reasoning_effort: model_config.reasoning_effort, model_reasoning_summary: model_config.reasoning_summary, external_conversation_id: state.as_ref().and_then(|state| state.external_conversation_id.clone()), external_thread_id: state.and_then(|state| state.external_thread_id) }
}

pub(super) fn resolve_im_status_runtime_context_for_provider(
    agent_config: &crate::im_gateway::agent::ImAgentConfig,
    external_cli_config: &crate::im_gateway::external_cli::ExternalCliGatewayConfig,
    provider: &ImProviderConfig,
    session_key: &str,
    runner_id_override: Option<&str>,
) -> bifrost_agent::StatusRuntimeContext {
    let configured_runner_id = runner_id_override.or_else(|| {
        agent_config
            .runner
            .as_ref()
            .and_then(|runner| runner.custom_runner_id())
    });
    let effective = crate::im_gateway::external_cli::effective_config_for_provider_and_runner(
        external_cli_config,
        Some(provider.id.as_str()),
        configured_runner_id,
    );
    let mut model_config =
        crate::im_gateway::external_cli::resolve_external_cli_status_model_config(
            &effective.settings.adapter,
            &effective.settings.adapter_config,
        );
    let own_state = crate::im_gateway::session_state::load_session_state(
        session_key,
        &effective.settings.adapter,
        Some(&effective.runner_id),
    );
    let override_state = load_effective_session_override_state(
        provider,
        session_key,
        &effective.settings.adapter,
        Some(&effective.runner_id),
    );
    if let Some(state) = override_state.as_ref() {
        if let Some(model) = state
            .model_override
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            model_config.model = Some(model.to_string());
            model_config.model_provider = state.model_override_source.clone();
        }
        if let Some(effort) = state
            .reasoning_effort_override
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            model_config.reasoning_effort = Some(effort.to_string());
        }
    }
    bifrost_agent::StatusRuntimeContext {
        agent_type: Some("External Runner Agent".to_string()),
        runner_type: Some(effective.settings.adapter),
        runner_id: Some(effective.runner_id),
        model: model_config.model,
        model_provider: model_config.model_provider.or(model_config.model_source),
        model_reasoning_effort: model_config.reasoning_effort,
        model_reasoning_summary: model_config.reasoning_summary,
        external_conversation_id: own_state
            .as_ref()
            .and_then(|state| state.external_conversation_id.clone()),
        external_thread_id: own_state.and_then(|state| state.external_thread_id),
    }
}

pub(super) fn status_context_from_agent_runner(
    runner: Option<&bifrost_agent::AgentRunnerMode>,
) -> bifrost_agent::StatusRuntimeContext {
    match runner {
        Some(bifrost_agent::AgentRunnerMode::Custom(runner_id)) => {
            status_context_from_external_runner(runner_id, runner_id)
        }
        _ => status_context_from_external_runner("Codex", "codex"),
    }
}

pub(super) fn status_context_from_agent_config(
    config: &bifrost_agent::config::AgentConfig,
) -> bifrost_agent::StatusRuntimeContext {
    let mut context = status_context_from_agent_runner(config.runner.as_ref());
    context.model = config.model.clone();
    context.model_provider = config.model_provider.clone();
    context.model_reasoning_effort = config.model_reasoning_effort.clone();
    context.model_reasoning_summary = config.model_reasoning_summary.clone();
    context
}

pub(super) fn status_context_from_external_runner(
    runner_id: &str,
    adapter: &str,
) -> bifrost_agent::StatusRuntimeContext {
    bifrost_agent::StatusRuntimeContext {
        agent_type: Some("External Runner Agent".to_string()),
        runner_type: Some(adapter.to_string()),
        runner_id: Some(runner_id.to_string()),
        model: None,
        model_provider: None,
        model_reasoning_effort: None,
        model_reasoning_summary: None,
        external_conversation_id: None,
        external_thread_id: None,
    }
}

pub(super) fn truncate_str(s: &str, max_len: usize) -> String {
    if s.len() <= max_len {
        s.to_string()
    } else {
        let truncated: String = s.chars().take(max_len).collect();
        format!("{}...", truncated)
    }
}

/// Extract a diagnostic screenshot path from an error string.
///
/// The send layer appends `\n[diagnostic_screenshot:/path/to/file.png]` to errors
/// when a screenshot was captured. This function splits the marker out and returns
/// the clean error string plus an optional PathBuf.
pub(super) fn extract_diagnostic_screenshot_path(error: &str) -> (String, Option<PathBuf>) {
    const MARKER: &str = "[diagnostic_screenshot:";
    if let Some(idx) = error.find(MARKER) {
        let before = error[..idx].trim_end().to_string();
        let after = &error[idx + MARKER.len()..];
        let path_str = after.trim_end_matches(']').trim();
        if path_str.is_empty() {
            (before, None)
        } else {
            (before, Some(PathBuf::from(path_str)))
        }
    } else {
        (error.to_string(), None)
    }
}

/// Parse URL query string into key-value pairs.
pub(super) fn parse_query_params(query: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let mut parts = pair.splitn(2, '=');
        let key = parts.next().unwrap_or("").to_string();
        let val = parts.next().unwrap_or("").to_string();
        if !key.is_empty() {
            map.insert(key, val);
        }
    }
    map
}

pub(super) fn build_content_preview(msg_type: &str, content: &serde_json::Value) -> Option<String> {
    match msg_type {
        "text" => {
            let text = content.as_str().unwrap_or_default();
            Some(truncate_str(text, 200))
        }
        "interactive" => {
            // Try to extract header title from card JSON
            let title = content
                .get("header")
                .and_then(|h| h.get("title"))
                .and_then(|t| t.get("content"))
                .and_then(|c| c.as_str())
                .unwrap_or("[card]");
            Some(truncate_str(title, 200))
        }
        "image" => content
            .get("image_key")
            .and_then(|value| value.as_str())
            .map(|image_key| truncate_str(&format!("[image:{image_key}]"), 200))
            .or_else(|| Some("[image]".to_string())),
        _ => Some(format!("[{}]", msg_type)),
    }
}

/// Sanitize provider config for API response: never expose secret_ref in plaintext.
pub(super) fn sanitize_provider(provider: &ImProviderConfig) -> serde_json::Value {
    serde_json::json!({
        "id": provider.id,
        "provider_type": provider.provider_type,
        "display_name": provider.display_name,
        "enabled": provider.enabled,
        "base_url": provider.base_url,
        "app_id": provider.app_id,
        "secret_configured": provider.secret_ref.is_some(),
        "owner_open_id": provider.owner_open_id,
        "owner_auth_enabled": provider.owner_auth_enabled,
        "non_owner_dm_policy": provider.non_owner_dm_policy,
        "event_connection_enabled": provider.event_connection_enabled,
        "event_types": provider.event_types,
        "agent_config": provider.agent_config,
        "group_thread_auto_follow": provider.effective_group_thread_auto_follow(),
        "created_at": provider.created_at,
        "updated_at": provider.updated_at,
    })
}

pub(super) fn parse_provider_create_payload(
    mut payload: serde_json::Value,
) -> std::result::Result<ImProviderConfig, serde_json::Error> {
    let fallback_display_name = payload
        .get("id")
        .and_then(|v| v.as_str())
        .filter(|id| !id.trim().is_empty())
        .map(|id| id.to_string());
    let display_name_missing = payload
        .get("display_name")
        .and_then(|v| v.as_str())
        .is_none_or(|name| name.trim().is_empty());
    if display_name_missing {
        if let Some(display_name) = fallback_display_name {
            payload["display_name"] = serde_json::Value::String(display_name);
        }
    }
    if let Some(secret) = payload.get("app_secret").and_then(|v| v.as_str()) {
        if payload
            .get("secret_ref")
            .is_none_or(|existing| existing.is_null())
        {
            payload["secret_ref"] = serde_json::Value::String(secret.to_string());
        }
    }
    if let Some(obj) = payload.as_object_mut() {
        obj.remove("app_secret");
    }
    let mut config = serde_json::from_value(payload)?;
    normalize_provider_base_url(&mut config);
    Ok(config)
}

pub(super) fn validate_provider_patch(patch: &serde_json::Value) -> Result<(), String> {
    if let Some(value) = patch.get("non_owner_dm_policy") {
        if !value.is_null() {
            let Some(raw) = value.as_str() else {
                return Err(
                    "invalid non_owner_dm_policy: expected string ('deny', 'allow', or 'create_group')"
                        .to_string(),
                );
            };
            if crate::im_gateway::types::NonOwnerDmPolicy::parse(raw).is_none() {
                return Err(format!(
                    "invalid non_owner_dm_policy '{raw}': expected one of 'deny', 'allow', 'create_group'"
                ));
            }
        }
    }
    if let Some(agent_config_obj) = patch.get("agent_config").and_then(|v| v.as_object()) {
        if let Some(mode_value) = agent_config_obj.get("mode") {
            if !mode_value.is_null() {
                let Some(raw) = mode_value.as_str() else {
                    return Err(
                        "invalid agent_config.mode: expected string ('manager' or 'direct')"
                            .to_string(),
                    );
                };
                if crate::im_gateway::types::ImProviderAgentMode::parse(raw).is_none() {
                    return Err(format!(
                        "invalid agent_config.mode '{raw}': expected 'manager' or 'direct'"
                    ));
                }
            }
        }
        if let Some(security_mode_value) = agent_config_obj.get("security_mode") {
            if !security_mode_value.is_null() {
                let Some(raw) = security_mode_value.as_str() else {
                    return Err(
                        "invalid agent_config.security_mode: expected string ('owner_manager', 'workspace_scoped', or 'strict_application')"
                            .to_string(),
                    );
                };
                if crate::im_gateway::types::ImProviderSecurityMode::parse(raw).is_none() {
                    return Err(format!(
                        "invalid agent_config.security_mode '{raw}': expected 'owner_manager', 'workspace_scoped', or 'strict_application'"
                    ));
                }
            }
        }
        if let Some(allowed_paths_value) = agent_config_obj.get("workspace_allowed_paths") {
            if !allowed_paths_value.is_null() {
                let Some(items) = allowed_paths_value.as_array() else {
                    return Err(
                        "invalid agent_config.workspace_allowed_paths: expected array of absolute path strings or null"
                            .to_string(),
                    );
                };
                let mut raw_paths = Vec::with_capacity(items.len());
                for item in items {
                    let Some(path_str) = item.as_str() else {
                        return Err(
                            "invalid agent_config.workspace_allowed_paths: every entry must be a string"
                                .to_string(),
                        );
                    };
                    raw_paths.push(path_str.to_string());
                }
                crate::im_gateway::types::normalize_workspace_allowed_paths(&raw_paths)?;
            }
        }
        if let Some(scope_value) = agent_config_obj.get("manager_session_scope") {
            if !scope_value.is_null() {
                let Some(raw) = scope_value.as_str() else {
                    return Err(
                        "invalid agent_config.manager_session_scope: expected string ('unified' or 'per_conversation')"
                            .to_string(),
                    );
                };
                if crate::im_gateway::types::ImProviderManagerSessionScope::parse(raw).is_none() {
                    return Err(format!(
                        "invalid agent_config.manager_session_scope '{raw}': expected 'unified' or 'per_conversation'"
                    ));
                }
            }
        }
    }
    Ok(())
}

pub(super) fn apply_provider_patch(provider: &mut ImProviderConfig, patch: &serde_json::Value) {
    if let Some(name) = patch.get("display_name").and_then(|v| v.as_str()) {
        provider.display_name = name.to_string();
    }
    if let Some(enabled) = patch.get("enabled").and_then(|v| v.as_bool()) {
        provider.enabled = enabled;
    }
    if let Some(url) = patch.get("base_url").and_then(|v| v.as_str()) {
        provider.base_url = Some(url.to_string());
    }
    if let Some(app_id) = patch.get("app_id").and_then(|v| v.as_str()) {
        provider.app_id = Some(app_id.to_string());
    }
    if let Some(secret) = patch.get("app_secret").and_then(|v| v.as_str()) {
        provider.secret_ref = Some(secret.to_string());
    }
    if let Some(conn) = patch
        .get("event_connection_enabled")
        .and_then(|v| v.as_bool())
    {
        provider.event_connection_enabled = conn;
    }
    if let Some(types) = patch.get("event_types").and_then(|v| v.as_array()) {
        provider.event_types = types
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect();
    }
    if let Some(owner) = patch.get("owner_open_id").and_then(|v| v.as_str()) {
        provider.owner_open_id = Some(owner.to_string());
    }
    if let Some(owner_auth_enabled) = patch.get("owner_auth_enabled").and_then(|v| v.as_bool()) {
        provider.owner_auth_enabled = owner_auth_enabled;
    }
    if let Some(policy_val) = patch.get("non_owner_dm_policy") {
        if policy_val.is_null() {
            provider.non_owner_dm_policy = crate::im_gateway::types::NonOwnerDmPolicy::default();
        } else if let Some(raw) = policy_val.as_str() {
            if let Some(parsed) = crate::im_gateway::types::NonOwnerDmPolicy::parse(raw) {
                provider.non_owner_dm_policy = parsed;
            }
        }
    }
    if let Some(agent_config_value) = patch.get("agent_config") {
        if agent_config_value.is_null() {
            provider.agent_config = None;
        } else if let Some(agent_config_obj) = agent_config_value.as_object() {
            let agent_config = provider
                .agent_config
                .get_or_insert_with(ImProviderAgentConfig::default);
            if let Some(mode_value) = agent_config_obj.get("mode") {
                if mode_value.is_null() {
                    agent_config.mode = None;
                } else if let Some(raw_mode) = mode_value.as_str() {
                    if let Some(parsed_mode) =
                        crate::im_gateway::types::ImProviderAgentMode::parse(raw_mode)
                    {
                        agent_config.mode = Some(parsed_mode);
                    }
                }
            }
            if let Some(security_mode_value) = agent_config_obj.get("security_mode") {
                if security_mode_value.is_null() {
                    agent_config.security_mode = None;
                } else if let Some(raw_security_mode) = security_mode_value.as_str() {
                    if let Some(parsed_security_mode) =
                        crate::im_gateway::types::ImProviderSecurityMode::parse(raw_security_mode)
                    {
                        agent_config.security_mode = Some(parsed_security_mode);
                    }
                }
            }
            if let Some(allowed_paths_value) = agent_config_obj.get("workspace_allowed_paths") {
                if allowed_paths_value.is_null() {
                    agent_config.workspace_allowed_paths = None;
                } else if let Some(items) = allowed_paths_value.as_array() {
                    let raw_paths: Vec<String> = items
                        .iter()
                        .filter_map(|v| v.as_str().map(ToString::to_string))
                        .collect();
                    if let Ok(normalized) =
                        crate::im_gateway::types::normalize_workspace_allowed_paths(&raw_paths)
                    {
                        agent_config.workspace_allowed_paths = normalized;
                    }
                }
            }
            if let Some(scope_value) = agent_config_obj.get("manager_session_scope") {
                if scope_value.is_null() {
                    agent_config.manager_session_scope = None;
                } else if let Some(raw_scope) = scope_value.as_str() {
                    if let Some(parsed_scope) =
                        crate::im_gateway::types::ImProviderManagerSessionScope::parse(raw_scope)
                    {
                        agent_config.manager_session_scope = Some(parsed_scope);
                    }
                }
            }
            apply_provider_agent_config_string(
                &mut agent_config.manager_workspace,
                agent_config_obj.get("manager_workspace"),
            );
            if let Some(concurrency_value) = agent_config_obj.get("manager_max_concurrency") {
                if concurrency_value.is_null() {
                    agent_config.manager_max_concurrency = None;
                } else if let Some(value) = concurrency_value.as_u64() {
                    let clamped = (value as usize).clamp(
                        crate::im_gateway::types::MIN_MANAGER_MAX_CONCURRENCY,
                        crate::im_gateway::types::MAX_MANAGER_MAX_CONCURRENCY,
                    );
                    agent_config.manager_max_concurrency = Some(clamped);
                }
            }
            if let Some(chat_concurrency_value) = agent_config_obj.get("chat_max_concurrency") {
                if chat_concurrency_value.is_null() {
                    agent_config.chat_max_concurrency = None;
                } else if let Some(value) = chat_concurrency_value.as_u64() {
                    let clamped = (value as usize).clamp(
                        crate::im_gateway::types::MIN_CHAT_MAX_CONCURRENCY,
                        crate::im_gateway::types::MAX_CHAT_MAX_CONCURRENCY,
                    );
                    agent_config.chat_max_concurrency = Some(clamped);
                }
            }
            if let Some(show_card_value) = agent_config_obj.get("manager_show_worker_progress_card")
            {
                if show_card_value.is_null() {
                    agent_config.manager_show_worker_progress_card = None;
                } else if let Some(value) = show_card_value.as_bool() {
                    agent_config.manager_show_worker_progress_card = Some(value);
                }
            }
            if let Some(group_thread_value) = agent_config_obj.get("group_reply_in_thread") {
                if group_thread_value.is_null() {
                    agent_config.group_reply_in_thread = None;
                } else if let Some(value) = group_thread_value.as_bool() {
                    agent_config.group_reply_in_thread = Some(value);
                }
            }
            if let Some(runner_value) = agent_config_obj.get("runner") {
                if runner_value.is_null() {
                    agent_config.runner = None;
                } else if let Ok(runner) =
                    serde_json::from_value::<bifrost_agent::AgentRunnerMode>(runner_value.clone())
                {
                    agent_config.runner = Some(runner);
                }
            }
            if let Some(work_dir_value) = agent_config_obj.get("work_dir") {
                if work_dir_value.is_null() {
                    agent_config.work_dir = None;
                } else if let Some(work_dir) = work_dir_value.as_str() {
                    let work_dir = work_dir.trim();
                    agent_config.work_dir = (!work_dir.is_empty()).then(|| work_dir.to_string());
                }
            }
            apply_provider_agent_config_string(
                &mut agent_config.base_instructions,
                agent_config_obj.get("base_instructions"),
            );
            apply_provider_agent_config_string(
                &mut agent_config.developer_instructions,
                agent_config_obj.get("developer_instructions"),
            );
            apply_provider_agent_config_string(
                &mut agent_config.user_instructions,
                agent_config_obj.get("user_instructions"),
            );
        }
    }
    if let Some(auto_follow_value) = patch.get("group_thread_auto_follow") {
        apply_group_thread_auto_follow_patch(
            &mut provider.group_thread_auto_follow,
            auto_follow_value,
        );
    }
    normalize_provider_base_url(provider);
    normalize_provider_agent_config(provider);
    provider.updated_at = now_ms();
}

pub(super) fn persist_provider_agent_mode(
    provider_store: &Arc<ImProviderStore>,
    provider_id: &str,
    mode: crate::im_gateway::types::ImProviderAgentMode,
) -> Result<ImProviderConfig, String> {
    let Some(mut provider) = provider_store.get(provider_id) else {
        return Err(format!("provider '{provider_id}' not found"));
    };
    let agent_config = provider
        .agent_config
        .get_or_insert_with(ImProviderAgentConfig::default);
    agent_config.mode = Some(mode);
    normalize_provider_agent_config(&mut provider);
    provider.updated_at = now_ms();
    provider_store
        .update(provider.clone())
        .map_err(|error| error.to_string())?;
    Ok(provider)
}

pub(super) fn persist_provider_agent_work_dir(
    provider_store: &Arc<ImProviderStore>,
    provider_id: &str,
    work_dir: &str,
) {
    let work_dir = work_dir.trim();
    if work_dir.is_empty() {
        return;
    }

    let Some(mut provider) = provider_store.get(provider_id) else {
        warn!(
            provider_id = %provider_id,
            work_dir = %work_dir,
            "failed to persist switched work_dir because provider was not found"
        );
        return;
    };

    let agent_config = provider
        .agent_config
        .get_or_insert_with(ImProviderAgentConfig::default);
    if agent_config.work_dir.as_deref() == Some(work_dir) {
        return;
    }
    agent_config.work_dir = Some(work_dir.to_string());
    normalize_provider_agent_config(&mut provider);
    if let Err(error) = provider_store.update(provider) {
        warn!(
            provider_id = %provider_id,
            work_dir = %work_dir,
            error = %error,
            "failed to persist switched provider work_dir"
        );
    }
}

pub(super) fn persist_provider_agent_runner(
    provider_store: &Arc<ImProviderStore>,
    provider_id: &str,
    runner: bifrost_agent::AgentRunnerMode,
) {
    let Some(mut provider) = provider_store.get(provider_id) else {
        warn!(
            provider_id = %provider_id,
            runner = ?runner,
            "failed to persist switched runner because provider was not found"
        );
        return;
    };

    let agent_config = provider
        .agent_config
        .get_or_insert_with(ImProviderAgentConfig::default);
    if agent_config.runner.as_ref() == Some(&runner) {
        return;
    }
    agent_config.runner = Some(runner);
    normalize_provider_agent_config(&mut provider);
    if let Err(error) = provider_store.update(provider) {
        warn!(
            provider_id = %provider_id,
            error = %error,
            "failed to persist switched provider runner"
        );
    }
}

pub(super) fn apply_group_thread_auto_follow_patch(
    target: &mut Option<crate::im_gateway::types::GroupThreadAutoFollowConfig>,
    value: &serde_json::Value,
) {
    use crate::im_gateway::types::{
        GroupThreadAutoFollowConfig, GroupThreadAutoFollowPolicy, GroupThreadTriageMode,
    };

    if value.is_null() {
        *target = None;
        return;
    }
    let Some(obj) = value.as_object() else {
        return;
    };
    let cfg = target.get_or_insert_with(GroupThreadAutoFollowConfig::default);
    if let Some(policy_val) = obj.get("policy").or_else(|| obj.get("mode")) {
        if policy_val.is_null() {
            cfg.policy = GroupThreadAutoFollowPolicy::default();
        } else if let Some(parsed) = policy_val
            .as_str()
            .and_then(GroupThreadAutoFollowPolicy::parse)
        {
            cfg.policy = parsed;
        }
    }
    if let Some(triage_val) = obj.get("triage_mode") {
        if triage_val.is_null() {
            cfg.triage_mode = GroupThreadTriageMode::default();
        } else if let Some(parsed) = triage_val.as_str().and_then(GroupThreadTriageMode::parse) {
            cfg.triage_mode = parsed;
        }
    }
    if let Some(debounce_val) = obj.get("debounce_ms") {
        if debounce_val.is_null() {
            cfg.debounce_ms = crate::im_gateway::types::DEFAULT_GROUP_THREAD_DEBOUNCE_MS;
        } else if let Some(ms) = debounce_val.as_u64() {
            cfg.debounce_ms = ms;
        }
    }
    if let Some(threshold_val) = obj.get("confidence_threshold") {
        if threshold_val.is_null() {
            cfg.confidence_threshold =
                crate::im_gateway::types::DEFAULT_GROUP_THREAD_CONFIDENCE_THRESHOLD;
        } else if let Some(val) = threshold_val.as_f64() {
            cfg.confidence_threshold = val;
        }
    }
    if let Some(ttl_val) = obj.get("idle_ttl_hours") {
        if ttl_val.is_null() {
            cfg.idle_ttl_hours = crate::im_gateway::types::DEFAULT_GROUP_THREAD_IDLE_TTL_HOURS;
        } else if let Some(hours) = ttl_val.as_u64() {
            cfg.idle_ttl_hours = hours;
        }
    }
    if let Some(relay_val) = obj.get("allow_non_owner_worker_relay") {
        if relay_val.is_null() {
            cfg.allow_non_owner_worker_relay = false;
        } else if let Some(allow) = relay_val.as_bool() {
            cfg.allow_non_owner_worker_relay = allow;
        }
    }
    cfg.normalize();
}

pub(super) fn normalize_provider_agent_config(provider: &mut ImProviderConfig) {
    if let Some(cfg) = provider.group_thread_auto_follow.as_mut() {
        cfg.normalize();
    }
    let Some(agent_config) = provider.agent_config.as_mut() else {
        return;
    };
    agent_config.workspace_allowed_paths = agent_config
        .workspace_allowed_paths
        .as_deref()
        .and_then(|paths| {
            let mut seen = std::collections::BTreeSet::new();
            let mut out = Vec::new();
            for raw in paths {
                if let Ok(clean) = crate::im_gateway::types::validate_workspace_allowed_path(raw) {
                    if seen.insert(clean.clone()) {
                        out.push(clean);
                    }
                }
            }
            (!out.is_empty()).then_some(out)
        });
    agent_config.manager_workspace = agent_config
        .manager_workspace
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .filter(|value| crate::im_gateway::validate_custom_manager_workspace(value).is_ok())
        .map(ToString::to_string);
    if let Some(concurrency) = agent_config.manager_max_concurrency {
        agent_config.manager_max_concurrency = Some(concurrency.clamp(
            crate::im_gateway::types::MIN_MANAGER_MAX_CONCURRENCY,
            crate::im_gateway::types::MAX_MANAGER_MAX_CONCURRENCY,
        ));
    }
    if let Some(concurrency) = agent_config.chat_max_concurrency {
        agent_config.chat_max_concurrency = Some(concurrency.clamp(
            crate::im_gateway::types::MIN_CHAT_MAX_CONCURRENCY,
            crate::im_gateway::types::MAX_CHAT_MAX_CONCURRENCY,
        ));
    }
    agent_config.work_dir = agent_config
        .work_dir
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);
    agent_config.base_instructions = agent_config
        .base_instructions
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);
    agent_config.developer_instructions = agent_config
        .developer_instructions
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);
    agent_config.user_instructions = agent_config
        .user_instructions
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);
    if agent_config.mode.is_none()
        && agent_config.security_mode.is_none()
        && agent_config.workspace_allowed_paths.is_none()
        && agent_config.manager_session_scope.is_none()
        && agent_config.manager_workspace.is_none()
        && agent_config.manager_max_concurrency.is_none()
        && agent_config.chat_max_concurrency.is_none()
        && agent_config.manager_show_worker_progress_card.is_none()
        && agent_config.group_reply_in_thread.is_none()
        && agent_config.work_dir.is_none()
        && agent_config.runner.is_none()
        && agent_config.base_instructions.is_none()
        && agent_config.developer_instructions.is_none()
        && agent_config.user_instructions.is_none()
        && agent_config.allow_non_self_recall.is_none()
    {
        provider.agent_config = None;
    }
}

pub(super) fn apply_provider_agent_config_string(
    target: &mut Option<String>,
    value: Option<&serde_json::Value>,
) {
    let Some(value) = value else {
        return;
    };
    if value.is_null() {
        *target = None;
        return;
    }
    if let Some(text) = value.as_str() {
        let text = text.trim();
        *target = (!text.is_empty()).then(|| text.to_string());
    }
}

pub(super) fn apply_target_patch(target: &mut ImTarget, patch: &serde_json::Value) {
    if let Some(name) = patch.get("display_name").and_then(|v| v.as_str()) {
        target.display_name = name.to_string();
    }
    if let Some(rid_type) = patch.get("receive_id_type").and_then(|v| v.as_str()) {
        target.receive_id_type = rid_type.to_string();
    }
    if let Some(rid) = patch.get("receive_id").and_then(|v| v.as_str()) {
        target.receive_id = rid.to_string();
    }
    if let Some(msg_type) = patch.get("default_msg_type").and_then(|v| v.as_str()) {
        target.default_msg_type = msg_type.to_string();
    }
    if let Some(enabled) = patch.get("enabled").and_then(|v| v.as_bool()) {
        target.enabled = enabled;
    }
    target.updated_at = now_ms();
}

pub(super) fn apply_route_patch(route: &mut ImRoute, patch: &serde_json::Value) {
    if let Some(name) = patch.get("name").and_then(|v| v.as_str()) {
        route.name = name.to_string();
    }
    if let Some(enabled) = patch.get("enabled").and_then(|v| v.as_bool()) {
        route.enabled = enabled;
    }
    if let Some(timeout) = patch.get("timeout_ms").and_then(|v| v.as_u64()) {
        route.timeout_ms = timeout;
    }
    if let Some(max_output) = patch.get("max_output_bytes").and_then(|v| v.as_u64()) {
        route.max_output_bytes = max_output;
    }
    if let Some(matcher) = patch.get("matcher") {
        if let Ok(m) = serde_json::from_value(matcher.clone()) {
            route.matcher = m;
        }
    }
    if let Some(action) = patch.get("action") {
        if let Ok(a) = serde_json::from_value(action.clone()) {
            route.action = a;
        }
    }
    if let Some(event_type) = patch.get("event_type") {
        if let Ok(et) = serde_json::from_value(event_type.clone()) {
            route.event_type = et;
        }
    }
    route.updated_at = now_ms();
}

pub(super) fn apply_schedule_patch(schedule: &mut ImSchedule, patch: &serde_json::Value) {
    if let Some(name) = patch.get("name").and_then(|v| v.as_str()) {
        schedule.name = name.to_string();
    }
    if let Some(enabled) = patch.get("enabled").and_then(|v| v.as_bool()) {
        schedule.enabled = enabled;
    }
    if let Some(channel) = patch.get("message_channel") {
        if channel.is_null() {
            schedule.message_channel = None;
        } else if let Ok(binding) = serde_json::from_value(channel.clone()) {
            schedule.message_channel = Some(binding);
        }
    }
    if let Some(timeout) = patch.get("timeout_ms").and_then(|v| v.as_u64()) {
        schedule.timeout_ms = timeout;
    }
    if let Some(max_output) = patch.get("max_output_bytes").and_then(|v| v.as_u64()) {
        schedule.max_output_bytes = max_output;
    }
    if let Some(trigger) = patch.get("trigger") {
        if let Ok(t) = serde_json::from_value(trigger.clone()) {
            schedule.trigger = t;
        }
    }
    if let Some(task_type) = patch.get("task_type") {
        if let Ok(t) = serde_json::from_value(task_type.clone()) {
            schedule.task_type = t;
        }
    }
    if let Some(script) = patch.get("script") {
        apply_schedule_script_patch(&mut schedule.script, script);
    } else if schedule.task_type == crate::im_gateway::types::ScheduleTaskType::Script {
        if let Some(delivery) = patch
            .get("delivery_mode")
            .or_else(|| patch.get("deliveryMode"))
        {
            if delivery.is_null() {
                schedule.script.delivery_mode = None;
            } else if let Ok(mode) = serde_json::from_value(delivery.clone()) {
                schedule.script.delivery_mode = Some(mode);
            }
        }
    }
    if let Some(agent) = patch.get("agent") {
        if agent.is_null() {
            schedule.agent = None;
        } else if let Some(existing_agent) = schedule.agent.as_mut() {
            apply_schedule_agent_patch(existing_agent, agent);
        } else if let Ok(a) = serde_json::from_value(agent.clone()) {
            schedule.agent = Some(a);
        }
    }
    if let Some(manager) = patch.get("manager") {
        if manager.is_null() {
            schedule.manager = None;
        } else if let Some(existing_manager) = schedule.manager.as_mut() {
            apply_schedule_manager_patch(existing_manager, manager);
        } else if let Ok(m) = serde_json::from_value(manager.clone()) {
            schedule.manager = Some(m);
        }
    } else if schedule.task_type == crate::im_gateway::types::ScheduleTaskType::Manager {
        if let Some(existing_manager) = schedule.manager.as_mut() {
            apply_schedule_manager_patch(existing_manager, patch);
        }
    }
    if let Some(concurrency) = patch
        .get("concurrency_policy")
        .or_else(|| patch.get("concurrencyPolicy"))
    {
        if let Ok(c) = serde_json::from_value(concurrency.clone()) {
            schedule.concurrency_policy = c;
        }
    }
    if let Some(misfire) = patch
        .get("misfire_policy")
        .or_else(|| patch.get("misfirePolicy"))
    {
        if misfire.is_null() {
            schedule.misfire_policy = None;
        } else if let Ok(m) = serde_json::from_value(misfire.clone()) {
            schedule.misfire_policy = Some(m);
        }
    }
    if let Some(grace) = patch
        .get("misfire_grace_ms")
        .or_else(|| patch.get("misfireGraceMs"))
    {
        if grace.is_null() {
            schedule.misfire_grace_ms = None;
        } else if let Some(v) = grace.as_u64() {
            schedule.misfire_grace_ms = Some(v);
        }
    }
    if let Some(max_runs) = patch.get("max_runs").or_else(|| patch.get("maxRuns")) {
        if max_runs.is_null() {
            schedule.max_runs = None;
        } else if let Some(v) = max_runs.as_u64() {
            schedule.max_runs = u32::try_from(v).ok();
        }
    }
    if let Some(expires) = patch.get("expires_at").or_else(|| patch.get("expiresAt")) {
        if expires.is_null() {
            schedule.expires_at = None;
        } else if let Some(v) = expires.as_u64() {
            schedule.expires_at = Some(v);
        }
    }
    if let Some(max_failures) = patch
        .get("max_consecutive_failures")
        .or_else(|| patch.get("maxConsecutiveFailures"))
    {
        if max_failures.is_null() {
            schedule.max_consecutive_failures = None;
        } else if let Some(v) = max_failures.as_u64() {
            schedule.max_consecutive_failures = u32::try_from(v).ok();
        }
    }
    if let Some(retry) = patch.get("retry") {
        if let Ok(r) = serde_json::from_value(retry.clone()) {
            schedule.retry = r;
        }
    }
    schedule.updated_at = now_ms();
}

fn apply_schedule_manager_patch(
    manager: &mut crate::im_gateway::manager_schedule_types::ScheduleManagerTask,
    patch: &serde_json::Value,
) {
    if let Some(prompt) = patch.get("prompt").and_then(|v| v.as_str()) {
        manager.prompt = prompt.to_string();
    }
    if let Some(v) = patch
        .get("parent_session_key")
        .or_else(|| patch.get("parentSessionKey"))
    {
        manager.parent_session_key = optional_string_patch(Some(v));
    }
    if let Some(mode) = patch
        .get("session_mode")
        .or_else(|| patch.get("sessionMode"))
    {
        if let Ok(m) = serde_json::from_value(mode.clone()) {
            manager.session_mode = m;
        }
    }
    if let Some(reset) = patch
        .get("reset_session_each_run")
        .or_else(|| patch.get("resetSessionEachRun"))
        .and_then(|v| v.as_bool())
    {
        manager.reset_session_each_run = reset;
    }
    if let Some(delivery) = patch
        .get("delivery_mode")
        .or_else(|| patch.get("deliveryMode"))
    {
        if let Ok(d) = serde_json::from_value(delivery.clone()) {
            manager.delivery_mode = d;
        }
    }
    if let Some(v) = patch.get("runner_id").or_else(|| patch.get("runnerId")) {
        manager.runner_id = optional_string_patch(Some(v));
    }
    if patch.get("model").is_some() {
        manager.model = optional_string_patch(patch.get("model"));
    }
    if let Some(v) = patch
        .get("reasoning_effort")
        .or_else(|| patch.get("reasoningEffort"))
        .or_else(|| patch.get("effort"))
    {
        manager.reasoning_effort = optional_string_patch(Some(v));
    }
    if let Some(v) = patch
        .get("work_dir")
        .or_else(|| patch.get("workDir"))
        .or_else(|| patch.get("cwd"))
    {
        manager.work_dir = optional_string_patch(Some(v));
    }
    if let Some(conv) = patch
        .get("conversation_ref")
        .or_else(|| patch.get("conversationRef"))
    {
        if conv.is_null() {
            manager.conversation_ref = None;
        } else if let Ok(r) = serde_json::from_value(conv.clone()) {
            manager.conversation_ref = Some(r);
        }
    }

    let clear_requested = patch
        .get("clear_check")
        .or_else(|| patch.get("clearCheck"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if clear_requested {
        manager.preflight = None;
    }

    if let Some(preflight) = patch.get("preflight") {
        if preflight.is_null() {
            manager.preflight = None;
        } else if let Ok(parsed) = serde_json::from_value::<
            crate::im_gateway::manager_schedule_types::SchedulePreflightCheck,
        >(preflight.clone())
        {
            manager.preflight = Some(parsed);
        }
    }

    let cmd_patch = patch.get("check_cmd").or_else(|| patch.get("checkCmd"));
    let file_patch = patch
        .get("check_script_file")
        .or_else(|| patch.get("checkScriptFile"));
    let cwd_patch = patch.get("check_cwd").or_else(|| patch.get("checkCwd"));
    let timeout_ms_patch = patch
        .get("check_timeout_ms")
        .or_else(|| patch.get("checkTimeoutMs"));
    let timeout_secs_patch = patch
        .get("check_timeout_secs")
        .or_else(|| patch.get("checkTimeoutSecs"));
    let max_output_patch = patch
        .get("check_max_output_bytes")
        .or_else(|| patch.get("checkMaxOutputBytes"));

    let has_non_empty_cmd = cmd_patch
        .and_then(|v| v.as_str())
        .is_some_and(|v| !v.trim().is_empty());
    let has_non_empty_file = file_patch
        .and_then(|v| v.as_str())
        .is_some_and(|v| !v.trim().is_empty());

    if let Some(cmd_val) = cmd_patch {
        if cmd_val.is_null() || cmd_val.as_str().is_some_and(|s| s.trim().is_empty()) {
            if let Some(pf) = manager.preflight.as_mut() {
                pf.script_text = None;
                if pf.is_empty() && !has_non_empty_file {
                    manager.preflight = None;
                }
            }
        } else if let Some(cmd) = cmd_val.as_str() {
            let pf = manager.preflight.get_or_insert_with(Default::default);
            pf.script_text = Some(cmd.to_string());
            if !has_non_empty_file {
                pf.script_file = None;
            }
        }
    }

    if let Some(file_val) = file_patch {
        if file_val.is_null() || file_val.as_str().is_some_and(|s| s.trim().is_empty()) {
            if let Some(pf) = manager.preflight.as_mut() {
                pf.script_file = None;
                if pf.is_empty() && !has_non_empty_cmd {
                    manager.preflight = None;
                }
            }
        } else if let Some(file) = file_val.as_str() {
            let pf = manager.preflight.get_or_insert_with(Default::default);
            pf.script_file = Some(file.to_string());
            if !has_non_empty_cmd {
                pf.script_text = None;
            }
        }
    }

    if let Some(cwd_val) = cwd_patch {
        if cwd_val.is_null() || cwd_val.as_str().is_some_and(|s| s.trim().is_empty()) {
            if let Some(pf) = manager.preflight.as_mut() {
                pf.cwd = None;
            }
        } else if let Some(cwd) = cwd_val.as_str() {
            let pf = manager.preflight.get_or_insert_with(Default::default);
            pf.cwd = Some(cwd.to_string());
        }
    }

    if let Some(ms_val) = timeout_ms_patch {
        if ms_val.is_null() {
            if let Some(pf) = manager.preflight.as_mut() {
                pf.timeout_ms = None;
            }
        } else if let Some(ms) = ms_val.as_u64() {
            let pf = manager.preflight.get_or_insert_with(Default::default);
            pf.timeout_ms = Some(ms);
        }
    } else if let Some(secs_val) = timeout_secs_patch {
        if secs_val.is_null() {
            if let Some(pf) = manager.preflight.as_mut() {
                pf.timeout_ms = None;
            }
        } else if let Some(secs) = secs_val.as_u64() {
            let pf = manager.preflight.get_or_insert_with(Default::default);
            pf.timeout_ms = Some(secs.saturating_mul(1_000));
        }
    }

    if let Some(max_val) = max_output_patch {
        if max_val.is_null() {
            if let Some(pf) = manager.preflight.as_mut() {
                pf.max_output_bytes = None;
            }
        } else if let Some(bytes) = max_val.as_u64() {
            let pf = manager.preflight.get_or_insert_with(Default::default);
            pf.max_output_bytes = Some(bytes);
        }
    }
}

fn apply_schedule_script_patch(
    script: &mut crate::im_gateway::types::TaskScript,
    patch: &serde_json::Value,
) {
    let Some(obj) = patch.as_object() else {
        return;
    };
    if let Some(v) = obj.get("script_text").or_else(|| obj.get("scriptText")) {
        script.script_text = optional_string_patch(Some(v));
    }
    if let Some(v) = obj.get("script_file").or_else(|| obj.get("scriptFile")) {
        script.script_file = optional_string_patch(Some(v));
    }
    if let Some(v) = obj.get("cwd") {
        script.cwd = optional_string_patch(Some(v));
    }
    if let Some(env_val) = obj.get("env") {
        if let Ok(env) = serde_json::from_value(env_val.clone()) {
            script.env = env;
        }
    }
    if let Some(delivery) = obj.get("delivery_mode").or_else(|| obj.get("deliveryMode")) {
        if delivery.is_null() {
            script.delivery_mode = None;
        } else if let Ok(mode) = serde_json::from_value(delivery.clone()) {
            script.delivery_mode = Some(mode);
        }
    }
}

fn apply_schedule_agent_patch(
    agent: &mut crate::im_gateway::types::ScheduleAgentTask,
    patch: &serde_json::Value,
) {
    if let Some(prompt) = patch.get("prompt").and_then(|v| v.as_str()) {
        agent.prompt = prompt.to_string();
    }
    if patch.get("runner_id").is_some() {
        agent.runner_id = optional_string_patch(patch.get("runner_id"));
    }
    if patch.get("initial_prompt").is_some() {
        agent.initial_prompt = optional_string_patch(patch.get("initial_prompt"));
    }
    if patch.get("session_key").is_some() {
        agent.session_key = optional_string_patch(patch.get("session_key"));
    }
    if patch.get("work_dir").is_some() {
        agent.work_dir = optional_string_patch(patch.get("work_dir"));
    }
    if patch.get("system_prompt").is_some() {
        agent.system_prompt = optional_string_patch(patch.get("system_prompt"));
    }
    if let Some(adapter_config) = patch.get("adapter_config") {
        if adapter_config.is_null() {
            agent.adapter_config = None;
        } else if let Ok(config) =
            merge_schedule_adapter_config_patch(agent.adapter_config.as_ref(), adapter_config)
        {
            agent.adapter_config = Some(config);
        }
    }
    if let Some(conversation_ref) = patch.get("conversation_ref") {
        if conversation_ref.is_null() {
            agent.conversation_ref = None;
        } else if let Ok(ref_value) = serde_json::from_value(conversation_ref.clone()) {
            agent.conversation_ref = Some(ref_value);
        }
    }
}

fn optional_string_patch(value: Option<&serde_json::Value>) -> Option<String> {
    value.and_then(|value| {
        if value.is_null() {
            None
        } else {
            value.as_str().map(ToString::to_string)
        }
    })
}

fn merge_schedule_adapter_config_patch(
    existing: Option<&crate::im_gateway::external_cli::ExternalCliAdapterConfig>,
    patch: &serde_json::Value,
) -> Result<crate::im_gateway::external_cli::ExternalCliAdapterConfig, serde_json::Error> {
    let mut merged = existing
        .map(serde_json::to_value)
        .transpose()?
        .unwrap_or_else(|| serde_json::json!({}));
    merge_json_object(&mut merged, patch);
    serde_json::from_value(merged)
}

fn merge_json_object(base: &mut serde_json::Value, patch: &serde_json::Value) {
    let Some(base_object) = base.as_object_mut() else {
        *base = serde_json::json!({});
        merge_json_object(base, patch);
        return;
    };
    let Some(patch_object) = patch.as_object() else {
        return;
    };
    for (key, value) in patch_object {
        base_object.insert(key.clone(), value.clone());
    }
}

pub(super) fn restore_session_from_persisted_history(
    session: &mut bifrost_agent::AgentSession,
    session_key: &str,
    adapter: &str,
    runner_id: Option<&str>,
    max_bytes: Option<usize>,
) -> Option<PathBuf> {
    if !session.history.is_empty() {
        return None;
    }

    let state =
        crate::im_gateway::session_state::load_session_state(session_key, adapter, runner_id)
            .or_else(|| {
                if runner_id.is_none() {
                    crate::im_gateway::session_state::load_latest_session_state(
                        session_key,
                        Some(adapter),
                        None,
                    )
                } else {
                    None
                }
            });
    let state_history_path = state
        .as_ref()
        .and_then(|state| state.history_path.as_deref())
        .map(PathBuf::from);
    let candidates = state_history_path
        .into_iter()
        .chain(latest_history_path_for_session(session_key))
        .collect::<Vec<_>>();

    for candidate in candidates {
        match restore_session_from_history_path(session, &candidate, session_key, max_bytes) {
            Ok(path) => {
                if let Some(state) = state.as_ref() {
                    session.remember_external_conversation_ref(
                        state.external_conversation_id.clone(),
                        state.external_thread_id.clone(),
                    );
                    if session.work_dir.is_none() {
                        session.work_dir = state.work_dir.clone();
                    }
                }
                return Some(path);
            }
            Err(error) => {
                warn!(
                    session_key = %session_key,
                    history_path = %candidate.display(),
                    error = %error,
                    "failed to restore persisted IM agent session history"
                );
            }
        }
    }
    None
}

pub(super) fn remember_session_state_from_agent_session(
    session: &bifrost_agent::AgentSession,
    adapter: &str,
    runner_id: Option<&str>,
) {
    let history_path = session
        .recorder
        .as_ref()
        .map(|recorder| recorder.file_path().display().to_string());
    if history_path.is_none()
        && session.external_conversation_id.is_none()
        && session.external_thread_id.is_none()
    {
        return;
    }
    if let Err(error) = crate::im_gateway::session_state::upsert_session_state(
        &session.session_key,
        adapter,
        runner_id,
        |state| {
            state.external_conversation_id = session.external_conversation_id.clone();
            state.external_thread_id = session.external_thread_id.clone();
            if let Some(history_path) = history_path.clone() {
                state.history_path = Some(history_path);
            }
            state.work_dir = session.work_dir.clone();
            state.title = session
                .title
                .clone()
                .or_else(|| latest_role_content(session, "user"));
            state.last_user_message = latest_role_content(session, "user");
            state.last_response = latest_role_content(session, "assistant");
            state.status = Some("ended".to_string());
        },
    ) {
        warn!(
            session_key = %session.session_key,
            adapter = %adapter,
            error = %error,
            "failed to persist IM agent session state"
        );
    }
}

fn latest_role_content(session: &bifrost_agent::AgentSession, role: &str) -> Option<String> {
    session
        .history
        .iter()
        .rev()
        .find(|message| message.role == role)
        .and_then(|message| message.content.as_deref())
        .map(str::trim)
        .filter(|content| !content.is_empty())
        .map(ToString::to_string)
}

pub(super) fn remember_session_state_values(
    session_key: &str,
    adapter: &str,
    runner_id: Option<&str>,
    external_conversation_id: Option<String>,
    external_thread_id: Option<String>,
    history_path: Option<String>,
    work_dir: Option<String>,
) {
    if history_path.is_none() && external_conversation_id.is_none() && external_thread_id.is_none()
    {
        return;
    }
    if let Err(error) = crate::im_gateway::session_state::upsert_session_state(
        session_key,
        adapter,
        runner_id,
        |state| {
            if external_conversation_id.is_some() {
                state.external_conversation_id = external_conversation_id;
            }
            if external_thread_id.is_some() {
                state.external_thread_id = external_thread_id;
            }
            if history_path.is_some() {
                state.history_path = history_path;
            }
            if work_dir.is_some() {
                state.work_dir = work_dir;
            }
        },
    ) {
        warn!(
            session_key = %session_key,
            adapter = %adapter,
            error = %error,
            "failed to persist IM agent session state values"
        );
    }
}

pub(super) fn clear_persisted_agent_session_state(
    session_key: &str,
    adapter: Option<&str>,
    runner_id: Option<&str>,
) {
    let removed_states = match crate::im_gateway::session_state::clear_session_state_scope(
        session_key,
        adapter,
        runner_id,
    ) {
        Ok(states) => states,
        Err(error) => {
            warn!(
                session_key = %session_key,
                adapter = ?adapter,
                runner_id = ?runner_id,
                error = %error,
                "failed to clear persisted IM agent session state"
            );
            Vec::new()
        }
    };
    match clear_persisted_session_histories(session_key, adapter, &removed_states) {
        Ok(removed) if removed > 0 => {
            info!(
                session_key = %session_key,
                adapter = ?adapter,
                runner_id = ?runner_id,
                removed,
                "cleared persisted IM agent session histories"
            );
        }
        Ok(_) => {}
        Err(error) => {
            warn!(
                session_key = %session_key,
                adapter = ?adapter,
                runner_id = ?runner_id,
                error = %error,
                "failed to clear persisted IM agent session histories"
            );
        }
    }
}

fn latest_history_path_for_session(session_key: &str) -> Option<PathBuf> {
    let data_dir = bifrost_agent::config::agent_home_dir();
    bifrost_agent::persistence::list_conversations(&data_dir, Some(session_key))
        .into_iter()
        .find(|path| {
            path == &bifrost_agent::persistence::canonical_conversation_path(&data_dir, session_key)
        })
}

fn clear_persisted_session_histories(
    session_key: &str,
    adapter: Option<&str>,
    removed_states: &[crate::im_gateway::session_state::ImAgentSessionState],
) -> Result<usize, String> {
    let session_key = session_key.trim();
    if session_key.is_empty() {
        return Ok(0);
    }
    let data_dir = bifrost_agent::config::agent_home_dir();
    let candidates: Vec<PathBuf> = if adapter.is_none() {
        bifrost_agent::persistence::list_conversations(&data_dir, Some(session_key))
    } else {
        removed_states
            .iter()
            .filter_map(|state| state.history_path.as_deref())
            .map(PathBuf::from)
            .collect()
    };
    let mut removed = 0;
    for candidate in candidates {
        let validated =
            match bifrost_agent::persistence::validate_conversation_path(&data_dir, &candidate) {
                Ok(path) => path,
                Err(error) => {
                    warn!(
                        session_key = %session_key,
                        history_path = %candidate.display(),
                        error = %error,
                        "skipping invalid persisted IM agent session history during clear"
                    );
                    continue;
                }
            };
        match std::fs::remove_file(&validated) {
            Ok(()) => removed += 1,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "remove session history {} failed: {error}",
                    validated.display()
                ));
            }
        }
    }
    Ok(removed)
}

pub(super) fn restore_session_from_history_path(
    session: &mut bifrost_agent::AgentSession,
    history_path: &Path,
    expected_session_key: &str,
    max_bytes: Option<usize>,
) -> Result<PathBuf, String> {
    let data_dir = bifrost_agent::config::agent_home_dir();
    let path = bifrost_agent::persistence::validate_conversation_path(&data_dir, history_path)?;
    let canonical =
        bifrost_agent::persistence::canonical_conversation_path(&data_dir, expected_session_key);
    let canonical = std::fs::canonicalize(&canonical).unwrap_or(canonical);
    if path != canonical {
        let _ = std::fs::remove_file(&path);
        return Err("history path does not use the canonical session_key layout".to_string());
    }
    let report = bifrost_agent::persistence::load_conversation_lossy(&path)?;
    if let Some(restored_key) = report.session_key.as_deref() {
        if restored_key != expected_session_key {
            return Err("history session_key does not match the requested session_key".to_string());
        }
    }
    if report.messages.is_empty() {
        return Err("history file does not contain restorable chat messages".to_string());
    }

    let summary = bifrost_agent::persistence::scan_session_summary(&path);
    session.history = report.messages;
    session.history_version = session.history_version.saturating_add(1);
    session.last_response_tokens = None;
    session.last_response_history_len = None;
    session.history_cleared = false;
    session.title = summary.title;
    if session.work_dir.is_none() {
        session.work_dir = summary.work_dir;
    }
    if !summary.source.is_empty() {
        session.source = summary.source;
    }
    match bifrost_agent::persistence::load_session_runtime_state(&path) {
        Ok(runtime_state) => {
            session.current_goal = runtime_state.current_goal;
            session.total_tokens_used = runtime_state.total_tokens_used;
            session.restore_token_snapshot(runtime_state.last_response_tokens);
            session.compaction_count = runtime_state.compaction_count;
            bifrost_agent::tools::goal::goal_runtime_apply(
                session,
                bifrost_agent::tools::goal::GoalRuntimeEvent::ThreadResumed,
            );
        }
        Err(error) => {
            warn!(history_path = %path.display(), error = %error, "restored IM agent history without runtime state");
            session.total_tokens_used = Some(summary.total_tokens);
            session.compaction_count = summary.compaction_count;
        }
    }
    if report.skipped_lines > 0 {
        warn!(
            history_path = %path.display(),
            skipped_lines = report.skipped_lines,
            "restored IM agent history with skipped JSONL lines"
        );
    }
    session.recorder = Some(ConversationRecorder::from_existing_file(
        path.clone(),
        max_bytes,
    ));
    Ok(path)
}

#[cfg(test)]
mod attachment_tests {
    use super::{
        latest_history_path_for_session, resolve_attachment_path,
        restore_session_from_history_path, status_context_from_agent_runner,
    };

    #[test]
    fn attachment_path_resolution_stays_inside_attachment_root() {
        assert!(resolve_attachment_path("chatgpt_web/run/image.png").is_some());
        assert!(resolve_attachment_path("../secret.png").is_none());
        assert!(resolve_attachment_path("/tmp/secret.png").is_none());
    }

    #[test]
    fn missing_runner_uses_codex_external_status_context() {
        let context = status_context_from_agent_runner(None);
        assert_eq!(context.runner_id.as_deref(), Some("Codex"));
        assert_eq!(context.runner_type.as_deref(), Some("codex"));
    }

    #[test]
    fn latest_history_path_returns_only_the_canonical_session_file() {
        let temp_dir = tempfile::tempdir().unwrap();
        let _guard = crate::handlers::im_gateway::tests::EnvGuard::set_data_dir(temp_dir.path());
        let data_dir = bifrost_agent::config::agent_home_dir();
        let mut recorder =
            bifrost_agent::persistence::ConversationRecorder::new(&data_dir, "canonical-latest");
        recorder
            .record_user_message("canonical-latest", "hello")
            .unwrap();
        let expected = recorder.file_path().to_path_buf();
        drop(recorder);

        assert_eq!(
            latest_history_path_for_session("canonical-latest"),
            Some(expected)
        );
    }

    #[test]
    fn restore_discards_a_noncanonical_history_path() {
        let temp_dir = tempfile::tempdir().unwrap();
        let _guard = crate::handlers::im_gateway::tests::EnvGuard::set_data_dir(temp_dir.path());
        let data_dir = bifrost_agent::config::agent_home_dir();
        let legacy = data_dir.join("sessions/2026/07/21/session-restore-legacy.jsonl");
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(
            &legacy,
            r#"{"timestamp":1,"event_type":"user_message","session_key":"restore-key","content":{"message":"old"}}
"#,
        )
        .unwrap();
        let mut session = bifrost_agent::AgentSession::new("restore-key");

        let error = restore_session_from_history_path(&mut session, &legacy, "restore-key", None)
            .unwrap_err();

        assert!(error.contains("canonical session_key layout"));
        assert!(!legacy.exists());
    }

    #[test]
    fn restore_accepts_the_canonical_history_path() {
        let temp_dir = tempfile::tempdir().unwrap();
        let _guard = crate::handlers::im_gateway::tests::EnvGuard::set_data_dir(temp_dir.path());
        let data_dir = bifrost_agent::config::agent_home_dir();
        let mut recorder =
            bifrost_agent::persistence::ConversationRecorder::new(&data_dir, "restore-canonical");
        recorder
            .record_user_message("restore-canonical", "question")
            .unwrap();
        recorder
            .record_assistant_message("restore-canonical", "answer")
            .unwrap();
        let path = recorder.file_path().to_path_buf();
        drop(recorder);
        let mut session = bifrost_agent::AgentSession::new("restore-canonical");

        let restored =
            restore_session_from_history_path(&mut session, &path, "restore-canonical", None)
                .unwrap();

        assert_eq!(restored, std::fs::canonicalize(path).unwrap());
        assert_eq!(session.history.len(), 2);
    }
}
