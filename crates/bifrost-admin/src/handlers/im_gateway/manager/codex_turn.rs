//! Runtime identity for managed Codex turns that bypass the inbound event loop.
use super::*;
use crate::im_gateway::external_cli::ExternalCliRunRequest;
use crate::im_gateway::queue_manager::QueueItemContext;

fn queued_event(
    provider: &ImProviderConfig,
    context: Option<&QueueItemContext>,
    message: &str,
) -> Option<ImEvent> {
    // Never let an incomplete queue record inherit the previous sender, chat or thread.
    let context = context?;
    context
        .user_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())?;
    context
        .chat_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())?;
    let base = ImEvent {
        event_id: context.event_id.clone(),
        provider_id: provider.id.clone(),
        provider_type: provider.provider_type,
        event_type: "message.receive".into(),
        source: Default::default(),
        message: Some(crate::im_gateway::types::ImEventMessage {
            text: message.to_owned(),
            ..Default::default()
        }),
        received_at: now_ms(),
        raw_digest: None,
    };
    Some(event_for_queue_item(&base, Some(context)))
}

/// Tightens an Owner runner request under `workspace_scoped` security mode so
/// the Manager (or Worker) can freely read/write its own workspace directory
/// while external paths remain constrained by `workspace-write` sandboxing and
/// the explicit `workspace_allowed_paths` allowlist.
///
/// Never loosens an existing `read-only` sandbox (e.g. non-owner turns).
pub(crate) fn apply_workspace_scoped_sandbox(
    provider: &ImProviderConfig,
    request: &mut ExternalCliRunRequest,
) {
    if !provider.is_workspace_scoped_mode() {
        return;
    }
    request.adapter_config.danger_full_access = Some(false);
    if request.adapter_config.sandbox.as_deref() != Some("read-only") {
        request.adapter_config.sandbox = Some("workspace-write".to_string());
    }
    for allowed in provider.effective_workspace_allowed_paths() {
        if !request
            .adapter_config
            .add_dirs
            .iter()
            .any(|existing| existing == &allowed)
        {
            request.adapter_config.add_dirs.push(allowed.clone());
        }
        if !request
            .allow_work_dirs
            .iter()
            .any(|existing| existing == &allowed)
        {
            request.allow_work_dirs.push(allowed);
        }
    }
}

pub(super) fn enforce(
    service: &ImGatewayService,
    provider: &ImProviderConfig,
    event: &ImEvent,
    request: &mut ExternalCliRunRequest,
) -> Option<owner_approval::NonOwnerTurnEnforcement> {
    let guard = if managed_instructions::enabled(request) {
        if let Some(session_key) = request.session_key.clone() {
            let guard = owner_approval::prepare_non_owner_turn_enforcement(
                request,
                &service.provider_client(provider),
                provider,
                event,
                &session_key,
                &service.message_log_store,
                &service.agent_session_manager,
                Some(&service.owner_approval_coordinator),
                service.proxy_port,
            );
            if guard.is_some() {
                // A resumed thread may have last run as Owner with full access.
                request.adapter_config.sandbox = Some("read-only".into());
            }
            guard
        } else {
            None
        }
    } else {
        None
    };
    if guard.is_none() {
        apply_workspace_scoped_sandbox(provider, request);
    }
    guard
}

// A message queued during either a callback or a schedule is a fresh user
// turn. Never send its response to the background job's destination.
pub(super) async fn drain_queued(
    service: &ImGatewayService,
    provider_id: &str,
    session_key: &str,
    runner_id: &str,
    settings: &crate::im_gateway::external_cli::ExternalCliAgentSettings,
    session: &mut bifrost_agent::session::AgentSession,
) {
    use crate::im_gateway::external_cli as cli;
    let runtime = ExternalCliRuntime::new(cli::default_runs_root());
    while let Some(item) = service.queue_manager.pop_queue_item(session_key) {
        let Some(provider) = service
            .provider_store
            .get(provider_id)
            .filter(|p| p.enabled && !super::super::security::restricted(p))
        else {
            break;
        };
        let turn = item
            .context
            .as_ref()
            .and_then(|ctx| ctx.group_turn_id.as_deref());
        let Some(event) = queued_event(&provider, item.context.as_ref(), &item.message) else {
            if let Some(id) = turn {
                let _ = service.group_context_store.release_turn(
                    id,
                    "missing sender or destination",
                    now_ms(),
                );
            }
            tracing::warn!(
                provider_id,
                "refusing queued turn with missing sender or destination"
            );
            continue;
        };
        let client = service.provider_client(&provider);
        let config =
            effective_agent_config_for_provider(&service.agent_config_store.load(), &provider);
        let allowed = should_inject_manager_runtime_context_with_store(
            &provider,
            &event,
            &service.group_context_store,
        ) && !crate::im_gateway::owner_auth::requires_owner_authorization_gate(
            &provider, &event,
        );
        let key = if allowed {
            session_key.to_owned()
        } else {
            format!("queued:{}", uuid_short())
        };
        let mut req = run_request_from_settings(
            &item.message,
            Some(provider.id.clone()),
            Some(key),
            settings,
        );
        req.runner_id = Some(runner_id.to_owned());
        req.images = external_cli_images_from_chat_images(item.images);
        req.files = item.files;
        let mut workspace = config.resolve_work_dir();
        let mut block = None;
        if allowed {
            let _ = service
                .manager_store
                .clear_pending_followups(provider_id, session_key);
            if let Some(state) = crate::im_gateway::session_state::load_session_state(
                session_key,
                &settings.adapter,
                Some(runner_id),
            ) {
                cli::apply_external_cli_session_overrides_to_run_request(&mut req, Some(&state));
                apply_external_cli_resume_metadata(
                    &mut req,
                    &crate::im_gateway::session_state::metadata_from_state(&state),
                );
            }
            let target = agent_reply_target_ref(&provider, &event);
            let thread = resolve_event_thread_reply_target(&provider, &event);
            let ctx = EventLoopManagerContext {
                data_dir: service.data_dir.clone(),
                proxy_port: service.proxy_port,
                manager_store: Arc::clone(&service.manager_store),
                service: None,
            };
            let priority = resolve_worker_anchor_for_event(Some(&ctx), provider_id, &event);
            block = render_manager_runtime_context_for_source(
                &service.data_dir,
                service.proxy_port,
                &service.manager_store,
                &provider,
                session_key,
                target
                    .as_ref()
                    .map(|t| (t.receive_id_type.as_str(), t.receive_id.as_str())),
                thread.map(|t| t.reply_to_message_id),
                thread.and_then(|t| t.existing_thread_id),
                config.work_dir.as_deref().map(Path::new),
                priority.as_ref().map(|(_, task)| task),
                event.source.chat_type.as_deref() == Some("group"),
                managed_instructions::mode(&req),
            );
            if let Ok(dir) = crate::im_gateway::manager_workspace::ensure_workspace_for_runner(
                &service.data_dir,
                &provider,
                true,
            ) {
                workspace = dir;
            }
        }
        req.allow_work_dirs = vec![workspace.display().to_string()];
        req.work_dir = Some(workspace.clone());
        let outbound = build_im_agent_outbound_context_for_request(
            &client,
            &provider,
            &event,
            block.as_deref(),
            Some(&mut req),
        );
        req.instructions = if managed_instructions::manager(&req) {
            Some(managed_instructions::compose_manager(
                &mut req,
                &config,
                settings.instructions.as_deref(),
                outbound,
                managed_instructions::Source::User,
            ))
        } else {
            cli::compose_external_cli_message_instructions_with_channel_context(
                true,
                config.base_instructions.as_deref(),
                config.developer_instructions.as_deref(),
                config.user_instructions.as_deref(),
                settings.instructions.as_deref(),
                Some(&outbound),
            )
        };
        cli::set_external_cli_chat_max_concurrency(
            &mut req,
            provider.configured_chat_max_concurrency(),
        );
        let guard = enforce(service, &provider, &event, &mut req);
        let handler = guard
            .as_ref()
            .and_then(|g| g.app_server_approval_handler.clone());
        let result = runtime
            .run_with_progress_and_approval(req, None, handler)
            .await;
        drop(guard);
        if let Some(id) = turn {
            let store = &service.group_context_store;
            let status = match &result {
                Ok(run) if run.status == cli::ExternalCliRunStatus::Succeeded => {
                    store.mark_turn_completed(id, now_ms())
                }
                _ => store.mark_turn_failed(id, "queued turn failed", now_ms()),
            };
            if let Err(error) = status {
                tracing::warn!(id, %error, "failed to finalize queued group turn");
            }
        }
        let text = match result {
            Ok(run) if run.status == cli::ExternalCliRunStatus::Succeeded => {
                if allowed {
                    session
                        .history
                        .push(bifrost_agent::ChatMessage::user(&item.message));
                    session
                        .history
                        .push(bifrost_agent::ChatMessage::assistant(&run.response));
                    let _ = crate::im_gateway::session_state::upsert_session_state(
                        session_key,
                        &settings.adapter,
                        Some(runner_id),
                        |state| {
                            state.latest_run_id = Some(run.run_id.clone());
                            if let Some(id) = run.metadata.get("threadId") {
                                state.external_thread_id = Some(id.clone());
                            }
                            state.last_user_message = Some(item.message.clone());
                            state.last_response = Some(run.response.clone());
                        },
                    );
                }
                run.response
            }
            _ => "本轮请求未完成，请稍后重试。".into(),
        };
        if !text.trim().is_empty() {
            let receipt = send_agent_reply_from_work_dir_with_receipt(
                &client,
                &provider,
                &event,
                &text,
                &service.message_log_store,
                Some(&workspace),
            )
            .await;
            if allowed {
                let ctx = EventLoopManagerContext {
                    data_dir: service.data_dir.clone(),
                    proxy_port: service.proxy_port,
                    manager_store: Arc::clone(&service.manager_store),
                    service: None,
                };
                push_feishu_smart_follow_up_best_effort(
                    &client,
                    &provider,
                    &event,
                    receipt.message_id.as_deref(),
                    Some(&ctx),
                    Some(session_key),
                    FollowUpContext::ExplicitOnly,
                    true,
                )
                .await;
            }
        }
        if let Err(error) = service.event_store.complete_pending(&event) {
            tracing::warn!(event_id = %event.event_id, %error, "failed to complete queued IM event");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::im_gateway::external_cli::{ExternalCliAdapterConfig, ExternalCliRunRequest};
    use crate::im_gateway::types::{
        ImEventMessage, ImEventSource, ImProviderAgentConfig, ImProviderAgentMode,
        ImProviderSecurityMode,
    };

    #[test]
    fn codex_turn_enforce_applies_workspace_write_for_owner_and_readonly_for_non_owner() {
        let temp = tempfile::tempdir().expect("temp dir");
        let extra_dir = std::env::temp_dir().join("bifrost-ws-extra");
        let extra_dir_str = extra_dir.display().to_string();
        let service = ImGatewayService::new(temp.path());
        let mut provider = super::super::super::tests::test_provider();
        provider.id = "feishu-codex-ws".to_string();
        provider.owner_open_id = Some("ou_owner".to_string());
        provider.owner_auth_enabled = true;
        provider.agent_config = Some(ImProviderAgentConfig {
            mode: Some(ImProviderAgentMode::Manager),
            security_mode: Some(ImProviderSecurityMode::WorkspaceScoped),
            workspace_allowed_paths: Some(vec![extra_dir_str.clone()]),
            ..Default::default()
        });
        service.provider_store.add(provider.clone()).unwrap();

        let make_req = |session_key: &str| ExternalCliRunRequest {
            images: Vec::new(),
            files: Vec::new(),
            message: "run task".to_string(),
            operation: "ask".to_string(),
            params: serde_json::Value::Null,
            provider_id: Some(provider.id.clone()),
            runner_id: Some("Codex".to_string()),
            session_key: Some(session_key.to_string()),
            runtime: "external_cli".to_string(),
            adapter: "codex".to_string(),
            work_dir: Some(temp.path().to_path_buf()),
            instructions: None,
            adapter_config: ExternalCliAdapterConfig {
                danger_full_access: Some(true),
                ..Default::default()
            },
            allow_work_dirs: vec![temp.path().display().to_string()],
            inject_bifrost_tools: false,
            skill_paths: Vec::new(),
        };

        // Owner event -> no non-owner guard, tightened to workspace-write + add_dirs
        let owner_event = ImEvent {
            event_id: "evt_owner".to_string(),
            provider_id: provider.id.clone(),
            provider_type: ImProviderType::Feishu,
            event_type: "message.receive".to_string(),
            source: ImEventSource {
                chat_id: Some("oc_owner_p2p".to_string()),
                chat_type: Some("p2p".to_string()),
                user_id: Some("ou_owner".to_string()),
                message_id: Some("om_1".to_string()),
                ..Default::default()
            },
            message: Some(ImEventMessage {
                text: "hello".to_string(),
                ..Default::default()
            }),
            received_at: now_ms(),
            raw_digest: None,
        };
        let mut owner_req = make_req("feishu-codex-ws:ou_owner");
        let owner_guard = enforce(&service, &provider, &owner_event, &mut owner_req);
        assert!(owner_guard.is_none());
        assert_eq!(
            owner_req.adapter_config.sandbox.as_deref(),
            Some("workspace-write")
        );
        assert_eq!(owner_req.adapter_config.danger_full_access, Some(false));
        assert_eq!(owner_req.adapter_config.add_dirs, vec![extra_dir_str]);

        // Non-owner group event -> guard active, stays strictly read-only
        let guest_event = ImEvent {
            event_id: "evt_guest".to_string(),
            provider_id: provider.id.clone(),
            provider_type: ImProviderType::Feishu,
            event_type: "message.receive".to_string(),
            source: ImEventSource {
                chat_id: Some("oc_group_1".to_string()),
                chat_type: Some("group".to_string()),
                user_id: Some("ou_guest".to_string()),
                message_id: Some("om_2".to_string()),
                ..Default::default()
            },
            message: Some(ImEventMessage {
                text: "help".to_string(),
                ..Default::default()
            }),
            received_at: now_ms(),
            raw_digest: None,
        };
        let mut guest_req = make_req("feishu-codex-ws:group:oc_group_1");
        let guest_guard = enforce(&service, &provider, &guest_event, &mut guest_req);
        assert!(guest_guard.is_some());
        assert_eq!(
            guest_req.adapter_config.sandbox.as_deref(),
            Some("read-only")
        );
        assert_eq!(guest_req.adapter_config.danger_full_access, Some(false));
    }
}
