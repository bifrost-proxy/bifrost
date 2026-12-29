use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio::net::TcpListener;
use tokio_tungstenite::{accept_async, tungstenite::Message};

use crate::browser::cdp_actions::AxCaptureOptions;
use crate::browser::cdp_ax::{
    is_masked_password_value, parse_cdp_ax_nodes_with_password_ids, parse_dom_snapshot_bounds,
    PASSWORD_FIELD_REDACTED,
};
use crate::browser::extension_launcher::{
    is_known_version_manager_binary, is_valid_bifrost_version_output,
};
use crate::browser::{is_crash_recovery_operation, BrowserService};
use crate::computer::coverage_tests::CovMockBackend;
use crate::computer::helper_protocol::{
    find_installed_cua_helper_app_in, install_cua_helper_app, is_helper_version_stale,
    parse_helper_bundle_short_version_from_plist, parse_helper_semver,
    probe_cua_helper_status_with_path, read_helper_bundle_protocol_version,
    read_helper_bundle_short_version, refresh_cua_helper_after_upgrade,
    refresh_cua_helper_after_upgrade_with_version, render_helper_info_plist,
    CuaHelperUpgradeAction, CUA_HELPER_APP_NAME, CUA_HELPER_EXECUTABLE_NAME,
    CUA_HELPER_PROTOCOL_VERSION, CUA_HELPER_PROTOCOL_VERSION_PLIST_KEY,
};
use crate::computer::macos_capture::is_window_blocked;
use crate::computer::macos_privacy::{
    argv_indicates_private_browser_mode, ax_chrome_node_indicates_private_browser,
    ax_window_tree_indicates_private_browser, detect_private_browser_windows_with_probes,
    is_private_browser_chrome_label, parse_macos_procargs2, should_skip_ax_privacy_subtree,
    AxPrivacyNodeAttrs,
};
use crate::computer::{ComputerService, WindowSummary};
use crate::config::{AutomationConfig, BrowserUseConfig, ComputerUseConfig};
use crate::policy::{
    enforce_window_privacy_policy_with_hint, is_private_browser_window_with_hint, AbortSwitch,
    AutomationScope,
};

fn mk_win(
    id: u64,
    app: &str,
    bundle_id: Option<&str>,
    pid: u32,
    title: &str,
    is_private_browser: Option<bool>,
) -> WindowSummary {
    WindowSummary {
        id,
        app: app.to_string(),
        bundle_id: bundle_id.map(str::to_string),
        pid,
        title: title.to_string(),
        x: 0.0,
        y: 0.0,
        width: 1200.0,
        height: 800.0,
        minimized: None,
        is_private_browser,
    }
}

// =========================================================================
// F1 (BIF-REC-011): Crashed tab fast-fail vs in-place recovery
// =========================================================================

#[tokio::test]
async fn f1_crashed_tab_fails_fast_on_non_recovery_and_recovers_in_place() {
    assert!(is_crash_recovery_operation("reload", &json!({})));
    assert!(is_crash_recovery_operation(
        "navigate",
        &json!({ "url": "http://127.0.0.1/" })
    ));
    assert!(is_crash_recovery_operation(
        "cdp",
        &json!({ "method": "Page.reload" })
    ));
    assert!(is_crash_recovery_operation(
        "cdp",
        &json!({ "method": "Page.navigate", "params": { "url": "http://127.0.0.1/" } })
    ));
    assert!(!is_crash_recovery_operation("state", &json!({})));
    assert!(!is_crash_recovery_operation("eval", &json!({})));
    assert!(!is_crash_recovery_operation(
        "cdp",
        &json!({ "method": "Runtime.evaluate" })
    ));

    let crashed = Arc::new(AtomicBool::new(true));
    let target_closed = Arc::new(AtomicBool::new(false));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let crashed_srv = crashed.clone();
    let closed_srv = target_closed.clone();

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let crashed = crashed_srv.clone();
            let closed = closed_srv.clone();
            tokio::spawn(async move {
                let Ok(mut ws) = accept_async(stream).await else {
                    return;
                };
                while let Some(Ok(Message::Text(txt))) = ws.next().await {
                    let Ok(req) = serde_json::from_str::<Value>(&txt) else {
                        continue;
                    };
                    let id = req["id"].as_u64().unwrap_or(0);
                    let method = req["method"].as_str().unwrap_or("");
                    let sid = req.get("sessionId").and_then(Value::as_str);

                    let emit_event = |ev_method: &str, params: Value| {
                        let mut frame = json!({ "method": ev_method, "params": params });
                        if let Some(s) = sid {
                            frame["sessionId"] = json!(s);
                        }
                        frame.to_string()
                    };

                    if closed.load(Ordering::SeqCst)
                        && matches!(method, "Inspector.enable" | "Page.enable")
                    {
                        let _ = ws
                            .send(Message::Text(
                                emit_event(
                                    "Inspector.detached",
                                    json!({ "reason": "target_closed" }),
                                )
                                .into(),
                            ))
                            .await;
                        continue;
                    }

                    match method {
                        "Target.getTargets" => {
                            let _ = ws
                                .send(Message::Text(
                                    json!({
                                        "id": id,
                                        "result": {
                                            "targetInfos": [{
                                                "targetId": "tab-f1",
                                                "type": "page",
                                                "title": "F1 Page",
                                                "url": "http://127.0.0.1/f1"
                                            }]
                                        }
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                        }
                        "Target.attachToTarget" => {
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "id": id, "result": { "sessionId": "sid-f1" } })
                                        .to_string()
                                        .into(),
                                ))
                                .await;
                        }
                        "Inspector.enable" => {
                            if crashed.load(Ordering::SeqCst) {
                                let _ = ws
                                    .send(Message::Text(
                                        emit_event(
                                            "Inspector.targetCrashed",
                                            json!({ "status": "crashed", "errorCode": 11 }),
                                        )
                                        .into(),
                                    ))
                                    .await;
                            }
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "id": id, "result": {} }).to_string().into(),
                                ))
                                .await;
                        }
                        "Page.reload" | "Page.navigate" => {
                            let was_crashed = crashed.swap(false, Ordering::SeqCst);
                            let reply = if method == "Page.navigate" {
                                json!({ "frameId": "f1", "loaderId": "l1" })
                            } else {
                                json!({})
                            };
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "id": id, "result": reply }).to_string().into(),
                                ))
                                .await;
                            if was_crashed {
                                let _ = ws
                                    .send(Message::Text(
                                        emit_event("Inspector.targetReloadedAfterCrash", json!({}))
                                            .into(),
                                    ))
                                    .await;
                            }
                            let _ = ws
                                .send(Message::Text(
                                    emit_event("Page.domContentEventFired", json!({})).into(),
                                ))
                                .await;
                            let _ = ws
                                .send(Message::Text(
                                    emit_event("Page.loadEventFired", json!({})).into(),
                                ))
                                .await;
                        }
                        "Accessibility.getFullAXTree" => {
                            let _ = ws
                                .send(Message::Text(
                                    json!({
                                        "id": id,
                                        "result": {
                                            "nodes": [{
                                                "nodeId": "n1",
                                                "role": { "value": "heading" },
                                                "name": { "value": "Recovered PASS" }
                                            }]
                                        }
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                        }
                        "Runtime.evaluate" => {
                            let expr = req["params"]["expression"].as_str().unwrap_or("");
                            let value = if expr == "document.readyState" {
                                json!("complete")
                            } else if expr.contains("location.href") {
                                json!({
                                    "url": "http://127.0.0.1/f1",
                                    "title": "Recovered F1",
                                    "ready_state": "complete"
                                })
                            } else {
                                json!("PASS")
                            };
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "id": id, "result": { "result": { "value": value } } })
                                        .to_string()
                                        .into(),
                                ))
                                .await;
                        }
                        _ => {
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "id": id, "result": {} }).to_string().into(),
                                ))
                                .await;
                        }
                    }
                }
            });
        }
    });

    let dir = tempdir().unwrap();
    let endpoint = format!("ws://127.0.0.1:{port}/devtools/browser/f1");
    let svc = BrowserService::new(AbortSwitch::new());
    let mut cfg = AutomationConfig {
        browser_use: BrowserUseConfig {
            enabled: true,
            ..BrowserUseConfig::default()
        },
        ..AutomationConfig::default()
    };
    cfg.browser_use.allowed_origins.clear();

    // 1. Non-recovery commands on crashed tab fail fast with TARGET_CRASHED.
    let state_err = svc
        .execute_command(
            "state",
            &json!({ "endpoint": endpoint, "tab_id": "tab-f1", "include_bounds": false }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(state_err.error_code(), "TARGET_CRASHED");

    let eval_err = svc
        .execute_command(
            "eval",
            &json!({ "endpoint": endpoint, "tab_id": "tab-f1", "expression": "'PASS'" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(eval_err.error_code(), "TARGET_CRASHED");

    let raw_non_recovery_err = svc
        .execute_command(
            "cdp",
            &json!({
                "endpoint": endpoint,
                "tab_id": "tab-f1",
                "method": "Runtime.evaluate",
                "params": { "expression": "1+1" }
            }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(raw_non_recovery_err.error_code(), "TARGET_CRASHED");

    // 2. `browser reload` recovers crashed tab in-place, then `state` and `eval` PASS.
    let reload_res = svc
        .execute_command(
            "reload",
            &json!({ "endpoint": endpoint, "tab_id": "tab-f1" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(reload_res["reloaded"], true);
    assert_eq!(reload_res["loaded"], true);

    let state_ok = svc
        .execute_command(
            "state",
            &json!({
                "endpoint": endpoint,
                "tab_id": "tab-f1",
                "include_bounds": false,
                "disable_diff": true
            }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert!(state_ok["ax_text"]
        .as_str()
        .unwrap()
        .contains("Recovered PASS"));

    let eval_ok = svc
        .execute_command(
            "eval",
            &json!({ "endpoint": endpoint, "tab_id": "tab-f1", "expression": "'PASS'" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(eval_ok["result"], "PASS");

    // 3. Crash again -> `browser navigate` recovers in-place.
    crashed.store(true, Ordering::SeqCst);
    let nav_res = svc
        .execute_command(
            "navigate",
            &json!({
                "endpoint": endpoint,
                "tab_id": "tab-f1",
                "url": "http://127.0.0.1/f1"
            }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(nav_res["result"]["loaded"], true);
    let eval_after_nav = svc
        .execute_command(
            "eval",
            &json!({ "endpoint": endpoint, "tab_id": "tab-f1", "expression": "'PASS'" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(eval_after_nav["result"], "PASS");

    // 4. Crash again -> raw `cdp Page.reload` recovers in-place.
    crashed.store(true, Ordering::SeqCst);
    svc.remove_tab_sessions(&endpoint, "tab-f1").await;
    let cdp_reload = svc
        .execute_command(
            "cdp",
            &json!({
                "endpoint": endpoint,
                "tab_id": "tab-f1",
                "method": "Page.reload",
                "params": {}
            }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(cdp_reload["method"], "Page.reload");
    let eval_after_cdp_reload = svc
        .execute_command(
            "eval",
            &json!({ "endpoint": endpoint, "tab_id": "tab-f1", "expression": "'PASS'" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(eval_after_cdp_reload["result"], "PASS");

    // 5. Crash again -> raw `cdp Page.navigate` recovers in-place; also verify healthy raw `cdp Page.navigate`.
    crashed.store(true, Ordering::SeqCst);
    svc.remove_tab_sessions(&endpoint, "tab-f1").await;
    let cdp_nav = svc
        .execute_command(
            "cdp",
            &json!({
                "endpoint": endpoint,
                "tab_id": "tab-f1",
                "method": "Page.navigate",
                "params": { "url": "http://127.0.0.1/f1" }
            }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(cdp_nav["result"]["frameId"], "f1");

    // Healthy raw `cdp Page.navigate` on already-live tab still works cleanly without crash.
    let healthy_nav = svc
        .execute_command(
            "cdp",
            &json!({
                "endpoint": endpoint,
                "tab_id": "tab-f1",
                "method": "Page.navigate",
                "params": { "url": "http://127.0.0.1/f1" }
            }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(healthy_nav["result"]["frameId"], "f1");

    // 6. Permanently closed tab (`Inspector.detached` with `target_closed`) still fails fast.
    target_closed.store(true, Ordering::SeqCst);
    svc.remove_tab_sessions(&endpoint, "tab-f1").await;
    let closed_err = svc
        .execute_command(
            "reload",
            &json!({ "endpoint": endpoint, "tab_id": "tab-f1" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(closed_err.error_code(), "TARGET_CRASHED");
}

// =========================================================================
// F2: extension_launcher mise symlink & --version stdout verification
// =========================================================================

#[test]
fn f2_extension_launcher_rejects_mise_symlink_and_non_bifrost_version_output() {
    for mgr in [
        "mise", "asdf", "rtx", "anyenv", "volta", "nodenv", "pyenv", "rbenv", "mise.exe",
    ] {
        assert!(
            is_known_version_manager_binary(std::path::Path::new(mgr)),
            "expected {mgr} to be rejected as version manager"
        );
    }
    assert!(!is_known_version_manager_binary(std::path::Path::new(
        "/Applications/Bifrost.app/Contents/Resources/resources/bin/bifrost"
    )));
    assert!(!is_known_version_manager_binary(std::path::Path::new(
        "bifrost.exe"
    )));

    // Strict --version stdout checks.
    assert!(is_valid_bifrost_version_output("bifrost 0.0.229\n"));
    assert!(is_valid_bifrost_version_output("bifrost 0.0.229-rc.1\n"));
    assert!(is_valid_bifrost_version_output("Bifrost v1.2.3\n"));
    assert!(!is_valid_bifrost_version_output("2026.9.10 macos-arm64\n"));
    assert!(!is_valid_bifrost_version_output("mise 2026.9.10\n"));
    assert!(!is_valid_bifrost_version_output(""));
    assert!(!is_valid_bifrost_version_output("   \n\t  "));
    assert!(!is_valid_bifrost_version_output("bifrost\n"));
    assert!(!is_valid_bifrost_version_output("bifrost unknown\n"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        use crate::browser::extension_launcher::{
            probe_binary_in_minimal_env, resolve_verified_host_launcher_binary_with_fallbacks,
        };

        let dir = tempdir().unwrap();

        // Reproduce eden-macmini: fake_mise outputs "2026.9.10 macos-arm64" with exit 0.
        let local_bin = dir.path().join(".local").join("bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        let fake_mise = local_bin.join("mise");
        std::fs::write(
            &fake_mise,
            "#!/bin/sh\necho \"2026.9.10 macos-arm64\"\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake_mise, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Symlink ~/.local/share/mise/shims/bifrost -> ~/.local/bin/mise
        let shim_dir = dir
            .path()
            .join(".local")
            .join("share")
            .join("mise")
            .join("shims");
        std::fs::create_dir_all(&shim_dir).unwrap();
        let mise_shim = shim_dir.join("bifrost");
        std::os::unix::fs::symlink(&fake_mise, &mise_shim).unwrap();

        // Real bifrost binary outputting "bifrost 0.0.229"
        let app_bin_dir = dir.path().join("app-bin");
        std::fs::create_dir_all(&app_bin_dir).unwrap();
        let real_bifrost = app_bin_dir.join("bifrost");
        std::fs::write(
            &real_bifrost,
            "#!/bin/sh\necho \"bifrost 0.0.229\"\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&real_bifrost, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert!(!probe_binary_in_minimal_env(&fake_mise));
        assert!(!probe_binary_in_minimal_env(&mise_shim));
        assert!(probe_binary_in_minimal_env(&real_bifrost));

        // Must skip mise_shim without canonicalizing it to fake_mise, and select real_bifrost.
        let resolved = resolve_verified_host_launcher_binary_with_fallbacks(
            &mise_shim,
            None,
            &[fake_mise.clone(), real_bifrost.clone()],
        )
        .unwrap();
        assert_eq!(resolved, std::fs::canonicalize(&real_bifrost).unwrap());
        assert_ne!(resolved, std::fs::canonicalize(&fake_mise).unwrap());

        // Even a non-shim symlink pointing to fake_mise is rejected.
        let direct_link = dir.path().join("direct-bifrost");
        std::os::unix::fs::symlink(&fake_mise, &direct_link).unwrap();
        assert!(!probe_binary_in_minimal_env(&direct_link));
        let resolved_from_link = resolve_verified_host_launcher_binary_with_fallbacks(
            &direct_link,
            None,
            std::slice::from_ref(&real_bifrost),
        )
        .unwrap();
        assert_eq!(
            resolved_from_link,
            std::fs::canonicalize(&real_bifrost).unwrap()
        );

        // An executable named `bifrost` that prints non-bifrost version output must fail probe.
        let impostor = dir.path().join("impostor-bifrost");
        std::fs::write(
            &impostor,
            "#!/bin/sh\necho \"2026.9.10 macos-arm64\"\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&impostor, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!probe_binary_in_minimal_env(&impostor));
        assert!(
            resolve_verified_host_launcher_binary_with_fallbacks(&impostor, None, &[]).is_err()
        );

        // Existing launcher pointing to fake_mise must NOT be considered a working launcher.
        let bad_existing = format!(
            "#!/bin/sh\nexec \"{}\" remote browser-host\n",
            fake_mise.display()
        );
        let non_exec = dir.path().join("placeholder-bifrost");
        assert_eq!(
            resolve_verified_host_launcher_binary_with_fallbacks(
                &non_exec,
                Some(&bad_existing),
                &[]
            )
            .unwrap(),
            non_exec
        );
    }
}

// =========================================================================
// F3 (BIF-SEC-012): BUA password redaction & CUA navigated incognito block
// =========================================================================

#[test]
fn f3a_bua_redacts_password_inputs_without_protected_ax_property() {
    assert!(is_masked_password_value("•••••••••••••••••••"));
    assert!(is_masked_password_value("●●●●"));
    assert!(is_masked_password_value("∗∗∗"));
    assert!(is_masked_password_value("•"));
    assert!(!is_masked_password_value(""));
    assert!(!is_masked_password_value("hello"));
    assert!(!is_masked_password_value("• bullet item"));
    assert!(!is_masked_password_value("***"));

    // DOMSnapshot extraction finds `<input type="password">` backendNodeId and ignores text inputs.
    let dom_snap = json!({
        "strings": ["", "frame-main", "INPUT", "type", "password", "text", "DIV"],
        "documents": [{
            "frameId": 1,
            "scrollOffsetX": 0,
            "scrollOffsetY": 0,
            "nodes": {
                "nodeName": [2, 2, 6],
                "backendNodeId": [101, 102, 103],
                "attributes": [[3, 4], [3, 5], []]
            },
            "layout": {
                "nodeIndex": [0, 1],
                "bounds": [[10, 20, 200, 30], [10, 60, 200, 30]]
            }
        }]
    });
    let parsed_snap = parse_dom_snapshot_bounds(&dom_snap).unwrap();
    assert!(parsed_snap.password_backend_ids.contains(&101));
    assert!(!parsed_snap.password_backend_ids.contains(&102));
    assert!(!parsed_snap.password_backend_ids.contains(&103));

    // Chromium/Edge 159 AX nodes: role="textbox", value="•••••••••••••••••••", NO protected/inputType.
    let ax_nodes = vec![
        json!({
            "nodeId": "pw-dom",
            "backendDOMNodeId": 101,
            "role": { "value": "textbox" },
            "name": { "value": "Password (DOM)" },
            "value": { "value": "SuperSecretPass2029" },
            "childIds": ["pw-dom-st"]
        }),
        json!({
            "nodeId": "pw-dom-st",
            "parentId": "pw-dom",
            "role": { "value": "StaticText" },
            "name": { "value": "•••••••••••••••••••" }
        }),
        json!({
            "nodeId": "pw-bullets",
            "backendDOMNodeId": 999,
            "role": { "value": "textbox" },
            "name": { "value": "Password (Bullets Only)" },
            "value": { "value": "•••••••••••••••••••" },
            "childIds": ["pw-bullets-st"]
        }),
        json!({
            "nodeId": "pw-bullets-st",
            "parentId": "pw-bullets",
            "role": { "value": "StaticText" },
            "name": { "value": "•••••••••••••••••••" }
        }),
        json!({
            "nodeId": "normal-text",
            "backendDOMNodeId": 102,
            "role": { "value": "textbox" },
            "name": { "value": "Username" },
            "value": { "value": "alice@example.com" }
        }),
    ];

    let (elements, _) = parse_cdp_ax_nodes_with_password_ids(
        &ax_nodes,
        None,
        100,
        1,
        &parsed_snap.password_backend_ids,
    );
    assert_eq!(
        elements.len(),
        3,
        "bullet StaticText children must be suppressed"
    );
    assert_eq!(elements[0].value.as_deref(), Some(PASSWORD_FIELD_REDACTED));
    assert_eq!(elements[1].value.as_deref(), Some(PASSWORD_FIELD_REDACTED));
    assert_eq!(elements[2].value.as_deref(), Some("alice@example.com"));

    // Even without DOMSnapshot password_backend_ids (include_bounds=false), bullet mask still redacts.
    let (elements_no_dom, _) =
        parse_cdp_ax_nodes_with_password_ids(&ax_nodes, None, 100, 1, &HashSet::new());
    let bullet_el = elements_no_dom
        .iter()
        .find(|e| e.name.as_deref() == Some("Password (Bullets Only)"))
        .unwrap();
    assert_eq!(bullet_el.value.as_deref(), Some(PASSWORD_FIELD_REDACTED));
    assert!(
        !elements_no_dom
            .iter()
            .any(|e| e.name.as_deref() == Some("•••••••••••••••••••")
                && e.role == "StaticText"
                && e.index > bullet_el.index),
        "bullet StaticText child under masked textbox must be suppressed"
    );
}

#[tokio::test]
async fn f3a_bua_state_end_to_end_mock_cdp_redacts_password_with_and_without_bounds() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let Ok(mut ws) = accept_async(stream).await else {
                    return;
                };
                while let Some(Ok(Message::Text(txt))) = ws.next().await {
                    let Ok(req) = serde_json::from_str::<Value>(&txt) else {
                        continue;
                    };
                    let id = req["id"].as_u64().unwrap_or(0);
                    let method = req["method"].as_str().unwrap_or("");
                    let result = match method {
                        "Target.getTargets" => json!({
                            "targetInfos": [{
                                "targetId": "tab-pw",
                                "type": "page",
                                "title": "Login",
                                "url": "http://127.0.0.1/login"
                            }]
                        }),
                        "Target.attachToTarget" => json!({ "sessionId": "sid-pw" }),
                        "Accessibility.getFullAXTree" => json!({
                            "nodes": [
                                {
                                    "nodeId": "1",
                                    "backendDOMNodeId": 501,
                                    "role": { "value": "textbox" },
                                    "name": { "value": "Password" },
                                    "value": { "value": "•••••••••••••••••••" }
                                },
                                {
                                    "nodeId": "2",
                                    "backendDOMNodeId": 502,
                                    "role": { "value": "textbox" },
                                    "name": { "value": "Email" },
                                    "value": { "value": "user@example.com" }
                                }
                            ]
                        }),
                        "DOMSnapshot.captureSnapshot" => json!({
                            "strings": ["", "f-main", "INPUT", "type", "password", "text"],
                            "documents": [{
                                "frameId": 1,
                                "scrollOffsetX": 0,
                                "scrollOffsetY": 0,
                                "nodes": {
                                    "nodeName": [2, 2],
                                    "backendNodeId": [501, 502],
                                    "attributes": [[3, 4], [3, 5]]
                                },
                                "layout": {
                                    "nodeIndex": [0, 1],
                                    "bounds": [[10, 10, 180, 28], [10, 50, 180, 28]]
                                }
                            }]
                        }),
                        "Page.getFrameTree" => {
                            json!({ "frameTree": { "frame": { "id": "f-main" } } })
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

    let dir = tempdir().unwrap();
    let endpoint = format!("ws://127.0.0.1:{port}/devtools/browser/pw");
    let svc = BrowserService::new(AbortSwitch::new());
    let mut cfg = AutomationConfig {
        browser_use: BrowserUseConfig {
            enabled: true,
            ..BrowserUseConfig::default()
        },
        ..AutomationConfig::default()
    };
    cfg.browser_use.allowed_origins.clear();

    for include_bounds in [true, false] {
        let res = svc
            .execute_command(
                "state",
                &json!({
                    "endpoint": endpoint,
                    "tab_id": "tab-pw",
                    "include_bounds": include_bounds,
                    "disable_diff": true
                }),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap();
        let ax_text = res["ax_text"].as_str().unwrap();
        assert!(ax_text.contains("[REDACTED]"), "ax_text: {ax_text}");
        assert!(
            !ax_text.contains('•'),
            "must not leak bullet dots: {ax_text}"
        );
        assert!(
            ax_text.contains("user@example.com"),
            "normal textbox must remain visible: {ax_text}"
        );
    }
    let _ = AxCaptureOptions::default();
}

#[tokio::test]
async fn f3b_cua_blocks_navigated_private_browser_windows_and_allows_normal_windows() {
    // 1. parse_macos_procargs2 parsing
    assert!(parse_macos_procargs2(&[]).is_empty());
    assert!(parse_macos_procargs2(&(-1i32).to_ne_bytes()).is_empty());
    let mut buf = Vec::new();
    buf.extend_from_slice(&3i32.to_ne_bytes());
    buf.extend_from_slice(b"/Applications/Google Chrome.app/Contents/MacOS/Google Chrome\0\0\0");
    buf.extend_from_slice(b"/Applications/Google Chrome.app/Contents/MacOS/Google Chrome\0");
    buf.extend_from_slice(b"--incognito\0");
    buf.extend_from_slice(b"about:blank\0");
    let argv = parse_macos_procargs2(&buf);
    assert_eq!(argv.len(), 3);
    assert_eq!(argv[1], "--incognito");
    assert!(argv_indicates_private_browser_mode(&argv));

    // Truncated buffer stops cleanly.
    let mut short = Vec::new();
    short.extend_from_slice(&5i32.to_ne_bytes());
    short.extend_from_slice(b"/bin/chrome\0/bin/chrome\0--inprivate");
    let short_argv = parse_macos_procargs2(&short);
    assert_eq!(short_argv, vec!["/bin/chrome", "--inprivate"]);
    assert!(argv_indicates_private_browser_mode(&short_argv));

    // 2. argv_indicates_private_browser_mode cases
    assert!(argv_indicates_private_browser_mode(&[
        "Google Chrome".into(),
        "--incognito".into(),
        "https://example.com".into()
    ]));
    assert!(argv_indicates_private_browser_mode(&[
        "Microsoft Edge".into(),
        "--inprivate".into()
    ]));
    assert!(argv_indicates_private_browser_mode(&[
        "firefox".into(),
        "-private-window".into()
    ]));
    assert!(argv_indicates_private_browser_mode(&[
        "opera".into(),
        "--private".into()
    ]));
    assert!(!argv_indicates_private_browser_mode(&[
        "Google Chrome".into()
    ]));
    assert!(!argv_indicates_private_browser_mode(&[
        "Google Chrome".into(),
        "https://example.com/incognito".into()
    ]));
    assert!(!argv_indicates_private_browser_mode(&[
        "Google Chrome".into(),
        "--".into(),
        "--incognito".into()
    ]));

    // 3. AX chrome subtree filtering & label classification
    assert!(should_skip_ax_privacy_subtree("AXWebArea", None));
    assert!(should_skip_ax_privacy_subtree("AXTabGroup", None));
    assert!(should_skip_ax_privacy_subtree(
        "AXRadioButton",
        Some("AXTabButton")
    ));
    assert!(!should_skip_ax_privacy_subtree("AXToolbar", None));
    assert!(!should_skip_ax_privacy_subtree("AXButton", None));

    assert!(is_private_browser_chrome_label("AXButton", "Incognito"));
    assert!(is_private_browser_chrome_label("AXButton", "无痕"));
    assert!(is_private_browser_chrome_label("AXMenuButton", "InPrivate"));
    assert!(is_private_browser_chrome_label("AXStaticText", "Private"));
    assert!(is_private_browser_chrome_label("AXStaticText", "隐私"));
    assert!(!is_private_browser_chrome_label("AXButton", "Person 1"));
    assert!(!is_private_browser_chrome_label(
        "AXButton",
        "Private API docs"
    ));
    assert!(!is_private_browser_chrome_label("AXGroup", "Incognito"));
    assert!(!is_private_browser_chrome_label("AXButton", "   "));

    assert!(ax_chrome_node_indicates_private_browser(
        "AXButton",
        None,
        Some("Incognito (1)"),
        None,
        None,
        None
    ));
    assert!(!ax_chrome_node_indicates_private_browser(
        "AXWebArea",
        None,
        Some("Incognito"),
        None,
        None,
        None
    ));
    assert!(!ax_chrome_node_indicates_private_browser(
        "AXRadioButton",
        Some("AXTabButton"),
        Some("Incognito - Wikipedia"),
        None,
        None,
        None
    ));

    // 4. detect_private_browser_windows_with_probes combines title, argv, and AX chrome probes
    let mut wins = vec![
        mk_win(
            10,
            "Google Chrome",
            Some("com.google.Chrome"),
            1001,
            "about:blank",
            None,
        ),
        mk_win(
            11,
            "Google Chrome",
            Some("com.google.Chrome"),
            1002,
            "Example Domain",
            None,
        ),
        mk_win(
            12,
            "Google Chrome",
            Some("com.google.Chrome"),
            1002,
            "Normal Page",
            None,
        ),
        mk_win(
            13,
            "Microsoft Edge",
            Some("com.microsoft.edgemac"),
            1003,
            "New InPrivate tab",
            None,
        ),
        mk_win(
            14,
            "Notes",
            Some("com.apple.Notes"),
            1004,
            "Incognito notes",
            None,
        ),
    ];
    detect_private_browser_windows_with_probes(
        &mut wins,
        |pid| pid == 1001, // PID 1001 launched with --incognito
        |pid, _wids| {
            let mut map = HashMap::new();
            if pid == 1002 {
                // Shared Chrome PID: window 11 is Incognito (detected via AX chrome), window 12 is normal.
                map.insert(11, true);
                map.insert(12, false);
            }
            (map, Vec::new())
        },
    );
    assert_eq!(wins[0].is_private_browser, Some(true));
    assert_eq!(wins[1].is_private_browser, Some(true));
    assert_eq!(wins[2].is_private_browser, None);
    assert_eq!(wins[3].is_private_browser, Some(true));
    assert_eq!(wins[4].is_private_browser, None);

    // 5. Policy & ComputerService enforce blocking on navigated private browser windows
    let cfg = AutomationConfig {
        computer_use: ComputerUseConfig {
            enabled: true,
            block_private_browser_windows: true,
            ..ComputerUseConfig::default()
        },
        ..AutomationConfig::default()
    };
    assert!(is_private_browser_window_with_hint(
        Some("Google Chrome"),
        Some("com.google.Chrome"),
        Some("about:blank"),
        Some(true)
    ));
    assert!(!is_private_browser_window_with_hint(
        Some("Notes"),
        Some("com.apple.Notes"),
        Some("about:blank"),
        Some(true)
    ));
    assert!(enforce_window_privacy_policy_with_hint(
        &cfg.computer_use,
        Some("Google Chrome"),
        Some("com.google.Chrome"),
        Some("about:blank"),
        Some(true)
    )
    .is_err());
    assert!(is_window_blocked(&cfg.computer_use, &wins[0]));
    assert!(is_window_blocked(&cfg.computer_use, &wins[1]));
    assert!(!is_window_blocked(&cfg.computer_use, &wins[2]));

    let mock = Arc::new(CovMockBackend::new());
    {
        let mut mw = mock.windows.write();
        mw.clear();
        mw.push(wins[0].clone()); // navigated incognito about:blank (id=10)
        mw.push(wins[2].clone()); // normal Chrome window (id=12)
    }
    let svc = ComputerService::new(mock, AbortSwitch::new());

    // `computer state` and `computer screenshot` block navigated incognito window (id=10).
    let state_err = svc
        .execute_command(
            "state",
            &json!({ "window_id": 10 }),
            AutomationScope::Control,
            &cfg,
        )
        .unwrap_err();
    assert!(state_err
        .to_string()
        .contains("block_private_browser_windows"));

    let shot_err = svc
        .execute_command(
            "screenshot",
            &json!({ "window_id": 10 }),
            AutomationScope::Control,
            &cfg,
        )
        .unwrap_err();
    assert!(shot_err
        .to_string()
        .contains("block_private_browser_windows"));

    // Normal browser window (id=12) is NOT blocked.
    let normal_state = svc.execute_command(
        "state",
        &json!({ "window_id": 12 }),
        AutomationScope::Control,
        &cfg,
    );
    assert!(
        normal_state.is_ok(),
        "normal browser window should pass: {normal_state:?}"
    );

    #[cfg(target_os = "macos")]
    {
        use crate::computer::macos_privacy::{
            detect_macos_private_browser_windows, is_private_browser_pid, read_macos_pid_argv,
        };
        assert!(read_macos_pid_argv(0).is_none());
        let self_argv = read_macos_pid_argv(std::process::id()).unwrap();
        assert!(!self_argv.is_empty());
        assert!(!is_private_browser_pid(std::process::id()));
        let mut live_sample = vec![
            mk_win(
                9001,
                "Notes",
                Some("com.apple.Notes"),
                std::process::id(),
                "Note",
                None,
            ),
            mk_win(
                9002,
                "Google Chrome",
                Some("com.google.Chrome"),
                std::process::id(),
                "New Incognito Tab",
                None,
            ),
        ];
        detect_macos_private_browser_windows(&mut live_sample);
        assert_eq!(live_sample[0].is_private_browser, None);
        assert_eq!(live_sample[1].is_private_browser, Some(true));
    }
}

// =========================================================================
// F4: Stale macOS CUA Helper version detection, selection, and refresh
// =========================================================================

#[test]
fn f4_stale_v226_helper_detected_and_refreshed_while_same_version_stays_idempotent() {
    const {
        assert!(CUA_HELPER_PROTOCOL_VERSION >= 3);
    }

    // Version parsing & staleness checks.
    assert_eq!(
        parse_helper_bundle_short_version_from_plist(
            "<plist><dict><key>CFBundleShortVersionString</key><string>0.0.226</string></dict></plist>"
        ),
        Some("0.0.226".to_string())
    );
    assert_eq!(
        parse_helper_bundle_short_version_from_plist("<plist><dict></dict></plist>"),
        None
    );
    assert_eq!(parse_helper_semver("0.0.229"), Some((0, 0, 229, true)));
    assert_eq!(
        parse_helper_semver("v0.0.229-rc.1"),
        Some((0, 0, 229, false))
    );
    assert_eq!(parse_helper_semver("1.2"), Some((1, 2, 0, true)));
    assert_eq!(parse_helper_semver("invalid"), None);
    assert_eq!(parse_helper_semver("1.2.3.4"), None);

    assert!(is_helper_version_stale(Some("0.0.226"), "0.0.229"));
    assert!(is_helper_version_stale(Some("0.0.229-rc.1"), "0.0.229"));
    assert!(!is_helper_version_stale(Some("0.0.229"), "0.0.229"));
    assert!(!is_helper_version_stale(Some("0.0.230"), "0.0.229"));
    assert!(!is_helper_version_stale(None, "0.0.229"));

    let dir = tempdir().unwrap();
    let make_bundle = |root: &std::path::Path, version: &str, proto: u32| {
        let app = root.join(CUA_HELPER_APP_NAME);
        std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        std::fs::write(
            app.join("Contents/MacOS").join(CUA_HELPER_EXECUTABLE_NAME),
            b"bin",
        )
        .unwrap();
        std::fs::write(
            app.join("Contents/Info.plist"),
            format!(
                "<plist><dict>\
                 <key>CFBundleShortVersionString</key><string>{version}</string>\
                 <key>{CUA_HELPER_PROTOCOL_VERSION_PLIST_KEY}</key><integer>{proto}</integer>\
                 </dict></plist>"
            ),
        )
        .unwrap();
        app
    };

    // 1. Stale managed v0.0.226 (proto 2) vs newer bundled v0.0.229 (proto 3) -> bundled wins.
    let managed_v226_p2 = make_bundle(&dir.path().join("m1"), "0.0.226", 2);
    let bundled_cur = make_bundle(
        &dir.path().join("b1"),
        env!("CARGO_PKG_VERSION"),
        CUA_HELPER_PROTOCOL_VERSION,
    );
    assert_eq!(
        find_installed_cua_helper_app_in(&[managed_v226_p2.clone(), bundled_cur.clone()]),
        Some(bundled_cur.clone())
    );

    // 2. Older semver v0.0.226 with COMPATIBLE protocol v3 vs newer bundled v0.0.230 (proto v3)
    //    -> first compatible candidate (managed) MUST win to preserve ad-hoc CDHash & TCC grants.
    let managed_v226_p3 = make_bundle(
        &dir.path().join("m2"),
        "0.0.226",
        CUA_HELPER_PROTOCOL_VERSION,
    );
    assert_eq!(
        find_installed_cua_helper_app_in(&[managed_v226_p3.clone(), bundled_cur.clone()]),
        Some(managed_v226_p3.clone())
    );

    // 3. Same version & protocol -> managed wins on tie to preserve macOS TCC grants.
    let managed_cur = make_bundle(
        &dir.path().join("m3"),
        env!("CARGO_PKG_VERSION"),
        CUA_HELPER_PROTOCOL_VERSION,
    );
    assert_eq!(
        find_installed_cua_helper_app_in(&[managed_cur.clone(), bundled_cur.clone()]),
        Some(managed_cur.clone())
    );

    // 4. Probe reports bundle_version for observability but gates upgrade_required strictly on
    //    protocol_version (NOT semver).
    let older_semver_compat =
        probe_cua_helper_status_with_path(dir.path(), Some(managed_v226_p3.clone()));
    assert_eq!(
        older_semver_compat.bundle_version.as_deref(),
        Some("0.0.226")
    );
    assert!(!older_semver_compat.upgrade_required);

    let older_proto_status =
        probe_cua_helper_status_with_path(dir.path(), Some(managed_v226_p2.clone()));
    assert_eq!(older_proto_status.protocol_version, Some(2));
    assert!(older_proto_status.upgrade_required);

    let fresh_status = probe_cua_helper_status_with_path(dir.path(), Some(bundled_cur.clone()));
    assert_eq!(
        fresh_status.bundle_version.as_deref(),
        Some(env!("CARGO_PKG_VERSION"))
    );
    assert!(!fresh_status.upgrade_required);

    // 5. Upgrade refresh with protocol-incompatible (v2 < v3) managed bundle refreshes into the
    //    canonical `data_dir/helpers/Bifrost Computer Use.app` directory (never switching runtime
    //    location to /Applications/Bifrost.app/Contents/Helpers), while an older-semver v3 bundle
    //    is strictly Reused untouched.
    let data = dir.path().join("data-bundled");
    let exe = dir.path().join("bifrost");
    #[cfg(target_os = "macos")]
    std::fs::copy("/usr/bin/true", &exe).unwrap();
    #[cfg(not(target_os = "macos"))]
    std::fs::write(&exe, b"exe").unwrap();

    let compat_older_semver = make_bundle(
        &data.join("helpers"),
        "0.0.226",
        CUA_HELPER_PROTOCOL_VERSION,
    );
    let sentinel_compat = compat_older_semver.join("Contents/Resources/keep-tcc");
    std::fs::create_dir_all(sentinel_compat.parent().unwrap()).unwrap();
    std::fs::write(&sentinel_compat, b"unchanged").unwrap();
    let outcome_reused = refresh_cua_helper_after_upgrade_with_version(
        &data,
        &exe,
        CUA_HELPER_PROTOCOL_VERSION,
        "0.0.999",
        &[compat_older_semver.clone(), bundled_cur.clone()],
    )
    .unwrap()
    .expect("compatible older-semver helper must be reused");
    assert!(matches!(outcome_reused, CuaHelperUpgradeAction::Reused(_)));
    assert!(
        sentinel_compat.exists(),
        "compatible helper must not be overwritten or switched away from data_dir/helpers"
    );

    let stale_managed = make_bundle(&data.join("helpers"), "0.0.226", 2);
    let outcome_refreshed = refresh_cua_helper_after_upgrade_with_version(
        &data,
        &exe,
        CUA_HELPER_PROTOCOL_VERSION,
        env!("CARGO_PKG_VERSION"),
        &[stale_managed.clone(), bundled_cur.clone()],
    )
    .unwrap()
    .expect("protocol-incompatible v2 managed helper should refresh in-place");
    match outcome_refreshed {
        CuaHelperUpgradeAction::Refreshed(st) => {
            assert_eq!(st.app_path, stale_managed.display().to_string());
            assert_eq!(st.protocol_version, Some(CUA_HELPER_PROTOCOL_VERSION));
            assert!(!st.upgrade_required);
        }
        other => panic!("expected Refreshed in canonical managed dir, got {other:?}"),
    }

    // 6. Upgrade refresh without bundled candidate: stale v0.0.226 managed bundle is refreshed
    //    in-place, and a subsequent same-version run strictly returns Reused (idempotent).
    let data_standalone = dir.path().join("data-standalone");
    let managed_standalone = make_bundle(&data_standalone.join("helpers"), "0.0.226", 2);
    let refreshed = refresh_cua_helper_after_upgrade_with_version(
        &data_standalone,
        &exe,
        CUA_HELPER_PROTOCOL_VERSION,
        env!("CARGO_PKG_VERSION"),
        std::slice::from_ref(&managed_standalone),
    )
    .unwrap()
    .expect("stale standalone helper must be refreshed");
    assert!(matches!(refreshed, CuaHelperUpgradeAction::Refreshed(_)));
    assert_eq!(
        read_helper_bundle_protocol_version(&managed_standalone),
        Some(CUA_HELPER_PROTOCOL_VERSION)
    );
    assert_eq!(
        read_helper_bundle_short_version(&managed_standalone).as_deref(),
        Some(env!("CARGO_PKG_VERSION"))
    );

    // Same-version repeat run must NOT overwrite or re-sign (sentinel preserved).
    let sentinel = managed_standalone.join("Contents/Resources/tcc-idempotent-sentinel");
    std::fs::write(&sentinel, b"keep-signature").unwrap();
    let reused = refresh_cua_helper_after_upgrade(&data_standalone, &exe)
        .unwrap()
        .expect("same-version helper must be reused");
    assert!(matches!(reused, CuaHelperUpgradeAction::Reused(_)));
    assert!(
        sentinel.exists(),
        "same-version repeated run must not rewrite or re-sign bundle"
    );

    // Verify install_cua_helper_app writes current version + protocol v3 plist.
    let data_fresh = dir.path().join("data-fresh");
    let installed = install_cua_helper_app(&data_fresh, &exe).unwrap();
    assert_eq!(
        installed.bundle_version.as_deref(),
        Some(env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(
        installed.protocol_version,
        Some(CUA_HELPER_PROTOCOL_VERSION)
    );
    assert!(!installed.upgrade_required);
    assert!(render_helper_info_plist(env!("CARGO_PKG_VERSION"))
        .contains(&format!("<integer>{CUA_HELPER_PROTOCOL_VERSION}</integer>")));
}

#[test]
fn f3b_ax_window_tree_bfs_covers_private_chrome_skips_web_subtrees_and_bounds() {
    #[derive(Clone)]
    struct MockAxNode {
        attrs: AxPrivacyNodeAttrs,
        children: Vec<MockAxNode>,
    }

    // 1. Nested toolbar Incognito button is detected while root empty role falls back to AXWindow
    //    and root AXValue is ignored.
    let incognito_tree = MockAxNode {
        attrs: AxPrivacyNodeAttrs {
            role: String::new(),
            title: Some("about:blank".into()),
            value: Some("Incognito".into()),
            ..Default::default()
        },
        children: vec![
            MockAxNode {
                attrs: AxPrivacyNodeAttrs {
                    role: "AXWebArea".into(),
                    title: Some("Incognito".into()),
                    ..Default::default()
                },
                children: vec![MockAxNode {
                    attrs: AxPrivacyNodeAttrs {
                        role: "AXButton".into(),
                        title: Some("Incognito".into()),
                        ..Default::default()
                    },
                    children: Vec::new(),
                }],
            },
            MockAxNode {
                attrs: AxPrivacyNodeAttrs {
                    role: "AXToolbar".into(),
                    ..Default::default()
                },
                children: vec![MockAxNode {
                    attrs: AxPrivacyNodeAttrs {
                        role: "AXButton".into(),
                        description: Some("Incognito".into()),
                        ..Default::default()
                    },
                    children: Vec::new(),
                }],
            },
        ],
    };
    assert!(ax_window_tree_indicates_private_browser(
        incognito_tree,
        |n, _| n.attrs.clone(),
        |n| n.children.clone(),
    ));

    // 2. Webpage/tab-group text mentioning Incognito must NOT trigger false positives.
    let normal_tree = MockAxNode {
        attrs: AxPrivacyNodeAttrs {
            role: "AXWindow".into(),
            title: Some("Normal Page".into()),
            value: Some("Incognito".into()),
            ..Default::default()
        },
        children: vec![
            MockAxNode {
                attrs: AxPrivacyNodeAttrs {
                    role: "AXWebArea".into(),
                    ..Default::default()
                },
                children: vec![MockAxNode {
                    attrs: AxPrivacyNodeAttrs {
                        role: "AXButton".into(),
                        title: Some("Incognito".into()),
                        ..Default::default()
                    },
                    children: Vec::new(),
                }],
            },
            MockAxNode {
                attrs: AxPrivacyNodeAttrs {
                    role: "AXTabGroup".into(),
                    ..Default::default()
                },
                children: vec![MockAxNode {
                    attrs: AxPrivacyNodeAttrs {
                        role: "AXStaticText".into(),
                        title: Some("Incognito - Docs".into()),
                        ..Default::default()
                    },
                    children: Vec::new(),
                }],
            },
        ],
    };
    assert!(!ax_window_tree_indicates_private_browser(
        normal_tree,
        |n, _| n.attrs.clone(),
        |n| n.children.clone(),
    ));

    // 3. Visited-node cap (160) stops traversal cleanly even on wide trees.
    let wide_tree = MockAxNode {
        attrs: AxPrivacyNodeAttrs {
            role: "AXWindow".into(),
            title: Some("Wide".into()),
            ..Default::default()
        },
        children: (0..200)
            .map(|i| MockAxNode {
                attrs: AxPrivacyNodeAttrs {
                    role: "AXButton".into(),
                    title: Some(format!("Item {i}")),
                    ..Default::default()
                },
                children: Vec::new(),
            })
            .collect(),
    };
    assert!(!ax_window_tree_indicates_private_browser(
        wide_tree,
        |n, _| n.attrs.clone(),
        |n| n.children.clone(),
    ));

    // 4. Edge inputs for launcher binary name and helper semver parser.
    assert!(!is_known_version_manager_binary(std::path::Path::new("/")));
    assert_eq!(parse_helper_semver(""), None);
    assert_eq!(parse_helper_semver("v"), None);
}

#[tokio::test]
async fn f1_crashed_tab_replays_download_dir_and_tolerates_mid_recovery_crash_event() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let download_replays = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let dl_srv = download_replays.clone();

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let dl_srv = dl_srv.clone();
            tokio::spawn(async move {
                let Ok(mut ws) = accept_async(stream).await else {
                    return;
                };
                while let Some(Ok(Message::Text(txt))) = ws.next().await {
                    let Ok(req) = serde_json::from_str::<Value>(&txt) else {
                        continue;
                    };
                    let id = req["id"].as_u64().unwrap_or(0);
                    let method = req["method"].as_str().unwrap_or("");
                    let sid = req.get("sessionId").and_then(Value::as_str);
                    let emit_event = |ev_method: &str, params: Value| {
                        let mut frame = json!({ "method": ev_method, "params": params });
                        if let Some(s) = sid {
                            frame["sessionId"] = json!(s);
                        }
                        frame.to_string()
                    };
                    match method {
                        "Target.getTargets" => {
                            let _ = ws
                                .send(Message::Text(
                                    json!({
                                        "id": id,
                                        "result": {
                                            "targetInfos": [{
                                                "targetId": "tab-dl",
                                                "type": "page",
                                                "title": "DL Page",
                                                "url": "http://127.0.0.1/dl"
                                            }]
                                        }
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                        }
                        "Target.attachToTarget" => {
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "id": id, "result": { "sessionId": "sid-dl" } })
                                        .to_string()
                                        .into(),
                                ))
                                .await;
                        }
                        "Browser.setDownloadBehavior" => {
                            dl_srv.fetch_add(1, Ordering::SeqCst);
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "id": id, "result": {} }).to_string().into(),
                                ))
                                .await;
                        }
                        "Page.reload" => {
                            // Emit a late targetCrashed event right before Page.reload completes,
                            // then emit targetReloadedAfterCrash + load events after a brief delay.
                            let _ = ws
                                .send(Message::Text(
                                    emit_event(
                                        "Inspector.targetCrashed",
                                        json!({ "status": "crashed" }),
                                    )
                                    .into(),
                                ))
                                .await;
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "id": id, "result": {} }).to_string().into(),
                                ))
                                .await;
                            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                            let _ = ws
                                .send(Message::Text(
                                    emit_event("Inspector.targetReloadedAfterCrash", json!({}))
                                        .into(),
                                ))
                                .await;
                            let _ = ws
                                .send(Message::Text(
                                    emit_event("Page.loadEventFired", json!({})).into(),
                                ))
                                .await;
                        }
                        _ => {
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "id": id, "result": {} }).to_string().into(),
                                ))
                                .await;
                        }
                    }
                }
            });
        }
    });

    let dir = tempdir().unwrap();
    let dl_dir = dir.path().join("downloads");
    std::fs::create_dir_all(&dl_dir).unwrap();
    let endpoint = format!("ws://127.0.0.1:{port}/devtools/browser/dl");
    let svc = BrowserService::new(AbortSwitch::new());
    let mut cfg = AutomationConfig {
        browser_use: BrowserUseConfig {
            enabled: true,
            ..BrowserUseConfig::default()
        },
        ..AutomationConfig::default()
    };
    cfg.browser_use.allowed_origins.clear();

    // Persist a download_dir first, then clear cached session so reload must recover and replay it.
    let _ = svc
        .execute_command(
            "downloads",
            &json!({
                "endpoint": endpoint,
                "tab_id": "tab-dl",
                "download_dir": dl_dir.display().to_string()
            }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    let before = download_replays.load(Ordering::SeqCst);
    svc.remove_tab_sessions(&endpoint, "tab-dl").await;

    let res = svc
        .execute_command(
            "reload",
            &json!({ "endpoint": endpoint, "tab_id": "tab-dl" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(res["reloaded"], true);
    assert_eq!(res["loaded"], true);
    assert!(
        download_replays.load(Ordering::SeqCst) > before,
        "persisted download_dir must be replayed after crash recovery reload"
    );
}
