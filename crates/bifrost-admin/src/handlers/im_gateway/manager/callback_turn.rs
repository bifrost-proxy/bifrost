//! The checked-out session covers both the callback and subsequent user turns.
use super::*;

// Return the full session, including its history, even on task abort or unwind.
struct CheckedOutSession<'a> {
    service: &'a ImGatewayService,
    session: Option<bifrost_agent::AgentSession>,
}

impl Drop for CheckedOutSession<'_> {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            self.service.agent_session_manager.return_session(session);
        }
    }
}

pub(in super::super) async fn dispatch_manager_callback_turn_with_mailbox(
    service: &SharedImGatewayService,
    key: &CallbackBucketKey,
    route: &CallbackRoute,
    notices: &[WorkerCallbackNotice],
    mailbox_notices: &[MailboxCallbackNotice],
    wait_budget: Duration,
) -> CallbackTurnOutcome {
    if notices.is_empty() && mailbox_notices.is_empty() {
        return CallbackTurnOutcome::Completed;
    }
    let Some(provider) = service.provider_store.get(&key.provider_id) else {
        warn!(
            provider_id = %key.provider_id,
            "skipping manager callback because provider was not found"
        );
        return if mailbox_notices.is_empty() {
            CallbackTurnOutcome::Completed
        } else {
            CallbackTurnOutcome::Rejected
        };
    };
    if super::super::security::restricted(&provider) {
        return CallbackTurnOutcome::Rejected;
    }
    if !valid_batch(
        service,
        &provider,
        &key.parent_session_key,
        route,
        mailbox_notices,
    ) {
        return CallbackTurnOutcome::Rejected;
    }
    let mut active_notices = notices;
    if service
        .provider_client(&provider)
        .channel_capabilities(&provider)
        .compact()
    {
        let mut updates = Vec::new();
        let mut current = Vec::new();
        for notice in notices {
            let Ok(Some(task)) = service.manager_store.get_task(&notice.task_id) else {
                continue;
            };
            if task.status != notice.status || task.provider_id != provider.id {
                continue;
            }
            if let Some(wx) = service.provider_client(&provider).weixin() {
                let Some(user) = route
                    .im_receive_id
                    .as_deref()
                    .or(provider.owner_open_id.as_deref())
                else {
                    continue;
                };
                if !wx
                    .worker_binding(&provider, user, &task.task_id, false)
                    .unwrap_or(false)
                {
                    continue;
                }
            }

            // Only decisions and actual outcomes belong in compact chat.
            // Never turn an intermediate state or silent completion into a status bubble.
            if !task.status.is_terminal() && task.pending_question.is_none() {
                continue;
            }
            let detail = if let Some(question) = task.pending_question.as_ref() {
                let options = question
                    .options
                    .iter()
                    .enumerate()
                    .map(|(i, label)| format!("{label} → /manager_choice {} {i}", task.task_id))
                    .collect::<Vec<_>>()
                    .join("\n");
                format!("{}\n{options}", question.question)
            } else if task.status == ManagerTaskStatus::Failed {
                "执行异常，可回复任务号查询详情。".to_owned()
            } else {
                // Remote summaries can contain the raw process transcript.
                if task.device_selector.is_some() || task.remote_call_id.is_some() {
                    "远端执行结束，可回复任务号查询详情。".to_owned()
                } else {
                    task.summary.clone().unwrap_or_default()
                }
            };
            if task.status == ManagerTaskStatus::Completed
                && crate::im_gateway::is_no_action_response(&detail)
            {
                continue;
            }
            let extra = provider
                .secret_ref
                .as_deref()
                .into_iter()
                .collect::<Vec<_>>();
            let safe = crate::im_gateway::owner_auth::redact_outbound_credentials(&detail, &extra);
            current.push(WorkerCallbackNotice::from_task(&task));
            updates.push(WorkerUpdate {
                text: format!(
                    "{} · {}\n{}\n\n",
                    notice.task_id,
                    notice.status.as_str(),
                    safe
                ),
                question: task
                    .pending_question
                    .as_ref()
                    .map(|question| (task.task_id.clone(), WorkerUpdate::revision(question))),
            });
        }
        if !updates.is_empty() {
            updates
                .last_mut()
                .unwrap()
                .text
                .push_str("回复任务号和新指令可继续。");
            let text: String = updates.iter().map(|u| u.text.as_str()).collect();
            deliver_callback_parts(
                service,
                &provider,
                route,
                &key.parent_session_key,
                &current,
                &text,
                false,
                &updates,
                false,
                &[],
            )
            .await;
        }
        if mailbox_notices.is_empty() {
            return CallbackTurnOutcome::Completed;
        }
        active_notices = &[];
    }
    let is_mailbox_only = active_notices.is_empty() && !mailbox_notices.is_empty();
    let base_agent_config = service.agent_config_store.load();
    let provider_agent_config = effective_agent_config_for_provider(&base_agent_config, &provider);
    let effective = callback_runner(
        service,
        &provider,
        &key.parent_session_key,
        &provider_agent_config,
    );
    if !effective.settings.enabled {
        warn!(
            provider_id = %provider.id,
            runner_id = %effective.runner_id,
            "runner disabled during manager callback; delivering direct fallback notice"
        );
        return deliver_batch_fallback(
            service,
            &provider,
            route,
            &key.parent_session_key,
            active_notices,
            mailbox_notices,
        )
        .await;
    }

    let codex = managed_instructions::enabled_for_settings(&effective.settings);
    let prompt = if codex {
        let mut parts: Vec<String> = active_notices.iter().map(codex_callback_update).collect();
        parts.extend(mailbox_notices.iter().map(codex_mailbox_update));
        parts.join("\n")
    } else {
        let mut parts = Vec::new();
        if !active_notices.is_empty() {
            parts.push(format_manager_callback_prompt(active_notices));
        }
        if !mailbox_notices.is_empty() {
            parts.push(format_mailbox_callback_prompt(mailbox_notices));
        }
        parts.join("\n\n")
    };
    let work_dir = if provider.is_manager_mode() {
        ensure_workspace_for_runner(&service.data_dir, &provider, codex)
            .unwrap_or_else(|_| provider_agent_config.resolve_work_dir())
    } else {
        provider_agent_config.resolve_work_dir()
    };

    // Acquire the session cleanly, retrying briefly if another turn just took it.
    let take_started = Instant::now();
    let taken = loop {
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
            return deliver_batch_fallback(
                service,
                &provider,
                route,
                &key.parent_session_key,
                active_notices,
                mailbox_notices,
            )
            .await;
        }
        tokio::time::sleep(Duration::from_millis(CALLBACK_BUSY_POLL_INTERVAL_MS)).await;
    };

    let mut checkout = CheckedOutSession {
        service,
        session: Some(taken),
    };
    let session = checkout.session.as_mut().expect("just checked out");
    let mut current_prompt = prompt;
    let mut current_route = route.clone();
    let mut first_turn = true;
    let mut current_priority_worker_id: Option<String> = None;
    let mut outcome = CallbackTurnOutcome::Completed;

    loop {
        // All callback exits, including invalidation and preemption, must
        // visit the same drain path. Never apply an alert's lease to user input.
        let is_callback_turn = std::mem::take(&mut first_turn);
        if !is_callback_turn {
            if codex {
                super::super::codex_turn::drain_queued(
                    service,
                    &provider.id,
                    &key.parent_session_key,
                    &effective.runner_id,
                    &effective.settings,
                    session,
                )
                .await;
                break;
            }
            // Drain any inbound user messages queued while this Manager callback turn held the
            // session active so no inbound user message is ever orphaned in `queue_manager`.
            match service
                .queue_manager
                .pop_queue_item(&key.parent_session_key)
            {
                Some(next_item) => {
                    current_prompt = next_item.message;
                    if let Some(qctx) = next_item.context.as_ref() {
                        current_route.im_thread_id = qctx.thread_id.clone();
                        current_route.im_reply_to_message_id =
                            qctx.message_id.clone().or_else(|| qctx.root_id.clone());
                        current_route.im_reply_in_thread = current_route
                            .im_thread_id
                            .as_deref()
                            .map(str::trim)
                            .is_some_and(|v| !v.is_empty())
                            || (provider.effective_group_reply_in_thread()
                                && key.parent_session_key.contains(":group:")
                                && current_route.im_reply_to_message_id.is_some());
                    } else {
                        current_route.im_thread_id = None;
                        current_route.im_reply_to_message_id = None;
                        current_route.im_reply_in_thread = false;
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
        // Clear any leftover pending follow-ups from an earlier turn so suggestions
        // registered in previous turns can never leak into this callback turn.
        let _ = service
            .manager_store
            .clear_pending_followups(&provider.id, &key.parent_session_key);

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

        let mut synthetic_event = build_synthetic_callback_event(
            &provider,
            &current_route,
            &key.parent_session_key,
            &current_prompt,
        );
        if codex {
            synthetic_event.source.user_id = None;
        }
        let client = service.provider_client(&provider);
        if let Some(state) = persisted_state.as_ref() {
            crate::im_gateway::external_cli::apply_external_cli_session_overrides_to_run_request(
                &mut request,
                Some(state),
            );
            let metadata = crate::im_gateway::session_state::metadata_from_state(state);
            apply_external_cli_resume_metadata(&mut request, &metadata);
        }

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
            let callback_is_group = !key.parent_session_key.contains(":p2p:")
                && (key.parent_session_key.contains(":group:")
                    || current_route.im_reply_in_thread
                    || thread_id.is_some()
                    || (current_route.im_receive_id_type.as_deref() == Some("chat_id")
                        && current_route
                            .im_receive_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|v| !v.is_empty())
                            .is_some_and(|cid| {
                                service
                                    .group_context_store
                                    .binding_by_session(
                                        &crate::im_gateway::group_context::build_group_session_key(
                                            &provider.id,
                                            cid,
                                        ),
                                    )
                                    .ok()
                                    .flatten()
                                    .is_some()
                            })));
            super::super::render_manager_runtime_context_for_source(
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
                callback_is_group,
                managed_instructions::mode(&request),
            )
        } else {
            None
        };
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
                effective.settings.instructions.as_deref(),
                outbound_context,
                managed_instructions::Source::WorkerCallback,
            ))
        } else {
            crate::im_gateway::external_cli::
            compose_external_cli_message_instructions_with_channel_context(
                session.user_turn_count() == 0,
                provider_agent_config.base_instructions.as_deref(),
                provider_agent_config.developer_instructions.as_deref(),
                provider_agent_config.user_instructions.as_deref(),
                effective.settings.instructions.as_deref(),
                Some(&outbound_context),
            )
        };

        let queue_priority = if is_callback_turn && is_mailbox_only {
            crate::im_gateway::external_cli::ExternalCliQueuePriority::Background
        } else {
            crate::im_gateway::external_cli::ExternalCliQueuePriority::GroupInteractive
        };
        crate::im_gateway::external_cli::set_external_cli_queue_priority(
            &mut request,
            queue_priority,
        );
        crate::im_gateway::external_cli::set_external_cli_chat_max_concurrency(
            &mut request,
            provider.configured_chat_max_concurrency(),
        );
        request.adapter_config.env.insert(
            crate::im_gateway::MANAGER_SESSION_ENV.to_string(),
            key.parent_session_key.clone(),
        );
        request.adapter_config.env.insert(
            crate::im_gateway::MANAGER_PROVIDER_ENV.to_string(),
            provider.id.clone(),
        );
        if let Some(cap) =
            service
                .manager_store
                .mail_grant(&provider, &key.parent_session_key, None, now_ms())
        {
            request
                .adapter_config
                .env
                .insert(crate::im_gateway::mail_authority::CAP_ENV.into(), cap);
        }
        let mailbox_hop_guard = if is_callback_turn && !mailbox_notices.is_empty() {
            let next_hop = mailbox_notices
                .iter()
                .map(|m| m.hop_count)
                .max()
                .unwrap_or(0)
                .saturating_add(1)
                .max(1);
            request.adapter_config.env.insert(
                crate::im_gateway::MAILBOX_HOP_ENV.to_string(),
                next_hop.to_string(),
            );
            Some(ActiveMailboxHopGuard::enter(
                &service.manager_callbacks.active_mailbox_hops,
                &key.parent_session_key,
                next_hop,
            ))
        } else {
            None
        };
        let runtime = crate::im_gateway::external_cli::ExternalCliRuntime::new(
            crate::im_gateway::external_cli::default_runs_root(),
        );
        let turn_baseline = if is_callback_turn {
            Some(OutboundTurnBaseline::capture(service, &provider.id))
        } else {
            None
        };
        let enforcement =
            super::super::codex_turn::enforce(service, &provider, &synthetic_event, &mut request);
        let handler = enforcement
            .as_ref()
            .and_then(|guard| guard.app_server_approval_handler.clone());
        if is_callback_turn
            && !valid_batch(
                service,
                &provider,
                &key.parent_session_key,
                &current_route,
                mailbox_notices,
            )
        {
            outcome = CallbackTurnOutcome::Rejected;
            continue;
        }
        let result = if is_callback_turn {
            let run = tokio::time::timeout(
                callback_timeout_duration(),
                runtime.run_with_progress_and_approval(request, None, handler),
            );
            let completed =
                if let Some(lease) = mailbox_notices.iter().find_map(|m| m.lease.as_ref()) {
                    tokio::select! {
                        _ = lease.cancelled.notified() => {
                            outcome = CallbackTurnOutcome::Rejected;
                            continue;
                        }
                        result = run => result,
                    }
                } else {
                    run.await
                };
            match completed {
                Ok(inner) => inner,
                Err(_) => Err(format!(
                    "manager callback timed out after {}s",
                    callback_timeout_duration().as_secs()
                )),
            }
        } else {
            runtime
                .run_with_progress_and_approval(request, None, handler)
                .await
        };

        drop(mailbox_hop_guard);
        drop(enforcement);
        if is_callback_turn
            && !valid_batch(
                service,
                &provider,
                &key.parent_session_key,
                &current_route,
                mailbox_notices,
            )
        {
            outcome = CallbackTurnOutcome::Rejected;
            continue;
        }
        if let Ok(ref run_result) = result {
            if is_callback_turn && matches!(run_result.status, ExternalCliRunStatus::Stopped) {
                if mailbox_notices.is_empty()
                    && turn_baseline.as_ref().is_some_and(|baseline| {
                        has_proactive_outbound_since(
                            service,
                            &provider,
                            &current_route,
                            &key.parent_session_key,
                            baseline,
                        )
                    })
                {
                    info!(
                        provider_id = %provider.id,
                        session_key = %key.parent_session_key,
                        "manager callback turn was preempted after proactive outbound send; skipping retry and fallback notice"
                    );
                    outcome = CallbackTurnOutcome::Completed;
                } else {
                    outcome = CallbackTurnOutcome::Preempted;
                }
                continue;
            }
        }

        session
            .history
            .push(bifrost_agent::ChatMessage::user(&current_prompt));

        let reply_text = match result {
            Ok(run_result) => {
                let text = run_result.response.trim().to_string();
                let run_failed = matches!(
                    run_result.status,
                    ExternalCliRunStatus::Failed | ExternalCliRunStatus::TimedOut
                );
                let effective_reply = if is_callback_turn && (text.is_empty() || run_failed) {
                    let reason = if run_failed {
                        "runner non-success status"
                    } else {
                        "empty final reply"
                    };
                    if !mailbox_notices.is_empty() {
                        batch_fallback(active_notices, mailbox_notices)
                    } else {
                        turn_baseline
                            .as_ref()
                            .and_then(|baseline| {
                                resolve_callback_fallback_notice(
                                    service,
                                    &provider,
                                    &current_route,
                                    &key.parent_session_key,
                                    active_notices,
                                    baseline,
                                    reason,
                                )
                            })
                            .unwrap_or_default()
                    }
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
                    "manager callback runner execution failed"
                );
                if is_callback_turn {
                    if !mailbox_notices.is_empty() {
                        batch_fallback(active_notices, mailbox_notices)
                    } else {
                        turn_baseline
                            .as_ref()
                            .and_then(|baseline| {
                                resolve_callback_fallback_notice(
                                    service,
                                    &provider,
                                    &current_route,
                                    &key.parent_session_key,
                                    active_notices,
                                    baseline,
                                    "runner execution failed",
                                )
                            })
                            .unwrap_or_default()
                    }
                } else {
                    String::new()
                }
            }
        };

        let turn_mail = if is_callback_turn {
            mailbox_notices
        } else {
            &[]
        };
        if !turn_mail.is_empty() && reply_text.trim().eq_ignore_ascii_case("NO_ACTION") {
            if !active_notices.is_empty() {
                // A mixed turn still owes the worker result to the same bound thread.
                deliver_callback_parts(
                    service,
                    &provider,
                    &current_route,
                    &key.parent_session_key,
                    active_notices,
                    &format_fallback_user_notice(active_notices),
                    false,
                    &[],
                    false,
                    turn_mail,
                )
                .await;
            }
            outcome = CallbackTurnOutcome::Silent;
        } else if !reply_text.trim().is_empty() {
            let receipt = deliver_callback_parts(
                service,
                &provider,
                &current_route,
                &key.parent_session_key,
                if is_callback_turn {
                    active_notices
                } else {
                    &[]
                },
                &reply_text,
                true,
                &[],
                codex,
                turn_mail,
            )
            .await;
            if is_callback_turn {
                outcome = receipt;
            }
        }
    }
    outcome
}

fn callback_expected_receive_ids(
    provider: &ImProviderConfig,
    route: &CallbackRoute,
    parent_session_key: &str,
) -> (Vec<String>, bool) {
    let is_group_session = parent_session_key.contains(":group:")
        || route.im_reply_in_thread
        || route
            .im_thread_id
            .as_deref()
            .map(str::trim)
            .is_some_and(|v| !v.is_empty());
    let route_receive_id = route
        .im_receive_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty());
    let owner_open_id = provider
        .owner_open_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty());

    let mut expected = Vec::new();
    let mut allow_owner_alias = false;

    if let Some(rid) = route_receive_id {
        expected.push(rid.to_string());
    }

    if let Some(owner) = owner_open_id {
        let include_owner = match route_receive_id {
            None => true,
            Some(rid) if rid == owner => true,
            Some(rid) if !is_group_session => {
                let is_different_direct_open_id = route.im_receive_id_type.as_deref()
                    == Some("open_id")
                    || rid.starts_with("ou_");
                let session_points_to_other_open_id = parent_session_key
                    .rsplit(':')
                    .next()
                    .is_some_and(|seg| seg.starts_with("ou_") && seg != owner);
                !is_different_direct_open_id && !session_points_to_other_open_id
            }
            _ => false,
        };
        if include_owner {
            allow_owner_alias = true;
            if !expected.iter().any(|id| id == owner) {
                expected.push(owner.to_string());
            }
        }
    }

    (expected, allow_owner_alias)
}

fn is_proactive_outbound_log(log: &ImMessageLog) -> bool {
    if log.direction != MessageDirection::Outbound || log.status != MessageStatus::Success {
        return false;
    }
    if let Some(msg_type) = log.msg_type.as_deref().map(str::trim) {
        let lower = msg_type.to_ascii_lowercase();
        if lower == "ephemeral_interactive" || lower.contains("progress") {
            return false;
        }
    }
    if let Some(trigger) = log.trigger.as_deref().map(str::trim) {
        let lower = trigger.to_ascii_lowercase();
        if lower == "online"
            || lower == "feishu_group_permission"
            || lower == "group_context"
            || lower == "websocket"
            || lower == "agent_continuation"
            || lower.starts_with("welcome_")
            || lower.starts_with("schedule:")
            || lower.contains("progress")
        {
            return false;
        }
    }
    true
}

pub(super) fn has_proactive_outbound_since(
    service: &ImGatewayService,
    provider: &ImProviderConfig,
    route: &CallbackRoute,
    parent_session_key: &str,
    baseline: &OutboundTurnBaseline,
) -> bool {
    let (expected_ids, allow_owner_alias) =
        callback_expected_receive_ids(provider, route, parent_session_key);
    if expected_ids.is_empty() {
        return false;
    }
    service
        .message_log_store
        .list_by_provider(&provider.id)
        .into_iter()
        .any(|log| {
            if log.timestamp < baseline.started_at_ms
                || baseline.existing_ids_at_start.contains(&log.id)
                || !is_proactive_outbound_log(&log)
            {
                return false;
            }
            let Some(target_id) = log
                .target_id
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
            else {
                return false;
            };
            if expected_ids.iter().any(|id| id == target_id) {
                return true;
            }
            if allow_owner_alias && matches!(target_id, "__owner__" | "owner") {
                return true;
            }
            service.target_store.get(target_id).is_some_and(|target| {
                target.provider_id == provider.id
                    && expected_ids.iter().any(|id| id == target.receive_id.trim())
            })
        })
}

pub(in super::super) fn resolve_callback_fallback_notice(
    service: &ImGatewayService,
    provider: &ImProviderConfig,
    route: &CallbackRoute,
    parent_session_key: &str,
    notices: &[WorkerCallbackNotice],
    baseline: &OutboundTurnBaseline,
    reason: &str,
) -> Option<String> {
    if has_proactive_outbound_since(service, provider, route, parent_session_key, baseline) {
        info!(
            provider_id = %provider.id,
            session_key = %parent_session_key,
            reason,
            "skipping duplicate callback fallback notice because proactive outbound message was already sent in this turn"
        );
        None
    } else {
        Some(format_fallback_user_notice(notices))
    }
}

pub(super) fn format_fallback_user_notice(notices: &[WorkerCallbackNotice]) -> String {
    let mut sections = vec!["**Worker 任务状态更新**".to_string()];
    for notice in notices {
        let detail = notice
            .error
            .as_deref()
            .or(notice.summary.as_deref())
            .or(notice.pending_question.as_deref())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("-");
        if detail.contains('\n') {
            sections.push(format!(
                "- `{}` ({}) → **{}**\n\n{}",
                notice.task_id,
                notice.name,
                notice.status.as_str(),
                detail
            ));
        } else {
            sections.push(format!(
                "- `{}` ({}) → **{}**：{}",
                notice.task_id,
                notice.name,
                notice.status.as_str(),
                detail
            ));
        }
    }
    sections.join("\n")
}

pub(super) fn callback_markdown_attachment_name(notices: &[WorkerCallbackNotice]) -> String {
    if let [single] = notices {
        let sanitized: String = single
            .task_id
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
            .take(48)
            .collect();
        if !sanitized.is_empty() {
            return format!("worker-status-{sanitized}.md");
        }
    }
    "worker-update.md".to_string()
}

pub(super) fn callback_markdown_guide_message(
    notices: &[WorkerCallbackNotice],
    file_name: &str,
) -> String {
    let mut lines = Vec::new();
    if !notices.is_empty() {
        lines.push("**Worker 任务状态更新**".to_string());
        for notice in notices {
            lines.push(format!(
                "- `{}` ({}) → **{}**",
                notice.task_id,
                notice.name,
                notice.status.as_str()
            ));
        }
        lines.push(String::new());
    }
    lines.push(format!(
        "📄 完整内容已超过飞书单条消息上限，已作为 Markdown 文档 `{file_name}` 发送，请点击上方附件查看完整内容。"
    ));
    lines.join("\n")
}

pub(in crate::handlers::im_gateway) async fn deliver_manager_callback_to_im(
    service: &SharedImGatewayService,
    provider: &ImProviderConfig,
    route: &CallbackRoute,
    parent_session_key: &str,
    notices: &[WorkerCallbackNotice],
    text: &str,
    consume_pending: bool,
) {
    deliver_callback_parts(
        service,
        provider,
        route,
        parent_session_key,
        notices,
        text,
        consume_pending,
        &[],
        false,
        &[],
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn deliver_callback_parts(
    service: &SharedImGatewayService,
    provider: &ImProviderConfig,
    route: &CallbackRoute,
    parent_session_key: &str,
    notices: &[WorkerCallbackNotice],
    text: &str,
    consume_pending: bool,
    updates: &[WorkerUpdate],
    explicit_only: bool,
    mails: &[MailboxCallbackNotice],
) -> CallbackTurnOutcome {
    if !valid_batch(service, provider, parent_session_key, route, mails) {
        return CallbackTurnOutcome::Rejected;
    }
    if mails
        .iter()
        .filter_map(|m| m.lease.as_ref())
        .any(|l| !service.manager_store.renew_mail(l, now_ms(), true))
    {
        return CallbackTurnOutcome::Rejected;
    }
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
        return CallbackTurnOutcome::Rejected;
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
    let (status, message_id, msg_type, error) = match (provider.provider_type, client.feishu()) {
        (crate::im_gateway::types::ImProviderType::Feishu, Some(feishu)) => {
            let file_name = callback_markdown_attachment_name(notices);
            let guide_message = callback_markdown_guide_message(notices, &file_name);
            let reply_target = route.thread_reply_target();
            let delivery = if mails.is_empty() {
                feishu
                    .send_post_markdown_or_file(
                        provider,
                        &target,
                        text,
                        crate::im_gateway::feishu::FeishuMarkdownOverflowOptions {
                            file_name: &file_name,
                            guide_message: &guide_message,
                            reply_to_message_id: reply_target,
                            reply_in_thread: reply_target.is_some(),
                            fallback_reply_to_root_id: None,
                        },
                    )
                    .await
            } else {
                let id = mail_delivery_id(&provider.id, parent_session_key, mails);
                let uuid = &id["mailbox-".len()..][..32];
                let mut result = feishu
                    .send_mailbox_markdown(provider, &target, text, reply_target, &file_name, uuid)
                    .await;
                for delay in [150, 450] {
                    if !matches!(result, Err(bifrost_core::BifrostError::Network(_))) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                    if !valid_batch(service, provider, parent_session_key, route, mails) {
                        return CallbackTurnOutcome::Rejected;
                    }
                    result = feishu
                        .send_mailbox_markdown(
                            provider,
                            &target,
                            text,
                            reply_target,
                            &file_name,
                            uuid,
                        )
                        .await;
                }
                result
            };
            match delivery {
                Ok(delivery) => {
                    if let (Some(root_msg_id), Some(tid)) =
                        (reply_target, delivery.primary_thread_id())
                    {
                        if receive_id_type.eq_ignore_ascii_case("chat_id") {
                            let _ = crate::handlers::im_gateway::persist_auto_thread_binding(
                                &service.group_context_store,
                                &provider.id,
                                receive_id,
                                tid,
                                root_msg_id,
                                Some(parent_session_key),
                                None,
                                None,
                                None,
                                now_ms(),
                            );
                        }
                    }
                    let msg_type = if delivery.delivered_as_file() {
                        "file".to_string()
                    } else {
                        "manager_callback".to_string()
                    };
                    (
                        MessageStatus::Success,
                        delivery.primary_message_id().map(ToString::to_string),
                        msg_type,
                        None,
                    )
                }
                Err(err) => (
                    MessageStatus::Failed,
                    None,
                    "manager_callback".to_string(),
                    Some(err.to_string()),
                ),
            }
        }
        _ => match async {
            let id = if !mails.is_empty() {
                mail_delivery_id(&provider.id, parent_session_key, mails)
            } else {
                format!("callback-{}", {
                    let mut hash = blake3::Hasher::new();
                    hash.update(text.as_bytes());
                    for notice in notices {
                        if let Ok(Some(task)) = service.manager_store.get_task(&notice.task_id) {
                            hash.update(
                                task.latest_run_id.as_deref().unwrap_or_default().as_bytes(),
                            );
                            hash.update(
                                &task
                                    .pending_question
                                    .map_or(task.created_at, |q| q.created_at)
                                    .to_be_bytes(),
                            );
                        }
                    }
                    hash.finalize().to_hex()
                })
            };
            if let Some(wx) = client
                .weixin()
                .filter(|_| updates.iter().any(|u| u.question.is_some()))
            {
                return wx
                    .send_worker_decisions(provider, &target, &id, updates)
                    .await;
            }
            client
                .send_intent(
                    provider,
                    &target,
                    text,
                    Some(&id),
                    crate::im_gateway::delivery::Intent::WorkerResult,
                )
                .await
        }
        .await
        {
            Ok(res) => (
                MessageStatus::Success,
                res.message_id,
                "manager_callback".to_string(),
                None,
            ),
            Err(err) => (
                MessageStatus::from_error(&err),
                None,
                "manager_callback".to_string(),
                Some(err.to_string()),
            ),
        },
    };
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
    let is_group_session = parent_session_key.contains(":group:")
        || route.im_reply_in_thread
        || (route.im_receive_id_type.as_deref() == Some("chat_id")
            && service
                .group_context_store
                .binding_by_session(&crate::im_gateway::group_context::build_group_session_key(
                    &provider.id,
                    receive_id,
                ))
                .ok()
                .flatten()
                .is_some());
    let is_thread_reply = route.thread_reply_target().is_some()
        || route
            .im_thread_id
            .as_deref()
            .map(str::trim)
            .is_some_and(|v| !v.is_empty());
    let is_doc_comment =
        crate::im_gateway::feishu::parse_feishu_doc_comment_target(receive_id).is_some();
    if status == MessageStatus::Success
        && provider.provider_type == crate::im_gateway::types::ImProviderType::Feishu
        && !is_group_session
        && !is_thread_reply
        && !is_doc_comment
    {
        if let (Some(feishu), Some(msg_id)) = (
            client.feishu(),
            message_id
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty() && !v.starts_with("dry-run-")),
        ) {
            let suggestions = super::super::followups::resolve_smart_follow_ups(
                Some(&service.manager_store),
                Some(&service.schedule_store),
                &provider.id,
                Some(parent_session_key),
                notices,
                if explicit_only {
                    FollowUpContext::ExplicitOnly
                } else {
                    FollowUpContext::NormalReply
                },
                consume_pending,
            );
            if !suggestions.is_empty() {
                if let Err(follow_up_err) =
                    feishu.push_follow_up(provider, msg_id, &suggestions).await
                {
                    tracing::debug!(
                        provider_id = %provider.id,
                        message_id = msg_id,
                        error = %follow_up_err,
                        "best-effort Feishu push_follow_up on manager callback failed; ignoring"
                    );
                }
            }
        }
    }
    let _ = service.message_log_store.add(ImMessageLog {
        id: uuid_short(),
        provider_id: provider.id.clone(),
        direction: MessageDirection::Outbound,
        status,
        timestamp: now_ms(),
        target_id: Some(receive_id.to_string()),
        target_name: Some("Manager Callback".to_string()),
        message_id,
        msg_type: Some(msg_type),
        content_preview: if mails.is_empty() {
            Some(truncate_chars(text, 200))
        } else {
            Some(mail_delivery_id(&provider.id, parent_session_key, mails))
        },
        content: mails.is_empty().then(|| text.to_string()),
        trigger: Some("manager_callback".to_string()),
        error: if mails.is_empty() {
            error
        } else {
            error.map(|_| "mailbox delivery failed".to_string())
        },
        sender_open_id: None,
        event_id: None,
        reaction_added: None,
    });
    if mails.is_empty() {
        return CallbackTurnOutcome::Completed;
    }
    match status {
        MessageStatus::Success => CallbackTurnOutcome::Completed,
        MessageStatus::Deferred if client.weixin().is_some() => CallbackTurnOutcome::Deferred,
        MessageStatus::Failed => CallbackTurnOutcome::Retryable,
        _ => CallbackTurnOutcome::Rejected,
    }
}
