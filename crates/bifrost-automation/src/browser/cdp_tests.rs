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
