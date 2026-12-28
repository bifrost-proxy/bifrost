use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::Duration;

use serde_json::{json, Value};
use tempfile::tempdir;

use crate::browser::codex_compat_mock::{
    encode_frame, spawn_strict_codex_host, StrictCodexExtensionState,
};
use crate::browser::extension::{
    host_session_id_file_path, is_codex_close_race_error, is_codex_unowned_tab_error,
    load_or_create_host_session_id, ExtensionBridgeClient,
};
use crate::browser::BrowserService;
use crate::config::{AutomationConfig, AutomationError};
use crate::policy::{AbortSwitch, AutomationScope};

#[test]
fn strict_mock_rejects_legacy_broken_codex_wire_payloads_and_error_classifiers_cover_all_phrases() {
    let (tx, _rx) = mpsc::channel();
    let mut mock = StrictCodexExtensionState::new_with_user_tabs();

    // 1. attach with legacy `networkPolicy: { rules: [] }` is rejected
    let r_rules = mock.handle_rpc(
        &json!({
            "jsonrpc": "2.0", "id": "1", "method": "attach",
            "params": { "session_id": "s1", "turn_id": "t1", "tabId": 101, "networkPolicy": { "rules": [] } }
        }),
        &tx,
    );
    assert!(r_rules["error"]["message"]
        .as_str()
        .unwrap()
        .contains("networkPolicy.rules"));

    // 2. attach on unowned user tab with valid `constraints: []` is rejected until claimUserTab
    let r_unowned = mock.handle_rpc(
        &json!({
            "jsonrpc": "2.0", "id": "2", "method": "attach",
            "params": { "session_id": "s1", "turn_id": "t1", "tabId": 101, "networkPolicy": { "constraints": [] } }
        }),
        &tx,
    );
    assert!(r_unowned["error"]["message"]
        .as_str()
        .unwrap()
        .contains("not part of browser session"));

    // 3. claimUserTab + attach succeeds, then executeCdp with legacy `params` instead of `commandParams` is rejected
    let r_claim = mock.handle_rpc(
        &json!({
            "jsonrpc": "2.0", "id": "3", "method": "claimUserTab",
            "params": { "session_id": "s1", "turn_id": "t1", "tabId": 101 }
        }),
        &tx,
    );
    assert!(r_claim.get("error").is_none());
    let r_att = mock.handle_rpc(
        &json!({
            "jsonrpc": "2.0", "id": "4", "method": "attach",
            "params": { "session_id": "s1", "turn_id": "t1", "tabId": 101, "networkPolicy": { "constraints": [] } }
        }),
        &tx,
    );
    assert!(r_att.get("error").is_none());

    let r_bad_cdp = mock.handle_rpc(
        &json!({
            "jsonrpc": "2.0", "id": "5", "method": "executeCdp",
            "params": {
                "session_id": "s1", "turn_id": "t1",
                "target": { "tabId": 101 }, "method": "Page.bringToFront", "params": {}
            }
        }),
        &tx,
    );
    assert!(r_bad_cdp["error"]["message"]
        .as_str()
        .unwrap()
        .contains("commandParams"));

    // 4. finalizeTabs with legacy `tabIds` (missing `keep`) is rejected
    let r_bad_fin = mock.handle_rpc(
        &json!({
            "jsonrpc": "2.0", "id": "6", "method": "finalizeTabs",
            "params": { "session_id": "s1", "turn_id": "t1", "tabIds": [101] }
        }),
        &tx,
    );
    assert!(r_bad_fin["error"]["message"]
        .as_str()
        .unwrap()
        .contains("keep"));

    // 5. finalizeTabs with valid `keep: []` ends `t1`, and reusing ended `t1` is rejected
    let r_fin = mock.handle_rpc(
        &json!({
            "jsonrpc": "2.0", "id": "7", "method": "finalizeTabs",
            "params": { "session_id": "s1", "turn_id": "t1", "keep": [] }
        }),
        &tx,
    );
    assert!(r_fin.get("error").is_none());
    let r_reused_turn = mock.handle_rpc(
        &json!({
            "jsonrpc": "2.0", "id": "8", "method": "claimUserTab",
            "params": { "session_id": "s1", "turn_id": "t1", "tabId": 101 }
        }),
        &tx,
    );
    assert!(r_reused_turn["error"]["message"]
        .as_str()
        .unwrap()
        .contains("has ended"));

    // Error classifier helpers cover every expected phrase
    for phrase in [
        "Tab 1 is not part of browser session s",
        "tab is not owned by session",
        "unowned tab",
    ] {
        assert!(is_codex_unowned_tab_error(&AutomationError::BrowserCdp(
            phrase.to_string()
        )));
    }
    assert!(!is_codex_unowned_tab_error(&AutomationError::BrowserCdp(
        "access denied".to_string()
    )));

    for phrase in [
        "Target closed",
        "Debugger is not attached to the tab",
        "Debugger unattached",
        "Detached while handling command.",
        "No tab with given id 12",
        "chrome_debugger_detached",
    ] {
        assert!(is_codex_close_race_error(&AutomationError::BrowserCdp(
            phrase.to_string()
        )));
    }
    assert!(!is_codex_close_race_error(&AutomationError::BrowserCdp(
        "permission denied".to_string()
    )));

    // Persistent host session_id stays stable across restarts and regenerates if file is empty.
    let sid_dir = tempdir().unwrap();
    let sid1 = load_or_create_host_session_id(sid_dir.path());
    assert!(!sid1.is_empty());
    let sid2 = load_or_create_host_session_id(sid_dir.path());
    assert_eq!(sid1, sid2);
    std::fs::write(host_session_id_file_path(sid_dir.path()), "   \n").unwrap();
    let sid3 = load_or_create_host_session_id(sid_dir.path());
    assert!(!sid3.is_empty() && sid3 != sid1);
}

#[tokio::test]
async fn strict_codex_compat_exercises_every_bua_tool_zero_errors() {
    let dir = tempdir().unwrap();
    let dl_dir = dir.path().join("downloads");
    std::fs::create_dir_all(&dl_dir).unwrap();
    std::fs::write(dl_dir.join("report.csv"), b"col1,col2\n1,2\n").unwrap();

    let (state, in_tx, stop, host_task, ext_thread) = spawn_strict_codex_host(dir.path()).await;

    // 0. Verify extension -> host standalone heartbeat ping receives `"pong"`.
    in_tx
        .send(encode_frame(&json!({
            "jsonrpc": "2.0",
            "id": 777,
            "method": "ping"
        })))
        .unwrap();
    for _ in 0..50 {
        if !state.lock().heartbeat_pongs.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    {
        let st = state.lock();
        assert_eq!(st.heartbeat_pongs.len(), 1);
        assert_eq!(st.heartbeat_pongs[0]["id"], 777);
        assert_eq!(st.heartbeat_pongs[0]["result"], "pong");
    }

    let service = BrowserService::new(AbortSwitch::new());
    let mut cfg = AutomationConfig::default();
    cfg.browser_use.download_dir = Some(dl_dir.display().to_string());

    let obs = |op: &'static str, args: Value| {
        let (svc, c, p) = (&service, &cfg, dir.path());
        async move {
            svc.execute_command(op, &args, AutomationScope::Observe, c, p, None)
                .await
        }
    };
    let ctl = |op: &'static str, args: Value| {
        let (svc, c, p) = (&service, &cfg, dir.path());
        async move {
            svc.execute_command(op, &args, AutomationScope::Control, c, p, None)
                .await
        }
    };

    // 1. status & tabs & profiles
    let status = obs("status", json!({})).await.unwrap();
    assert_eq!(status["connected"], true);
    assert_eq!(status["connection_mode"], "codex_extension");
    assert_eq!(status["open_tabs"], 3);

    let tabs = obs("tabs", json!({})).await.unwrap();
    assert_eq!(tabs["tabs"].as_array().unwrap().len(), 3);
    assert_eq!(tabs["tabs"][0]["id"], "101");

    let profiles = obs("profiles", json!({})).await.unwrap();
    assert!(profiles["profiles"].is_array());

    // 2. Pre-existing UNOWNED user tab 101: auto-claimUserTab + attach with networkPolicy.constraints!
    let eval_user = ctl(
        "eval",
        json!({"tab_id": "101", "expression": "document.title"}),
    )
    .await
    .unwrap();
    assert_eq!(eval_user["result"], "eval:document.title");
    assert!(state.lock().leases.contains_key(&101));
    assert!(state.lock().attached.contains(&101));

    // A user-only turn still needs a wire-level finalize. A failed listing
    // must leave the claim available for retry, without closing the page.
    ctl("claim_tab", json!({"tab_id": "101"})).await.unwrap();
    state.lock().force_get_tabs_error = true;
    assert!(ctl("finalize_tabs", json!({})).await.is_err());
    assert!(state.lock().leases.contains_key(&101));
    assert!(state.lock().ended_turns.is_empty());
    state.lock().force_get_tabs_error = false;
    let user_only = ctl("finalize_tabs", json!({})).await.unwrap();
    assert_eq!(user_only["count"], 0);
    assert_eq!(user_only["closed"], json!([]));
    assert_eq!(user_only["released"], json!(["101"]));
    assert!(state.lock().tabs.contains_key(&101));
    assert!(!state.lock().leases.contains_key(&101));
    assert!(!state.lock().attached.contains(&101));
    assert_eq!(state.lock().ended_turns.len(), 1);
    ctl(
        "eval",
        json!({"tab_id": "101", "expression": "document.title"}),
    )
    .await
    .unwrap();
    assert!(state.lock().attached.contains(&101));
    assert!(state.lock().observed_turns.len() >= 2);

    // 3. open_tab: real Codex createTab returns about:blank, and open_tab navigates to Google!
    let opened = ctl("open_tab", json!({"url": "https://www.google.com"}))
        .await
        .unwrap();
    let tab_id = opened["id"].as_str().unwrap().to_string();
    let tab_num: i64 = tab_id.parse().unwrap();
    assert_eq!(opened["url"], "https://www.google.com");
    assert_eq!(opened["claimed"], true);
    assert_eq!(state.lock().tabs[&tab_num].url, "https://www.google.com");

    // 4. activate_tab -> Page.bringToFront + activateTab (commandParams) + focusTab
    let act = ctl("activate_tab", json!({"tab_id": tab_id}))
        .await
        .unwrap();
    assert_eq!(act["activated"], true);
    assert_eq!(state.lock().active_tab_id, Some(tab_num));

    // 5. navigate -> Page.navigate + onCDPEvent (load, console, download, network)
    let nav = ctl(
        "navigate",
        json!({"tab_id": tab_id, "url": "https://www.google.com", "wait_until": "load"}),
    )
    .await
    .unwrap();
    assert_eq!(nav["result"]["loaded"], true);
    assert_eq!(nav["result"]["console_error_count"], 2);

    // 6. state (AX tree + bounds + screenshot + query + diff)
    let st1 = obs(
        "state",
        json!({"tab_id": tab_id, "include_screenshot": true}),
    )
    .await
    .unwrap();
    assert_eq!(st1["is_diff"], false);
    assert_eq!(st1["element_count"], 4);
    assert_eq!(st1["focused_element"], 2);
    assert_eq!(st1["screenshot"]["width"], 1280);
    assert_eq!(st1["screenshot"]["height"], 720);

    let st_q = obs("state", json!({"tab_id": tab_id, "query": "Search"}))
        .await
        .unwrap();
    assert!(st_q["element_count"].as_u64().unwrap() >= 1);

    // 7. screenshot (viewport + full_page)
    let shot = obs("screenshot", json!({"tab_id": tab_id, "full_page": true}))
        .await
        .unwrap();
    assert_eq!(shot["mime_type"], "image/png");
    assert_eq!(shot["width"], 1280);

    // 8. extract_content
    let content = obs("extract_content", json!({"tab_id": tab_id}))
        .await
        .unwrap();
    assert!(content["markdown"].as_str().unwrap().contains("你好"));
    assert_eq!(content["headings"][0], "Google");

    // 9. click, hover, drag, type_text ('你好'), set_value ('你好'), select_option, upload_file, press_key ('Enter'), scroll
    let clicked = ctl("click", json!({"tab_id": tab_id, "element_index": 2}))
        .await
        .unwrap();
    assert_eq!(clicked["clicked"]["x"], 200.0);

    let hovered = ctl(
        "hover",
        json!({"tab_id": tab_id, "selector": "textarea[name=q]"}),
    )
    .await
    .unwrap();
    assert_eq!(hovered["hovered"]["y"], 220.0);

    let dragged = ctl(
        "drag",
        json!({"tab_id": tab_id, "from_element_index": 2, "to_selector": "#drop", "steps": 2, "duration_ms": 0}),
    )
    .await
    .unwrap();
    assert_eq!(dragged["dragged"]["from_x"], 200.0);

    let typed = ctl(
        "type_text",
        json!({"tab_id": tab_id, "selector": "textarea[name=q]", "text": "你好"}),
    )
    .await
    .unwrap();
    assert_eq!(typed["typed_chars"], 2);
    assert_eq!(state.lock().last_typed_text.as_deref(), Some("你好"));

    let sv = ctl(
        "set_value",
        json!({"tab_id": tab_id, "element_index": 2, "value": "你好"}),
    )
    .await
    .unwrap();
    assert_eq!(sv["detail"]["value"], "你好");
    assert_eq!(state.lock().last_set_value.as_deref(), Some("你好"));

    let sel = ctl(
        "select_option",
        json!({"tab_id": tab_id, "element_index": 4, "value": "zh-CN"}),
    )
    .await
    .unwrap();
    assert_eq!(sel["selected_value"], "zh-CN");

    let upload_file_path = dir.path().join("demo.txt");
    std::fs::write(&upload_file_path, b"hello codex upload").unwrap();
    let up = ctl(
        "upload_file",
        json!({"tab_id": tab_id, "selector": "input[type=file]", "files": [upload_file_path.display().to_string()]}),
    )
    .await
    .unwrap();
    assert_eq!(up["uploaded_count"], 1);
    let up_by_idx = ctl(
        "upload_file",
        json!({"tab_id": tab_id, "element_index": 2, "files": [upload_file_path.display().to_string()]}),
    )
    .await
    .unwrap();
    assert_eq!(up_by_idx["uploaded_count"], 1);

    // Oversized file (> 512 KiB) rejected cleanly before exceeding Chrome 1 MiB Native Messaging limit
    let huge_file = dir.path().join("huge.bin");
    std::fs::write(&huge_file, vec![0u8; 600 * 1024]).unwrap();
    let huge_err = ctl(
        "upload_file",
        json!({"tab_id": tab_id, "selector": "input[type=file]", "files": [huge_file.display().to_string()]}),
    )
    .await
    .unwrap_err();
    assert!(huge_err.to_string().contains("native messaging limit"));

    // Non-"Not allowed" DOM.setFileInputFiles error propagates directly without DataTransfer fallback
    state.lock().force_upload_other_error = true;
    let other_up_err = ctl(
        "upload_file",
        json!({"tab_id": tab_id, "selector": "input[type=file]", "files": [upload_file_path.display().to_string()]}),
    )
    .await
    .unwrap_err();
    assert!(other_up_err.to_string().contains("not a file input"));
    state.lock().force_upload_other_error = false;

    // JS exception in DataTransfer fallback propagates cleanly
    state.lock().force_upload_js_exception = true;
    let exc_up_err = ctl(
        "upload_file",
        json!({"tab_id": tab_id, "selector": "input[type=file]", "files": [upload_file_path.display().to_string()]}),
    )
    .await
    .unwrap_err();
    assert!(exc_up_err
        .to_string()
        .contains("DataTransfer fallback failed"));
    state.lock().force_upload_js_exception = false;

    let key = ctl(
        "press_key",
        json!({"tab_id": tab_id, "element_index": 2, "key": "Enter"}),
    )
    .await
    .unwrap();
    assert_eq!(key["pressed"], "Enter");
    assert_eq!(state.lock().last_key_pressed.as_deref(), Some("Enter"));

    let scrolled = ctl(
        "scroll",
        json!({"tab_id": tab_id, "direction": "down", "amount": 300}),
    )
    .await
    .unwrap();
    assert_eq!(scrolled["scrolled"]["delta_y"], 300.0);

    // 10. wait_for & wait_for_response (powered by Codex onCDPEvent!)
    let wf = ctl(
        "wait_for",
        json!({"tab_id": tab_id, "selector": "#search", "text": "你好", "network_idle": true, "timeout_ms": 2000, "interval_ms": 20}),
    )
    .await
    .unwrap();
    assert_eq!(wf["matched"], true);

    let wr = obs(
        "wait_for_response",
        json!({"tab_id": tab_id, "url_pattern": "/api/search", "status": 200, "include_body": true, "timeout_ms": 1000}),
    )
    .await
    .unwrap();
    assert_eq!(wr["matched"], true);
    assert!(wr["body"].as_str().unwrap().contains("你好"));

    // 11. console & downloads (powered by Codex onCDPEvent!)
    let con = obs(
        "console",
        json!({"tab_id": tab_id, "level": "error", "clear": true}),
    )
    .await
    .unwrap();
    assert_eq!(con["messages"][0]["text"], "codex-console-err");
    assert_eq!(con["downloads"][0]["guid"], "codex-dl-1");

    let dl = ctl("downloads", json!({"tab_id": tab_id})).await.unwrap();
    assert_eq!(dl["downloads"][0]["state"], "completed");
    assert_eq!(dl["downloads"][0]["exists"], true);

    // 12. reload + handle_dialog (dialog arrived via Codex onCDPEvent!)
    state.lock().emit_dialog_on_reload = true;
    let rel = ctl(
        "reload",
        json!({"tab_id": tab_id, "ignore_cache": true, "wait_until": "load"}),
    )
    .await
    .unwrap();
    assert_eq!(rel["reloaded"], true);
    let dlg = ctl("handle_dialog", json!({"tab_id": tab_id, "accept": true}))
        .await
        .unwrap();
    assert_eq!(dlg["accepted"], true);
    assert_eq!(dlg["dialog"]["message"], "Reload Google?");
    state.lock().emit_dialog_on_reload = false;

    // 13. back, forward, history (tab / browser / all)
    let back = ctl("back", json!({"tab_id": tab_id})).await.unwrap();
    assert_eq!(back["navigated"], true);
    let fwd = ctl("forward", json!({"tab_id": tab_id})).await.unwrap();
    assert_eq!(fwd["navigated"], true);

    let hist_tab = obs("history", json!({"tab_id": tab_id, "limit": 10}))
        .await
        .unwrap();
    assert!(hist_tab["entries"].as_array().unwrap().len() >= 2);
    let hist_all = obs(
        "history",
        json!({"tab_id": tab_id, "scope": "all", "query": "__no_match__", "limit": 5}),
    )
    .await
    .unwrap();
    assert_eq!(hist_all["scope"], "all");

    // 14. cookies (set / get / clear named / clear all)
    let ck_set = ctl(
        "cookies",
        json!({"tab_id": tab_id, "action": "set", "name": "bua_test", "value": "ok", "domain": "www.google.com"}),
    )
    .await
    .unwrap();
    assert_eq!(ck_set["success"], true);
    let ck_get = ctl("cookies", json!({"tab_id": tab_id, "action": "get"}))
        .await
        .unwrap();
    assert!(ck_get["cookies"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["name"] == "bua_test"));
    ctl(
        "cookies",
        json!({"tab_id": tab_id, "action": "clear", "name": "bua_test"}),
    )
    .await
    .unwrap();
    // Unscoped cookies clear without `all: true` must be rejected to prevent accidental browser-wide wipe.
    assert!(ctl("cookies", json!({"tab_id": tab_id, "action": "clear"}))
        .await
        .is_err());
    let ck_all = ctl(
        "cookies",
        json!({"tab_id": tab_id, "action": "clear", "all": true}),
    )
    .await
    .unwrap();
    assert_eq!(ck_all["cleared_all"], true);

    // 15. storage (local & session)
    ctl(
        "storage",
        json!({"tab_id": tab_id, "kind": "local", "action": "set", "key": "lang", "value": "zh"}),
    )
    .await
    .unwrap();
    let st_get = ctl(
        "storage",
        json!({"tab_id": tab_id, "kind": "local", "action": "get", "key": "lang"}),
    )
    .await
    .unwrap();
    assert_eq!(st_get["value"], "zh");
    ctl(
        "storage",
        json!({"tab_id": tab_id, "kind": "local", "action": "remove", "key": "lang"}),
    )
    .await
    .unwrap();
    ctl(
        "storage",
        json!({"tab_id": tab_id, "kind": "local", "action": "clear"}),
    )
    .await
    .unwrap();
    ctl(
        "storage",
        json!({"tab_id": tab_id, "kind": "session", "action": "set", "key": "tok", "value": "abc"}),
    )
    .await
    .unwrap();
    let ss_all = ctl(
        "storage",
        json!({"tab_id": tab_id, "kind": "session", "action": "get"}),
    )
    .await
    .unwrap();
    assert_eq!(ss_all["entries"]["tok"], "abc");

    // 16. set_viewport & print_pdf & raw cdp & batch
    let vp = ctl(
        "set_viewport",
        json!({"tab_id": tab_id, "width": 1280, "height": 800, "color_scheme": "dark"}),
    )
    .await
    .unwrap();
    assert_eq!(vp["width"], 1280);
    ctl("set_viewport", json!({"tab_id": tab_id, "reset": true}))
        .await
        .unwrap();

    let pdf = obs("print_pdf", json!({"tab_id": tab_id})).await.unwrap();
    assert_eq!(pdf["mime_type"], "application/pdf");
    assert!(pdf["byte_length"].as_u64().unwrap() > 0);

    let raw_cdp = ctl(
        "cdp",
        json!({"tab_id": tab_id, "method": "Browser.getVersion", "params": {}}),
    )
    .await
    .unwrap();
    assert_eq!(raw_cdp["result"]["product"], "Edge/159.0");

    let batch = ctl(
        "batch",
        json!({
            "steps": [
                { "command": "eval", "args": { "tab_id": tab_id, "expression": "1+1" } },
                { "command": "history", "args": { "tab_id": tab_id, "limit": 5 } }
            ]
        }),
    )
    .await
    .unwrap();
    assert_eq!(batch["ok"], true);
    assert_eq!(batch["completed"], 2);

    // 17. Simulated external debugger detach -> pooled session auto-reattaches seamlessly!
    state.lock().attached.remove(&tab_num);
    let eval_after_detach = ctl("eval", json!({"tab_id": tab_id, "expression": "recovered"}))
        .await
        .unwrap();
    assert_eq!(eval_after_detach["result"], "eval:recovered");
    assert!(state.lock().attached.contains(&tab_num));

    // 18. claim_tab + release_tab + close_tab (on unowned pre-existing leftover tab 102!)
    let claimed = ctl("claim_tab", json!({"tab_id": "102"})).await.unwrap();
    assert_eq!(claimed["claimed"], true);
    assert!(state.lock().leases.contains_key(&102));
    let released = ctl("release_tab", json!({"tab_id": "102"})).await.unwrap();
    assert_eq!(released["was_claimed"], true);

    state.lock().leases.remove(&102);
    state.lock().attached.remove(&102);
    let closed_102 = ctl("close_tab", json!({"tab_id": "102"})).await.unwrap();
    assert_eq!(closed_102["closed"], "102");
    assert!(!state.lock().tabs.contains_key(&102));

    // 19. finalize_tabs: keeps un-claimed agent tab via `keep: [{tabId, status: "handoff"}]`,
    // closes claimed agent tab, rotates `turn_id`, and subsequent commands in the next turn work!
    let kept_tab = ctl(
        "open_tab",
        json!({"url": "https://example.com/keep", "claim": false}),
    )
    .await
    .unwrap();
    let kept_id = kept_tab["id"].as_str().unwrap().to_string();
    let kept_num: i64 = kept_id.parse().unwrap();

    ctl("claim_tab", json!({"tab_id": "101"})).await.unwrap();
    state.lock().malformed_session_tabs = true;
    let error = ctl("finalize_tabs", json!({})).await.unwrap_err();
    assert!(error
        .to_string()
        .contains("invalid extension session tab list"));
    assert!(state.lock().tabs.contains_key(&tab_num));
    assert!(state.lock().tabs.contains_key(&kept_num));
    state.lock().malformed_session_tabs = false;
    let fin = ctl("finalize_tabs", json!({})).await.unwrap();
    assert_eq!(fin["released"], json!(["101"]));
    assert!(!state.lock().leases.contains_key(&101));
    assert!(state.lock().leases.contains_key(&kept_num));
    assert_eq!(fin["count"], 1);
    assert!(!state.lock().tabs.contains_key(&tab_num));
    assert!(state.lock().tabs.contains_key(&kept_num));
    assert!(state.lock().tabs.contains_key(&101));

    let eval_next_turn = ctl(
        "eval",
        json!({"tab_id": kept_id, "expression": "next-turn"}),
    )
    .await
    .unwrap();
    assert_eq!(eval_next_turn["result"], "eval:next-turn");
    assert!(state.lock().observed_turns.len() >= 2);

    // 20. finalize_tabs fallback when getTabs fails (close only known temporary tabs)
    let extra_tab = ctl("open_tab", json!({"url": "about:blank"}))
        .await
        .unwrap();
    let extra_id = extra_tab["id"].as_str().unwrap().to_string();
    let extra_num: i64 = extra_id.parse().unwrap();
    state.lock().force_get_tabs_error = true;
    let fin_fallback = ctl("finalize_tabs", json!({})).await.unwrap();
    assert_eq!(fin_fallback["count"], 1);
    assert!(!state.lock().tabs.contains_key(&extra_num));
    state.lock().force_get_tabs_error = false;

    // 21. activate_tab error propagation when both Page.bringToFront and activateTab fail
    let err_tab = ctl("open_tab", json!({"url": "https://example.com/act-err"}))
        .await
        .unwrap();
    let err_tab_id = err_tab["id"].as_str().unwrap().to_string();
    let err_tab_num: i64 = err_tab_id.parse().unwrap();
    state.lock().force_bring_to_front_error = true;
    let act_err = ctl("activate_tab", json!({"tab_id": err_tab_id}))
        .await
        .unwrap_err();
    assert!(act_err.to_string().contains("bringToFront blocked"));
    state.lock().force_bring_to_front_error = false;

    // 22. close_tab close-race (tab closed -> Ok) vs close-race (tab still open -> Err) vs non-race error -> Err
    state.lock().simulate_close_race_tab = Some(err_tab_num);
    state.lock().simulate_close_race_keeps_tab = false;
    let closed_race = ctl("close_tab", json!({"tab_id": err_tab_id}))
        .await
        .unwrap();
    assert_eq!(closed_race["closed"], err_tab_id);
    assert!(!state.lock().tabs.contains_key(&err_tab_num));
    state.lock().simulate_close_race_tab = None;

    state.lock().force_close_non_race_error_tab = Some(101);
    let non_race_err = ctl("close_tab", json!({"tab_id": "101"}))
        .await
        .unwrap_err();
    assert!(non_race_err.to_string().contains("permission denied"));
    state.lock().force_close_non_race_error_tab = None;

    state.lock().simulate_close_race_tab = Some(101);
    state.lock().simulate_close_race_keeps_tab = true;
    assert!(ctl("close_tab", json!({"tab_id": "101"})).await.is_err());
    state.lock().simulate_close_race_tab = None;
    state.lock().simulate_close_race_keeps_tab = false;

    // 23. Non-unowned attach error propagates directly without falling back to claimUserTab
    let client = ExtensionBridgeClient::load_from(dir.path()).unwrap();
    state.lock().force_attach_error_tab = Some(101);
    let att_err = client.ensure_codex_attached(101).await.unwrap_err();
    assert!(att_err.to_string().contains("access denied"));
    state.lock().force_attach_error_tab = None;

    // Direct detach wire call
    client.ensure_codex_attached(101).await.expect("attach 101");
    client
        .call("detach", json!({ "tabId": 101 }))
        .await
        .expect("detach 101");
    assert!(!state.lock().attached.contains(&101));

    // 24. Internal tab error propagation, invalid tab_id, Page.navigate errorText, nonexistent tab
    let internal_err = ctl("eval", json!({"tab_id": "103", "expression": "1"}))
        .await
        .unwrap_err();
    assert!(internal_err.to_string().contains("internal tab 103"));

    assert!(ctl("claim_tab", json!({"tab_id": "abc"})).await.is_err());

    state.lock().force_navigate_error_url = Some("https://bad-host.invalid".to_string());
    let nav_err = ctl("open_tab", json!({"url": "https://bad-host.invalid"}))
        .await
        .unwrap_err();
    assert!(nav_err.to_string().contains("ERR_NAME_NOT_RESOLVED"));
    state.lock().force_navigate_error_url = None;

    assert!(ctl("close_tab", json!({"tab_id": "99999"})).await.is_err());

    stop.store(true, Ordering::SeqCst);
    ext_thread.join().unwrap();
    drop(in_tx);
    host_task.await.unwrap().unwrap();
}

#[tokio::test]
async fn codex_compat_on_demand_domains_single_dom_snapshot_and_lazy_enable_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = AutomationConfig {
        browser_use: crate::config::BrowserUseConfig {
            enabled: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let svc = BrowserService::new(AbortSwitch::new());
    let (state, in_tx, stop, host_task, ext_thread) = spawn_strict_codex_host(dir.path()).await;

    // Warm up and claim user tab 101 via eval; must NOT emit any *.enable calls.
    let eval_res = svc
        .execute_command(
            "eval",
            &json!({"tab_id": "101", "expression": "document.title"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(eval_res["result"], "eval:document.title");

    let _ = svc
        .execute_command(
            "extract_content",
            &json!({"tab_id": "101"}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();

    let _ = svc
        .execute_command(
            "screenshot",
            &json!({"tab_id": "101"}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();

    let _ = svc
        .execute_command(
            "navigate",
            &json!({"tab_id": "101", "url": "https://www.google.com", "wait_until": "load"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();

    let _ = svc
        .execute_command(
            "wait_for",
            &json!({"tab_id": "101", "selector": "#search", "network_idle": true, "timeout_ms": 1500, "interval_ms": 20}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();

    // Clear log and inspect exact CDP calls emitted by `state` (include_bounds=true).
    state.lock().cdp_log.clear();
    let st = svc
        .execute_command(
            "state",
            &json!({"tab_id": "101", "include_bounds": true, "disable_diff": true}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(st["element_count"], 4);

    {
        let methods: Vec<String> = state
            .lock()
            .cdp_log
            .iter()
            .map(|(_, m, _)| m.clone())
            .collect();
        assert!(
            !methods.iter().any(|m| m.ends_with(".enable")),
            "CodexCompat state must not send serial *.enable burst: {methods:?}"
        );
        assert_eq!(
            methods
                .iter()
                .filter(|m| m.as_str() == "DOMSnapshot.captureSnapshot")
                .count(),
            1,
            "state must fetch bounds with a single DOMSnapshot.captureSnapshot call: {methods:?}"
        );
        assert!(
            !methods.iter().any(|m| m == "DOM.getBoxModel"),
            "state must not trigger serial N+1 DOM.getBoxModel calls: {methods:?}"
        );
        assert!(
            !methods.iter().any(|m| m == "Page.getFrameTree"),
            "CodexCompat state should reuse DOMSnapshot frame list instead of calling Page.getFrameTree: {methods:?}"
        );
    }

    // Verify bounds were actually populated from DOMSnapshot for interactive elements.
    let cached = svc.tab_snapshots.read().get("101").cloned().unwrap();
    let el2 = cached.find_by_index(2).unwrap();
    let b2 = el2
        .bounds
        .as_ref()
        .expect("element 2 bounds from DOMSnapshot");
    assert_eq!(b2.x, 100.0);
    assert_eq!(b2.y, 200.0);
    assert_eq!(b2.width, 200.0);
    assert_eq!(b2.height, 40.0);

    // include_bounds=false with no iframe nodes should issue ONLY Accessibility.getFullAXTree.
    state.lock().cdp_log.clear();
    let _ = svc
        .execute_command(
            "state",
            &json!({"tab_id": "101", "include_bounds": false, "disable_diff": true}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    {
        let methods: Vec<String> = state
            .lock()
            .cdp_log
            .iter()
            .map(|(_, m, _)| m.clone())
            .collect();
        assert_eq!(methods, vec!["Accessibility.getFullAXTree"]);
    }

    // Child frame cap under CodexCompat (>8 child iframes are capped with :frame_limit).
    state.lock().mock_child_frames = (1..=10).map(|i| format!("child-frame-{i}")).collect();
    state.lock().cdp_log.clear();
    let _ = svc
        .execute_command(
            "state",
            &json!({"tab_id": "101", "include_bounds": true, "disable_diff": true}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    {
        let ax_calls = state
            .lock()
            .cdp_log
            .iter()
            .filter(|(_, m, _)| m == "Accessibility.getFullAXTree")
            .count();
        assert_eq!(ax_calls, 1 + 8, "1 main frame + capped 8 child frames");
    }
    let cached_capped = svc.tab_snapshots.read().get("101").cloned().unwrap();
    assert!(
        cached_capped
            .skipped_frames
            .iter()
            .any(|s| s.ends_with(":frame_limit")),
        "expected :frame_limit in skipped_frames: {:?}",
        cached_capped.skipped_frames
    );
    state.lock().mock_child_frames.clear();

    // Graceful degradation when DOMSnapshot.captureSnapshot is unsupported in CodexCompat:
    // must NOT fall back to N+1 DOM.getBoxModel calls.
    state.lock().disable_dom_snapshot = true;
    state.lock().cdp_log.clear();
    let _ = svc
        .execute_command(
            "state",
            &json!({"tab_id": "101", "include_bounds": true, "disable_diff": true}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    {
        let methods: Vec<String> = state
            .lock()
            .cdp_log
            .iter()
            .map(|(_, m, _)| m.clone())
            .collect();
        assert!(
            !methods.iter().any(|m| m == "DOM.getBoxModel"),
            "CodexCompat must degrade gracefully instead of N+1 DOM.getBoxModel: {methods:?}"
        );
    }
    let cached_degraded = svc.tab_snapshots.read().get("101").cloned().unwrap();
    assert_eq!(cached_degraded.bounds_omitted, Some(3));
    state.lock().disable_dom_snapshot = false;

    // Lazy on-demand domain enable: if a target ever requires Accessibility.enable,
    // CdpSession enables ONLY Accessibility once and retries.
    state.lock().require_accessibility_enable = true;
    state.lock().accessibility_enabled = false;
    state.lock().cdp_log.clear();
    let _ = svc
        .execute_command(
            "state",
            &json!({"tab_id": "101", "include_bounds": false, "disable_diff": true}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    {
        let methods: Vec<String> = state
            .lock()
            .cdp_log
            .iter()
            .map(|(_, m, _)| m.clone())
            .collect();
        assert_eq!(
            methods,
            vec![
                "Accessibility.getFullAXTree",
                "Accessibility.enable",
                "Accessibility.getFullAXTree"
            ]
        );
    }
    // Second call must NOT resend Accessibility.enable.
    state.lock().cdp_log.clear();
    let _ = svc
        .execute_command(
            "state",
            &json!({"tab_id": "101", "include_bounds": false, "disable_diff": true}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    {
        let methods: Vec<String> = state
            .lock()
            .cdp_log
            .iter()
            .map(|(_, m, _)| m.clone())
            .collect();
        assert_eq!(methods, vec!["Accessibility.getFullAXTree"]);
    }

    stop.store(true, Ordering::SeqCst);
    ext_thread.join().unwrap();
    drop(in_tx);
    host_task.await.unwrap().unwrap();
}

#[tokio::test]
async fn codex_compat_prevents_slow_retry_amplification_and_frees_tab_lock_on_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = AutomationConfig {
        browser_use: crate::config::BrowserUseConfig {
            enabled: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let svc = std::sync::Arc::new(BrowserService::new(AbortSwitch::new()));
    let (state, in_tx, stop, host_task, ext_thread) = spawn_strict_codex_host(dir.path()).await;

    // Warm up session for tab 101 so it is cached.
    svc.execute_command(
        "eval",
        &json!({"tab_id": "101", "expression": "1+1"}),
        AutomationScope::Control,
        &cfg,
        dir.path(),
        None,
    )
    .await
    .unwrap();

    // 1. Slow op that fails with "Debugger unattached" after burning >= half of timeout budget
    //    must NOT trigger force_attach + full op replay.
    state.lock().cdp_log.clear();
    state.lock().rpc_log.clear();
    state.lock().cdp_delay_ms = 350;
    state.lock().detach_next_cdp_error = Some("Debugger unattached".to_string());
    let slow_err = svc
        .execute_command(
            "eval",
            &json!({"tab_id": "101", "expression": "slow-fail", "timeout_ms": 600}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .expect_err("slow broken op should fail without retry amplification");
    assert!(slow_err.to_string().contains("Debugger unattached"));
    {
        let st = state.lock();
        let eval_attempts = st
            .cdp_log
            .iter()
            .filter(|(_, m, _)| m == "Runtime.evaluate")
            .count();
        assert_eq!(eval_attempts, 1, "must not replay slow broken op");
        let reattaches = st.rpc_log.iter().filter(|(m, _)| m == "attach").count();
        assert_eq!(reattaches, 0, "must not force-attach after slow failure");
    }

    // Re-attach cleanly with zero delay.
    state.lock().cdp_delay_ms = 0;
    svc.execute_command(
        "eval",
        &json!({"tab_id": "101", "expression": "ok"}),
        AutomationScope::Control,
        &cfg,
        dir.path(),
        None,
    )
    .await
    .unwrap();

    // 2. When a slow op times out, tab_lock is released immediately and subsequent requests
    //    on the same tab_id succeed without piling up behind a dead request.
    // 2a. Deterministically verify bounded tab_lock acquisition timeout when tab is busy.
    {
        let lock_key = BrowserService::session_pool_key("extension://codex_extension", "101");
        let lock = svc.tab_lock_for(&lock_key);
        let _held = lock.lock().await;
        let lock_wait_err = svc
            .execute_command(
                "eval",
                &json!({"tab_id": "101", "expression": "waiter", "timeout_ms": 500}),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .expect_err("waiter must hit tab_lock timeout while tab lock is held");
        assert!(
            lock_wait_err.to_string().contains("waiting for tab lock"),
            "expected tab_lock timeout, got: {lock_wait_err}"
        );
    }

    // 2b. When a slow op times out, tab_lock is released immediately and subsequent requests
    //     on the same tab_id succeed without piling up behind a dead request.
    state.lock().cdp_delay_ms = 900;
    let first_err = svc
        .execute_command(
            "eval",
            &json!({"tab_id": "101", "expression": "hang", "timeout_ms": 500}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .expect_err("slow op must hit operation timeout");
    assert!(
        first_err.to_string().contains("timed out"),
        "expected timeout error, got: {first_err}"
    );
    // Wait for mock thread's in-flight sleep to finish, then verify tab_lock is free.
    tokio::time::sleep(Duration::from_millis(500)).await;
    state.lock().cdp_delay_ms = 0;
    let recovered = svc
        .execute_command(
            "eval",
            &json!({"tab_id": "101", "expression": "after-timeout", "timeout_ms": 5000}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .expect("tab_lock must be free after previous op timed out");
    assert_eq!(recovered["result"], "eval:after-timeout");

    stop.store(true, Ordering::SeqCst);
    ext_thread.join().unwrap();
    drop(in_tx);
    host_task.await.unwrap().unwrap();
}
