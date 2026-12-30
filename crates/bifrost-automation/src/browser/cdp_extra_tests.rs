use super::*;
use crate::policy::AbortSwitch;
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tempfile::tempdir;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

#[tokio::test]
async fn oopif_interactive_loop_actionability_network_viewport_pdf_history_tabs_and_batch() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ws_endpoint = format!("ws://127.0.0.1:{}/devtools/browser/extra", addr.port());

    let recorded = Arc::new(Mutex::new(Vec::<(Option<String>, String, Value)>::new()));
    let detached = Arc::new(Mutex::new(Vec::<String>::new()));
    let closed_targets = Arc::new(Mutex::new(Vec::<String>::new()));
    let created_seq = Arc::new(AtomicUsize::new(10));
    let anim_polls = Arc::new(AtomicUsize::new(0));
    let perpetual_polls = Arc::new(AtomicUsize::new(0));
    let pdf_missing = Arc::new(AtomicUsize::new(0));
    let body_fail = Arc::new(AtomicUsize::new(0));

    let rec_srv = Arc::clone(&recorded);
    let det_srv = Arc::clone(&detached);
    let closed_srv = Arc::clone(&closed_targets);
    let created_srv = Arc::clone(&created_seq);
    let anim_srv = Arc::clone(&anim_polls);
    let perp_srv = Arc::clone(&perpetual_polls);
    let pdf_miss_srv = Arc::clone(&pdf_missing);
    let body_fail_srv = Arc::clone(&body_fail);

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let rec = Arc::clone(&rec_srv);
            let det = Arc::clone(&det_srv);
            let closed = Arc::clone(&closed_srv);
            let created = Arc::clone(&created_srv);
            let anim = Arc::clone(&anim_srv);
            let perp = Arc::clone(&perp_srv);
            let pdf_miss = Arc::clone(&pdf_miss_srv);
            let body_err = Arc::clone(&body_fail_srv);
            tokio::spawn(async move {
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                let mut pushed_delayed = false;
                while let Some(Ok(Message::Text(txt))) = ws.next().await {
                    let req: Value = serde_json::from_str(&txt).unwrap();
                    let id = req["id"].as_u64().unwrap();
                    let method = req["method"].as_str().unwrap().to_string();
                    let sid = req
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                    rec.lock()
                        .push((sid.clone(), method.clone(), params.clone()));

                    let reply = match method.as_str() {
                        "Browser.getVersion" => {
                            json!({ "id": id, "result": { "product": "Chrome/132.0" } })
                        }
                        "Target.getTargets" => json!({
                            "id": id,
                            "result": {
                                "targetInfos": [
                                    { "targetId": "tab-1", "type": "page", "title": "Main", "url": "https://example.com/app" },
                                    { "targetId": "tab-11", "type": "page", "title": "Opened 1", "url": "https://example.com/a" },
                                    { "targetId": "tab-12", "type": "page", "title": "Opened 2", "url": "https://example.com/b" },
                                    { "targetId": "oopif-42", "type": "iframe", "title": "Pay", "url": "https://pay.vendor.test/card" },
                                    { "targetId": "oopif-bad", "type": "iframe", "title": "Bad", "url": "https://bad.vendor.test" }
                                ]
                            }
                        }),
                        "Target.attachToTarget" => {
                            let tid = params["targetId"].as_str().unwrap_or("");
                            let out_sid = match tid {
                                "oopif-42" => "sid-oopif-42",
                                "oopif-bad" => "sid-oopif-bad",
                                _ => "sid-main",
                            };
                            json!({ "id": id, "result": { "sessionId": out_sid } })
                        }
                        "Target.detachFromTarget" => {
                            if let Some(s) = params.get("sessionId").and_then(Value::as_str) {
                                det.lock().push(s.to_string());
                            }
                            json!({ "id": id, "result": {} })
                        }
                        "Target.createTarget" => {
                            let n = created.fetch_add(1, Ordering::SeqCst) + 1;
                            json!({ "id": id, "result": { "targetId": format!("tab-{n}") } })
                        }
                        "Target.closeTarget" => {
                            if let Some(tid) = params.get("targetId").and_then(Value::as_str) {
                                closed.lock().push(tid.to_string());
                            }
                            json!({ "id": id, "result": { "success": true } })
                        }
                        "Page.getFrameTree" => json!({
                            "id": id,
                            "result": { "frameTree": { "frame": { "id": "main-f" }, "childFrames": [] } }
                        }),
                        "Accessibility.getFullAXTree" => {
                            if sid.as_deref() == Some("sid-oopif-bad") {
                                json!({ "id": id, "error": { "code": -1, "message": "ax err" } })
                            } else if sid.as_deref() == Some("sid-oopif-42") {
                                json!({
                                    "id": id,
                                    "result": {
                                        "nodes": [
                                            { "nodeId": "o1", "backendDOMNodeId": 901, "role": { "value": "button" }, "name": { "value": "Pay Now" } },
                                            { "nodeId": "o2", "backendDOMNodeId": 902, "role": { "value": "textbox" }, "name": { "value": "Card Number" } },
                                            { "nodeId": "o3", "backendDOMNodeId": 903, "role": { "value": "combobox" }, "name": { "value": "Currency" } },
                                            { "nodeId": "o4", "backendDOMNodeId": 904, "role": { "value": "input" }, "name": { "value": "Receipt" } }
                                        ]
                                    }
                                })
                            } else {
                                json!({
                                    "id": id,
                                    "result": {
                                        "nodes": [
                                            { "nodeId": "m1", "backendDOMNodeId": 10, "role": { "value": "button" }, "name": { "value": "Host Btn" } }
                                        ]
                                    }
                                })
                            }
                        }
                        "DOM.getFrameOwner" => {
                            json!({ "id": id, "result": { "backendNodeId": 500 } })
                        }
                        "DOM.getBoxModel" => {
                            let node_id = params
                                .get("backendNodeId")
                                .and_then(Value::as_i64)
                                .unwrap_or(0);
                            if sid.as_deref() == Some("sid-oopif-42") {
                                // Local rect x=10, y=20, w=80, h=40 -> center (50, 40)
                                json!({ "id": id, "result": { "model": {
                                    "content": [10.0, 20.0, 90.0, 20.0, 90.0, 60.0, 10.0, 60.0],
                                    "border": [10.0, 20.0, 90.0, 20.0, 90.0, 60.0, 10.0, 60.0]
                                }}})
                            } else if node_id == 500 {
                                // Parent iframe located at viewport (100, 200)
                                json!({ "id": id, "result": { "model": {
                                    "content": [100.0, 200.0, 500.0, 200.0, 500.0, 450.0, 100.0, 450.0]
                                }}})
                            } else {
                                json!({ "id": id, "result": { "model": {
                                    "content": [5.0, 5.0, 45.0, 5.0, 45.0, 25.0, 5.0, 25.0]
                                }}})
                            }
                        }
                        "DOM.resolveNode" => {
                            let obj_id = if sid.as_deref() == Some("sid-oopif-42") {
                                "obj-oopif"
                            } else {
                                "obj-main"
                            };
                            json!({ "id": id, "result": { "object": { "objectId": obj_id } } })
                        }
                        "Runtime.callFunctionOn" => {
                            let fn_decl = params["functionDeclaration"].as_str().unwrap_or("");
                            if fn_decl.contains("elementFromPoint") {
                                json!({ "id": id, "result": { "result": { "value": {
                                    "ok": true, "ready": true, "found": true, "occluded": false,
                                    "x": 10.0, "y": 20.0, "cx": 50.0, "cy": 40.0, "width": 80.0, "height": 40.0
                                }}}})
                            } else if fn_decl.contains("selected_value") {
                                json!({ "id": id, "result": { "result": { "value": {
                                    "selected_value": "USD", "selected_label": "US Dollar", "selected_index": 0
                                }}}})
                            } else {
                                json!({ "id": id, "result": { "result": { "value": { "kind": "input", "value": "4242" } } } })
                            }
                        }
                        "Runtime.evaluate" => {
                            let expr = params["expression"].as_str().unwrap_or("");
                            let by_val = params
                                .get("returnByValue")
                                .and_then(Value::as_bool)
                                .unwrap_or(true);
                            if !by_val {
                                json!({ "id": id, "result": { "result": { "type": "object", "objectId": "obj-sel" } } })
                            } else if expr.contains("const rootSelector =") {
                                let is_main = expr.contains("const mainOnly = true;");
                                json!({ "id": id, "result": { "result": { "value": {
                                    "found": true,
                                    "title": "Doc",
                                    "url": "https://example.com/app",
                                    "markdown": if is_main { "| A | B |\n| --- | --- |\n| 1 | 2 |" } else { "NAV | A | B |" },
                                    "text": "A\tB\n1\t2",
                                    "headings": ["Doc"],
                                    "links": [],
                                    "truncated": false
                                }}}})
                            } else if expr.contains("pointerdown") {
                                json!({ "id": id, "result": { "result": { "value": { "found": true, "tag": "button" } } } })
                            } else if expr.contains("elementFromPoint") {
                                if expr.contains("#occluded") {
                                    json!({ "id": id, "result": { "result": { "value": {
                                        "ok": false, "ready": false, "found": true, "occluded": true,
                                        "reason": "element is occluded by another element",
                                        "x": 10.0, "y": 20.0, "width": 50.0, "height": 20.0
                                    }}}})
                                } else if expr.contains("#animating") {
                                    let n = anim.fetch_add(1, Ordering::SeqCst);
                                    let (x, y) = match n {
                                        0 => (10.0, 20.0),
                                        1 => (35.0, 20.0),
                                        _ => (35.4, 20.2),
                                    };
                                    json!({ "id": id, "result": { "result": { "value": {
                                        "ok": true, "ready": true, "found": true, "occluded": false,
                                        "x": x, "y": y, "width": 50.0, "height": 20.0
                                    }}}})
                                } else if expr.contains("#perpetual") {
                                    let n = perp.fetch_add(1, Ordering::SeqCst) as f64;
                                    json!({ "id": id, "result": { "result": { "value": {
                                        "ok": true, "ready": true, "found": true, "occluded": false,
                                        "x": n * 25.0, "y": 20.0, "width": 50.0, "height": 20.0
                                    }}}})
                                } else {
                                    json!({ "id": id, "result": { "result": { "value": {
                                        "ok": true, "ready": true, "found": true, "occluded": false,
                                        "x": 10.0, "y": 20.0, "width": 50.0, "height": 20.0
                                    }}}})
                                }
                            } else if expr.contains("getBoundingClientRect")
                                && expr.contains("scrollIntoView")
                            {
                                json!({ "id": id, "result": { "result": { "value": { "x": 35.0, "y": 30.0, "width": 50.0, "height": 20.0 } } } })
                            } else if expr == "document.readyState" {
                                json!({ "id": id, "result": { "result": { "value": "complete" } } })
                            } else {
                                json!({ "id": id, "result": { "result": { "value": true } } })
                            }
                        }
                        "Page.navigate" => {
                            let _ = ws.send(Message::Text(json!({
                                "method": "Network.responseReceived",
                                "sessionId": "sid-main",
                                "params": {
                                    "requestId": "req-nav",
                                    "timestamp": 1700000010.0,
                                    "response": { "url": "https://example.com/api/orders", "status": 200, "mimeType": "application/json" }
                                }
                            }).to_string().into())).await;
                            let _ = ws
                                .send(Message::Text(
                                    json!({
                                        "method": "Page.loadEventFired",
                                        "sessionId": "sid-main",
                                        "params": {}
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                            json!({ "id": id, "result": { "frameId": "main-f", "loaderId": "l2" } })
                        }
                        "Network.getResponseBody" => {
                            if body_err.load(Ordering::SeqCst) > 0 {
                                json!({ "id": id, "error": { "code": -32000, "message": "evicted" } })
                            } else {
                                json!({ "id": id, "result": { "body": "{\"ok\":true}", "base64Encoded": false } })
                            }
                        }
                        "Page.printToPDF" => {
                            if pdf_miss.load(Ordering::SeqCst) > 0 {
                                json!({ "id": id, "result": {} })
                            } else {
                                let b64 =
                                    base64::engine::general_purpose::STANDARD.encode(b"%PDF-1.4\n");
                                json!({ "id": id, "result": { "data": b64 } })
                            }
                        }
                        "Page.getNavigationHistory" => json!({
                            "id": id,
                            "result": {
                                "currentIndex": 3,
                                "entries": [
                                    { "id": 1, "url": "https://example.com/0", "title": "P0" },
                                    { "id": 2, "url": "https://example.com/1", "title": "P1" },
                                    { "id": 3, "url": "https://example.com/2", "title": "P2" },
                                    { "id": 4, "url": "https://example.com/3", "title": "P3" }
                                ]
                            }
                        }),
                        _ => json!({ "id": id, "result": {} }),
                    };
                    let _ = ws.send(Message::Text(reply.to_string().into())).await;

                    // Emit a delayed network response after first Page.printToPDF for live wait_for_response test.
                    if method == "Page.printToPDF" && !pushed_delayed {
                        pushed_delayed = true;
                        let _ = ws.send(Message::Text(json!({
                            "method": "Network.responseReceived",
                            "sessionId": "sid-main",
                            "params": {
                                "requestId": "req-delayed",
                                "timestamp": 1700000020.0,
                                "response": { "url": "https://example.com/api/created", "status": 201, "mimeType": "application/json" }
                            }
                        }).to_string().into())).await;
                    }
                }
            });
        }
    });

    let dir = tempdir().unwrap();
    let mut cfg = AutomationConfig::default();
    cfg.browser_use.cdp_endpoint = Some(ws_endpoint);
    let svc = BrowserService::new(AbortSwitch::new());
    let obs = |op: &'static str, args: Value| {
        let (s, c, p) = (&svc, &cfg, dir.path());
        Box::pin(async move {
            s.execute_command(op, &args, AutomationScope::Observe, c, p, None)
                .await
        })
    };
    let ctl = |op: &'static str, args: Value| {
        let (s, c, p) = (&svc, &cfg, dir.path());
        Box::pin(async move {
            s.execute_command(op, &args, AutomationScope::Control, c, p, None)
                .await
        })
    };

    // 1. OOPIF full interactive loop: state -> shifted bounds -> click / hover / type_text / set_value / select_option / upload_file -> navigate detaches OOPIF!
    let st = obs("state", json!({"include_snapshot": true}))
        .await
        .unwrap();
    let els = st["snapshot"]["elements"].as_array().unwrap();
    assert_eq!(els.len(), 5);
    assert_eq!(els[1]["frame_id"], "oopif:oopif-42");
    // Local (10,20) + iframe offset (100,200) = (110, 220)!
    assert_eq!(els[1]["bounds"]["x"], 110.0);
    assert_eq!(els[1]["bounds"]["y"], 220.0);
    assert_eq!(els[1]["bounds"]["width"], 80.0);
    assert!(detached.lock().contains(&"sid-oopif-bad".to_string()));
    assert!(!detached.lock().contains(&"sid-oopif-42".to_string()));

    // Click OOPIF button (index 2): center (50,40) + offset (100,200) = (150, 240)
    let oo_click = ctl("click", json!({"element_index": 2})).await.unwrap();
    assert_eq!(oo_click["clicked"]["x"], 150.0);
    assert_eq!(oo_click["clicked"]["y"], 240.0);
    let oo_hover = ctl("hover", json!({"element_index": 2})).await.unwrap();
    assert_eq!(oo_hover["hovered"]["x"], 150.0);
    ctl("type_text", json!({"element_index": 3, "text": "4242"}))
        .await
        .unwrap();
    ctl("press_key", json!({"element_index": 3, "key": "Enter"}))
        .await
        .unwrap();
    let oo_sv = ctl("set_value", json!({"element_index": 3, "value": "4242"}))
        .await
        .unwrap();
    assert_eq!(oo_sv["detail"]["value"], "4242");
    let oo_sel = ctl("select_option", json!({"element_index": 4, "value": "USD"}))
        .await
        .unwrap();
    assert_eq!(oo_sel["selected_value"], "USD");
    let oo_up = ctl(
        "upload_file",
        json!({"element_index": 5, "files": ["/tmp/r.pdf"]}),
    )
    .await
    .unwrap();
    assert_eq!(oo_up["uploaded_count"], 1);

    {
        let log = recorded.lock();
        assert!(log
            .iter()
            .any(|(s, m, _)| s.as_deref() == Some("sid-oopif-42") && m == "DOM.focus"));
        assert!(log
            .iter()
            .any(|(s, m, _)| s.as_deref() == Some("sid-oopif-42") && m == "DOM.resolveNode"));
        assert!(log
            .iter()
            .any(|(s, m, _)| s.as_deref() == Some("sid-oopif-42") && m == "DOM.setFileInputFiles"));
    }

    // Navigate cleanly detaches stale OOPIF session AND triggers Network.responseReceived!
    ctl("navigate", json!({"url": "https://example.com/next"}))
        .await
        .unwrap();
    assert!(detached.lock().contains(&"sid-oopif-42".to_string()));

    // 2. Actionability: occlusion, force: true, animation settle, and perpetual animation timeout!
    let occ_err = ctl(
        "click",
        json!({"selector": "#occluded", "action_timeout_ms": 80}),
    )
    .await
    .unwrap_err();
    assert!(occ_err.to_string().contains("occluded"));
    assert!(
        ctl("click", json!({"selector": "#occluded", "force": true}))
            .await
            .is_ok()
    );
    assert!(
        ctl("hover", json!({"selector": "#occluded", "force": true}))
            .await
            .is_ok()
    );
    assert!(ctl(
        "set_value",
        json!({"selector": "#occluded", "value": "x", "force": true})
    )
    .await
    .is_ok());
    assert!(ctl(
        "select_option",
        json!({"selector": "#occluded", "value": "USD", "force": true})
    )
    .await
    .is_ok());
    assert!(ctl(
        "click",
        json!({"selector": "#animating", "action_timeout_ms": 500})
    )
    .await
    .is_ok());
    assert!(anim_polls.load(Ordering::SeqCst) >= 3);
    let perp_err = ctl(
        "click",
        json!({"selector": "#perpetual", "action_timeout_ms": 80}),
    )
    .await
    .unwrap_err();
    assert!(perp_err.to_string().contains("animating"));

    // 3. extract_content mainOnly vs full_page
    let md_main = obs("extract_content", json!({})).await.unwrap();
    assert!(md_main["markdown"].as_str().unwrap().contains("| A | B |"));
    let md_full = obs("extract_content", json!({"full_page": true}))
        .await
        .unwrap();
    assert!(md_full["markdown"].as_str().unwrap().contains("NAV"));

    // 4. wait_for_response (buffered + include_body + body error fallback + timeout + invalid)
    let wr = obs(
        "wait_for_response",
        json!({"url_pattern": "/api/orders", "status": 200, "include_body": true, "timeout_ms": 500}),
    )
    .await
    .unwrap();
    assert_eq!(wr["matched"], true);
    assert_eq!(wr["response"]["status"], 200);
    assert_eq!(wr["body"], "{\"ok\":true}");

    body_fail.store(1, Ordering::SeqCst);
    let wr_nobody = obs(
        "wait_for_response",
        json!({"url_pattern": "/api/orders", "include_body": true, "timeout_ms": 500}),
    )
    .await
    .unwrap();
    assert!(wr_nobody["body"].is_null());
    body_fail.store(0, Ordering::SeqCst);

    assert!(obs(
        "wait_for_response",
        json!({"url_pattern": "/never", "timeout_ms": 60})
    )
    .await
    .is_err());
    assert!(obs("wait_for_response", json!({})).await.is_err());

    // 5. set_viewport (metrics + color_scheme + reset + errors)
    let vp = ctl(
        "set_viewport",
        json!({"width": 1280, "height": 720, "device_scale_factor": 2.0, "mobile": false, "color_scheme": "dark"}),
    )
    .await
    .unwrap();
    assert_eq!(vp["width"], 1280);
    assert_eq!(vp["color_scheme"], "dark");
    let vp_scheme = ctl("set_viewport", json!({"color_scheme": "light"}))
        .await
        .unwrap();
    assert_eq!(vp_scheme["color_scheme"], "light");
    let vp_reset = ctl("set_viewport", json!({"reset": true})).await.unwrap();
    assert_eq!(vp_reset["reset"], true);
    for bad in [
        json!({}),
        json!({"width": 800}),
        json!({"width": 0, "height": 600}),
        json!({"color_scheme": "sepia"}),
    ] {
        assert!(ctl("set_viewport", bad).await.is_err());
    }

    // 6. print_pdf (Observe scope!) + delayed wait_for_response + missing data error
    let pdf = obs(
        "print_pdf",
        json!({"landscape": true, "print_background": false, "paper_width": 8.5, "paper_height": 11.0}),
    )
    .await
    .unwrap();
    assert_eq!(pdf["mime_type"], "application/pdf");
    assert_eq!(pdf["byte_length"], 9);

    let wr2 = obs(
        "wait_for_response",
        json!({"url_pattern": "/api/created", "status": 201, "timeout_ms": 500}),
    )
    .await
    .unwrap();
    assert_eq!(wr2["response"]["request_id"], "req-delayed");

    pdf_missing.store(1, Ordering::SeqCst);
    assert!(obs("print_pdf", json!({})).await.is_err());
    pdf_missing.store(0, Ordering::SeqCst);

    // 7. history (Observe scope!) with tab, all, browser (no CDP required), and invalid scope
    let hist_tab = obs("history", json!({})).await.unwrap();
    assert_eq!(hist_tab["current_index"], 3);
    assert_eq!(hist_tab["entries"].as_array().unwrap().len(), 4);
    let hist_lim = obs("history", json!({"limit": 2})).await.unwrap();
    assert_eq!(hist_lim["entries"].as_array().unwrap().len(), 2);
    assert_eq!(hist_lim["current_index"], 1);
    let hist_all = obs(
        "history",
        json!({"scope": "all", "query": "__bifrost_no_match__", "limit": 5}),
    )
    .await
    .unwrap();
    assert_eq!(hist_all["scope"], "all");
    assert_eq!(hist_all["entries"].as_array().unwrap().len(), 4);
    assert!(hist_all["browser_history"].is_array());
    assert!(obs("history", json!({"scope": "invalid"})).await.is_err());

    // scope="browser" succeeds without any live CDP connection!
    let mut offline_cfg = AutomationConfig::default();
    offline_cfg.browser_use.cdp_endpoint = Some("http://127.0.0.1:1".to_string());
    let hist_browser = svc
        .execute_command(
            "history",
            &json!({"scope": "browser", "query": "__bifrost_no_match__", "limit": 5}),
            AutomationScope::Observe,
            &offline_cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(hist_browser["scope"], "browser");
    assert!(hist_browser["browser_history"].is_array());

    // 8. profiles (Observe scope!)
    let profs = obs("profiles", json!({})).await.unwrap();
    assert!(profs["profiles"].is_array());

    // 9. Tab claiming: open_tab (claim default true vs false), tabs annotation & claimed_only, claim_tab, release_tab, finalize_tabs
    let t1 = ctl("open_tab", json!({"url": "https://example.com/a"}))
        .await
        .unwrap();
    assert_eq!(t1["id"], "tab-11");
    assert_eq!(t1["claimed"], true);
    let t2 = ctl(
        "open_tab",
        json!({"url": "https://example.com/b", "claim": false}),
    )
    .await
    .unwrap();
    assert_eq!(t2["id"], "tab-12");
    assert_eq!(t2["claimed"], false);

    let claimed_list = obs("tabs", json!({"claimed_only": true})).await.unwrap();
    let claimed_arr = claimed_list["tabs"].as_array().unwrap();
    assert_eq!(claimed_arr.len(), 1);
    assert_eq!(claimed_arr[0]["id"], "tab-11");
    assert_eq!(claimed_arr[0]["claimed"], true);

    let claimed_manual = ctl("claim_tab", json!({"tab_id": "tab-12"})).await.unwrap();
    assert_eq!(claimed_manual["claimed"], true);
    let released = ctl("release_tab", json!({"tab_id": "tab-12"}))
        .await
        .unwrap();
    assert_eq!(released["was_claimed"], true);
    assert!(ctl("claim_tab", json!({})).await.is_err());
    assert!(ctl("release_tab", json!({})).await.is_err());

    ctl("claim_tab", json!({"tab_id":"tab-12"})).await.unwrap();
    // Re-claiming our own tab preserves its original ownership.
    ctl("claim_tab", json!({"tab_id":"tab-11"})).await.unwrap();
    let other = ctl("finalize_tabs", json!({"endpoint":"http://127.0.0.1:1"}))
        .await
        .unwrap();
    assert_eq!(other["count"], 0);
    let fin = ctl("finalize_tabs", json!({})).await.unwrap();
    assert_eq!(fin["released"], json!(["tab-12"]));
    assert!(!closed_targets.lock().contains(&"tab-12".to_string()));
    assert_eq!(fin["count"], 1);
    assert_eq!(fin["closed"][0], "tab-11");
    assert!(closed_targets.lock().contains(&"tab-11".to_string()));
    // Repeated IDs across browser endpoints must never release a different tab.
    for ep in ["http://one", "http://two"] {
        svc.claimed_tabs.write().insert(
            (ep.into(), "same".into()),
            crate::browser::TabLease {
                origin: crate::browser::TabOrigin::User,
                session_id: "default".into(),
            },
        );
    }
    assert!(ctl("release_tab", json!({"tab_id":"same"})).await.is_err());
    assert_eq!(
        ctl(
            "release_tab",
            json!({"tab_id":"same","endpoint":"http://one/"})
        )
        .await
        .unwrap()["was_claimed"],
        true
    );
    assert_eq!(
        ctl("release_tab", json!({"tab_id":"same"})).await.unwrap()["was_claimed"],
        true
    );
    let fin_empty = ctl("finalize_tabs", json!({})).await.unwrap();
    assert_eq!(fin_empty["count"], 0);

    // 10. batch multi-step execution (success, stop_on_error true vs false, invalid/nested)
    let batch_ok = ctl(
        "batch",
        json!({
            "steps": [
                { "command": "history", "args": { "limit": 2 } },
                { "command": "set_viewport", "args": { "width": 1024, "height": 768 } },
                { "command": "print_pdf", "args": {} }
            ]
        }),
    )
    .await
    .unwrap();
    assert_eq!(batch_ok["ok"], true);
    assert_eq!(batch_ok["completed"], 3);
    assert_eq!(
        batch_ok["results"][2]["result"]["mime_type"],
        "application/pdf"
    );

    let batch_stop = ctl(
        "batch",
        json!({
            "stop_on_error": true,
            "steps": [
                { "command": "set_viewport", "args": {} },
                { "command": "history", "args": {} }
            ]
        }),
    )
    .await
    .unwrap();
    assert_eq!(batch_stop["ok"], false);
    assert_eq!(batch_stop["completed"], 0);
    assert_eq!(batch_stop["failed_index"], 0);
    assert_eq!(batch_stop["skipped_indices"], json!([1]));

    let batch_cont = ctl(
        "batch",
        json!({
            "stop_on_error": false,
            "steps": [
                { "command": "set_viewport", "args": {} },
                { "command": "history", "args": {} }
            ]
        }),
    )
    .await
    .unwrap();
    assert_eq!(batch_cont["ok"], false);
    assert_eq!(batch_cont["completed"], 1);
    assert_eq!(batch_cont["results"].as_array().unwrap().len(), 2);
    assert_eq!(batch_cont["results"][0]["ok"], false);
    assert_eq!(batch_cont["results"][1]["ok"], true);

    assert!(ctl("batch", json!({"steps": [{"command": "batch"}]}))
        .await
        .is_err());
    assert!(obs("batch", json!({"steps": [{"command": "tabs"}]}))
        .await
        .is_err());
}

#[tokio::test]
async fn wait_for_response_waits_for_loading_finished_and_handles_loading_failed() {
    use futures_util::{SinkExt, StreamExt};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use tempfile::tempdir;
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ws_endpoint = format!("ws://{addr}/devtools/browser/body-wait");

    let finished_sent = Arc::new(AtomicBool::new(false));
    let finished_srv = finished_sent.clone();
    let body_attempts = Arc::new(AtomicUsize::new(0));
    let body_attempts_srv = body_attempts.clone();

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let finished_flag = finished_srv.clone();
            let attempts = body_attempts_srv.clone();
            tokio::spawn(async move {
                let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                    return;
                };
                while let Some(Ok(Message::Text(raw))) = ws.next().await {
                    let Ok(req) = serde_json::from_str::<Value>(&raw) else {
                        continue;
                    };
                    let id = req["id"].as_u64().unwrap_or(0);
                    let method = req["method"].as_str().unwrap_or("");
                    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

                    let reply = match method {
                        "Target.getTargets" => json!({
                            "id": id,
                            "result": {
                                "targetInfos": [{
                                    "targetId": "tab-1",
                                    "type": "page",
                                    "title": "Body Wait Test",
                                    "url": "https://example.com/"
                                }]
                            }
                        }),
                        "Target.attachToTarget" => {
                            json!({ "id": id, "result": { "sessionId": "sid-1" } })
                        }
                        "Network.enable" => {
                            // Emit responseReceived BEFORE loadingFinished (exact Chromium sequence)
                            // plus a second request that fails loading and a third whose body stays unavailable after finishing.
                            for ev in [
                                json!({
                                    "method": "Network.responseReceived",
                                    "sessionId": "sid-1",
                                    "params": {
                                        "requestId": "req-stream",
                                        "timestamp": 1700000001.0,
                                        "response": {
                                            "url": "https://example.com/api/stream",
                                            "status": 200,
                                            "mimeType": "application/json"
                                        }
                                    }
                                }),
                                json!({
                                    "method": "Network.responseReceived",
                                    "sessionId": "sid-1",
                                    "params": {
                                        "requestId": "req-fail",
                                        "timestamp": 1700000002.0,
                                        "response": {
                                            "url": "https://example.com/api/fail",
                                            "status": 500,
                                            "mimeType": "application/json"
                                        }
                                    }
                                }),
                                json!({
                                    "method": "Network.loadingFailed",
                                    "sessionId": "sid-1",
                                    "params": {
                                        "requestId": "req-fail",
                                        "errorText": "net::ERR_CONNECTION_RESET"
                                    }
                                }),
                                json!({
                                    "method": "Network.responseReceived",
                                    "sessionId": "sid-1",
                                    "params": {
                                        "requestId": "req-empty-finished",
                                        "timestamp": 1700000003.0,
                                        "response": {
                                            "url": "https://example.com/api/empty",
                                            "status": 204,
                                            "mimeType": "text/plain"
                                        }
                                    }
                                }),
                                json!({
                                    "method": "Network.loadingFinished",
                                    "sessionId": "sid-1",
                                    "params": { "requestId": "req-empty-finished" }
                                }),
                            ] {
                                let _ = ws.send(Message::Text(ev.to_string().into())).await;
                            }
                            json!({ "id": id, "result": {} })
                        }
                        "Network.getResponseBody" => {
                            let req_id = params["requestId"].as_str().unwrap_or("");
                            if req_id == "req-stream" {
                                let n = attempts.fetch_add(1, Ordering::SeqCst);
                                if !finished_flag.load(Ordering::SeqCst) {
                                    // Simulate Chromium rejecting body read before loadingFinished,
                                    // then delivering loadingFinished shortly after.
                                    if n >= 1 {
                                        finished_flag.store(true, Ordering::SeqCst);
                                        let _ = ws
                                            .send(Message::Text(
                                                json!({
                                                    "method": "Network.loadingFinished",
                                                    "sessionId": "sid-1",
                                                    "params": { "requestId": "req-stream" }
                                                })
                                                .to_string()
                                                .into(),
                                            ))
                                            .await;
                                    }
                                    json!({
                                        "id": id,
                                        "error": {
                                            "code": -32000,
                                            "message": "No data found for resource with given identifier"
                                        }
                                    })
                                } else {
                                    json!({
                                        "id": id,
                                        "result": {
                                            "body": "{\"items\":[1,2,3]}",
                                            "base64Encoded": false
                                        }
                                    })
                                }
                            } else {
                                json!({
                                    "id": id,
                                    "error": {
                                        "code": -32000,
                                        "message": "No data found for resource with given identifier"
                                    }
                                })
                            }
                        }
                        _ => json!({ "id": id, "result": {} }),
                    };
                    let _ = ws.send(Message::Text(reply.to_string().into())).await;
                }
            });
        }
    });

    let dir = tempdir().unwrap();
    let mut cfg = AutomationConfig::default();
    cfg.browser_use.cdp_endpoint = Some(ws_endpoint);
    let svc = BrowserService::new(AbortSwitch::new());

    // 1. responseReceived -> getResponseBody not ready -> loadingFinished -> getResponseBody returns JSON body!
    let ok_res = svc
        .execute_command(
            "wait_for_response",
            &json!({
                "url_pattern": "/api/stream",
                "status": 200,
                "include_body": true,
                "timeout_ms": 2000
            }),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(ok_res["matched"], true);
    assert_eq!(ok_res["body"], "{\"items\":[1,2,3]}");
    assert_eq!(ok_res["base64_encoded"], false);
    assert!(ok_res.get("body_error").is_none());
    assert!(body_attempts.load(Ordering::SeqCst) >= 3);

    // 2. loadingFailed surfaces clear diagnostic body_error instead of silent null.
    let fail_res = svc
        .execute_command(
            "wait_for_response",
            &json!({
                "url_pattern": "/api/fail",
                "include_body": true,
                "timeout_ms": 500
            }),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert!(fail_res["body"].is_null());
    assert!(fail_res["body_error"]
        .as_str()
        .unwrap_or_default()
        .contains("ERR_CONNECTION_RESET"));

    // 3. loadingFinished already seen but body genuinely unavailable stops after bounded retries and sets body_error.
    let empty_res = svc
        .execute_command(
            "wait_for_response",
            &json!({
                "url_pattern": "/api/empty",
                "include_body": true,
                "timeout_ms": 2000
            }),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert!(empty_res["body"].is_null());
    assert!(empty_res["body_error"]
        .as_str()
        .unwrap_or_default()
        .contains("No data found for resource"));
}

#[tokio::test]
async fn click_handles_background_tab_activation_and_hidden_tab_dom_fallback() {
    use futures_util::{SinkExt, StreamExt};
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::sync::Arc;
    use tempfile::tempdir;
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ws_endpoint = format!("ws://{addr}/devtools/browser/hidden-click");

    // Mode 0: hidden -> becomes visible on Page.bringToFront (normal background tab)
    // Mode 1: permanently hidden even after Page.bringToFront (locked screen / minimized window)
    // Mode 2: permanently hidden + no DOM element at coordinates
    let mode = Arc::new(AtomicU8::new(0));
    let mode_srv = mode.clone();
    let visibility_visible = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let vis_srv = visibility_visible.clone();
    let methods = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let methods_srv = methods.clone();

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let m = mode_srv.clone();
            let vis = vis_srv.clone();
            let rec = methods_srv.clone();
            tokio::spawn(async move {
                let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                    return;
                };
                while let Some(Ok(Message::Text(raw))) = ws.next().await {
                    let Ok(req) = serde_json::from_str::<Value>(&raw) else {
                        continue;
                    };
                    let id = req["id"].as_u64().unwrap_or(0);
                    let method = req["method"].as_str().unwrap_or("");
                    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                    rec.lock().push(method.to_string());

                    let reply = match method {
                        "Target.getTargets" => json!({
                            "id": id,
                            "result": {
                                "targetInfos": [{
                                    "targetId": "tab-bg",
                                    "type": "page",
                                    "title": "Hidden Tab",
                                    "url": "https://example.com/"
                                }]
                            }
                        }),
                        "Target.attachToTarget" => {
                            json!({ "id": id, "result": { "sessionId": "sid-bg" } })
                        }
                        "Page.bringToFront" => {
                            if m.load(Ordering::SeqCst) == 0 {
                                vis.store(true, Ordering::SeqCst);
                            }
                            json!({ "id": id, "result": {} })
                        }
                        "Accessibility.getFullAXTree" => json!({
                            "id": id,
                            "result": {
                                "nodes": [{
                                    "nodeId": "n1",
                                    "role": { "value": "button" },
                                    "name": { "value": "Submit" },
                                    "backendDOMNodeId": 77,
                                    "childIds": []
                                }]
                            }
                        }),
                        "Page.getFrameTree" => json!({
                            "id": id,
                            "result": { "frameTree": { "frame": { "id": "root" }, "childFrames": [] } }
                        }),
                        "DOM.resolveNode" => json!({
                            "id": id,
                            "result": { "object": { "objectId": "obj-77" } }
                        }),
                        "DOM.getBoxModel" => json!({
                            "id": id,
                            "result": {
                                "model": {
                                    "content": [10.0, 20.0, 90.0, 20.0, 90.0, 60.0, 10.0, 60.0]
                                }
                            }
                        }),
                        "Runtime.callFunctionOn" => {
                            let decl = params["functionDeclaration"].as_str().unwrap_or("");
                            if decl.contains("el.click") {
                                if m.load(Ordering::SeqCst) == 3 {
                                    json!({
                                        "id": id,
                                        "result": { "exceptionDetails": { "text": "click exploded" } }
                                    })
                                } else if m.load(Ordering::SeqCst) == 4 {
                                    json!({
                                        "id": id,
                                        "result": { "result": { "value": { "found": false, "reason": "detached" } } }
                                    })
                                } else {
                                    json!({
                                        "id": id,
                                        "result": { "result": { "value": { "found": true, "tag": "button" } } }
                                    })
                                }
                            } else {
                                json!({
                                    "id": id,
                                    "result": {
                                        "result": {
                                            "value": {
                                                "ok": true, "ready": true, "found": true, "occluded": false,
                                                "cx": 50.0, "cy": 40.0, "x": 10.0, "y": 20.0, "width": 80.0, "height": 40.0
                                            }
                                        }
                                    }
                                })
                            }
                        }
                        "Runtime.evaluate" => {
                            let expr = params["expression"].as_str().unwrap_or("");
                            if expr == "document.visibilityState" {
                                let state = if vis.load(Ordering::SeqCst) {
                                    "visible"
                                } else {
                                    "hidden"
                                };
                                json!({ "id": id, "result": { "result": { "value": state } } })
                            } else if expr.contains("new view.MouseEvent('mousemove'") {
                                assert!(expr.contains("deepElementFromPoint(document,"));
                                assert!(expr.contains("clientX: hit.x, clientY: hit.y"));
                                json!({ "id": id, "result": { "result": { "value": m.load(Ordering::SeqCst) != 2 } } })
                            } else if expr.contains("deepElementFromPoint") {
                                if m.load(Ordering::SeqCst) == 2 {
                                    json!({
                                        "id": id,
                                        "result": { "result": { "value": { "found": false, "reason": "no DOM element at coordinates" } } }
                                    })
                                } else {
                                    json!({
                                        "id": id,
                                        "result": { "result": { "value": { "found": true, "tag": "button" } } }
                                    })
                                }
                            } else if expr.contains("el.click") {
                                if m.load(Ordering::SeqCst) == 2 {
                                    json!({
                                        "id": id,
                                        "result": { "result": { "value": { "found": false, "reason": "selector not found" } } }
                                    })
                                } else {
                                    json!({
                                        "id": id,
                                        "result": { "result": { "value": { "found": true, "tag": "button" } } }
                                    })
                                }
                            } else if expr.contains("getBoundingClientRect") && expr.contains("ok:")
                            {
                                json!({
                                    "id": id,
                                    "result": {
                                        "result": {
                                            "value": {
                                                "ok": true, "ready": true, "found": true, "occluded": false,
                                                "cx": 50.0, "cy": 40.0, "x": 10.0, "y": 20.0, "width": 80.0, "height": 40.0
                                            }
                                        }
                                    }
                                })
                            } else if expr.contains("getBoundingClientRect") {
                                json!({
                                    "id": id,
                                    "result": { "result": { "value": { "found": true, "x": 50.0, "y": 40.0 } } }
                                })
                            } else {
                                json!({ "id": id, "result": { "result": { "value": true } } })
                            }
                        }
                        _ => json!({ "id": id, "result": {} }),
                    };
                    let _ = ws.send(Message::Text(reply.to_string().into())).await;
                }
            });
        }
    });

    let dir = tempdir().unwrap();
    let mut cfg = AutomationConfig::default();
    cfg.browser_use.cdp_endpoint = Some(ws_endpoint);
    let svc = BrowserService::new(AbortSwitch::new());

    // Capture AX state so element_index 1 resolves to backend_node_id 77.
    svc.execute_command(
        "state",
        &json!({}),
        AutomationScope::Observe,
        &cfg,
        dir.path(),
        None,
    )
    .await
    .unwrap();

    // Background input must not activate a user tab. Explicit activation
    // still provides the trusted compositor path when requested.
    methods.lock().clear();
    let background = svc
        .execute_command(
            "click",
            &json!({"selector":"#submit"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(background["clicked"]["method"], "dom_fallback");
    assert!(!methods.lock().iter().any(|m| m == "Page.bringToFront"));
    svc.execute_command(
        "activate_tab",
        &json!({}),
        AutomationScope::Control,
        &cfg,
        dir.path(),
        None,
    )
    .await
    .unwrap();
    let bg_res = svc
        .execute_command(
            "click",
            &json!({ "x": 50.0, "y": 40.0 }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(bg_res["clicked"]["method"], "cdp_input");
    {
        let recorded = methods.lock();
        assert!(recorded.iter().any(|m| m == "Page.bringToFront"));
        assert!(recorded.iter().any(|m| m == "Input.dispatchMouseEvent"));
    }

    // 2. Permanently hidden tab (screen locked / minimized): element_index, selector, point click, and hover
    //    use DOM fallback without stalling on Input.dispatchMouseEvent!
    mode.store(1, Ordering::SeqCst);
    visibility_visible.store(false, Ordering::SeqCst);
    methods.lock().clear();

    let by_idx = svc
        .execute_command(
            "click",
            &json!({ "element_index": 1 }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(by_idx["clicked"]["method"], "dom_fallback");
    assert_eq!(by_idx["clicked"]["visibility_state"], "hidden");

    let by_sel = svc
        .execute_command(
            "click",
            &json!({ "selector": "#submit", "button": "right" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(by_sel["clicked"]["method"], "dom_fallback");

    let by_pt = svc
        .execute_command(
            "click",
            &json!({ "x": 50.0, "y": 40.0, "button": "middle", "click_count": 2 }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(by_pt["clicked"]["method"], "dom_fallback");

    let background_hover = svc
        .execute_command(
            "hover",
            &json!({ "x": 50.0, "y": 40.0 }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();

    assert_eq!(background_hover["status"], "partial");
    assert_eq!(background_hover["hovered"]["css_hover"], "unsupported");
    assert!(background_hover["warning"]
        .as_str()
        .unwrap()
        .contains("CSS :hover"));
    {
        let recorded = methods.lock();
        assert!(
            !recorded.iter().any(|m| m == "Input.dispatchMouseEvent"),
            "permanently hidden tab must not stall on Input.dispatchMouseEvent"
        );
    }

    // 3. Permanently hidden tab error paths: missing element at (x, y), selector missing,
    //    callFunctionOn exception, callFunctionOn found=false, plus direct CdpSession::click_point fallback.
    mode.store(2, Ordering::SeqCst);
    let err = svc
        .execute_command(
            "click",
            &json!({ "x": 5.0, "y": 5.0 }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("visibilityState='hidden'"));
    assert!(err.to_string().contains("activateTab"));
    let hover_err = svc
        .execute_command(
            "hover",
            &json!({"x":5.0,"y":5.0}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert!(hover_err
        .to_string()
        .contains("DOM hover fallback found no element"));

    let sel_err = svc
        .execute_command(
            "click",
            &json!({ "selector": "#missing", "auto_wait": false }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert!(sel_err.to_string().contains("selector not found"));

    mode.store(3, Ordering::SeqCst);
    let exc_err = svc
        .execute_command(
            "click",
            &json!({ "element_index": 1, "auto_wait": false }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert!(exc_err
        .to_string()
        .contains("DOM click fallback threw exception"));

    mode.store(4, Ordering::SeqCst);
    let nf_err = svc
        .execute_command(
            "click",
            &json!({ "element_index": 1, "auto_wait": false }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert!(nf_err.to_string().contains("detached"));

    mode.store(1, Ordering::SeqCst);
    let mut direct_session = CdpSession::connect(cfg.browser_use.cdp_endpoint.as_deref().unwrap())
        .await
        .unwrap();
    direct_session.attach_to_target("tab-bg").await.unwrap();
    direct_session
        .click_point(50.0, 40.0, crate::computer::MouseButton::Left, 1)
        .await
        .unwrap();
}

#[tokio::test]
async fn same_tab_wait_for_response_runs_concurrently_with_click_without_deadlock() {
    use crate::browser::BrowserService;
    use crate::config::AutomationConfig;
    use crate::policy::{AbortSwitch, AutomationScope};
    use futures_util::{SinkExt, StreamExt};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tempfile::tempdir;
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message;

    let click_count = Arc::new(AtomicUsize::new(0));
    let click_srv = click_count.clone();
    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_endpoint = format!(
        "ws://127.0.0.1:{}/devtools/browser/concurrent",
        ws_listener.local_addr().unwrap().port()
    );

    tokio::spawn(async move {
        while let Ok((stream, _)) = ws_listener.accept().await {
            let click_srv = click_srv.clone();
            tokio::spawn(async move {
                let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                    return;
                };
                while let Some(Ok(Message::Text(txt))) = ws.next().await {
                    let req: Value = serde_json::from_str(&txt).unwrap();
                    let id = req["id"].as_u64().unwrap();
                    let method = req["method"].as_str().unwrap_or("");
                    let params = &req["params"];
                    let sid = req.get("sessionId").and_then(Value::as_str);

                    let result = match method {
                        "Browser.getVersion" => json!({
                            "product": "Chrome/152.0.0.0",
                            "userAgent": "Mozilla/5.0 HeadlessChrome/152.0.0.0"
                        }),
                        "Target.getTargets" => json!({
                            "targetInfos": [
                                { "targetId": "tab-conc", "type": "page", "title": "Conc", "url": "https://example.com/" }
                            ]
                        }),
                        "Target.attachToTarget" => json!({ "sessionId": "sid-conc" }),
                        "Target.createTarget" => json!({ "targetId": "tab-new" }),
                        "Runtime.evaluate" => {
                            let expr = params["expression"].as_str().unwrap_or("");
                            if expr.contains("visibilityState") {
                                json!({ "result": { "value": false } })
                            } else if expr.contains("sessionStorage.getItem") {
                                json!({ "result": { "value": "sess-val" } })
                            } else if expr.contains("ACTIONABILITY_FN_JS")
                                || expr.contains("elementFromPoint")
                            {
                                json!({
                                    "result": {
                                        "value": {
                                            "ok": true, "ready": true, "found": true, "occluded": false,
                                            "x": 16.0, "y": 300.0, "cx": 40.0, "cy": 306.0,
                                            "click_x": 40.0, "click_y": 306.0,
                                            "width": 160.0, "height": 40.0
                                        }
                                    }
                                })
                            } else {
                                json!({ "result": { "value": {} } })
                            }
                        }
                        "Input.dispatchMouseEvent" => {
                            if params["type"] == "mouseReleased" {
                                click_srv.fetch_add(1, Ordering::SeqCst);
                                // Emit a non-matching response followed by the matching response.
                                let noise_ev = json!({
                                    "method": "Network.responseReceived",
                                    "sessionId": sid.unwrap_or("sid-conc"),
                                    "params": {
                                        "requestId": "req-noise",
                                        "response": { "url": "https://example.com/static.css", "status": 200, "mimeType": "text/css" }
                                    }
                                });
                                let _ = ws.send(Message::Text(noise_ev.to_string().into())).await;
                                let hit_ev = json!({
                                    "method": "Network.responseReceived",
                                    "sessionId": sid.unwrap_or("sid-conc"),
                                    "params": {
                                        "requestId": "req-ping",
                                        "response": { "url": "https://example.com/api/ping", "status": 200, "mimeType": "application/json" }
                                    }
                                });
                                let _ = ws.send(Message::Text(hit_ev.to_string().into())).await;
                                let fin_ev = json!({
                                    "method": "Network.loadingFinished",
                                    "sessionId": sid.unwrap_or("sid-conc"),
                                    "params": { "requestId": "req-ping" }
                                });
                                let _ = ws.send(Message::Text(fin_ev.to_string().into())).await;
                            }
                            json!({})
                        }
                        "Network.getResponseBody" => json!({
                            "body": "{\"status\":\"pong-ok\"}",
                            "base64Encoded": false
                        }),
                        "Accessibility.getFullAXTree" => json!({
                            "nodes": [
                                { "nodeId": "n1", "backendDOMNodeId": 101, "role": { "value": "button" }, "name": { "value": "Ping" } }
                            ]
                        }),
                        "Page.getFrameTree" => json!({
                            "frameTree": { "frame": { "id": "main" }, "childFrames": [] }
                        }),
                        "Runtime.callFunctionOn" => {
                            let fn_decl = params["functionDeclaration"].as_str().unwrap_or("");
                            if fn_decl.contains("selected_value") {
                                let req_arg = &params["arguments"][0]["value"];
                                json!({
                                    "result": {
                                        "value": {
                                            "selected_value": "a",
                                            "selected_label": "Alpha",
                                            "selected_index": 0,
                                            "selected_values": req_arg["values"],
                                            "selected_labels": req_arg["labels"],
                                            "selected_indices": req_arg["indices"],
                                            "multiple": true
                                        }
                                    }
                                })
                            } else {
                                json!({ "result": { "value": {} } })
                            }
                        }
                        "DOM.resolveNode" => json!({ "object": { "objectId": "obj-sel" } }),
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
    let svc = Arc::new(BrowserService::new(AbortSwitch::new()));
    let mut cfg = AutomationConfig::default();
    cfg.browser_use.cdp_endpoint = Some(ws_endpoint);

    // 1. Verify status detects HeadlessChrome from ws:// Browser.getVersion userAgent
    let status = svc
        .execute_command(
            "status",
            &json!({}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(status["headless"], true);

    // 2. Verify tabs & open_tab expose both `id` and `tab_id`
    let tabs = svc
        .execute_command(
            "tabs",
            &json!({}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(tabs["tabs"][0]["id"], "tab-conc");
    assert_eq!(tabs["tabs"][0]["tab_id"], "tab-conc");
    let opened = svc
        .execute_command(
            "open_tab",
            &json!({ "url": "https://example.com/" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(opened["id"], "tab-new");
    assert_eq!(opened["tab_id"], "tab-new");

    // 3. Concurrent wait_for_response + click on the SAME tab must finish without deadlock!
    let t0 = Instant::now();
    let svc_w = svc.clone();
    let cfg_w = cfg.clone();
    let dir_w = dir.path().to_path_buf();
    let wait_fut = async move {
        svc_w
            .execute_command(
                "wait_for_response",
                &json!({
                    "tab_id": "tab-conc",
                    "url_pattern": "/api/ping",
                    "status": 200,
                    "include_body": true,
                    "timeout_ms": 3000
                }),
                AutomationScope::Observe,
                &cfg_w,
                &dir_w,
                None,
            )
            .await
    };
    let svc_c = svc.clone();
    let cfg_c = cfg.clone();
    let dir_c = dir.path().to_path_buf();
    let click_fut = async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        svc_c
            .execute_command(
                "click",
                &json!({ "tab_id": "tab-conc", "x": 20.0, "y": 30.0 }),
                AutomationScope::Control,
                &cfg_c,
                &dir_c,
                None,
            )
            .await
    };
    let (wait_res, click_res) = tokio::join!(wait_fut, click_fut);
    let elapsed = t0.elapsed();
    let wait_val = wait_res.expect("concurrent wait_for_response must succeed");
    click_res.expect("concurrent click must succeed");
    assert_eq!(click_count.load(Ordering::SeqCst), 1);
    assert_eq!(wait_val["matched"], true);
    assert_eq!(wait_val["tab_id"], "tab-conc");
    assert!(wait_val["body"].as_str().unwrap().contains("pong-ok"));
    assert!(
        elapsed < Duration::from_millis(1500),
        "concurrent wait_for_response + click took too long ({elapsed:?}), possible lock contention"
    );

    // 4. Subsequent buffered match without include_body succeeds immediately.
    let buf_hit = svc
        .execute_command(
            "wait_for_response",
            &json!({ "tab_id": "tab-conc", "url_pattern": "/api/ping", "include_body": false, "timeout_ms": 0 }),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(buf_hit["matched"], true);
    assert!(buf_hit["body"].is_null());

    // 5. Timeout returns structured RESPONSE_TIMEOUT; invalid pattern returns InvalidArgument.
    let timeout_err = svc
        .execute_command(
            "wait_for_response",
            &json!({ "tab_id": "tab-conc", "url_pattern": "/never-matches", "timeout_ms": 60 }),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(timeout_err.error_code(), "RESPONSE_TIMEOUT");
    assert!(parse_wait_for_response_args(&json!({ "url_pattern": "   " })).is_err());

    // 6. Probed unoccluded click_x/click_y overrides center on partially covered element.
    let probed_click = svc
        .execute_command(
            "click",
            &json!({ "tab_id": "tab-conc", "selector": "#covered-btn" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(probed_click["clicked"]["x"], 40.0);
    assert_eq!(probed_click["clicked"]["y"], 306.0);

    let probed_hover = svc
        .execute_command(
            "hover",
            &json!({ "tab_id": "tab-conc", "selector": "#covered-btn" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(probed_hover["hovered"]["x"], 40.0);
    assert_eq!(probed_hover["hovered"]["y"], 306.0);

    // 7. disable_diff: true updates baseline so immediate disable_diff: false returns is_diff: true.
    let s_full = svc
        .execute_command(
            "state",
            &json!({ "tab_id": "tab-conc", "disable_diff": true, "include_bounds": false }),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(s_full["is_diff"], false);
    let s_diff = svc
        .execute_command(
            "state",
            &json!({ "tab_id": "tab-conc", "disable_diff": false, "include_bounds": false }),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(s_diff["is_diff"], true);

    // 8. select_option multi-select (values, labels, indices, additive) + storage_type alias.
    let multi = svc
        .execute_command(
            "select_option",
            &json!({
                "tab_id": "tab-conc",
                "element_index": 1,
                "values": ["a", "b"],
                "labels": ["Alpha", "Beta"],
                "indices": [0, 1],
                "additive": true
            }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(multi["selected_values"], json!(["a", "b"]));
    assert_eq!(multi["selected_labels"], json!(["Alpha", "Beta"]));
    assert_eq!(multi["selected_indices"], json!([0, 1]));
    assert_eq!(multi["multiple"], true);

    let stg = svc
        .execute_command(
            "storage",
            &json!({ "tab_id": "tab-conc", "storage_type": "session", "action": "get", "key": "k1" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(stg["kind"], "session");
    assert_eq!(stg["value"], "sess-val");
}

#[tokio::test]
async fn wait_for_response_covers_evicted_session_body_truncation_failed_requests_and_actionable_helpers(
) {
    use crate::browser::cdp_forms::SelectOptionRequest;
    use crate::browser::BrowserService;
    use crate::config::AutomationConfig;
    use crate::policy::{AbortSwitch, AutomationScope};
    use futures_util::{SinkExt, StreamExt};
    use std::sync::Arc;
    use tempfile::tempdir;
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message;

    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_endpoint = format!(
        "ws://127.0.0.1:{}/devtools/browser/cov-extra",
        ws_listener.local_addr().unwrap().port()
    );
    let big_body = "x".repeat(33_000);
    let big_body_srv = big_body.clone();

    tokio::spawn(async move {
        while let Ok((stream, _)) = ws_listener.accept().await {
            let big_body_srv = big_body_srv.clone();
            tokio::spawn(async move {
                let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                    return;
                };
                while let Some(Ok(Message::Text(txt))) = ws.next().await {
                    let req: Value = serde_json::from_str(&txt).unwrap();
                    let id = req["id"].as_u64().unwrap();
                    let method = req["method"].as_str().unwrap_or("");
                    let sid = req.get("sessionId").and_then(Value::as_str);
                    let result = match method {
                        "Target.getTargets" => json!({
                            "targetInfos": [
                                { "targetId": "tab-cov", "type": "page", "title": "Cov", "url": "https://example.com/" }
                            ]
                        }),
                        "Target.attachToTarget" => json!({ "sessionId": "sid-cov" }),
                        "Network.enable" => {
                            let failed_ev = json!({
                                "method": "Network.loadingFailed",
                                "sessionId": sid.unwrap_or("sid-cov"),
                                "params": { "requestId": "req-fail", "errorText": "net::ERR_FAILED" }
                            });
                            let _ = ws.send(Message::Text(failed_ev.to_string().into())).await;
                            let big_ev = json!({
                                "method": "Network.responseReceived",
                                "sessionId": sid.unwrap_or("sid-cov"),
                                "params": {
                                    "requestId": "req-big",
                                    "response": { "url": "https://example.com/api/big", "status": 200, "mimeType": "text/plain" }
                                }
                            });
                            let _ = ws.send(Message::Text(big_ev.to_string().into())).await;
                            let fin_ev = json!({
                                "method": "Network.loadingFinished",
                                "sessionId": sid.unwrap_or("sid-cov"),
                                "params": { "requestId": "req-big" }
                            });
                            let _ = ws.send(Message::Text(fin_ev.to_string().into())).await;
                            json!({})
                        }
                        "Network.getResponseBody" => json!({
                            "body": big_body_srv,
                            "base64Encoded": false
                        }),
                        "Runtime.evaluate" => json!({
                            "result": {
                                "value": {
                                    "ok": true, "ready": true, "found": true, "occluded": false,
                                    "x": 10.0, "y": 20.0, "click_x": 15.0, "click_y": 25.0
                                }
                            }
                        }),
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
    let svc = Arc::new(BrowserService::new(AbortSwitch::new()));
    let mut cfg = AutomationConfig::default();
    cfg.browser_use.cdp_endpoint = Some(ws_endpoint.clone());

    // 1. Direct CdpSession ensure_actionable + select_options_in_session empty error + body truncation + failed_requests timeout
    let mut direct = CdpSession::connect(&ws_endpoint).await.unwrap();
    direct.attach_to_target("tab-cov").await.unwrap();
    direct.ensure_actionable(None, None, 100).await.unwrap();
    direct
        .ensure_actionable(None, Some("#btn"), 100)
        .await
        .unwrap();
    assert!(direct
        .select_options_in_session(None, Some("select"), SelectOptionRequest::default(), None)
        .await
        .is_err());

    let big = direct
        .wait_for_response("/api/big", Some(200), true, 1000)
        .await
        .unwrap();
    assert_eq!(big["body_truncated"], true);
    assert_eq!(big["body_total_chars"], 33_000);

    let to_err = direct
        .wait_for_response("/api/missing", None, false, 60)
        .await
        .unwrap_err();
    let to_struct = to_err.to_structured();
    assert_eq!(to_struct.error_code, "RESPONSE_TIMEOUT");
    assert!(to_struct
        .details
        .as_ref()
        .and_then(|d| d.get("failed_requests"))
        .is_some());

    // 2. Evict cached session during exec_wait_for_response poll loop to exercise reconnect recheck path.
    let svc_ev = svc.clone();
    let cfg_ev = cfg.clone();
    let dir_ev = dir.path().to_path_buf();
    let wait_ev = tokio::spawn(async move {
        svc_ev
            .execute_command(
                "wait_for_response",
                &json!({ "tab_id": "tab-cov", "url_pattern": "/api/never", "timeout_ms": 120 }),
                AutomationScope::Observe,
                &cfg_ev,
                &dir_ev,
                None,
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(15)).await;
    svc.sessions.lock().await.clear();
    let ev_res = wait_ev.await.unwrap();
    assert!(ev_res.is_err());
}
