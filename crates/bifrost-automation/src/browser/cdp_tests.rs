use super::*;

#[test]
fn event_store_captures_console_dialog_download_load_and_bounds_cap() {
    let mut store = CdpEventStore::default();
    store.record(
        "Runtime.consoleAPICalled",
        &json!({
            "type": "warning",
            "args": [{ "value": "deprecated" }, { "value": 42 }],
            "timestamp": 1700000000000.0,
            "stackTrace": { "callFrames": [{ "url": "https://a.test/app.js", "lineNumber": 12 }] }
        }),
    );
    store.record(
        "Log.entryAdded",
        &json!({
            "entry": {
                "level": "error",
                "text": "Failed to load resource",
                "timestamp": 1700000001000.0,
                "url": "https://a.test/missing.png",
                "lineNumber": 0
            }
        }),
    );
    store.record(
        "Runtime.exceptionThrown",
        &json!({
            "timestamp": 1700000002000.0,
            "exceptionDetails": {
                "text": "Uncaught",
                "url": "https://a.test/main.js",
                "lineNumber": 88,
                "exception": { "description": "TypeError: boom" }
            }
        }),
    );
    assert_eq!(store.console_messages.len(), 3);
    assert_eq!(store.console_messages[0].level, "warn");
    assert_eq!(store.console_messages[0].text, "deprecated 42");
    assert_eq!(store.console_messages[0].line, Some(12));
    assert_eq!(store.console_error_count(), 2);
    assert_eq!(store.console_messages[2].text, "TypeError: boom");

    // Dialog opening & closing
    store.record(
        "Page.javascriptDialogOpening",
        &json!({
            "type": "prompt",
            "message": "Enter code",
            "defaultPrompt": "1234",
            "url": "https://a.test/"
        }),
    );
    let dlg = store.pending_dialog.as_ref().expect("pending dialog");
    assert_eq!(dlg.dialog_type, "prompt");
    assert_eq!(dlg.default_prompt.as_deref(), Some("1234"));
    store.record("Page.javascriptDialogClosed", &json!({ "result": true }));
    assert!(store.pending_dialog.is_none());

    // Download lifecycle
    store.record(
        "Browser.downloadWillBegin",
        &json!({
            "guid": "dl-1",
            "url": "https://a.test/file.zip",
            "suggestedFilename": "file.zip"
        }),
    );
    store.record(
        "Browser.downloadProgress",
        &json!({ "guid": "dl-1", "state": "completed" }),
    );
    assert_eq!(store.downloads.len(), 1);
    assert_eq!(store.downloads[0].state, "completed");
    assert_eq!(store.downloads[0].suggested_filename, "file.zip");

    // Load events
    store.record("Page.domContentEventFired", &json!({}));
    assert_eq!(store.load_event_seq, 1);
    assert_eq!(store.page_load_seq, 0);
    store.record("Page.loadEventFired", &json!({}));
    assert_eq!(store.load_event_seq, 2);
    assert_eq!(store.page_load_seq, 1);

    // Network response capture + ring buffer cap at 200
    store.record(
        "Network.responseReceived",
        &json!({
            "requestId": "req-1",
            "timestamp": 1700000003000.0,
            "response": {
                "url": "https://a.test/api/items",
                "status": 200,
                "mimeType": "application/json"
            }
        }),
    );
    assert_eq!(store.network_responses.len(), 1);
    assert_eq!(store.network_responses[0].request_id, "req-1");
    assert_eq!(store.network_responses[0].status, 200);
    assert_eq!(store.network_responses[0].mime_type, "application/json");
    for i in 0..(MAX_EVENT_BUFFER + 10) {
        store.record(
            "Network.responseReceived",
            &json!({
                "requestId": format!("r-{i}"),
                "response": { "url": format!("https://a.test/{i}"), "status": 200, "mimeType": "text/plain" }
            }),
        );
    }
    assert_eq!(store.network_responses.len(), MAX_EVENT_BUFFER);
    assert_eq!(
        store.network_responses.back().unwrap().request_id,
        format!("r-{}", MAX_EVENT_BUFFER + 9)
    );

    // Network.loadingFinished and Network.loadingFailed tracking + dedup + cap
    store.record("Network.loadingFinished", &json!({ "requestId": "req-1" }));
    store.record("Network.loadingFinished", &json!({ "requestId": "req-1" }));
    assert!(store.is_request_loading_finished("req-1"));
    assert!(!store.is_request_loading_finished("req-missing"));
    assert_eq!(store.network_finished.len(), 1);
    store.record(
        "Network.loadingFailed",
        &json!({ "requestId": "req-err", "errorText": "net::ERR_ABORTED" }),
    );
    store.record(
        "Network.loadingFailed",
        &json!({ "requestId": "req-err", "errorText": "net::ERR_FAILED" }),
    );
    assert_eq!(
        store.request_loading_failed("req-err"),
        Some("net::ERR_FAILED")
    );
    for i in 0..(MAX_EVENT_BUFFER * 2 + 5) {
        store.record(
            "Network.loadingFinished",
            &json!({ "requestId": format!("fin-{i}") }),
        );
        store.record(
            "Network.loadingFailed",
            &json!({ "requestId": format!("fail-{i}") }),
        );
    }
    assert_eq!(store.network_finished.len(), MAX_EVENT_BUFFER * 2);
    assert_eq!(store.network_failed.len(), MAX_EVENT_BUFFER * 2);

    // Ring buffer cap at 200
    for i in 0..(MAX_EVENT_BUFFER + 25) {
        store.record(
            "Runtime.consoleAPICalled",
            &json!({ "type": "log", "args": [{ "value": format!("msg-{i}") }] }),
        );
    }
    assert_eq!(store.console_messages.len(), MAX_EVENT_BUFFER);
    assert_eq!(
        store.console_messages.back().unwrap().text,
        format!("msg-{}", MAX_EVENT_BUFFER + 24)
    );
}

#[test]
fn decodes_png_ihdr_and_computes_quad_geometry() {
    let mut png = Vec::new();
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&1280u32.to_be_bytes());
    png.extend_from_slice(&720u32.to_be_bytes());
    let encoded = base64::engine::general_purpose::STANDARD.encode(&png);
    assert_eq!(decode_png_dimensions_base64(&encoded), Some((1280, 720)));
    assert_eq!(decode_png_dimensions_base64("not-a-png"), None);

    let quad = vec![
        json!(10.0),
        json!(20.0),
        json!(110.0),
        json!(20.0),
        json!(110.0),
        json!(60.0),
        json!(10.0),
        json!(60.0),
    ];
    assert_eq!(quad_center(&quad).unwrap(), (60.0, 40.0));
    assert_eq!(
        quad_rect(&quad).unwrap(),
        AxRect {
            x: 10.0,
            y: 20.0,
            width: 100.0,
            height: 40.0
        }
    );
    assert!(quad_center(&[json!(1.0)]).is_err());
    assert!(quad_rect(&[json!(1.0)]).is_err());
}

#[test]
fn extension_session_broken_error_classifier_matches_detached_and_target_closed() {
    for msg in [
        "extension bridge 'executeCdp' error: Detached while handling command.",
        "CDP error: Target closed",
        "Debugger unattached",
        "Debugger is not attached to tab",
        "CHROME_DEBUGGER_DETACHED",
        "Tab 42 is not part of browser session s1",
        "Session is not active",
        "extension bridge unreachable (127.0.0.1:1234)",
        "extension bridge connect timeout (127.0.0.1:1234)",
        "extension bridge closed without response",
    ] {
        assert!(
            is_extension_session_broken_error(&AutomationError::BrowserCdp(msg.to_string())),
            "expected broken-session match for: {msg}"
        );
    }

    for msg in [
        "No dialog is showing",
        "Tab 42 has an unresponsive page during cleanup. Check for a browser prompt",
        "invalid CSS selector",
        "permission denied",
    ] {
        assert!(
            !is_extension_session_broken_error(&AutomationError::BrowserCdp(msg.to_string())),
            "did not expect broken-session match for: {msg}"
        );
    }
}

#[test]
fn cdp_editing_commands_maps_meta_and_control_shortcuts() {
    use crate::keymap::parse_key_chord;

    let expected = [
        ("Super+a", Some(&["selectAll"][..])),
        ("Super+c", Some(&["copy"][..])),
        ("Super+v", Some(&["paste"][..])),
        ("Super+x", Some(&["cut"][..])),
        ("Super+z", Some(&["undo"][..])),
        ("Super+Shift+z", Some(&["redo"][..])),
        ("Super+y", Some(&["redo"][..])),
        ("Ctrl+a", Some(&["selectAll"][..])),
        ("Control+c", Some(&["copy"][..])),
        ("Ctrl+v", Some(&["paste"][..])),
        ("Ctrl+x", Some(&["cut"][..])),
        ("Ctrl+z", Some(&["undo"][..])),
        ("Ctrl+Shift+z", Some(&["redo"][..])),
        ("Ctrl+y", Some(&["redo"][..])),
        ("Alt+a", None),
        ("Ctrl+Super+a", None),
        ("a", None),
        ("Super+b", None),
        ("Super+Shift+a", None),
    ];
    for (raw, want) in expected {
        let chord = parse_key_chord(raw).expect(raw);
        assert_eq!(cdp_editing_commands(&chord), want, "chord={raw}");
    }
}

#[tokio::test]
async fn press_key_injects_cdp_editing_commands_on_keydown_only() {
    use crate::keymap::parse_key_chord;
    use futures_util::{SinkExt, StreamExt};
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message;

    let captured = Arc::new(Mutex::new(Vec::<Value>::new()));
    let cap_srv = captured.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_url = format!(
        "ws://127.0.0.1:{}/devtools/page/1",
        listener.local_addr().unwrap().port()
    );
    tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
            return;
        };
        while let Some(Ok(Message::Text(txt))) = ws.next().await {
            let req: Value = serde_json::from_str(&txt).unwrap();
            let id = req["id"].as_u64().unwrap();
            let method = req["method"].as_str().unwrap_or("");
            if method == "Input.dispatchKeyEvent" {
                cap_srv.lock().unwrap().push(req["params"].clone());
            }
            let _ = ws
                .send(Message::Text(
                    json!({ "id": id, "result": {} }).to_string().into(),
                ))
                .await;
        }
    });

    let mut session = CdpSession::connect(&ws_url).await.unwrap();
    let chord = parse_key_chord("Super+c").unwrap();
    session.press_key(&chord).await.unwrap();

    let events = captured.lock().unwrap().clone();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["type"], "keyDown");
    assert_eq!(events[0]["commands"], json!(["copy"]));
    assert_eq!(events[1]["type"], "keyUp");
    assert!(events[1].get("commands").is_none());
}

#[test]
fn ax_pruning_skips_inline_text_box_and_redundant_interactive_static_text() {
    let nodes = vec![
        json!({
            "nodeId": "root",
            "role": { "value": "RootWebArea" },
            "childIds": ["btn1", "lnk1", "h1", "para1", "span_link", "empty_st", "focused_st"]
        }),
        json!({
            "nodeId": "btn1",
            "role": { "value": "button" },
            "name": { "value": "Submit" },
            "backendDOMNodeId": 10,
            "childIds": ["btn1_st"]
        }),
        json!({
            "nodeId": "btn1_st",
            "parentId": "btn1",
            "role": { "value": "StaticText" },
            "name": { "value": "Submit" },
            "backendDOMNodeId": 11,
            "childIds": ["btn1_itb"]
        }),
        json!({
            "nodeId": "btn1_itb",
            "parentId": "btn1_st",
            "role": { "value": "InlineTextBox" },
            "name": { "value": "Submit" },
            "backendDOMNodeId": 12
        }),
        json!({
            "nodeId": "lnk1",
            "role": { "value": "link" },
            "name": { "value": "Sign in to GitHub" },
            "backendDOMNodeId": 20,
            "childIds": ["lnk1_wrap"]
        }),
        json!({
            "nodeId": "lnk1_wrap",
            "parentId": "lnk1",
            "role": { "value": "generic" },
            "childIds": ["lnk1_st"]
        }),
        json!({
            "nodeId": "lnk1_st",
            "parentId": "lnk1_wrap",
            "role": { "value": "StaticText" },
            "name": { "value": "Sign   in" },
            "backendDOMNodeId": 21
        }),
        json!({
            "nodeId": "h1",
            "role": { "value": "heading" },
            "name": { "value": "Rust Language" },
            "backendDOMNodeId": 30,
            "childIds": ["h1_st"]
        }),
        json!({
            "nodeId": "h1_st",
            "parentId": "h1",
            "role": { "value": "StaticText" },
            "name": { "value": "Rust Language" },
            "backendDOMNodeId": 31
        }),
        json!({
            "nodeId": "para1",
            "role": { "value": "paragraph" },
            "childIds": ["para1_st"]
        }),
        json!({
            "nodeId": "para1_st",
            "parentId": "para1",
            "role": { "value": "StaticText" },
            "name": { "value": "Independent body paragraph text" },
            "backendDOMNodeId": 40,
            "childIds": ["para1_itb"]
        }),
        json!({
            "nodeId": "para1_itb",
            "parentId": "para1_st",
            "role": { "value": "InlineTextBox" },
            "name": { "value": "Independent body" }
        }),
        json!({
            "nodeId": "span_link",
            "role": { "value": "generic" },
            "childIds": ["span_link_st"]
        }),
        json!({
            "nodeId": "span_link_st",
            "parentId": "span_link",
            "role": { "value": "StaticText" },
            "name": { "value": "clickable-span" },
            "backendDOMNodeId": 50
        }),
        json!({
            "nodeId": "empty_st",
            "role": { "value": "StaticText" },
            "name": { "value": "   " }
        }),
        json!({
            "nodeId": "focused_st",
            "parentId": "btn1",
            "role": { "value": "StaticText" },
            "name": { "value": "Submit" },
            "properties": [{ "name": "focused", "value": { "value": true } }]
        }),
    ];

    let snap = parse_cdp_ax_tree(
        &nodes,
        Some("Demo".into()),
        Some("https://example.com".into()),
    );
    assert!(
        snap.elements.iter().all(|e| e.role != "InlineTextBox"),
        "InlineTextBox nodes must be pruned"
    );
    assert!(snap
        .elements
        .iter()
        .any(|e| e.role == "button" && e.name.as_deref() == Some("Submit")));
    assert!(snap
        .elements
        .iter()
        .any(|e| e.role == "link" && e.name.as_deref() == Some("Sign in to GitHub")));
    assert!(snap
        .elements
        .iter()
        .any(|e| e.role == "heading" && e.name.as_deref() == Some("Rust Language")));
    assert!(
        snap.elements.iter().any(|e| e.role == "StaticText"
            && e.name.as_deref() == Some("Independent body paragraph text")),
        "standalone paragraph StaticText must be preserved"
    );
    assert!(
        snap.elements
            .iter()
            .any(|e| e.role == "StaticText" && e.name.as_deref() == Some("clickable-span")),
        "generic span StaticText must be preserved"
    );
    assert!(
        !snap
            .elements
            .iter()
            .any(|e| e.role == "StaticText" && e.backend_id.as_deref() == Some("11")),
        "redundant button StaticText must be folded"
    );
    assert!(
        !snap
            .elements
            .iter()
            .any(|e| e.role == "StaticText" && e.backend_id.as_deref() == Some("21")),
        "redundant wrapped link StaticText must be folded"
    );
    assert!(
        !snap
            .elements
            .iter()
            .any(|e| e.role == "StaticText" && e.backend_id.as_deref() == Some("31")),
        "redundant heading StaticText must be folded"
    );
    assert!(
        snap.elements
            .iter()
            .any(|e| e.role == "StaticText" && e.focused),
        "focused StaticText must not be dropped"
    );
}

#[test]
fn headless_signature_detects_new_headless_user_agent_and_legacy_browser_string() {
    use crate::browser::cdp_observability::build_compact_browser_status;
    use crate::browser::discovery::is_headless_signature;
    use crate::browser::extension::ExtensionBridgeStatus;
    use crate::browser::BrowserStatusReport;

    assert!(is_headless_signature(
        Some("HeadlessChrome/140.0.0.0"),
        None
    ));
    assert!(is_headless_signature(
        Some("Chrome/152.0.7977.83"),
        Some("Mozilla/5.0 HeadlessChrome/152.0.0.0 Safari/537.36"),
    ));
    assert!(!is_headless_signature(
        Some("Chrome/152.0.7977.83"),
        Some("Mozilla/5.0 Chrome/152.0.0.0 Safari/537.36"),
    ));

    let report = BrowserStatusReport {
        enabled: true,
        endpoint: "http://127.0.0.1:9222".into(),
        connected: true,
        connection_mode: "http_cdp".into(),
        browser_version: Some("Chrome/152.0.7977.83".into()),
        user_agent: Some("Mozilla/5.0 (Macintosh) HeadlessChrome/152.0.0.0 Safari/537.36".into()),
        open_tabs: 1,
        installed_browsers: vec![],
        devtools_active_ports: vec![],
        codex_extension_detected: false,
        extension: ExtensionBridgeStatus {
            bifrost_extension_id: String::new(),
            bifrost_extension_dir: String::new(),
            bifrost_extension_extracted: false,
            bifrost_native_host_registered: false,
            codex_extension_installed: false,
            codex_compat_enabled: false,
            codex_backup_exists: false,
            bridge_connected: false,
            bridge_mode: None,
            recommended_action: String::new(),
            chrome_store_codex_url: String::new(),
            edge_addons_codex_url: String::new(),
        },
        setup_guidance: "ok".into(),
        managed_profile_dir: String::new(),
    };
    let compact = build_compact_browser_status(&report, &[], false, false).unwrap();
    assert_eq!(compact["headless"], true);
}

#[test]
fn ax_pruning_preserves_non_leaf_non_matching_and_orphan_static_text() {
    let nodes = vec![
        json!({
            "nodeId": "orphan_st",
            "role": { "value": "StaticText" },
            "name": { "value": "Orphan text" }
        }),
        json!({
            "nodeId": "dangling_parent_st",
            "parentId": "missing_parent",
            "role": { "value": "StaticText" },
            "name": { "value": "Dangling parent text" }
        }),
        json!({
            "nodeId": "btn_mismatch",
            "role": { "value": "button" },
            "name": { "value": "Save" },
            "childIds": ["btn_mismatch_st"]
        }),
        json!({
            "nodeId": "btn_mismatch_st",
            "parentId": "btn_mismatch",
            "role": { "value": "StaticText" },
            "name": { "value": "Different text" }
        }),
        json!({
            "nodeId": "non_leaf_btn",
            "role": { "value": "button" },
            "name": { "value": "Outer" },
            "childIds": ["non_leaf_st"]
        }),
        json!({
            "nodeId": "non_leaf_st",
            "parentId": "non_leaf_btn",
            "role": { "value": "StaticText" },
            "name": { "value": "Outer" },
            "childIds": ["missing_child", "ignored_child", "real_child"]
        }),
        json!({
            "nodeId": "ignored_child",
            "ignored": true,
            "role": { "value": "link" }
        }),
        json!({
            "nodeId": "real_child",
            "role": { "value": "link" },
            "name": { "value": "Inner" }
        }),
        // 6 nested generic wrappers exceed ancestor walk depth (5) -> preserved
        json!({ "nodeId": "g0", "role": { "value": "button" }, "name": { "value": "Deep" }, "childIds": ["g1"] }),
        json!({ "nodeId": "g1", "role": { "value": "generic" }, "childIds": ["g2"] }),
        json!({ "nodeId": "g2", "role": { "value": "generic" }, "childIds": ["g3"] }),
        json!({ "nodeId": "g3", "role": { "value": "generic" }, "childIds": ["g4"] }),
        json!({ "nodeId": "g4", "role": { "value": "generic" }, "childIds": ["g5"] }),
        json!({ "nodeId": "g5", "role": { "value": "generic" }, "childIds": ["g6"] }),
        json!({ "nodeId": "g6", "role": { "value": "StaticText" }, "name": { "value": "Deep" } }),
    ];

    let snap = parse_cdp_ax_tree(&nodes, None, None);
    let kept_st: Vec<&str> = snap
        .elements
        .iter()
        .filter(|e| e.role == "StaticText")
        .filter_map(|e| e.name.as_deref())
        .collect();
    assert!(kept_st.contains(&"Orphan text"));
    assert!(kept_st.contains(&"Dangling parent text"));
    assert!(kept_st.contains(&"Different text"));
    assert!(kept_st.contains(&"Outer"));
    assert!(kept_st.contains(&"Deep"));
}
