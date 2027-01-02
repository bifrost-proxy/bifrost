use super::super::tests::test_provider;
use super::*;
use crate::im_gateway::types::NonOwnerDmPolicy;
use std::time::Duration;

fn fixture() -> (
    tempfile::TempDir,
    ImGatewayService,
    ImProviderConfig,
    ImEvent,
) {
    let root = tempfile::tempdir().unwrap();
    let s = ImGatewayService::new(root.path());
    let mut p = test_provider();
    p.owner_open_id = Some("owner_secret".into());
    p.agent_config = Some(crate::im_gateway::types::ImProviderAgentConfig {
        security_mode: Some(crate::im_gateway::types::ImProviderSecurityMode::StrictApplication),
        ..Default::default()
    });
    let mut cfg = s.agent_config_store.load();
    cfg.enabled = true;
    s.agent_config_store.save(&cfg).unwrap();
    s.provider_store.add(p.clone()).unwrap();
    let e=serde_json::from_value(json!({
        "provider_id":p.id,"provider_type":"feishu","event_id":"test","event_type":"message.receive",
        "source":{"user_id":"owner_secret","chat_id":"private","chat_type":"p2p","sender_type":"user","message_id":"m"},
        "message":{"text":"停止任务 wt_demo","raw_type":"text"},"received_at":now_ms()
    })).unwrap();
    (root, s, p, e)
}
fn worker(s: &ImGatewayService, p: &ImProviderConfig) -> tokio::task::JoinHandle<()> {
    let t:ManagerTask=serde_json::from_value(json!({
        "taskId":"wt_demo","providerId":p.id,"parentSessionKey":event_loop::manager_primary_session_key(p,None),
        "workerSessionKey":format!("mgr-worker:{}:wt_demo",p.id),"name":"Synthetic","role":"worker","depth":1,
        "runnerId":"none","adapter":"none","prompt":"private_prompt","workDir":"/hidden",
        "status":"running","imReceiveIdType":"open_id","imReceiveId":p.owner_open_id,
        "showProgressCard":false,"notifyParent":false,"createdAt":1,"updatedAt":1
    })).unwrap();
    s.manager_store.create_task(&t).unwrap();
    let w = tokio::spawn(std::future::pending::<()>());
    s.active_manager_workers
        .register(t.task_id, w.abort_handle());
    w
}
async fn get(s: &ImGatewayService) -> Value {
    s.security.update(s, "feishu-main", None).await.unwrap()
}
async fn post(s: &ImGatewayService, v: &Value, mut change: Value) -> Result<Value> {
    change["providerId"] = v["providerId"].clone();
    change["version"] = v["version"].clone();
    let c = serde_json::from_value(change).unwrap();
    s.security.update(s, "feishu-main", Some(&c)).await
}

#[tokio::test]
async fn exact_approval_is_one_shot_and_cannot_stop_replacement() {
    let (_root, s, p, mut e) = fixture();
    let w = worker(&s, &p);
    let inbox = Inbox::new(&s, Binding::new(&s.data_dir, &p));
    let stop = "停止任务 wt_demo";
    assert_eq!(inbox.command(&e, stop).await, Err(DENY));
    let v = get(&s).await;
    assert_eq!(v["mode"], "application");
    let config = json!({"op":"configure","mode":"management","ttlSeconds":60});
    let managed = post(&s, &v, config.clone()).await.unwrap();
    assert_eq!(post(&s, &v, config).await, Err(STALE));
    assert_eq!(inbox.command(&e, stop).await, Err(DENY));
    tokio::time::sleep(Duration::from_millis(3)).await;
    e.received_at = now_ms();
    for text in [
        "停止任务 ../../etc",
        "开发测试 daily",
        "停止任务 wt_demo other",
        "/shell",
        "/resume",
    ] {
        assert_eq!(inbox.command(&e, text).await, Err(DENY));
    }
    let mut other = e.clone();
    other.source.user_id = Some("someone".into());
    assert_eq!(inbox.command(&other, stop).await, Err(DENY));
    let mut group = e.clone();
    group.source.chat_type = Some("group".into());
    assert_eq!(inbox.command(&group, stop).await, Err(DENY));
    for op in ["reject", "replace", "approve"] {
        inbox.command(&e, stop).await.unwrap();
        assert_eq!(inbox.command(&e, stop).await, Err(DENY));
        let v = get(&s).await;
        assert_eq!(v["pending"][0]["parameters"], "taskId=wt_demo");
        assert!(!["owner_secret", "private_prompt", "/hidden"]
            .iter()
            .any(|x| v.to_string().contains(x)));
        let cmd = json!({"op":if op=="replace"{"approve"}else{op},"id":v["pending"][0]["id"]});
        assert_eq!(post(&s, &managed, cmd.clone()).await, Err(STALE));
        if op == "replace" {
            s.manager_store
                .update_task_state(
                    "wt_demo",
                    ManagerTaskStatus::Running,
                    Some("next"),
                    None,
                    None,
                    None,
                    None,
                    None,
                    5,
                )
                .unwrap();
            assert_eq!(post(&s, &v, cmd.clone()).await, Err(STALE));
            assert!(!w.is_finished());
        } else {
            let ok = post(&s, &v, cmd.clone()).await.unwrap();
            assert_eq!(ok["pending"], json!([]));
        }
        assert_eq!(post(&s, &v, cmd).await, Err(STALE));
    }
    assert!(w.await.unwrap_err().is_cancelled());
    assert_eq!(
        s.manager_store.get_task("wt_demo").unwrap().unwrap().status,
        ManagerTaskStatus::Stopped
    );
    assert_eq!(get(&s).await["audit"][0]["outcome"], "success");
}

#[tokio::test]
async fn expiry_revoke_and_owner_rotation_invalidate_every_reference() {
    let (_root, s, mut p, mut e) = fixture();
    let inbox = Inbox::new(&s, Binding::new(&s.data_dir, &p));
    assert!(restricted(&p));
    let v = get(&s).await;
    for c in [
        json!({"op":"configure","mode":"development","project":"../tmp","ttlSeconds":60}),
        json!({"op":"configure","mode":"management","ttlSeconds":3601}),
        json!({"op":"configure","mode":"application","ttlSeconds":60}),
        json!({"op":"approve","id":"no"}),
    ] {
        assert_eq!(post(&s, &v, c).await, Err(BAD));
    }
    assert!(serde_json::from_value::<Change>(
        json!({"op":"approve","providerId":"p","version":"old","owner":"x"})
    )
    .is_err());
    let config = json!({"op":"configure","mode":"management","ttlSeconds":60});
    let managed = post(&s, &v, config.clone()).await.unwrap();
    let revoked = post(&s, &managed, json!({"op":"revoke"})).await.unwrap();
    assert_eq!(revoked["mode"], "application");
    let managed = post(&s, &revoked, config.clone()).await.unwrap();
    let w = worker(&s, &p);
    tokio::time::sleep(Duration::from_millis(3)).await;
    e.received_at = now_ms();
    inbox.command(&e, "停止任务 wt_demo").await.unwrap();
    {
        let mut all = s.security.policies.lock();
        let policy = all.get_mut(&p.id).unwrap();
        policy.pending[0].until = 0;
        policy.expire(Some((s.manager_store.as_ref(), p.id.as_str())), now_ms());
        assert!(policy.pending.is_empty());
        policy.expire(
            Some((s.manager_store.as_ref(), p.id.as_str())),
            managed["expiresAt"].as_u64().unwrap(),
        );
    }
    assert_eq!(get(&s).await["mode"], "application");
    let last = post(&s, &get(&s).await, config.clone()).await.unwrap();
    p.owner_open_id = None;
    s.provider_store.update(p.clone()).unwrap();
    let no = get(&s).await;
    assert_eq!(post(&s, &no, config.clone()).await, Err(DENY));
    p.owner_open_id = e.source.user_id.clone();
    p.non_owner_dm_policy = NonOwnerDmPolicy::Allow;
    s.provider_store.update(p.clone()).unwrap();
    assert_eq!(post(&s, &last, config).await, Err(STALE));
    assert_eq!(inbox.command(&e, "停止任务 wt_demo").await, Err(DENY));
    assert!(!w.is_finished());
    w.abort();
}

#[test]
fn project_parser_has_no_script_path_or_option_channel() {
    for n in ["a", "reading-3", "a123"] {
        assert!(valid_project(n))
    }
    for n in ["", "-h", "A", "a/b", "a..", "xyz\n", "我", &"x".repeat(49)] {
        assert!(!valid_project(n))
    }
    for text in [
        "开发测试 other",
        "开发写入 daily ../main.js\nx",
        "开发写入 daily .codex/config.toml\nx",
        "开发写入 daily main.js\n",
        "开发查看 daily main.js\nxx",
        "开发测试 daily; ls",
        "开发安装 daily",
    ] {
        assert!(native::parse(text, "daily").is_none())
    }
    for text in [
        "开发创建 daily",
        "开发检查 daily",
        "开发测试 daily",
        "开发查看 daily view.js",
        "开发写入 daily main.js\nhello",
    ] {
        assert!(native::parse(text, "daily").is_some())
    }
}

#[tokio::test]
#[ignore = "requires a separately built macOS bifrost CLI and Codex 0.180.0"]
async fn verified_native_manager_turn() {
    let (_root, s, p, mut e) = fixture();
    let cli = PathBuf::from(std::env::var_os("BIFROST_TEST_ISOLATED_CLI").unwrap());
    let workspace = native::Workspace::verified(cli)
        .await
        .expect("sandbox controls");
    let inbox = Inbox::new(&s, Binding::new(&s.data_dir, &p));
    let v = get(&s).await;
    let c=serde_json::from_value(json!({"providerId":p.id,"version":v["version"],"op":"configure","mode":"development","project":"daily","ttlSeconds":300})).unwrap();
    s.security
        .with(
            &s.data_dir,
            &s.provider_store,
            &s.manager_store,
            &p.id,
            |_, policy, now| policy.apply(&s, &c, Some(workspace), now),
        )
        .unwrap();
    tokio::time::sleep(Duration::from_millis(3)).await;
    e.received_at = now_ms();
    for text in ["开发创建 daily", "开发检查 daily", "开发测试 daily"] {
        assert!(
            inbox.command(&e, text).await.unwrap().contains("成功"),
            "{text}"
        );
    }
    let mut other = e.clone();
    other.source.user_id = Some("another".into());
    let read = "开发查看 daily main.js";
    assert_eq!(inbox.command(&other, read).await, Err(DENY));
    assert_eq!(inbox.command(&e, "开发检查 other").await, Err(DENY));
    let source = inbox.command(&e, read).await.unwrap();
    assert!(source.starts_with("main.js\n"));
    let write = "开发写入 daily main.js\ninvalid js!";
    assert!(inbox.command(&e, write).await.unwrap().contains("成功"));
    assert!(inbox
        .command(&e, "开发测试 daily")
        .await
        .unwrap()
        .contains("失败"));
    inbox
        .command(&e, &format!("开发写入 daily {source}"))
        .await
        .unwrap();
    assert!(inbox
        .command(&e, "开发测试 daily")
        .await
        .unwrap()
        .contains("成功"));
    post(&s, &get(&s).await, json!({"op":"revoke"}))
        .await
        .unwrap();
    assert_eq!(inbox.command(&e, read).await, Err(DENY));
}

// The loopback provider option deliberately doesn't exist in release builds.
// Isolate the environment switch from every other provider in the test process.
#[cfg(debug_assertions)]
#[tokio::test]
async fn protected_inbox_uses_loopback_only_and_no_general_runner() {
    const KEY: &str = "BIFROST_E2E_ALLOW_WEIXIN_LOOPBACK_BASE_URL";
    if std::env::var(KEY).as_deref() != Ok("1") {
        assert!(std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact","handlers::im_gateway::security::tests::protected_inbox_uses_loopback_only_and_no_general_runner"])
            .env(KEY,"1").status().unwrap().success());
        return;
    }
    use crate::im_gateway::weixin::weixin_tests::table_tests::*;
    let (mut p, capture) = table_mock("ok").await;
    p.event_connection_enabled = true;
    p.owner_open_id = Some("user@im.wechat".into());
    p.agent_config = Some(crate::im_gateway::types::ImProviderAgentConfig {
        security_mode: Some(crate::im_gateway::types::ImProviderSecurityMode::StrictApplication),
        ..Default::default()
    });
    let (root, web) = crate::plugins::channel_family(&p.id, "test-feishu");
    let s = ImGatewayService::new(root.path());
    let mut cfg = s.agent_config_store.load();
    cfg.enabled = true;
    s.agent_config_store.save(&cfg).unwrap();
    s.provider_store.add(p.clone()).unwrap();
    let loaded = s.provider_store.get(&p.id).unwrap();
    assert!(loaded
        .base_url
        .as_deref()
        .unwrap()
        .starts_with("http://127.0.0.1:"));
    let inbox = Inbox::new(&s, Binding::new(&s.data_dir, &p));
    let client = ImProviderClient::Weixin(Arc::new(ready(&root, &p)));
    let (tx, rx) = mpsc::unbounded_channel();
    for (id, text) in [
        ("a", "/resume old"),
        ("a", "/resume old"),
        ("b", "家庭积分 申请兑换2分 阅读"),
        ("c", "开发创建 daily"),
        ("d", "停止任务 wt_demo"),
        ("e", "/shell command"),
    ] {
        let event:ImEvent=serde_json::from_value(json!({
            "provider_id":p.id,"provider_type":"weixin","event_id":id,"event_type":"message.receive",
            "source":{"user_id":p.owner_open_id,"chat_id":p.owner_open_id,"chat_type":"p2p","sender_type":"user","message_id":id},
            "message":{"text":text,"raw_type":"text"},"received_at":now_ms()
        })).unwrap();
        tx.send(event).unwrap();
    }
    drop(tx);
    inbox.run(rx, client, p.id.clone()).await;
    let messages = &capture.lock().messages;
    assert_eq!(messages.len(), 5);
    assert!(messages[1].to_string().contains("确认申请"));
    assert!(messages.iter().all(|m| m["to_user_id"] == "user@im.wechat"));
    assert_eq!(web("balance"), json!(32));
}

#[tokio::test]
async fn console_http_and_live_task_gate_reject_stale_or_indirect_calls() {
    let (_root, s, p, mut e) = fixture();
    let s = Arc::new(s);
    let (addr, server) = manager::http_tests::spawn_im_gateway_server(s.clone()).await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let gateway = format!("http://{addr}/_bifrost/api/im-gateway");
    let url = format!("{gateway}/manager/security");
    let read = || async {
        let r = http
            .get(format!("{url}?providerId=feishu-main"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(r.headers()["cache-control"], "no-store");
        r.json::<Value>().await.unwrap()
    };
    let v = read().await;
    assert_eq!(http.get(&url).send().await.unwrap().status(), 400);
    assert_eq!(http.delete(&url).send().await.unwrap().status(), 405);
    assert_eq!(
        http.post(&url)
            .body("{}".repeat(4096))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let body = json!({"providerId":p.id,"version":v["version"],"op":"configure","mode":"management","ttlSeconds":60});
    assert_eq!(
        http.post(&url).json(&body).send().await.unwrap().status(),
        200
    );
    assert_eq!(
        http.post(&url).json(&body).send().await.unwrap().status(),
        409
    );
    let w = worker(&s, &p);
    for (path, payload) in [
        ("/manager/tasks/wt_demo/stop", json!({})),
        ("/manager/tasks/wt_demo/retry", json!({})),
        ("/manager/tasks/wt_demo/guide", json!({"message":"run"})),
        (
            "/manager/tasks/spawn",
            json!({"providerId":p.id,"prompt":"run"}),
        ),
        (
            "/debug/mock-inbound",
            json!({"providerId":p.id,"text":"停止任务 wt_demo"}),
        ),
    ] {
        assert_eq!(
            http.post(format!("{gateway}{path}"))
                .json(&payload)
                .send()
                .await
                .unwrap()
                .status(),
            403,
            "{path}"
        );
    }
    let inbox = Inbox::new(&s, Binding::new(&s.data_dir, &p));
    tokio::time::sleep(Duration::from_millis(3)).await;
    e.received_at = now_ms();
    inbox.command(&e, "停止任务 wt_demo").await.unwrap();
    let v = read().await;
    let body =
        json!({"providerId":p.id,"version":v["version"],"op":"approve","id":v["pending"][0]["id"]});
    let approve = || http.post(&url).json(&body).send();
    let (x, y) = tokio::join!(approve(), approve());
    let mut codes = [x.unwrap().status().as_u16(), y.unwrap().status().as_u16()];
    codes.sort_unstable();
    assert_eq!(codes, [200, 409]);
    assert!(w.await.unwrap_err().is_cancelled());
    assert!(read().await["pending"].as_array().unwrap().is_empty());
    server.abort();
}

async fn fresh_message(e: &ImEvent, text: &str) -> ImEvent {
    tokio::time::sleep(Duration::from_millis(3)).await;
    let mut e = e.clone();
    e.event_id = fresh();
    e.source.message_id = Some(fresh());
    e.received_at = now_ms();
    let msg = e.message.as_mut().unwrap();
    msg.text = text.into();
    msg.create_time = Some(e.received_at);
    e
}

async fn pair(s: &ImGatewayService, inbox: &Inbox, e: &ImEvent) -> Value {
    let v = get(s).await;
    let managed = post(
        s,
        &v,
        json!({"op":"configure","mode":"management","ttlSeconds":120}),
    )
    .await
    .unwrap();
    assert_eq!(managed["effective"], false);
    let bind = fresh_message(e, "绑定管理").await;
    inbox.command(&bind, "绑定管理").await.unwrap();
    assert_eq!(inbox.command(&bind, "绑定管理").await, Err(DENY));
    let pending = get(s).await;
    assert_eq!(pending["verified"], false);
    assert_eq!(
        post(s, &pending, json!({"op":"bind","id":"other"})).await,
        Err(STALE)
    );
    let c = json!({"op":"bind","id":pending["pairing"]["id"]});
    let active = post(s, &pending, c.clone()).await.unwrap();
    assert_eq!(post(s, &pending, c).await, Err(STALE));
    assert_eq!(active["verified"], true);
    assert_eq!(active["effective"], true);
    assert_eq!(active["channel"], "feishu");
    assert!(!active.to_string().contains("owner_secret"));
    active
}

#[tokio::test]
async fn provider_owner_is_not_global_and_session_cannot_move() {
    let (_root, s, mut p, e) = fixture();
    let inbox = Inbox::new(&s, Binding::new(&s.data_dir, &p));
    let active = pair(&s, &inbox, &e).await;
    let w = worker(&s, &p);
    let stop = "停止任务 wt_demo";
    let msg = fresh_message(&e, stop).await;
    let mut second = p.clone();
    second.id = "second".into();
    second.provider_type = ImProviderType::Weixin;
    s.provider_store.add(second.clone()).unwrap();
    let other = Inbox::new(&s, Binding::new(&s.data_dir, &second));
    let mut cross = msg.clone();
    cross.provider_id = second.id.clone();
    cross.provider_type = second.provider_type;
    cross.source.chat_id = cross.source.user_id.clone();
    assert_eq!(other.command(&cross, stop).await, Err(DENY));
    assert_eq!(
        s.security.update(&s, "second", None).await.unwrap()["verified"],
        false
    );
    let reconnect = Inbox::new(&s, Binding::new(&s.data_dir, &p));
    assert_eq!(reconnect.command(&msg, stop).await, Err(DENY));
    for i in 0..7 {
        let mut wrong = msg.clone();
        match i {
            0 => wrong.source.user_id = Some("other".into()),
            1 => wrong.source.chat_type = Some("group".into()),
            2 => wrong.source.chat_id = Some("elsewhere".into()),
            3 => wrong.message.as_mut().unwrap().parent_id = Some("forwarded".into()),
            4 => wrong.message.as_mut().unwrap().create_time = None,
            5 => wrong.message.as_mut().unwrap().create_time = Some(1),
            _ => wrong.message.as_mut().unwrap().text = "伪造".into(),
        }
        assert_eq!(inbox.command(&wrong, stop).await, Err(DENY));
    }
    assert!(!w.is_finished());
    let (a, b) = tokio::join!(inbox.command(&msg, stop), inbox.command(&msg, stop));
    assert_ne!(a.is_ok(), b.is_ok());
    assert!(w.await.unwrap_err().is_cancelled());
    assert_eq!(get(&s).await["pending"], json!([]));
    let stale = active["version"].clone();
    let mut mark = get(&s).await;
    assert_ne!(mark["version"], stale);
    p.owner_open_id = Some("new_owner".into());
    s.provider_store.update(p.clone()).unwrap();
    assert_eq!(get(&s).await["effective"], false);
    assert_eq!(post(&s, &mark, json!({"op":"revoke"})).await, Err(STALE));
    p.owner_open_id = e.source.user_id.clone();
    s.provider_store.update(p.clone()).unwrap();
    assert_eq!(inbox.command(&msg, stop).await, Err(DENY));
    let restored = Inbox::new(&s, Binding::new(&s.data_dir, &p));
    mark = pair(&s, &restored, &e).await;
    s.provider_store.delete(&p.id).unwrap();
    s.provider_store.add(p.clone()).unwrap();
    assert_eq!(post(&s, &mark, json!({"op":"revoke"})).await, Err(STALE));
    assert_eq!(get(&s).await["verified"], false);
    p.owner_auth_enabled = false;
    s.provider_store.update(p).unwrap();
    assert!(get(&s).await["owner"].is_null());
}

#[tokio::test]
#[ignore = "requires BIFROST_TEST_ISOLATED_CLI, executes only against a synthetic loopback HTTP sink"]
async fn verified_owner_im_l4_once() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (_root, mut s, p, e) = fixture();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    s.proxy_port = Some(listener.local_addr().unwrap().port());
    crate::owner_command::register(|a| {
        (a.len() == 5 && a[0] == "-p" && a[2..] == ["traffic", "clear", "--yes"])
            .then_some(Operation::TrafficClear)
    });
    let inbox = Inbox::new(&s, Binding::new(&s.data_dir, &p));
    let cmd = r#"执行管理 ["traffic","clear","--yes"]"#;
    let before = fresh_message(&e, cmd).await;
    assert_eq!(inbox.command(&before, cmd).await, Err(DENY));
    pair(&s, &inbox, &e).await;
    assert_eq!(inbox.command(&before, cmd).await, Err(DENY));
    let bad = r#"执行管理 ["unknown","secret-marker"]"#;
    assert_eq!(
        inbox.command(&fresh_message(&e, bad).await, bad).await,
        Err(DENY)
    );
    let msg = fresh_message(&e, cmd).await;
    let sink = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut data = [0; 8192];
        let n = stream.read(&mut data).await.unwrap();
        assert!(data[..n].starts_with(b"DELETE /_bifrost/api/traffic "));
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").await.unwrap();
    };
    let (first, second, ()) = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(inbox.command(&msg, cmd), inbox.command(&msg, cmd), sink)
    })
    .await
    .unwrap();
    assert_ne!(first.is_ok(), second.is_ok());
    assert!(first.or(second).unwrap().contains("已执行"));
    let v = get(&s).await;
    assert!(!v.to_string().contains("secret-marker"));
    assert_eq!(v["pending"], json!([]));
    post(&s, &v, json!({"op":"revoke"})).await.unwrap();
    assert_eq!(
        inbox.command(&fresh_message(&e, cmd).await, cmd).await,
        Err(DENY)
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn broker_checks_connection_epoch_and_owner_event_times() {
    let (_root, s, p, e) = fixture();
    let v = get(&s).await;
    post(
        &s,
        &v,
        json!({"op":"configure","mode":"management","ttlSeconds":60}),
    )
    .await
    .unwrap();
    let epoch = ImProviderStore::mailbox_epochs(&s.data_dir, &p.id).unwrap();
    let session = fresh();
    let bind = fresh_message(&e, "绑定管理").await;
    assert!(
        control(&s, (fresh(), fresh()), session.clone(), bind.clone())
            .await
            .is_none()
    );
    assert!(control(&s, epoch.clone(), String::new(), bind.clone())
        .await
        .is_none());
    assert!(control(&s, epoch.clone(), session.clone(), bind.clone())
        .await
        .is_some());
    let pending = get(&s).await;
    post(
        &s,
        &pending,
        json!({"op":"bind","id":pending["pairing"]["id"]}),
    )
    .await
    .unwrap();
    let msg = fresh_message(&e, "执行管理 [\"unregistered\",\"redaction-test\"]").await;
    assert!(control(&s, epoch.clone(), session.clone(), msg)
        .await
        .is_none());
    let snapshot = get(&s).await;
    assert_eq!(snapshot["audit"][0]["outcome"], "denied");
    assert!(!snapshot.to_string().contains("redaction-test"));
    let mut changed = p.clone();
    changed.secret_ref = Some("rotated".into());
    s.provider_store.update(changed).unwrap();
    assert!(control(&s, epoch, session, bind).await.is_none());
    assert_eq!(get(&s).await["mode"], "application");
}

#[test]
fn owner_argv_fails_closed_before_dispatch() {
    for text in [
        "",
        "执行管理 true",
        "执行管理 []",
        "执行管理 [\"--port\",\"42\"]",
        "执行管理 [\"unregistered\"]",
    ] {
        assert!(owner::parse(text, Some(10)).is_err());
    }
    assert!(owner::parse("执行管理 [\"--help\"]", None).is_err());
}

#[test]
fn owner_deduplication_recovers_without_evicting_live_ids() {
    let (_root, _service, _provider, mut event) = fixture();
    let mut pairing = owner::Pairing::default();
    event.message.as_mut().unwrap().create_time = Some(1);
    pairing.claim(&event, "peer", 0, 1, true, None).unwrap();
    let id = pairing.pending(1).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    pairing.bind(&id, 2).unwrap();
    for n in 0..2047 {
        event.source.message_id = Some(format!("message-{n}"));
        event.message.as_mut().unwrap().create_time = Some(3);
        pairing.claim(&event, "peer", 0, 3, false, None).unwrap();
    }
    let mut next = event.clone();
    next.source.message_id = Some("next".into());
    next.message.as_mut().unwrap().create_time = Some(120_001);
    assert!(pairing
        .claim(&next, "peer", 0, 120_001, false, None)
        .is_err());
    // Only the pairing request has expired. The last command remains live.
    assert!(pairing
        .claim(&event, "peer", 0, 120_003, false, None)
        .is_err());
    pairing
        .claim(&next, "peer", 0, 120_003, false, None)
        .unwrap();
    assert!(pairing
        .claim(&event, "peer", 0, 120_004, false, None)
        .is_err());
    assert!(pairing
        .claim(&next, "peer", 0, 120_004, false, None)
        .is_err());
    next.source.message_id = Some("third".into());
    pairing
        .claim(&next, "peer", 0, 120_004, false, None)
        .unwrap();
}

#[tokio::test]
async fn default_owner_manager_mode_preserves_normal_owner_agent_manager_capabilities() {
    let mut p = test_provider();
    p.owner_open_id = Some("owner_secret".into());
    p.event_connection_enabled = true;
    // Default security_mode is OwnerManager: verified Owner's normal Agent Manager
    // capabilities (free chat, Worker spawn, schedules, Mailbox) are NOT locked down.
    assert_eq!(
        p.effective_security_mode(),
        crate::im_gateway::types::ImProviderSecurityMode::OwnerManager
    );
    assert!(!restricted(&p));

    // Explicitly opting into StrictApplication activates the restricted Inbox gate.
    p.agent_config = Some(crate::im_gateway::types::ImProviderAgentConfig {
        security_mode: Some(crate::im_gateway::types::ImProviderSecurityMode::StrictApplication),
        ..Default::default()
    });
    assert!(restricted(&p));
}

#[tokio::test]
async fn security_grants_audit_and_replay_persist_across_restart_and_evict_ttl() {
    let (root, s, p, e) = fixture();
    let inbox = Inbox::new(&s, Binding::new(&s.data_dir, &p));
    let v = get(&s).await;
    let managed = post(
        &s,
        &v,
        json!({"op":"configure","mode":"management","ttlSeconds":300}),
    )
    .await
    .unwrap();
    assert_eq!(managed["mode"], "management");
    let bind_msg = fresh_message(&e, "绑定管理").await;
    inbox.command(&bind_msg, "绑定管理").await.unwrap();
    let before_restart = get(&s).await;
    assert!(before_restart["audit"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["action"] == "configure" && entry["outcome"] == "management"));

    // Simulate full process restart on the same data_dir (im_manager.db).
    drop(inbox);
    drop(s);
    let restarted = ImGatewayService::new(root.path());
    let after_restart = get(&restarted).await;
    assert_eq!(after_restart["mode"], "management");
    assert_eq!(after_restart["version"], before_restart["version"]);
    assert_eq!(after_restart["expiresAt"], before_restart["expiresAt"]);
    assert!(after_restart["audit"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["action"] == "configure" && entry["outcome"] == "management"));

    // Replaying the exact message ID seen before restart is rejected by persistent replay ledger.
    let restarted_inbox = Inbox::new(&restarted, Binding::new(&restarted.data_dir, &p));
    assert_eq!(
        restarted_inbox.command(&bind_msg, "绑定管理").await,
        Err(DENY)
    );

    // Persistent replay table evicts expired entries after 120s TTL without self-locking.
    let store = &restarted.manager_store;
    let ttl_provider = "replay-ttl-provider";
    assert!(store
        .claim_security_replay(ttl_provider, "hash-a", 1_000, 120_000, 2)
        .unwrap());
    assert!(!store
        .claim_security_replay(ttl_provider, "hash-a", 2_000, 120_000, 2)
        .unwrap());
    assert!(store
        .claim_security_replay(ttl_provider, "hash-b", 2_000, 120_000, 2)
        .unwrap());
    // Capacity full within 120s window -> denied.
    assert!(!store
        .claim_security_replay(ttl_provider, "hash-c", 3_000, 120_000, 2)
        .unwrap());
    // After 120s TTL passes, expired entries are evicted and new messages succeed!
    assert!(store
        .claim_security_replay(ttl_provider, "hash-c", 125_000, 120_000, 2)
        .unwrap());

    // A persisted development grant cleanly downgrades to application mode on restart
    // because its isolated in-memory TempDir workspace no longer exists.
    let epoch = ImProviderStore::mailbox_epochs(root.path(), &p.id).unwrap();
    store
        .save_security_grant(
            &crate::im_gateway::manager_security_store::PersistedSecurityGrant {
                provider_id: p.id.clone(),
                epoch_a: epoch.0,
                epoch_b: epoch.1,
                principal: p.owner_open_id.clone(),
                subject: subject(&p),
                version: "dev-v1".into(),
                mode: "development".into(),
                project: Some("sandbox-proj".into()),
                since: now_ms().saturating_sub(1000),
                until: Some(now_ms() + 60_000),
            },
        )
        .unwrap();
    drop(restarted);
    let restarted_dev = ImGatewayService::new(root.path());
    let dev_snapshot = get(&restarted_dev).await;
    assert_eq!(dev_snapshot["mode"], "application");
    assert!(dev_snapshot["audit"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["outcome"] == "restart_expired"));
}
