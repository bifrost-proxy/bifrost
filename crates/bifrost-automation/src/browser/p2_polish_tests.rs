use std::sync::Arc;

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

use crate::browser::cdp::CdpSession;
use crate::browser::BrowserService;
use crate::computer::ComputerService;
use crate::config::{AutomationConfig, BrowserUseConfig};
use crate::policy::{AbortSwitch, AutomationScope};
use crate::repl::ReplManager;

fn minimal_png_b64(width: u32, height: u32) -> String {
    // Valid 24+ byte PNG header + IHDR chunk sufficient for decode_png_dimensions_base64.
    let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    bytes.extend_from_slice(&13u32.to_be_bytes());
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&[8, 6, 0, 0, 0]); // bit depth, color type, compression, filter, interlace
    bytes.extend_from_slice(&0u32.to_be_bytes()); // CRC placeholder
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

async fn start_mock_cdp_browser<F>(handler: F) -> (String, Arc<Mutex<Vec<(String, Value)>>>)
where
    F: Fn(&str, &Value) -> std::result::Result<Value, String> + Send + Sync + 'static,
{
    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_port = ws_listener.local_addr().unwrap().port();
    let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_port = http_listener.local_addr().unwrap().port();

    let log: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let log_ws = Arc::clone(&log);
    let handler = Arc::new(handler);

    tokio::spawn(async move {
        while let Ok((stream, _)) = ws_listener.accept().await {
            let log_c = Arc::clone(&log_ws);
            let h = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                while let Some(Ok(Message::Text(raw))) = ws.next().await {
                    let req: Value = serde_json::from_str(&raw).unwrap();
                    let id = req["id"].as_u64().unwrap();
                    let method = req["method"].as_str().unwrap_or("").to_string();
                    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                    log_c.lock().push((method.clone(), params.clone()));
                    let resp = match h(&method, &params) {
                        Ok(result) => json!({ "id": id, "result": result }),
                        Err(msg) => {
                            json!({ "id": id, "error": { "code": -32000, "message": msg } })
                        }
                    };
                    let _ = ws.send(Message::Text(resp.to_string().into())).await;
                }
            });
        }
    });

    tokio::spawn(async move {
        let tabs_body = json!([{
            "id": "tab-p2",
            "type": "page",
            "title": "P2 Test Page",
            "url": "https://example.test/app",
            "webSocketDebuggerUrl": format!("ws://127.0.0.1:{ws_port}/devtools/page/tab-p2")
        }])
        .to_string();
        let ver_body = json!({
            "Browser": "Chrome/132.0.0.0",
            "webSocketDebuggerUrl": format!("ws://127.0.0.1:{ws_port}/devtools/browser/main")
        })
        .to_string();
        while let Ok((mut sock, _)) = http_listener.accept().await {
            let tabs_json = tabs_body.clone();
            let ver_json = ver_body.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let body = if req_str.contains("/json/version") {
                    ver_json
                } else {
                    tabs_json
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

    (format!("http://127.0.0.1:{http_port}"), log)
}

#[tokio::test]
async fn closed_shadow_dom_fallback_covers_click_hover_set_value_wait_for_extract_and_fast_path() {
    let closed_doc = json!({
        "root": {
            "nodeId": 1,
            "children": [
                {
                    "nodeId": 2,
                    "shadowRoots": [
                        { "nodeId": 10, "shadowRootType": "user-agent", "children": [] },
                        { "nodeId": 11, "shadowRootType": "open", "children": [] },
                        { "nodeId": 12, "shadowRootType": "closed", "children": [] }
                    ]
                }
            ]
        }
    });

    let doc_clone = closed_doc.clone();
    let (endpoint, log) = start_mock_cdp_browser(move |method, params| match method {
        "Runtime.evaluate" => {
            let expr = params["expression"].as_str().unwrap_or("");
            if expr == "document.visibilityState" {
                return Ok(json!({ "result": { "value": "visible" } }));
            }
            if expr.contains("document.activeElement") {
                return Ok(json!({ "result": { "value": { "tag": "input", "id": "closed-in", "value": "abc" } } }));
            }
            // Fast path: #light-btn hits directly without touching DOM.getDocument
            if expr.contains("\"#light-btn\"") {
                if params.get("returnByValue").and_then(Value::as_bool) == Some(false) {
                    return Ok(json!({ "result": { "type": "object", "objectId": "obj-light" } }));
                }
                return Ok(json!({
                    "result": {
                        "value": {
                            "ok": true, "ready": true, "found": true, "occluded": false,
                            "click_x": 50.0, "click_y": 60.0, "x": 40.0, "y": 50.0, "width": 20.0, "height": 20.0
                        }
                    }
                }));
            }
            // Invalid selector syntax throws SyntaxError on fast path (must NOT fallback to DOM.getDocument)
            if expr.contains("\"###invalid\"") {
                return Ok(json!({
                    "exceptionDetails": { "text": "SyntaxError: Failed to execute 'querySelector'" }
                }));
            }
            // Missing selector with cross-origin iframe hint
            if expr.contains("\"#xorigin-only\"") {
                return Ok(json!({
                    "result": {
                        "value": {
                            "ok": false, "ready": false, "found": false, "occluded": false,
                            "cross_origin_iframes": 2, "reason": "element not found"
                        }
                    }
                }));
            }
            // Closed-shadow targets miss JS querySelectorDeep
            if params.get("returnByValue").and_then(Value::as_bool) == Some(false) {
                return Ok(json!({ "result": { "type": "object", "subtype": "null", "value": null } }));
            }
            if expr.contains("getViewportRectDeep") {
                return Ok(json!({ "result": { "value": null } }));
            }
            if expr.contains("DOM_CLICK") || expr.contains("selector not found") {
                return Ok(json!({ "result": { "value": { "found": false, "reason": "selector not found" } } }));
            }
            if expr.contains("visible") && expr.contains("querySelectorDeep") {
                return Ok(json!({ "result": { "value": { "found": false, "visible": false } } }));
            }
            if expr.contains("__bifrostRootOverride") {
                return Ok(json!({ "result": { "value": { "found": false } } }));
            }
            Ok(json!({
                "result": {
                    "value": {
                        "ok": false, "ready": false, "found": false, "occluded": false,
                        "cross_origin_iframes": 0, "reason": "element not found"
                    }
                }
            }))
        }
        "DOM.getDocument" => {
            assert_eq!(params["depth"], -1);
            assert_eq!(params["pierce"], true);
            Ok(doc_clone.clone())
        }
        "DOM.querySelector" => {
            let nid = params["nodeId"].as_i64().unwrap_or(0);
            let sel = params["selector"].as_str().unwrap_or("");
            if nid == 12 && sel == "#closed-btn" {
                Ok(json!({ "nodeId": 201 }))
            } else if nid == 12 && sel == "#closed-input" {
                Ok(json!({ "nodeId": 202 }))
            } else if nid == 12 && sel == "#closed-article" {
                Ok(json!({ "nodeId": 203 }))
            } else if sel == "[bad=syntax" {
                Err("DOMException: '[bad=syntax' is not a valid selector".to_string())
            } else {
                Ok(json!({ "nodeId": 0 }))
            }
        }
        "DOM.resolveNode" => {
            let nid = params["nodeId"].as_i64().unwrap_or(0);
            match nid {
                201 => Ok(json!({ "object": { "objectId": "obj-closed-btn" } })),
                202 => Ok(json!({ "object": { "objectId": "obj-closed-input" } })),
                203 => Ok(json!({ "object": { "objectId": "obj-closed-article" } })),
                _ => Ok(json!({ "object": {} })),
            }
        }
        "Runtime.callFunctionOn" => {
            let oid = params["objectId"].as_str().unwrap_or("");
            let decl = params["functionDeclaration"].as_str().unwrap_or("");
            if decl.contains("click_x") {
                return Ok(json!({
                    "result": {
                        "value": {
                            "ok": true, "ready": true, "found": true, "occluded": false,
                            "click_x": 150.0, "click_y": 240.0, "x": 120.0, "y": 220.0, "width": 60.0, "height": 40.0
                        }
                    }
                }));
            }
            if decl.contains("getViewportRectDeep") {
                return Ok(json!({
                    "result": { "value": { "x": 150.0, "y": 240.0, "width": 60.0, "height": 40.0 } }
                }));
            }
            if decl.contains("buttonCode") {
                return Ok(json!({ "result": { "value": { "found": true, "tag": "button" } } }));
            }
            if decl.contains("visible: visible") {
                return Ok(json!({ "result": { "value": { "found": true, "visible": true } } }));
            }
            if decl.contains("HTMLInputElement") {
                return Ok(json!({ "result": { "value": { "kind": "input", "value": "secret-val" } } }));
            }
            if decl.contains("__bifrostRootOverride") {
                return Ok(json!({
                    "result": {
                        "value": {
                            "found": true,
                            "title": "Closed Article",
                            "url": "https://example.test/app",
                            "markdown": "Inside closed shadow",
                            "text": "Inside closed shadow",
                            "total_markdown_chars": 20,
                            "total_text_chars": 20,
                            "headings": [],
                            "total_headings": 0,
                            "links": [],
                            "total_links": 0,
                            "skipped_iframes": 0,
                            "truncated": false
                        }
                    }
                }));
            }
            let _ = oid;
            Ok(json!({ "result": { "value": null } }))
        }
        _ => Ok(json!({})),
    })
    .await;

    let dir = tempdir().unwrap();
    let cfg = AutomationConfig {
        browser_use: BrowserUseConfig {
            enabled: true,
            cdp_endpoint: Some(endpoint),
            ..Default::default()
        },
        ..Default::default()
    };
    let svc = BrowserService::new(AbortSwitch::new());

    // 1. Fast path on light DOM must NEVER invoke DOM.getDocument
    let light_click = svc
        .execute_command(
            "click",
            &json!({ "selector": "#light-btn" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(light_click["clicked"]["x"], 50.0);
    assert!(
        !log.lock().iter().any(|(m, _)| m == "DOM.getDocument"),
        "fast path must not call DOM.getDocument"
    );

    // 2. Invalid CSS selector syntax must NOT fall back to DOM.getDocument
    let invalid = svc
        .execute_command(
            "set_value",
            &json!({ "selector": "###invalid", "value": "x" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert!(
        invalid.to_string().contains("SyntaxError")
            || invalid.to_string().contains("invalid selector"),
        "got: {invalid}"
    );
    assert!(
        !log.lock().iter().any(|(m, _)| m == "DOM.getDocument"),
        "SyntaxError must not trigger Closed Shadow DOM fallback"
    );

    // 3. Closed Shadow DOM click (normal + force), hover, scroll, set_value, wait_for, extract_content
    let clk = svc
        .execute_command(
            "click",
            &json!({ "selector": "#closed-btn" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(clk["clicked"]["x"], 150.0);
    assert_eq!(clk["clicked"]["y"], 240.0);
    assert!(log.lock().iter().any(|(m, _)| m == "DOM.getDocument"));
    assert!(log.lock().iter().any(|(m, p)| m == "DOM.querySelector"
        && p["nodeId"] == 12
        && p["selector"] == "#closed-btn"));

    let force_clk = svc
        .execute_command(
            "click",
            &json!({ "selector": "#closed-btn", "force": true }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(force_clk["clicked"]["method"], "dom_force");

    let hov = svc
        .execute_command(
            "hover",
            &json!({ "selector": "#closed-btn" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(hov["hovered"]["x"], 150.0);

    let scr = svc
        .execute_command(
            "scroll",
            &json!({ "selector": "#closed-btn", "direction": "down", "amount": 120 }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(scr["scrolled"]["x"], 150.0);

    let sv = svc
        .execute_command(
            "set_value",
            &json!({ "selector": "#closed-input", "value": "secret-val" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(sv["detail"]["value"], "secret-val");

    let wf = svc
        .execute_command(
            "wait_for",
            &json!({ "selector": "#closed-btn", "timeout_ms": 500 }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(wf["matched"], true);

    let ext = svc
        .execute_command(
            "extract_content",
            &json!({ "selector": "#closed-article" }),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(ext["markdown"], "Inside closed shadow");

    // 4. Cross-origin iframe diagnostic stays intact when closed shadow also misses
    let xerr = svc
        .execute_command(
            "click",
            &json!({ "selector": "#xorigin-only", "timeout_ms": 50 }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(xerr.error_code(), "ELEMENT_NOT_FOUND");
    assert!(xerr.to_string().contains("cross-origin iframe"));

    // A missing selector should not request the document on every animation poll.
    log.lock().clear();
    let timeout = svc
        .execute_command(
            "wait_for",
            &json!({"selector":"#absent","timeout_ms":350,"interval_ms":20}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert!(timeout.to_string().contains("timed out"), "{timeout}");
    {
        let entries = log.lock();
        let scans = entries
            .iter()
            .filter(|(m, _)| m == "DOM.getDocument")
            .count();
        assert!((1..=2).contains(&scans), "{scans} full scans");
    }

    // 5. Missing selector in closed shadow returns NotFound
    let miss = svc
        .execute_command(
            "set_value",
            &json!({ "selector": "#does-not-exist", "value": "x", "timeout_ms": 50 }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert!(miss.to_string().contains("not found") || miss.to_string().contains("matched"));
}

#[tokio::test]
async fn type_text_dispatch_key_events_default_vs_enabled_and_repl_aliases() {
    let (endpoint, log) = start_mock_cdp_browser(move |method, params| match method {
        "Runtime.evaluate" => {
            let expr = params["expression"].as_str().unwrap_or("");
            if expr.contains("document.activeElement") {
                return Ok(json!({ "result": { "value": { "tag": "canvas", "id": "term", "value": null } } }));
            }
            Ok(json!({ "result": { "value": null } }))
        }
        _ => Ok(json!({})),
    })
    .await;

    let dir = tempdir().unwrap();
    let cfg = AutomationConfig {
        browser_use: BrowserUseConfig {
            enabled: true,
            cdp_endpoint: Some(endpoint.clone()),
            ..Default::default()
        },
        ..Default::default()
    };
    let svc = Arc::new(BrowserService::new(AbortSwitch::new()));

    // 1. Default behavior: dispatch_key_events=false uses Input.insertText fast path
    let def_res = svc
        .execute_command(
            "type_text",
            &json!({ "text": "echo hi" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(def_res["typed_chars"], 7);
    assert!(def_res.get("dispatch_key_events").is_none());
    {
        let entries = log.lock();
        assert!(entries
            .iter()
            .any(|(m, p)| m == "Input.insertText" && p["text"] == "echo hi"));
        assert!(!entries.iter().any(|(m, _)| m == "Input.dispatchKeyEvent"));
    }

    // 2. Explicit dispatch_key_events: true dispatches per-char keyDown + keyUp
    log.lock().clear();
    let key_res = svc
        .execute_command(
            "type_text",
            &json!({ "text": "ls -a\r\n\tA!你", "dispatch_key_events": true }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(key_res["dispatch_key_events"], true);
    // "ls -a" (5) + "\r\n" (1 Enter) + "\t" (1 Tab) + "A" (1) + "!" (1) + "你" (1) = 10 keys
    assert_eq!(key_res["dispatched_events"], 10);
    {
        let entries = log.lock();
        assert!(!entries.iter().any(|(m, _)| m == "Input.insertText"));
        let key_events: Vec<&Value> = entries
            .iter()
            .filter(|(m, _)| m == "Input.dispatchKeyEvent")
            .map(|(_, p)| p)
            .collect();
        assert_eq!(key_events.len(), 24);
        assert_eq!(key_res["typed_chars"], 11);
        for start in [14, 18] {
            assert_eq!(key_events[start]["key"], "Shift");
            assert_eq!(key_events[start]["type"], "rawKeyDown");
            assert_eq!(key_events[start + 3]["key"], "Shift");
            assert_eq!(key_events[start + 3]["type"], "keyUp");
        }
        let key_events: Vec<_> = key_events
            .into_iter()
            .filter(|e| e["key"] != "Shift")
            .collect();
        assert_eq!(key_events.len(), 20);

        // Check '-' (index 3 -> keyDown at 6)
        assert_eq!(key_events[6]["type"], "keyDown");
        assert_eq!(key_events[6]["key"], "-");
        assert_eq!(key_events[6]["code"], "Minus");
        assert_eq!(key_events[6]["windowsVirtualKeyCode"], 189);
        assert_eq!(key_events[6]["text"], "-");

        // Check '\r\n' collapsed to single Enter (index 5 -> keyDown at 10, keyUp at 11)
        assert_eq!(key_events[10]["type"], "keyDown");
        assert_eq!(key_events[10]["key"], "Enter");
        assert_eq!(key_events[10]["code"], "Enter");
        assert_eq!(key_events[10]["windowsVirtualKeyCode"], 13);
        assert_eq!(key_events[10]["text"], "\r");
        assert_eq!(key_events[11]["type"], "keyUp");
        assert_eq!(key_events[11]["key"], "Enter");

        // Check '\t' -> Tab with no text (index 6 -> keyDown at 12)
        assert_eq!(key_events[12]["key"], "Tab");
        assert_eq!(key_events[12]["windowsVirtualKeyCode"], 9);
        assert!(key_events[12].get("text").is_none());

        // Check 'A' -> Shift modifier 8 (index 7 -> keyDown at 14)
        assert_eq!(key_events[14]["key"], "A");
        assert_eq!(key_events[14]["code"], "KeyA");
        assert_eq!(key_events[14]["modifiers"], 8);
        assert_eq!(key_events[14]["text"], "A");

        // Check '!' -> Digit1 + Shift modifier 8 (index 8 -> keyDown at 16)
        assert_eq!(key_events[16]["key"], "!");
        assert_eq!(key_events[16]["code"], "Digit1");
        assert_eq!(key_events[16]["modifiers"], 8);

        // Check '你' -> Unicode text (index 9 -> keyDown at 18)
        assert_eq!(key_events[18]["key"], "你");
        assert_eq!(key_events[18]["text"], "你");
        assert_eq!(key_events[18]["windowsVirtualKeyCode"], 0);
    }

    // 3. REPL camelCase alias `dispatchKeyEvents: true` works identically
    log.lock().clear();
    let repl = ReplManager::new(
        dir.path().to_path_buf(),
        None,
        Arc::new(parking_lot::RwLock::new(cfg.clone())),
        AbortSwitch::new(),
        Arc::new(ComputerService::with_default_backend(AbortSwitch::new())),
        Arc::clone(&svc),
    );
    let eval_res = repl
        .execute_repl(
            &json!({
                "session_id": "p2-type",
                "code": "browser.typeText('ok\\n', { dispatchKeyEvents: true })",
                "timeout_ms": 5_000,
                "endpoint": endpoint,
            }),
            AutomationScope::None,
            AutomationScope::Control,
        )
        .await
        .unwrap();
    assert_eq!(eval_res["value"]["dispatch_key_events"], true);
    assert_eq!(eval_res["value"]["dispatched_events"], 3);
    assert!(log
        .lock()
        .iter()
        .any(|(m, p)| m == "Input.dispatchKeyEvent" && p["key"] == "Enter"));
    assert!(!log.lock().iter().any(|(m, _)| m == "Input.insertText"));
}

#[tokio::test]
async fn browser_screenshot_aligns_scaling_and_cropping_metadata_across_cdp_and_repl() {
    let (endpoint, log) = start_mock_cdp_browser(move |method, params| match method {
        "Runtime.evaluate" => {
            let expr = params["expression"].as_str().unwrap_or("");
            if expr.contains("window.devicePixelRatio") {
                return Ok(json!({
                    "result": {
                        "value": {
                            "w": 1440.0,
                            "h": 900.0,
                            "dpr": 2.0,
                            "sx": 0.0,
                            "sy": 120.0,
                            "docW": 1440.0,
                            "docH": 3600.0
                        }
                    }
                }));
            }
            Ok(json!({ "result": { "value": null } }))
        }
        "Page.captureScreenshot" => {
            let (pw, ph) = if let Some(clip) = params.get("clip").and_then(Value::as_object) {
                let cw = clip["width"].as_f64().unwrap_or(1440.0);
                let ch = clip["height"].as_f64().unwrap_or(900.0);
                let sc = clip["scale"].as_f64().unwrap_or(1.0);
                (
                    (cw * 2.0 * sc).round() as u32,
                    (ch * 2.0 * sc).round() as u32,
                )
            } else if params.get("captureBeyondViewport").and_then(Value::as_bool) == Some(true) {
                (2880, 7200)
            } else {
                (2880, 1800)
            };
            Ok(json!({ "data": minimal_png_b64(pw, ph) }))
        }
        _ => Ok(json!({})),
    })
    .await;

    let dir = tempdir().unwrap();
    let cfg = AutomationConfig {
        browser_use: BrowserUseConfig {
            enabled: true,
            cdp_endpoint: Some(endpoint.clone()),
            ..Default::default()
        },
        ..Default::default()
    };
    let svc = Arc::new(BrowserService::new(AbortSwitch::new()));

    // 1. Default screenshot: backward compatible + aligned image/viewport/origin metadata
    let native = svc
        .execute_command(
            "screenshot",
            &json!({}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(native["width"], 2880);
    assert_eq!(native["height"], 1800);
    assert_eq!(native["image_width"], 2880);
    assert_eq!(native["image_height"], 1800);
    assert_eq!(native["viewport_width"], 1440.0);
    assert_eq!(native["viewport_height"], 900.0);
    assert_eq!(native["logical_width"], 1440.0);
    assert_eq!(native["logical_height"], 900.0);
    assert_eq!(native["origin_x"], 0.0);
    assert_eq!(native["origin_y"], 0.0);
    assert_eq!(native["scale_x"], 2.0);
    assert_eq!(native["scale_y"], 2.0);
    assert_eq!(native["device_pixel_ratio"], 2.0);
    assert_eq!(native["coordinate_space"], "css_viewport");
    assert!(native.get("region").is_none());
    assert!(native.get("clip").is_none());

    // 2. Stage-1 coarse localization with max_width=1920
    let coarse = svc
        .execute_command(
            "screenshot",
            &json!({ "max_width": 1920 }),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(coarse["image_width"], 1920);
    assert_eq!(coarse["image_height"], 1200);
    assert_eq!(coarse["viewport_width"], 1440.0);
    assert_eq!(coarse["viewport_height"], 900.0);
    assert_eq!(coarse["max_width"], 1920);
    assert!((coarse["scale_x"].as_f64().unwrap() - (1920.0 / 1440.0)).abs() < 1e-6);
    assert!((coarse["scale_y"].as_f64().unwrap() - (1200.0 / 900.0)).abs() < 1e-6);

    // 3. Stage-2 1:1 native crop with region CSV
    let crop = svc
        .execute_command(
            "screenshot",
            &json!({ "region": "500,300,320,200" }),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(crop["image_width"], 640);
    assert_eq!(crop["image_height"], 400);
    assert_eq!(crop["viewport_width"], 1440.0);
    assert_eq!(crop["viewport_height"], 900.0);
    assert_eq!(crop["origin_x"], 500.0);
    assert_eq!(crop["origin_y"], 300.0);
    assert_eq!(crop["logical_width"], 320.0);
    assert_eq!(crop["logical_height"], 200.0);
    assert_eq!(crop["scale_x"], 2.0);
    assert_eq!(crop["scale_y"], 2.0);
    assert_eq!(crop["region"]["x"], 500.0);
    assert_eq!(crop["clip"]["width"], 320.0);
    assert!(log.lock().iter().any(|(m, p)| {
        m == "Page.captureScreenshot"
            && p["clip"]["x"] == 500.0
            && p["clip"]["y"] == 420.0
            && p["clip"]["width"] == 320.0
    }));

    // 4. Full-page with max_width=1920 preserves accurate downscaled scale_x/scale_y
    let full_scaled = svc
        .execute_command(
            "screenshot",
            &json!({ "full_page": true, "max_width": 1920 }),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(full_scaled["coordinate_space"], "css_document");
    assert_eq!(full_scaled["scroll_y"], 120.0);
    assert_eq!(full_scaled["image_width"], 1920);
    assert_eq!(full_scaled["image_height"], 4800);
    assert_eq!(full_scaled["logical_width"], 1440.0);
    assert_eq!(full_scaled["logical_height"], 3600.0);
    assert_eq!(full_scaled["viewport_width"], 1440.0);
    assert_eq!(full_scaled["viewport_height"], 900.0);
    assert!((full_scaled["scale_x"].as_f64().unwrap() - (1920.0 / 1440.0)).abs() < 1e-6);

    // 5. REPL browser.screenshot preserves metadata after lifting base64 image
    let repl = ReplManager::new(
        dir.path().to_path_buf(),
        None,
        Arc::new(parking_lot::RwLock::new(cfg.clone())),
        AbortSwitch::new(),
        Arc::new(ComputerService::with_default_backend(AbortSwitch::new())),
        Arc::clone(&svc),
    );
    let repl_shot = repl
        .execute_repl(
            &json!({
                "session_id": "p2-shot",
                "code": "browser.screenshot({ region: { x: 100, y: 50, width: 200, height: 100 } })",
                "timeout_ms": 5_000,
                "endpoint": endpoint,
            }),
            AutomationScope::None,
            AutomationScope::Observe,
        )
        .await
        .unwrap();
    assert_eq!(repl_shot["images"].as_array().unwrap().len(), 1);
    assert_eq!(repl_shot["value"]["image_width"], 400);
    assert_eq!(repl_shot["value"]["image_height"], 200);
    assert_eq!(repl_shot["value"]["origin_x"], 100.0);
    assert_eq!(repl_shot["value"]["origin_y"], 50.0);
    assert_eq!(repl_shot["value"]["scale_x"], 2.0);
    assert_eq!(repl_shot["value"]["region"]["width"], 200.0);
    assert_eq!(repl_shot["value"]["clip"]["height"], 100.0);

    // 6. Direct CdpSession::type_text_key_events stops cleanly when dialog is pending
    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_url = format!(
        "ws://127.0.0.1:{}/devtools/page/dlg-stop",
        ws_listener.local_addr().unwrap().port()
    );
    tokio::spawn(async move {
        if let Ok((stream, _)) = ws_listener.accept().await {
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let mut count = 0usize;
            while let Some(Ok(Message::Text(raw))) = ws.next().await {
                let req: Value = serde_json::from_str(&raw).unwrap();
                let id = req["id"].as_u64().unwrap();
                let method = req["method"].as_str().unwrap_or("");
                if method == "Input.dispatchKeyEvent" {
                    count += 1;
                    if count == 1 {
                        let evt = json!({
                            "method": "Page.javascriptDialogOpening",
                            "params": { "message": "boom", "type": "alert" }
                        });
                        let _ = ws.send(Message::Text(evt.to_string().into())).await;
                    }
                }
                let resp = json!({ "id": id, "result": {} });
                let _ = ws.send(Message::Text(resp.to_string().into())).await;
            }
        }
    });
    let mut sess = CdpSession::connect(&ws_url).await.unwrap();
    let interrupted = super::cdp_actions::dispatch_tab_command(
        &mut sess,
        "type_text",
        "dlg-stop",
        &json!({"dispatch_key_events":true,"text":"abc"}),
        &Default::default(),
    )
    .await
    .unwrap();
    assert_eq!(interrupted["status"], "partial");
    assert_eq!(interrupted["requested_chars"], 3);
    assert_eq!(interrupted["typed_chars"], 0);
    assert_eq!(interrupted["pending_dialog"]["message"], "boom");
    assert_eq!(sess.type_text_key_events("abc").await.unwrap(), 0);
    assert_eq!(
        interrupted["dispatched_events"], 1,
        "must stop dispatching keys once dialog opens"
    );
}

#[tokio::test]
async fn closed_shadow_and_key_event_error_branches_are_handled_cleanly() {
    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_url = format!(
        "ws://127.0.0.1:{}/devtools/page/err-paths",
        ws_listener.local_addr().unwrap().port()
    );
    let mode = Arc::new(Mutex::new("syntax_err".to_string()));
    let mode_srv = Arc::clone(&mode);

    tokio::spawn(async move {
        if let Ok((stream, _)) = ws_listener.accept().await {
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            while let Some(Ok(Message::Text(raw))) = ws.next().await {
                let req: Value = serde_json::from_str(&raw).unwrap();
                let id = req["id"].as_u64().unwrap();
                let method = req["method"].as_str().unwrap_or("");
                let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                let cur = mode_srv.lock().clone();
                let resp = match method {
                    "Runtime.evaluate" if cur == "call_exc" => {
                        json!({"id":id,"result":{"result":{"objectId":"obj-1"}}})
                    }
                    "DOM.getDocument" => match cur.as_str() {
                        "doc_err" => {
                            json!({ "id": id, "error": { "code": -32000, "message": "DOM unavailable" } })
                        }
                        "no_root" => json!({ "id": id, "result": {} }),
                        "no_closed" => {
                            json!({ "id": id, "result": { "root": { "nodeId": 1, "children": [] } } })
                        }
                        _ => json!({
                            "id": id,
                            "result": {
                                "root": {
                                    "nodeId": 1,
                                    "shadowRoots": [
                                        { "nodeId": 10, "shadowRootType": "closed" },
                                        { "nodeId": 11, "shadowRootType": "closed" }
                                    ]
                                }
                            }
                        }),
                    },
                    "DOM.querySelector" => match cur.as_str() {
                        "syntax_err" => {
                            json!({ "id": id, "error": { "code": -32000, "message": "not a valid selector" } })
                        }
                        "detached_then_resolve_err" => {
                            if params["nodeId"] == 10 {
                                json!({ "id": id, "error": { "code": -32000, "message": "node vanished" } })
                            } else {
                                json!({ "id": id, "result": { "nodeId": 55 } })
                            }
                        }
                        _ => json!({ "id": id, "result": { "nodeId": 0 } }),
                    },
                    "DOM.resolveNode" => {
                        json!({ "id": id, "error": { "code": -32000, "message": "resolve failed" } })
                    }
                    "Runtime.callFunctionOn" => match cur.as_str() {
                        "call_exc" => json!({
                            "id": id,
                            "result": { "exceptionDetails": { "text": "ReferenceError: boom" } }
                        }),
                        "call_null" => json!({
                            "id": id,
                            "result": { "result": { "value": { "found": false, "reason": "detached" } } }
                        }),
                        _ => json!({ "id": id, "result": { "result": { "value": null } } }),
                    },
                    _ => json!({ "id": id, "result": {} }),
                };
                let _ = ws.send(Message::Text(resp.to_string().into())).await;
            }
        }
    });

    let mut sess = CdpSession::connect(&ws_url).await.unwrap();

    // Blank selector returns Ok(None) immediately
    assert_eq!(
        sess.resolve_closed_shadow_selector_object_id("   ")
            .await
            .unwrap(),
        None
    );

    // Invalid selector error from DOM.querySelector propagates
    let err = sess
        .resolve_closed_shadow_selector_object_id("[bad")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("invalid selector"));

    // DOM.getDocument error, missing root, no closed roots, and detached/resolve errors degrade to Ok(None)
    for m in [
        "doc_err",
        "no_root",
        "no_closed",
        "detached_then_resolve_err",
    ] {
        *mode.lock() = m.to_string();
        assert_eq!(
            sess.resolve_closed_shadow_selector_object_id("#x")
                .await
                .unwrap(),
            None,
            "mode={m}"
        );
    }

    // callFunctionOn exceptionDetails & non-found branches across all closed-shadow helpers
    *mode.lock() = "call_exc".to_string();
    assert!(sess
        .run_pointer_fallback(Some("#a"), None, "throw new Error()")
        .await
        .is_err());
    assert!(sess
        .run_pointer_fallback(None, Some("#b"), "throw new Error()")
        .await
        .is_err());
    assert!(sess.probe_object_actionability("obj-1").await.is_err());
    assert!(sess.resolve_object_viewport_center("obj-1").await.is_err());
    assert!(sess.probe_object_visibility("obj-1").await.is_err());
    assert!(sess
        .click_object_dom("obj-1", 1.0, 2.0, 0, 1)
        .await
        .is_err());
    assert!(sess
        .extract_content_from_object("obj-1", 500)
        .await
        .is_err());

    *mode.lock() = "call_null".to_string();
    assert_eq!(
        sess.resolve_object_viewport_center("obj-1").await.unwrap(),
        None
    );
    assert_eq!(
        sess.click_object_dom("obj-1", 1.0, 2.0, 0, 1)
            .await
            .unwrap(),
        Some("detached".to_string())
    );
}
