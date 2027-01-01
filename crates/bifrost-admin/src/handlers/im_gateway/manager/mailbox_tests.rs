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
                let handler = service_fn(move |mut req: Request<Incoming>| {
                    let svc = Arc::clone(&svc);
                    async move {
                        if req.headers().contains_key("x-test-router-admin") {
                            req.extensions_mut()
                                .insert(crate::im_gateway::mail_authority::Principal::Admin);
                        }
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
    with_cap(addr, method, path_and_query, body, None).await
}
async fn with_cap(
    addr: SocketAddr,
    method: Method,
    path_and_query: &str,
    body: Option<Value>,
    cap: Option<&str>,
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
    let mut req = Request::builder()
        .method(method)
        .uri(path_and_query)
        .header("host", addr.to_string())
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(bytes)))
        .expect("build request");
    if cap.is_none()
        && !path_and_query.contains("anonymous=1")
        && !path_and_query.contains("forged=1")
    {
        req.headers_mut()
            .insert("x-test-router-admin", "yes".parse().unwrap());
    }
    if let Some(v) = cap {
        req.headers_mut()
            .insert("x-bifrost-mailbox-capability", v.parse().unwrap());
    }
    if path_and_query.contains("forged=1") {
        req.headers_mut()
            .insert("x-bifrost-mailbox-capability", "forged".parse().unwrap());
    }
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
            "body": "Please verify staging before tagging.",
            "topic":"Release checklist",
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
    service.provider_store.add(feishu).unwrap();
    // Use the stored endpoint identity even when loopback overrides are disabled.
    let feishu = service.provider_store.get("feishu-ctx").unwrap();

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
    assert!(!full_ctx.contains("worker:wt_ctx(Builder)"));
    assert!(!full_ctx.contains("[CI Red]"));
    assert!(full_ctx.contains("withheld"));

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
    // Mailbox visibility consults session epochs in the process-wide agent home.
    // Keep previous test runs and real sessions out of this provider's workspace.
    let _data_dir = crate::test_env::BifrostDataDirGuard::set(dir.path());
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

    let feishu = provider_with_ws(
        "feishu-mailbox-debounce",
        ImProviderType::Feishu,
        Some("ou_owner"),
        &ws,
    );
    let weixin = provider_with_ws(
        "weixin-mailbox-debounce",
        ImProviderType::Weixin,
        Some("ou_owner"),
        &ws,
    );
    service.provider_store.add(feishu.clone()).unwrap();
    service.provider_store.add(weixin.clone()).unwrap();

    let session_key = "feishu-mailbox-debounce:ou_owner";
    let m1 = service
        .manager_store
        .send_mailbox_message(
            crate::im_gateway::NewMailboxMessage {
                mail_id: Some("mail_deb_1".to_string()),
                workspace_dir: ws.display().to_string(),
                provider_id: "feishu-mailbox-debounce".to_string(),
                to_session_key: session_key.to_string(),
                from_kind: MailboxSenderKind::Manager,
                from_id: "weixin-mailbox-debounce:ou_owner".to_string(),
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
                provider_id: "feishu-mailbox-debounce".to_string(),
                to_session_key: session_key.to_string(),
                from_kind: MailboxSenderKind::Manager,
                from_id: "weixin-mailbox-debounce:ou_owner".to_string(),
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

    let route =
        super::resolve_callback_route_for_session(&service, "feishu-mailbox-debounce", session_key);
    service
        .manager_callbacks
        .enqueue_mailbox_notify(
            Arc::clone(&service),
            "feishu-mailbox-debounce".to_string(),
            session_key.to_string(),
            route.clone(),
            MailboxCallbackNotice::from_message(&m1.message),
        )
        .await;
    service
        .manager_callbacks
        .enqueue_mailbox_notify(
            Arc::clone(&service),
            "feishu-mailbox-debounce".to_string(),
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
    assert_eq!(runs[0]["provider"], "feishu-mailbox-debounce");
    assert_eq!(service.manager_callbacks.active_hop_count(session_key), 0);

    // Both mails were automatically marked read after callback completed.
    let read_mails = service
        .manager_store
        .list_mailbox_messages(session_key, Some(MailboxStatus::Read), 10, now_ms())
        .unwrap();
    assert_eq!(read_mails.len(), 2);

    // An explicit silent model result consumes mail without suppressing the
    // independent worker result in the same turn.
    let worker = sample_worker_task("wt_mixed", "feishu-mailbox-debounce", session_key, &ws);
    let pending = service
        .manager_store
        .send_mailbox_message(
            crate::im_gateway::NewMailboxMessage {
                mail_id: None,
                workspace_dir: ws.display().to_string(),
                provider_id: "feishu-mailbox-debounce".into(),
                to_session_key: session_key.into(),
                from_kind: MailboxSenderKind::Manager,
                from_id: "weixin-mailbox-debounce:ou_owner".into(),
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
        provider_id: "feishu-mailbox-debounce".into(),
        parent_session_key: session_key.into(),
        route: super::resolve_callback_route_for_session(
            &service,
            "feishu-mailbox-debounce",
            session_key,
        ),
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
    let replay = service
        .manager_store
        .send_mailbox_message(
            crate::im_gateway::NewMailboxMessage {
                mail_id: Some("silent_replay".to_string()),
                workspace_dir: ws.display().to_string(),
                provider_id: "feishu-mailbox-debounce".to_string(),
                to_session_key: session_key.to_string(),
                from_kind: MailboxSenderKind::Manager,
                from_id: "weixin-mailbox-debounce:ou_owner".to_string(),
                from_label: None,
                kind: MailboxMessageKind::Alert,
                topic: None,
                body: "Second coalesced notice".to_string(),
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

    let lease = service.manager_store.claim_mail(now_ms()).unwrap().unwrap();
    assert_eq!(lease.id, replay.message.mail_id);
    super::super::mail_replay::process(&service, lease).await;
    assert_eq!(
        service.manager_store.mail_state("silent_replay").as_deref(),
        Some("model_handled")
    );

    // Route resolution covers group/thread and provider owner fallback.
    let group_route = super::resolve_callback_route_for_session(
        &service,
        "feishu-mailbox-debounce",
        "im:feishu-mailbox-debounce:group:oc_grp1:thread:omt_th1",
    );
    assert_eq!(group_route, CallbackRoute::default());

    let owner_fallback = super::resolve_callback_route_for_session(
        &service,
        "weixin-mailbox-debounce",
        "complex:key:with:colons",
    );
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
    assert_eq!(codex_json["hasLabel"], true);
    assert!(!codex_json.to_string().contains("WeixinMgr"));
    assert_eq!(codex_json["hasTopic"], true);

    let plain_notice = MailboxCallbackNotice::from_message(&m2.message);
    let fallback_text =
        super::super::callbacks::format_mailbox_fallback_notice(&[long_notice, plain_notice]);
    assert!(fallback_text.contains("Workspace Mailbox"));
    assert!(!fallback_text.contains("Batch 1"));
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
    let original_id = receipt["message"]["mailId"].as_str().unwrap();
    assert!(render(&cfg, managed_instructions::Mode::Full).contains(original_id));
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
            assert!(!render(provider, mode).contains(original_id));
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

#[tokio::test]
async fn mailbox_policy_forged_credential() {
    let d = tempfile::tempdir().unwrap();
    let (addr, server) = spawn_test_server(Arc::new(ImGatewayService::new(d.path()))).await;
    let (status, _) = send_http(
        addr,
        Method::GET,
        "/_bifrost/api/im-gateway/manager/mailbox?session_key=fs:owner&forged=1",
        None,
    )
    .await;
    server.abort();
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn mailbox_policy_object_authorization_and_revocation() {
    let d = tempfile::tempdir().unwrap();
    let service = Arc::new(ImGatewayService::new(d.path()));
    let s = &service.manager_store;
    let (addr, server) = spawn_test_server(service.clone()).await;
    let session = "fs-cap:ou_owner";
    let peer = "fs-other:ou_owner";
    for id in ["fs-cap", "fs-other"] {
        service
            .provider_store
            .add(provider_with_ws(
                id,
                ImProviderType::Feishu,
                Some("ou_owner"),
                d.path(),
            ))
            .unwrap();
    }
    s.begin_mail_epoch(Some(addr.port())).unwrap();
    let admin = std::fs::read_to_string(
        d.path()
            .join("admin")
            .join(format!("mailbox-{}.key", addr.port())),
    )
    .unwrap();
    let cfg = service.provider_store.get("fs-cap").unwrap();
    let owner = s.mail_grant(&cfg, session, None, now_ms()).unwrap();
    let low = s
        .mail_grant(&cfg, "fs-cap:untrusted", None, now_ms())
        .unwrap();
    let expired = s.mail_grant(&cfg, session, None, 1).unwrap();
    let task = sample_worker_task("wt_auth", "fs-cap", session, d.path());
    s.create_task(&task).unwrap();
    let worker = s
        .mail_grant(&cfg, session, Some(&task.task_id), now_ms())
        .unwrap();
    let path = "/_bifrost/api/im-gateway/manager/mailbox";
    let inbox = format!("{path}?session_key={session}");
    let cross = format!("{path}?session_key={peer}");
    let send = format!("{path}/send");
    let ack = format!("{path}/ack");
    let forbidden = StatusCode::FORBIDDEN;
    assert_eq!(
        send_http(addr, Method::GET, &format!("{inbox}&anonymous=1"), None)
            .await
            .0,
        forbidden
    );
    for token in [&worker, &low, &expired] {
        assert_eq!(
            with_cap(addr, Method::GET, &inbox, None, Some(token))
                .await
                .0,
            forbidden
        );
    }
    assert_eq!(
        with_cap(addr, Method::GET, &cross, None, Some(&owner))
            .await
            .0,
        forbidden
    );
    assert_eq!(
        with_cap(addr, Method::GET, &inbox, None, Some(&admin))
            .await
            .0,
        StatusCode::OK
    );
    let report = json!({"fromKind":"worker","fromTaskId":"wt_auth","silent":true,"dedupeKey":"same","body":"synthetic-secret"});
    for bad in [
        json!({"fromKind":"manager","fromId":session,"toSessionKey":peer,"body":"other"}),
        json!({"fromTaskId":"wt_wrong","body":"other"}),
    ] {
        assert_eq!(
            with_cap(addr, Method::POST, &send, Some(bad), Some(&worker))
                .await
                .0,
            forbidden
        );
    }
    assert_eq!(
        with_cap(
            addr,
            Method::POST,
            &send,
            Some(report.clone()),
            Some(&owner)
        )
        .await
        .0,
        forbidden
    );
    let (st, result) = with_cap(
        addr,
        Method::POST,
        &send,
        Some(report.clone()),
        Some(&worker),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{result}");
    let id = result["message"]["mailId"].as_str().unwrap();
    assert_eq!(result["deliveryState"], "stored");
    assert_eq!(
        with_cap(
            addr,
            Method::POST,
            &send,
            Some(report.clone()),
            Some(&worker)
        )
        .await
        .0,
        StatusCode::OK
    );
    let mut conflict = report;
    conflict["body"] = json!("unrelated");
    let (st, err) = with_cap(addr, Method::POST, &send, Some(conflict), Some(&worker)).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert!(!err.to_string().contains("synthetic-secret"));
    let read = format!("{path}/{id}");
    let request = json!({"mailId":id});
    for t in [&worker, &low] {
        assert_eq!(
            with_cap(addr, Method::GET, &read, None, Some(t)).await.0,
            forbidden
        );
        assert_eq!(
            with_cap(addr, Method::POST, &ack, Some(request.clone()), Some(t))
                .await
                .0,
            forbidden
        );
    }
    assert_eq!(
        with_cap(
            addr,
            Method::GET,
            &format!("{read}?session_key={session}&requester_session={peer}"),
            None,
            Some(&owner)
        )
        .await
        .0,
        forbidden
    );
    assert_eq!(
        with_cap(addr, Method::GET, &read, None, Some(&owner))
            .await
            .1["message"]["body"],
        "synthetic-secret"
    );
    assert_eq!(
        with_cap(addr, Method::POST, &ack, Some(request), Some(&owner))
            .await
            .1["ackedCount"],
        1
    );
    let msg = json!({"fromId":session,"toSessionKey":peer,"body":"manager note"});
    assert_eq!(
        with_cap(addr, Method::POST, &send, Some(msg), Some(&owner))
            .await
            .0,
        StatusCode::CREATED
    );
    let mut changed = cfg.clone();
    changed.app_id = Some("other-tenant".into());
    service.provider_store.update(changed).unwrap();
    assert_eq!(
        with_cap(addr, Method::GET, &inbox, None, Some(&owner))
            .await
            .0,
        forbidden
    );
    assert_eq!(
        with_cap(addr, Method::GET, &read, None, Some(&admin))
            .await
            .0,
        forbidden
    );
    service.provider_store.update(cfg.clone()).unwrap();
    assert_eq!(
        with_cap(addr, Method::GET, &inbox, None, Some(&owner))
            .await
            .0,
        forbidden
    );
    s.begin_mail_epoch(Some(addr.port())).unwrap();
    for old in [&owner, &admin, &worker] {
        assert_eq!(
            with_cap(addr, Method::GET, &inbox, None, Some(old)).await.0,
            forbidden
        );
    }
    let mut moved = cfg.clone();
    let next = d.path().join("moved");
    std::fs::create_dir(&next).unwrap();
    moved.agent_config.as_mut().unwrap().manager_workspace = Some(next.display().to_string());
    service.provider_store.update(moved).unwrap();
    assert_eq!(send_http(addr, Method::GET, &read, None).await.0, forbidden);
    assert_eq!(
        send_http(addr, Method::GET, &inbox, None).await.1["messages"],
        json!([])
    );
    service.provider_store.update(cfg.clone()).unwrap();
    let fresh = s.mail_grant(&cfg, session, None, now_ms()).unwrap();
    assert_eq!(
        with_cap(addr, Method::GET, &inbox, None, Some(&fresh))
            .await
            .0,
        StatusCode::OK
    );
    service.provider_store.delete("fs-cap").unwrap();
    service.provider_store.add(cfg).unwrap();
    assert_eq!(
        with_cap(addr, Method::GET, &inbox, None, Some(&fresh))
            .await
            .0,
        forbidden
    );
    assert_eq!(send_http(addr, Method::GET, &read, None).await.0, forbidden);
    server.abort();
}

#[tokio::test]
async fn mailbox_policy_restart_alert_and_unknown_fence() {
    use crate::handlers::im_gateway::tests::{EnvVarGuard, IM_GATEWAY_TEST_ENV_LOCK};
    let _lock = IM_GATEWAY_TEST_ENV_LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await;
    let _allow = EnvVarGuard::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
    // An explicit rejection exercises all attempts without relying on OS connect timeouts.
    let (endpoint, captured, channel) = super::super::http_tests::spawn_fake_feishu_server().await;
    let d = tempfile::tempdir().unwrap();
    let session = "durable:ou_mailbox_reject";
    let s = Arc::new(ImGatewayService::new(d.path()));
    let mut cfg = provider_with_ws(
        "durable",
        ImProviderType::Feishu,
        Some("ou_mailbox_reject"),
        d.path(),
    );
    cfg.base_url = Some(endpoint.clone());
    cfg.secret_ref = Some("synthetic".into());
    s.provider_store.add(cfg).unwrap();
    let mut task = sample_worker_task("wt_durable", "durable", session, d.path());
    task.im_receive_id = Some("ou_mailbox_reject".into());
    s.manager_store.create_task(&task).unwrap();
    let (addr, server) = spawn_test_server(s.clone()).await;
    let url = "/_bifrost/api/im-gateway/manager/mailbox/send";
    let msg = json!({"fromTaskId":"wt_durable","kind":"alert","notify":true,"body":"private-secret","dedupeKey":"recover"});
    let (st, r) = send_http(addr, Method::POST, url, Some(msg.clone())).await;
    assert_eq!(st, StatusCode::CREATED, "{r}");
    assert_eq!(r["deliveryState"], "queued");
    assert_eq!(
        send_http(addr, Method::POST, url, Some(msg)).await.1["woke"],
        false
    );
    let id = r["message"]["mailId"].as_str().unwrap();
    server.abort();
    drop(s);
    let service = Arc::new(ImGatewayService::new(d.path()));
    configure_disabled_runner(&service);
    let store = &service.manager_store;
    let now = now_ms();
    let first = store.claim_mail(now).unwrap().unwrap();
    let other = crate::im_gateway::ImManagerStore::new(d.path());
    assert!(other.claim_mail(now + 1).unwrap().is_none());
    let lease = other.claim_mail(now + 30001).unwrap().unwrap();
    assert!(!store.renew_mail(&first, now + 30002, true));
    assert!(!store.finish_mail(&first, "delivered", now + 30002).unwrap());
    assert!(store.renew_mail(&lease, now + 30003, false));
    assert!(store.renew_mail(&lease, now + 30004, true));
    assert!(other.claim_mail(now + 60005).unwrap().is_none());
    assert_eq!(store.mail_state(id).as_deref(), Some("unknown"));
    assert!(
        matches!(store.read_mailbox_message(id,None,false,now+60006),Ok(crate::im_gateway::MailboxReadOutcome::Found(m)) if m.status==MailboxStatus::Unread)
    );
    let new = |key: &str| {
        store
            .send_mailbox_message(
                crate::im_gateway::NewMailboxMessage {
                    mail_id: Some(key.into()),
                    workspace_dir: d.path().display().to_string(),
                    provider_id: "durable".into(),
                    to_session_key: session.into(),
                    from_kind: MailboxSenderKind::Manager,
                    from_id: "p:owner".into(),
                    from_label: None,
                    kind: MailboxMessageKind::Alert,
                    topic: None,
                    body: "private-secret".into(),
                    delivery_mode: MailboxDeliveryMode::Notify,
                    dedupe_key: None,
                    hop_count: 0,
                    ttl_ms: None,
                },
                now_ms(),
                0,
                20,
            )
            .unwrap()
    };
    new("retry");
    let mut time = now_ms();
    for i in 1..=4 {
        let l = other.claim_mail(time).unwrap().unwrap();
        assert_eq!(l.attempts, i);
        assert!(other.finish_mail(&l, "retry", time).unwrap());
        assert!(store.claim_mail(time).unwrap().is_none());
        time += 20000;
    }
    assert_eq!(store.mail_state("retry").as_deref(), Some("failed"));
    for state in ["provider_accepted", "delivered", "model_handled"] {
        new(state);
        let l = store.claim_mail(now_ms()).unwrap().unwrap();
        assert!(store.finish_mail(&l, state, now_ms()).unwrap());
        assert!(
            matches!(store.read_mailbox_message(state,None,false,now_ms()),Ok(crate::im_gateway::MailboxReadOutcome::Found(m)) if m.status==MailboxStatus::Read)
        );
    }
    assert_eq!(
        service
            .provider_store
            .get("durable")
            .unwrap()
            .base_url
            .as_deref(),
        Some(endpoint.as_str())
    );
    new("wake");
    service.start_scheduler();
    super::super::mail_replay::wake(&service);
    tokio::time::timeout(Duration::from_secs(15), async {
        while !matches!(
            store.mail_state("wake").as_deref(),
            Some("unknown" | "failed" | "delivered")
        ) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("scheduler should finish the synthetic delivery attempts");
    assert_eq!(store.mail_state("wake").as_deref(), Some("unknown"));
    channel.abort();
    let attempts: Vec<_> = captured
        .lock()
        .iter()
        .filter(|(path, _)| path.ends_with("/im/v1/messages"))
        .map(|(_, body)| body["uuid"].clone())
        .collect();
    assert_eq!(attempts.len(), 3);
    assert!(attempts[0].as_str().is_some_and(|id| !id.is_empty()));
    assert!(attempts.iter().all(|id| id == &attempts[0]));
    let logs = service.message_log_store.list_by_provider("durable");
    assert!(!logs.is_empty());
    assert!(!serde_json::to_string(&logs)
        .unwrap()
        .contains("private-secret"));
    assert!(store.claim_mail(now + 200000).unwrap().is_none());
}

#[tokio::test]
async fn mailbox_policy_migrate_243_crash_and_two_restarts() {
    use rusqlite::{params, Connection};
    let d = tempfile::tempdir().unwrap();
    let session = "wx-migrate:ou_owner";
    let service = Arc::new(ImGatewayService::new(d.path()));
    let mut cfg = provider_with_ws(
        "wx-migrate",
        ImProviderType::Weixin,
        Some("ou_owner"),
        d.path(),
    );
    cfg.secret_ref = Some("synthetic-migration".into());
    service.provider_store.add(cfg).unwrap();
    let cfg = service.provider_store.get("wx-migrate").unwrap();
    let task = sample_worker_task("wt_proven", "wx-migrate", session, d.path());
    super::super::create_bound_task(&service, Some(&cfg), &task).unwrap();
    let db = service.manager_store.db_path().to_owned();
    drop(service);
    // Use an offline synthetic task and the exact pre-upgrade mailbox schema.
    let legacy = Connection::open(&db).unwrap();
    legacy.execute_batch("DROP TRIGGER cleanup_mail_intent; DROP TRIGGER cleanup_mail_scope;
 DROP TRIGGER im_manager_mailbox_delete_quota; DROP TABLE im_mail_task_scope; DROP TABLE im_mail_authority;
 DROP TABLE im_manager_mail_outbox; DROP TABLE im_manager_mailbox_quota; DROP TABLE im_manager_mailbox;").unwrap();
    legacy
        .execute_batch(include_str!("mailbox_v243.sql"))
        .unwrap();
    let now = now_ms();
    // v0.0.243 stored a canonical workspace key (including Windows case and separator normalization).
    let workspace = crate::im_gateway::peer_registry::normalize_workspace_dir(d.path());
    for (id, author, state) in [
        ("old", "wt_proven", "unread"),
        ("unowned", "wt_unknown", "unread"),
        ("handled", "wt_proven", "acked"),
    ] {
        legacy.execute("INSERT INTO im_manager_mailbox(mail_id,workspace_dir,provider_id,to_session_key,from_kind,from_id,kind,body,delivery_mode,hop_count,status,created_at,expires_at) VALUES(?1,?2,'wx-migrate',?3,'worker',?4,'alert','historical','notify',0,?5,?6,?7)",
 params![id,workspace,session,author,state,now,now+600000]).unwrap();
    }
    let snapshot = d.path().join("backup.db");
    legacy
        .execute("VACUUM INTO ?1", [snapshot.to_str().unwrap()])
        .unwrap();
    // Leave a real SQLite transaction unfinished between DDL and migration commit.
    legacy.execute_batch("BEGIN IMMEDIATE").unwrap();
    crate::im_gateway::mail_delivery::init(&legacy).unwrap();
    drop(legacy);
    let old = Connection::open(&db).unwrap();
    assert_eq!(
        old.query_row(
            "SELECT count(*) FROM sqlite_master WHERE name='im_manager_mail_outbox'",
            [],
            |r| r.get::<_, i32>(0)
        )
        .unwrap(),
        0
    );
    drop(old);
    let base = "/_bifrost/api/im-gateway/manager/mailbox";
    let mut fresh = String::new();
    for n in 0..3 {
        let service = Arc::new(ImGatewayService::new(d.path()));
        let (addr, server) = spawn_test_server(service.clone()).await;
        let path = |id: &str| format!("{base}/{id}?mark_read=false");
        assert_eq!(
            send_http(addr, Method::GET, &path("old"), None).await.1["message"]["status"],
            "unread"
        );
        assert_eq!(
            send_http(addr, Method::GET, &path("unowned"), None).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            send_http(addr, Method::GET, &path("handled"), None).await.1["message"]["status"],
            "acked"
        );
        let store = &service.manager_store;
        if n == 0 {
            assert!(store.claim_mail(now_ms()).unwrap().is_none());
            let next = sample_worker_task("wt_after", "wx-migrate", session, d.path());
            super::super::create_bound_task(&service, Some(&cfg), &next).unwrap();
            let (st,r)=send_http(addr,Method::POST,&format!("{base}/send"),Some(json!({"fromTaskId":"wt_after","kind":"alert","body":"new","dedupeKey":"migration"}))).await;
            assert_eq!(st, StatusCode::CREATED, "{r}");
            fresh = r["message"]["mailId"].as_str().unwrap().into();
        } else if n == 1 {
            let l = store.claim_mail(now_ms()).unwrap().unwrap();
            assert_eq!(l.id, fresh);
            assert!(store.finish_mail(&l, "model_handled", now_ms()).unwrap());
        } else {
            assert!(store.claim_mail(now_ms()).unwrap().is_none());
            assert_eq!(store.mail_state(&fresh).as_deref(), Some("model_handled"));
        }
        server.abort();
        drop(service);
    }
    let restored = Connection::open(snapshot).unwrap();
    assert_eq!(
        restored
            .query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "ok"
    );
    assert_eq!(
        restored
            .query_row("SELECT count(*) FROM im_manager_mailbox", [], |r| r
                .get::<_, i32>(0))
            .unwrap(),
        3
    );
}

#[tokio::test]
#[ignore = "requires BIFROST_MAILBOX_TEST_CLI"]
async fn mailbox_policy_real_cli_credential_lifecycle() {
    let d = tempfile::tempdir().unwrap();
    let s = Arc::new(ImGatewayService::new(d.path()));
    let (addr, server) = spawn_test_server(s.clone()).await;
    s.manager_store.begin_mail_epoch(Some(addr.port())).unwrap();
    let cfg = provider_with_ws(
        "local-cli",
        ImProviderType::Feishu,
        Some("ou_owner"),
        d.path(),
    );
    s.provider_store.add(cfg).unwrap();
    // Use the stored endpoint identity even when loopback overrides are disabled.
    let cfg = s.provider_store.get("local-cli").unwrap();
    let session = "local-cli:ou_owner";
    let task = sample_worker_task("wt_cli", "local-cli", session, d.path());
    s.manager_store.create_task(&task).unwrap();
    let worker = s
        .manager_store
        .mail_grant(&cfg, session, Some(&task.task_id), now_ms())
        .unwrap();
    let owner = s
        .manager_store
        .mail_grant(&cfg, session, None, now_ms())
        .unwrap();
    let cli = |args: &[&str], cap: Option<&str>| {
        let mut cmd =
            tokio::process::Command::new(std::env::var("BIFROST_MAILBOX_TEST_CLI").unwrap());
        cmd.env("BIFROST_DATA_DIR", d.path())
            .args([
                "--host",
                "127.0.0.1",
                "--port",
                &addr.port().to_string(),
                "agent",
            ])
            .args(args)
            .arg("--json");
        if let Some(key) = cap {
            cmd.env("BIFROST_MAILBOX_CAPABILITY", key);
        }
        async move { cmd.output().await.unwrap() }
    };
    let report = cli(
        &["report", "synthetic", "--task", "wt_cli", "--silent"],
        Some(&worker),
    )
    .await;
    assert!(
        report.status.success(),
        "{}",
        String::from_utf8_lossy(&report.stderr)
    );
    let result: Value = serde_json::from_slice(&report.stdout).unwrap();
    let id = result["message"]["mailId"].as_str().unwrap();
    let list = ["mailbox", "list", "--session", session];
    assert!(!cli(&list, Some(&worker)).await.status.success());
    assert!(cli(&list, None).await.status.success());
    assert!(
        cli(&["mailbox", "read", id, "--session", session], Some(&owner))
            .await
            .status
            .success()
    );
    assert!(
        cli(&["mailbox", "ack", id, "--session", session], Some(&owner))
            .await
            .status
            .success()
    );
    s.manager_store.begin_mail_epoch(Some(addr.port())).unwrap();
    assert!(!cli(&list, Some(&owner)).await.status.success());
    server.abort();
}

#[tokio::test]
async fn mailbox_policy_revoked_alert_never_sent_on_replay() {
    let d = tempfile::tempdir().unwrap();
    let s = Arc::new(ImGatewayService::new(d.path()));
    let provider = provider_with_ws(
        "revoked",
        ImProviderType::Feishu,
        Some("ou_owner"),
        d.path(),
    );
    s.provider_store.add(provider).unwrap();
    // Use the stored endpoint identity even when loopback overrides are disabled.
    let provider = s.provider_store.get("revoked").unwrap();
    let session = "revoked:ou_owner";
    let task = sample_worker_task("wt_revoked", "revoked", session, d.path());
    s.manager_store.create_task(&task).unwrap();
    let (addr, server) = spawn_test_server(s.clone()).await;
    let (st, r) = send_http(
        addr,
        Method::POST,
        "/_bifrost/api/im-gateway/manager/mailbox/send",
        Some(json!({"fromTaskId":task.task_id,"body":"private","kind":"alert"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{r}");
    let id = r["message"]["mailId"].as_str().unwrap();
    let l = s.manager_store.claim_mail(now_ms()).unwrap().unwrap();
    let original = s
        .manager_store
        .mail_grant(&provider, session, None, now_ms())
        .unwrap();
    let url = format!("/_bifrost/api/im-gateway/manager/mailbox/{id}?mark_read=false");
    assert_eq!(
        with_cap(addr, Method::GET, &url, None, Some(&original))
            .await
            .0,
        StatusCode::OK
    );
    let mut other = provider.clone();
    other.app_id = Some("new-tenant".into());
    s.provider_store.update(other).unwrap();
    assert_eq!(
        with_cap(addr, Method::GET, &url, None, Some(&original))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send_http(addr, Method::GET, &url, None).await.0,
        StatusCode::FORBIDDEN
    );
    super::super::mail_replay::process(&s, l).await;
    assert_eq!(s.manager_store.mail_state(id).as_deref(), Some("failed"));
    assert!(s.message_log_store.list_by_provider("revoked").is_empty());
    s.provider_store.update(provider.clone()).unwrap();
    assert_eq!(
        with_cap(addr, Method::GET, &url, None, Some(&original))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let old = s
        .manager_store
        .mail_grant(&provider, session, None, now_ms())
        .unwrap();
    assert_eq!(
        with_cap(addr, Method::GET, &url, None, Some(&old)).await.0,
        StatusCode::OK
    );
    crate::im_gateway::session_state::clear_session_state(session).unwrap();
    assert_eq!(
        with_cap(addr, Method::GET, &url, None, Some(&old)).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send_http(addr, Method::GET, &url, None).await.0,
        StatusCode::FORBIDDEN
    );
    server.abort();
}

#[test]
fn mailbox_policy_mutation_classification() {
    use crate::im_gateway::owner_auth::{classify_action, ActionClassificationInput, RiskTier};
    for subcommand in ["send", "ack"] {
        let c = classify_action(&ActionClassificationInput {
            command: Some(format!("bifrost agent mailbox {subcommand} data")),
            tool_name: Some("shell".into()),
            ..Default::default()
        });
        assert_eq!(c.risk_tier, RiskTier::Write);
    }
}

#[test]
fn mailbox_policy_worker_first_report_deadline_and_new_turn() {
    let d = tempfile::tempdir().unwrap();
    let service = ImGatewayService::new(d.path());
    let s = &service.manager_store;
    let session = "clock-worker:ou_owner";
    service
        .provider_store
        .add(provider_with_ws(
            "clock-worker",
            ImProviderType::Feishu,
            Some("ou_owner"),
            d.path(),
        ))
        .unwrap();
    let cfg = service.provider_store.get("clock-worker").unwrap();
    let task = sample_worker_task("wt_clock", "clock-worker", session, d.path());
    s.create_task(&task).unwrap();
    let grant = |clock| {
        s.mail_grant(&cfg, session, Some(&task.task_id), clock)
            .unwrap()
    };
    let valid = |token: &str, clock| matches!(s.mail_principal(token,std::slice::from_ref(&cfg),clock),Some(crate::im_gateway::mail_authority::Principal::Worker(id,_,_,_)) if id==task.task_id);
    let start = 10_000;
    let first = grant(start);
    let deadline = start + 900_000;
    assert!(valid(&first, deadline - 1));
    assert!(!valid(&first, deadline));
    // No use or implicit refresh on the original turn. Only the service issues a new grant.
    let next = grant(deadline + 1);
    assert!(!valid(&first, deadline + 2));
    assert!(valid(&next, deadline + 2));
    assert!(s
        .update_task_state(
            &task.task_id,
            ManagerTaskStatus::Stopped,
            None,
            None,
            None,
            None,
            None,
            Some(deadline + 3),
            deadline + 3
        )
        .unwrap());
    assert!(!valid(&next, deadline + 4));
}
