use super::{now_ms, SharedImGatewayService};
use crate::handlers::im_gateway::manager::{http_tests, mail_replay};
use crate::handlers::im_gateway::ImGatewayService;
use crate::im_gateway::{ImManagerStore, NewMailboxMessage};
use crate::im_gateway::{
    ImProviderAgentMode, ImProviderManagerSessionScope, MailboxDeliveryMode, MailboxMessageKind,
    MailboxSenderKind,
};
use std::{sync::Arc, time::Duration};

fn put(
    store: &ImManagerStore,
    root: &std::path::Path,
    provider: &str,
    id: &str,
    kind: MailboxMessageKind,
) {
    store
        .send_mailbox_message(
            NewMailboxMessage {
                mail_id: Some(id.into()),
                workspace_dir: root.display().to_string(),
                provider_id: provider.into(),
                to_session_key: format!("{provider}:ou_owner"),
                from_kind: MailboxSenderKind::Manager,
                from_id: "other:ou_owner".into(),
                from_label: None,
                topic: None,
                kind,
                body: "synthetic".into(),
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
}

#[test]
fn mailbox_replay_fix_receipts_survive_read_trigger_and_ack() {
    let d = tempfile::tempdir().unwrap();
    let store = ImManagerStore::new(d.path());
    for state in ["delivered", "provider_accepted", "model_handled"] {
        put(
            &store,
            d.path(),
            "receipts",
            state,
            MailboxMessageKind::Progress,
        );
        let ids = [state.to_string()];
        assert_eq!(store.record_mail_receipt(&ids, now_ms(), state).unwrap(), 1);
        assert_eq!(store.mail_state(state).as_deref(), Some(state));
        store.ack_mailbox_messages(&ids, None, now_ms()).unwrap();
        assert_eq!(store.mail_state(state).as_deref(), Some(state));
    }
    put(
        &store,
        d.path(),
        "receipts",
        "manual",
        MailboxMessageKind::Note,
    );
    let ids = ["manual".to_string()];
    store.ack_mailbox_messages(&ids, None, now_ms()).unwrap();
    assert_eq!(
        store
            .record_mail_receipt(&ids, now_ms(), "delivered")
            .unwrap(),
        0
    );
    assert_eq!(store.mail_state("manual").as_deref(), Some("user_handled"));
}

#[test]
fn mailbox_replay_fix_same_session_lease_excludes_competing_connection() {
    let d = tempfile::tempdir().unwrap();
    let s = ImManagerStore::new(d.path());
    let other = ImManagerStore::new(d.path());
    for (p, id) in [("slow", "a"), ("slow", "b"), ("fast", "c")] {
        put(&s, d.path(), p, id, MailboxMessageKind::Alert);
    }
    let now = now_ms();
    let first = s.claim_mail(now).unwrap().unwrap();
    assert_eq!(first.id, "a");
    let independent = other.claim_mail(now).unwrap().unwrap();
    assert_eq!(independent.id, "c");
    assert!(other.claim_mail(now).unwrap().is_none());
    assert!(s.owns_mail(&first, now));
    assert!(other.owns_mail(&independent, now));
    assert!(s.finish_mail(&first, "model_handled", now).unwrap());
    assert!(!s.owns_mail(&first, now));
    let second = other.claim_mail(now).unwrap().unwrap();
    assert_eq!(second.id, "b");
    let later = now + 30_001;
    let recovered = s.claim_mail(later).unwrap().unwrap();
    assert_eq!(recovered.id, "b");
    assert!(!other.owns_mail(&second, later));
    assert!(!other.renew_mail(&second, later, true));
    assert!(!other.finish_mail(&second, "delivered", later).unwrap());
    assert!(s.owns_mail(&recovered, later));
}

async fn until(seconds: u64, check: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(seconds), async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("test event did not arrive");
}

// Session epochs live in the global agent home. Each runner fixture needs
// a fresh home as well as a fresh manager database, even across test processes.
fn setup(root: &std::path::Path, endpoint: &str, providers: &[&str]) -> SharedImGatewayService {
    let service = Arc::new(ImGatewayService::new(root));
    for &id in providers {
        http_tests::add_feishu_provider(
            &service,
            id,
            endpoint,
            Some(ImProviderAgentMode::Manager),
            None,
        );
        let mut cfg = service.provider_store.get(id).unwrap();
        let agent = cfg.agent_config.as_mut().unwrap();
        agent.manager_workspace = Some(root.display().to_string());
        agent.manager_session_scope = Some(ImProviderManagerSessionScope::PerConversation);
        service.provider_store.update(cfg).unwrap();
    }
    let script = format!(
        r#"import os,pathlib,time
root=pathlib.Path(r'{}')
name=os.environ['BIFROST_MANAGER_PROVIDER']
if 'BIFROST_MAILBOX_HOP' in os.environ:
    (root/name).touch()
    if name.startswith('slow-replay'):
        for i in range(400):
            if not root.exists() or (root/'release').exists():break
            time.sleep(.05)
    print('NO_ACTION')
else:
    with (root/'foreground').open('a') as out:print('once',file=out)
    for i in range(400):
        if not (root/'block-foreground').exists():break
        time.sleep(.05)
    print('foreground response')
"#,
        root.display()
    );
    http_tests::configure_mock_runner(&service, &script);
    service
}

#[tokio::test]
async fn mailbox_replay_fix_slow_session_does_not_block_another() {
    let _lock = http_tests::env_lock().lock().await;
    let d = tempfile::tempdir().unwrap();
    let _data_dir = crate::test_env::BifrostDataDirGuard::set(d.path());
    let s = setup(
        d.path(),
        "http://127.0.0.1:1",
        &["slow-replay-parallel", "fast-replay"],
    );
    let db = &s.manager_store;
    put(
        db,
        d.path(),
        "slow-replay-parallel",
        "a",
        MailboxMessageKind::Alert,
    );
    mail_replay::start(&s);
    until(5, || d.path().join("slow-replay-parallel").exists()).await;
    put(
        db,
        d.path(),
        "slow-replay-parallel",
        "b",
        MailboxMessageKind::Alert,
    );
    put(db, d.path(), "fast-replay", "c", MailboxMessageKind::Alert);
    mail_replay::wake(&s);
    until(5, || db.mail_state("c").as_deref() == Some("model_handled")).await;
    assert_eq!(db.mail_state("b").as_deref(), Some("queued"));
    std::fs::write(d.path().join("release"), "go").unwrap();
    until(5, || db.mail_state("b").as_deref() == Some("model_handled")).await;
    assert_eq!(db.mail_state("a").as_deref(), Some("model_handled"));
}

#[tokio::test]
async fn mailbox_replay_fix_ack_during_callback_drains_user_once() {
    ack_during_callback("slow-replay-ack", false).await;
}

#[tokio::test]
#[ignore = "requires BIFROST_MAILBOX_TEST_CLI"]
async fn mailbox_replay_fix_cli_ack_during_callback() {
    ack_during_callback("slow-replay-cli", true).await;
}

async fn ack_during_callback(id: &str, via_cli: bool) {
    let _lock = http_tests::env_lock().lock().await;
    use crate::handlers::im_gateway::tests::EnvVarGuard;
    let _allow = EnvVarGuard::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
    let (endpoint, calls, channel) = http_tests::spawn_fake_feishu_server().await;
    let d = tempfile::tempdir().unwrap();
    let _data_dir = crate::test_env::BifrostDataDirGuard::set(d.path());
    let s = setup(d.path(), &endpoint, &[id]);
    assert_eq!(s.provider_store.get(id).unwrap().base_url, Some(endpoint));
    let session = &format!("{id}:ou_owner");
    let db = &s.manager_store;
    put(db, d.path(), id, "cancel", MailboxMessageKind::Alert);
    let lease = db.claim_mail(now_ms()).unwrap().unwrap();
    let clone = s.clone();
    let worker = tokio::spawn(async move { mail_replay::process(&clone, lease).await });
    until(5, || d.path().join(id).exists()).await;
    assert!(s.agent_session_manager.is_session_active(session));
    s.queue_manager
        .push_queue(session, "foreground question".into())
        .unwrap();
    if via_cli {
        let (addr, gateway) = http_tests::spawn_im_gateway_server(s.clone()).await;
        let cfg = s.provider_store.get(id).unwrap();
        let owner = db.mail_grant(&cfg, session, None, now_ms()).unwrap();
        let response =
            tokio::process::Command::new(std::env::var("BIFROST_MAILBOX_TEST_CLI").unwrap())
                .env("BIFROST_DATA_DIR", d.path())
                .env("BIFROST_MAILBOX_CAPABILITY", owner)
                .args([
                    "--host",
                    "127.0.0.1",
                    "--port",
                    &addr.port().to_string(),
                    "agent",
                    "mailbox",
                    "ack",
                    "cancel",
                    "--session",
                    session,
                    "--json",
                ])
                .output()
                .await
                .unwrap();
        assert!(response.status.success(), "CLI acknowledgement failed");
        gateway.abort();
    } else {
        db.ack_mailbox_messages(&["cancel".into()], None, now_ms())
            .unwrap();
    }
    tokio::time::timeout(Duration::from_secs(16), worker)
        .await
        .unwrap()
        .unwrap();
    assert!(!s.agent_session_manager.is_session_active(session));
    assert_eq!(db.mail_state("cancel").as_deref(), Some("user_handled"));
    assert_eq!(
        std::fs::read_to_string(d.path().join("foreground"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert!(s.queue_manager.pop_queue_item(session).is_none());
    assert_eq!(
        calls
            .lock()
            .iter()
            .filter(|(p, _)| p.ends_with("/im/v1/messages"))
            .count(),
        1
    );
    channel.abort();
}

#[tokio::test]
async fn mailbox_replay_fix_aborted_dispatch_returns_checkout() {
    let _lock = http_tests::env_lock().lock().await;
    let d = tempfile::tempdir().unwrap();
    let _data_dir = crate::test_env::BifrostDataDirGuard::set(d.path());
    let s = setup(d.path(), "http://127.0.0.1:1", &["slow-replay-abort"]);
    let session = "slow-replay-abort:ou_owner";
    put(
        &s.manager_store,
        d.path(),
        "slow-replay-abort",
        "abort",
        MailboxMessageKind::Alert,
    );
    let lease = s.manager_store.claim_mail(now_ms()).unwrap().unwrap();
    let clone = s.clone();
    let worker = tokio::spawn(async move { mail_replay::process(&clone, lease).await });
    until(5, || d.path().join("slow-replay-abort").exists()).await;
    assert!(s.agent_session_manager.is_session_active(session));
    worker.abort();
    assert!(worker.await.unwrap_err().is_cancelled());
    let checked = s
        .agent_session_manager
        .try_take_session(session)
        .expect("session still busy after abort");
    s.agent_session_manager.return_session(checked);
}

#[test]
fn mailbox_replay_fix_receipt_batch_rolls_back_and_races_ack() {
    let d = tempfile::tempdir().unwrap();
    let db = ImManagerStore::new(d.path());
    for id in ["receipt-a", "receipt-b"] {
        put(&db, d.path(), "receipts", id, MailboxMessageKind::Note);
    }
    let ids = ["receipt-a".to_string(), "receipt-b".to_string()];
    let conn = rusqlite::Connection::open(db.db_path()).unwrap();
    conn.execute_batch("CREATE TRIGGER fault BEFORE UPDATE OF status ON im_manager_mailbox WHEN NEW.mail_id='receipt-b' BEGIN SELECT RAISE(ABORT, 'synthetic'); END;").unwrap();
    assert!(db
        .record_mail_receipt(&ids, now_ms(), "provider_accepted")
        .is_err());
    for id in &ids {
        assert_eq!(db.mail_state(id).as_deref(), Some("best_effort"));
    }
    conn.execute_batch("DROP TRIGGER fault").unwrap();
    let other = ImManagerStore::new(d.path());
    let gate = std::sync::Barrier::new(2);
    let marked = std::thread::scope(|scope| {
        let ack = scope.spawn(|| {
            gate.wait();
            other.ack_mailbox_messages(&ids, None, now_ms()).unwrap();
        });
        gate.wait();
        let count = db
            .record_mail_receipt(&ids, now_ms(), "provider_accepted")
            .unwrap();
        ack.join().unwrap();
        count
    });
    assert!(marked == 0 || marked == 2);
    for id in &ids {
        assert_eq!(
            db.mail_state(id).as_deref(),
            Some(if marked == 0 {
                "user_handled"
            } else {
                "provider_accepted"
            })
        );
        assert!(
            matches!(db.read_mailbox_message(id,None,false,now_ms()),Ok(crate::im_gateway::MailboxReadOutcome::Found(m)) if m.status==crate::im_gateway::MailboxStatus::Acked)
        );
    }
}

#[tokio::test]
async fn mailbox_replay_fix_lease_loss_does_not_cancel_foreground() {
    let _lock = http_tests::env_lock().lock().await;
    use crate::handlers::im_gateway::tests::EnvVarGuard;
    let _allow = EnvVarGuard::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
    let (endpoint, calls, channel) = http_tests::spawn_fake_feishu_server().await;
    let d = tempfile::tempdir().unwrap();
    let _data_dir = crate::test_env::BifrostDataDirGuard::set(d.path());
    let s = setup(d.path(), &endpoint, &["slow-replay-foreground"]);
    let session = "slow-replay-foreground:ou_owner";
    assert_eq!(
        s.provider_store
            .get("slow-replay-foreground")
            .unwrap()
            .base_url,
        Some(endpoint)
    );
    let gate = d.path().join("block-foreground");
    std::fs::write(&gate, "wait").unwrap();
    put(
        &s.manager_store,
        d.path(),
        "slow-replay-foreground",
        "pending",
        MailboxMessageKind::Alert,
    );
    mail_replay::start(&s);
    until(6, || d.path().join("slow-replay-foreground").exists()).await;
    s.queue_manager
        .push_queue(session, "foreground after mail".into())
        .unwrap();
    std::fs::write(d.path().join("release"), "go").unwrap();
    until(6, || d.path().join("foreground").exists()).await;
    s.manager_store
        .ack_mailbox_messages(&["pending".into()], None, now_ms())
        .unwrap();
    put(
        &s.manager_store,
        d.path(),
        "slow-replay-foreground",
        "next",
        MailboxMessageKind::Alert,
    );
    mail_replay::wake(&s);
    tokio::time::sleep(Duration::from_secs(11)).await;
    assert_eq!(
        s.manager_store.mail_state("next").as_deref(),
        Some("queued")
    );
    assert!(s.agent_session_manager.is_session_active(session));
    std::fs::remove_file(gate).unwrap();
    until(6, || {
        s.manager_store.mail_state("next").as_deref() == Some("model_handled")
    })
    .await;
    assert!(!s.agent_session_manager.is_session_active(session));
    assert!(s.queue_manager.queue_status(session).is_empty());
    assert_eq!(
        std::fs::read_to_string(d.path().join("foreground"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert_eq!(
        calls
            .lock()
            .iter()
            .filter(|(p, _)| p.ends_with("/im/v1/messages"))
            .count(),
        1
    );
    channel.abort();
}

#[tokio::test]
async fn mailbox_replay_fix_caps_parallel_sessions_and_refills_slots() {
    let _lock = http_tests::env_lock().lock().await;
    let d = tempfile::tempdir().unwrap();
    let _data_dir = crate::test_env::BifrostDataDirGuard::set(d.path());
    let ids = (0..=super::MAX_ACTIVE_SESSIONS)
        .map(|i| format!("slow-replay-limit-{i}"))
        .collect::<Vec<_>>();
    let providers = ids.iter().map(String::as_str).collect::<Vec<_>>();
    let s = setup(d.path(), "http://127.0.0.1:1", &providers);
    let db = &s.manager_store;
    for id in &providers {
        put(db, d.path(), id, id, MailboxMessageKind::Alert);
    }
    mail_replay::start(&s);
    let count = |state: &str| {
        providers
            .iter()
            .filter(|id| db.mail_state(id).as_deref() == Some(state))
            .count()
    };
    until(5, || count("leased") == super::MAX_ACTIVE_SESSIONS).await;
    mail_replay::wake(&s);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(count("queued"), 1);
    std::fs::write(d.path().join("release"), "go").unwrap();
    until(10, || count("model_handled") == providers.len()).await;
}
