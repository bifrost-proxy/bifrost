use super::super::super::{
    callbacks::CallbackTurnOutcome, create_bound_task, http_tests::spawn_fake_feishu_server,
};
use super::*;
use crate::handlers::im_gateway::tests::{EnvVarGuard, IM_GATEWAY_TEST_ENV_LOCK};

fn slow_runner(s: &ImGatewayService, marker: &std::path::Path) {
    use crate::im_gateway::external_cli::{
        ExternalCliAdapterConfig, ExternalCliAgentSettings, ExternalCliDeliveryMode,
    };
    let mut ext = s.external_cli_config_store.load();
    let id = "mock-slow-mail";
    ext.default_runner_id = id.into();
    let script =
        "import pathlib,sys,time; pathlib.Path(sys.argv[1]).touch(); time.sleep(8); print('late')";
    ext.runners.insert(
        id.into(),
        ExternalCliAgentSettings {
            enabled: true,
            adapter: "mock".into(),
            instructions: None,
            adapter_config: ExternalCliAdapterConfig {
                executable: Some(if cfg!(windows) { "python" } else { "python3" }.into()),
                args: vec!["-c".into(), script.into(), marker.display().to_string()],
                ..Default::default()
            },
            inject_bifrost_tools: false,
            skill_paths: vec![],
            delivery_mode: ExternalCliDeliveryMode::FinalReply,
        },
    );
    s.external_cli_config_store.save(ext).unwrap();
    let mut a = s.agent_config_store.load();
    a.enabled = true;
    a.runner = Some(bifrost_agent::AgentRunnerMode::Custom(id.into()));
    s.agent_config_store.save(&a).unwrap();
}

const ROOT: &str = "/_bifrost/api/im-gateway/manager/mailbox";

async fn report(addr: SocketAddr, task: &ManagerTask) -> String {
    let (code, r) = send_http(
        addr,
        Method::POST,
        &format!("{ROOT}/send"),
        Some(json!({
            "fromTaskId":task.task_id,"body":"private-body","topic":"private-topic",
            "kind":"progress","notify":true,"dedupeKey":"one"
        })),
    )
    .await;
    assert_eq!(code, StatusCode::CREATED, "{r}");
    assert_eq!(r["woke"], true);
    r["message"]["mailId"].as_str().unwrap().into()
}

fn check_text(text: &str) {
    for forbidden in [
        "Workspace Mailbox",
        "mail_",
        "worker:",
        "wt_",
        "[progress]",
        "授权邮箱",
        "private-",
        "forged",
    ] {
        assert!(!text.contains(forbidden), "{text}");
    }
    assert!(text.contains("图表导出") && text.contains("进展"), "{text}");
}

#[tokio::test]
async fn mailbox_notice_read_then_timeout_delivers_once_to_feishu() {
    let _lock = IM_GATEWAY_TEST_ENV_LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await;
    let _allow = EnvVarGuard::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
    let _timeout = EnvVarGuard::set("BIFROST_MANAGER_CALLBACK_TIMEOUT_SECS", "5");
    let (endpoint, calls, channel) = spawn_fake_feishu_server().await;
    let d = tempfile::tempdir().unwrap();
    let s = Arc::new(ImGatewayService::new(d.path()));
    let marker = d.path().join("started");
    slow_runner(&s, &marker);
    let mut cfg = provider_with_ws(
        "slowmail",
        ImProviderType::Feishu,
        Some("ou_owner"),
        d.path(),
    );
    cfg.base_url = Some(endpoint);
    cfg.secret_ref = Some("synthetic".into());
    s.provider_store.add(cfg.clone()).unwrap();
    assert_eq!(
        s.provider_store.get(&cfg.id).unwrap().base_url,
        cfg.base_url
    );
    let session = "slowmail:ou_owner";
    let mut task = sample_worker_task("wt_timeout", &cfg.id, session, d.path());
    task.name = "图表导出".into();
    create_bound_task(&s, Some(&cfg), &task).unwrap();
    let (addr, server) = spawn_test_server(s.clone()).await;
    let id = report(addr, &task).await;
    tokio::time::timeout(Duration::from_secs(8), async {
        while !marker.exists() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("callback started");
    let (code, r) = send_http(addr, Method::GET, &format!("{ROOT}/{id}"), None).await;
    assert_eq!(code, StatusCode::OK, "{r}");
    assert_eq!(r["message"]["status"], "read");
    let start = tokio::time::Instant::now();
    while start.elapsed() < Duration::from_secs(7)
        && s.manager_store.mail_state(&id).as_deref() != Some("delivered")
    {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let posts: Vec<_> = calls
        .lock()
        .iter()
        .filter(|(path, _)| path.ends_with("/im/v1/messages"))
        .map(|(_, body)| body.clone())
        .collect();
    assert_eq!(
        posts.len(),
        1,
        "state after read and timeout: {:?}",
        s.manager_store.mail_state(&id)
    );
    assert!(start.elapsed() >= Duration::from_secs(3));
    check_text(posts[0]["content"].as_str().unwrap());
    assert_eq!(
        s.manager_store.mail_state(&id).as_deref(),
        Some("delivered")
    );
    let msg = s
        .manager_store
        .list_mailbox_messages(session, None, 10, now_ms())
        .unwrap()
        .pop()
        .unwrap();
    let route = super::super::resolve_callback_route_for_session(&s, &cfg.id, session);
    let key = CallbackBucketKey {
        provider_id: cfg.id.clone(),
        parent_session_key: session.into(),
        route: route.clone(),
    };
    assert_eq!(
        dispatch_manager_callback_turn_with_mailbox(
            &s,
            &key,
            &route,
            &[],
            &[MailboxCallbackNotice::from_message(&msg)],
            Duration::ZERO
        )
        .await,
        CallbackTurnOutcome::Rejected
    );
    server.abort();
    channel.abort();
}

#[tokio::test]
async fn mailbox_notice_disabled_weixin_preserves_reference_and_hides_payload() {
    let _lock = IM_GATEWAY_TEST_ENV_LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await;
    let _local = EnvVarGuard::set("BIFROST_E2E_ALLOW_WEIXIN_LOOPBACK_BASE_URL", "1");
    let (mock, requests) = crate::im_gateway::weixin::weixin_tests::delivery_mock().await;
    let user = "owner@im.wechat";
    let d = tempfile::tempdir().unwrap();
    let s = Arc::new(ImGatewayService::new(d.path()));
    configure_disabled_runner(&s);
    let mut cfg = provider_with_ws("wxnotice", ImProviderType::Weixin, Some(user), d.path());
    cfg.base_url = mock.base_url.clone();
    cfg.secret_ref = mock.secret_ref;
    cfg.app_id = mock.app_id;
    s.provider_store.add(cfg).unwrap();
    let cfg = s.provider_store.get("wxnotice").unwrap();
    assert_eq!(cfg.base_url, mock.base_url);
    let mut inbound = json!({
        "message_type":1,"message_id":"inbound","from_user_id":user,"context_token":"mock-context","text":"hello"
    });
    s.provider_client(&cfg)
        .weixin()
        .unwrap()
        .accept_inbound(&cfg, &mut inbound)
        .await
        .unwrap();
    use crate::im_gateway::types::{ImEvent, ImEventMessage, ImEventSource, ImMessageReference};
    let mut event = ImEvent {
        provider_id: cfg.id.clone(),
        provider_type: cfg.provider_type,
        event_id: "quoted".into(),
        event_type: "message.receive".into(),
        received_at: now_ms(),
        raw_digest: None,
        source: ImEventSource {
            chat_type: Some("p2p".into()),
            user_id: Some(user.into()),
            chat_id: Some(user.into()),
            ..Default::default()
        },
        message: Some(ImEventMessage::default()),
    };
    let session = session_key_for_provider_event(&cfg, &event);
    let mut task = sample_worker_task("wt_notice", &cfg.id, &session, d.path());
    task.name = "图表导出".into();
    task.im_receive_id = Some(user.into());
    create_bound_task(&s, Some(&cfg), &task).unwrap();
    let (addr, server) = spawn_test_server(s.clone()).await;
    let id = report(addr, &task).await;
    tokio::time::timeout(Duration::from_secs(6), async {
        while s.manager_store.mail_state(&id).as_deref() != Some("delivered") {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("weixin fallback");
    let sent = requests.lock();
    assert_eq!(sent.len(), 1);
    let msg = &sent[0]["msg"];
    let text = msg["item_list"][0]["text_item"]["text"].as_str().unwrap();
    check_text(text);
    assert!(text.starts_with("「图表导出」"));
    assert_eq!(
        s.manager_store.mail_state(&id).as_deref(),
        Some("delivered")
    );
    let mid = msg["client_id"].as_str().unwrap();
    let (anchor, found) = s
        .manager_store
        .resolve_worker_anchor(&cfg.id, &[mid])
        .unwrap()
        .expect("quote maps to task");
    assert_eq!(found.task_id, task.task_id);
    assert_eq!(anchor.chat_id, user);
    assert_eq!(anchor.manager_session_key, session);
    event.message.as_mut().unwrap().reply_to = Some(ImMessageReference {
        message_id: Some(mid.into()),
        created_at_ms: None,
        text: None,
    });
    let ctx = EventLoopManagerContext {
        data_dir: d.path().into(),
        proxy_port: None,
        manager_store: s.manager_store.clone(),
        service: None,
    };
    let resolve = |event: &ImEvent| resolve_worker_anchor_for_event(Some(&ctx), &cfg.id, event);
    assert!(resolve(&event).is_some());
    event.source.user_id = Some("different".into());
    assert!(resolve(&event).is_none());
    event.source.user_id = Some(user.into());
    let mut rotated = cfg.clone();
    rotated.app_id = Some("other-account".into());
    s.provider_store.update(rotated).unwrap();
    assert!(resolve(&event).is_none());
    server.abort();
}

#[tokio::test]
async fn mailbox_notice_busy_multi_task_and_ack() {
    let _lock = IM_GATEWAY_TEST_ENV_LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await;
    let _allow = EnvVarGuard::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
    let (endpoint, calls, channel) = spawn_fake_feishu_server().await;
    let d = tempfile::tempdir().unwrap();
    let s = Arc::new(ImGatewayService::new(d.path()));
    let marker = d.path().join("busy");
    slow_runner(&s, &marker);
    let mut cfg = provider_with_ws(
        "busybatch",
        ImProviderType::Feishu,
        Some("ou_owner"),
        d.path(),
    );
    cfg.base_url = Some(endpoint);
    cfg.secret_ref = Some("synthetic".into());
    s.provider_store.add(cfg.clone()).unwrap();
    assert_eq!(
        s.provider_store.get(&cfg.id).unwrap().base_url,
        cfg.base_url
    );
    let session = "busybatch:ou_owner";
    let route = super::super::resolve_callback_route_for_session(&s, &cfg.id, session);
    let key = CallbackBucketKey {
        provider_id: cfg.id.clone(),
        parent_session_key: session.into(),
        route: route.clone(),
    };
    let mut notices = Vec::new();
    for (id, name) in [("wt_export", "图表导出"), ("wt_build", "打包验证")] {
        let mut task = sample_worker_task(id, &cfg.id, session, d.path());
        task.name = name.into();
        create_bound_task(&s, Some(&cfg), &task).unwrap();
        let msg = s
            .manager_store
            .send_mailbox_message(
                crate::im_gateway::NewMailboxMessage {
                    mail_id: None,
                    workspace_dir: d.path().display().to_string(),
                    provider_id: cfg.id.clone(),
                    to_session_key: session.into(),
                    from_kind: MailboxSenderKind::Worker,
                    from_id: id.into(),
                    from_label: Some("forged".into()),
                    kind: MailboxMessageKind::Progress,
                    topic: Some("private-topic".into()),
                    body: "private-body".into(),
                    delivery_mode: MailboxDeliveryMode::Notify,
                    dedupe_key: None,
                    hop_count: 0,
                    ttl_ms: None,
                },
                now_ms(),
                0,
                20,
            )
            .unwrap();
        notices.push(MailboxCallbackNotice::from_message(&msg.message));
    }
    let held = s.agent_session_manager.try_take_session(session).unwrap();
    let outcome = dispatch_manager_callback_turn_with_mailbox(
        &s,
        &key,
        &route,
        &[],
        &notices,
        Duration::ZERO,
    )
    .await;
    assert_eq!(outcome, CallbackTurnOutcome::Completed);
    assert!(!marker.exists());
    let logs = s.message_log_store.list_by_provider(&cfg.id);
    let mid = logs[0].message_id.as_deref().unwrap();
    assert!(s
        .manager_store
        .resolve_worker_anchor(&cfg.id, &[mid])
        .unwrap()
        .is_none());
    s.manager_store
        .ack_mailbox_messages(&[notices[0].mail_id.clone()], Some(session), now_ms())
        .unwrap();
    assert_eq!(
        dispatch_manager_callback_turn_with_mailbox(
            &s,
            &key,
            &route,
            &[],
            &notices[..1],
            Duration::ZERO
        )
        .await,
        CallbackTurnOutcome::Rejected
    );
    s.agent_session_manager.return_session(held);
    let calls = calls.lock();
    let posts: Vec<_> = calls
        .iter()
        .filter(|(p, _)| p.ends_with("/im/v1/messages"))
        .collect();
    assert_eq!(posts.len(), 1);
    let text = posts[0].1["content"].as_str().unwrap();
    check_text(text);
    assert!(text.contains("打包验证"));
    channel.abort();
}

#[test]
fn mailbox_notice_alert_read_survives_restart_but_ack_and_receipts_stop_replay() {
    use crate::im_gateway::{ImManagerStore, NewMailboxMessage};
    let d = tempfile::tempdir().unwrap();
    let s = ImManagerStore::new(d.path());
    let add = |id: &str| {
        s.send_mailbox_message(
            NewMailboxMessage {
                mail_id: Some(id.into()),
                workspace_dir: d.path().display().to_string(),
                provider_id: "alerts".into(),
                to_session_key: "alerts:owner".into(),
                from_kind: MailboxSenderKind::Manager,
                from_id: "peer".into(),
                from_label: None,
                kind: MailboxMessageKind::Alert,
                topic: None,
                body: "private-body".into(),
                delivery_mode: MailboxDeliveryMode::Notify,
                dedupe_key: None,
                hop_count: 0,
                ttl_ms: None,
            },
            10,
            0,
            20,
        )
        .unwrap();
        s.read_mailbox_message(id, None, true, 11).unwrap();
        assert_eq!(s.mail_state(id).as_deref(), Some("queued"));
    };
    add("first");
    add("second");
    drop(s);
    let s = ImManagerStore::new(d.path());
    let first = s.claim_mail(12).unwrap().unwrap();
    assert!(s.renew_mail(&first, 13, false));
    s.ack_mailbox_messages(std::slice::from_ref(&first.id), None, 14)
        .unwrap();
    assert!(!s.renew_mail(&first, 15, true));
    let second = s.claim_mail(16).unwrap().unwrap();
    assert!(s.renew_mail(&second, 17, true));
    assert!(s.finish_mail(&second, "delivered", 18).unwrap());
    assert_eq!(s.mail_state(&second.id).as_deref(), Some("delivered"));
    assert!(s.claim_mail(20).unwrap().is_none());
}
