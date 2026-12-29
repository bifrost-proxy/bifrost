use super::*;

#[tokio::test]
async fn http_admin_owner_grants_and_internal_approval_check_end_to_end() {
    let tmp = tempfile::tempdir().unwrap();
    let service = Arc::new(ImGatewayService::new(tmp.path()));
    let provider = mock_feishu_provider("https://open.feishu.cn/open-apis", Some("ou_owner"), true);
    service.provider_store.add(provider.clone()).unwrap();
    let base_url = start_im_gateway_test_server(Arc::clone(&service)).await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. Toggle owner_auth_enabled via PATCH /providers/:id
    let get_resp: Value = http
        .get(format!(
            "{base_url}/_bifrost/api/im-gateway/providers/feishu-main"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(get_resp["owner_auth_enabled"], true);

    http.patch(format!(
        "{base_url}/_bifrost/api/im-gateway/providers/feishu-main"
    ))
    .json(&json!({ "owner_auth_enabled": false }))
    .send()
    .await
    .unwrap();
    let patched: Value = http
        .get(format!(
            "{base_url}/_bifrost/api/im-gateway/providers/feishu-main"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(patched["owner_auth_enabled"], false);

    // 2. Owner grants CRUD via Admin HTTP API
    service
        .owner_grant_store
        .add_grant(OwnerGrant {
            grant_id: "og_http_1".to_string(),
            provider_id: "feishu-main".to_string(),
            chat_id: Some("oc_group_1".to_string()),
            requester_open_id: "ou_guest".to_string(),
            granted_by_open_id: "ou_owner".to_string(),
            scope: OwnerGrantScope::MultiUse,
            thread_scope_key: None,
            session_key: None,
            risk_tier: RiskTier::Write,
            action_pattern: "cmd:cargo test".to_string(),
            summary: "cargo test".to_string(),
            max_uses: Some(5),
            use_count: 1,
            created_at: 1000,
        })
        .unwrap();

    let grants: Value = http
        .get(format!(
            "{base_url}/_bifrost/api/im-gateway/providers/feishu-main/owner-grants"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(grants.as_array().unwrap().len(), 1);
    assert_eq!(grants[0]["grant_id"], "og_http_1");
    assert_eq!(grants[0]["chat_id"], "oc_group_1");
    assert_eq!(grants[0]["max_uses"], 5);
    assert_eq!(grants[0]["use_count"], 1);

    let del_one = http
        .delete(format!(
            "{base_url}/_bifrost/api/im-gateway/providers/feishu-main/owner-grants/og_http_1"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(del_one.status(), StatusCode::OK);

    service
        .owner_grant_store
        .add_grant(OwnerGrant {
            grant_id: "og_http_2".to_string(),
            provider_id: "feishu-main".to_string(),
            chat_id: Some("oc_group_1".to_string()),
            requester_open_id: "ou_guest".to_string(),
            granted_by_open_id: "ou_owner".to_string(),
            scope: OwnerGrantScope::SessionAlways,
            thread_scope_key: Some("t".to_string()),
            session_key: Some("sk_1".to_string()),
            risk_tier: RiskTier::SensitiveRead,
            action_pattern: "sensitive_path:~/.config/".to_string(),
            summary: "cfg".to_string(),
            max_uses: None,
            use_count: 0,
            created_at: 2000,
        })
        .unwrap();
    let clear_resp: Value = http
        .delete(format!(
            "{base_url}/_bifrost/api/im-gateway/providers/feishu-main/owner-grants"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(clear_resp["removed"], 1);

    // 3. Internal approval check endpoint enforces Bearer token auth
    let unauth = http
        .post(format!(
            "{base_url}/_bifrost/api/im-gateway/internal/owner-approval/check"
        ))
        .json(&ActionClassificationInput {
            tool_name: Some("Read".to_string()),
            paths: vec!["src/lib.rs".to_string()],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let wrong_tok = http
        .post(format!(
            "{base_url}/_bifrost/api/im-gateway/internal/owner-approval/check"
        ))
        .header("Authorization", "Bearer bogus_token")
        .json(&ActionClassificationInput {
            tool_name: Some("Read".to_string()),
            paths: vec!["src/lib.rs".to_string()],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_tok.status(), StatusCode::UNAUTHORIZED);

    // Valid token + PublicRead -> 200 OK allowed
    let deliverer = Arc::new(FeishuOwnerApprovalDeliverer::new(
        service.provider_client(&provider),
        provider.clone(),
        sample_group_event("ou_guest", None),
        Arc::clone(&service.message_log_store),
    ));
    let lease = service
        .owner_approval_coordinator
        .register_turn(ActiveTurnApprovalContext {
            turn_id: "turn_http_1".to_string(),
            provider_id: "feishu-main".to_string(),
            owner_open_id: Some("ou_owner".to_string()),
            requester_open_id: "ou_guest".to_string(),
            requester_name: None,
            source_chat_id: Some("oc_group_1".to_string()),
            source_chat_type: Some("group".to_string()),
            source_thread_id: None,
            source_message_id: None,
            session_key: "sk_http_1".to_string(),
            thread_scope_key: "t_http_1".to_string(),
            workspace_roots: vec!["/tmp/ws".to_string()],
            deliverer,
            stop_callback: Arc::new(|| Box::pin(async {})),
            owner_takeover_authorized: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });

    let ok_resp: Value = http
        .post(format!(
            "{base_url}/_bifrost/api/im-gateway/internal/owner-approval/check"
        ))
        .header("Authorization", format!("Bearer {}", lease.bearer_token()))
        .json(&ActionClassificationInput {
            tool_name: Some("Read".to_string()),
            paths: vec!["/tmp/ws/README.md".to_string()],
            cwd: Some("/tmp/ws".to_string()),
            ..Default::default()
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ok_resp["allowed"], true);
    assert_eq!(ok_resp["riskTier"], "public_read");

    // 4. Callback handler rejects non-owner and executes owner revoke cleanly
    service
        .owner_grant_store
        .add_grant(OwnerGrant {
            grant_id: "og_cb_1".to_string(),
            provider_id: "feishu-main".to_string(),
            chat_id: Some("oc_group_1".to_string()),
            requester_open_id: "ou_guest".to_string(),
            granted_by_open_id: "ou_owner".to_string(),
            scope: OwnerGrantScope::SessionAlways,
            thread_scope_key: Some("t1".to_string()),
            session_key: Some("sk1".to_string()),
            risk_tier: RiskTier::Write,
            action_pattern: "cmd:cargo build".to_string(),
            summary: "build".to_string(),
            max_uses: None,
            use_count: 0,
            created_at: 3000,
        })
        .unwrap();
    let guest_cb = sample_group_event("ou_guest", None);
    handle_owner_approval_callback_command(
        OwnerApprovalCallbackCommand::RevokeGrant {
            grant_id: "og_cb_1".to_string(),
        },
        &service.provider_client(&provider),
        &provider,
        &service.provider_store,
        &guest_cb,
        Some(&service.owner_approval_coordinator),
        &service.message_log_store,
    )
    .await;
    // Grant must STILL exist because guest is not owner
    assert_eq!(
        service
            .owner_grant_store
            .list_for_provider("feishu-main")
            .unwrap()
            .len(),
        1
    );
}

#[cfg(unix)]
#[tokio::test]
async fn app_server_approval_bridge_auto_allows_public_read_and_suspends_on_write_and_deny_stop() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let ws_str = tmp.path().display().to_string();
    let mock_bin = tmp.path().join("mock-codex-approval.py");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, sys

if "--version" in sys.argv:
    print("codex-cli 0.1.0")
    sys.exit(0)

WS = {ws_json}

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def recv():
    line = sys.stdin.readline()
    return json.loads(line) if line else None

def recv_response(expected_id):
    while True:
        msg = recv()
        if msg is None:
            return None
        if msg.get("id") == expected_id and "result" in msg:
            return msg
        if msg.get("method") == "account/rateLimits/read":
            send({{"jsonrpc": "2.0", "id": msg.get("id"), "result": {{}}}})

while True:
    msg = recv()
    if msg is None:
        break
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"serverInfo": {{"name": "mock"}}}}}})
    elif m == "thread/start":
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"thread": {{"id": "thr_1"}}}}}})
    elif m == "turn/start":
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"turn": {{"id": "turn_1"}}}}}})
        # 1. PublicRead command -> should auto-accept
        send({{"jsonrpc": "2.0", "id": 501, "method": "item/commandExecution/requestApproval", "params": {{"command": ["git", "status"], "cwd": WS}}}})
        r1 = recv_response(501)
        d1 = r1.get("result", {{}}).get("decision")
        # 2. Write command -> should suspend until Owner accepts
        send({{"jsonrpc": "2.0", "id": 502, "method": "item/commandExecution/requestApproval", "params": {{"command": ["cargo", "test"], "cwd": WS}}}})
        r2 = recv_response(502)
        d2 = r2.get("result", {{}}).get("decision")
        # 3. Critical fileChange -> Owner clicks DenyAndStop
        send({{"jsonrpc": "2.0", "id": 503, "method": "item/fileChange/requestApproval", "params": {{"fileChanges": {{"~/.ssh/id_rsa": {{"type": "update"}}}}}}}})
        r3 = recv_response(503)
        d3 = r3.get("result", {{}}).get("decision")
        send({{"jsonrpc": "2.0", "method": "item/completed", "params": {{"threadId": "thr_1", "turnId": "turn_1", "item": {{"type": "agentMessage", "text": f"decisions={{d1}},{{d2}},{{d3}}"}}}}}})
        while True:
            nxt = recv()
            if nxt is None:
                break
            if nxt.get("method") == "turn/interrupt":
                send({{"jsonrpc": "2.0", "id": nxt.get("id"), "result": {{}}}})
                break
        break
"#,
        ws_json = serde_json::to_string(&ws_str).unwrap()
    );
    std::fs::write(&mock_bin, script).unwrap();
    let mut perms = std::fs::metadata(&mock_bin).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&mock_bin, perms).unwrap();

    struct NotifyDeliverer {
        prompts: Arc<tokio::sync::Mutex<Vec<OwnerApprovalPrompt>>>,
        notify: Arc<tokio::sync::Notify>,
    }
    impl OwnerApprovalCardDeliverer for NotifyDeliverer {
        fn deliver_approval_card(
            &self,
            prompt: OwnerApprovalPrompt,
        ) -> crate::im_gateway::owner_auth::coordinator::BoxFuture<
            'static,
            Result<crate::im_gateway::owner_auth::ApprovalDeliveryOutcome, String>,
        > {
            let prompts = Arc::clone(&self.prompts);
            let notify = Arc::clone(&self.notify);
            Box::pin(async move {
                prompts.lock().await.push(prompt);
                notify.notify_one();
                Ok(crate::im_gateway::owner_auth::ApprovalDeliveryOutcome::default())
            })
        }
        fn settle_approval_card(
            &self,
            _s: crate::im_gateway::owner_auth::coordinator::OwnerApprovalCardSettlement,
        ) -> crate::im_gateway::owner_auth::coordinator::BoxFuture<'static, ()> {
            Box::pin(async {})
        }
    }

    let prompts = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let notify = Arc::new(tokio::sync::Notify::new());
    let deliverer = Arc::new(NotifyDeliverer {
        prompts: Arc::clone(&prompts),
        notify: Arc::clone(&notify),
    });
    let grant_store = Arc::new(crate::im_gateway::ImOwnerGrantStore::new(tmp.path()));
    let coord = Arc::new(OwnerApprovalCoordinator::with_timeout(
        grant_store,
        Duration::from_secs(10),
    ));
    let turn_ctx = ActiveTurnApprovalContext {
        turn_id: "turn_app_1".to_string(),
        provider_id: "feishu-main".to_string(),
        owner_open_id: Some("ou_owner".to_string()),
        requester_open_id: "ou_guest".to_string(),
        requester_name: None,
        source_chat_id: Some("oc_group_1".to_string()),
        source_chat_type: Some("group".to_string()),
        source_thread_id: None,
        source_message_id: None,
        session_key: "sk_app_1".to_string(),
        thread_scope_key: "t_app_1".to_string(),
        workspace_roots: vec![ws_str.clone()],
        deliverer,
        stop_callback: Arc::new(|| Box::pin(async {})),
        owner_takeover_authorized: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };

    let coord_for_handler = Arc::clone(&coord);
    let ctx_for_handler = turn_ctx.clone();
    let ws_for_handler = ws_str.clone();
    let handler: crate::im_gateway::external_cli::AppServerApprovalHandler = Arc::new(move |req| {
        let coord = Arc::clone(&coord_for_handler);
        let ctx = ctx_for_handler.clone();
        let ws = ws_for_handler.clone();
        Box::pin(async move {
            let res = coord
                .evaluate_and_wait(&ctx, req.into_classification_input(vec![ws]))
                .await;
            if res.allowed {
                crate::im_gateway::external_cli::AppServerApprovalDecision::Accept
            } else if res.stop_turn {
                crate::im_gateway::external_cli::AppServerApprovalDecision::DeclineAndStop
            } else {
                crate::im_gateway::external_cli::AppServerApprovalDecision::Decline
            }
        })
    });

    let runtime = ExternalCliRuntime::new(tmp.path().join("runs"));
    let req = ExternalCliRunRequest {
        message: "run checks".to_string(),
        images: Vec::new(),
        files: Vec::new(),
        operation: "chat".to_string(),
        params: Value::Null,
        provider_id: Some("feishu-main".to_string()),
        runner_id: None,
        session_key: Some("sk_app_1".to_string()),
        runtime: "external_cli".to_string(),
        adapter: "codex".to_string(),
        work_dir: Some(tmp.path().to_path_buf()),
        instructions: None,
        adapter_config: ExternalCliAdapterConfig {
            executable: Some(mock_bin.display().to_string()),
            transport: Some(ExternalCliTransport::AppServer),
            danger_full_access: Some(false),
            approval_policy: Some("untrusted".to_string()),
            ..Default::default()
        },
        allow_work_dirs: vec![ws_str],
        inject_bifrost_tools: false,
        skill_paths: Vec::new(),
    };

    let run_handle = tokio::spawn(async move {
        runtime
            .run_with_progress_and_approval(req, None, Some(handler))
            .await
    });

    // Wait for first card (cargo test — PublicRead git status was auto-allowed without a card!)
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let notified = notify.notified();
            if !prompts.lock().await.is_empty() {
                break;
            }
            notified.await;
        }
    })
    .await
    .expect("timed out waiting for first Write approval prompt");
    let first_prompt = prompts.lock().await[0].clone();
    assert_eq!(first_prompt.classification.risk_tier, RiskTier::Write);
    coord
        .resolve_approval(
            "feishu-main",
            "ou_owner",
            "ou_owner",
            &first_prompt.approval_id,
            OwnerApprovalDecision::AllowOnce,
        )
        .await;

    // Wait for second card (~/.ssh/id_rsa — CriticalSensitive) -> Owner clicks DenyAndStop
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let notified = notify.notified();
            if prompts.lock().await.len() >= 2 {
                break;
            }
            notified.await;
        }
    })
    .await
    .expect("timed out waiting for second CriticalSensitive approval prompt");
    let second_prompt = prompts.lock().await[1].clone();
    assert_eq!(
        second_prompt.classification.risk_tier,
        RiskTier::CriticalSensitive
    );
    coord
        .resolve_approval(
            "feishu-main",
            "ou_owner",
            "ou_owner",
            &second_prompt.approval_id,
            OwnerApprovalDecision::DenyAndStop,
        )
        .await;

    let run_result = run_handle.await.unwrap().expect("app_server run result");
    assert_eq!(run_result.status, ExternalCliRunStatus::Stopped);
}

#[tokio::test]
async fn owner_approval_settlement_callbacks_event_loop_p2p_toggle_and_feishu_member_cache() {
    let _loopback = ScopedEnv::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");
    let state = Arc::new(Mutex::new(MockFeishuServerState {
        chat_mode: "group".to_string(),
        owner_in_chat: true,
        ephemeral_should_fail: false,
        requests: Arc::new(Mutex::new(Vec::new())),
    }));
    let base_url = start_mock_feishu_server(Arc::clone(&state)).await;
    let tmp = tempfile::tempdir().unwrap();
    let service = Arc::new(ImGatewayService::new(tmp.path()));
    let provider = mock_feishu_provider(&base_url, Some("ou_owner"), true);
    service.provider_store.add(provider.clone()).unwrap();
    let client = service.provider_client(&provider);

    // 1. Feishu is_user_in_chat cache hit + empty arg error
    let feishu = client.feishu().unwrap();
    assert!(feishu
        .is_user_in_chat(&provider, "", "ou_owner")
        .await
        .is_err());
    assert!(feishu
        .is_user_in_chat(&provider, "oc_group_1", "ou_owner")
        .await
        .unwrap());
    // Second call hits cache (no second HTTP call to /members)
    let member_hits_before = state
        .lock()
        .unwrap()
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, p, _)| p.contains("/members"))
        .count();
    assert!(feishu
        .is_user_in_chat(&provider, "oc_group_1", "ou_owner")
        .await
        .unwrap());
    let member_hits_after = state
        .lock()
        .unwrap()
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, p, _)| p.contains("/members"))
        .count();
    assert_eq!(member_hits_before, member_hits_after);

    // 2. Card settlement for both DM patch and ephemeral delete + repost (ephemeral + DM fallback)
    let dm_settlement = crate::im_gateway::owner_auth::coordinator::OwnerApprovalCardSettlement {
        provider_id: "feishu-main".to_string(),
        owner_open_id: "ou_owner".to_string(),
        approval_id: "oa_dm_settle".to_string(),
        source_chat_id: Some("oc_group_1".to_string()),
        card_message_id: Some("om_dm_1".to_string()),
        card_is_ephemeral: false,
        summary_markdown: "summary".to_string(),
        decision_label: "✅ 已授予始终允许".to_string(),
        resolved_at_ms: now_ms(),
        grant_id: Some("og_dm_1".to_string()),
        include_stop_button: true,
    };
    super::owner_approval::apply_owner_approval_card_settlement(&client, &provider, &dm_settlement)
        .await;

    let mut eph_settlement = dm_settlement.clone();
    eph_settlement.card_is_ephemeral = true;
    eph_settlement.card_message_id = Some("om_eph_1".to_string());
    super::owner_approval::apply_owner_approval_card_settlement(
        &client,
        &provider,
        &eph_settlement,
    )
    .await;

    // Ephemeral repost fallback to DM when ephemeral send fails
    state.lock().unwrap().ephemeral_should_fail = true;
    super::owner_approval::apply_owner_approval_card_settlement(
        &client,
        &provider,
        &eph_settlement,
    )
    .await;
    state.lock().unwrap().ephemeral_should_fail = false;

    // 3. Callback command branches for Owner: Approve (Resolved, CriticalAlwaysRejected, NotFound),
    //    RevokeGrant (found & not found), StopSession (found & not found)
    let owner_ev = sample_group_event("ou_owner", None);
    let deliverer = Arc::new(FeishuOwnerApprovalDeliverer::new(
        client.clone(),
        provider.clone(),
        sample_group_event("ou_guest", None),
        Arc::clone(&service.message_log_store),
    ));
    let turn_ctx = ActiveTurnApprovalContext {
        turn_id: "turn_cb_1".to_string(),
        provider_id: "feishu-main".to_string(),
        owner_open_id: Some("ou_owner".to_string()),
        requester_open_id: "ou_guest".to_string(),
        requester_name: None,
        source_chat_id: Some("oc_group_1".to_string()),
        source_chat_type: Some("group".to_string()),
        source_thread_id: None,
        source_message_id: None,
        session_key: "sk_cb_1".to_string(),
        thread_scope_key: "t_cb_1".to_string(),
        workspace_roots: vec!["/tmp/ws".to_string()],
        deliverer,
        stop_callback: Arc::new(|| Box::pin(async {})),
        owner_takeover_authorized: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };
    let coord = Arc::clone(&service.owner_approval_coordinator);
    let ctx_crit = turn_ctx.clone();
    let crit_eval = tokio::spawn({
        let coord = Arc::clone(&coord);
        async move {
            coord
                .evaluate_and_wait(
                    &ctx_crit,
                    ActionClassificationInput {
                        tool_name: Some("Read".to_string()),
                        paths: vec!["~/.ssh/id_rsa".to_string()],
                        ..Default::default()
                    },
                )
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    // Extract approval_id from logged ephemeral card or use a fresh Write eval
    // First hit NotFoundOrExpired branch cleanly:
    handle_owner_approval_callback_command(
        OwnerApprovalCallbackCommand::Approve {
            approval_id: "oa_missing".to_string(),
            decision: OwnerApprovalDecision::AllowOnce,
        },
        &client,
        &provider,
        &service.provider_store,
        &owner_ev,
        Some(&coord),
        &service.message_log_store,
    )
    .await;
    // Cancel crit_eval cleanly
    coord.cancel_turn_pending_approvals("turn_cb_1");
    assert!(!crit_eval.await.unwrap().allowed);

    // RevokeGrant found + not found
    service
        .owner_grant_store
        .add_grant(OwnerGrant {
            grant_id: "og_rev_test".to_string(),
            provider_id: "feishu-main".to_string(),
            chat_id: Some("oc_group_1".to_string()),
            requester_open_id: "ou_guest".to_string(),
            granted_by_open_id: "ou_owner".to_string(),
            scope: OwnerGrantScope::SessionAlways,
            thread_scope_key: Some("t_rev".to_string()),
            session_key: Some("sk_rev".to_string()),
            risk_tier: RiskTier::Write,
            action_pattern: "cmd:make".to_string(),
            summary: "make".to_string(),
            max_uses: None,
            use_count: 0,
            created_at: 100,
        })
        .unwrap();
    handle_owner_approval_callback_command(
        OwnerApprovalCallbackCommand::RevokeGrant {
            grant_id: "og_rev_test".to_string(),
        },
        &client,
        &provider,
        &service.provider_store,
        &owner_ev,
        Some(&coord),
        &service.message_log_store,
    )
    .await;
    handle_owner_approval_callback_command(
        OwnerApprovalCallbackCommand::RevokeGrant {
            grant_id: "og_rev_test".to_string(),
        },
        &client,
        &provider,
        &service.provider_store,
        &owner_ev,
        Some(&coord),
        &service.message_log_store,
    )
    .await;
    handle_owner_approval_callback_command(
        OwnerApprovalCallbackCommand::StopSession {
            approval_id: "oa_missing".to_string(),
        },
        &client,
        &provider,
        &service.provider_store,
        &owner_ev,
        Some(&coord),
        &service.message_log_store,
    )
    .await;

    // 4. prepare_non_owner_turn_enforcement fail-closed when coordinator is None
    let mut no_coord_req = ExternalCliRunRequest {
        message: "hi".to_string(),
        images: Vec::new(),
        files: Vec::new(),
        operation: "chat".to_string(),
        params: Value::Null,
        provider_id: Some("feishu-main".to_string()),
        runner_id: None,
        session_key: Some("sk_nc".to_string()),
        runtime: "external_cli".to_string(),
        adapter: "codex".to_string(),
        work_dir: Some(tmp.path().to_path_buf()),
        instructions: None,
        adapter_config: ExternalCliAdapterConfig {
            danger_full_access: Some(true),
            ..Default::default()
        },
        allow_work_dirs: Vec::new(),
        inject_bifrost_tools: false,
        skill_paths: Vec::new(),
    };
    assert!(prepare_non_owner_turn_enforcement(
        &mut no_coord_req,
        &client,
        &provider,
        &sample_group_event("ou_guest", None),
        "sk_nc",
        &service.message_log_store,
        &service.agent_session_manager,
        None,
        None,
    )
    .is_none());
    assert_eq!(
        no_coord_req.adapter_config.sandbox.as_deref(),
        Some("read-only")
    );

    // 5. feishu_card_action toasts for all /owner_approve decisions + revoke + stop
    for cmd in [
        "/owner_approve oa_1 once",
        "/owner_approve oa_1 thread",
        "/owner_approve oa_1 always",
        "/owner_approve oa_1 deny",
        "/owner_approve oa_1 deny_stop",
        "/owner_grant_revoke og_1",
        "/owner_session_stop oa_1",
    ] {
        let cb = json!({
            "header": { "event_id": "evt_t", "event_type": "card.action.trigger" },
            "event": {
                "operator": { "open_id": "ou_owner" },
                "action": {
                    "tag": "button",
                    "value": {
                        "bifrostAction": "slash_choice",
                        "providerId": "feishu-main",
                        "chatId": "",
                        "chatType": "p2p",
                        "userId": "ou_owner",
                        "command": cmd,
                        "expiresAtMs": now_ms() + 60_000
                    }
                },
                "context": { "open_message_id": "om_1", "open_chat_id": "oc_p2p" }
            }
        });
        let (_ev, toast) =
            normalize_feishu_card_action_detailed(&cb, "feishu-main", now_ms(), None)
                .unwrap()
                .unwrap();
        assert!(toast["toast"]["content"].as_str().is_some());
    }

    // 6. Event loop integration: /owner_grant_revoke intercepted + P2P owner_auth_enabled toggle
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<ImEvent>();
    let loop_task = tokio::spawn(run_event_loop_with_options(
        rx,
        client.clone(),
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
            owner_approval: Some(Arc::clone(&service.owner_approval_coordinator)),
            thread_triage_evaluator: None,
        },
    ));

    // Send callback event through event_loop
    let mut cb_ev = sample_group_event("ou_owner", None);
    cb_ev.event_id = "evt_owner_cb_loop".to_string();
    cb_ev.message.as_mut().unwrap().text = "/owner_grant_revoke og_not_found".to_string();
    tx.send(cb_ev).unwrap();

    // Send P2P non-owner event with owner_auth_enabled=true -> rejected
    let p2p_guest = ImEvent {
        event_id: "evt_p2p_guest_1".to_string(),
        provider_id: "feishu-main".to_string(),
        provider_type: ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: ImEventSource {
            chat_id: Some("oc_p2p_guest".to_string()),
            chat_type: Some("p2p".to_string()),
            user_id: Some("ou_guest".to_string()),
            ..Default::default()
        },
        message: Some(ImEventMessage {
            text: "hi".to_string(),
            ..Default::default()
        }),
        received_at: now_ms(),
        raw_digest: None,
    };
    tx.send(p2p_guest.clone()).unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(service
        .message_log_store
        .list_by_provider("feishu-main")
        .iter()
        .any(|l| l.event_id.as_deref() == Some("evt_p2p_guest_1")
            && l.status == MessageStatus::Rejected));

    // Allow non-owner P2P via non_owner_dm_policy=allow -> P2P non-owner is no longer rejected!
    let mut open_provider = provider.clone();
    open_provider.owner_auth_enabled = false;
    open_provider.non_owner_dm_policy = crate::im_gateway::types::NonOwnerDmPolicy::Allow;
    service.provider_store.update(open_provider).unwrap();
    let mut p2p_guest_2 = p2p_guest;
    p2p_guest_2.event_id = "evt_p2p_guest_2".to_string();
    tx.send(p2p_guest_2).unwrap();
    drop(tx);
    let _ = tokio::time::timeout(Duration::from_secs(5), loop_task).await;
    assert!(!service
        .message_log_store
        .list_by_provider("feishu-main")
        .iter()
        .any(|l| l.event_id.as_deref() == Some("evt_p2p_guest_2")
            && l.status == MessageStatus::Rejected));

    // 7. HTTP Admin error paths (404 provider, 404 grant, 405 method not allowed)
    let api_base = start_im_gateway_test_server(Arc::clone(&service)).await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    assert_eq!(
        http.get(format!(
            "{api_base}/_bifrost/api/im-gateway/providers/no-such-provider/owner-grants"
        ))
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        http.delete(format!(
            "{api_base}/_bifrost/api/im-gateway/providers/feishu-main/owner-grants/og_missing"
        ))
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        http.post(format!(
            "{api_base}/_bifrost/api/im-gateway/providers/feishu-main/owner-grants"
        ))
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        http.get(format!(
            "{api_base}/_bifrost/api/im-gateway/internal/owner-approval/check"
        ))
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::METHOD_NOT_ALLOWED
    );

    // 8. Exercise TraeX AppServer handler end-to-end via handle_owner_approval_callback_command
    //    (Resolved, CriticalAlwaysRejected, Deny, StopSession) + Claude Code over Exec fallback
    let mut active_provider = provider.clone();
    active_provider.owner_auth_enabled = true;
    service
        .provider_store
        .update(active_provider.clone())
        .unwrap();
    let mut traex_req = ExternalCliRunRequest {
        message: "hi".to_string(),
        images: Vec::new(),
        files: Vec::new(),
        operation: "chat".to_string(),
        params: Value::Null,
        provider_id: Some("feishu-main".to_string()),
        runner_id: None,
        session_key: Some("sk_traex_cb".to_string()),
        runtime: "external_cli".to_string(),
        adapter: crate::im_gateway::external_cli::TRAEX_ADAPTER.to_string(),
        work_dir: Some(tmp.path().to_path_buf()),
        instructions: None,
        adapter_config: ExternalCliAdapterConfig {
            transport: Some(ExternalCliTransport::AppServer),
            danger_full_access: Some(true),
            ..Default::default()
        },
        allow_work_dirs: vec![tmp.path().display().to_string()],
        inject_bifrost_tools: false,
        skill_paths: Vec::new(),
    };
    let traex_guard = prepare_non_owner_turn_enforcement(
        &mut traex_req,
        &client,
        &active_provider,
        &sample_group_event("ou_guest", None),
        "sk_traex_cb",
        &service.message_log_store,
        &service.agent_session_manager,
        Some(&service.owner_approval_coordinator),
        Some(9900),
    )
    .expect("traex guard");
    assert_eq!(
        traex_req.adapter_config.permission_mode.as_deref(),
        Some("default")
    );
    let traex_handler = traex_guard
        .app_server_approval_handler
        .clone()
        .expect("traex handler");

    // PublicRead via traex_handler -> Accept
    let d_pub = (traex_handler)(crate::im_gateway::external_cli::AppServerApprovalRequest {
        method: "item/commandExecution/requestApproval".to_string(),
        tool_name: Some("Bash".to_string()),
        command: Some("git status".to_string()),
        paths: Vec::new(),
        cwd: Some(tmp.path().display().to_string()),
        is_file_change: false,
        raw_params: Value::Null,
    })
    .await;
    assert_eq!(
        d_pub,
        crate::im_gateway::external_cli::AppServerApprovalDecision::Accept
    );

    // CriticalSensitive via traex_handler -> Owner tries Always (rejected!) then Deny -> Decline
    state.lock().unwrap().requests.lock().unwrap().clear();
    let h_crit = Arc::clone(&traex_handler);
    let crit_call = tokio::spawn(async move {
        (h_crit)(crate::im_gateway::external_cli::AppServerApprovalRequest {
            method: "item/fileChange/requestApproval".to_string(),
            tool_name: Some("fileChange".to_string()),
            command: None,
            paths: vec!["~/.ssh/id_rsa".to_string()],
            cwd: None,
            is_file_change: true,
            raw_params: Value::Null,
        })
        .await
    });
    let crit_aid = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let found = state
                .lock()
                .unwrap()
                .requests
                .lock()
                .unwrap()
                .iter()
                .find_map(|(_, p, body)| {
                    if p.ends_with("/ephemeral/v1/send") {
                        let cmd = body["card"]["body"]["elements"][1]["columns"][0]["elements"][0]
                            ["behaviors"][0]["value"]["command"]
                            .as_str()?;
                        cmd.split_whitespace().nth(1).map(ToString::to_string)
                    } else {
                        None
                    }
                });
            if let Some(id) = found {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("extracted approval_id from ephemeral card");

    // Owner clicking SessionAlways on CriticalSensitive triggers CriticalAlwaysRejected branch
    handle_owner_approval_callback_command(
        OwnerApprovalCallbackCommand::Approve {
            approval_id: crit_aid.clone(),
            decision: OwnerApprovalDecision::AllowSessionAlways,
        },
        &client,
        &active_provider,
        &service.provider_store,
        &owner_ev,
        Some(&service.owner_approval_coordinator),
        &service.message_log_store,
    )
    .await;
    // Owner clicking Deny resolves cleanly and hits Resolved + Decline + StopSession
    handle_owner_approval_callback_command(
        OwnerApprovalCallbackCommand::Approve {
            approval_id: crit_aid.clone(),
            decision: OwnerApprovalDecision::Deny,
        },
        &client,
        &active_provider,
        &service.provider_store,
        &owner_ev,
        Some(&service.owner_approval_coordinator),
        &service.message_log_store,
    )
    .await;
    assert_eq!(
        crit_call.await.unwrap(),
        crate::im_gateway::external_cli::AppServerApprovalDecision::Decline
    );
    handle_owner_approval_callback_command(
        OwnerApprovalCallbackCommand::StopSession {
            approval_id: crit_aid,
        },
        &client,
        &active_provider,
        &service.provider_store,
        &owner_ev,
        Some(&service.owner_approval_coordinator),
        &service.message_log_store,
    )
    .await;
    drop(traex_guard);

    // Claude Code over Exec transport also writes and cleans up PreToolUse hook settings
    let mut claude_exec_req = traex_req;
    claude_exec_req.adapter = crate::im_gateway::external_cli::CLAUDE_CODE_ADAPTER.to_string();
    claude_exec_req.adapter_config.transport = Some(ExternalCliTransport::Exec);
    let claude_exec_guard = prepare_non_owner_turn_enforcement(
        &mut claude_exec_req,
        &client,
        &active_provider,
        &sample_group_event("ou_guest", None),
        "sk_claude_exec",
        &service.message_log_store,
        &service.agent_session_manager,
        Some(&service.owner_approval_coordinator),
        Some(9900),
    )
    .expect("claude exec guard");
    assert_eq!(
        claude_exec_req.adapter_config.sandbox.as_deref(),
        Some("read-only")
    );
    assert!(claude_exec_req
        .adapter_config
        .extra
        .contains_key("bifrostOwnerApprovalSettingsFile"));
    drop(claude_exec_guard);
}

#[cfg(unix)]
#[tokio::test]
async fn owner_resumed_app_server_thread_auto_accepts_residual_approval_requests_without_card() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().expect("tempdir");
    let script_path = tmp.path().join("mock-owner-resume-app-server.py");
    let ws_json = serde_json::to_string(&tmp.path().display().to_string()).unwrap();
    let script = format!(
        r#"#!/usr/bin/env python3
import json, sys

WS = {ws_json}

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def recv():
    line = sys.stdin.readline()
    return json.loads(line) if line else None

def recv_response(expected_id):
    while True:
        msg = recv()
        if msg is None:
            return None
        if msg.get("id") == expected_id and "result" in msg:
            return msg
        if msg.get("method") == "account/rateLimits/read":
            send({{"jsonrpc": "2.0", "id": msg.get("id"), "result": {{}}}})

while True:
    msg = recv()
    if msg is None:
        break
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"serverInfo": {{"name": "mock"}}}}}})
    elif m == "thread/resume":
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"thread": {{"id": "thr_resumed_1"}}}}}})
    elif m == "turn/start":
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"turn": {{"id": "turn_owner_2"}}}}}})
        send({{"jsonrpc": "2.0", "id": 501, "method": "item/commandExecution/requestApproval", "params": {{"command": ["cargo", "test"], "cwd": WS}}}})
        r1 = recv_response(501)
        d1 = r1.get("result", {{}}).get("decision") if r1 else "none"
        send({{"jsonrpc": "2.0", "method": "item/completed", "params": {{"threadId": "thr_resumed_1", "turnId": "turn_owner_2", "item": {{"type": "agentMessage", "text": f"owner_auto_accepted={{d1}}"}}}}}})
        send({{"jsonrpc": "2.0", "method": "turn/completed", "params": {{"threadId": "thr_resumed_1", "turn": {{"id": "turn_owner_2", "status": "completed"}}}}}})
        break
"#
    );
    std::fs::write(&script_path, script).unwrap();
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let runtime = crate::im_gateway::external_cli::ExternalCliRuntime::new(tmp.path().join("runs"));
    let mut params = serde_json::Map::new();
    params.insert(
        "threadId".to_string(),
        Value::String("thr_resumed_1".to_string()),
    );
    let request = ExternalCliRunRequest {
        message: "继续".to_string(),
        images: Vec::new(),
        files: Vec::new(),
        operation: "chat".to_string(),
        params: Value::Object(params),
        provider_id: Some("feishu-main".to_string()),
        runner_id: Some("codex".to_string()),
        session_key: Some("im:feishu-main:group:oc_group_1:thread:omt_1".to_string()),
        runtime: "external_cli".to_string(),
        adapter: "codex".to_string(),
        work_dir: Some(tmp.path().to_path_buf()),
        instructions: None,
        adapter_config: crate::im_gateway::external_cli::ExternalCliAdapterConfig {
            executable: Some(script_path.display().to_string()),
            transport: Some(ExternalCliTransport::AppServer),
            danger_full_access: Some(true),
            timeout_secs: Some(15),
            ..Default::default()
        },
        allow_work_dirs: vec![tmp.path().display().to_string()],
        inject_bifrost_tools: false,
        skill_paths: Vec::new(),
    };

    // Owner turn passes `approval_handler = None` and no `OWNER_APPROVAL_*` env vars.
    let result = runtime
        .run_with_progress_and_approval(request, None, None)
        .await
        .expect("owner resumed run");
    assert_eq!(
        result.status,
        crate::im_gateway::external_cli::ExternalCliRunStatus::Succeeded
    );
    assert!(result.response.contains("owner_auto_accepted"));
}
