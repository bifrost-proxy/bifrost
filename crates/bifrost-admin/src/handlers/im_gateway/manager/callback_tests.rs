use super::*;

#[test]
fn format_manager_callback_prompt_and_fallback_include_key_fields() {
    let notices = vec![WorkerCallbackNotice {
        result_id: None,
        task_id: "wt_abc".to_string(),
        name: "Fix tests".to_string(),
        status: ManagerTaskStatus::Completed,
        runner_id: "codex".to_string(),
        work_dir: std::env::temp_dir().join("repo").display().to_string(),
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
fn codex_worker_results_preserve_turns_after_debounce_and_never_reuse_a_previous_summary() {
    use crate::im_gateway::manager_store::sample_task;
    let temp = tempfile::tempdir().unwrap();
    let service = ImGatewayService::new(temp.path());
    let mut task = sample_task("wt_turn", "feishu-test", ManagerTaskStatus::Completed);
    task.summary = Some("stale".into());
    service.manager_store.create_task(&task).unwrap();
    let turn = |id: Option<&str>, text: &str| {
        Some(FinishedWorkerTurn {
            status: ManagerTaskStatus::Completed,
            run_id: id.map(str::to_owned),
            output: text.to_owned(),
        })
    };
    let unbound = turn_notice(&service, &task, turn(Some("missing"), "unbound"));
    assert!(unbound.result_id.is_none());

    super::super::http_tests::add_feishu_provider(
        &service,
        &task.provider_id,
        "http://127.0.0.1:9",
        Some(crate::im_gateway::types::ImProviderAgentMode::Manager),
        None,
    );
    let mut agent = service.agent_config_store.load();
    agent.runner = Some(bifrost_agent::AgentRunnerMode::Custom(
        "callback-test".into(),
    ));
    service.agent_config_store.save(&agent).unwrap();
    let mut config = service.external_cli_config_store.load();
    let mut settings = crate::im_gateway::external_cli::ExternalCliAgentSettings {
        enabled: true,
        adapter: "codex".into(),
        ..Default::default()
    };
    config
        .runners
        .insert("callback-test".into(), settings.clone());
    service
        .external_cli_config_store
        .save(config.clone())
        .unwrap();

    let first = "🚀".repeat(600);
    let second = format!("{first}地址在结尾");
    let mut notices = vec![];
    let a = turn_notice(&service, &task, turn(Some("one"), &first));
    let b = turn_notice(&service, &task, turn(Some("two"), &second));
    for notice in [a, b.clone(), b] {
        upsert_coalesced_notice(&mut notices, notice);
    }
    assert_eq!(notices.len(), 2);
    let render = |n: &WorkerCallbackNotice| {
        serde_json::from_str::<serde_json::Value>(&codex_callback_update(n)).unwrap()
    };
    assert_eq!(render(&notices[0])["truncated"], false);
    let update = render(&notices[1]);
    assert_eq!(update["truncated"], true);
    assert_eq!(update["preview"], first);
    assert_eq!(update["resultId"], "two");
    assert!(!update.to_string().contains("地址"));
    assert_eq!(
        service
            .manager_store
            .worker_result("wt_turn", "two")
            .unwrap(),
        Some(second)
    );
    let blank = turn_notice(&service, &task, turn(Some("blank"), ""));
    assert_eq!(render(&blank)["preview"], "");
    let failed = turn_notice(
        &service,
        &task,
        Some(FinishedWorkerTurn {
            status: ManagerTaskStatus::Failed,
            run_id: None,
            output: "failed to launch".into(),
        }),
    );
    assert_eq!(render(&failed)["status"], "failed");
    assert_eq!(
        service
            .manager_store
            .worker_result("wt_turn", failed.result_id.as_deref().unwrap())
            .unwrap()
            .as_deref(),
        Some("failed to launch")
    );

    settings.adapter_config.transport =
        Some(crate::im_gateway::external_cli::ExternalCliTransport::Exec);
    config.runners.insert("callback-test".into(), settings);
    service.external_cli_config_store.save(config).unwrap();
    let legacy = turn_notice(&service, &task, turn(Some("exec"), "ignored"));
    assert_eq!(legacy.summary, task.summary);
    assert!(
        legacy.result_id.is_none()
            && service
                .manager_store
                .worker_result("wt_turn", "exec")
                .unwrap()
                .is_none()
    );
}

#[test]
fn upsert_coalesced_notice_deduplicates_same_task_and_status() {
    let mut notices = Vec::new();
    let make = |task_id: &str, status: ManagerTaskStatus, summary: &str| WorkerCallbackNotice {
        result_id: None,
        task_id: task_id.to_string(),
        name: "Task".to_string(),
        status,
        runner_id: "codex".to_string(),
        work_dir: std::env::temp_dir().display().to_string(),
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
        im_reply_in_thread: true,
        im_thread_id: Some("omt_a".to_string()),
    }
    .normalized();
    let thread_b = CallbackRoute {
        im_receive_id_type: Some("chat_id".to_string()),
        im_receive_id: Some("oc_1".to_string()),
        im_reply_to_message_id: Some("om_b".to_string()),
        im_reply_in_thread: true,
        im_thread_id: Some("omt_b".to_string()),
    }
    .normalized();
    let main_chat_with_quote = CallbackRoute {
        im_receive_id_type: Some("chat_id".to_string()),
        im_receive_id: Some("oc_1".to_string()),
        im_reply_to_message_id: Some("om_quote".to_string()),
        im_reply_in_thread: false,
        im_thread_id: None,
    }
    .normalized();
    let main_chat_plain = CallbackRoute {
        im_receive_id_type: Some("chat_id".to_string()),
        im_receive_id: Some("oc_1".to_string()),
        im_reply_to_message_id: None,
        im_reply_in_thread: false,
        im_thread_id: Some("   ".to_string()),
    }
    .normalized();

    assert_ne!(thread_a, thread_b);
    assert_ne!(thread_a, main_chat_with_quote);
    assert_eq!(main_chat_with_quote, main_chat_plain);
    assert_eq!(main_chat_with_quote.thread_reply_target(), None);
    assert_eq!(thread_a.thread_reply_target(), Some("om_a"));
}

#[test]
fn fallback_notice_preserves_long_markdown_tables_without_240_char_truncation() {
    let mut table =
        String::from("### 验证结果汇总\n\n| 模块 | 状态 | 说明 |\n| --- | --- | --- |\n");
    for i in 1..=15 {
        table.push_str(&format!(
                "| **模块 {i}** | ✅ 通过 | 完整保留第 {i} 行内容，绝不在 240 字符处硬截断 Markdown 表格 |\n"
            ));
    }
    assert!(table.chars().count() > 600);

    let notices = vec![WorkerCallbackNotice {
        result_id: None,
        task_id: "wt_table_1".to_string(),
        name: "表格汇报".to_string(),
        status: ManagerTaskStatus::Completed,
        runner_id: "codex".to_string(),
        work_dir: std::env::temp_dir().display().to_string(),
        worktree_branch: None,
        device_name: None,
        summary: Some(table.clone()),
        error: None,
        pending_question: None,
        progress_card_message_id: None,
    }];
    let rendered = format_fallback_user_notice(&notices);
    assert!(rendered.contains(table.trim()));
    assert!(rendered.contains("| **模块 15** | ✅ 通过 |"));
    assert!(!rendered.ends_with('…'));
    assert_eq!(
        callback_markdown_attachment_name(&notices),
        "worker-status-wt_table_1.md"
    );

    let multi = vec![notices[0].clone(), notices[0].clone()];
    assert_eq!(
        callback_markdown_attachment_name(&multi),
        "worker-update.md"
    );
    let guide = callback_markdown_guide_message(&multi, "worker-update.md");
    assert!(guide.contains("wt_table_1"));
    assert!(guide.contains("worker-update.md"));
    let empty_guide = callback_markdown_guide_message(&[], "worker-update.md");
    assert!(empty_guide.contains("worker-update.md"));

    // Single-line error / pending_question / empty fallback notice
    let mut single_line = notices[0].clone();
    single_line.summary = None;
    single_line.pending_question = Some("请选择方案".to_string());
    let rendered_q = format_fallback_user_notice(&[single_line.clone()]);
    assert!(rendered_q.contains("：请选择方案"));
    single_line.pending_question = None;
    let rendered_empty = format_fallback_user_notice(&[single_line]);
    assert!(rendered_empty.contains("：-"));
}

#[tokio::test]
async fn deliver_manager_callback_handles_inline_md_overflow_runtime_230025_and_upload_failure() {
    use http_body_util::{BodyExt, Full};
    use hyper::{body::Bytes, service::service_fn, Request, Response};
    use hyper_util::rt::TokioIo;
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Mutex as StdMutex,
    };

    let calls = Arc::new(StdMutex::new(Vec::<(String, String, String)>::new()));
    let fail_upload = Arc::new(AtomicBool::new(false));
    let force_post_230025 = Arc::new(AtomicBool::new(false));
    let force_card_200860 = Arc::new(AtomicBool::new(false));
    let fail_thread_reply = Arc::new(AtomicBool::new(false));
    let post_seq = Arc::new(AtomicUsize::new(0));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}/open-apis");

    let rec = Arc::clone(&calls);
    let fail_up = Arc::clone(&fail_upload);
    let force_230025 = Arc::clone(&force_post_230025);
    let force_200860 = Arc::clone(&force_card_200860);
    let fail_tr = Arc::clone(&fail_thread_reply);
    let pseq = Arc::clone(&post_seq);
    let server = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let rec = Arc::clone(&rec);
            let fail_up = Arc::clone(&fail_up);
            let force_230025 = Arc::clone(&force_230025);
            let force_200860 = Arc::clone(&force_200860);
            let fail_tr = Arc::clone(&fail_tr);
            let pseq = Arc::clone(&pseq);
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(
                            io,
                            service_fn(move |req: Request<hyper::body::Incoming>| {
                                let rec = Arc::clone(&rec);
                                let fail_up = Arc::clone(&fail_up);
                                let force_230025 = Arc::clone(&force_230025);
                                let force_200860 = Arc::clone(&force_200860);
                                let fail_tr = Arc::clone(&fail_tr);
                                let pseq = Arc::clone(&pseq);
                                async move {
                                    let method = req.method().as_str().to_string();
                                    let path = req
                                        .uri()
                                        .path_and_query()
                                        .map(|pq| pq.as_str().to_string())
                                        .unwrap_or_default();
                                    let bytes = req
                                        .into_body()
                                        .collect()
                                        .await
                                        .map(|c| c.to_bytes())
                                        .unwrap_or_default();
                                    let body_text = String::from_utf8_lossy(&bytes).to_string();
                                    rec.lock()
                                        .unwrap()
                                        .push((method.clone(), path.clone(), body_text.clone()));

                                    let resp = if path.contains("/auth/v3/tenant_access_token") {
                                        serde_json::json!({"code": 0, "tenant_access_token": "tok", "expire": 7200})
                                    } else if path.ends_with("/im/v1/files") {
                                        if fail_up.load(Ordering::SeqCst) {
                                            serde_json::json!({"code": 234001, "msg": "upload denied"})
                                        } else {
                                            serde_json::json!({"code": 0, "data": {"file_key": "file_md_001"}})
                                        }
                                    } else if path.contains("/im/v1/messages") && method == "POST" {
                                        let is_post = body_text.contains("\"msg_type\":\"post\"");
                                        let is_card =
                                            body_text.contains("\"msg_type\":\"interactive\"");
                                        if path.contains("/reply")
                                            && fail_tr.load(Ordering::SeqCst)
                                            && !path.contains("om_root_ok")
                                        {
                                            serde_json::json!({"code": 230011, "msg": "recalled"})
                                        } else if is_post
                                            && force_230025.swap(false, Ordering::SeqCst)
                                        {
                                            serde_json::json!({"code": 230025, "msg": "content length exceeds limit"})
                                        } else if is_card
                                            && force_200860.swap(false, Ordering::SeqCst)
                                        {
                                            serde_json::json!({"code": 200860, "msg": "card content exceeds size limit"})
                                        } else {
                                            let n = pseq.fetch_add(1, Ordering::SeqCst) + 1;
                                            serde_json::json!({"code": 0, "data": {"message_id": format!("om_cb_{n}")}})
                                        }
                                    } else {
                                        serde_json::json!({"code": 0})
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

    let temp = tempfile::tempdir().unwrap();
    let service = Arc::new(ImGatewayService::new(temp.path()));
    let mut provider = crate::handlers::im_gateway::tests::test_provider();
    provider.id = "feishu-cb-overflow".to_string();
    provider.base_url = Some(base_url);
    provider.app_id = Some("cli_cb".to_string());
    provider.secret_ref = Some("sec_cb".to_string());
    provider.owner_open_id = Some("ou_owner".to_string());

    let route = CallbackRoute {
        im_receive_id_type: Some("chat_id".to_string()),
        im_receive_id: Some("oc_chat_1".to_string()),
        im_reply_to_message_id: None,
        im_reply_in_thread: false,
        im_thread_id: None,
    };
    let notice = |id: &str, summary: String| WorkerCallbackNotice {
        result_id: None,
        task_id: id.to_string(),
        name: format!("Task {id}"),
        status: ManagerTaskStatus::Completed,
        runner_id: "codex".to_string(),
        work_dir: std::env::temp_dir().display().to_string(),
        worktree_branch: None,
        device_name: None,
        summary: Some(summary),
        error: None,
        pending_question: None,
        progress_card_message_id: None,
    };

    // Case 1: 1KB Markdown table (>240 chars, <24KB) sends inline completely intact (no file upload)
    let medium_table = format!(
        "| 列A | 列B |\n| --- | --- |\n{}",
        "| **完整行** | 不截断 |\n".repeat(30)
    );
    let n1 = vec![notice("wt_ok1", medium_table.clone())];
    let text1 = format_fallback_user_notice(&n1);
    deliver_manager_callback_to_im(&service, &provider, &route, "im:p:u", &n1, &text1, false).await;
    {
        let recorded = calls.lock().unwrap();
        assert!(!recorded.iter().any(|(_, p, _)| p.ends_with("/im/v1/files")));
        let sent_post = recorded
            .iter()
            .find(|(_, p, b)| p.contains("/im/v1/messages") && b.contains("\"msg_type\":\"post\""))
            .expect("inline post sent");
        assert!(sent_post.2.contains("完整行"));
    }

    // Case 2: Oversized (>24KB) single notice -> uploads worker-status-wt_big.md + sends file + guide bubble
    calls.lock().unwrap().clear();
    let huge_table = format!(
        "| 编号 | 详情 |\n| --- | --- |\n{}",
        "| row | ".to_string() + &"数据".repeat(30) + " |\n"
    );
    let huge_md = huge_table.repeat(180);
    assert!(crate::im_gateway::feishu::feishu_post_markdown_exceeds_limit(&huge_md));
    let n2 = vec![notice("wt_big", huge_md)];
    let text2 = format_fallback_user_notice(&n2);
    let thread_route = CallbackRoute {
        im_receive_id_type: Some("chat_id".to_string()),
        im_receive_id: Some("oc_chat_1".to_string()),
        im_reply_to_message_id: Some("om_thread_root".to_string()),
        im_reply_in_thread: true,
        im_thread_id: Some("omt_1".to_string()),
    };
    deliver_manager_callback_to_im(
        &service,
        &provider,
        &thread_route,
        "im:p:u",
        &n2,
        &text2,
        false,
    )
    .await;
    {
        let recorded = calls.lock().unwrap();
        let upload = recorded
            .iter()
            .find(|(_, p, _)| p.ends_with("/im/v1/files"))
            .expect("md file uploaded");
        assert!(upload.2.contains("worker-status-wt_big.md"));
        assert!(recorded.iter().any(|(_, p, b)| {
            p.contains("/om_thread_root/reply") && b.contains("\"msg_type\":\"file\"")
        }));
        let guide = recorded
            .iter()
            .find(|(_, p, b)| {
                p.contains("/om_thread_root/reply") && b.contains("\"msg_type\":\"post\"")
            })
            .expect("guide post sent");
        assert!(guide.2.contains("worker-status-wt_big.md"));
    }

    // Case 3: Multi-notice + runtime code=230025 -> retries automatically with worker-update.md
    calls.lock().unwrap().clear();
    force_post_230025.store(true, Ordering::SeqCst);
    let multi = vec![
        notice("wt_m1", "第一份摘要".to_string()),
        notice("wt_m2", "第二份摘要".to_string()),
    ];
    let text3 = format_fallback_user_notice(&multi);
    deliver_manager_callback_to_im(&service, &provider, &route, "im:p:u", &multi, &text3, false)
        .await;
    {
        let recorded = calls.lock().unwrap();
        let upload = recorded
            .iter()
            .find(|(_, p, _)| p.ends_with("/im/v1/files"))
            .expect("runtime 230025 triggered md upload");
        assert!(upload.2.contains("worker-update.md"));
        assert!(recorded.iter().any(|(_, p, b)| {
            p.contains("/im/v1/messages") && b.contains("\"msg_type\":\"file\"")
        }));
    }

    // Case 4: Upload fails on oversized payload -> sends syntax-safe degraded notice (never cuts table)
    calls.lock().unwrap().clear();
    fail_upload.store(true, Ordering::SeqCst);
    let table_overflow = format!(
        "开场说明。\n\n| 列1 | 列2 |\n| --- | --- |\n{}",
        "| cell1 | ".to_string() + &"很长的内容".repeat(20) + " |\n"
    )
    .repeat(120);
    let n4 = vec![notice("wt_upfail", table_overflow)];
    let text4 = format_fallback_user_notice(&n4);
    deliver_manager_callback_to_im(&service, &provider, &route, "im:p:u", &n4, &text4, false).await;
    {
        let recorded = calls.lock().unwrap();
        assert!(recorded.iter().any(|(_, p, _)| p.ends_with("/im/v1/files")));
        let degraded = recorded
            .iter()
            .find(|(_, p, b)| p.contains("/im/v1/messages") && b.contains("\"msg_type\":\"post\""))
            .expect("degraded post sent");
        assert!(degraded.2.contains("自动上传 Markdown 文档"));
    }

    // Case 5: General agent_reply (Manager natural reply & standard card) overflow -> reply.md
    calls.lock().unwrap().clear();
    fail_upload.store(false, Ordering::SeqCst);
    let client = service.provider_client(&provider);
    let evt = ImEvent {
        event_id: "ev_reply_big".to_string(),
        provider_id: provider.id.clone(),
        provider_type: crate::im_gateway::types::ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: crate::im_gateway::types::ImEventSource {
            chat_id: Some("oc_chat_1".to_string()),
            chat_type: Some("p2p".to_string()),
            user_id: Some("ou_owner".to_string()),
            ..Default::default()
        },
        message: None,
        received_at: now_ms(),
        raw_digest: None,
    };
    let huge_reply = "段落内容。".repeat(3000);
    let mid1 = send_manager_natural_reply_from_work_dir(
        &client,
        &provider,
        &evt,
        &huge_reply,
        &service.message_log_store,
        None,
    )
    .await;
    assert!(mid1.is_some());
    let mid2 = send_agent_reply_from_work_dir(
        &client,
        &provider,
        &evt,
        &huge_reply,
        &service.message_log_store,
        None,
    )
    .await;
    assert!(mid2.is_some());
    {
        let recorded = calls.lock().unwrap();
        let reply_uploads = recorded
            .iter()
            .filter(|(_, p, b)| p.ends_with("/im/v1/files") && b.contains("reply.md"))
            .count();
        assert_eq!(reply_uploads, 2);
    }

    // Case 6: Runtime card oversize error (code=200860) retries as reply.md;
    // thread reply failure falls back to root_id and direct send for both post & file
    calls.lock().unwrap().clear();
    force_card_200860.store(true, Ordering::SeqCst);
    let mid3 = send_agent_reply_from_work_dir(
        &client,
        &provider,
        &evt,
        "正常长度但服务端返回 200860",
        &service.message_log_store,
        None,
    )
    .await;
    assert!(mid3.is_some());
    {
        let recorded = calls.lock().unwrap();
        assert!(recorded
            .iter()
            .any(|(_, p, b)| p.ends_with("/im/v1/files") && b.contains("reply.md")));
    }

    calls.lock().unwrap().clear();
    fail_thread_reply.store(true, Ordering::SeqCst);
    let mut thread_evt = evt.clone();
    thread_evt.source.message_id = Some("om_recalled_leaf".to_string());
    thread_evt.message = Some(crate::im_gateway::types::ImEventMessage {
        thread_id: Some("omt_fb".to_string()),
        root_id: Some("om_root_ok".to_string()),
        ..Default::default()
    });
    assert!(send_manager_natural_reply_from_work_dir(
        &client,
        &provider,
        &thread_evt,
        &huge_reply,
        &service.message_log_store,
        None,
    )
    .await
    .is_some());
    assert!(send_manager_natural_reply_from_work_dir(
        &client,
        &provider,
        &thread_evt,
        "短回复走 root_id 兜底",
        &service.message_log_store,
        None,
    )
    .await
    .is_some());
    // Direct fallback when even root_id fails in thread
    thread_evt.message.as_mut().unwrap().root_id = Some("om_recalled_root".to_string());
    assert!(send_manager_natural_reply_from_work_dir(
        &client,
        &provider,
        &thread_evt,
        &huge_reply,
        &service.message_log_store,
        None,
    )
    .await
    .is_some());
    // Callback thread fallback to direct send when thread reply fails
    deliver_manager_callback_to_im(
        &service,
        &provider,
        &thread_route,
        "im:p:u",
        &[],
        "线程回调失败兜底直发",
        false,
    )
    .await;
    fail_thread_reply.store(false, Ordering::SeqCst);

    // Feishu non-oversize error path in deliver_manager_callback_to_im
    let mut bad_feishu = provider.clone();
    bad_feishu.base_url = Some("http://127.0.0.1:9/open-apis".to_string());
    deliver_manager_callback_to_im(
        &service,
        &bad_feishu,
        &route,
        "im:p:u",
        &[],
        "err path",
        false,
    )
    .await;

    // Non-Feishu provider error path in deliver_manager_callback_to_im
    let mut weixin_provider = provider.clone();
    weixin_provider.provider_type = crate::im_gateway::types::ImProviderType::Weixin;
    deliver_manager_callback_to_im(
        &service,
        &weixin_provider,
        &route,
        "im:wx:u",
        &[],
        "hello",
        false,
    )
    .await;

    server.abort();
}

#[test]
fn proactive_outbound_detection_matches_session_scope_filters_noise_and_refreshes_across_stores() {
    let temp = tempfile::tempdir().unwrap();
    let service = ImGatewayService::new(temp.path());
    // Simulate a separate `im_gateway` auxiliary worker writing to the same on-disk store.
    let writer_store = ImMessageLogStore::new(temp.path());

    let mut provider = crate::handlers::im_gateway::tests::test_provider();
    provider.id = "feishu-dedup".to_string();
    provider.owner_open_id = Some("ou_owner_1".to_string());
    service.provider_store.add(provider.clone()).unwrap();
    service
        .target_store
        .add(ImTarget {
            id: "tgt_group_1".to_string(),
            provider_id: provider.id.clone(),
            display_name: "Group 1".to_string(),
            receive_id_type: "chat_id".to_string(),
            receive_id: "oc_group_alpha_001".to_string(),
            default_msg_type: "text".to_string(),
            enabled: true,
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();

    let make_log = |id: &str,
                    provider_id: &str,
                    direction: MessageDirection,
                    status: MessageStatus,
                    timestamp: u64,
                    target_id: Option<&str>,
                    msg_type: Option<&str>,
                    trigger: Option<&str>| ImMessageLog {
        id: id.to_string(),
        provider_id: provider_id.to_string(),
        direction,
        status,
        timestamp,
        target_id: target_id.map(str::to_string),
        target_name: None,
        message_id: Some(format!("om_{id}")),
        msg_type: msg_type.map(str::to_string),
        content_preview: Some("body".to_string()),
        content: Some("body".to_string()),
        trigger: trigger.map(str::to_string),
        error: None,
        sender_open_id: None,
        event_id: None,
        reaction_added: None,
    };

    let p2p_route = CallbackRoute {
        im_receive_id_type: Some("chat_id".to_string()),
        im_receive_id: Some("oc_p2p_owner".to_string()),
        im_reply_to_message_id: None,
        im_reply_in_thread: false,
        im_thread_id: None,
    };
    let group_route = CallbackRoute {
        im_receive_id_type: Some("chat_id".to_string()),
        im_receive_id: Some("oc_group_alpha_001".to_string()),
        im_reply_to_message_id: None,
        im_reply_in_thread: false,
        im_thread_id: None,
    };
    let other_dm_route = CallbackRoute {
        im_receive_id_type: Some("open_id".to_string()),
        im_receive_id: Some("ou_other_user".to_string()),
        im_reply_to_message_id: None,
        im_reply_in_thread: false,
        im_thread_id: None,
    };
    let empty_route = CallbackRoute::default();
    let mut no_owner_provider = provider.clone();
    no_owner_provider.owner_open_id = None;
    let base_ts = 10_000u64;
    let baseline = OutboundTurnBaseline {
        started_at_ms: base_ts,
        existing_ids_at_start: HashSet::from(["same_ms_existing".to_string()]),
    };

    // Empty expected IDs never match.
    assert!(!has_proactive_outbound_since(
        &service,
        &no_owner_provider,
        &empty_route,
        "im:feishu-dedup:direct:unknown",
        &baseline,
    ));

    // Seed pre-turn message, same-ms pre-existing message, noise messages, failed send,
    // inbound message, other provider, and another chat sharing the same 8-char prefix.
    for log in [
        make_log(
            "old_msg",
            &provider.id,
            MessageDirection::Outbound,
            MessageStatus::Success,
            base_ts - 1,
            Some("oc_p2p_owner"),
            Some("post"),
            Some("api"),
        ),
        make_log(
            "same_ms_existing",
            &provider.id,
            MessageDirection::Outbound,
            MessageStatus::Success,
            base_ts,
            Some("oc_p2p_owner"),
            Some("post"),
            Some("manager_callback"),
        ),
        make_log(
            "inbound_msg",
            &provider.id,
            MessageDirection::Inbound,
            MessageStatus::Success,
            base_ts + 5,
            Some("oc_p2p_owner"),
            Some("text"),
            Some("websocket"),
        ),
        make_log(
            "failed_msg",
            &provider.id,
            MessageDirection::Outbound,
            MessageStatus::Failed,
            base_ts + 5,
            Some("oc_p2p_owner"),
            Some("post"),
            Some("api"),
        ),
        make_log(
            "ephemeral_noise",
            &provider.id,
            MessageDirection::Outbound,
            MessageStatus::Success,
            base_ts + 5,
            Some("oc_p2p_owner"),
            Some("ephemeral_interactive"),
            Some("agent"),
        ),
        make_log(
            "progress_type_noise",
            &provider.id,
            MessageDirection::Outbound,
            MessageStatus::Success,
            base_ts + 5,
            Some("oc_p2p_owner"),
            Some("progress_card"),
            Some("agent"),
        ),
        make_log(
            "progress_trigger_noise",
            &provider.id,
            MessageDirection::Outbound,
            MessageStatus::Success,
            base_ts + 5,
            Some("oc_p2p_owner"),
            Some("interactive"),
            Some("worker_progress_update"),
        ),
        make_log(
            "schedule_noise",
            &provider.id,
            MessageDirection::Outbound,
            MessageStatus::Success,
            base_ts + 5,
            Some("oc_p2p_owner"),
            Some("post"),
            Some("schedule:cron_1"),
        ),
        make_log(
            "welcome_noise",
            &provider.id,
            MessageDirection::Outbound,
            MessageStatus::Success,
            base_ts + 5,
            Some("oc_p2p_owner"),
            Some("interactive"),
            Some("welcome_p2p"),
        ),
        make_log(
            "online_noise",
            &provider.id,
            MessageDirection::Outbound,
            MessageStatus::Success,
            base_ts + 5,
            Some("oc_p2p_owner"),
            Some("text"),
            Some("online"),
        ),
        make_log(
            "empty_target",
            &provider.id,
            MessageDirection::Outbound,
            MessageStatus::Success,
            base_ts + 5,
            Some("   "),
            Some("post"),
            Some("api"),
        ),
        make_log(
            "other_provider",
            "feishu-other",
            MessageDirection::Outbound,
            MessageStatus::Success,
            base_ts + 5,
            Some("oc_p2p_owner"),
            Some("post"),
            Some("api"),
        ),
        make_log(
            "other_group_same_prefix",
            &provider.id,
            MessageDirection::Outbound,
            MessageStatus::Success,
            base_ts + 5,
            Some("oc_group_alpha_002"),
            Some("post"),
            Some("api:bundle-1"),
        ),
    ] {
        writer_store.add(log).unwrap();
    }

    let sample_notices = vec![WorkerCallbackNotice {
        result_id: None,
        task_id: "wt_dedup_1".to_string(),
        name: "Dedup".to_string(),
        status: ManagerTaskStatus::Completed,
        runner_id: "codex".to_string(),
        work_dir: std::env::temp_dir().display().to_string(),
        worktree_branch: None,
        device_name: None,
        summary: Some("Done".to_string()),
        error: None,
        pending_question: None,
        progress_card_message_id: None,
    }];
    assert!(!has_proactive_outbound_since(
        &service,
        &provider,
        &p2p_route,
        "im:feishu-dedup:direct:ou_owner_1",
        &baseline,
    ));
    assert!(!has_proactive_outbound_since(
        &service,
        &provider,
        &group_route,
        "im:feishu-dedup:group:oc_group_alpha_001",
        &baseline,
    ));
    assert!(resolve_callback_fallback_notice(
        &service,
        &provider,
        &p2p_route,
        "im:feishu-dedup:direct:ou_owner_1",
        &sample_notices,
        &baseline,
        "empty final reply",
    )
    .is_some());

    // Owner alias (`__owner__`) matches owner's P2P DM, but NOT a group chat or another user's DM.
    writer_store
        .add(make_log(
            "owner_send",
            &provider.id,
            MessageDirection::Outbound,
            MessageStatus::Success,
            base_ts + 10,
            Some("__owner__"),
            Some("post"),
            Some("api"),
        ))
        .unwrap();
    assert!(has_proactive_outbound_since(
        &service,
        &provider,
        &p2p_route,
        "im:feishu-dedup:direct:ou_owner_1",
        &baseline,
    ));
    assert!(has_proactive_outbound_since(
        &service,
        &provider,
        &empty_route,
        "im:feishu-dedup:direct:ou_owner_1",
        &baseline,
    ));
    assert!(resolve_callback_fallback_notice(
        &service,
        &provider,
        &p2p_route,
        "im:feishu-dedup:direct:ou_owner_1",
        &sample_notices,
        &baseline,
        "empty final reply",
    )
    .is_none());
    assert!(!has_proactive_outbound_since(
        &service,
        &provider,
        &group_route,
        "im:feishu-dedup:group:oc_group_alpha_001",
        &baseline,
    ));
    assert!(!has_proactive_outbound_since(
        &service,
        &provider,
        &other_dm_route,
        "im:feishu-dedup:direct:ou_other_user",
        &baseline,
    ));
    assert!(!has_proactive_outbound_since(
        &service,
        &provider,
        &p2p_route,
        "im:feishu-dedup:direct:ou_other_user",
        &baseline,
    ));

    // Legacy target_store target ID resolves to group's receive_id (`oc_group_alpha_001`).
    writer_store
        .add(make_log(
            "target_id_send",
            &provider.id,
            MessageDirection::Outbound,
            MessageStatus::Success,
            base_ts + 15,
            Some("tgt_group_1"),
            Some("text"),
            Some("api"),
        ))
        .unwrap();
    assert!(has_proactive_outbound_since(
        &service,
        &provider,
        &group_route,
        "im:feishu-dedup:group:oc_group_alpha_001",
        &baseline,
    ));
}

#[test]
fn synthetic_callback_event_preserves_p2p_thread_and_weixin_dm_recipient() {
    let feishu = ImProviderConfig {
        id: "feishu-cb".into(),
        provider_type: crate::im_gateway::types::ImProviderType::Feishu,
        display_name: "Feishu".into(),
        enabled: true,
        base_url: None,
        app_id: None,
        secret_ref: None,
        owner_open_id: Some("ou_owner".into()),
        owner_auth_enabled: true,
        non_owner_dm_policy: Default::default(),
        event_connection_enabled: true,
        event_types: Vec::new(),
        agent_config: None,
        group_thread_auto_follow: None,
        created_at: 0,
        updated_at: 0,
    };
    let p2p_route = CallbackRoute {
        im_receive_id_type: Some("chat_id".into()),
        im_receive_id: Some("oc_p2p".into()),
        im_reply_to_message_id: Some("om_root".into()),
        im_reply_in_thread: true,
        im_thread_id: Some("omt_p2p_1".into()),
    };
    let ev = build_synthetic_callback_event(
        &feishu,
        &p2p_route,
        "im:feishu-cb:p2p:oc_p2p:thread:omt_p2p_1",
        "done",
    );
    assert_eq!(ev.source.chat_type.as_deref(), Some("p2p"));
    assert_eq!(
        ev.message.as_ref().and_then(|m| m.thread_id.as_deref()),
        Some("omt_p2p_1")
    );

    let mut wx = feishu.clone();
    wx.id = "wx-cb".into();
    wx.provider_type = crate::im_gateway::types::ImProviderType::Weixin;
    wx.owner_open_id = Some("wx_owner".into());
    let wx_route = CallbackRoute {
        im_receive_id_type: Some("user_id".into()),
        im_receive_id: Some("wx_user_b".into()),
        im_reply_to_message_id: None,
        im_reply_in_thread: false,
        im_thread_id: None,
    };
    let wx_ev = build_synthetic_callback_event(&wx, &wx_route, "wx-cb:wx_user_b", "done");
    assert_eq!(wx_ev.source.chat_type.as_deref(), Some("p2p"));
    assert_eq!(wx_ev.source.user_id.as_deref(), Some("wx_user_b"));
}
