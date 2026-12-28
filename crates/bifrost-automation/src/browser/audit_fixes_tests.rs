use std::sync::atomic::Ordering;

use rquickjs::{Context as QjsContext, Runtime as QjsRuntime};
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio::sync::Mutex;

use crate::browser::cdp_content::{cookie_matches_domain, cookie_matches_url_host};
use crate::browser::cdp_dom::{
    DEEP_ELEMENT_FROM_POINT_JS, DEEP_QUERY_SELECTOR_JS, DOM_DRAG_FALLBACK_JS, VIEWPORT_RECT_DEEP_JS,
};
use crate::browser::codex_compat_mock::spawn_strict_codex_host;
use crate::browser::extension::{
    annotate_codex_dialog_error, is_codex_dialog_cleanup_error, is_codex_not_attached_error,
};
use crate::browser::BrowserService;
use crate::config::{AutomationConfig, AutomationError};
use crate::policy::{AbortSwitch, AutomationScope};

static ENV_LOCK: Mutex<()> = Mutex::const_new(());

#[tokio::test]
async fn bug01_codex_compat_handle_dialog_and_close_tab_avoid_redundant_attach_and_recover() {
    let dir = tempdir().unwrap();
    let (state, in_tx, stop, host_task, ext_thread) = spawn_strict_codex_host(dir.path()).await;

    let service1 = BrowserService::new(AbortSwitch::new());
    let cfg = AutomationConfig::default();

    // 1. open_tab attaches + navigates + caches the session in service1 AND browser-host attached_tabs.
    let opened = service1
        .execute_command(
            "open_tab",
            &json!({"url": "https://example.com/dialog-test"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    let tab_id = opened["id"].as_str().unwrap().to_string();
    let tab_num: i64 = tab_id.parse().unwrap();

    // 2. Simulate an open JS alert() modal on tab_num: any redundant `attach`, `claimUserTab`,
    //    or `Runtime.evaluate` would poison the tab in StrictCodexExtensionState!
    {
        let mut st = state.lock();
        st.dialog_open_tabs.insert(tab_num);
        st.rpc_log.clear();
        st.cdp_log.clear();
    }

    // 3. Call handle_dialog on the SAME BrowserService (pooled session).
    let dlg1 = service1
        .execute_command(
            "handle_dialog",
            &json!({"tab_id": tab_id, "accept": true}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(dlg1["accepted"], true);
    {
        let st = state.lock();
        assert!(
            !st.rpc_log
                .iter()
                .any(|(m, _)| m == "attach" || m == "claimUserTab"),
            "handle_dialog must not send redundant attach/claimUserTab: {:?}",
            st.rpc_log
        );
        assert!(
            !st.cdp_log.iter().any(|(_, m, _)| m == "Runtime.evaluate"),
            "handle_dialog must not run JS probes before Page.handleJavaScriptDialog"
        );
        assert!(!st.dialog_open_tabs.contains(&tab_num));
        assert!(st.dialog_poisoned_tabs.is_empty());
    }

    // 4. Open a second dialog and call handle_dialog from a BRAND-NEW BrowserService (simulating
    //    a fresh CLI invocation without in-process session pool!).
    {
        let mut st = state.lock();
        st.dialog_open_tabs.insert(tab_num);
        st.rpc_log.clear();
        st.cdp_log.clear();
    }
    let service2 = BrowserService::new(AbortSwitch::new());
    let dlg2 = service2
        .execute_command(
            "handle_dialog",
            &json!({"tab_id": tab_id, "accept": true, "prompt_text": "hello"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(dlg2["accepted"], true);
    assert_eq!(dlg2["prompt_text"], "hello");
    {
        let st = state.lock();
        assert!(
            !st.rpc_log
                .iter()
                .any(|(m, _)| m == "attach" || m == "claimUserTab"),
            "fresh BrowserService handle_dialog must skip attach/claimUserTab: {:?}",
            st.rpc_log
        );
        assert!(st.dialog_poisoned_tabs.is_empty());
    }

    // Subsequent eval still works because the tab was never poisoned!
    let eval_ok = service2
        .execute_command(
            "eval",
            &json!({"tab_id": tab_id, "expression": "1 + 1"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(eval_ok["result"], "eval:1 + 1");

    // 5. Simulate a dialog blocking `Page.close`: close_tab must NOT call `attach`, must dismiss
    //    the dialog directly via `Page.handleJavaScriptDialog(accept: false)`, and close cleanly!
    {
        let mut st = state.lock();
        st.dialog_open_tabs.insert(tab_num);
        st.block_page_close_on_dialog = true;
        st.rpc_log.clear();
    }
    let closed = service2
        .execute_command(
            "close_tab",
            &json!({"tab_id": tab_id}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(closed["closed"], tab_id);
    {
        let st = state.lock();
        assert!(!st.tabs.contains_key(&tab_num));
        assert!(
            !st.rpc_log
                .iter()
                .any(|(m, _)| m == "attach" || m == "claimUserTab"),
            "close_tab on already-attached dialog tab must not re-attach: {:?}",
            st.rpc_log
        );
    }

    // 6. Verify clear recovery diagnostics when a tab is already poisoned by Codex extension cleanup.
    let err_tab = service1
        .execute_command(
            "open_tab",
            &json!({"url": "https://example.com/poisoned"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    let err_tid = err_tab["id"].as_str().unwrap().to_string();
    let err_tnum: i64 = err_tid.parse().unwrap();
    state.lock().dialog_poisoned_tabs.insert(err_tnum);
    let poisoned_err = service1
        .execute_command(
            "handle_dialog",
            &json!({"tab_id": err_tid, "accept": true}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    let msg = poisoned_err.to_string();
    assert!(msg.contains("unresponsive page during cleanup"));
    assert!(msg.contains("Recovery:"));

    // Also unit-test helper classifiers directly.
    assert!(is_codex_dialog_cleanup_error(&AutomationError::BrowserCdp(
        "Tab 1 has an unresponsive page during cleanup".into()
    )));
    assert!(is_codex_not_attached_error(&AutomationError::BrowserCdp(
        "Debugger unattached".into()
    )));
    assert!(annotate_codex_dialog_error(
        "handle_dialog",
        AutomationError::BrowserCdp("extension timed out handling 'executeCdp'".into())
    )
    .to_string()
    .contains("Recovery:"));

    stop.store(true, Ordering::SeqCst);
    ext_thread.join().unwrap();
    drop(in_tx);
    host_task.await.unwrap().unwrap();
}

#[tokio::test]
async fn bug02_cookies_clear_scopes_by_url_domain_name_and_requires_all_for_global_wipe() {
    assert!(cookie_matches_domain(".example.com", "example.com"));
    assert!(cookie_matches_domain("sub.example.com", "example.com"));
    assert!(!cookie_matches_domain("other.test", "example.com"));
    assert!(cookie_matches_url_host(
        ".example.com",
        "https://app.example.com/dash"
    ));
    assert!(cookie_matches_url_host(
        "127.0.0.1",
        "http://127.0.0.1:8080/"
    ));
    assert!(!cookie_matches_url_host(
        "other.test",
        "https://app.example.com/dash"
    ));
    assert!(cookie_matches_url_host("any.test", "not-a-valid-url"));
    assert!(cookie_matches_url_host("any.test", "about:blank"));

    let dir = tempdir().unwrap();
    let (state, in_tx, stop, host_task, ext_thread) = spawn_strict_codex_host(dir.path()).await;
    let service = BrowserService::new(AbortSwitch::new());
    let cfg = AutomationConfig::default();

    let opened = service
        .execute_command(
            "open_tab",
            &json!({"url": "https://app.example.com/"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    let tab_id = opened["id"].as_str().unwrap().to_string();

    state.lock().cookies = vec![
        json!({"name": "sid", "value": "1", "domain": "app.example.com", "path": "/"}),
        json!({"name": "prefs", "value": "2", "domain": ".example.com", "path": "/"}),
        json!({"name": "bank_session", "value": "secret", "domain": "bank.other.test", "path": "/"}),
    ];

    // 1. Unscoped clear without `all: true` is rejected AND preserves all cookies!
    let rejected = service
        .execute_command(
            "cookies",
            &json!({"tab_id": tab_id, "action": "clear"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(rejected, AutomationError::InvalidArgument(_)));
    assert!(rejected.to_string().contains("--all"));
    assert_eq!(state.lock().cookies.len(), 3);

    // 2. Scoped clear by `--url` deletes ONLY matching host/parent cookies and leaves bank.other.test intact!
    let by_url = service
        .execute_command(
            "cookies",
            &json!({"tab_id": tab_id, "action": "clear", "url": "https://app.example.com/dashboard"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(by_url["cleared_all"], false);
    assert_eq!(by_url["deleted_count"], 2);
    {
        let st = state.lock();
        assert_eq!(st.cookies.len(), 1);
        assert_eq!(st.cookies[0]["domain"], "bank.other.test");
    }

    // 3. Re-seed and test scoped clear by `--domain`!
    state.lock().cookies.push(json!({
        "name": "keep_me", "value": "v", "domain": "safe.keep.test", "path": "/"
    }));
    let by_domain = service
        .execute_command(
            "cookies",
            &json!({"tab_id": tab_id, "action": "clear", "domain": "other.test"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(by_domain["cleared_all"], false);
    assert_eq!(by_domain["deleted_count"], 1);
    assert_eq!(by_domain["deleted_names"], json!(["bank_session"]));
    {
        let st = state.lock();
        assert_eq!(st.cookies.len(), 1);
        assert_eq!(st.cookies[0]["name"], "keep_me");
    }

    // 4. Scoped clear by `urls` array + `path` filter + duplicate & empty-name & domainless cookies!
    state.lock().cookies = vec![
        json!({"name": "", "value": "skip", "domain": "app.example.com", "path": "/"}),
        json!({"name": "admin_tok", "value": "1", "domain": "app.example.com", "path": "/admin"}),
        json!({"name": "admin_tok", "value": "1", "domain": "app.example.com", "path": "/admin"}),
        json!({"name": "root_tok", "value": "2", "domain": "app.example.com", "path": "/"}),
        json!({"name": "nodom_tok", "value": "3", "path": "/admin"}),
    ];
    let by_urls_path = service
        .execute_command(
            "cookies",
            &json!({
                "tab_id": tab_id,
                "action": "clear",
                "urls": ["https://app.example.com/admin"],
                "path": "/admin"
            }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(by_urls_path["cleared_all"], false);
    assert_eq!(by_urls_path["deleted_count"], 2);
    assert!(state.lock().cookies.iter().any(|c| c["name"] == "root_tok"));

    // 5. Scoped clear by `--name` with url + domain + path deletes only that cookie!
    state.lock().cookies = vec![
        json!({"name": "keep_me", "value": "v", "domain": "safe.keep.test", "path": "/"}),
        json!({"name": "one_only", "value": "x", "domain": "safe.keep.test", "path": "/app"}),
    ];
    let by_name = service
        .execute_command(
            "cookies",
            &json!({
                "tab_id": tab_id,
                "action": "clear",
                "name": "one_only",
                "url": "https://safe.keep.test/app",
                "domain": "safe.keep.test",
                "path": "/app"
            }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(by_name["deleted"], "one_only");
    assert_eq!(by_name["deleted_count"], 1);
    assert_eq!(state.lock().cookies.len(), 1);

    // 6. Explicit `all: true` clears remaining cookies globally!
    let clear_all = service
        .execute_command(
            "cookies",
            &json!({"tab_id": tab_id, "action": "clear", "all": true}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(clear_all["cleared_all"], true);
    assert!(state.lock().cookies.is_empty());

    stop.store(true, Ordering::SeqCst);
    ext_thread.join().unwrap();
    drop(in_tx);
    host_task.await.unwrap().unwrap();
}

#[tokio::test]
async fn bug03_bug04_bug05_detached_retry_state_diff_omits_snapshot_and_hidden_drag_fallback() {
    let dir = tempdir().unwrap();
    let (state, in_tx, stop, host_task, ext_thread) = spawn_strict_codex_host(dir.path()).await;
    let service = BrowserService::new(AbortSwitch::new());
    let cfg = AutomationConfig::default();

    let opened = service
        .execute_command(
            "open_tab",
            &json!({"url": "https://example.com/app"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    let tab_id = opened["id"].as_str().unwrap().to_string();

    // BUG-03: transient "Detached while handling command." during open_tab Page.navigate retries seamlessly!
    state.lock().detach_next_cdp_error = Some("Detached while handling command.".to_string());
    let opened_retry = service
        .execute_command(
            "open_tab",
            &json!({"url": "https://example.com/retry-open"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(opened_retry["url"], "https://example.com/retry-open");

    // BUG-03: transient "Detached while handling command." triggers transparent re-attach + retry!
    state.lock().detach_next_cdp_error = Some("Detached while handling command.".to_string());
    let recovered1 = service
        .execute_command(
            "eval",
            &json!({"tab_id": tab_id, "expression": "after_detach"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(recovered1["result"], "eval:after_detach");

    // BUG-03: transient "Target closed" on a fresh uncached BrowserService also re-attaches + retries!
    let fresh_service = BrowserService::new(AbortSwitch::new());
    state.lock().detach_next_cdp_error = Some("Target closed".to_string());
    let recovered2 = fresh_service
        .execute_command(
            "eval",
            &json!({"tab_id": tab_id, "expression": "after_target_closed"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(recovered2["result"], "eval:after_target_closed");

    // BUG-04: 1st browser state includes `snapshot`, 2nd diff omits `snapshot`, explicit `include_snapshot: true` includes it!
    let st1 = service
        .execute_command(
            "state",
            &json!({"tab_id": tab_id}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(st1["is_diff"], false);
    assert!(st1.get("snapshot").is_none());

    let st2 = service
        .execute_command(
            "state",
            &json!({"tab_id": tab_id}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(st2["is_diff"], true);
    assert!(
        st2.get("snapshot").is_none(),
        "diff state must omit full snapshot by default"
    );
    let st1_bytes = serde_json::to_string(&st1).unwrap().len();
    let st2_bytes = serde_json::to_string(&st2).unwrap().len();
    assert!(
        st2_bytes < st1_bytes,
        "diff state ({st2_bytes} B) should be smaller than compact full state ({st1_bytes} B)"
    );

    let st3 = service
        .execute_command(
            "state",
            &json!({"tab_id": tab_id, "include_snapshot": true}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(st3["is_diff"], true);
    assert!(st3.get("snapshot").is_some());

    // BUG-05: Visible tab drag uses cdp_input; hidden tab drag uses DOM fallback with visibility_state="hidden".
    state.lock().force_hidden_visibility = false;
    let vis_drag = service
        .execute_command(
            "drag",
            &json!({"tab_id": tab_id, "from_x": 10.0, "from_y": 20.0, "to_x": 100.0, "to_y": 120.0, "steps": 2, "duration_ms": 0}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(vis_drag["dragged"]["method"], "cdp_input");
    assert!(vis_drag.get("warning").is_none());
    assert!(vis_drag["dragged"].get("native_drag").is_none());
    assert!(vis_drag["dragged"].get("visibility_state").is_none());

    state.lock().force_hidden_visibility = true;
    state.lock().cdp_log.clear();
    let hid_drag = service
        .execute_command(
            "drag",
            &json!({"tab_id": tab_id, "from_selector": "#src", "to_selector": "#dst", "steps": 2, "duration_ms": 0}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(hid_drag["dragged"]["method"], "dom_fallback");
    assert_eq!(hid_drag["dragged"]["visibility_state"], "hidden");
    assert_eq!(hid_drag["status"], "partial");
    assert_eq!(hid_drag["dragged"]["native_drag"], "unsupported");
    assert!(hid_drag["warning"].as_str().unwrap().contains("activating"));
    assert!(
        !state
            .lock()
            .cdp_log
            .iter()
            .any(|(_, m, _)| m == "Input.dispatchMouseEvent"),
        "hidden tab drag must not send stalling Input.dispatchMouseEvent"
    );

    // Hidden drag failure surfaces descriptive error when source/target not found.
    state.lock().force_dom_drag_not_found = true;
    let drag_err = service
        .execute_command(
            "drag",
            &json!({"tab_id": tab_id, "from_x": 1.0, "from_y": 2.0, "to_x": 3.0, "to_y": 4.0}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert!(drag_err.to_string().contains("DOM drag fallback failed"));
    state.lock().force_dom_drag_not_found = false;
    state.lock().force_hidden_visibility = false;

    stop.store(true, Ordering::SeqCst);
    ext_thread.join().unwrap();
    drop(in_tx);
    host_task.await.unwrap().unwrap();
}

#[tokio::test]
async fn bug06_downloads_persists_configured_dir_and_surfaces_extension_fallback_diagnostics() {
    let dir = tempdir().unwrap();
    let custom_dl = dir.path().join("custom_dl");
    let fallback_dl = dir.path().join("default_dl");
    std::fs::create_dir_all(&custom_dl).unwrap();
    std::fs::create_dir_all(&fallback_dl).unwrap();
    std::fs::write(fallback_dl.join("report.csv"), b"a,b\n1,2\n").unwrap();

    let (state, in_tx, stop, host_task, ext_thread) = spawn_strict_codex_host(dir.path()).await;
    let service = BrowserService::new(AbortSwitch::new());
    let cfg = AutomationConfig::default();

    let opened = service
        .execute_command(
            "open_tab",
            &json!({"url": "https://example.com/dl"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    let tab_id = opened["id"].as_str().unwrap().to_string();

    // Trigger navigate so mock pushes Browser.downloadWillBegin + downloadProgress for report.csv.
    service
        .execute_command(
            "navigate",
            &json!({"tab_id": tab_id, "url": "https://www.google.com/"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();

    // Case 1: Both Browser.setDownloadBehavior and Page.setDownloadBehavior fail -> warning + fallback dir!
    {
        let _guard = ENV_LOCK.lock().await;
        let prev = std::env::var_os("BIFROST_BROWSER_DEFAULT_DOWNLOAD_DIR");
        std::env::set_var(
            "BIFROST_BROWSER_DEFAULT_DOWNLOAD_DIR",
            fallback_dl.display().to_string(),
        );

        // Case 0: Unconfigured `downloads` (no `download_dir`) auto-detects default download dir!
        let dl0 = service
            .execute_command(
                "downloads",
                &json!({"tab_id": tab_id}),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(dl0["download_dir"], fallback_dl.display().to_string());
        assert_eq!(dl0["download_dir_applied"], true);
        assert_eq!(dl0["downloads"][0]["exists"], true);

        state.lock().force_page_download_behavior_error = true;
        let dl1 = service
            .execute_command(
                "downloads",
                &json!({"tab_id": tab_id, "download_dir": custom_dl.display().to_string()}),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(dl1["download_dir"], custom_dl.display().to_string());
        assert_eq!(dl1["download_dir_applied"], false);
        assert_eq!(
            dl1["download_dir_effective"],
            fallback_dl.display().to_string()
        );
        assert!(dl1["warning"]
            .as_str()
            .unwrap()
            .contains("could not be applied"));
        assert_eq!(dl1["downloads"][0]["exists"], true);
        assert_eq!(
            dl1["downloads"][0]["local_path"],
            fallback_dl.join("report.csv").display().to_string()
        );
        assert_eq!(dl1["downloads"][0]["bytes"], 8);

        // Subsequent call WITHOUT --download-dir retains configured download_dir & diagnostics!
        let dl2 = service
            .execute_command(
                "downloads",
                &json!({"tab_id": tab_id, "wait_ms": 10}),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(dl2["download_dir"], custom_dl.display().to_string());
        assert_eq!(dl2["download_dir_applied"], false);
        assert_eq!(
            dl2["download_dir_effective"],
            fallback_dl.display().to_string()
        );
        assert_eq!(dl2["downloads"][0]["exists"], true);

        // Case 2: Page.setDownloadBehavior succeeds silently in extension mode, but browser actually
        // wrote report.csv to default_dl -> auto-detected fallback + warning!
        state.lock().force_page_download_behavior_error = false;
        let dl3 = service
            .execute_command(
                "downloads",
                &json!({"tab_id": tab_id, "download_dir": custom_dl.display().to_string()}),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(dl3["download_dir_applied"], false);
        assert_eq!(
            dl3["download_dir_effective"],
            fallback_dl.display().to_string()
        );
        assert!(dl3["warning"]
            .as_str()
            .unwrap()
            .contains("not honored by the browser extension debugger"));
        assert_eq!(dl3["downloads"][0]["exists"], true);

        // Case 3: File actually lands in custom_dl -> download_dir_applied == true and no warning!
        std::fs::write(custom_dl.join("report.csv"), b"custom-data").unwrap();
        let dl4 = service
            .execute_command(
                "downloads",
                &json!({"tab_id": tab_id, "download_dir": custom_dl.display().to_string()}),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(dl4["download_dir_applied"], true);
        assert_eq!(
            dl4["download_dir_effective"],
            custom_dl.display().to_string()
        );
        assert!(dl4.get("warning").is_none());
        assert_eq!(dl4["downloads"][0]["exists"], true);
        assert_eq!(dl4["downloads"][0]["bytes"], 11);

        match prev {
            Some(v) => std::env::set_var("BIFROST_BROWSER_DEFAULT_DOWNLOAD_DIR", v),
            None => std::env::remove_var("BIFROST_BROWSER_DEFAULT_DOWNLOAD_DIR"),
        }
    }

    stop.store(true, Ordering::SeqCst);
    ext_thread.join().unwrap();
    drop(in_tx);
    host_task.await.unwrap().unwrap();
}

#[test]
fn bug07_and_bug05_dom_js_pierces_shadow_dom_and_same_origin_iframes_and_dispatches_drag() {
    let rt = QjsRuntime::new().unwrap();
    let ctx = QjsContext::full(&rt).unwrap();

    let script = format!(
        r#"
        (() => {{
          {DEEP_QUERY_SELECTOR_JS}
          {VIEWPORT_RECT_DEEP_JS}
          {DEEP_ELEMENT_FROM_POINT_JS}
          const runDrag = {DOM_DRAG_FALLBACK_JS};

          // Build a minimal DOM tree:
          // top document ->
          //   1) cross-origin iframe (contentDocument getter throws SecurityError)
          //   2) shadow host -> shadowRoot -> #shadow-btn
          //   3) same-origin outer iframe (rect left=100, top=50, border=2, padding=3) ->
          //        inner iframe (rect left=20, top=10, border=1, padding=4) ->
          //          #deep-iframe-btn (rect left=15, top=25, width=40, height=20)
          const topWin = {{}};
          globalThis.window = topWin;
          topWin.getComputedStyle = (el) => el._style || {{}};

          const events = [];
          function mkEventCtor(name) {{
            return function(type, init) {{
              this.type = type;
              this.kind = name;
              this.dataTransfer = init && init.dataTransfer ? init.dataTransfer : null;
              this.clientX = init && init.clientX;
              this.clientY = init && init.clientY;
            }};
          }}
          globalThis.Event = mkEventCtor('Event');
          globalThis.MouseEvent = mkEventCtor('MouseEvent');
          globalThis.PointerEvent = mkEventCtor('PointerEvent');
          globalThis.DragEvent = mkEventCtor('DragEvent');
          globalThis.DataTransfer = function() {{ this.store = {{}}; }};

          const deepBtn = {{
            id: 'deep-iframe-btn',
            tagName: 'BUTTON',
            getBoundingClientRect: () => ({{ left: 15, top: 25, width: 40, height: 20 }}),
            scrollIntoView: () => {{}},
          }};
          const innerDoc = {{
            querySelector: (sel) => sel === '#deep-iframe-btn' ? deepBtn : null,
            querySelectorAll: () => [deepBtn],
            elementFromPoint: (x, y) => ({{ _tag: 'hit-inner', id: 'deep-iframe-btn', x, y }}),
          }};
          const innerWin = {{ getComputedStyle: (el) => el._style || {{}} }};
          innerDoc.defaultView = innerWin;
          deepBtn.ownerDocument = innerDoc;

          const innerIframe = {{
            tagName: 'IFRAME',
            contentDocument: innerDoc,
            _style: {{ borderLeftWidth: '1px', borderTopWidth: '1px', paddingLeft: '4px', paddingTop: '4px' }},
            getBoundingClientRect: () => ({{ left: 20, top: 10, width: 200, height: 100 }}),
            scrollIntoView: () => {{}},
          }};
          innerWin.frameElement = innerIframe;

          const outerDoc = {{
            querySelector: () => null,
            querySelectorAll: () => [innerIframe],
            elementFromPoint: () => innerIframe,
          }};
          const outerWin = {{ parent: topWin, getComputedStyle: (el) => el._style || {{}} }};
          outerDoc.defaultView = outerWin;
          innerIframe.ownerDocument = outerDoc;
          innerWin.parent = outerWin;

          const outerIframe = {{
            tagName: 'IFRAME',
            contentDocument: outerDoc,
            _style: {{ borderLeftWidth: '2px', borderTopWidth: '2px', paddingLeft: '3px', paddingTop: '3px' }},
            getBoundingClientRect: () => ({{ left: 100, top: 50, width: 400, height: 300 }}),
            scrollIntoView: () => {{}},
          }};
          outerWin.frameElement = outerIframe;

          const crossOriginIframe = {{ tagName: 'IFRAME' }};
          Object.defineProperty(crossOriginIframe, 'contentDocument', {{
            get() {{ throw new Error('SecurityError: blocked cross-origin frame'); }}
          }});

          const shadowBtn = {{ id: 'shadow-btn', tagName: 'BUTTON' }};
          const shadowRoot = {{
            querySelector: (sel) => sel === '#shadow-btn' ? shadowBtn : null,
            querySelectorAll: () => [shadowBtn],
            elementFromPoint: () => shadowBtn,
          }};
          const shadowHost = {{ tagName: 'DIV', shadowRoot }};

          const dragSrc = {{
            id: 'src',
            tagName: 'DIV',
            draggable: true,
            dispatchEvent: (ev) => events.push('src:' + ev.type + ':' + Boolean(ev.dataTransfer)),
          }};
          const dragDst = {{
            id: 'dst',
            tagName: 'DIV',
            dispatchEvent: (ev) => events.push('dst:' + ev.type + ':' + Boolean(ev.dataTransfer)),
          }};

          const topDoc = {{
            defaultView: topWin,
            body: dragDst,
            querySelector: (sel) => sel === '#src' ? dragSrc : sel === '#dst' ? dragDst : null,
            querySelectorAll: () => [crossOriginIframe, shadowHost, outerIframe, dragSrc, dragDst],
            elementFromPoint: (x, y) => x >= 100 ? outerIframe : shadowHost,
          }};
          outerIframe.ownerDocument = topDoc;
          dragSrc.ownerDocument = topDoc;
          dragDst.ownerDocument = topDoc;
          globalThis.document = topDoc;

          const foundShadow = querySelectorDeep(document, '#shadow-btn');
          const foundIframe = querySelectorDeep(document, '#deep-iframe-btn');
          const missing = querySelectorDeep(document, '#does-not-exist');
          scrollElementIntoViewDeep(foundIframe);
          const rect = getViewportRectDeep(foundIframe);
          const hitIframe = deepElementFromPoint(document, 150, 90);
          const hitShadow = deepElementFromPoint(document, 10, 10);
          const dragRes = runDrag(querySelectorDeep(document,'#src'), querySelectorDeep(document,'#dst'), 10, 20, 80, 90);

          return JSON.stringify({{
            foundShadowId: foundShadow && foundShadow.id,
            foundIframeId: foundIframe && foundIframe.id,
            missingIsNull: missing === null,
            rect,
            hitIframeId: hitIframe && hitIframe.el && hitIframe.el.id,
            hitIframeLocal: hitIframe && {{ x: hitIframe.x, y: hitIframe.y }},
            hitShadowId: hitShadow && hitShadow.el && hitShadow.el.id,
            dragRes,
            events,
          }});
        }})()
        "#
    );

    let out_str: String = ctx.with(|c| c.eval(script)).expect("QuickJS eval");
    let out: Value = serde_json::from_str(&out_str).unwrap();

    assert_eq!(out["foundShadowId"], "shadow-btn");
    assert_eq!(out["foundIframeId"], "deep-iframe-btn");
    assert_eq!(out["missingIsNull"], true);
    // Expected accumulated left = 15 + (20 + 1 + 4) + (100 + 2 + 3) = 145
    // Expected accumulated top  = 25 + (10 + 1 + 4) + (50 + 2 + 3)  = 95
    assert_eq!(out["rect"]["left"], 145.0);
    assert_eq!(out["rect"]["top"], 95.0);
    assert_eq!(out["rect"]["width"], 40.0);
    assert_eq!(out["rect"]["height"], 20.0);

    // deepElementFromPoint pierced both iframes: 150 - 105 - 25 = 20, 90 - 55 - 15 = 20
    assert_eq!(out["hitIframeId"], "deep-iframe-btn");
    assert_eq!(out["hitIframeLocal"]["x"], 20.0);
    assert_eq!(out["hitIframeLocal"]["y"], 20.0);
    assert_eq!(out["hitShadowId"], "shadow-btn");

    // DOM_DRAG_FALLBACK_JS dispatched full pointer + mouse + HTML5 DnD sequence with DataTransfer!
    assert_eq!(out["dragRes"]["ok"], true);
    assert_eq!(out["dragRes"]["draggable"], true);
    let evs: Vec<&str> = out["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        evs,
        vec![
            "src:pointerdown:false",
            "src:mousedown:false",
            "src:dragstart:true",
            "src:pointermove:false",
            "src:mousemove:false",
            "dst:pointermove:false",
            "dst:mousemove:false",
            "dst:dragenter:true",
            "dst:dragover:true",
            "dst:drop:true",
            "src:dragend:true",
            "dst:pointerup:false",
            "dst:mouseup:false",
        ]
    );
}

#[tokio::test]
async fn bug10_bug11_bug12_bug14_oopif_live_offset_ws_scroll_fallback_force_dom_click_and_batch_endpoint_propagation(
) {
    use futures_util::{SinkExt, StreamExt};
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message;

    let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_addr = http_listener.local_addr().unwrap();
    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_addr = ws_listener.local_addr().unwrap();
    let ws_url = format!("ws://127.0.0.1:{}/devtools/page/t-torture", ws_addr.port());
    let dom_scroll_calls = Arc::new(AtomicUsize::new(0));
    let dom_click_calls = Arc::new(AtomicUsize::new(0));
    let mouse_clicks = Arc::new(parking_lot::Mutex::new(Vec::<(f64, f64)>::new()));
    let sc_c = Arc::clone(&dom_scroll_calls);
    let dc_c = Arc::clone(&dom_click_calls);
    let mc_c = Arc::clone(&mouse_clicks);

    tokio::spawn(async move {
        while let Ok((stream, _)) = ws_listener.accept().await {
            let sc = Arc::clone(&sc_c);
            let dc = Arc::clone(&dc_c);
            let mc = Arc::clone(&mc_c);
            tokio::spawn(async move {
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                while let Some(Ok(Message::Text(txt))) = ws.next().await {
                    let req: Value = serde_json::from_str(&txt).unwrap();
                    let id = req["id"].as_u64().unwrap();
                    let method = req["method"].as_str().unwrap();
                    let sid = req.get("sessionId").and_then(Value::as_str);
                    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                    let result = match method {
                        "Page.getFrameTree" => json!({
                            "frameTree": { "frame": { "id": "main" }, "childFrames": [] }
                        }),
                        "Accessibility.getFullAXTree" if sid == Some("oopif-sid-1") => json!({
                            "nodes": [{
                                "nodeId": "o1",
                                "backendDOMNodeId": 901,
                                "role": { "value": "button" },
                                "name": { "value": "OOPIF Go" }
                            }]
                        }),
                        "Accessibility.getFullAXTree" => json!({
                            "nodes": [
                                { "nodeId": "1", "role": { "value": "RootWebArea" }, "name": { "value": "Main" }, "childIds": ["2"] },
                                { "nodeId": "2", "backendDOMNodeId": 101, "role": { "value": "button" }, "name": { "value": "Main Btn" } }
                            ]
                        }),
                        "Target.getTargets" => json!({
                            "targetInfos": [{ "targetId": "oopif-target-1", "type": "iframe" }]
                        }),
                        "Target.attachToTarget" => json!({ "sessionId": "oopif-sid-1" }),
                        "DOM.getFrameOwner" => json!({ "backendNodeId": 500 }),
                        "DOM.resolveNode" => {
                            let bid = params
                                .get("backendNodeId")
                                .and_then(Value::as_i64)
                                .unwrap_or(0);
                            json!({ "object": { "objectId": format!("obj-{bid}") } })
                        }
                        "Runtime.callFunctionOn" => {
                            let fn_decl = params
                                .get("functionDeclaration")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            if fn_decl.contains("oopif_x") {
                                json!({ "result": { "value": { "oopif_x": 120.0, "oopif_y": 240.0 } } })
                            } else if fn_decl.contains("center_x") {
                                json!({ "result": { "value": { "center_x": 30.0, "center_y": 15.0 } } })
                            } else if fn_decl.contains("elementFromPoint") {
                                json!({ "result": { "value": { "ok": true, "ready": true, "found": true, "occluded": false, "x": 30.0, "y": 15.0 } } })
                            } else {
                                json!({ "result": { "value": { "found": true, "tag": "button" } } })
                            }
                        }
                        "Input.dispatchMouseEvent" => {
                            if params.get("type").and_then(Value::as_str) == Some("mousePressed") {
                                mc.lock().push((
                                    params["x"].as_f64().unwrap_or(0.0),
                                    params["y"].as_f64().unwrap_or(0.0),
                                ));
                            }
                            json!({})
                        }
                        "Runtime.evaluate" => {
                            let expr = params
                                .get("expression")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            if expr.contains("scroll_pos_x") {
                                // Simulate headless Chrome mouseWheel leaving scroll position unchanged at (0, 0).
                                json!({ "result": { "value": { "scroll_pos_x": 0.0, "scroll_pos_y": 0.0 } } })
                            } else if expr.contains("scrollBy") {
                                sc.fetch_add(1, Ordering::SeqCst);
                                json!({ "result": { "value": true } })
                            } else if expr.contains("pointerdown") && expr.contains("mousedown") {
                                dc.fetch_add(1, Ordering::SeqCst);
                                json!({ "result": { "value": { "found": true, "tag": "button" } } })
                            } else if expr.contains("getBoundingClientRect")
                                && expr.contains("scrollIntoView")
                            {
                                json!({ "result": { "value": { "x": 80.0, "y": 90.0, "width": 60.0, "height": 20.0 } } })
                            } else if expr == "document.visibilityState" {
                                json!({ "result": { "value": "visible" } })
                            } else {
                                json!({ "result": { "value": 99 } })
                            }
                        }
                        _ => json!({}),
                    };
                    let _ = ws
                        .send(Message::Text(
                            json!({ "id": id, "result": result }).to_string().into(),
                        ))
                        .await;
                }
            });
        }
    });

    tokio::spawn(async move {
        while let Ok((mut sock, _)) = http_listener.accept().await {
            let ws_url = ws_url.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/");
                let body = if path.starts_with("/json/version") {
                    json!({ "Browser": "MockChrome/135", "webSocketDebuggerUrl": ws_url })
                        .to_string()
                } else {
                    json!([{ "id": "t-torture", "type": "page", "title": "Main", "url": "http://127.0.0.1/", "webSocketDebuggerUrl": ws_url }]).to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let endpoint = format!("http://127.0.0.1:{}", http_addr.port());
    let dir = tempdir().unwrap();
    let cfg = AutomationConfig::default(); // NOTE: cdp_endpoint intentionally None!
    let service = BrowserService::new(AbortSwitch::new());

    // BUG-10: Capture state with OOPIF, then click OOPIF button -> live offset (120, 240) + center (30, 15) = (150, 255)!
    let st = service
        .execute_command(
            "state",
            &json!({ "endpoint": endpoint, "tab_id": "t-torture", "include_snapshot": true }),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    let oopif_idx = st["snapshot"]["elements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "OOPIF Go")
        .unwrap()["index"]
        .as_u64()
        .unwrap();
    let oopif_click = service
        .execute_command(
            "click",
            &json!({ "endpoint": endpoint, "tab_id": "t-torture", "element_index": oopif_idx }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(oopif_click["clicked"]["x"], 150.0);
    assert_eq!(oopif_click["clicked"]["y"], 255.0);
    assert_eq!(*mouse_clicks.lock(), vec![(150.0, 255.0)]);

    // BUG-12: click --force on selector dispatches DOM_CLICK_ELEMENT_JS directly (`dom_force`)!
    let forced = service
        .execute_command(
            "click",
            &json!({ "endpoint": endpoint, "tab_id": "t-torture", "selector": "#covered", "force": true }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(forced["clicked"]["method"], "dom_force");
    assert_eq!(dom_click_calls.load(Ordering::SeqCst), 1);

    // BUG-11: Direct CDP scroll triggers DOM scrollBy fallback when headless mouseWheel leaves position unchanged!
    service
        .execute_command(
            "scroll",
            &json!({ "endpoint": endpoint, "tab_id": "t-torture", "selector": "#box", "direction": "down", "amount": 200 }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(dom_scroll_calls.load(Ordering::SeqCst), 1);

    // BUG-14: batch propagates top-level `endpoint` and `tab_id` into sub-steps automatically!
    let batch = service
        .execute_command(
            "batch",
            &json!({
                "endpoint": endpoint,
                "tab_id": "t-torture",
                "steps": [
                    { "command": "eval", "args": { "expression": "1+1" } },
                    { "command": "eval", "args": { "expression": "2+2" } }
                ]
            }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(batch["ok"], true);
    assert_eq!(batch["completed"], 2);
    assert_eq!(batch["stopped_on_error"], false);
}
