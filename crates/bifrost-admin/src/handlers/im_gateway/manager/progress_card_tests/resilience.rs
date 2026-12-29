use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::im_gateway::external_cli::test_register_accepting_live_guide;
use crate::im_gateway::manager_store::WORKER_SESSION_KEY_PREFIX;
use crate::im_gateway::types::{ImProviderConfig, ImProviderType};

use super::super::super::{now_ms, ImGatewayService};
use super::super::progress_card::WorkerCardRolloverReason;
use super::{
    add_feishu_provider, configure_mock_runner, env_lock, http_json, sample_task,
    spawn_controllable_feishu_server, spawn_im_gateway_server, wait_for_task_status_and_summary,
    ScopedEnvVar,
};

#[tokio::test]
async fn degradation_old_card_freeze_failure_send_failure_and_cold_registry_never_block_worker() {
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().expect("tempdir");
    let _data_dir_guard = crate::test_env::BifrostDataDirGuard::set(temp.path());
    let _loopback_guard = ScopedEnvVar::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");

    let (feishu_url, calls, faults, _feishu_task) = spawn_controllable_feishu_server().await;
    let service = Arc::new(ImGatewayService::new(temp.path()));
    add_feishu_provider(&service, "feishu-deg", &feishu_url);
    configure_mock_runner(
        &service,
        r#"import json, sys
prompt = sys.stdin.buffer.read().decode("utf-8", errors="replace")
if "STEP_4_COLD" in prompt:
    print(json.dumps({"type": "assistant_final", "content": "COLD_RECOVERY_OK"}))
elif "STEP_3_SEND_FAIL" in prompt:
    print(json.dumps({"type": "assistant_final", "content": "DEGRADED_SEND_FAIL_OK"}))
elif "STEP_2_FREEZE_FAIL" in prompt:
    print(json.dumps({"type": "assistant_final", "content": "FREEZE_FAIL_DID_NOT_BLOCK"}))
else:
    print(json.dumps({"type": "assistant_final", "content": "STEP_1_OK"}))
"#,
    );
    let (addr, _srv) = spawn_im_gateway_server(Arc::clone(&service)).await;

    // 1. Spawn initial task -> card_feishu_1 / om_feishu_1.
    let (st, spawned) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/spawn",
        Some(json!({
            "prompt": "STEP_1",
            "name": "Resilient Worker",
            "providerId": "feishu-deg",
            "workDir": temp.path().display().to_string(),
            "receiveIdType": "chat_id",
            "receiveId": "oc_deg_chat",
            "notifyParent": false
        })),
    )
    .await;
    assert_eq!(st, 202);
    let task_id = spawned["task"]["taskId"].as_str().unwrap().to_string();
    wait_for_task_status_and_summary(addr, &task_id, "completed", Some("STEP_1_OK")).await;

    // 2. Inject failure on freezing card_feishu_1 -> new card_feishu_2/om_feishu_2 must STILL send
    //    and worker must STILL execute and complete!
    *faults.fail_freeze_card_id.lock() = Some("card_feishu_1".to_string());
    let (st2, resp2) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{task_id}/send"),
        Some(json!({ "message": "STEP_2_FREEZE_FAIL" })),
    )
    .await;
    assert_eq!(st2, 202);
    assert_eq!(resp2["task"]["progressCardMessageId"], "om_feishu_2");
    wait_for_task_status_and_summary(
        addr,
        &task_id,
        "completed",
        Some("FREEZE_FAIL_DID_NOT_BLOCK"),
    )
    .await;
    *faults.fail_freeze_card_id.lock() = None;

    // 3. Inject failure on creating new card -> rollover fails gracefully, DB keeps om_feishu_2,
    //    and worker STILL executes and completes!
    faults.fail_create_card.store(true, Ordering::SeqCst);
    let (st3, resp3) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{task_id}/send"),
        Some(json!({ "message": "STEP_3_SEND_FAIL" })),
    )
    .await;
    assert_eq!(st3, 202);
    assert_eq!(resp3["task"]["progressCardMessageId"], "om_feishu_2");
    wait_for_task_status_and_summary(addr, &task_id, "completed", Some("DEGRADED_SEND_FAIL_OK"))
        .await;
    faults.fail_create_card.store(false, Ordering::SeqCst);

    // 4. Cold registry (simulating Bifrost restart with same SQLite data_dir):
    //    fresh ImGatewayService has empty progress_registry, yet follow-up still emits a fresh
    //    card at the bottom, updates progress_card_message_id, and preserves all old anchors!
    let cold_service = Arc::new(ImGatewayService::new(temp.path()));
    let (cold_addr, _cold_srv) = spawn_im_gateway_server(Arc::clone(&cold_service)).await;
    let (st4, resp4) = http_json(
        cold_addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{task_id}/send"),
        Some(json!({ "message": "STEP_4_COLD" })),
    )
    .await;
    assert_eq!(st4, 202);
    let cold_card_msg_id = resp4["task"]["progressCardMessageId"]
        .as_str()
        .expect("cold registry must emit a fresh bottom progress card")
        .to_string();
    assert_eq!(cold_card_msg_id, "om_feishu_3");

    wait_for_task_status_and_summary(cold_addr, &task_id, "completed", Some("COLD_RECOVERY_OK"))
        .await;

    for anchor_id in ["om_feishu_1", "om_feishu_2", "om_feishu_3"] {
        let (_, resolved) = cold_service
            .manager_store
            .resolve_worker_anchor("feishu-deg", &[anchor_id])
            .unwrap()
            .expect("all historical and cold-recovered anchors must remain resolvable");
        assert_eq!(resolved.task_id, task_id);
    }

    assert!(calls
        .lock()
        .iter()
        .any(|c| c.method == "PUT" && c.path.ends_with("/cardkit/v1/cards/card_feishu_1")));
}

#[tokio::test]
async fn replying_under_either_frozen_old_card_or_new_card_routes_priority_worker_context() {
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().expect("tempdir");
    let _data_dir_guard = crate::test_env::BifrostDataDirGuard::set(temp.path());
    let _loopback_guard = ScopedEnvVar::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");

    let (feishu_url, _calls, _faults, _feishu_task) = spawn_controllable_feishu_server().await;
    let service = Arc::new(ImGatewayService::new(temp.path()));
    add_feishu_provider(&service, "feishu-anchor", &feishu_url);

    let prompt_log = temp.path().join("captured_prompts.jsonl");
    configure_mock_runner(
        &service,
        &format!(
            r#"import json, pathlib, sys
prompt = sys.stdin.buffer.read().decode("utf-8", errors="replace")
log_path = pathlib.Path({})
with log_path.open("a", encoding="utf-8") as fh:
    fh.write(json.dumps({{"prompt": prompt}}) + "\n")
if "SECOND_WORK" in prompt:
    print(json.dumps({{"type": "assistant_final", "content": "ANCHOR_TURN_2_OK"}}))
else:
    print(json.dumps({{"type": "assistant_final", "content": "ANCHOR_TURN_1_OK"}}))
"#,
            json!(prompt_log)
        ),
    );
    let (addr, _srv) = spawn_im_gateway_server(Arc::clone(&service)).await;

    let (st, spawned) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/spawn",
        Some(json!({
            "prompt": "INITIAL_WORK",
            "name": "Dual Anchor Worker",
            "providerId": "feishu-anchor",
            "workDir": temp.path().display().to_string(),
            "receiveIdType": "chat_id",
            "receiveId": "oc_anchor_chat",
            "notifyParent": false
        })),
    )
    .await;
    assert_eq!(st, 202);
    let task_id = spawned["task"]["taskId"].as_str().unwrap().to_string();
    let old_card_id = spawned["task"]["progressCardMessageId"]
        .as_str()
        .unwrap()
        .to_string();
    wait_for_task_status_and_summary(addr, &task_id, "completed", Some("ANCHOR_TURN_1_OK")).await;

    let (send_st, send_resp) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{task_id}/send"),
        Some(json!({ "message": "SECOND_WORK" })),
    )
    .await;
    assert_eq!(send_st, 202);
    let new_card_id = send_resp["task"]["progressCardMessageId"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(old_card_id, new_card_id);
    wait_for_task_status_and_summary(addr, &task_id, "completed", Some("ANCHOR_TURN_2_OK")).await;

    // 1. User replies under the FROZEN OLD card -> Manager receives Priority Worker Context for task_id!
    let (in1, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/debug/mock-inbound",
        Some(json!({
            "providerId": "feishu-anchor",
            "chatId": "oc_anchor_chat",
            "chatType": "p2p",
            "userId": "ou_owner",
            "messageId": "om_user_reply_old",
            "eventId": "evt_reply_old",
            "rootId": old_card_id,
            "threadId": "omt_old_card",
            "text": "REPLY_ON_OLD_CARD_CHECK"
        })),
    )
    .await;
    assert_eq!(in1, 200);

    // 2. User replies under the NEW rolled-over card -> Manager also receives Priority Worker Context for task_id!
    let (in2, _) = http_json(
        addr,
        "POST",
        "/api/im-gateway/debug/mock-inbound",
        Some(json!({
            "providerId": "feishu-anchor",
            "chatId": "oc_anchor_chat",
            "chatType": "p2p",
            "userId": "ou_owner",
            "messageId": "om_user_reply_new",
            "eventId": "evt_reply_new",
            "rootId": new_card_id,
            "threadId": "omt_new_card",
            "text": "REPLY_ON_NEW_CARD_CHECK"
        })),
    )
    .await;
    assert_eq!(in2, 200);

    let mut saw_old = false;
    let mut saw_new = false;
    for _ in 0..240 {
        if let Ok(content) = std::fs::read_to_string(&prompt_log) {
            for line in content.lines() {
                if let Ok(entry) = serde_json::from_str::<Value>(line) {
                    let p = entry["prompt"].as_str().unwrap_or_default();
                    let has_ctx = p.contains("[Priority Worker Context")
                        && p.contains(&format!("Priority Task ID: {task_id}"));
                    if has_ctx && p.contains("REPLY_ON_OLD_CARD_CHECK") {
                        saw_old = true;
                    }
                    if has_ctx && p.contains("REPLY_ON_NEW_CARD_CHECK") {
                        saw_new = true;
                    }
                }
            }
        }
        if saw_old && saw_new {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        saw_old,
        "replying under frozen old card must still route Priority Worker Context to {task_id}"
    );
    assert!(
        saw_new,
        "replying under new rolled-over card must route Priority Worker Context to {task_id}"
    );
}

#[tokio::test]
async fn worker_progress_card_helpers_handle_guards_sync_and_answer_rollover() {
    let _guard = env_lock().lock().await;
    let temp = tempfile::tempdir().expect("tempdir");
    let _data_dir_guard = crate::test_env::BifrostDataDirGuard::set(temp.path());
    let _loopback_guard = ScopedEnvVar::set("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL", "1");

    let (feishu_url, _calls, _faults, _feishu_task) = spawn_controllable_feishu_server().await;
    let service = Arc::new(ImGatewayService::new(temp.path()));
    let provider = add_feishu_provider(&service, "feishu-guard", &feishu_url);

    // Non-Feishu provider returns None from rollover/start helpers.
    let weixin_provider = ImProviderConfig {
        id: "weixin-guard".to_string(),
        provider_type: ImProviderType::Weixin,
        display_name: "Weixin".to_string(),
        enabled: true,
        base_url: None,
        app_id: None,
        secret_ref: None,
        owner_open_id: None,
        owner_auth_enabled: true,
        non_owner_dm_policy: Default::default(),
        event_connection_enabled: false,
        event_types: Vec::new(),
        agent_config: None,
        group_thread_auto_follow: None,
        created_at: now_ms(),
        updated_at: now_ms(),
    };
    service.provider_store.add(weixin_provider.clone()).unwrap();

    let mut silent_task = sample_task(None, None, None);
    silent_task.provider_id = "feishu-guard".to_string();
    silent_task.show_progress_card = false;
    assert!(
        super::super::progress_card::rollover_worker_feishu_progress_card(
            &service,
            &silent_task,
            WorkerCardRolloverReason::FollowUp,
            None,
        )
        .await
        .is_none()
    );

    let mut wx_task = sample_task(None, None, None);
    wx_task.provider_id = "weixin-guard".to_string();
    assert!(
        super::super::progress_card::rollover_worker_feishu_progress_card(
            &service,
            &wx_task,
            WorkerCardRolloverReason::FollowUp,
            None,
        )
        .await
        .is_none()
    );
    assert!(
        super::super::progress_card::start_worker_feishu_progress_card(
            &service,
            &weixin_provider,
            &wx_task,
            None,
        )
        .await
        .is_none()
    );

    let mut no_target_task = sample_task(None, None, None);
    no_target_task.provider_id = "feishu-guard".to_string();
    no_target_task.im_receive_id = Some("   ".to_string());
    assert!(
        super::super::progress_card::start_worker_feishu_progress_card(
            &service,
            &provider,
            &no_target_task,
            None,
        )
        .await
        .is_none()
    );

    // Sync helper: empty message_id is a no-op; changed message_id updates DB + anchor; same message_id is a no-op.
    let mut sync_task = sample_task(None, None, Some("om_sync_1"));
    sync_task.task_id = "wt_sync".to_string();
    sync_task.provider_id = "feishu-guard".to_string();
    sync_task.worker_session_key = format!("{WORKER_SESSION_KEY_PREFIX}feishu-guard:wt_sync");
    service.manager_store.create_task(&sync_task).unwrap();

    super::super::progress_card::persist_worker_progress_card_binding(
        &service, &provider, &sync_task, "   ",
    );
    super::super::progress_card::sync_worker_progress_card_message_info(
        &service,
        &sync_task,
        &crate::im_gateway::progress_card::ProgressCardMessageInfo {
            card_id: "card_x".to_string(),
            message_id: Some("   ".to_string()),
            thread_id: None,
        },
    );
    super::super::progress_card::sync_worker_progress_card_message_info(
        &service,
        &sync_task,
        &crate::im_gateway::progress_card::ProgressCardMessageInfo {
            card_id: "card_1".to_string(),
            message_id: Some("om_sync_1".to_string()),
            thread_id: None,
        },
    );
    assert!(service
        .manager_store
        .resolve_worker_anchor("feishu-guard", &["om_sync_1"])
        .unwrap()
        .is_none());
    super::super::progress_card::sync_worker_progress_card_message_info(
        &service,
        &sync_task,
        &crate::im_gateway::progress_card::ProgressCardMessageInfo {
            card_id: "card_2".to_string(),
            message_id: Some("om_sync_2".to_string()),
            thread_id: None,
        },
    );
    assert_eq!(
        service
            .manager_store
            .get_task("wt_sync")
            .unwrap()
            .unwrap()
            .progress_card_message_id
            .as_deref(),
        Some("om_sync_2")
    );
    assert!(service
        .manager_store
        .resolve_worker_anchor("feishu-guard", &["om_sync_2"])
        .unwrap()
        .is_some());

    // User decision answer rolls over progress card when resuming via live guide.
    configure_mock_runner(
        &service,
        r#"import json, sys
sys.stdin.buffer.read()
print(json.dumps({"type": "assistant_final", "content": "DECISION_OK"}))
"#,
    );
    let (addr, _srv) = spawn_im_gateway_server(Arc::clone(&service)).await;
    let (sp_st, spawned) = http_json(
        addr,
        "POST",
        "/api/im-gateway/manager/tasks/spawn",
        Some(json!({
            "prompt": "ASK_FLOW",
            "name": "Ask Worker",
            "providerId": "feishu-guard",
            "workDir": temp.path().display().to_string(),
            "receiveIdType": "chat_id",
            "receiveId": "oc_ask_chat",
            "notifyParent": false
        })),
    )
    .await;
    assert_eq!(sp_st, 202);
    let task_id = spawned["task"]["taskId"].as_str().unwrap().to_string();
    let worker_sk = spawned["task"]["workerSessionKey"]
        .as_str()
        .unwrap()
        .to_string();
    let first_card = spawned["task"]["progressCardMessageId"]
        .as_str()
        .unwrap()
        .to_string();
    wait_for_task_status_and_summary(addr, &task_id, "completed", Some("DECISION_OK")).await;

    let (ask_st, _) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{task_id}/ask"),
        Some(json!({ "question": "Proceed?", "options": ["Yes", "No"] })),
    )
    .await;
    assert_eq!(ask_st, 200);

    // Answer while idle -> relaunches & rolls over card!
    let (ans_st, ans_resp) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{task_id}/answer"),
        Some(json!({ "optionIndex": 0 })),
    )
    .await;
    assert_eq!(ans_st, 200);
    let second_card = ans_resp["progressCardMessageId"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(first_card, second_card);
    wait_for_task_status_and_summary(addr, &task_id, "completed", Some("DECISION_OK")).await;

    // Answer while active with live guide -> guides & rolls over card again!
    let _ = service
        .agent_session_manager
        .try_start_external_session_preview(
            &worker_sk,
            Some("Ask Worker".to_string()),
            Some(temp.path().display().to_string()),
            Some("agent-manager".to_string()),
            Some("mock".to_string()),
            Some("mock-rollover".to_string()),
        );
    let (_guide_guard, mut guide_rx) = test_register_accepting_live_guide(&worker_sk);
    let (ans2_st, ans2_resp) = http_json(
        addr,
        "POST",
        &format!("/api/im-gateway/manager/tasks/{task_id}/answer"),
        Some(json!({ "answer": "Ship it" })),
    )
    .await;
    assert_eq!(ans2_st, 200);
    assert_eq!(ans2_resp["delivery"], "guided");
    let third_card = ans2_resp["progressCardMessageId"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(second_card, third_card);
    assert!(guide_rx
        .recv()
        .await
        .unwrap_or_default()
        .contains("Ship it"));
    service.agent_session_manager.release_active(&worker_sk);
}
