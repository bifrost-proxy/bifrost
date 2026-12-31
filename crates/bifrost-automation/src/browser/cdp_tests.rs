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
            host_version: None,
            expected_host_version: None,
            host_version_mismatch: false,
            host_version_warning: None,
            recommended_action: String::new(),
            chrome_store_codex_url: String::new(),
            edge_addons_codex_url: String::new(),
        },
        setup_guidance: "ok".into(),
        auto_recovery: None,
        recommended_actions: vec![],
        next_steps: vec![],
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

#[test]
fn parse_dom_snapshot_bounds_handles_scroll_nested_iframes_cycles_and_invalid_entries() {
    use crate::browser::cdp_ax::{ax_nodes_contain_iframe, parse_dom_snapshot_bounds};

    assert!(parse_dom_snapshot_bounds(&json!({})).is_none());
    let empty = parse_dom_snapshot_bounds(&json!({ "documents": [] })).unwrap();
    assert!(empty.root_frame_id.is_none());
    assert!(empty.child_frame_ids.is_empty());
    assert!(empty.bounds_by_backend_id.is_empty());

    let snapshot = json!({
        "strings": ["root-frame", "child-frame-1", "child-frame-2"],
        "documents": [
            {
                "frameId": 0,
                "scrollOffsetX": 10.0,
                "scrollOffsetY": 25.0,
                "nodes": {
                    "backendNodeId": [0, 101, 102, 103, -5],
                    "contentDocumentIndex": {
                        "index": [2, 3, 99],
                        "value": [1, 2, 0]
                    }
                },
                "layout": {
                    "nodeIndex": [1, 2, 4, 1],
                    "bounds": [
                        [50.0, 100.0, 120.0, 30.0],
                        [200.0, 300.0, 400.0, 200.0],
                        [10.0, 10.0, 0.0, 0.0],
                        [999.0, 999.0, 10.0, 10.0]
                    ]
                }
            },
            {
                "frameId": 1,
                "scrollOffsetX": 5.0,
                "scrollOffsetY": 15.0,
                "nodes": {
                    "backendNodeId": [201],
                    "contentDocumentIndex": { "index": [0], "value": [0] }
                },
                "layout": {
                    "nodeIndex": [0],
                    "bounds": [[20.0, 40.0, 80.0, 24.0]]
                }
            },
            {
                "frameId": "direct-string-frame",
                "scrollOffsetX": 0.0,
                "scrollOffsetY": 0.0,
                "nodes": { "backendNodeId": [301] },
                "layout": {
                    "nodeIndex": [0],
                    "bounds": [[5.0, 6.0, 50.0, 20.0]]
                }
            }
        ]
    });

    let parsed = parse_dom_snapshot_bounds(&snapshot).unwrap();
    assert_eq!(parsed.root_frame_id.as_deref(), Some("root-frame"));
    assert_eq!(
        parsed.child_frame_ids,
        vec![
            "child-frame-1".to_string(),
            "direct-string-frame".to_string()
        ]
    );
    // Node 101 in root: (50 - 10, 100 - 25) = (40, 75); duplicate layout entry ignored
    let r101 = parsed.bounds_by_backend_id.get(&101).unwrap();
    assert_eq!(
        (r101.x, r101.y, r101.width, r101.height),
        (40.0, 75.0, 120.0, 30.0)
    );
    // Child doc 1 origin = (0 + 200 - 10, 0 + 300 - 25) = (190, 275)
    // Node 201 in child doc 1: (190 + 20 - 5, 275 + 40 - 15) = (205, 300)
    let r201 = parsed.bounds_by_backend_id.get(&201).unwrap();
    assert_eq!(
        (r201.x, r201.y, r201.width, r201.height),
        (205.0, 300.0, 80.0, 24.0)
    );
    // Child doc 2 owner node 3 had no rect -> origin = (-10, -25), node 301 -> (-5, -19)
    let r301 = parsed.bounds_by_backend_id.get(&301).unwrap();
    assert_eq!(
        (r301.x, r301.y, r301.width, r301.height),
        (-5.0, -19.0, 50.0, 20.0)
    );
    assert!(!parsed.bounds_by_backend_id.contains_key(&-5));

    assert!(!ax_nodes_contain_iframe(&[
        json!({"role": {"value": "button"}}),
        json!({"role": {"value": "RootWebArea"}}),
    ]));
    assert!(ax_nodes_contain_iframe(&[
        json!({"role": {"value": "Iframe"}}),
    ]));
    assert!(ax_nodes_contain_iframe(&[
        json!({"role": {"value": "IframePresentational"}}),
    ]));
}

#[test]
fn domain_not_enabled_retry_budget_and_compact_host_version_helpers_cover_all_branches() {
    use crate::browser::cdp::is_domain_not_enabled_error;
    use crate::browser::cdp_observability::{
        build_compact_browser_status, is_timeout_error, should_retry_broken_session,
        tab_op_timeout_for, DEFAULT_TAB_OP_TIMEOUT,
    };
    use crate::browser::extension::{BridgeProtocolMode, ExtensionBridgeStatus};
    use crate::browser::BrowserStatusReport;
    use crate::config::AutomationError;

    assert!(is_domain_not_enabled_error(&AutomationError::BrowserCdp(
        "Accessibility agent is not enabled".into()
    )));
    assert!(is_domain_not_enabled_error(&AutomationError::BrowserCdp(
        "DOM domain has not been enabled".into()
    )));
    assert!(!is_domain_not_enabled_error(&AutomationError::BrowserCdp(
        "Debugger unattached".into()
    )));

    assert!(is_timeout_error(&AutomationError::BrowserCdp(
        "extension bridge 'executeCdp' timed out".into()
    )));
    assert!(is_timeout_error(&AutomationError::BrowserCdp(
        "CDP connect timeout".into()
    )));
    assert!(!is_timeout_error(&AutomationError::BrowserCdp(
        "Debugger unattached".into()
    )));

    assert_eq!(
        tab_op_timeout_for("state", &json!({})),
        DEFAULT_TAB_OP_TIMEOUT
    );
    assert_eq!(
        tab_op_timeout_for("state", &json!({ "timeout_ms": 2000 })),
        Duration::from_millis(2000)
    );
    assert_eq!(
        tab_op_timeout_for("state", &json!({ "timeout_ms": 50 })),
        Duration::from_millis(500)
    );
    assert_eq!(
        tab_op_timeout_for("click", &json!({ "timeout_ms": 100 })),
        Duration::from_millis(15_100)
    );
    assert_eq!(
        tab_op_timeout_for("downloads", &json!({ "wait_ms": 2000 })),
        Duration::from_millis(17_000)
    );

    let detached = AutomationError::BrowserCdp("Debugger unattached".into());
    let timed_out = AutomationError::BrowserCdp("timed out".into());
    let budget = Duration::from_secs(30);
    // Timeout error never retries
    assert!(!should_retry_broken_session(
        true,
        true,
        false,
        &timed_out,
        Duration::from_millis(100),
        Duration::from_secs(29),
        budget
    ));
    // Already freshly attached on uncached extension session -> do not double-attach
    assert!(!should_retry_broken_session(
        false,
        true,
        true,
        &detached,
        Duration::from_millis(100),
        Duration::from_secs(29),
        budget
    ));
    // Already spent >= 10s -> do not amplify
    assert!(!should_retry_broken_session(
        true,
        true,
        false,
        &detached,
        Duration::from_secs(12),
        Duration::from_secs(18),
        budget
    ));
    // Insufficient remaining budget -> do not retry
    assert!(!should_retry_broken_session(
        true,
        true,
        false,
        &detached,
        Duration::from_secs(1),
        Duration::from_secs(2),
        budget
    ));
    // Fast stale-session detach with ample remaining budget -> retry once
    assert!(should_retry_broken_session(
        true,
        true,
        false,
        &detached,
        Duration::from_millis(200),
        Duration::from_secs(25),
        budget
    ));

    let report = BrowserStatusReport {
        enabled: true,
        endpoint: "extension://codex_extension".into(),
        connected: true,
        connection_mode: "codex_extension".into(),
        browser_version: Some("Browser Extension (codex_extension)".into()),
        user_agent: None,
        open_tabs: 2,
        installed_browsers: vec![],
        devtools_active_ports: vec![],
        codex_extension_detected: true,
        extension: ExtensionBridgeStatus {
            bifrost_extension_id: String::new(),
            bifrost_extension_dir: String::new(),
            bifrost_extension_extracted: false,
            bifrost_native_host_registered: false,
            codex_extension_installed: true,
            codex_compat_enabled: true,
            codex_backup_exists: true,
            bridge_connected: true,
            bridge_mode: Some(BridgeProtocolMode::CodexCompat),
            host_version: Some("0.0.215".into()),
            expected_host_version: Some("0.0.225".into()),
            host_version_mismatch: true,
            host_version_warning: Some("Running browser-host v0.0.215 differs".into()),
            recommended_action: "refresh".into(),
            chrome_store_codex_url: String::new(),
            edge_addons_codex_url: String::new(),
        },
        setup_guidance: "Connected via codex_extension. Warning: stale host".into(),
        auto_recovery: None,
        recommended_actions: vec![],
        next_steps: vec![],
        managed_profile_dir: String::new(),
    };
    let compact = build_compact_browser_status(&report, &[], false, false).unwrap();
    assert_eq!(compact["host_version"], "0.0.215");
    assert_eq!(compact["host_version_mismatch"], true);
    assert_eq!(compact["expected_host_version"], "0.0.225");
    assert!(compact["host_version_warning"]
        .as_str()
        .unwrap()
        .contains("0.0.215"));
}

#[tokio::test]
async fn oopif_collect_ax_elements_uses_dom_snapshot_o1_bounds_with_iframe_offset() {
    use futures_util::{SinkExt, StreamExt};
    use std::collections::HashSet;
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;
    use tokio_tungstenite::tungstenite::Message;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let box_model_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let box_model_calls_srv = box_model_calls.clone();

    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        while let Some(Ok(Message::Text(txt))) = ws.next().await {
            let req: Value = serde_json::from_str(&txt).unwrap();
            let id = req["id"].as_u64().unwrap();
            let method = req["method"].as_str().unwrap_or("");
            let result = match method {
                "Target.getTargets" => json!({
                    "targetInfos": [
                        { "targetId": "oopif-frame-1", "type": "iframe", "url": "https://pay.example.com" }
                    ]
                }),
                "DOM.getFrameOwner" => json!({ "backendNodeId": 900 }),
                "DOM.resolveNode" => json!({ "object": { "objectId": "iframe-obj-900" } }),
                "Runtime.callFunctionOn" => json!({
                    "result": { "value": { "oopif_x": 50.0, "oopif_y": 80.0 } }
                }),
                "Target.attachToTarget" => json!({ "sessionId": "sid-oopif-1" }),
                "Accessibility.getFullAXTree" => json!({
                    "nodes": [
                        { "nodeId": "1", "role": { "value": "RootWebArea" }, "childIds": ["2"] },
                        { "nodeId": "2", "backendDOMNodeId": 701, "role": { "value": "button" }, "name": { "value": "Pay Now" } }
                    ]
                }),
                "DOMSnapshot.captureSnapshot" => json!({
                    "strings": ["oopif-frame-1"],
                    "documents": [{
                        "frameId": 0,
                        "scrollOffsetX": 2.0,
                        "scrollOffsetY": 4.0,
                        "nodes": { "backendNodeId": [700, 701] },
                        "layout": {
                            "nodeIndex": [1],
                            "bounds": [[12.0, 24.0, 110.0, 32.0]]
                        }
                    }]
                }),
                "DOM.getBoxModel" => {
                    box_model_calls_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    json!({})
                }
                _ => json!({}),
            };
            let reply = json!({ "id": id, "result": result });
            ws.send(Message::Text(reply.to_string().into()))
                .await
                .unwrap();
        }
    });

    let mut session = CdpSession::connect(&format!("ws://127.0.0.1:{port}/devtools/page/1"))
        .await
        .unwrap();
    let known = HashSet::new();
    let els = session
        .collect_oopif_ax_elements(&known, 8, 50, 1, true, false)
        .await
        .unwrap();
    assert_eq!(els.len(), 2);
    let btn = els
        .iter()
        .find(|e| e.role == "button")
        .expect("OOPIF button");
    let bounds = btn.bounds.as_ref().expect("OOPIF button bounds");
    // (12 - 2 + 50, 24 - 4 + 80) = (60, 100)
    assert_eq!(
        (bounds.x, bounds.y, bounds.width, bounds.height),
        (60.0, 100.0, 110.0, 32.0)
    );
    assert_eq!(
        box_model_calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "OOPIF DOMSnapshot must avoid DOM.getBoxModel fallback"
    );
    server.abort();
}
