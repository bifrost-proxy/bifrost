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
        policy.expire(now_ms());
        assert!(policy.pending.is_empty());
        policy.expire(managed["expiresAt"].as_u64().unwrap());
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
        .with(&s.data_dir, &s.provider_store, &p.id, |_, policy, now| {
            policy.apply(&s, &c, Some(workspace), now)
        })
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
