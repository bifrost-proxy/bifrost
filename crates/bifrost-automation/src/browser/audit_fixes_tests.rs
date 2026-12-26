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
    assert!(st1.get("snapshot").is_some());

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
        st2_bytes < st1_bytes / 2,
        "diff state ({st2_bytes} B) should be substantially smaller than full state ({st1_bytes} B)"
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
          const dragRes = runDrag('#src', '#dst', 10, 20, 80, 90);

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
