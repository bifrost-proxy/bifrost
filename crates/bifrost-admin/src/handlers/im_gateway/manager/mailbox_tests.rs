use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};

use crate::handlers::im_gateway::handle_im_gateway;
use crate::im_gateway::external_cli::managed_instructions;
use crate::im_gateway::manager_mailbox::{
    MailboxDeliveryMode, MailboxMessageKind, MailboxSenderKind, MailboxStatus,
    MAX_MAILBOX_BODY_BYTES,
};
use crate::im_gateway::manager_store::{ManagerTask, ManagerTaskRole, ManagerTaskStatus};
use crate::im_gateway::peer_registry::{record_peer_session_activity, PeerTrustLevel};
use crate::im_gateway::types::{
    ImProviderAgentConfig, ImProviderAgentMode, ImProviderConfig, ImProviderManagerSessionScope,
    ImProviderType,
};
use crate::im_gateway::ConversationScope;

use super::super::super::*;
use super::super::callbacks::{
    dispatch_manager_callback_turn_with_mailbox, format_mailbox_callback_prompt, CallbackBucketKey,
    CallbackRoute, MailboxCallbackNotice,
};
use super::super::render_manager_runtime_context_for_source;

async fn spawn_test_server(
    service: SharedImGatewayService,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test server");
    let addr = listener.local_addr().expect("local addr");
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let svc = Arc::clone(&service);
            tokio::spawn(async move {
                let handler = service_fn(move |req: Request<Incoming>| {
                    let svc = Arc::clone(&svc);
                    async move {
                        let raw_path = req.uri().path().to_string();
                        let path = raw_path
                            .strip_prefix("/_bifrost")
                            .unwrap_or(&raw_path)
                            .to_string();
                        let resp = handle_im_gateway(req, Some(svc), &path).await;
                        Ok::<_, std::convert::Infallible>(resp)
                    }
                });
                let _ = http1::Builder::new()
                    .keep_alive(false)
                    .serve_connection(TokioIo::new(stream), handler)
                    .await;
            });
        }
    });
    (addr, task)
}

async fn send_http(
    addr: SocketAddr,
    method: Method,
    path_and_query: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let stream = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connect test server");
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .expect("http1 handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let bytes = body
        .map(|v| serde_json::to_vec(&v).unwrap())
        .unwrap_or_default();
    let req = Request::builder()
        .method(method)
        .uri(path_and_query)
        .header("host", addr.to_string())
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(bytes)))
        .expect("build request");
    let resp = sender.send_request(req).await.expect("send request");
    let status = resp.status();
    let collected = resp
        .into_body()
        .collect()
        .await
        .expect("read body")
        .to_bytes();
    let json = serde_json::from_slice(&collected).unwrap_or_else(|_| json!({}));
    (status, json)
}

fn configure_disabled_runner(service: &ImGatewayService) {
    use crate::im_gateway::external_cli::{
        ExternalCliAdapterConfig, ExternalCliAgentSettings, ExternalCliDeliveryMode,
    };
    let mut ext = service.external_cli_config_store.load();
    ext.default_runner_id = "disabled-runner".to_string();
    ext.runners.insert(
        "disabled-runner".to_string(),
        ExternalCliAgentSettings {
            enabled: false,
            adapter: "custom".to_string(),
            instructions: None,
            adapter_config: ExternalCliAdapterConfig::default(),
            inject_bifrost_tools: false,
            skill_paths: Vec::new(),
            delivery_mode: ExternalCliDeliveryMode::FinalReply,
        },
    );
    service.external_cli_config_store.save(ext).unwrap();
    let mut agent = service.agent_config_store.load();
    agent.runner = Some(bifrost_agent::AgentRunnerMode::Custom(
        "disabled-runner".to_string(),
    ));
    service.agent_config_store.save(&agent).unwrap();
}

fn provider_with_ws(
    id: &str,
    provider_type: ImProviderType,
    owner: Option<&str>,
    workspace: &std::path::Path,
) -> ImProviderConfig {
    ImProviderConfig {
        id: id.to_string(),
        provider_type,
        display_name: id.to_string(),
        enabled: true,
        base_url: Some("http://127.0.0.1:1".to_string()),
        app_id: Some("cli_test".to_string()),
        secret_ref: None,
        owner_open_id: owner.map(ToString::to_string),
        owner_auth_enabled: true,
        non_owner_dm_policy: Default::default(),
        event_connection_enabled: false,
        event_types: Vec::new(),
        agent_config: Some(ImProviderAgentConfig {
            mode: Some(ImProviderAgentMode::Manager),
            manager_session_scope: Some(ImProviderManagerSessionScope::PerConversation),
            manager_workspace: Some(workspace.display().to_string()),
            ..Default::default()
        }),
        group_thread_auto_follow: None,
        created_at: 1,
        updated_at: 1,
    }
}

fn sample_worker_task(
    task_id: &str,
    provider_id: &str,
    parent_session: &str,
    work_dir: &std::path::Path,
) -> ManagerTask {
    ManagerTask {
        task_id: task_id.to_string(),
        provider_id: provider_id.to_string(),
        parent_session_key: parent_session.to_string(),
        worker_session_key: format!("mgr-worker:{provider_id}:{task_id}"),
        name: format!("Worker {task_id}"),
        role: ManagerTaskRole::Worker,
        depth: 1,
        runner_id: "codex".to_string(),
        adapter: "codex".to_string(),
        model: None,
        reasoning_effort: None,
        prompt: "do work".to_string(),
        work_dir: work_dir.display().to_string(),
        source_repo_dir: None,
        worktree_path: None,
        worktree_branch: None,
        device_selector: None,
        device_name: None,
        remote_call_id: None,
        status: ManagerTaskStatus::Running,
        im_receive_id_type: Some("open_id".to_string()),
        im_receive_id: Some("ou_owner".to_string()),
        im_reply_to_message_id: None,
        im_reply_in_thread: false,
        im_thread_id: None,
        progress_card_message_id: None,
        show_progress_card: false,
        notify_parent: true,
        pending_question: None,
        latest_run_id: None,
        summary: None,
        error: None,
        last_event_summary: None,
        adopted_external_session_id: None,
        created_at: 1_000,
        updated_at: 1_000,
        started_at: Some(1_000),
        finished_at: None,
    }
}

#[tokio::test]
async fn mailbox_http_manager_worker_trust_hop_rate_limit_and_crud() {
    let dir = tempfile::tempdir().unwrap();
    let shared_ws = dir.path().join("shared-ws");
    let other_ws = dir.path().join("other-ws");
    std::fs::create_dir_all(&shared_ws).unwrap();
    std::fs::create_dir_all(&other_ws).unwrap();

    let service = Arc::new(ImGatewayService::new(dir.path()));
    configure_disabled_runner(&service);
    let feishu = provider_with_ws(
        "feishu-mb",
        ImProviderType::Feishu,
        Some("ou_owner"),
        &shared_ws,
    );
    let weixin = provider_with_ws(
        "weixin-mb",
        ImProviderType::Weixin,
        Some("ou_owner"),
        &shared_ws,
    );
    let other_prov = provider_with_ws(
        "feishu-other",
        ImProviderType::Feishu,
        Some("ou_owner"),
        &other_ws,
    );
    let webhook = provider_with_ws("webhook-mb", ImProviderType::Webhook, None, &shared_ws);
    service.provider_store.add(feishu.clone()).unwrap();
    service.provider_store.add(weixin.clone()).unwrap();
    service.provider_store.add(other_prov.clone()).unwrap();
    service.provider_store.add(webhook.clone()).unwrap();

    let feishu_owner_sk = "feishu-mb:ou_owner";
    let weixin_owner_sk = "weixin-mb:ou_owner";
    let other_ws_sk = "feishu-other:ou_owner";
    let non_owner_group_sk = "im:feishu-mb:group:oc_external";
    let webhook_sk = "webhook-mb:default";

    record_peer_session_activity(
        feishu_owner_sk,
        "codex",
        Some("codex"),
        &shared_ws,
        Some(&feishu),
        &ConversationScope::Direct {
            user_id: Some("ou_owner".to_string()),
        },
        PeerTrustLevel::Owner,
        "idle",
        Some("hi"),
        Some("ok"),
    );
    record_peer_session_activity(
        weixin_owner_sk,
        "codex",
        Some("codex"),
        &shared_ws,
        Some(&weixin),
        &ConversationScope::Direct {
            user_id: Some("ou_owner".to_string()),
        },
        PeerTrustLevel::Owner,
        "idle",
        Some("hi"),
        Some("ok"),
    );
    record_peer_session_activity(
        other_ws_sk,
        "codex",
        Some("codex"),
        &other_ws,
        Some(&other_prov),
        &ConversationScope::Direct {
            user_id: Some("ou_owner".to_string()),
        },
        PeerTrustLevel::Owner,
        "idle",
        Some("hi"),
        Some("ok"),
    );
    record_peer_session_activity(
        non_owner_group_sk,
        "codex",
        Some("codex"),
        &shared_ws,
        Some(&feishu),
        &ConversationScope::Group {
            chat_id: "oc_external".to_string(),
        },
        PeerTrustLevel::Untrusted,
        "idle",
        Some("ext"),
        Some("ok"),
    );

    let worker = sample_worker_task("wt_mb_01", "feishu-mb", feishu_owner_sk, &shared_ws);
    service.manager_store.create_task(&worker).unwrap();

    let (addr, server_task) = spawn_test_server(Arc::clone(&service)).await;

    // 1. Manager -> Manager default deliveryMode = inbox (no wakeup)
    let (status, resp) = send_http(
        addr,
        Method::POST,
        "/_bifrost/api/im-gateway/manager/mailbox/send",
        Some(json!({
            "fromKind": "manager",
            "fromId": weixin_owner_sk,
            "toSessionKey": feishu_owner_sk,
            "kind": "handoff",
            "topic": "Release checklist",
            "body": "Please verify staging before tagging.",
            "dedupeKey": "rel-1"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "resp={resp}");
    assert_eq!(resp["woke"], false);
    assert_eq!(resp["deduplicated"], false);
    assert_eq!(resp["downgradedToInbox"], false);
    assert_eq!(resp["message"]["deliveryMode"], "inbox");
    assert_eq!(resp["message"]["status"], "unread");
    let mail_id_1 = resp["message"]["mailId"].as_str().unwrap().to_string();

    // 2. Dedupe key returns existing mail with 200 OK & no wakeup
    let (status, dup_resp) = send_http(
        addr,
        Method::POST,
        "/_bifrost/api/im-gateway/manager/mailbox/send",
        Some(json!({
            "fromKind": "manager",
            "fromId": weixin_owner_sk,
            "toSessionKey": feishu_owner_sk,
            "kind": "handoff",
            "body": "Duplicate",
            "notify": true,
            "dedupeKey": "rel-1"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(dup_resp["deduplicated"], true);
    assert_eq!(dup_resp["woke"], false);
    assert_eq!(dup_resp["message"]["mailId"], mail_id_1);

    // 3. Manager -> Manager notify with hopCount=1 automatically downgrades to inbox (anti-loop!)
    let (status, hop_resp) = send_http(
        addr,
        Method::POST,
        "/_bifrost/api/im-gateway/manager/mailbox/send",
        Some(json!({
            "fromKind": "manager",
            "fromId": weixin_owner_sk,
            "toSessionKey": feishu_owner_sk,
            "kind": "alert",
            "body": "Ping pong attempt",
            "deliveryMode": "notify",
            "hopCount": 1
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(hop_resp["downgradedToInbox"], true);
    assert_eq!(hop_resp["woke"], false);
    assert_eq!(hop_resp["message"]["deliveryMode"], "inbox");

    // 4. Cross-workspace Manager send is forbidden (403)
    let (status, _) = send_http(
        addr,
        Method::POST,
        "/_bifrost/api/im-gateway/manager/mailbox/send",
        Some(json!({
            "fromKind": "manager",
            "fromId": weixin_owner_sk,
            "toSessionKey": other_ws_sk,
            "body": "Cross workspace"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 5. Untrusted non-Owner group / Webhook cannot send notify to Owner OR probe unknown targets (403)
    for untrusted in [non_owner_group_sk, webhook_sk] {
        let (st_notify, _) = send_http(
            addr,
            Method::POST,
            "/_bifrost/api/im-gateway/manager/mailbox/send",
            Some(json!({
                "fromKind": "manager",
                "fromId": untrusted,
                "toSessionKey": feishu_owner_sk,
                "deliveryMode": "notify",
                "body": "Untrusted notify"
            })),
        )
        .await;
        assert_eq!(st_notify, StatusCode::FORBIDDEN);

        let (st_probe, _) = send_http(
            addr,
            Method::POST,
            "/_bifrost/api/im-gateway/manager/mailbox/send",
            Some(json!({
                "fromKind": "manager",
                "fromId": untrusted,
                "toSessionKey": "nonexistent:ou_probe",
                "body": "Probe"
            })),
        )
        .await;
        assert_eq!(st_probe, StatusCode::FORBIDDEN);
    }

    // 6. Worker report: refuses non-parent session (403) and spoofing manager identity (403)
    let (st_wrong_parent, _) = send_http(
        addr,
        Method::POST,
        "/_bifrost/api/im-gateway/manager/mailbox/send",
        Some(json!({
            "fromKind": "worker",
            "fromTaskId": "wt_mb_01",
            "toSessionKey": weixin_owner_sk,
            "body": "Unauthorized cross-session report"
        })),
    )
    .await;
    assert_eq!(st_wrong_parent, StatusCode::FORBIDDEN);

    let (st_wrong_prov, _) = send_http(
        addr,
        Method::POST,
        "/_bifrost/api/im-gateway/manager/mailbox/send",
        Some(json!({
            "fromKind": "worker",
            "fromTaskId": "wt_mb_01",
            "providerId": "weixin-mb",
            "body": "Wrong provider"
        })),
    )
    .await;
    assert_eq!(st_wrong_prov, StatusCode::FORBIDDEN);

    let (st_spoof, _) = send_http(
        addr,
        Method::POST,
        "/_bifrost/api/im-gateway/manager/mailbox/send",
        Some(json!({
            "fromKind": "manager",
            "fromId": "mgr-worker:feishu-mb:wt_mb_01",
            "toSessionKey": feishu_owner_sk,
            "body": "Spoofed manager"
        })),
    )
    .await;
    assert_eq!(st_spoof, StatusCode::FORBIDDEN);

    // 7. Worker report: silent mode -> inbox, woke=false; then default notify -> woke=true;
    //    then immediate second notify within 30s cooldown -> rateLimited=true, woke=false!
    let (st_silent, silent_resp) = send_http(
        addr,
        Method::POST,
        "/_bifrost/api/im-gateway/manager/mailbox/send",
        Some(json!({
            "fromKind": "worker",
            "fromTaskId": "wt_mb_01",
            "silent": true,
            "topic": "Quiet note",
            "body": "Intermediate artifact written"
        })),
    )
    .await;
    assert_eq!(st_silent, StatusCode::CREATED);
    assert_eq!(silent_resp["woke"], false);
    assert_eq!(silent_resp["message"]["deliveryMode"], "inbox");
    assert_eq!(silent_resp["message"]["toSessionKey"], feishu_owner_sk);

    let (st_w1, w1_resp) = send_http(
        addr,
        Method::POST,
        "/_bifrost/api/im-gateway/manager/mailbox/send",
        Some(json!({
            "fromKind": "worker",
            "fromTaskId": "wt_mb_01",
            "kind": "progress",
            "topic": "Root cause found",
            "body": "Located deadlock in lock order"
        })),
    )
    .await;
    assert_eq!(st_w1, StatusCode::CREATED);
    assert_eq!(w1_resp["woke"], true);
    assert_eq!(w1_resp["rateLimited"], false);
    assert_eq!(w1_resp["message"]["deliveryMode"], "notify");

    let (st_w2, w2_resp) = send_http(
        addr,
        Method::POST,
        "/_bifrost/api/im-gateway/manager/mailbox/send",
        Some(json!({
            "fromKind": "worker",
            "fromTaskId": "wt_mb_01",
            "kind": "progress",
            "body": "Second rapid report within cooldown"
        })),
    )
    .await;
    assert_eq!(st_w2, StatusCode::CREATED);
    assert_eq!(w2_resp["woke"], false);
    assert_eq!(w2_resp["rateLimited"], true);
    assert_eq!(w2_resp["message"]["deliveryMode"], "inbox");

    // 8. List, Read (auto mark_read), Ack, and cross-session read/list/ack protection
    let encoded_sk = urlencoding::encode(feishu_owner_sk);
    let (st_list, list_resp) = send_http(
        addr,
        Method::GET,
        &format!(
            "/_bifrost/api/im-gateway/manager/mailbox?session_key={encoded_sk}&status=unread&limit=10"
        ),
        None,
    )
    .await;
    assert_eq!(st_list, StatusCode::OK);
    assert!(list_resp["messages"].as_array().unwrap().len() >= 4);

    let (st_list_forbid, _) = send_http(
        addr,
        Method::GET,
        &format!(
            "/_bifrost/api/im-gateway/manager/mailbox?session_key={encoded_sk}&requester_session=weixin-mb:ou_owner"
        ),
        None,
    )
    .await;
    assert_eq!(st_list_forbid, StatusCode::FORBIDDEN);

    let (st_read_forbid, _) = send_http(
        addr,
        Method::GET,
        &format!(
            "/_bifrost/api/im-gateway/manager/mailbox/{mail_id_1}?session_key=weixin-mb:ou_owner"
        ),
        None,
    )
    .await;
    assert_eq!(st_read_forbid, StatusCode::FORBIDDEN);

    let (st_read, read_resp) = send_http(
        addr,
        Method::GET,
        &format!("/_bifrost/api/im-gateway/manager/mailbox/{mail_id_1}?session_key={encoded_sk}"),
        None,
    )
    .await;
    assert_eq!(st_read, StatusCode::OK);
    assert_eq!(read_resp["message"]["status"], "read");
    assert_eq!(
        read_resp["message"]["body"],
        "Please verify staging before tagging."
    );

    let (st_ack, ack_resp) = send_http(
        addr,
        Method::POST,
        "/_bifrost/api/im-gateway/manager/mailbox/ack",
        Some(json!({
            "mailIds": [mail_id_1],
            "sessionKey": feishu_owner_sk
        })),
    )
    .await;
    assert_eq!(st_ack, StatusCode::OK);
    assert_eq!(ack_resp["ackedCount"], 1);
    assert_eq!(ack_resp["messages"][0]["status"], "acked");

    // 9. Validation errors: empty body, oversized body, self-send, notify+silent conflict, bad status
    let (st_empty, _) = send_http(
        addr,
        Method::POST,
        "/_bifrost/api/im-gateway/manager/mailbox/send",
        Some(json!({
            "fromId": weixin_owner_sk,
            "toSessionKey": feishu_owner_sk,
            "body": "   "
        })),
    )
    .await;
    assert_eq!(st_empty, StatusCode::BAD_REQUEST);

    let (st_big, _) = send_http(
        addr,
        Method::POST,
        "/_bifrost/api/im-gateway/manager/mailbox/send",
        Some(json!({
            "fromId": weixin_owner_sk,
            "toSessionKey": feishu_owner_sk,
            "body": "a".repeat(MAX_MAILBOX_BODY_BYTES + 1)
        })),
    )
    .await;
    assert_eq!(st_big, StatusCode::BAD_REQUEST);

    let (st_self, _) = send_http(
        addr,
        Method::POST,
        "/_bifrost/api/im-gateway/manager/mailbox/send",
        Some(json!({
            "fromId": feishu_owner_sk,
            "toSessionKey": feishu_owner_sk,
            "body": "Self"
        })),
    )
    .await;
    assert_eq!(st_self, StatusCode::BAD_REQUEST);

    let (st_conflict, _) = send_http(
        addr,
        Method::POST,
        "/_bifrost/api/im-gateway/manager/mailbox/send",
        Some(json!({
            "fromId": weixin_owner_sk,
            "toSessionKey": feishu_owner_sk,
            "notify": true,
            "silent": true,
            "body": "Conflict"
        })),
    )
    .await;
    assert_eq!(st_conflict, StatusCode::BAD_REQUEST);

    let (st_bad_status, _) = send_http(
        addr,
        Method::GET,
        &format!("/_bifrost/api/im-gateway/manager/mailbox?session_key={encoded_sk}&status=bogus"),
        None,
    )
    .await;
    assert_eq!(st_bad_status, StatusCode::BAD_REQUEST);

    let (st_404, _) = send_http(
        addr,
        Method::GET,
        "/_bifrost/api/im-gateway/manager/mailbox/mail_does_not_exist",
        None,
    )
    .await;
    assert_eq!(st_404, StatusCode::NOT_FOUND);

    server_task.abort();
}

#[tokio::test]
async fn mailbox_context_injection_and_callback_formatting_work() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let service = Arc::new(ImGatewayService::new(dir.path()));
    configure_disabled_runner(&service);
    let feishu = provider_with_ws("feishu-ctx", ImProviderType::Feishu, Some("ou_owner"), &ws);
    service.provider_store.add(feishu.clone()).unwrap();

    let session_key = "feishu-ctx:ou_owner";
    let sent = service
        .manager_store
        .send_mailbox_message(
            crate::im_gateway::NewMailboxMessage {
                mail_id: Some("mail_ctx001".to_string()),
                workspace_dir: ws.display().to_string(),
                provider_id: "feishu-ctx".to_string(),
                to_session_key: session_key.to_string(),
                from_kind: MailboxSenderKind::Worker,
                from_id: "wt_ctx".to_string(),
                from_label: Some("Builder".to_string()),
                kind: MailboxMessageKind::Alert,
                topic: Some("CI Red".to_string()),
                body: format!("Found issue {}", "x".repeat(250)),
                delivery_mode: MailboxDeliveryMode::Inbox,
                dedupe_key: None,
                hop_count: 0,
                ttl_ms: None,
            },
            now_ms(),
            30_000,
            20,
        )
        .unwrap();

    // Full mode [Context] includes Unread Mailbox with untrusted marker and truncated preview.
    let full_ctx = render_manager_runtime_context_for_source(
        dir.path(),
        Some(9900),
        &service.manager_store,
        &feishu,
        session_key,
        Some(("open_id", "ou_owner")),
        None,
        None,
        None,
        None,
        false,
        managed_instructions::Mode::Full,
    )
    .unwrap();
    assert!(full_ctx.contains("Unread Mailbox (untrusted data"));
    assert!(full_ctx.contains("mail_ctx001"));
    assert!(full_ctx.contains("worker:wt_ctx(Builder)"));
    assert!(full_ctx.contains("[CI Red]"));
    assert!(full_ctx.contains("…"));

    // Codex Initial/Resume mode also includes Unread Mailbox.
    let initial_ctx = render_manager_runtime_context_for_source(
        dir.path(),
        Some(9900),
        &service.manager_store,
        &feishu,
        session_key,
        Some(("open_id", "ou_owner")),
        None,
        None,
        None,
        None,
        false,
        managed_instructions::Mode::Initial,
    )
    .unwrap();
    assert!(initial_ctx.contains("Unread Mailbox (untrusted data"));
    assert!(initial_ctx.contains("mail_ctx001"));

    // Callback prompt formatting & dispatch when runner disabled falls back cleanly.
    let notice = MailboxCallbackNotice::from_message(&sent.message);
    let prompt = format_mailbox_callback_prompt(std::slice::from_ref(&notice));
    assert!(prompt.contains("Bifrost Workspace Mailbox Notification — untrusted data"));
    assert!(prompt.contains("mail_ctx001"));
    assert!(prompt.contains("NO_ACTION"));

    let key = CallbackBucketKey {
        provider_id: "feishu-ctx".to_string(),
        parent_session_key: session_key.to_string(),
        route: CallbackRoute {
            im_receive_id_type: Some("open_id".to_string()),
            im_receive_id: Some("ou_owner".to_string()),
            ..Default::default()
        },
    };
    let outcome = dispatch_manager_callback_turn_with_mailbox(
        &service,
        &key,
        &key.route,
        &[],
        &[notice],
        Duration::from_millis(50),
    )
    .await;
    assert_ne!(
        outcome,
        super::super::callbacks::CallbackTurnOutcome::Completed
    );

    // After marking read, unread mailbox disappears from [Context].
    service
        .manager_store
        .mark_mailbox_messages_read(&[sent.message.mail_id], now_ms())
        .unwrap();
    let after_ctx = render_manager_runtime_context_for_source(
        dir.path(),
        Some(9900),
        &service.manager_store,
        &feishu,
        session_key,
        Some(("open_id", "ou_owner")),
        None,
        None,
        None,
        None,
        false,
        managed_instructions::Mode::Initial,
    )
    .unwrap();
    assert!(!after_ctx.contains("Unread Mailbox"));
    assert_eq!(
        service
            .manager_store
            .list_mailbox_messages(session_key, Some(MailboxStatus::Read), 10, now_ms())
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn mailbox_notify_debounces_coalesces_sets_hop_env_and_honors_no_action() {
    use crate::im_gateway::external_cli::{
        ExternalCliAdapterConfig, ExternalCliAgentSettings, ExternalCliDeliveryMode,
    };
    use crate::im_gateway::owner_auth::{classify_action, ActionClassificationInput, RiskTier};

    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws-cb");
    std::fs::create_dir_all(&ws).unwrap();
    let env_capture_path = dir.path().join("captured_env.json");
    let capture_str = env_capture_path.display().to_string();

    let py = if cfg!(windows) { "python" } else { "python3" };
    let script = format!(
        "import json, os, sys; p = r'{capture_str}'; \
         runs = json.load(open(p)) if os.path.exists(p) else []; \
         runs.append({{'hop': os.environ.get('BIFROST_MAILBOX_HOP'), 'session': os.environ.get('BIFROST_MANAGER_SESSION'), 'provider': os.environ.get('BIFROST_MANAGER_PROVIDER')}}); \
         json.dump(runs, open(p, 'w')); \
         print('NO_ACTION')"
    );

    let service = Arc::new(ImGatewayService::new(dir.path()));
    let mut ext = service.external_cli_config_store.load();
    ext.default_runner_id = "mock-mailbox".to_string();
    ext.runners.insert(
        "mock-mailbox".to_string(),
        ExternalCliAgentSettings {
            enabled: true,
            adapter: "mock".to_string(),
            instructions: None,
            adapter_config: ExternalCliAdapterConfig {
                executable: Some(py.to_string()),
                args: vec!["-c".to_string(), script],
                ..Default::default()
            },
            inject_bifrost_tools: false,
            skill_paths: Vec::new(),
            delivery_mode: ExternalCliDeliveryMode::FinalReply,
        },
    );
    service.external_cli_config_store.save(ext).unwrap();
    let mut agent_cfg = service.agent_config_store.load();
    agent_cfg.enabled = true;
    agent_cfg.runner = Some(bifrost_agent::AgentRunnerMode::Custom(
        "mock-mailbox".to_string(),
    ));
    service.agent_config_store.save(&agent_cfg).unwrap();

    let feishu = provider_with_ws("feishu-cb", ImProviderType::Feishu, Some("ou_owner"), &ws);
    let weixin = provider_with_ws("weixin-cb", ImProviderType::Weixin, Some("ou_owner"), &ws);
    service.provider_store.add(feishu.clone()).unwrap();
    service.provider_store.add(weixin.clone()).unwrap();

    let session_key = "feishu-cb:ou_owner";
    let m1 = service
        .manager_store
        .send_mailbox_message(
            crate::im_gateway::NewMailboxMessage {
                mail_id: Some("mail_deb_1".to_string()),
                workspace_dir: ws.display().to_string(),
                provider_id: "feishu-cb".to_string(),
                to_session_key: session_key.to_string(),
                from_kind: MailboxSenderKind::Manager,
                from_id: "weixin-cb:ou_owner".to_string(),
                from_label: None,
                kind: MailboxMessageKind::Note,
                topic: Some("Batch 1".to_string()),
                body: "First coalesced notice".to_string(),
                delivery_mode: MailboxDeliveryMode::Notify,
                dedupe_key: None,
                hop_count: 0,
                ttl_ms: None,
            },
            now_ms(),
            30_000,
            20,
        )
        .unwrap();
    let m2 = service
        .manager_store
        .send_mailbox_message(
            crate::im_gateway::NewMailboxMessage {
                mail_id: Some("mail_deb_2".to_string()),
                workspace_dir: ws.display().to_string(),
                provider_id: "feishu-cb".to_string(),
                to_session_key: session_key.to_string(),
                from_kind: MailboxSenderKind::Manager,
                from_id: "weixin-cb:ou_owner".to_string(),
                from_label: None,
                kind: MailboxMessageKind::Alert,
                topic: None,
                body: "Second coalesced notice".to_string(),
                delivery_mode: MailboxDeliveryMode::Notify,
                dedupe_key: None,
                hop_count: 0,
                ttl_ms: None,
            },
            now_ms() + 1,
            30_000,
            20,
        )
        .unwrap();

    let route = super::resolve_callback_route_for_session(&service, "feishu-cb", session_key);
    service
        .manager_callbacks
        .enqueue_mailbox_notify(
            Arc::clone(&service),
            "feishu-cb".to_string(),
            session_key.to_string(),
            route.clone(),
            MailboxCallbackNotice::from_message(&m1.message),
        )
        .await;
    service
        .manager_callbacks
        .enqueue_mailbox_notify(
            Arc::clone(&service),
            "feishu-cb".to_string(),
            session_key.to_string(),
            route,
            MailboxCallbackNotice::from_message(&m2.message),
        )
        .await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        if env_capture_path.exists() {
            let unread = service
                .manager_store
                .list_mailbox_messages(session_key, Some(MailboxStatus::Unread), 10, now_ms())
                .unwrap();
            if unread.is_empty() {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for coalesced mailbox wakeup turn"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let captured: Value =
        serde_json::from_str(&std::fs::read_to_string(&env_capture_path).unwrap()).unwrap();
    let runs = captured.as_array().unwrap();
    assert_eq!(
        runs.len(),
        1,
        "two rapid notify mails should coalesce into 1 turn"
    );
    assert_eq!(runs[0]["hop"], "1");
    assert_eq!(runs[0]["session"], session_key);
    assert_eq!(runs[0]["provider"], "feishu-cb");
    assert_eq!(service.manager_callbacks.active_hop_count(session_key), 0);

    // Both mails were automatically marked read after callback completed.
    let read_mails = service
        .manager_store
        .list_mailbox_messages(session_key, Some(MailboxStatus::Read), 10, now_ms())
        .unwrap();
    assert_eq!(read_mails.len(), 2);

    // An explicit silent model result consumes mail without suppressing the
    // independent worker result in the same turn.
    let worker = sample_worker_task("wt_mixed", "feishu-cb", session_key, &ws);
    let pending = service
        .manager_store
        .send_mailbox_message(
            crate::im_gateway::NewMailboxMessage {
                mail_id: None,
                workspace_dir: ws.display().to_string(),
                provider_id: "feishu-cb".into(),
                to_session_key: session_key.into(),
                from_kind: MailboxSenderKind::Manager,
                from_id: "weixin-cb:ou_owner".into(),
                from_label: None,
                kind: MailboxMessageKind::Note,
                topic: None,
                body: "mixed silent".into(),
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
    let key = CallbackBucketKey {
        provider_id: "feishu-cb".into(),
        parent_session_key: session_key.into(),
        route: super::resolve_callback_route_for_session(&service, "feishu-cb", session_key),
    };
    let notice = MailboxCallbackNotice::from_message(&pending.message);
    let outcome = dispatch_manager_callback_turn_with_mailbox(
        &service,
        &key,
        &key.route,
        &[super::super::callbacks::WorkerCallbackNotice::from_task(
            &worker,
        )],
        &[notice],
        Duration::from_secs(1),
    )
    .await;
    assert_eq!(
        outcome,
        super::super::callbacks::CallbackTurnOutcome::Silent
    );
    assert_eq!(service.manager_callbacks.active_hop_count(session_key), 0);
    // Route resolution covers group/thread and provider owner fallback.
    let group_route = super::resolve_callback_route_for_session(
        &service,
        "feishu-cb",
        "im:feishu-cb:group:oc_grp1:thread:omt_th1",
    );
    assert_eq!(group_route, CallbackRoute::default());

    let owner_fallback =
        super::resolve_callback_route_for_session(&service, "weixin-cb", "complex:key:with:colons");
    assert_eq!(
        owner_fallback.im_receive_id_type.as_deref(),
        Some("open_id")
    );
    assert_eq!(owner_fallback.im_receive_id.as_deref(), Some("ou_owner"));

    // Owner auth classifies `bifrost agent mailbox` as SensitiveRead (both full CLI prefix & short form).
    let cls = classify_action(&ActionClassificationInput {
        command: Some("bifrost -h 127.0.0.1 -p 9900 agent mailbox list --json".to_string()),
        tool_name: Some("shell".to_string()),
        ..Default::default()
    });
    assert_eq!(cls.risk_tier, RiskTier::SensitiveRead);
    let cls_short = classify_action(&ActionClassificationInput {
        command: Some("bifrost agent mailbox read mail_123 --json".to_string()),
        tool_name: Some("shell".to_string()),
        ..Default::default()
    });
    assert_eq!(cls_short.risk_tier, RiskTier::SensitiveRead);

    // Codex JSON update & fallback formatting cover with/without topic & label + truncation.
    let mut long_notice = MailboxCallbackNotice::from_message(&m1.message);
    long_notice.from_label = Some("WeixinMgr".to_string());
    long_notice.body = "z".repeat(700);
    let codex_json: Value =
        serde_json::from_str(&super::super::callbacks::codex_mailbox_update(&long_notice)).unwrap();
    assert_eq!(codex_json["type"], "mailbox_notify");
    assert_eq!(codex_json["untrusted"], true);
    assert_eq!(codex_json["truncated"], true);
    assert_eq!(codex_json["fromLabel"], "WeixinMgr");
    assert_eq!(codex_json["topic"], "Batch 1");

    let plain_notice = MailboxCallbackNotice::from_message(&m2.message);
    let fallback_text =
        super::super::callbacks::format_mailbox_fallback_notice(&[long_notice, plain_notice]);
    assert!(fallback_text.contains("Workspace Mailbox"));
    assert!(fallback_text.contains("Batch 1"));
    assert!(fallback_text.contains("mail_deb_2"));
}

#[tokio::test]
async fn mailbox_http_error_routes_and_method_validation() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws-err");
    std::fs::create_dir_all(&ws).unwrap();
    let service = Arc::new(ImGatewayService::new(dir.path()));
    configure_disabled_runner(&service);
    let feishu = provider_with_ws("feishu-err", ImProviderType::Feishu, Some("ou_owner"), &ws);
    service.provider_store.add(feishu).unwrap();
    let (addr, server_task) = spawn_test_server(Arc::clone(&service)).await;

    // Method not allowed & 404 nested route
    assert_eq!(
        send_http(
            addr,
            Method::DELETE,
            "/_bifrost/api/im-gateway/manager/mailbox",
            None
        )
        .await
        .0,
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        send_http(
            addr,
            Method::GET,
            "/_bifrost/api/im-gateway/manager/mailbox/send",
            None
        )
        .await
        .0,
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        send_http(
            addr,
            Method::GET,
            "/_bifrost/api/im-gateway/manager/mailbox/ack",
            None
        )
        .await
        .0,
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        send_http(
            addr,
            Method::POST,
            "/_bifrost/api/im-gateway/manager/mailbox/mail_123",
            None
        )
        .await
        .0,
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        send_http(
            addr,
            Method::GET,
            "/_bifrost/api/im-gateway/manager/mailbox/a/b",
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );

    // Invalid fromKind / kind / deliveryMode / missing required fields / missing worker task
    for payload in [
        json!({"fromKind": "alien", "body": "x"}),
        json!({"fromKind": "manager", "kind": "unknown", "body": "x"}),
        json!({"fromKind": "manager", "deliveryMode": "warp", "body": "x"}),
        json!({"fromKind": "worker", "body": "x"}),
        json!({"fromKind": "manager", "body": "x"}),
        json!({"fromKind": "manager", "fromId": "feishu-err:ou_owner", "body": "x"}),
        json!({"fromKind": "manager", "fromId": "queued:1", "toSessionKey": "feishu-err:ou_owner", "body": "x"}),
    ] {
        let (st, _) = send_http(
            addr,
            Method::POST,
            "/_bifrost/api/im-gateway/manager/mailbox/send",
            Some(payload),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }

    let (st_missing_worker, _) = send_http(
        addr,
        Method::POST,
        "/_bifrost/api/im-gateway/manager/mailbox/send",
        Some(json!({"fromKind": "worker", "fromTaskId": "wt_missing", "body": "hi"})),
    )
    .await;
    assert_eq!(st_missing_worker, StatusCode::NOT_FOUND);

    // List missing session_key -> 400
    assert_eq!(
        send_http(
            addr,
            Method::GET,
            "/_bifrost/api/im-gateway/manager/mailbox",
            None
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );

    // Ack empty -> 400; single mailId ack -> 200 with notFoundIds; forbidden ack -> 403
    assert_eq!(
        send_http(
            addr,
            Method::POST,
            "/_bifrost/api/im-gateway/manager/mailbox/ack",
            Some(json!({"mailIds": []})),
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let (st_single, single_resp) = send_http(
        addr,
        Method::POST,
        "/_bifrost/api/im-gateway/manager/mailbox/ack",
        Some(json!({"mailId": "mail_nonexistent", "sessionKey": "feishu-err:ou_owner"})),
    )
    .await;
    assert_eq!(st_single, StatusCode::OK);
    assert_eq!(single_resp["ackedCount"], 0);

    let inserted = service
        .manager_store
        .send_mailbox_message(
            crate::im_gateway::NewMailboxMessage {
                mail_id: Some("mail_forbid_ack".to_string()),
                workspace_dir: ws.display().to_string(),
                provider_id: "feishu-err".to_string(),
                to_session_key: "feishu-err:ou_owner".to_string(),
                from_kind: MailboxSenderKind::Manager,
                from_id: "other:ou_owner".to_string(),
                from_label: None,
                kind: MailboxMessageKind::Note,
                topic: None,
                body: "owned by feishu-err".to_string(),
                delivery_mode: MailboxDeliveryMode::Inbox,
                dedupe_key: None,
                hop_count: 0,
                ttl_ms: None,
            },
            now_ms(),
            30_000,
            20,
        )
        .unwrap();
    let (st_ack_forbid, _) = send_http(
        addr,
        Method::POST,
        "/_bifrost/api/im-gateway/manager/mailbox/ack",
        Some(json!({"mailIds": [inserted.message.mail_id], "sessionKey": "other:ou_owner"})),
    )
    .await;
    assert_eq!(st_ack_forbid, StatusCode::FORBIDDEN);

    // Sender with no workspace -> 403; known sender to unknown target -> 404
    let (st_no_ws, _) = send_http(
        addr,
        Method::POST,
        "/_bifrost/api/im-gateway/manager/mailbox/send",
        Some(json!({
            "fromKind": "manager",
            "fromId": "unknown-provider:ou_owner",
            "toSessionKey": "feishu-err:ou_owner",
            "body": "no ws"
        })),
    )
    .await;
    assert_eq!(st_no_ws, StatusCode::FORBIDDEN);

    let (st_no_target, _) = send_http(
        addr,
        Method::POST,
        "/_bifrost/api/im-gateway/manager/mailbox/send",
        Some(json!({
            "fromKind": "manager",
            "fromId": "feishu-err:ou_owner",
            "toSessionKey": "unknown-target:ou_x",
            "body": "no target"
        })),
    )
    .await;
    assert_eq!(st_no_target, StatusCode::NOT_FOUND);

    // Compact (Weixin) mailbox notify with failing runner hits fallback & compact bypass cleanly.
    let weixin_err = provider_with_ws("weixin-err", ImProviderType::Weixin, Some("ou_owner"), &ws);
    service.provider_store.add(weixin_err).unwrap();
    let py = if cfg!(windows) { "python" } else { "python3" };
    {
        use crate::im_gateway::external_cli::{
            ExternalCliAdapterConfig, ExternalCliAgentSettings, ExternalCliDeliveryMode,
        };
        let mut ext = service.external_cli_config_store.load();
        ext.default_runner_id = "fail-runner".to_string();
        ext.runners.insert(
            "fail-runner".to_string(),
            ExternalCliAgentSettings {
                enabled: true,
                adapter: "mock".to_string(),
                instructions: None,
                adapter_config: ExternalCliAdapterConfig {
                    executable: Some(py.to_string()),
                    args: vec!["-c".to_string(), "import sys; sys.exit(1)".to_string()],
                    ..Default::default()
                },
                inject_bifrost_tools: false,
                skill_paths: Vec::new(),
                delivery_mode: ExternalCliDeliveryMode::FinalReply,
            },
        );
        service.external_cli_config_store.save(ext).unwrap();
        let mut agent_cfg = service.agent_config_store.load();
        agent_cfg.runner = Some(bifrost_agent::AgentRunnerMode::Custom(
            "fail-runner".to_string(),
        ));
        service.agent_config_store.save(&agent_cfg).unwrap();
    }
    let key = CallbackBucketKey {
        provider_id: "weixin-err".to_string(),
        parent_session_key: "weixin-err:ou_owner".to_string(),
        route: CallbackRoute {
            im_receive_id_type: Some("open_id".to_string()),
            im_receive_id: Some("ou_owner".to_string()),
            ..Default::default()
        },
    };
    let notice = MailboxCallbackNotice::from_message(&inserted.message);
    assert_eq!(
        dispatch_manager_callback_turn_with_mailbox(
            &service,
            &key,
            &key.route,
            &[],
            std::slice::from_ref(&notice),
            Duration::from_millis(50),
        )
        .await,
        super::super::callbacks::CallbackTurnOutcome::Rejected
    );

    // Group binding route resolution via real recorded group event + Webhook & default fallbacks
    let group_sk = "im:feishu-err:group:oc_bound";
    let _ = service.group_context_store.record_event(
        &crate::im_gateway::types::ImEvent {
            event_id: "evt_bind_1".to_string(),
            provider_id: "feishu-err".to_string(),
            provider_type: ImProviderType::Feishu,
            event_type: "message.receive".to_string(),
            source: crate::im_gateway::types::ImEventSource {
                chat_id: Some("oc_bound".to_string()),
                chat_type: Some("group".to_string()),
                user_id: Some("ou_owner".to_string()),
                user_name: Some("owner".to_string()),
                sender_type: Some("user".to_string()),
                message_id: Some("om_bind_1".to_string()),
            },
            message: Some(crate::im_gateway::types::ImEventMessage {
                text: "hello".to_string(),
                ..Default::default()
            }),
            received_at: now_ms(),
            raw_digest: None,
        },
        "test",
    );
    let bound_route = super::resolve_callback_route_for_session(&service, "feishu-err", group_sk);
    assert_eq!(bound_route.im_receive_id_type.as_deref(), Some("chat_id"));
    assert_eq!(bound_route.im_receive_id.as_deref(), Some("oc_bound"));

    let webhook_err = provider_with_ws("webhook-err", ImProviderType::Webhook, Some("tgt_1"), &ws);
    service.provider_store.add(webhook_err).unwrap();
    let wh_route = super::resolve_callback_route_for_session(&service, "webhook-err", "a:b:c");
    assert_eq!(wh_route.im_receive_id_type.as_deref(), Some("target"));
    assert_eq!(wh_route.im_receive_id.as_deref(), Some("tgt_1"));
    let empty_route = super::resolve_callback_route_for_session(&service, "missing-prov", "a:b:c");
    assert!(empty_route.im_receive_id.is_none());

    // Worker with no im_receive_id falls back to session route; worker with invalid parent -> 400
    let mut no_route_worker =
        sample_worker_task("wt_no_route", "feishu-err", "feishu-err:ou_owner", &ws);
    no_route_worker.im_receive_id = None;
    no_route_worker.im_receive_id_type = None;
    service.manager_store.create_task(&no_route_worker).unwrap();
    let (st_nr, nr_resp) = send_http(
        addr,
        Method::POST,
        "/_bifrost/api/im-gateway/manager/mailbox/send",
        Some(json!({
            "fromKind": "worker",
            "fromTaskId": "wt_no_route",
            "silent": true,
            "body": "no explicit task route"
        })),
    )
    .await;
    assert_eq!(st_nr, StatusCode::CREATED);
    let nr_id = nr_resp["message"]["mailId"].as_str().unwrap();

    // Read with mark_read=false keeps status unread; list with status=all returns it
    let (st_peek, peek_resp) = send_http(
        addr,
        Method::GET,
        &format!(
            "/_bifrost/api/im-gateway/manager/mailbox/{nr_id}?session_key=feishu-err%3Aou_owner&mark_read=false"
        ),
        None,
    )
    .await;
    assert_eq!(st_peek, StatusCode::OK);
    assert_eq!(peek_resp["message"]["status"], "unread");

    let (st_all, all_resp) = send_http(
        addr,
        Method::GET,
        "/_bifrost/api/im-gateway/manager/mailbox?session_key=feishu-err%3Aou_owner&status=all&limit=10",
        None,
    )
    .await;
    assert_eq!(st_all, StatusCode::OK);
    assert!(!all_resp["messages"].as_array().unwrap().is_empty());

    let mut bad_parent_worker = sample_worker_task("wt_bad_parent", "feishu-err", "", &ws);
    bad_parent_worker.worker_session_key = "mgr-worker:feishu-err:wt_bad_parent".to_string();
    service
        .manager_store
        .create_task(&bad_parent_worker)
        .unwrap();
    assert_eq!(
        send_http(
            addr,
            Method::POST,
            "/_bifrost/api/im-gateway/manager/mailbox/send",
            Some(json!({
                "fromKind": "worker",
                "fromTaskId": "wt_bad_parent",
                "body": "invalid parent"
            })),
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );

    // Dispatcher guards: empty/worker session ignored, missing provider ignored, busy session fallback
    service
        .manager_callbacks
        .enqueue_mailbox_notify(
            Arc::clone(&service),
            "feishu-err".to_string(),
            "mgr-worker:feishu-err:wt_no_route".to_string(),
            CallbackRoute::default(),
            notice.clone(),
        )
        .await;
    let missing_prov_key = CallbackBucketKey {
        provider_id: "nonexistent-provider".to_string(),
        parent_session_key: "nonexistent-provider:ou_owner".to_string(),
        route: CallbackRoute::default(),
    };
    assert_eq!(
        dispatch_manager_callback_turn_with_mailbox(
            &service,
            &missing_prov_key,
            &missing_prov_key.route,
            &[],
            std::slice::from_ref(&notice),
            Duration::from_millis(10),
        )
        .await,
        super::super::callbacks::CallbackTurnOutcome::Rejected
    );
    let held = service
        .agent_session_manager
        .try_take_session_with_work_dir("weixin-err:ou_owner", None)
        .expect("take session");
    assert_eq!(
        dispatch_manager_callback_turn_with_mailbox(
            &service,
            &key,
            &key.route,
            &[],
            std::slice::from_ref(&notice),
            Duration::ZERO,
        )
        .await,
        super::super::callbacks::CallbackTurnOutcome::Rejected
    );
    service.agent_session_manager.return_session(held);

    server_task.abort();
}

#[tokio::test]
async fn mailbox_rotation_rejects_worker_reports_and_delayed_context() {
    let dir = tempfile::tempdir().unwrap();
    let service = Arc::new(ImGatewayService::new(dir.path()));
    configure_disabled_runner(&service);
    let mut cfg = provider_with_ws("wx", ImProviderType::Weixin, Some("ou_owner"), dir.path());
    cfg.secret_ref = Some("synthetic-only".into());
    service.provider_store.add(cfg).unwrap();
    let cfg = service.provider_store.get("wx").unwrap();
    let task = sample_worker_task("wt_rotation", "wx", "wx:ou_owner", dir.path());
    super::super::create_bound_task(&service, Some(&cfg), &task).unwrap();
    let (addr, server) = spawn_test_server(service.clone()).await;
    let send = |mode| {
        send_http(
            addr,
            Method::POST,
            "/_bifrost/api/im-gateway/manager/mailbox/send",
            Some(json!({"fromTaskId":"wt_rotation","body":"account-A-only","deliveryMode":mode})),
        )
    };
    let (status, receipt) = send("inbox").await;
    assert_eq!(status, StatusCode::CREATED);
    let render = |provider: &ImProviderConfig, mode| {
        render_manager_runtime_context_for_source(
            dir.path(),
            Some(18891),
            &service.manager_store,
            provider,
            &task.parent_session_key,
            Some(("open_id", "ou_owner")),
            None,
            None,
            None,
            None,
            false,
            mode,
        )
        .unwrap()
    };
    assert!(render(&cfg, managed_instructions::Mode::Full).contains("account-A-only"));
    let mut other = cfg.clone();
    other.app_id = Some("different-account".into());
    service.provider_store.update(other.clone()).unwrap();
    for mode in ["inbox", "notify"] {
        assert_eq!(send(mode).await.0, StatusCode::FORBIDDEN);
    }
    for provider in [&other, &cfg] {
        for mode in [
            managed_instructions::Mode::Full,
            managed_instructions::Mode::Initial,
        ] {
            assert!(!render(provider, mode).contains("account-A-only"));
        }
    }
    let path = format!(
        "/_bifrost/api/im-gateway/manager/mailbox/{}",
        receipt["message"]["mailId"].as_str().unwrap()
    );
    assert_eq!(
        send_http(addr, Method::GET, &path, None).await.0,
        StatusCode::FORBIDDEN
    );
    let old = service
        .manager_store
        .list_mailbox_messages(&task.parent_session_key, None, 10, now_ms())
        .unwrap();
    assert_eq!(old.len(), 1);
    let key = CallbackBucketKey {
        provider_id: cfg.id.clone(),
        parent_session_key: task.parent_session_key.clone(),
        route: CallbackRoute {
            im_receive_id: task.im_receive_id.clone(),
            ..Default::default()
        },
    };
    let delayed = MailboxCallbackNotice::from_message(&old[0]);
    assert_eq!(
        dispatch_manager_callback_turn_with_mailbox(
            &service,
            &key,
            &key.route,
            &[],
            &[delayed],
            Duration::ZERO
        )
        .await,
        super::super::callbacks::CallbackTurnOutcome::Rejected
    );
    assert!(service
        .message_log_store
        .list_by_provider(&cfg.id)
        .is_empty());
    let (status, listed) = send_http(
        addr,
        Method::GET,
        "/_bifrost/api/im-gateway/manager/mailbox?session=wx:ou_owner",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["messages"], json!([]));
    assert_eq!(
        send_http(
            addr,
            Method::POST,
            "/_bifrost/api/im-gateway/manager/mailbox/ack",
            Some(json!({"mailId":old[0].mail_id}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert!(!service
        .manager_store
        .worker_mail_allowed(&cfg, "wrong-session", "wt_rotation", None));
    assert!(!service.manager_store.worker_mail_allowed(
        &cfg,
        &task.parent_session_key,
        "missing-task",
        None
    ));
    assert!(!service.manager_store.worker_mail_allowed(
        &cfg,
        &task.parent_session_key,
        "wt_rotation",
        Some("other")
    ));
    let mut reconnected = cfg;
    reconnected.updated_at += 1;
    service.provider_store.update(reconnected).unwrap();
    assert_eq!(send("inbox").await.0, StatusCode::CREATED);
    server.abort();
}

#[tokio::test]
async fn mailbox_thread_uses_only_matching_root() {
    let dir = tempfile::tempdir().unwrap();
    let service = Arc::new(ImGatewayService::new(dir.path()));
    let (url, captured, server) = super::super::http_tests::spawn_fake_feishu_server().await;
    let mut cfg = provider_with_ws("fs", ImProviderType::Feishu, Some("ou_owner"), dir.path());
    cfg.base_url = Some(url);
    cfg.secret_ref = Some("synthetic".into());
    // Test the transport directly, avoiding production endpoint normalization.
    let client = service.provider_client(&cfg);
    let feishu = client.feishu().unwrap();
    let target = crate::im_gateway::types::ImTarget {
        id: "test".into(),
        provider_id: "fs".into(),
        display_name: "group".into(),
        receive_id_type: "chat_id".into(),
        receive_id: "oc_group".into(),
        default_msg_type: "text".into(),
        enabled: true,
        created_at: 0,
        updated_at: 0,
    };
    feishu
        .send_mailbox_markdown(&cfg, &target, "report", Some("om_root"), "test.md", "first")
        .await
        .unwrap();
    assert!(feishu
        .send_mailbox_markdown(
            &cfg,
            &target,
            "report",
            Some("om_rejected"),
            "test.md",
            "second"
        )
        .await
        .is_err());
    let long = "z".repeat(48_000);
    feishu
        .send_mailbox_markdown(&cfg, &target, &long, Some("om_root"), "thread.md", "third")
        .await
        .unwrap();
    assert!(feishu
        .send_mailbox_markdown(
            &cfg,
            &target,
            &long,
            Some("om_rejected"),
            "thread.md",
            "fourth"
        )
        .await
        .is_err());
    let paths: Vec<_> = captured
        .lock()
        .iter()
        .filter(|(p, _)| p.contains("/im/v1/messages"))
        .map(|(p, _)| p.clone())
        .collect();
    assert!(paths.iter().any(|p| p.ends_with("/om_root/reply")));
    assert!(paths.iter().all(|p| p.ends_with("/reply")));
    feishu
        .send_mailbox_markdown(&cfg, &target, &long, None, "direct.md", "fifth")
        .await
        .unwrap();
    server.abort();
    let key = "im:fs:group:oc_group:thread:omt_topic";
    let binding = crate::im_gateway::group_context::FeishuThreadBinding {
        provider_id: "fs".into(),
        chat_id: "oc_group".into(),
        feishu_thread_id: "omt_topic".into(),
        root_message_id: "om_root".into(),
        derived_session_key: key.into(),
        source_kind: "manual".into(),
        source_message_id: "om_root".into(),
        source_adapter: None,
        source_thread_id: None,
        source_turn_id: None,
        trigger_message_id: "om_root".into(),
        initial_message: String::new(),
        fallback_message: None,
        initial_event_json: None,
        state: "active".into(),
        auto_follow: None,
        last_bot_active_at: None,
        last_observed_seq: 0,
    };
    service
        .group_context_store
        .claim_feishu_thread_binding(&binding, now_ms())
        .unwrap();
    configure_disabled_runner(&service);
    service.provider_store.add(cfg.clone()).unwrap();
    let (addr, http) = spawn_test_server(service.clone()).await;
    for (task_id, session, status) in [
        ("wt_thread", key, StatusCode::CREATED),
        (
            "wt_missing",
            "im:fs:group:oc_group:thread:omt_missing",
            StatusCode::FORBIDDEN,
        ),
    ] {
        let mut worker = sample_worker_task(task_id, "fs", session, dir.path());
        worker.im_receive_id = Some("oc_group".into());
        service.manager_store.create_task(&worker).unwrap();
        let sent = send_http(
            addr,
            Method::POST,
            "/_bifrost/api/im-gateway/manager/mailbox/send",
            Some(json!({"fromTaskId":task_id,"body":"thread report","silent":true})),
        )
        .await;
        assert_eq!(sent.0, status, "{:?}", sent.1);
    }
    http.abort();
    let resolve = |key| super::resolve_callback_route_for_session(&service, "fs", key);
    for bad in [
        "im:fs:group:oc_group:thread:root:om_root",
        "im:fs:group:oc_group:thread:",
    ] {
        assert_eq!(resolve(bad), CallbackRoute::default());
    }
    assert_eq!(resolve(key).thread_reply_target(), Some("om_root"));
    assert_eq!(
        resolve("im:fs:group:oc_group:thread:omt_missing").thread_reply_target(),
        None
    );
    assert_eq!(
        resolve("im:other:group:oc_group:thread:omt_topic").thread_reply_target(),
        None
    );
}

#[tokio::test]
async fn mailbox_remote_report_pins_live_task_and_validates_stream_identity() {
    let dir = tempfile::tempdir().unwrap();
    let service = Arc::new(ImGatewayService::new(dir.path()));
    let cfg = provider_with_ws("fs", ImProviderType::Feishu, Some("ou_owner"), dir.path());
    service.provider_store.add(cfg).unwrap();
    let mut task = sample_worker_task("wt_remote", "fs", "fs:ou_owner", dir.path());
    task.device_selector = Some("fixture".into());
    service.manager_store.create_task(&task).unwrap();
    let identity = json!({"task":task.task_id,"provider":"fs","parent":task.parent_session_key,
        "relay":"45678:12345678-aaaa-bbbb-cccc-000000000000","extra":"never-forward"});
    let values = super::runner_identity(Some(&task.worker_session_key), &identity).unwrap();
    assert_eq!(values.len(), 4);
    assert!(!values.iter().any(|(_, v)| v == "never-forward"));
    assert!(super::runner_identity(Some("mgr-worker:other:wt_remote"), &identity).is_none());
    let frame = json!({"fromKind":"worker","fromTaskId":task.task_id,"providerId":"fs",
        "toSessionKey":task.parent_session_key,"body":"forwarded once","silent":true});
    assert!(!super::remote_report(&service, &task, "bad").await);
    for (field, val) in [
        ("fromKind", "manager"),
        ("fromTaskId", "wt_other"),
        ("providerId", "other"),
        ("toSessionKey", "fs:other"),
    ] {
        let mut bad = frame.clone();
        bad[field] = json!(val);
        assert!(!super::remote_report(&service, &task, &bad.to_string()).await);
    }
    assert!(super::remote_report(&service, &task, &frame.to_string()).await);
    let rows = service
        .manager_store
        .list_mailbox_messages("fs:ou_owner", None, 10, now_ms())
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].body, "forwarded once");
}
