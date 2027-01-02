use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug, Clone)]
struct RecordedFeishuRequest {
    path: String,
    body: serde_json::Value,
}

async fn spawn_fake_feishu_auto_thread_server(
    chat_mode: &'static str,
) -> (
    String,
    Arc<Mutex<Vec<RecordedFeishuRequest>>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake feishu server");
    let addr = listener.local_addr().unwrap();
    let calls: Arc<Mutex<Vec<RecordedFeishuRequest>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_ref = Arc::clone(&calls);
    let seq = Arc::new(AtomicUsize::new(0));

    let server = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let calls_conn = Arc::clone(&calls_ref);
            let seq_conn = Arc::clone(&seq);
            tokio::spawn(async move {
                let _ = http1::Builder::new()
                    .serve_connection(
                        TokioIo::new(stream),
                        service_fn(move |req: Request<Incoming>| {
                            let calls_req = Arc::clone(&calls_conn);
                            let seq_req = Arc::clone(&seq_conn);
                            async move {
                                let method = req.method().to_string();
                                let path = req.uri().path().to_string();
                                let raw = req
                                    .into_body()
                                    .collect()
                                    .await
                                    .map(|b| b.to_bytes())
                                    .unwrap_or_default();
                                let body = serde_json::from_slice::<serde_json::Value>(&raw)
                                    .unwrap_or(serde_json::Value::Null);
                                calls_req.lock().unwrap().push(RecordedFeishuRequest {
                                    path: path.clone(),
                                    body: body.clone(),
                                });

                                let resp = if path.contains("/auth/v3/tenant_access_token") {
                                    serde_json::json!({
                                        "code": 0,
                                        "tenant_access_token": "t-fake-token",
                                        "expire": 7200
                                    })
                                } else if path.contains("/bot/v3/info") {
                                    serde_json::json!({
                                        "code": 0,
                                        "bot": {
                                            "app_name": "BifrostBot",
                                            "open_id": "ou_bot_self"
                                        }
                                    })
                                } else if path.contains("/im/v1/chats/") {
                                    serde_json::json!({
                                        "code": 0,
                                        "data": {
                                            "name": "AutoThread Group",
                                            "chat_mode": chat_mode
                                        }
                                    })
                                } else if path.contains("/cardkit/v1/cards") && method == "POST" {
                                    let n = seq_req.fetch_add(1, Ordering::SeqCst) + 1;
                                    serde_json::json!({
                                        "code": 0,
                                        "data": { "card_id": format!("card_{n}") }
                                    })
                                } else if path.ends_with("/reply") {
                                    let n = seq_req.fetch_add(1, Ordering::SeqCst) + 1;
                                    let root_id = path
                                        .trim_end_matches("/reply")
                                        .rsplit('/')
                                        .next()
                                        .unwrap_or("om_unknown");
                                    let in_thread =
                                        body.get("reply_in_thread").and_then(|v| v.as_bool())
                                            == Some(true);
                                    let mut data = serde_json::json!({
                                        "message_id": format!("om_reply_{n}"),
                                    });
                                    if in_thread {
                                        data["thread_id"] =
                                            serde_json::json!(format!("omt_for_{root_id}"));
                                    }
                                    serde_json::json!({ "code": 0, "data": data })
                                } else if path.ends_with("/im/v1/messages/om_cross_group")
                                    && method == "GET"
                                {
                                    serde_json::json!({
                                        "code": 0,
                                        "data": {
                                            "items": [{
                                                "message_id": "om_cross_group",
                                                "chat_id": "oc_other_group",
                                                "msg_type": "text",
                                                "body": { "content": "{\"text\":\"secret\"}" },
                                                "sender": { "id": "ou_other", "sender_type": "user" }
                                            }]
                                        }
                                    })
                                } else if path.contains("/im/v1/messages") && method == "POST" {
                                    let n = seq_req.fetch_add(1, Ordering::SeqCst) + 1;
                                    serde_json::json!({
                                        "code": 0,
                                        "data": { "message_id": format!("om_send_{n}") }
                                    })
                                } else {
                                    serde_json::json!({ "code": 0, "data": {} })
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

    (format!("http://127.0.0.1:{}", addr.port()), calls, server)
}

fn make_feishu_group_event(
    provider_id: &str,
    chat_id: &str,
    message_id: &str,
    text: &str,
    thread_id: Option<&str>,
    root_id: Option<&str>,
    received_at: u64,
) -> ImEvent {
    ImEvent {
        event_id: format!("evt_{message_id}"),
        provider_id: provider_id.to_string(),
        provider_type: ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: crate::im_gateway::types::ImEventSource {
            chat_id: Some(chat_id.to_string()),
            chat_type: Some("group".to_string()),
            user_id: Some("ou_member_1".to_string()),
            user_name: Some("Alice".to_string()),
            sender_type: Some("user".to_string()),
            message_id: Some(message_id.to_string()),
        },
        message: Some(crate::im_gateway::types::ImEventMessage {
            text: text.to_string(),
            raw_type: Some("text".to_string()),
            mentions: vec![crate::im_gateway::types::ImMention {
                key: "@_user_1".to_string(),
                open_id: Some("ou_bot_self".to_string()),
                name: Some("BifrostBot".to_string()),
                is_bot: true,
                tenant_key: None,
            }],
            parent_id: root_id.map(ToString::to_string),
            root_id: root_id.map(ToString::to_string),
            thread_id: thread_id.map(ToString::to_string),
            ..Default::default()
        }),
        received_at,
        raw_digest: None,
    }
}

#[test]
fn group_reply_in_thread_config_defaults_true_and_patches_cleanly() {
    // Legacy provider JSON without `group_reply_in_thread` defaults to true.
    let legacy: ImProviderConfig = serde_json::from_value(serde_json::json!({
        "id": "feishu-legacy",
        "provider_type": "feishu",
        "display_name": "Legacy Bot",
        "enabled": true,
        "event_connection_enabled": true,
        "event_types": ["message.receive"]
    }))
    .expect("deserialize legacy provider");
    assert!(legacy.effective_group_reply_in_thread());

    // Patching group_reply_in_thread = false preserves agent_config even when all other fields are None.
    let mut patched = legacy.clone();
    apply_provider_patch(
        &mut patched,
        &serde_json::json!({
            "agent_config": {
                "group_reply_in_thread": false
            }
        }),
    );
    assert!(!patched.effective_group_reply_in_thread());
    assert_eq!(
        patched
            .agent_config
            .as_ref()
            .and_then(|c| c.group_reply_in_thread),
        Some(false)
    );

    // Patching back to true works.
    apply_provider_patch(
        &mut patched,
        &serde_json::json!({
            "agent_config": {
                "group_reply_in_thread": true
            }
        }),
    );
    assert!(patched.effective_group_reply_in_thread());
    assert_eq!(
        patched
            .agent_config
            .as_ref()
            .and_then(|c| c.group_reply_in_thread),
        Some(true)
    );

    // Patching null clears override and falls back to default true; agent_config collapses to None.
    apply_provider_patch(
        &mut patched,
        &serde_json::json!({
            "agent_config": {
                "group_reply_in_thread": null
            }
        }),
    );
    assert!(patched.effective_group_reply_in_thread());
    assert!(patched.agent_config.is_none());
}

#[tokio::test]
async fn feishu_auto_thread_replies_capture_thread_id_and_pure_group_mode_disables_it() {
    let temp = tempfile::tempdir().unwrap();
    let service = ImGatewayService::new(temp.path());
    let (base_url, calls, server) = spawn_fake_feishu_auto_thread_server("topic").await;

    let mut provider = test_provider();
    provider.id = "feishu-auto-thr".to_string();
    provider.base_url = Some(base_url.clone());
    provider.app_id = Some("cli_auto".to_string());
    provider.secret_ref = Some("sec_auto".to_string());
    provider.owner_open_id = Some("ou_owner".to_string());
    provider.agent_config = None; // default -> true
    let client = service.provider_client(&provider);

    let main_event = make_feishu_group_event(
        &provider.id,
        "oc_team_1",
        "om_root_1",
        "@_user_1 check CI",
        None,
        None,
        100,
    );

    // 1. Manager natural reply -> reply_in_thread = true and returns thread_id
    let mgr_receipt = send_manager_natural_reply_with_receipt(
        &client,
        &provider,
        &main_event,
        "好的，马上查 CI",
        &service.message_log_store,
        None,
    )
    .await;
    assert!(mgr_receipt.message_id.is_some());
    assert_eq!(mgr_receipt.thread_id.as_deref(), Some("omt_for_om_root_1"));

    // 2. Standard card reply -> reply_in_thread = true and returns thread_id
    let card_receipt = send_agent_reply_from_work_dir_with_receipt(
        &client,
        &provider,
        &main_event,
        "卡片回复内容",
        &service.message_log_store,
        None,
    )
    .await;
    assert_eq!(card_receipt.thread_id.as_deref(), Some("omt_for_om_root_1"));

    // 3. ExternalRunner terminal reply (even without progress_message_id) -> reply_in_thread = true
    let term_receipt = send_external_runner_terminal_reply_with_receipt(
        &client,
        &provider,
        &main_event,
        ExternalRunnerTerminalReply {
            text: "任务已完成",
            failed: false,
            progress_message_id: None,
            work_dir: None,
        },
        &service.message_log_store,
    )
    .await;
    assert_eq!(term_receipt.thread_id.as_deref(), Some("omt_for_om_root_1"));

    // 4. Choice card (topic group falls back from ephemeral -> reply_in_thread = true)
    let sent_choice = send_feishu_choice_card(
        &client,
        &provider,
        &main_event,
        "请选择模型",
        vec![
            crate::im_gateway::feishu::card_action::FeishuChoiceCardOption {
                label: "gpt-5".to_string(),
                command: "/model gpt-5".to_string(),
            },
        ],
        &service.message_log_store,
    )
    .await;
    assert!(sent_choice);

    // 5. AskUserQuestion Choice Card returns thread_id
    let uir_target = resolve_event_thread_reply_target(&provider, &main_event).unwrap();
    let uir_receipt = send_user_input_choice_card_with_receipt(
        &client,
        &provider,
        "oc_team_1",
        "group",
        "ou_member_1",
        "im:feishu-auto-thr:group:oc_team_1:thread:root:om_root_1",
        None,
        None,
        Some(uir_target.reply_to_message_id),
        true,
        &crate::im_gateway::external_cli::AppServerUserInputPrompt {
            prompt_id: "p_auto_1".to_string(),
            question_id: "q_auto_1".to_string(),
            header: Some("部署确认".to_string()),
            question: "继续部署？".to_string(),
            options: vec![crate::im_gateway::external_cli::AppServerUserInputOption {
                label: "是".to_string(),
                description: None,
            }],
        },
        &service.message_log_store,
    )
    .await
    .expect("uir receipt");
    assert_eq!(uir_receipt.thread_id.as_deref(), Some("omt_for_om_root_1"));

    // 6. Outbound Context & Manager Runtime Context include `--reply-to 'om_root_1' --reply-in-thread`
    let mgr_ctx = manager::render_manager_runtime_context(
        temp.path(),
        Some(9900),
        &service.manager_store,
        &provider,
        "im:feishu-auto-thr:group:oc_team_1:thread:root:om_root_1",
        Some(("chat_id", "oc_team_1")),
        Some(uir_target.reply_to_message_id),
        uir_target.existing_thread_id,
        None,
        None,
    )
    .expect("manager runtime context");
    assert!(
        mgr_ctx.contains("--reply-to 'om_root_1' --reply-in-thread"),
        "manager context should include auto-thread flags: {mgr_ctx}"
    );
    let outbound = build_im_agent_outbound_context_with_manager(
        &client,
        &provider,
        &main_event,
        Some(&mgr_ctx),
    );
    assert!(outbound.contains("--reply-to 'om_root_1' --reply-in-thread"));

    {
        let recorded = calls.lock().unwrap();
        let reply_calls: Vec<_> = recorded
            .iter()
            .filter(|c| c.path.ends_with("/im/v1/messages/om_root_1/reply"))
            .collect();
        assert_eq!(
            reply_calls.len(),
            5,
            "all 5 reply surfaces should reply to om_root_1"
        );
        for call in reply_calls {
            assert_eq!(
                call.body["reply_in_thread"], true,
                "expected reply_in_thread=true for {:?}",
                call.body
            );
        }
    }

    // 7. Pure group mode (group_reply_in_thread = false): replies stay in main group chat
    calls.lock().unwrap().clear();
    let mut pure_provider = provider.clone();
    pure_provider.agent_config = Some(ImProviderAgentConfig {
        group_reply_in_thread: Some(false),
        ..Default::default()
    });
    assert!(!pure_provider.effective_group_reply_in_thread());

    let pure_mgr = send_manager_natural_reply_with_receipt(
        &client,
        &pure_provider,
        &main_event,
        "纯群模式回复",
        &service.message_log_store,
        None,
    )
    .await;
    assert_eq!(pure_mgr.thread_id, None);
    let pure_card = send_agent_reply_from_work_dir_with_receipt(
        &client,
        &pure_provider,
        &main_event,
        "纯群模式卡片",
        &service.message_log_store,
        None,
    )
    .await;
    assert_eq!(pure_card.thread_id, None);
    let pure_outbound =
        build_im_agent_outbound_context_with_manager(&client, &pure_provider, &main_event, None);
    assert!(!pure_outbound.contains("--reply-in-thread"));

    {
        let recorded = calls.lock().unwrap();
        assert!(
            recorded
                .iter()
                .all(|c| c.body.get("reply_in_thread").and_then(|v| v.as_bool()) != Some(true)),
            "pure group mode must never set reply_in_thread=true: {recorded:?}"
        );
    }

    // 8. Existing thread (thread_id.is_some()) ALWAYS replies in thread even when switch is false
    calls.lock().unwrap().clear();
    let existing_thread_event = make_feishu_group_event(
        &pure_provider.id,
        "oc_team_1",
        "om_leaf_9",
        "@_user_1 follow up",
        Some("omt_existing_9"),
        Some("om_root_9"),
        200,
    );
    let _ = send_manager_natural_reply_with_receipt(
        &client,
        &pure_provider,
        &existing_thread_event,
        "话题内续聊",
        &service.message_log_store,
        None,
    )
    .await;
    let existing_outbound = build_im_agent_outbound_context_with_manager(
        &client,
        &pure_provider,
        &existing_thread_event,
        None,
    );
    assert!(existing_outbound.contains("--reply-to 'om_leaf_9' --reply-in-thread"));
    {
        let recorded = calls.lock().unwrap();
        assert!(recorded.iter().any(|c| {
            c.path.ends_with("/im/v1/messages/om_leaf_9/reply") && c.body["reply_in_thread"] == true
        }));
    }

    // 9. P2P direct chat is completely unaffected even when group_reply_in_thread = true
    calls.lock().unwrap().clear();
    let mut p2p_event = main_event.clone();
    p2p_event.source.chat_type = Some("p2p".to_string());
    let _ = send_manager_natural_reply_with_receipt(
        &client,
        &provider,
        &p2p_event,
        "私聊回复",
        &service.message_log_store,
        None,
    )
    .await;
    let p2p_outbound =
        build_im_agent_outbound_context_with_manager(&client, &provider, &p2p_event, None);
    assert!(!p2p_outbound.contains("--reply-in-thread"));
    {
        let recorded = calls.lock().unwrap();
        assert!(recorded
            .iter()
            .all(|c| c.body.get("reply_in_thread").and_then(|v| v.as_bool()) != Some(true)));
    }

    server.abort();
}

#[tokio::test]
async fn im_send_and_manager_worker_auto_capture_feishu_thread_binding() {
    let temp = tempfile::tempdir().unwrap();
    let _guard = EnvGuard::set_data_dir(temp.path());
    std::env::set_var("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
    let service = Arc::new(ImGatewayService::new(temp.path()));
    let (base_url, calls, server) = spawn_fake_feishu_auto_thread_server("group").await;

    let mut provider = test_provider();
    provider.id = "feishu-send-auto".to_string();
    provider.base_url = Some(base_url.clone());
    provider.app_id = Some("cli_send".to_string());
    provider.secret_ref = Some("sec_send".to_string());
    provider.owner_open_id = Some("ou_owner".to_string());
    service.provider_store.add(provider.clone()).unwrap();

    // 1. Manager sends 1-line immediate ack via `im send --reply-to om_ack_root --reply-in-thread`
    let send_resp = handle_messages_send_body(
        &service,
        SendMessageRequest {
            require_native: false,
            provider_id: Some(provider.id.clone()),
            target_id: None,
            msg_type: "text".to_string(),
            content: serde_json::Value::Null,
            text: None,
            card: None,
            image: None,
            rich_card: None,
            destination: Some(SendDestinationRequest::Direct {
                receive_id_type: "chat_id".to_string(),
                receive_id: "oc_group_ack".to_string(),
            }),
            parts: vec![SendPartRequest::Post {
                text: "收到，马上派发 Worker 处理".to_string(),
            }],
            reply_to_message_id: Some("om_ack_root".to_string()),
            reply_in_thread: true,
            idempotency_key: None,
            follow_ups: Vec::new(),
        },
    )
    .await;
    assert_eq!(send_resp.status(), StatusCode::OK);
    let body_bytes = send_resp.into_body().collect().await.unwrap().to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
    assert_eq!(body_json["receipts"][0]["thread_id"], "omt_for_om_ack_root");

    // FeishuThreadBinding is automatically persisted in group_context_store!
    let binding = service
        .group_context_store
        .feishu_thread_binding(&provider.id, "oc_group_ack", "omt_for_om_ack_root")
        .unwrap()
        .expect("auto-thread binding persisted from im send");
    assert_eq!(binding.root_message_id, "om_ack_root");
    assert_eq!(
        binding.derived_session_key,
        "im:feishu-send-auto:group:oc_group_ack:thread:root:om_ack_root"
    );
    assert_eq!(binding.source_kind, "auto_thread");
    assert_eq!(binding.state, "ready");

    // 2. Worker progress card spawned with im_reply_in_thread = true (before any ack)
    //    replies with reply_in_thread = true, persists FeishuThreadBinding, and updates task.im_thread_id!
    let mut worker_task = crate::im_gateway::ManagerTask {
        task_id: "wt_auto_thr".to_string(),
        provider_id: provider.id.clone(),
        parent_session_key: "im:feishu-send-auto:group:oc_group_ack:thread:root:om_worker_root"
            .to_string(),
        worker_session_key: "mgr-worker:feishu-send-auto:wt_auto_thr".to_string(),
        name: "Auto Thread Worker".to_string(),
        role: crate::im_gateway::ManagerTaskRole::Worker,
        depth: 1,
        runner_id: "Codex".to_string(),
        adapter: "codex".to_string(),
        model: None,
        reasoning_effort: None,
        prompt: "run".to_string(),
        work_dir: temp.path().display().to_string(),
        source_repo_dir: None,
        worktree_path: None,
        worktree_branch: None,
        device_selector: None,
        device_name: None,
        remote_call_id: None,
        status: crate::im_gateway::ManagerTaskStatus::Running,
        im_receive_id_type: Some("chat_id".to_string()),
        im_receive_id: Some("oc_group_ack".to_string()),
        im_reply_to_message_id: Some("om_worker_root".to_string()),
        im_reply_in_thread: true,
        im_thread_id: None,
        progress_card_message_id: None,
        show_progress_card: true,
        notify_parent: true,
        pending_question: None,
        latest_run_id: None,
        summary: None,
        error: None,
        last_event_summary: None,
        adopted_external_session_id: None,
        created_at: 100,
        updated_at: 100,
        started_at: Some(100),
        finished_at: None,
    };
    service.manager_store.create_task(&worker_task).unwrap();
    let card_msg_id = manager::progress_card::start_and_bind_worker_progress_card(
        &service,
        &provider,
        &mut worker_task,
    )
    .await
    .expect("worker progress card sent");
    assert!(!card_msg_id.is_empty());

    // Worker card sent reply_in_thread = true to om_worker_root
    {
        let recorded = calls.lock().unwrap();
        assert!(recorded.iter().any(|c| {
            c.path.ends_with("/im/v1/messages/om_worker_root/reply")
                && c.body["reply_in_thread"] == true
        }));
    }
    // Task im_thread_id was backfilled from SendResult.thread_id
    let persisted_task = service
        .manager_store
        .get_task("wt_auto_thr")
        .unwrap()
        .unwrap();
    assert_eq!(
        persisted_task.im_thread_id.as_deref(),
        Some("omt_for_om_worker_root")
    );
    // FeishuThreadBinding was also persisted for seamless user follow-up inside the thread!
    let worker_binding = service
        .group_context_store
        .feishu_thread_binding(&provider.id, "oc_group_ack", "omt_for_om_worker_root")
        .unwrap()
        .expect("worker progress card persisted auto-thread binding");
    assert_eq!(worker_binding.root_message_id, "om_worker_root");
    assert_eq!(
        worker_binding.derived_session_key,
        "im:feishu-send-auto:group:oc_group_ack:thread:root:om_worker_root"
    );

    // Whitespace im_thread_id is a clean no-op
    service
        .manager_store
        .set_im_thread_id("wt_auto_thr", "   ", 101)
        .unwrap();
    assert_eq!(
        service
            .manager_store
            .get_task("wt_auto_thr")
            .unwrap()
            .unwrap()
            .im_thread_id
            .as_deref(),
        Some("omt_for_om_worker_root")
    );

    // 3. send_agent_reply_and_capture_auto_thread persists binding from direct/error reply
    let err_event = make_feishu_group_event(
        &provider.id,
        "oc_group_ack",
        "om_err_root",
        "@_user_1 trigger",
        None,
        None,
        150,
    );
    let client = service.provider_client(&provider);
    send_agent_reply_and_capture_auto_thread(
        &client,
        &provider,
        &err_event,
        "错误提示自动建话题",
        &service.message_log_store,
        &service.group_context_store,
        None,
    )
    .await;
    let err_binding = service
        .group_context_store
        .feishu_thread_binding(&provider.id, "oc_group_ack", "omt_for_om_err_root")
        .unwrap()
        .expect("error reply persisted auto-thread binding");
    assert_eq!(err_binding.root_message_id, "om_err_root");

    // 4. Manager callback delivery with im_reply_in_thread = true captures thread_id into FeishuThreadBinding
    let cb_route = manager::callbacks::CallbackRoute {
        im_receive_id_type: Some("chat_id".to_string()),
        im_receive_id: Some("oc_group_ack".to_string()),
        im_reply_to_message_id: Some("om_cb_root".to_string()),
        im_reply_in_thread: true,
        im_thread_id: None,
    }
    .normalized();
    assert_eq!(cb_route.thread_reply_target(), Some("om_cb_root"));
    manager::callbacks::deliver_manager_callback_to_im(
        &service,
        &provider,
        &cb_route,
        "im:feishu-send-auto:group:oc_group_ack:thread:root:om_cb_root",
        &[],
        "Worker 已完成",
        false,
    )
    .await;
    let cb_binding = service
        .group_context_store
        .feishu_thread_binding(&provider.id, "oc_group_ack", "omt_for_om_cb_root")
        .unwrap()
        .expect("callback delivery persisted auto-thread binding");
    assert_eq!(cb_binding.root_message_id, "om_cb_root");

    server.abort();
}

#[tokio::test]
async fn concurrent_main_chat_mentions_isolate_sessions_and_thread_followups_resume_same_session() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let (base_url, _calls, server) = spawn_fake_feishu_auto_thread_server("group").await;
    let feishu = Arc::new(crate::im_gateway::feishu::FeishuProvider::new());
    let client = ImProviderClient::Feishu(feishu);

    let mut provider = test_provider();
    provider.id = "feishu-multi-at".to_string();
    provider.base_url = Some(base_url);
    provider.app_id = Some("cli_multi".to_string());
    provider.secret_ref = Some("sec_multi".to_string());

    // Group-level work_dir & runner_id set on main group session
    let ambient = make_feishu_group_event(
        &provider.id,
        "oc_team",
        "om_ambient_0",
        "大家看下服务监控",
        None,
        None,
        1,
    );
    let mut ambient_no_mention = ambient.clone();
    ambient_no_mention
        .message
        .as_mut()
        .unwrap()
        .mentions
        .clear();
    assert!(matches!(
        prepare_group_inbound_dispatch(&client, &provider, &ambient_no_mention, &store, false)
            .await
            .unwrap(),
        GroupInboundDispatch::Ambient
    ));
    let group_key =
        crate::im_gateway::group_context::build_group_session_key(&provider.id, "oc_team");
    store
        .set_work_dir_by_session(&group_key, "/tmp/shared-group-repo") // windows-pitfall-ok: opaque stored string fixture
        .unwrap();
    store
        .set_runner_id_by_session(&group_key, "traex-group")
        .unwrap();

    // Two concurrent @bot messages in main chat -> DISTINCT isolated auto-thread session keys!
    let alice_ev = make_feishu_group_event(
        &provider.id,
        "oc_team",
        "om_alice",
        "@_user_1 查一下告警 A",
        None,
        None,
        2,
    );
    let bob_ev = make_feishu_group_event(
        &provider.id,
        "oc_team",
        "om_bob",
        "@_user_1 写个 SQL B",
        None,
        None,
        3,
    );

    let GroupInboundDispatch::Dispatch(alice_dispatch) =
        prepare_group_inbound_dispatch(&client, &provider, &alice_ev, &store, false)
            .await
            .unwrap()
    else {
        panic!("expected alice dispatch");
    };
    let GroupInboundDispatch::Dispatch(bob_dispatch) =
        prepare_group_inbound_dispatch(&client, &provider, &bob_ev, &store, false)
            .await
            .unwrap()
    else {
        panic!("expected bob dispatch");
    };

    assert_eq!(
        alice_dispatch.session_key,
        "im:feishu-multi-at:group:oc_team:thread:root:om_alice"
    );
    assert_eq!(
        bob_dispatch.session_key,
        "im:feishu-multi-at:group:oc_team:thread:root:om_bob"
    );
    assert_ne!(alice_dispatch.session_key, bob_dispatch.session_key);
    // Both inherit group work_dir & runner_id AND group metadata on Turn 1 before thread binding even exists
    assert_eq!(
        store
            .binding_by_session(&alice_dispatch.session_key)
            .unwrap()
            .expect("parent group metadata fallback")
            .chat_id,
        "oc_team"
    );
    // Unbound existing thread falls back to build_group_thread_session_key
    let unbound_thread_ev = make_feishu_group_event(
        &provider.id,
        "oc_team",
        "om_unbound_leaf",
        "@_user_1 hello",
        Some("omt_unbound_99"),
        Some("om_unbound_root"),
        3,
    );
    assert_eq!(
        group_dispatch_session_key_with_store(&provider, &unbound_thread_ev, &store).as_deref(),
        Some("im:feishu-multi-at:group:oc_team:thread:omt_unbound_99")
    );
    assert_eq!(
        group_dispatch_session_key(&provider, &alice_ev).as_deref(),
        Some("im:feishu-multi-at:group:oc_team:thread:root:om_alice")
    );
    assert_eq!(
        store
            .work_dir_by_session(&alice_dispatch.session_key)
            .unwrap(),
        Some(PathBuf::from("/tmp/shared-group-repo")) // windows-pitfall-ok: opaque stored string fixture
    );
    assert_eq!(
        store
            .runner_id_by_session(&bob_dispatch.session_key)
            .unwrap()
            .as_deref(),
        Some("traex-group")
    );

    // First reply creates Feishu thread `omt_alice` -> binding persisted
    capture_auto_thread_binding_from_event(
        &store,
        &provider,
        &alice_ev,
        Some("omt_alice"),
        Some(&alice_dispatch.session_key),
        Some("traex-group"),
        Some("traex"),
        Some("ext_alice_thread"),
    );

    // Alice replies inside `omt_alice` -> BOTH live mailbox lookup AND prepare_group_inbound_dispatch
    // seamlessly resolve to the EXACT SAME session key (`...:thread:root:om_alice`)!
    let alice_followup = make_feishu_group_event(
        &provider.id,
        "oc_team",
        "om_alice_2",
        "@_user_1 顺便查下昨天的日志",
        Some("omt_alice"),
        Some("om_alice"),
        4,
    );
    assert_eq!(
        group_dispatch_session_key_with_store(&provider, &alice_followup, &store).as_deref(),
        Some("im:feishu-multi-at:group:oc_team:thread:root:om_alice")
    );
    let GroupInboundDispatch::Dispatch(followup_dispatch) =
        prepare_group_inbound_dispatch(&client, &provider, &alice_followup, &store, false)
            .await
            .unwrap()
    else {
        panic!("expected followup dispatch");
    };
    assert_eq!(followup_dispatch.session_key, alice_dispatch.session_key);
    assert_eq!(followup_dispatch.message_text, "顺便查下昨天的日志");
    assert!(followup_dispatch.thread_anchor_message_id.is_none());

    // Direct mode also keeps Turn 1 and Turn 2 session keys 100% aligned!
    let mut direct_provider = provider.clone();
    direct_provider.agent_config = Some(ImProviderAgentConfig {
        mode: Some(crate::im_gateway::types::ImProviderAgentMode::Direct),
        ..Default::default()
    });
    assert_eq!(
        group_dispatch_session_key_with_store(&direct_provider, &alice_ev, &store).as_deref(),
        Some("im:feishu-multi-at:direct:group:oc_team:thread:root:om_alice")
    );
    assert_eq!(
        group_dispatch_session_key_with_store(&direct_provider, &alice_followup, &store).as_deref(),
        Some("im:feishu-multi-at:direct:group:oc_team:thread:root:om_alice")
    );

    server.abort();
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn event_loop_auto_creates_thread_binding_and_resumes_same_external_session_on_followup() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let _guard = EnvGuard::set_data_dir(temp.path());
    std::env::set_var("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
    let service = ImGatewayService::new(temp.path());
    let (base_url, calls, server) = spawn_fake_feishu_auto_thread_server("group").await;

    let invocation_log = temp.path().join("runner_args.log");
    let runner_path = temp.path().join("mock-auto-thread-runner");
    std::fs::write(
        &runner_path,
        format!(
            "#!/usr/bin/env sh\nprintf '%s\\n' \"$*\" >> '{}'\ncat >/dev/null\nprintf '%s\\n' '{{\"type\":\"thread.started\",\"thread_id\":\"ext-auto-thread-1\"}}'\nprintf '%s\\n' '{{\"type\":\"assistant_final\",\"content\":\"AUTO_THREAD_OK\"}}'\nprintf '%s\\n' '{{\"type\":\"turn.completed\",\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}'\n",
            invocation_log.display()
        ),
    )
    .unwrap();
    let mut permissions = std::fs::metadata(&runner_path).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&runner_path, permissions).unwrap();

    let mut agent = service.agent_config_store.load();
    agent.enabled = true;
    agent.runner = Some(bifrost_agent::AgentRunnerMode::Custom("codex".to_string()));
    service.agent_config_store.save(&agent).unwrap();
    let mut cli = crate::im_gateway::external_cli::ExternalCliGatewayConfig::default();
    let runner = cli
        .runners
        .get_mut(crate::im_gateway::external_cli::DEFAULT_CODEX_RUNNER_ID)
        .unwrap();
    runner.enabled = true;
    runner.adapter = crate::im_gateway::external_cli::TRAEX_ADAPTER.to_string();
    runner.inject_bifrost_tools = false;
    runner.adapter_config.executable = Some(runner_path.display().to_string());
    service.external_cli_config_store.save(cli).unwrap();

    let mut provider = test_provider();
    provider.id = "feishu-e2e-auto-thr".to_string();
    provider.base_url = Some(base_url);
    provider.app_id = Some("cli_e2e_thr".to_string());
    provider.secret_ref = Some("sec_e2e_thr".to_string());
    provider.owner_open_id = Some("ou_owner".to_string());
    provider.agent_config = None; // Default: Manager mode + group_reply_in_thread = true
    service.provider_store.add(provider.clone()).unwrap();

    let (tx, rx) = mpsc::unbounded_channel();
    let handle = tokio::spawn(run_event_loop_with_options(
        rx,
        ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider())),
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
            manager_context: None,
            owner_approval: None,
            thread_triage_evaluator: None,
        },
    ));

    // Turn 1: @Bot in main group chat (thread_id = None) -> auto-creates Feishu thread!
    tx.send(make_feishu_group_event(
        &provider.id,
        "oc_e2e_grp",
        "om_e2e_root",
        "@_user_1 first question",
        None,
        None,
        10,
    ))
    .unwrap();

    // Wait for Turn 1 auto-thread binding to be persisted
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if service
                .group_context_store
                .feishu_thread_binding(&provider.id, "oc_e2e_grp", "omt_for_om_e2e_root")
                .ok()
                .flatten()
                .is_some()
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("auto-thread binding was not persisted after Turn 1");

    // Wait until Turn 1 session finishes
    let auto_session_key = format!(
        "im:{}:group:oc_e2e_grp:thread:root:om_e2e_root",
        provider.id
    );
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if !service
                .agent_session_manager
                .is_session_active(&auto_session_key)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Turn 1 did not finish");

    // Turn 2: user follows up inside the newly created thread `omt_for_om_e2e_root`
    tx.send(make_feishu_group_event(
        &provider.id,
        "oc_e2e_grp",
        "om_e2e_followup",
        "@_user_1 follow up question",
        Some("omt_for_om_e2e_root"),
        Some("om_e2e_root"),
        20,
    ))
    .unwrap();
    drop(tx);
    handle.await.unwrap();

    // Wait for Turn 2's spawned background reply task to complete its Feishu reply call.
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if calls.lock().unwrap().iter().any(|c| {
                c.path.ends_with("/im/v1/messages/om_e2e_followup/reply")
                    && c.body["reply_in_thread"] == true
            }) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Turn 2 did not send its reply in time");

    // Verify Turn 1 created thread with reply_in_thread = true and Turn 2 replied in thread
    {
        let recorded = calls.lock().unwrap();
        assert!(recorded.iter().any(|c| {
            c.path.ends_with("/im/v1/messages/om_e2e_root/reply")
                && c.body["reply_in_thread"] == true
        }));
        assert!(recorded.iter().any(|c| {
            c.path.ends_with("/im/v1/messages/om_e2e_followup/reply")
                && c.body["reply_in_thread"] == true
        }));
    }

    // Verify Turn 2 resumed the exact same external thread (`ext-auto-thread-1`)!
    let logged = std::fs::read_to_string(&invocation_log).expect("read runner invocation log");
    let exec_lines: Vec<&str> = logged
        .lines()
        .filter(|line| line.contains(" exec "))
        .collect();
    assert_eq!(exec_lines.len(), 2, "expected 2 exec invocations: {logged}");
    assert!(
        exec_lines[1].contains("exec resume") && exec_lines[1].contains("ext-auto-thread-1"),
        "expected Turn 2 to resume ext-auto-thread-1, got: {}",
        exec_lines[1]
    );

    server.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn manager_failure_reply_creates_auto_thread_and_worker_spawn_hydrates_thread_id() {
    let temp = tempfile::tempdir().unwrap();
    let _guard = EnvGuard::set_data_dir(temp.path());
    std::env::set_var("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
    let service = Arc::new(ImGatewayService::new(temp.path()));
    let (base_url, calls, server) = spawn_fake_feishu_auto_thread_server("group").await;

    let missing_runner = temp.path().join("nonexistent-auto-thread-runner");

    let mut agent = service.agent_config_store.load();
    agent.enabled = true;
    agent.runner = Some(bifrost_agent::AgentRunnerMode::Custom("codex".to_string()));
    service.agent_config_store.save(&agent).unwrap();
    let mut cli = crate::im_gateway::external_cli::ExternalCliGatewayConfig::default();
    let runner = cli
        .runners
        .get_mut(crate::im_gateway::external_cli::DEFAULT_CODEX_RUNNER_ID)
        .unwrap();
    runner.enabled = true;
    runner.adapter = crate::im_gateway::external_cli::TRAEX_ADAPTER.to_string();
    runner.inject_bifrost_tools = false;
    runner.adapter_config.executable = Some(missing_runner.display().to_string());
    service.external_cli_config_store.save(cli).unwrap();

    let mut provider = test_provider();
    // Use the detached simulation transport. Live injection and dispatch
    // are separately asserted forbidden in security::tests::console_http_and_live_task_gate_reject_stale_or_indirect_calls.
    provider.event_connection_enabled = false;
    provider.id = "feishu-mgr-fail-thr".to_string();
    provider.base_url = Some(base_url);
    provider.app_id = Some("cli_mgr_fail".to_string());
    provider.secret_ref = Some("sec_mgr_fail".to_string());
    provider.owner_open_id = Some("ou_owner".to_string());
    provider.agent_config = None; // Manager mode + group_reply_in_thread = true
    service.provider_store.add(provider.clone()).unwrap();

    let (tx, rx) = mpsc::unbounded_channel();
    let handle = tokio::spawn(run_event_loop_with_options(
        rx,
        ImProviderClient::Feishu(Arc::clone(service.connection_manager.feishu_provider())),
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
            manager_context: Some(EventLoopManagerContext {
                data_dir: temp.path().to_path_buf(),
                proxy_port: None,
                manager_store: Arc::clone(&service.manager_store),
                service: Some(Arc::clone(&service)),
            }),
            owner_approval: None,
            thread_triage_evaluator: None,
        },
    ));

    // Trigger failing Manager turn in main group chat -> failure reply uses reply_in_thread=true & persists binding
    tx.send(make_feishu_group_event(
        &provider.id,
        "oc_fail_grp",
        "om_fail_root",
        "@_user_1 run failing command",
        None,
        None,
        10,
    ))
    .unwrap();
    // Also trigger a cross-group quote rejection -> error reply uses reply_in_thread=true & persists binding
    let mut cross_quote = make_feishu_group_event(
        &provider.id,
        "oc_fail_grp",
        "om_cross_root",
        "@_user_1 summarize quoted",
        None,
        None,
        11,
    );
    cross_quote.message.as_mut().unwrap().parent_id = Some("om_cross_group".to_string());
    tx.send(cross_quote).unwrap();
    drop(tx);
    handle.await.unwrap();

    {
        let recorded = calls.lock().unwrap();
        assert!(recorded.iter().any(|c| {
            c.path.ends_with("/im/v1/messages/om_fail_root/reply")
                && c.body["reply_in_thread"] == true
        }));
        assert!(recorded.iter().any(|c| {
            c.path.ends_with("/im/v1/messages/om_cross_root/reply")
                && c.body["reply_in_thread"] == true
        }));
    }
    let binding = service
        .group_context_store
        .feishu_thread_binding(&provider.id, "oc_fail_grp", "omt_for_om_fail_root")
        .unwrap()
        .expect("manager failure reply persisted auto-thread binding");
    assert_eq!(binding.root_message_id, "om_fail_root");

    // Verify lookup by root message returns the persisted thread ID (used by handle_spawn_task hydration)
    let by_root = service
        .group_context_store
        .feishu_thread_binding_by_root_message(&provider.id, "oc_fail_grp", "om_fail_root")
        .unwrap()
        .expect("binding lookup by root");
    assert_eq!(by_root.feishu_thread_id, "omt_for_om_fail_root");

    // Verify POST /manager/tasks/spawn with replyInThread=true automatically hydrates imThreadId from binding
    let spawn_payload = serde_json::json!({
        "prompt": "do background check",
        "name": "Hydrate Thread Worker",
        "providerId": provider.id,
        "parentSessionKey": format!("im:{}:group:oc_fail_grp:thread:root:om_fail_root", provider.id),
        "receiveIdType": "chat_id",
        "receiveId": "oc_fail_grp",
        "replyToMessageId": "om_fail_root",
        "replyInThread": true,
        "workDir": temp.path().display().to_string(),
        "silent": true,
        "notifyParent": false
    });
    let spawn_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let spawn_addr = spawn_listener.local_addr().unwrap();
    let svc_clone = Arc::clone(&service);
    let spawn_srv = tokio::spawn(async move {
        if let Ok((stream, _)) = spawn_listener.accept().await {
            let _ = http1::Builder::new()
                .serve_connection(
                    TokioIo::new(stream),
                    service_fn(move |req: Request<Incoming>| {
                        let svc = Arc::clone(&svc_clone);
                        async move {
                            let resp = manager::handle_manager(req, &svc, "/tasks/spawn").await;
                            Ok::<_, hyper::Error>(resp)
                        }
                    }),
                )
                .await;
        }
    });
    let spawn_http = reqwest::Client::builder().no_proxy().build().unwrap();
    let spawn_resp = spawn_http
        .post(format!(
            "http://127.0.0.1:{}/_bifrost/api/im-gateway/manager/tasks/spawn",
            spawn_addr.port()
        ))
        .json(&spawn_payload)
        .send()
        .await
        .expect("spawn request");
    assert_eq!(spawn_resp.status(), reqwest::StatusCode::ACCEPTED);
    let spawn_json: serde_json::Value = spawn_resp.json().await.unwrap();
    assert_eq!(spawn_json["task"]["imReplyInThread"], true);
    assert_eq!(spawn_json["task"]["imThreadId"], "omt_for_om_fail_root");
    spawn_srv.abort();

    server.abort();
}
