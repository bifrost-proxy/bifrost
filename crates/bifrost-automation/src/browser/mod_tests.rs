use super::*;
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

fn sample_png_base64(width: u32, height: u32) -> String {
    let mut png = Vec::new();
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&width.to_be_bytes());
    png.extend_from_slice(&height.to_be_bytes());
    base64::engine::general_purpose::STANDARD.encode(&png)
}

struct MockCdpState {
    ws_connections: AtomicUsize,
    wait_selector_polls: AtomicUsize,
    wait_text_polls: AtomicUsize,
    drop_next_ws: AtomicUsize,
    recorded_methods: parking_lot::Mutex<Vec<String>>,
}

async fn spawn_mock_cdp_server() -> (String, Arc<MockCdpState>, tokio::task::JoinHandle<()>) {
    let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_addr = http_listener.local_addr().unwrap();
    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_addr = ws_listener.local_addr().unwrap();
    let ws_url = format!("ws://127.0.0.1:{}/devtools/page/tab-1", ws_addr.port());
    let state = Arc::new(MockCdpState {
        ws_connections: AtomicUsize::new(0),
        wait_selector_polls: AtomicUsize::new(0),
        wait_text_polls: AtomicUsize::new(0),
        drop_next_ws: AtomicUsize::new(0),
        recorded_methods: parking_lot::Mutex::new(Vec::new()),
    });
    let ws_state = Arc::clone(&state);
    let png_b64 = sample_png_base64(800, 600);

    tokio::spawn(async move {
        while let Ok((stream, _)) = ws_listener.accept().await {
            let st = Arc::clone(&ws_state);
            let png = png_b64.clone();
            tokio::spawn(async move {
                st.ws_connections.fetch_add(1, Ordering::SeqCst);
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                while let Some(Ok(Message::Text(txt))) = ws.next().await {
                    let req: Value = serde_json::from_str(&txt).unwrap();
                    let id = req["id"].as_u64().unwrap();
                    let method = req["method"].as_str().unwrap();
                    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                    st.recorded_methods.lock().push(method.to_string());

                    if st.drop_next_ws.load(Ordering::SeqCst) > 0 && method == "Runtime.evaluate" {
                        st.drop_next_ws.fetch_sub(1, Ordering::SeqCst);
                        let _ = ws.send(Message::Close(None)).await;
                        break;
                    }

                    // Chromium holds the triggering input response until the user answers.
                    if (method == "Input.dispatchMouseEvent"
                        && matches!(
                            (params["type"].as_str(), params["x"].as_f64()),
                            (Some("mouseReleased"), Some(177.0))
                                | (Some("mousePressed"), Some(178.0))
                                | (Some("mouseMoved"), Some(179.0))
                        ))
                        || (method == "Input.dispatchKeyEvent"
                            && params["type"] == "keyDown"
                            && params["key"] == "F8")
                    {
                        ws.send(Message::Text(json!({"method":"Page.javascriptDialogOpening","params":{"type":"prompt","message":"name"}}).to_string().into())).await.unwrap();
                        continue;
                    }
                    if method == "Page.navigate" {
                        for ev in [
                            json!({
                                "method": "Runtime.consoleAPICalled",
                                "params": { "type": "error", "args": [{ "value": "nav error" }], "timestamp": 1700000000000.0 }
                            }),
                            json!({
                                "method": "Browser.downloadWillBegin",
                                "params": { "guid": "g-1", "url": "https://example.com/report.csv", "suggestedFilename": "report.csv" }
                            }),
                            json!({
                                "method": "Browser.downloadProgress",
                                "params": { "guid": "g-1", "state": "completed" }
                            }),
                            json!({ "method": "Page.loadEventFired", "params": {} }),
                        ] {
                            let _ = ws.send(Message::Text(ev.to_string().into())).await;
                        }
                    } else if method == "Page.reload" {
                        let dlg_ev = json!({
                            "method": "Page.javascriptDialogOpening",
                            "params": { "type": "confirm", "message": "Leave page?", "url": "https://example.com/demo" }
                        });
                        let _ = ws.send(Message::Text(dlg_ev.to_string().into())).await;
                    }

                    let result = match method {
                        "Accessibility.getFullAXTree" => {
                            if params.get("frameId").and_then(Value::as_str) == Some("iframe-1") {
                                json!({
                                    "nodes": [{
                                        "nodeId": "f-1",
                                        "backendDOMNodeId": 201,
                                        "role": { "value": "button" },
                                        "name": { "value": "Iframe Submit" }
                                    }]
                                })
                            } else {
                                json!({
                                    "nodes": [
                                        { "nodeId": "1", "role": { "value": "RootWebArea" }, "name": { "value": "Mock Page" }, "childIds": ["2", "3"] },
                                        {
                                            "nodeId": "2",
                                            "backendDOMNodeId": 77,
                                            "role": { "value": "textbox" },
                                            "name": { "value": "Query" },
                                            "properties": [
                                                { "name": "focused", "value": { "value": true } },
                                                { "name": "placeholder", "value": { "value": "Type here" } }
                                            ]
                                        },
                                        {
                                            "nodeId": "3",
                                            "backendDOMNodeId": 88,
                                            "role": { "value": "combobox" },
                                            "name": { "value": "Country" },
                                            "properties": [{ "name": "expanded", "value": { "value": false } }]
                                        }
                                    ]
                                })
                            }
                        }
                        "Page.getFrameTree" => json!({
                            "frameTree": {
                                "frame": { "id": "main-frame" },
                                "childFrames": [{ "frame": { "id": "iframe-1" } }]
                            }
                        }),
                        "Page.captureScreenshot" => json!({ "data": png }),
                        "DOM.getBoxModel" => json!({
                            "model": {
                                "content": [10.0, 20.0, 110.0, 20.0, 110.0, 60.0, 10.0, 60.0],
                                "border": [10.0, 20.0, 110.0, 20.0, 110.0, 60.0, 10.0, 60.0]
                            }
                        }),
                        "DOM.resolveNode" => json!({ "object": { "objectId": "obj-77" } }),
                        "Runtime.callFunctionOn" => {
                            let fn_decl = params
                                .get("functionDeclaration")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            if fn_decl.contains("setSelectionRange") {
                                assert_eq!(params["arguments"][0]["value"]["text"], "hello");
                                json!({"result":{"value":{"start":5,"end":5}}})
                            } else if fn_decl.contains("selected_value") {
                                json!({ "result": { "value": { "selected_value": "us", "selected_label": "United States", "selected_index": 1 } } })
                            } else {
                                json!({ "result": { "value": { "kind": "input", "value": "hello" } } })
                            }
                        }
                        "Runtime.evaluate" => {
                            let expr = params
                                .get("expression")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            let by_val = params
                                .get("returnByValue")
                                .and_then(Value::as_bool)
                                .unwrap_or(true);
                            if !by_val {
                                if expr.contains("#missing") {
                                    json!({ "result": { "type": "object", "subtype": "null", "value": null } })
                                } else {
                                    json!({ "result": { "type": "object", "objectId": "obj-sel-1" } })
                                }
                            } else if expr == "document.readyState" {
                                json!({ "result": { "value": "complete" } })
                            } else if expr.contains("getBoundingClientRect")
                                && expr.contains("scrollIntoView")
                            {
                                if expr.contains("#missing") {
                                    json!({ "result": { "value": null } })
                                } else {
                                    json!({ "result": { "value": { "x": 150.0, "y": 250.0, "width": 80.0, "height": 30.0 } } })
                                }
                            } else if expr.contains("getComputedStyle") {
                                if expr.contains("#never") {
                                    json!({ "result": { "value": { "found": false, "visible": false } } })
                                } else {
                                    let found =
                                        st.wait_selector_polls.fetch_add(1, Ordering::SeqCst) >= 1;
                                    json!({ "result": { "value": { "found": found, "visible": found } } })
                                }
                            } else if expr.contains("innerText") {
                                let found = st.wait_text_polls.fetch_add(1, Ordering::SeqCst) >= 1;
                                json!({ "result": { "value": found } })
                            } else if expr.contains("document.readyState === 'complete'") {
                                json!({ "result": { "value": { "ready": true, "count": 3 } } })
                            } else {
                                json!({ "result": { "value": 42 } })
                            }
                        }
                        "Page.navigate" => json!({ "frameId": "f1", "loaderId": "l1" }),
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

    let handle = tokio::spawn(async move {
        while let Ok((mut sock, _)) = http_listener.accept().await {
            let ws_url = ws_url.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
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
                    json!({ "Browser": "MockChrome/130.0", "Protocol-Version": "1.3", "webSocketDebuggerUrl": ws_url }).to_string()
                } else if path.starts_with("/json/list") {
                    json!([{ "id": "tab-1", "type": "page", "title": "Mock Page", "url": "https://example.com/demo", "webSocketDebuggerUrl": ws_url }]).to_string()
                } else if path.starts_with("/json/new") {
                    json!({ "id": "tab-2", "type": "page", "title": "New Tab", "url": "https://example.com/new", "webSocketDebuggerUrl": ws_url }).to_string()
                } else {
                    "Target is closing".to_string()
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

    (
        format!("http://127.0.0.1:{}", http_addr.port()),
        state,
        handle,
    )
}

#[tokio::test]
async fn browser_service_pooled_sessions_events_and_all_bua_commands() {
    let (endpoint, mock_state, _handle) = spawn_mock_cdp_server().await;
    let dir = tempdir().unwrap();
    let mut cfg = AutomationConfig::default();
    cfg.browser_use.cdp_endpoint = Some(endpoint.clone());
    let service = BrowserService::new(AbortSwitch::new());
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

    let status = obs("status", json!({})).await.unwrap();
    assert_eq!(status["connected"], true);
    let tabs = obs("tabs", json!({})).await.unwrap();
    assert_eq!(tabs["tabs"][0]["id"], "tab-1");

    let state = obs(
        "state",
        json!({"include_screenshot": true, "include_snapshot": true}),
    )
    .await
    .unwrap();
    assert_eq!(state["is_diff"], false);
    assert_eq!(state["element_count"], 4);
    assert_eq!(state["focused_element"], 2);
    assert_eq!(state["snapshot"]["elements"][1]["placeholder"], "Type here");
    assert!(state["snapshot"]["elements"][1]["bounds"].is_object());
    assert_eq!(state["snapshot"]["elements"][3]["frame_id"], "iframe-1");
    assert_eq!(state["screenshot"]["width"], 800);
    assert_eq!(state["screenshot"]["height"], 600);

    let queried = obs(
        "state",
        json!({"query": "iframe submit", "include_snapshot": true}),
    )
    .await
    .unwrap();
    assert_eq!(queried["element_count"], 1);
    assert_eq!(queried["snapshot"]["elements"][0]["index"], 4);

    let nav = ctl(
        "navigate",
        json!({"url": "https://example.com/p2", "wait_until": "load"}),
    )
    .await
    .unwrap();
    assert_eq!(nav["result"]["loaded"], true);
    assert_eq!(nav["result"]["frameId"], "f1");
    assert_eq!(nav["result"]["console_error_count"], 1);

    let nav_none = ctl(
        "navigate",
        json!({"url": "https://example.com/p3", "wait_until": "none"}),
    )
    .await
    .unwrap();
    assert_eq!(nav_none["result"]["loaded"], false);

    let con = obs("console", json!({"level": "error", "clear": true}))
        .await
        .unwrap();
    assert_eq!(con["messages"].as_array().unwrap().len(), 2);
    assert_eq!(con["messages"][0]["text"], "nav error");
    assert_eq!(con["downloads"][0]["state"], "completed");

    ctl("cdp", json!({"method": "Page.reload", "params": {}}))
        .await
        .unwrap();
    let state_dlg = obs("state", json!({})).await.unwrap();
    assert_eq!(state_dlg["pending_dialog"]["dialog_type"], "confirm");

    let dlg_res = ctl("handle_dialog", json!({"accept": true})).await.unwrap();
    assert_eq!(dlg_res["accepted"], true);
    assert_eq!(dlg_res["dialog"]["dialog_type"], "confirm");

    // All commands so far reused 1 persistent WebSocket session!
    assert_eq!(mock_state.ws_connections.load(Ordering::SeqCst), 1);

    // Simulate abrupt WS close -> auto-retry reconnects seamlessly once.
    mock_state.drop_next_ws.store(1, Ordering::SeqCst);
    let eval = ctl("eval", json!({"expression": "21 * 2"})).await.unwrap();
    assert_eq!(eval["result"], 42);
    assert_eq!(mock_state.ws_connections.load(Ordering::SeqCst), 2);

    // Idle TTL eviction: backdate last_used -> next command opens a fresh WS session.
    {
        let mut guard = service.sessions.lock().await;
        for entry in guard.values_mut() {
            entry.last_used = Instant::now() - SESSION_IDLE_TTL - Duration::from_secs(1);
        }
    }
    ctl("eval", json!({"expression": "1 + 1"})).await.unwrap();
    assert_eq!(mock_state.ws_connections.load(Ordering::SeqCst), 3);

    // Interactive actions: click, hover, drag, type_text, set_value, select_option, upload_file, press_key, scroll
    let clicked = ctl("click", json!({"element_index": 2})).await.unwrap();
    assert_eq!(clicked["clicked"]["x"], 60.0);
    let sel_click = ctl("click", json!({"selector": "#submit"})).await.unwrap();
    assert_eq!(sel_click["clicked"]["x"], 150.0);
    let hovered = ctl("hover", json!({"selector": "#menu"})).await.unwrap();
    assert_eq!(hovered["hovered"]["x"], 150.0);
    let dragged = ctl(
        "drag",
        json!({"from_element_index": 2, "to_selector": "#drop", "steps": 4, "duration_ms": 0}),
    )
    .await
    .unwrap();
    assert_eq!(dragged["dragged"]["from_x"], 60.0);
    assert_eq!(dragged["dragged"]["to_x"], 150.0);

    ctl("type_text", json!({"selector": "#input", "text": "hi"}))
        .await
        .unwrap();
    for args in [
        json!({ "text":"test" }),
        json!({"text":"test","selector":"#q","selection_type":"unknown"}),
        json!({"text":"","selector":"#q"}),
    ] {
        assert!(ctl("select_text", args).await.is_err());
    }
    let selected = ctl(
        "select_text",
        json!({"selector":"#input","text":"hello","selection_type":"cursor_after"}),
    )
    .await
    .unwrap();
    assert_eq!(selected["detail"]["start"], 5);
    assert!(obs("select_text", json!({"text":"x","selector":"#q"}))
        .await
        .is_err());
    for (action, args) in [
        ("click", json!({"x":177,"y":80,"click_count":2})),
        ("click", json!({"x":178,"y":80})),
        ("click", json!({"x":179,"y":80})),
        ("press_key", json!({"key":"F8"})),
    ] {
        let interrupted =
            tokio::time::timeout(std::time::Duration::from_secs(2), ctl(action, args))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(interrupted["pending_dialog"]["message"], "name");
        let modal = obs("state", json!({"include_screenshot":true}))
            .await
            .unwrap();
        assert_eq!(modal["pending_dialog"]["message"], "name");
        assert!(ctl("click", json!({"x":5,"y":5}))
            .await
            .unwrap_err()
            .to_string()
            .contains("handle_dialog"));
        let answer = ctl("handle_dialog", json!({"accept":true,"prompt_text":"ok"}))
            .await
            .unwrap();
        assert!(answer.to_string().contains("ok"));
    }
    let sv = ctl("set_value", json!({"selector": "#input", "value": "hello"}))
        .await
        .unwrap();
    assert_eq!(sv["detail"]["kind"], "input");
    let sel_opt = ctl("select_option", json!({"element_index": 3, "value": "us"}))
        .await
        .unwrap();
    assert_eq!(sel_opt["selected_value"], "us");
    let uploaded = ctl(
        "upload_file",
        json!({"selector": "input[type=file]", "files": ["/tmp/a.txt"]}),
    )
    .await
    .unwrap();
    assert_eq!(uploaded["uploaded_count"], 1);
    ctl("press_key", json!({"element_index": 2, "key": "Return"}))
        .await
        .unwrap();
    ctl("scroll", json!({"direction": "down", "amount": 200}))
        .await
        .unwrap();

    // wait_for selector + text + network_idle, and timeout error path
    let wf = ctl(
        "wait_for",
        json!({"selector": ".ready", "text": "Loaded", "network_idle": true, "timeout_ms": 2000, "interval_ms": 20}),
    )
    .await
    .unwrap();
    assert_eq!(wf["matched"], true);
    assert!(ctl(
        "wait_for",
        json!({"selector": "#never", "timeout_ms": 100, "interval_ms": 20})
    )
    .await
    .is_err());

    // open_tab & close_tab evicts pooled session
    let opened = ctl("open_tab", json!({"url": "https://example.com/new"}))
        .await
        .unwrap();
    assert_eq!(opened["id"], "tab-2");
    ctl("close_tab", json!({"tab_id": "tab-1"})).await.unwrap();
    assert!(service.sessions.lock().await.is_empty());

    for op in [
        "hover",
        "drag",
        "select_option",
        "upload_file",
        "handle_dialog",
        "wait_for",
    ] {
        assert!(
            obs(op, json!({})).await.is_err(),
            "Observe scope must reject {op}"
        );
    }
    for (op, payload) in [
        ("set_value", json!({"value": "x"})),
        ("set_value", json!({"selector": "#missing", "value": "x"})),
        ("select_option", json!({"selector": "select"})),
        ("upload_file", json!({"selector": "input", "files": []})),
        ("wait_for", json!({})),
        ("click", json!({"selector": "#missing"})),
        ("bogus", json!({})),
    ] {
        assert!(
            ctl(op, payload.clone()).await.is_err(),
            "expected error for {op} {payload}"
        );
    }
}

#[tokio::test]
async fn browser_downloads_persists_and_replays_browser_download_behavior_across_processes() {
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::{accept_async, tungstenite::Message};

    let data_dir = tempdir().unwrap();
    let dl_dir = data_dir.path().join("custom-downloads");
    let expected_dl = dl_dir.display().to_string();

    let recorded_methods: std::sync::Arc<parking_lot::Mutex<Vec<(String, Value)>>> =
        std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let recorded_srv = recorded_methods.clone();

    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_port = ws_listener.local_addr().unwrap().port();
    let ws_url = format!("ws://127.0.0.1:{ws_port}/devtools/browser/dl-test");

    tokio::spawn(async move {
        while let Ok((stream, _)) = ws_listener.accept().await {
            let log = recorded_srv.clone();
            tokio::spawn(async move {
                let mut ws = accept_async(stream).await.unwrap();
                while let Some(Ok(Message::Text(txt))) = ws.next().await {
                    let req: Value = serde_json::from_str(&txt).unwrap();
                    let id = req["id"].as_u64().unwrap();
                    let method = req["method"].as_str().unwrap_or("").to_string();
                    let params = req["params"].clone();
                    log.lock().push((method.clone(), params.clone()));

                    let reply = match method.as_str() {
                        "Target.getTargets" => json!({
                            "id": id,
                            "result": {
                                "targetInfos": [{
                                    "targetId": "tab-dl-1",
                                    "type": "page",
                                    "title": "Download Page",
                                    "url": "https://example.com/files"
                                }]
                            }
                        }),
                        "Target.attachToTarget" => json!({
                            "id": id,
                            "result": { "sessionId": "sid-dl" }
                        }),
                        "Target.closeTarget" => json!({
                            "id": id,
                            "result": { "success": true }
                        }),
                        "Browser.setDownloadBehavior" => json!({
                            "id": id,
                            "result": {}
                        }),
                        "Runtime.evaluate" => json!({
                            "id": id,
                            "result": { "result": { "value": "clicked-ok" } }
                        }),
                        _ => json!({ "id": id, "result": {} }),
                    };
                    let _ = ws.send(Message::Text(reply.to_string().into())).await;
                }
            });
        }
    });

    let cfg = AutomationConfig::default();

    // Process 1: configure custom download directory via `downloads --download-dir`.
    let proc1 = BrowserService::new(AbortSwitch::new());
    let dl1 = proc1
        .execute_command(
            "downloads",
            &json!({
                "endpoint": ws_url,
                "tab_id": "tab-dl-1",
                "download_dir": expected_dl,
            }),
            AutomationScope::Control,
            &cfg,
            data_dir.path(),
            None,
        )
        .await
        .expect("proc1 downloads");
    assert_eq!(dl1["download_dir"], expected_dl);
    assert_eq!(dl1["download_dir_applied"], true);
    assert_eq!(dl1["download_dir_effective"], expected_dl);
    assert!(dl1["hint"]
        .as_str()
        .is_some_and(|h| h.contains("bifrost repl")));
    assert!(download_dir_state_path(data_dir.path()).exists());
    drop(proc1);

    // Clear recorded CDP calls before simulating Process 2 (fresh BrowserService, no pooled session).
    recorded_methods.lock().clear();

    // Process 2: separate CLI process runs `eval` (e.g. clicking download link) -> must auto-replay
    // `Browser.setDownloadBehavior` with `allowAndName` + `eventsEnabled: true` BEFORE running `eval`!
    let proc2 = BrowserService::new(AbortSwitch::new());
    let eval_res = proc2
        .execute_command(
            "eval",
            &json!({
                "endpoint": ws_url,
                "tab_id": "tab-dl-1",
                "expression": "document.querySelector('#dl').click()",
            }),
            AutomationScope::Control,
            &cfg,
            data_dir.path(),
            None,
        )
        .await
        .expect("proc2 eval");
    assert_eq!(eval_res["result"], "clicked-ok");

    let calls = recorded_methods.lock().clone();
    let set_dl_pos = calls
        .iter()
        .position(|(m, _)| m == "Browser.setDownloadBehavior")
        .expect("Process 2 must replay Browser.setDownloadBehavior on fresh CDP session");
    let eval_pos = calls
        .iter()
        .position(|(m, _)| m == "Runtime.evaluate")
        .expect("Process 2 must run Runtime.evaluate");
    assert!(
        set_dl_pos < eval_pos,
        "Browser.setDownloadBehavior must be replayed BEFORE the download-triggering action"
    );
    assert_eq!(calls[set_dl_pos].1["behavior"], "allowAndName");
    assert_eq!(calls[set_dl_pos].1["downloadPath"], expected_dl);
    assert_eq!(calls[set_dl_pos].1["eventsEnabled"], true);
    drop(proc2);

    // Process 3: calling `downloads` WITHOUT --download-dir still recalls the persisted directory,
    // and `close_tab` cleans up the per-tab persisted entry.
    let proc3 = BrowserService::new(AbortSwitch::new());
    let dl3 = proc3
        .execute_command(
            "downloads",
            &json!({ "endpoint": ws_url, "tab_id": "tab-dl-1" }),
            AutomationScope::Control,
            &cfg,
            data_dir.path(),
            None,
        )
        .await
        .expect("proc3 downloads");
    assert_eq!(dl3["download_dir"], expected_dl);
    assert_eq!(dl3["download_dir_applied"], true);

    proc3
        .execute_command(
            "close_tab",
            &json!({ "endpoint": ws_url, "tab_id": "tab-dl-1" }),
            AutomationScope::Control,
            &cfg,
            data_dir.path(),
            None,
        )
        .await
        .expect("close_tab");
    let after_close = load_persisted_download_dirs(data_dir.path());
    assert!(!after_close.tabs.contains_key("tab-dl-1"));
}

#[test]
fn browser_coordinate_space_structured_locators_and_stale_snapshot_guard() {
    // 1. Structured locator normalization for click, drag, and polymorphic select_option
    let norm_click = normalize_browser_args(
        "click",
        &json!({
            "target": {
                "index": 4,
                "selector": "#go",
                "x": 120,
                "y": 80,
                "space": "image",
                "screenshot_id": "bs_1",
                "snapshot_id": "bs_snap_1"
            }
        }),
    );
    assert_eq!(norm_click["element_index"], 4);
    assert_eq!(norm_click["selector"], "#go");
    assert_eq!(norm_click["x"], 120);
    assert_eq!(norm_click["y"], 80);
    assert_eq!(norm_click["coordinate_space"], "image");
    assert_eq!(norm_click["screenshot_id"], "bs_1");
    assert_eq!(norm_click["snapshot_id"], "bs_snap_1");

    let norm_drag = normalize_browser_args(
        "drag",
        &json!({
            "from": { "index": 1, "selector": "#a", "x": 10, "y": 20, "space": "image", "screenshot_id": "bs_2", "snapshot_id": "bs_snap_2" },
            "to": { "index": 2, "selector": "#b", "x": 30, "y": 40 }
        }),
    );
    assert_eq!(norm_drag["from_element_index"], 1);
    assert_eq!(norm_drag["from_selector"], "#a");
    assert_eq!(norm_drag["from_x"], 10);
    assert_eq!(norm_drag["from_y"], 20);
    assert_eq!(norm_drag["to_element_index"], 2);
    assert_eq!(norm_drag["to_selector"], "#b");
    assert_eq!(norm_drag["to_x"], 30);
    assert_eq!(norm_drag["to_y"], 40);
    assert_eq!(norm_drag["coordinate_space"], "image");
    assert_eq!(norm_drag["screenshot_id"], "bs_2");
    assert_eq!(norm_drag["snapshot_id"], "bs_snap_2");

    let norm_sel = normalize_browser_args(
        "select_option",
        &json!({ "values": "prod", "labels": "Production", "indices": 2 }),
    );
    assert_eq!(norm_sel["values"], json!(["prod"]));
    assert_eq!(norm_sel["labels"], json!(["Production"]));
    assert_eq!(norm_sel["indices"], json!([2]));

    let norm_sel_arr = normalize_browser_args(
        "select_option",
        &json!({ "value": ["a", "c"], "label": ["Alpha", "Gamma"], "index": [0, 2] }),
    );
    assert_eq!(norm_sel_arr["values"], json!(["a", "c"]));
    assert_eq!(norm_sel_arr["labels"], json!(["Alpha", "Gamma"]));
    assert_eq!(norm_sel_arr["indices"], json!([0, 2]));
    assert!(norm_sel_arr.get("value").is_none());
    assert!(norm_sel_arr.get("label").is_none());
    assert!(norm_sel_arr.get("index").is_none());

    // 2. CachedBrowserScreenshot image->viewport mapping (viewport + full_page document)
    let vp_shot = CachedBrowserScreenshot::from_value(
        "bs_1".to_string(),
        &json!({
            "origin_x": 100.0,
            "origin_y": 50.0,
            "scale_x": 2.0,
            "scale_y": 2.0,
            "scroll_x": 10.0,
            "scroll_y": 200.0,
            "coordinate_space": "css_viewport"
        }),
    )
    .expect("vp shot");
    assert_eq!(vp_shot.map_image_to_viewport(40.0, 60.0), (120.0, 80.0));

    let doc_shot = CachedBrowserScreenshot::from_value(
        "bs_2".to_string(),
        &json!({
            "origin_x": 0.0,
            "origin_y": 0.0,
            "scale_x": 2.0,
            "scale_y": 2.0,
            "scroll_x": 10.0,
            "scroll_y": 200.0,
            "coordinate_space": "css_document"
        }),
    )
    .expect("doc shot");
    assert_eq!(doc_shot.map_image_to_viewport(200.0, 600.0), (90.0, 100.0));

    // 3. apply_cached_browser_coordinate_space across viewport / document / image / drag / errors
    let shots = vec![vp_shot, doc_shot];
    let mut click_args =
        json!({ "x": 40.0, "y": 60.0, "coordinate_space": "image", "screenshot_id": "bs_1" });
    assert!(!apply_cached_browser_coordinate_space("click", &mut click_args, &shots).unwrap());
    assert_eq!(click_args["x"], 120.0);
    assert_eq!(click_args["y"], 80.0);

    let mut drag_args = json!({ "from_x": 200.0, "from_y": 600.0, "to_x": 400.0, "to_y": 800.0, "coordinate_space": "image" });
    // Full-page (css_document) screenshots map to CSS document space and request live scroll subtraction.
    assert!(apply_cached_browser_coordinate_space("drag", &mut drag_args, &shots).unwrap());
    assert_eq!(drag_args["from_x"], 100.0);
    assert_eq!(drag_args["from_y"], 300.0);
    assert_eq!(drag_args["to_x"], 200.0);
    assert_eq!(drag_args["to_y"], 400.0);
    apply_document_scroll_offset("drag", &mut drag_args, 10.0, 250.0);
    assert_eq!(drag_args["from_x"], 90.0);
    assert_eq!(drag_args["from_y"], 50.0);
    assert_eq!(drag_args["to_x"], 190.0);
    assert_eq!(drag_args["to_y"], 150.0);

    let mut doc_args = json!({ "x": 50.0, "y": 300.0, "coordinate_space": "document" });
    assert!(apply_cached_browser_coordinate_space("click", &mut doc_args, &shots).unwrap());
    apply_document_scroll_offset("click", &mut doc_args, 10.0, 200.0);
    assert_eq!(doc_args["x"], 40.0);
    assert_eq!(doc_args["y"], 100.0);

    let mut doc_drag = json!({ "from_x": 50.0, "from_y": 300.0, "to_x": 80.0, "to_y": 350.0 });
    apply_document_scroll_offset("drag", &mut doc_drag, 10.0, 200.0);
    assert_eq!(doc_drag["from_x"], 40.0);
    assert_eq!(doc_drag["to_y"], 150.0);

    let mut vp_args = json!({ "x": 10.0, "y": 20.0, "coordinate_space": "viewport" });
    assert!(!apply_cached_browser_coordinate_space("click", &mut vp_args, &shots).unwrap());

    let mut bad_sid =
        json!({ "x": 10.0, "y": 20.0, "coordinate_space": "image", "screenshot_id": "bs_999" });
    assert!(apply_cached_browser_coordinate_space("click", &mut bad_sid, &shots).is_err());

    let mut no_shots = json!({ "x": 10.0, "y": 20.0, "coordinate_space": "image" });
    assert!(apply_cached_browser_coordinate_space("click", &mut no_shots, &[]).is_err());

    let mut bad_space = json!({ "x": 10.0, "y": 20.0, "coordinate_space": "bogus" });
    assert!(apply_cached_browser_coordinate_space("click", &mut bad_space, &shots).is_err());

    // 4. Ring buffer cap on BrowserService::record_tab_screenshot & validate_tab_snapshot_id
    let svc = BrowserService::new(AbortSwitch::new());
    for _ in 0..10 {
        let mut shot_val = json!({ "scale_x": 1.0, "scale_y": 1.0 });
        svc.record_tab_screenshot("tab-1", &mut shot_val);
        assert!(shot_val["screenshot_id"]
            .as_str()
            .unwrap()
            .starts_with("bs_"));
    }
    assert_eq!(
        svc.tab_screenshots.read()["tab-1"].len(),
        MAX_CACHED_SCREENSHOTS_PER_TAB
    );

    let sid = svc.next_snapshot_id();
    svc.tab_snapshot_ids
        .write()
        .insert("tab-1".to_string(), sid.clone());
    assert!(svc
        .validate_tab_snapshot_id("tab-1", &json!({ "snapshot_id": sid }))
        .is_ok());
    let stale = svc
        .validate_tab_snapshot_id("tab-1", &json!({ "snapshot_id": "bs_snap_old" }))
        .unwrap_err()
        .to_structured();
    assert_eq!(stale.error_code, "STALE_SNAPSHOT");
    assert!(stale.retryable);
}
