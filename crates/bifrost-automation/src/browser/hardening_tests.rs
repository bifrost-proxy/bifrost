use std::io::{self, Cursor, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

use crate::browser::cdp::CdpSession;
use crate::browser::cdp_events::{CdpEventStore, MAX_EVENT_BUFFER};
use crate::browser::cdp_forms::{select_all_cdp_modifiers, MODERN_SET_VALUE_JS};
use crate::browser::extension::{
    bridge_endpoint_file_path, read_native_message, remove_bridge_endpoint_if_owned,
    resolve_host_request_timeout, run_browser_host_with_io, write_bridge_endpoint_atomic,
    write_native_message, write_native_message_with_limit, BridgeEndpointFile, BridgeProtocolMode,
    ExtensionBridgeClient, MAX_HOST_TO_EXTENSION_MSG_BYTES, MAX_NATIVE_READ_BYTES,
};
use crate::browser::BrowserService;
use crate::config::{AutomationConfig, BrowserOriginPolicy, BrowserUseConfig};
use crate::policy::{
    enforce_browser_operation_origin_policy, enforce_origin_capability, AbortSwitch,
    AutomationScope,
};

struct ChannelReader {
    rx: mpsc::Receiver<Vec<u8>>,
    buf: Vec<u8>,
    pos: usize,
}

impl ChannelReader {
    fn new(rx: mpsc::Receiver<Vec<u8>>) -> Self {
        Self {
            rx,
            buf: Vec::new(),
            pos: 0,
        }
    }
}

impl Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.pos >= self.buf.len() {
            match self.rx.recv() {
                Ok(chunk) => {
                    self.buf = chunk;
                    self.pos = 0;
                }
                Err(_) => return Ok(0),
            }
        }
        let n = (self.buf.len() - self.pos).min(out.len());
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

struct ChannelWriter {
    tx: mpsc::Sender<Vec<u8>>,
}

impl Write for ChannelWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.tx
            .send(data.to_vec())
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "closed"))?;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn frame_native_msg(msg: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    write_native_message(&mut out, msg).unwrap();
    out
}

#[test]
fn cdp_event_store_tracks_inflight_requests_ignores_streams_and_bounds_capacity() {
    let mut store = CdpEventStore::default();
    assert_eq!(store.in_flight_request_count(), 0);
    assert!(store.last_network_activity().is_none());

    // Normal XHR/Fetch request increments in-flight count.
    store.record(
        "Network.requestWillBeSent",
        &json!({ "requestId": "r1", "type": "Fetch" }),
    );
    assert_eq!(store.in_flight_request_count(), 1);
    assert!(store.last_network_activity().is_some());

    // Long-lived WebSocket / EventSource must not block network_idle.
    store.record(
        "Network.requestWillBeSent",
        &json!({ "requestId": "ws1", "type": "WebSocket" }),
    );
    store.record(
        "Network.requestWillBeSent",
        &json!({ "requestId": "es1", "type": "EventSource" }),
    );
    assert_eq!(store.in_flight_request_count(), 1);

    // Loading finished / failed clears in-flight entry.
    store.record(
        "Network.requestWillBeSent",
        &json!({ "requestId": "r2", "type": "XHR" }),
    );
    assert_eq!(store.in_flight_request_count(), 2);
    store.record("Network.loadingFinished", &json!({ "requestId": "r1" }));
    assert_eq!(store.in_flight_request_count(), 1);
    store.record(
        "Network.loadingFailed",
        &json!({ "requestId": "r2", "errorText": "net::ERR_ABORTED" }),
    );
    assert_eq!(store.in_flight_request_count(), 0);

    // Capacity bound evicts oldest when exceeding MAX_EVENT_BUFFER * 2.
    for i in 0..(MAX_EVENT_BUFFER * 2 + 10) {
        store.record(
            "Network.requestWillBeSent",
            &json!({ "requestId": format!("req-{i}"), "type": "Fetch" }),
        );
    }
    assert_eq!(store.in_flight_request_count(), MAX_EVENT_BUFFER * 2);

    // Stale pruning and explicit clear.
    store.prune_stale_inflight(Duration::ZERO);
    assert_eq!(store.in_flight_request_count(), 0);
    store.record(
        "Network.requestWillBeSent",
        &json!({ "requestId": "r3", "type": "Fetch" }),
    );
    store.clear_network_inflight();
    assert_eq!(store.in_flight_request_count(), 0);
    assert!(store.last_network_activity().is_none());
}

#[tokio::test]
async fn wait_for_network_idle_tracks_real_cdp_in_flight_requests_and_cleans_up_network_domain() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ws_url = format!("ws://127.0.0.1:{}/devtools/page/net-idle", addr.port());

    let mode = Arc::new(AtomicUsize::new(0));
    let mode_srv = Arc::clone(&mode);
    let net_disable_calls = Arc::new(AtomicUsize::new(0));
    let net_disable_srv = Arc::clone(&net_disable_calls);

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let m = Arc::clone(&mode_srv);
            let dis = Arc::clone(&net_disable_srv);
            tokio::spawn(async move {
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                let mut eval_count = 0usize;
                while let Some(Ok(Message::Text(raw))) = ws.next().await {
                    let req: Value = serde_json::from_str(&raw).unwrap();
                    let id = req["id"].as_u64().unwrap();
                    let method = req["method"].as_str().unwrap_or("");
                    match method {
                        "Network.enable" => {
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "id": id, "result": {} }).to_string().into(),
                                ))
                                .await;
                            // Emit an in-flight Fetch request immediately.
                            let _ = ws
                                .send(Message::Text(
                                    json!({
                                        "method": "Network.requestWillBeSent",
                                        "params": { "requestId": "slow-1", "type": "Fetch" }
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                            // Also emit a WebSocket request which must not block idle.
                            let _ = ws
                                .send(Message::Text(
                                    json!({
                                        "method": "Network.requestWillBeSent",
                                        "params": { "requestId": "ws-live", "type": "WebSocket" }
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                        }
                        "Network.disable" => {
                            dis.fetch_add(1, Ordering::SeqCst);
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "id": id, "result": {} }).to_string().into(),
                                ))
                                .await;
                        }
                        "Runtime.evaluate" => {
                            eval_count += 1;
                            if m.load(Ordering::SeqCst) == 0 && eval_count == 3 {
                                // Settle slow-1 after a few polls so wait_for must wait past it + quiet window.
                                let _ = ws
                                    .send(Message::Text(
                                        json!({
                                            "method": "Network.loadingFinished",
                                            "params": { "requestId": "slow-1" }
                                        })
                                        .to_string()
                                        .into(),
                                    ))
                                    .await;
                            }
                            let _ = ws
                                .send(Message::Text(
                                    json!({
                                        "id": id,
                                        "result": {
                                            "result": {
                                                "value": { "ready": true, "readyState": "complete" }
                                            }
                                        }
                                    })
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

    // Mode 0: slow-1 settles mid-wait, then quiet window elapses -> succeeds and disables temporary Network domain.
    let mut sess = CdpSession::connect(&ws_url).await.unwrap();
    let started = Instant::now();
    let ok = sess.wait_for(None, None, true, 2500, 30).await.unwrap();
    assert_eq!(ok["matched"], true);
    assert!(
        started.elapsed() >= Duration::from_millis(450),
        "must wait full quiet window after in-flight request settles"
    );
    assert_eq!(net_disable_calls.load(Ordering::SeqCst), 1);
    assert_eq!(sess.in_flight_request_count(), 0);

    // Mode 1: slow-1 never settles -> times out with in_flight_requests == 1 in error details.
    mode.store(1, Ordering::SeqCst);
    let mut sess2 = CdpSession::connect(&ws_url).await.unwrap();
    let err = sess2
        .wait_for(None, None, true, 300, 25)
        .await
        .expect_err("must time out while request remains in-flight");
    let structured = err.to_structured();
    assert_eq!(structured.error_code, "WAIT_TIMEOUT");
    assert_eq!(
        structured
            .details
            .as_ref()
            .and_then(|d| d.get("in_flight_requests"))
            .and_then(Value::as_u64),
        Some(1)
    );
    assert_eq!(net_disable_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn oopif_filters_other_tabs_and_never_falls_back_to_zero_offset() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_url = format!(
        "ws://127.0.0.1:{}/devtools/browser/oopif-isolation",
        listener.local_addr().unwrap().port()
    );
    let attached_targets = Arc::new(Mutex::new(Vec::<String>::new()));
    let attached_srv = Arc::clone(&attached_targets);
    let fail_owner_later = Arc::new(AtomicBool::new(false));
    let fail_owner_srv = Arc::clone(&fail_owner_later);

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let att = Arc::clone(&attached_srv);
            let fail_later = Arc::clone(&fail_owner_srv);
            tokio::spawn(async move {
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                while let Some(Ok(Message::Text(raw))) = ws.next().await {
                    let req: Value = serde_json::from_str(&raw).unwrap();
                    let id = req["id"].as_u64().unwrap();
                    let method = req["method"].as_str().unwrap_or("");
                    let sid = req.get("sessionId").and_then(Value::as_str);
                    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

                    let reply = match method {
                        "Target.getTargets" => json!({
                            "id": id,
                            "result": {
                                "targetInfos": [
                                    { "targetId": "tab-a", "type": "page", "title": "Tab A", "url": "https://a.example/" },
                                    { "targetId": "oopif-mine", "type": "iframe", "title": "Mine", "url": "https://pay.example/" },
                                    { "targetId": "oopif-other-tab", "type": "iframe", "title": "Other", "url": "https://other.example/" }
                                ]
                            }
                        }),
                        "Target.attachToTarget" => {
                            let tid = params["targetId"].as_str().unwrap_or("").to_string();
                            att.lock().push(tid.clone());
                            json!({ "id": id, "result": { "sessionId": format!("sid-{tid}") } })
                        }
                        "Page.getFrameTree" => json!({
                            "id": id,
                            "result": { "frameTree": { "frame": { "id": "tab-a" }, "childFrames": [] } }
                        }),
                        "DOM.getFrameOwner" => {
                            let fid = params["frameId"].as_str().unwrap_or("");
                            if fid == "oopif-mine" && !fail_later.load(Ordering::SeqCst) {
                                json!({ "id": id, "result": { "backendNodeId": 500 } })
                            } else {
                                json!({
                                    "id": id,
                                    "error": { "code": -32000, "message": "No frame with given id found" }
                                })
                            }
                        }
                        "DOM.resolveNode" => {
                            let bid = params["backendNodeId"].as_i64().unwrap_or(0);
                            json!({ "id": id, "result": { "object": { "objectId": format!("obj-{bid}") } } })
                        }
                        "Runtime.callFunctionOn" => {
                            let fn_decl = params["functionDeclaration"].as_str().unwrap_or("");
                            if fn_decl.contains("oopif_x") {
                                json!({ "id": id, "result": { "result": { "value": { "oopif_x": 110.0, "oopif_y": 220.0 } } } })
                            } else if fn_decl.contains("center_x") {
                                json!({ "id": id, "result": { "result": { "value": { "center_x": 20.0, "center_y": 10.0 } } } })
                            } else {
                                json!({ "id": id, "result": { "result": { "value": { "ok": true, "ready": true, "found": true, "occluded": false, "x": 20.0, "y": 10.0 } } } })
                            }
                        }
                        "DOM.getBoxModel" => json!({
                            "id": id,
                            "result": { "model": { "border": [5, 5, 45, 5, 45, 25, 5, 25], "content": [5, 5, 45, 5, 45, 25, 5, 25] } }
                        }),
                        "Accessibility.getFullAXTree" if sid == Some("sid-oopif-mine") => json!({
                            "id": id,
                            "result": {
                                "nodes": [{
                                    "nodeId": "oo-1",
                                    "backendDOMNodeId": 901,
                                    "role": { "value": "button" },
                                    "name": { "value": "Pay Now" }
                                }]
                            }
                        }),
                        "Accessibility.getFullAXTree" => json!({
                            "id": id,
                            "result": {
                                "nodes": [{
                                    "nodeId": "m-1",
                                    "backendDOMNodeId": 101,
                                    "role": { "value": "button" },
                                    "name": { "value": "Main Button" }
                                }]
                            }
                        }),
                        _ => json!({ "id": id, "result": {} }),
                    };
                    let _ = ws.send(Message::Text(reply.to_string().into())).await;
                }
            });
        }
    });

    let dir = tempdir().unwrap();
    let mut cfg = AutomationConfig::default();
    cfg.browser_use.cdp_endpoint = Some(ws_url);
    let svc = BrowserService::new(AbortSwitch::new());

    let st = svc
        .execute_command(
            "state",
            &json!({ "tab_id": "tab-a", "include_snapshot": true }),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    let elements = st["snapshot"]["elements"].as_array().unwrap();
    assert_eq!(elements.len(), 2);
    assert_eq!(elements[1]["name"], "Pay Now");
    assert_eq!(elements[1]["frame_id"], "oopif:oopif-mine");
    assert_eq!(elements[1]["bounds"]["x"], 115.0);
    assert_eq!(elements[1]["bounds"]["y"], 225.0);

    // Other tab's OOPIF must NEVER have been attached.
    let attached = attached_targets.lock().clone();
    assert!(attached.contains(&"oopif-mine".to_string()));
    assert!(!attached.contains(&"oopif-other-tab".to_string()));

    // If owner disappears before click, refresh_oopif_offset must error instead of clicking at (0, 0).
    fail_owner_later.store(true, Ordering::SeqCst);
    let click_err = svc
        .execute_command(
            "click",
            &json!({ "tab_id": "tab-a", "element_index": 2 }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .expect_err("must reject missing OOPIF owner offset instead of silent (0,0)");
    assert!(click_err
        .to_string()
        .contains("frame owner offset unavailable"));
}

#[tokio::test]
async fn extension_bridge_supports_oopif_session_id_dynamic_timeout_dialog_early_release_and_pid_safe_cleanup(
) {
    let dir = tempdir().unwrap();
    let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>();
    let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>();

    let data_dir = dir.path().to_path_buf();
    let host_task = tokio::spawn(async move {
        // Deliberately tiny default host timeout (150ms) to prove per-call timeout overrides it.
        run_browser_host_with_io(
            &data_dir,
            BridgeProtocolMode::Bifrost,
            ChannelReader::new(in_rx),
            ChannelWriter { tx: out_tx },
            Duration::from_millis(150),
        )
        .await
    });

    // Wait for browser-host.json to appear.
    let ep_path = bridge_endpoint_file_path(dir.path());
    for _ in 0..50 {
        if ep_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(ep_path.exists());

    let seen_session_ids = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let seen_sid_ext = Arc::clone(&seen_session_ids);
    let ext_thread = std::thread::spawn(move || {
        let mut reader = ChannelReader::new(out_rx);
        while let Ok(Some(req)) = read_native_message(&mut reader) {
            let id = req["id"].clone();
            let method = req["method"].as_str().unwrap_or("");
            if method == "__test_shutdown" {
                break;
            }
            let params = req["params"].clone();
            if method == "executeCdp" {
                let cdp_method = params["method"].as_str().unwrap_or("");
                let sid = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                seen_sid_ext.lock().push(sid.clone());
                match cdp_method {
                    "Page.printToPDF" => {
                        // Sleep longer than default 150ms host timeout to verify per-call timeout works.
                        std::thread::sleep(Duration::from_millis(260));
                        let pdf_b64 = base64::engine::general_purpose::STANDARD
                            .encode(b"%PDF-1.4\nhello\n%%EOF");
                        let _ = in_tx.send(frame_native_msg(&json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "data": pdf_b64 }
                        })));
                    }
                    "Input.dispatchMouseEvent" | "Runtime.evaluate"
                        if params
                            .pointer("/params/expression")
                            .and_then(Value::as_str)
                            .is_some_and(|e| e.contains("triggerAlert"))
                            || cdp_method == "Input.dispatchMouseEvent" =>
                    {
                        // Simulate Chrome hanging sendCommand while pushing Page.javascriptDialogOpening!
                        let _ = in_tx.send(frame_native_msg(&json!({
                            "event": "cdpEvent",
                            "tabId": 77,
                            "method": "Page.javascriptDialogOpening",
                            "params": { "type": "alert", "message": "Modal from extension!" }
                        })));
                    }
                    "Target.getTargets" => {
                        let _ = in_tx.send(frame_native_msg(&json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "targetInfos": [
                                    { "targetId": "ext-oopif-1", "type": "iframe", "url": "https://sso.example/" }
                                ]
                            }
                        })));
                    }
                    "DOM.getFrameOwner" => {
                        let _ = in_tx.send(frame_native_msg(&json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "backendNodeId": 300 }
                        })));
                    }
                    "DOM.getBoxModel" => {
                        let _ = in_tx.send(frame_native_msg(&json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "model": { "border": [40, 50, 140, 50, 140, 90, 40, 90] } }
                        })));
                    }
                    "Target.attachToTarget" => {
                        let _ = in_tx.send(frame_native_msg(&json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "sessionId": "ext-sid-oopif-1" }
                        })));
                    }
                    "Accessibility.getFullAXTree" if sid.as_deref() == Some("ext-sid-oopif-1") => {
                        let _ = in_tx.send(frame_native_msg(&json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "nodes": [{
                                    "nodeId": "e1",
                                    "backendDOMNodeId": 888,
                                    "role": { "value": "button" },
                                    "name": { "value": "SSO Continue" }
                                }]
                            }
                        })));
                    }
                    _ => {
                        let _ = in_tx.send(frame_native_msg(&json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {}
                        })));
                    }
                }
            } else {
                let _ = in_tx.send(frame_native_msg(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "ok": true }
                })));
            }
        }
    });

    let client = ExtensionBridgeClient::load_from(dir.path()).unwrap();
    let mut sess = CdpSession::from_extension_bridge(client.clone(), 77);
    assert!(sess.supports_oopif_sessions());

    // 1. Dynamic per-call timeout allows print_pdf (260ms) to succeed despite 150ms default host timeout,
    //    AND `output` writes the PDF to disk and returns `saved_to`.
    let pdf_path = dir.path().join("nested").join("repl-out.pdf");
    let pdf_res = sess
        .print_pdf(&json!({ "output": pdf_path.to_string_lossy() }))
        .await
        .expect("print_pdf with per-call timeout should succeed");
    assert_eq!(pdf_res["saved_to"], pdf_path.display().to_string());
    assert!(pdf_res.get("data_base64").is_none());
    assert_eq!(std::fs::read(&pdf_path).unwrap(), b"%PDF-1.4\nhello\n%%EOF");

    // 2. Extension-mode OOPIF attaches and routes sessionId through executeCdp.
    let oopif_els = sess
        .collect_oopif_ax_elements(&std::collections::HashSet::new(), 8, 50, 1, true, false)
        .await
        .unwrap();
    assert_eq!(oopif_els.len(), 1);
    assert_eq!(oopif_els[0].name.as_deref(), Some("SSO Continue"));
    assert!(seen_session_ids
        .lock()
        .contains(&Some("ext-sid-oopif-1".to_string())));

    // 3. Extension-mode Page.javascriptDialogOpening early-release unblocks immediately (no 15s hang!).
    let t0 = Instant::now();
    let mouse_res = sess
        .send_command(
            "Input.dispatchMouseEvent",
            json!({ "type": "mousePressed" }),
        )
        .await
        .expect("mouse input should yield Ok({}) when JS dialog opens");
    assert_eq!(mouse_res, json!({}));
    assert!(t0.elapsed() < Duration::from_secs(2));
    assert_eq!(
        sess.pending_dialog().map(|d| d.message.as_str()),
        Some("Modal from extension!")
    );

    let eval_err = sess
        .send_command(
            "Runtime.evaluate",
            json!({ "expression": "triggerAlert()" }),
        )
        .await
        .expect_err("Runtime.evaluate should return dialog error immediately");
    assert!(eval_err.to_string().contains("handle_dialog"));

    // 4. Dual-host endpoint ownership protection: overwrite browser-host.json with another host's info,
    //    then shut down Host A -> Host B's endpoint file MUST remain untouched!
    let other_host = BridgeEndpointFile {
        port: 55555,
        token: "other-host-token".to_string(),
        mode: BridgeProtocolMode::Bifrost,
        pid: std::process::id().wrapping_add(99),
        host_version: Some(env!("CARGO_PKG_VERSION").to_string()),
    };
    write_bridge_endpoint_atomic(&ep_path, &other_host).unwrap();

    let _ = client
        .call_with_timeout("__test_shutdown", json!({}), Duration::from_millis(200))
        .await;
    ext_thread.join().unwrap();
    host_task.await.unwrap().unwrap();

    assert!(
        ep_path.exists(),
        "exiting host must NOT delete another active host's browser-host.json"
    );
    let kept: BridgeEndpointFile =
        serde_json::from_str(&std::fs::read_to_string(&ep_path).unwrap()).unwrap();
    assert_eq!(kept.token, "other-host-token");
    assert!(remove_bridge_endpoint_if_owned(
        &ep_path,
        other_host.pid,
        &other_host.token,
        other_host.port
    ));
    assert!(!ep_path.exists());

    // Helper coverage for resolve_host_request_timeout
    assert_eq!(
        resolve_host_request_timeout(&json!({}), Duration::from_secs(14)),
        Duration::from_secs(14)
    );
    assert_eq!(
        resolve_host_request_timeout(&json!({ "timeout_ms": 60_000 }), Duration::from_secs(14)),
        Duration::from_millis(59_500)
    );
    assert_eq!(
        resolve_host_request_timeout(&json!({ "timeout_ms": 400 }), Duration::from_secs(14)),
        Duration::from_millis(400)
    );
}

#[test]
fn native_messaging_enforces_1mib_host_to_extension_limit_without_corrupting_stream() {
    let oversized = json!({
        "jsonrpc": "2.0",
        "id": "bifrost:99",
        "method": "executeCdp",
        "params": { "blob": "a".repeat(MAX_HOST_TO_EXTENSION_MSG_BYTES + 128) }
    });
    let mut out = Vec::new();
    let err = write_native_message(&mut out, &oversized)
        .expect_err("Host -> Extension write > 1 MiB must fail cleanly");
    assert!(err.to_string().contains("1048576"));
    assert!(
        out.is_empty(),
        "must not write partial bytes to stdout before failing"
    );

    // Extension -> Host (or upstream host forward) still supports up to MAX_NATIVE_READ_BYTES (16 MiB).
    let mut inbound = Vec::new();
    write_native_message_with_limit(&mut inbound, &oversized, MAX_NATIVE_READ_BYTES)
        .expect("read-side framing allows >1 MiB responses");
    let mut cursor = Cursor::new(inbound);
    let decoded = read_native_message(&mut cursor).unwrap().unwrap();
    assert_eq!(decoded["id"], "bifrost:99");
}

#[tokio::test]
async fn background_js_mv3_persistence_non_stealing_tab_and_oopif_session_id_behavior() {
    let manifest: Value =
        serde_json::from_str(include_str!("../../assets/browser-extension/manifest.json")).unwrap();
    let perms = manifest["permissions"].as_array().unwrap();
    assert!(
        perms.iter().any(|p| p.as_str() == Some("storage")),
        "manifest.json must declare storage permission for chrome.storage.session"
    );

    let bg_src = include_str!("../../assets/browser-extension/background.js");
    let rt = rquickjs::AsyncRuntime::new().unwrap();
    let ctx = rquickjs::AsyncContext::full(&rt).await.unwrap();
    ctx.with(|ctx| {
        let harness = format!(
            r#"
            const sessionStore = {{}};
            const createdTabs = [];
            const sentCommands = [];
            const postedMessages = [];
            let debuggerOnEventCb = null;
            let debuggerOnDetachCb = null;
            let portOnMessageCb = null;

            globalThis.navigator = {{ userAgent: "MockChrome/135" }};
            globalThis.setTimeout = () => 1;
            globalThis.chrome = {{
              storage: {{
                session: {{
                  get: (k) => Promise.resolve({{ [k]: sessionStore[k] }}),
                  set: (obj) => {{ Object.assign(sessionStore, obj); return Promise.resolve(); }},
                }},
              }},
              runtime: {{
                connectNative: () => ({{
                  onMessage: {{ addListener: (cb) => {{ portOnMessageCb = cb; }} }},
                  onDisconnect: {{ addListener: () => {{}} }},
                  postMessage: (m) => {{ postedMessages.push(m); }},
                }}),
                onInstalled: {{ addListener: () => {{}} }},
                onStartup: {{ addListener: () => {{}} }},
              }},
              alarms: {{
                create: () => Promise.resolve(),
                onAlarm: {{ addListener: () => {{}} }},
              }},
              tabs: {{
                query: () => Promise.resolve([]),
                create: (opts) => {{
                  createdTabs.push(opts);
                  return Promise.resolve({{ id: 100 + createdTabs.length, title: "", url: opts.url, active: opts.active }});
                }},
                remove: () => Promise.resolve(),
                update: (id) => Promise.resolve({{ id, windowId: 1 }}),
                onRemoved: {{ addListener: () => {{}} }},
              }},
              debugger: {{
                getTargets: () => Promise.resolve([]),
                attach: () => Promise.resolve(),
                detach: () => Promise.resolve(),
                sendCommand: (target, method, params) => {{
                  sentCommands.push({{ target, method, params }});
                  return Promise.resolve({{ ok: true }});
                }},
                onEvent: {{ addListener: (cb) => {{ debuggerOnEventCb = cb; }} }},
                onDetach: {{ addListener: (cb) => {{ debuggerOnDetachCb = cb; }} }},
              }},
            }};

            {bg_src}

            // 1. Simulate MV3 SW wakeup: attachedTabs is empty, Chrome delivers onEvent for tab 55.
            debuggerOnEventCb({{ tabId: 55, sessionId: "oo-sid" }}, "Network.requestWillBeSent", {{ requestId: "r1" }});
            const wokeEvent = postedMessages.find(m => m.event === "cdpEvent" && m.tabId === 55);
            if (!wokeEvent || wokeEvent.sessionId !== "oo-sid") throw new Error("MV3 wake event dropped");

            // 2. After explicit onDetach, subsequent events for tab 55 are ignored.
            debuggerOnDetachCb({{ tabId: 55 }});
            const beforeCount = postedMessages.length;
            debuggerOnEventCb({{ tabId: 55 }}, "Network.loadingFinished", {{ requestId: "r1" }});
            if (postedMessages.length !== beforeCount) throw new Error("detached tab event should not forward");

            // 3. Test createTab (default active=false vs explicit active=true) and executeCdp sessionId routing.
            let done = false;
            let errMsg = null;
            (async () => {{
              try {{
                await dispatchMethod("createTab", {{ url: "https://bg.example" }});
                await dispatchMethod("createTab", {{ url: "https://fg.example", active: true }});
                await dispatchMethod("executeCdp", {{ tabId: 101, method: "Page.enable", params: {{}} }});
                await dispatchMethod("executeCdp", {{ tabId: 101, sessionId: "oo-1", method: "Accessibility.getFullAXTree", params: {{ depth: 4 }} }});
                done = true;
              }} catch (e) {{
                errMsg = String(e);
              }}
            }})();
            "#
        );
        ctx.eval::<(), _>(harness).unwrap();
    })
    .await;
    let _ = rt.idle().await;
    ctx.with(|ctx| {
        let check: String = ctx
            .eval(
                r#"
                if (errMsg) throw new Error(errMsg);
                if (!done) throw new Error("async checks did not complete");
                if (createdTabs[0].active !== false) throw new Error("default createTab must not steal focus");
                if (createdTabs[1].active !== true) throw new Error("explicit active=true must be honored");
                if ("sessionId" in sentCommands[0].target) throw new Error("non-OOPIF executeCdp must omit sessionId");
                if (sentCommands[1].target.sessionId !== "oo-1") throw new Error("OOPIF executeCdp must pass sessionId");
                if (!Array.isArray(sessionStore["bifrost_attached_tabs"]) || !sessionStore["bifrost_attached_tabs"].includes(101)) {
                  throw new Error("attachedTabs must persist to chrome.storage.session");
                }
                "ok"
                "#,
            )
            .unwrap();
        assert_eq!(check, "ok");
    })
    .await;
}

#[test]
fn modern_set_value_js_uses_universal_capability_ladder_without_framework_sniffing() {
    let rt = rquickjs::Runtime::new().unwrap();
    let ctx = rquickjs::Context::full(&rt).unwrap();
    ctx.with(|ctx| {
        let script = format!(
            r#"
            class MockEvent {{
              constructor(type, init = {{}}) {{
                this.type = type;
                this.bubbles = Boolean(init.bubbles);
                this.composed = Boolean(init.composed);
                this.cancelable = Boolean(init.cancelable);
                this.inputType = init.inputType;
                this.data = init.data;
                this.defaultPrevented = false;
              }}
              preventDefault() {{ if (this.cancelable) this.defaultPrevented = true; }}
            }}
            globalThis.Event = MockEvent;
            globalThis.InputEvent = MockEvent;
            globalThis.window = {{
              Event: MockEvent,
              InputEvent: MockEvent,
              innerWidth: 1280,
              innerHeight: 900,
              getSelection: () => ({{ removeAllRanges() {{}}, addRange() {{}} }}),
              HTMLInputElement: {{ prototype: {{}} }},
              HTMLTextAreaElement: {{ prototype: {{}} }},
            }};
            const fn = ({MODERN_SET_VALUE_JS});

            // 1. Any contenteditable (no special class name!) that handles beforeinput via preventDefault
            //    must preserve its own model without clobbering textContent.
            let clobbered = false;
            let editorModel = "old";
            const customRichEl = {{
              nodeType: 1,
              isContentEditable: true,
              matches: () => false,
              focus() {{}},
              scrollIntoView() {{}},
              get textContent() {{ return editorModel; }},
              set textContent(_v) {{ clobbered = true; }},
              dispatchEvent(ev) {{
                if (ev.type === 'beforeinput') {{
                  ev.preventDefault();
                  editorModel = ev.data || '';
                }}
              }},
              ownerDocument: {{
                defaultView: globalThis.window,
                createRange: () => ({{ selectNodeContents() {{}} }}),
                execCommand: () => false,
              }},
            }};
            const r1 = fn.call(customRichEl, "hello custom editor");
            if (clobbered) throw new Error("must not clobber textContent when editor handles beforeinput");
            if (r1.value !== "hello custom editor") throw new Error("value mismatch: " + r1.value);

            // 2. Any contenteditable (no special class name!) where neither execCommand nor beforeinput
            //    mutates content delegates cleanly to CDP Input.insertText (`needs_cdp_insert: true`).
            let fallbackClobbered = false;
            const anyRichEl = {{
              nodeType: 1,
              isContentEditable: true,
              matches: () => false,
              focus() {{}},
              scrollIntoView() {{}},
              get textContent() {{ return "unchanged"; }},
              set textContent(_v) {{ fallbackClobbered = true; }},
              dispatchEvent() {{}},
              ownerDocument: {{
                defaultView: globalThis.window,
                createRange: () => ({{ selectNodeContents() {{}} }}),
                execCommand: () => false,
              }},
            }};
            const r2 = fn.call(anyRichEl, "cdp text");
            if (fallbackClobbered || !r2.needs_cdp_insert) throw new Error("contenteditable must delegate to CDP insertText instead of clobbering textContent");

            // 3. Standard textarea/input uses native value setter + InputEvent('input', {{ inputType, data }}) + change.
            const events = [];
            const textareaEl = {{
              nodeType: 1,
              tagName: "TEXTAREA",
              isContentEditable: false,
              value: "",
              matches: (s) => s.includes('textarea'),
              focus() {{}},
              scrollIntoView() {{}},
              dispatchEvent(ev) {{ events.push(ev.type + ":" + (ev.inputType || "") + ":" + (ev.data ?? "")); }},
              ownerDocument: {{ defaultView: globalThis.window }},
            }};
            const r3 = fn.call(textareaEl, "fn main() {{}}");
            if (r3.value !== "fn main() {{}}" || !events.includes("input:insertText:fn main() {{}}") || !events.includes("change::")) {{
              throw new Error("textarea InputEvent/change missing: " + events.join(","));
            }}
            "ok"
            "#
        );
        let res: String = ctx.eval(script).unwrap();
        assert_eq!(res, "ok");
    });
}

#[tokio::test]
async fn set_element_value_delegates_to_cdp_insert_text_and_backspace_when_requested() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_url = format!(
        "ws://127.0.0.1:{}/devtools/page/rich-set-val",
        listener.local_addr().unwrap().port()
    );
    let recorded = Arc::new(Mutex::new(Vec::<String>::new()));
    let rec_srv = Arc::clone(&recorded);

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let rec = Arc::clone(&rec_srv);
            tokio::spawn(async move {
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                while let Some(Ok(Message::Text(raw))) = ws.next().await {
                    let req: Value = serde_json::from_str(&raw).unwrap();
                    let id = req["id"].as_u64().unwrap();
                    let method = req["method"].as_str().unwrap_or("");
                    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                    let result = match method {
                        "DOM.resolveNode" => json!({ "object": { "objectId": "obj-rich" } }),
                        "Runtime.callFunctionOn" => json!({
                            "result": { "value": { "kind": "contenteditable", "needs_cdp_insert": true, "value": "" } }
                        }),
                        "Input.insertText" => {
                            rec.lock().push(format!(
                                "insertText:{}",
                                params["text"].as_str().unwrap_or("")
                            ));
                            json!({})
                        }
                        "Input.dispatchKeyEvent" => {
                            rec.lock().push(format!(
                                "key:{}:{}",
                                params["type"].as_str().unwrap_or(""),
                                params["key"].as_str().unwrap_or("")
                            ));
                            json!({})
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

    let mut sess = CdpSession::connect(&ws_url).await.unwrap();
    let v1 = sess
        .set_element_value(Some(10), None, "Rich Text")
        .await
        .unwrap();
    assert_eq!(v1["method"], "cdp_insert_text");
    assert_eq!(v1["value"], "Rich Text");

    let v2 = sess.set_element_value(Some(10), None, "").await.unwrap();
    assert_eq!(v2["method"], "cdp_insert_text");
    assert_eq!(v2["value"], "");

    assert_eq!(
        *recorded.lock(),
        vec![
            "insertText:Rich Text".to_string(),
            "key:keyDown:Backspace".to_string(),
            "key:keyUp:Backspace".to_string(),
        ]
    );
}

#[test]
fn modern_set_value_js_detects_hidden_proxy_textarea_without_affecting_standard_forms() {
    let rt = rquickjs::Runtime::new().unwrap();
    let ctx = rquickjs::Context::full(&rt).unwrap();
    ctx.with(|ctx| {
        let script = format!(
            r#"
            class MockEvent {{
              constructor(type, init = {{}}) {{
                this.type = type;
                this.bubbles = Boolean(init.bubbles);
                this.composed = Boolean(init.composed);
                this.cancelable = Boolean(init.cancelable);
                this.inputType = init.inputType;
                this.data = init.data;
              }}
            }}
            globalThis.Event = MockEvent;
            globalThis.InputEvent = MockEvent;
            let currentPlatform = "MacIntel";
            const styleMap = new WeakMap();
            globalThis.window = {{
              Event: MockEvent,
              InputEvent: MockEvent,
              innerWidth: 1280,
              innerHeight: 900,
              get navigator() {{ return {{ platform: currentPlatform }}; }},
              getComputedStyle: (n) => styleMap.get(n) || {{ display: "block", visibility: "visible", opacity: "1", color: "rgb(0, 0, 0)", overflow: "visible" }},
              HTMLInputElement: {{ prototype: {{}} }},
              HTMLTextAreaElement: {{ prototype: {{}} }},
            }};
            const fn = ({MODERN_SET_VALUE_JS});

            function makeTextarea(rect, style, parent) {{
              let active = null;
              const doc = {{ defaultView: globalThis.window, get activeElement() {{ return active; }} }};
              const events = [];
              const el = {{
                nodeType: 1,
                tagName: "TEXTAREA",
                isContentEditable: false,
                value: "",
                parentElement: parent || null,
                ownerDocument: doc,
                matches: (s) => s.includes("textarea"),
                focus() {{ active = this; }},
                scrollIntoView() {{}},
                getBoundingClientRect: () => rect,
                dispatchEvent(ev) {{ events.push(ev.type); }},
                _events: events,
              }};
              if (style) styleMap.set(el, style);
              return el;
            }}

            // 1. Standard visible textarea (including React controlled forms) keeps native setter + input/change.
            const visibleTa = makeTextarea({{ left: 20, top: 20, right: 320, bottom: 140, width: 300, height: 120 }});
            visibleTa.value = "old text";
            const rVis = fn.call(visibleTa, "new text");
            if (rVis.needs_cdp_insert || rVis.value !== "new text" || !visibleTa._events.includes("input")) {{
              throw new Error("visible textarea should use native setter: " + JSON.stringify(rVis));
            }}

            // 2. Hidden proxy textarea (1x1 box + low opacity, no framework class names) delegates to CDP selectAll+insert.
            const proxy1x1 = makeTextarea(
              {{ left: 0, top: 0, right: 1, bottom: 1, width: 1, height: 1 }},
              {{ display: "block", visibility: "visible", opacity: "0.01", color: "rgb(0, 0, 0)" }}
            );
            const rProxy1 = fn.call(proxy1x1, "const y = 2;");
            if (!rProxy1.needs_cdp_insert || !rProxy1.needs_cdp_select_all || rProxy1.select_all_platform !== "mac" || proxy1x1._events.length !== 0) {{
              throw new Error("1x1 hidden proxy textarea must delegate to CDP select-all replace: " + JSON.stringify(rProxy1));
            }}

            // 3. Transparent-text proxy textarea on Linux detects non-mac platform.
            currentPlatform = "Linux x86_64";
            const proxyTransparent = makeTextarea(
              {{ left: 10, top: 10, right: 30, bottom: 30, width: 20, height: 20 }},
              {{ display: "block", visibility: "visible", opacity: "1", color: "rgba(0, 0, 0, 0)" }}
            );
            const rProxy2 = fn.call(proxyTransparent, "let z = 3;");
            if (!rProxy2.needs_cdp_select_all || rProxy2.select_all_platform !== "other") {{
              throw new Error("transparent-text proxy must delegate with other platform: " + JSON.stringify(rProxy2));
            }}

            // 4. Collapsed overflow:hidden ancestor wrapper (e.g. offscreen wrapper box) also delegates cleanly.
            const collapsedParent = {{
              parentElement: null,
              getBoundingClientRect: () => ({{ left: 0, top: 0, right: 3, bottom: 0, width: 3, height: 0 }}),
            }};
            styleMap.set(collapsedParent, {{ overflow: "hidden" }});
            const proxyWrapped = makeTextarea(
              {{ left: 0, top: 0, right: 1000, bottom: 16, width: 1000, height: 16 }},
              {{ display: "block", visibility: "visible", opacity: "1", color: "rgb(0, 0, 0)" }},
              collapsedParent
            );
            const rProxy3 = fn.call(proxyWrapped, "replaced");
            if (!rProxy3.needs_cdp_select_all) {{
              throw new Error("collapsed overflow:hidden parent proxy must delegate: " + JSON.stringify(rProxy3));
            }}

            // 5. display:none form textarea is NOT a focusable proxy editor; keep native form path.
            const displayNoneTa = makeTextarea(
              {{ left: 0, top: 0, right: 0, bottom: 0, width: 0, height: 0 }},
              {{ display: "none", visibility: "visible", opacity: "1", color: "rgb(0, 0, 0)" }}
            );
            const rHidden = fn.call(displayNoneTa, "hidden form value");
            if (rHidden.needs_cdp_insert || rHidden.value !== "hidden form value") {{
              throw new Error("display:none textarea must not route to CDP keys: " + JSON.stringify(rHidden));
            }}

            "ok"
            "#
        );
        let res: String = ctx.eval(script).unwrap();
        assert_eq!(res, "ok");
    });
}

#[tokio::test]
async fn set_element_value_replaces_hidden_proxy_textarea_via_select_all_backspace_and_insert_text()
{
    assert_eq!(select_all_cdp_modifiers(Some("mac")), 4);
    assert_eq!(select_all_cdp_modifiers(Some("other")), 2);
    assert!(matches!(select_all_cdp_modifiers(None), 2 | 4));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_url = format!(
        "ws://127.0.0.1:{}/devtools/page/proxy-ta-replace",
        listener.local_addr().unwrap().port()
    );
    let model = Arc::new(Mutex::new("const x = 1;".to_string()));
    let selected_all = Arc::new(Mutex::new(false));
    let recorded = Arc::new(Mutex::new(Vec::<String>::new()));
    let platform = Arc::new(Mutex::new("mac".to_string()));

    let model_srv = Arc::clone(&model);
    let sel_srv = Arc::clone(&selected_all);
    let rec_srv = Arc::clone(&recorded);
    let plat_srv = Arc::clone(&platform);

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let model = Arc::clone(&model_srv);
            let sel = Arc::clone(&sel_srv);
            let rec = Arc::clone(&rec_srv);
            let plat = Arc::clone(&plat_srv);
            tokio::spawn(async move {
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                while let Some(Ok(Message::Text(raw))) = ws.next().await {
                    let req: Value = serde_json::from_str(&raw).unwrap();
                    let id = req["id"].as_u64().unwrap();
                    let method = req["method"].as_str().unwrap_or("");
                    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                    let result = match method {
                        "DOM.resolveNode" => json!({ "object": { "objectId": "obj-proxy-ta" } }),
                        "Runtime.callFunctionOn" => json!({
                            "result": {
                                "value": {
                                    "kind": "textarea",
                                    "needs_cdp_insert": true,
                                    "needs_cdp_select_all": true,
                                    "select_all_platform": plat.lock().clone(),
                                    "value": ""
                                }
                            }
                        }),
                        "Input.dispatchKeyEvent" => {
                            let ty = params["type"].as_str().unwrap_or("");
                            let key = params["key"].as_str().unwrap_or("");
                            let mods = params["modifiers"].as_u64().unwrap_or(0);
                            rec.lock().push(format!("key:{ty}:{key}:mods={mods}"));
                            if ty == "keyDown" && key == "a" && (mods == 4 || mods == 2) {
                                *sel.lock() = true;
                            } else if ty == "keyDown" && key == "Backspace" {
                                let mut s = sel.lock();
                                let mut m = model.lock();
                                if *s {
                                    m.clear();
                                    *s = false;
                                } else {
                                    m.pop();
                                }
                            }
                            json!({})
                        }
                        "Input.insertText" => {
                            let txt = params["text"].as_str().unwrap_or("");
                            rec.lock().push(format!("insertText:{txt}"));
                            let mut s = sel.lock();
                            let mut m = model.lock();
                            if *s {
                                m.clear();
                                *s = false;
                            }
                            m.push_str(txt);
                            json!({})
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

    let mut sess = CdpSession::connect(&ws_url).await.unwrap();

    // 1. Replace existing editor model on macOS ("const x = 1;" -> "const y = 2;", NOT appended).
    let r1 = sess
        .set_element_value(Some(20), None, "const y = 2;")
        .await
        .unwrap();
    assert_eq!(r1["kind"], "textarea");
    assert_eq!(r1["method"], "cdp_insert_text");
    assert_eq!(r1["value"], "const y = 2;");
    assert!(r1.get("needs_cdp_select_all").is_none());
    assert!(r1.get("select_all_platform").is_none());
    assert_eq!(*model.lock(), "const y = 2;");

    // 2. Replace on Linux/Windows uses Control+a (modifiers = 2).
    *platform.lock() = "other".to_string();
    recorded.lock().clear();
    let r2 = sess
        .set_element_value(Some(20), None, "const z = 3;")
        .await
        .unwrap();
    assert_eq!(r2["value"], "const z = 3;");
    assert_eq!(*model.lock(), "const z = 3;");
    assert_eq!(
        *recorded.lock(),
        vec![
            "key:keyDown:a:mods=2".to_string(),
            "key:keyUp:a:mods=2".to_string(),
            "key:keyDown:Backspace:mods=0".to_string(),
            "key:keyUp:Backspace:mods=0".to_string(),
            "insertText:const z = 3;".to_string(),
        ]
    );

    // 3. Clearing to empty string runs SelectAll + Backspace without Input.insertText.
    recorded.lock().clear();
    let r3 = sess.set_element_value(Some(20), None, "").await.unwrap();
    assert_eq!(r3["value"], "");
    assert_eq!(*model.lock(), "");
    assert_eq!(
        *recorded.lock(),
        vec![
            "key:keyDown:a:mods=2".to_string(),
            "key:keyUp:a:mods=2".to_string(),
            "key:keyDown:Backspace:mods=0".to_string(),
            "key:keyUp:Backspace:mods=0".to_string(),
        ]
    );
}

#[test]
fn about_blank_cannot_bypass_allowed_origins_or_origin_policies() {
    // 1. Unrestricted default config and wildcard `["*"]` (without origin_policies)
    //    keep about:blank working for all operations.
    let unrestricted = BrowserUseConfig::default();
    let wildcard_only = BrowserUseConfig {
        allowed_origins: vec!["*".to_string()],
        ..Default::default()
    };
    for cfg in [&unrestricted, &wildcard_only] {
        for op in ["cookies", "storage", "eval", "cdp", "state"] {
            assert!(
                enforce_browser_operation_origin_policy(cfg, "about:blank", op, &json!({})).is_ok(),
                "unrestricted/wildcard config must allow {op} on about:blank"
            );
        }
    }

    // 2. Configured allowed_origins blocks bypass ops on about:blank / empty / about:srcdoc,
    //    while allowing safe basic ops.
    let allow_cfg = BrowserUseConfig {
        allowed_origins: vec!["https://allowed.example".to_string()],
        ..Default::default()
    };

    for url in ["about:blank", "", "about:srcdoc"] {
        for op in ["cookies", "storage", "eval", "cdp"] {
            assert!(
                enforce_browser_operation_origin_policy(&allow_cfg, url, op, &json!({})).is_err(),
                "{op} on '{url}' must be denied when allowed_origins is configured"
            );
        }
        for safe_op in [
            "state",
            "screenshot",
            "activate_tab",
            "set_viewport",
            "wait_for",
        ] {
            assert!(
                enforce_browser_operation_origin_policy(&allow_cfg, url, safe_op, &json!({}))
                    .is_ok(),
                "safe op {safe_op} on '{url}' should remain allowed"
            );
        }
    }

    // 3. Even on an allowed origin tab, cross-origin cookies & raw CDP navigate/cookie calls are blocked.
    let allowed_tab = "https://allowed.example/app";
    assert!(enforce_browser_operation_origin_policy(
        &allow_cfg,
        allowed_tab,
        "cookies",
        &json!({ "action": "get", "url": "https://evil.example/" })
    )
    .is_err());
    assert!(enforce_browser_operation_origin_policy(
        &allow_cfg,
        allowed_tab,
        "cookies",
        &json!({ "action": "set", "domain": ".evil.example" })
    )
    .is_err());
    assert!(enforce_browser_operation_origin_policy(
        &allow_cfg,
        allowed_tab,
        "cookies",
        &json!({ "action": "clear", "all": true })
    )
    .is_err());
    assert!(enforce_browser_operation_origin_policy(
        &allow_cfg,
        allowed_tab,
        "cookies",
        &json!({ "action": "get", "urls": ["https://allowed.example/a", "https://evil.example/b"] })
    )
    .is_err());
    assert!(enforce_browser_operation_origin_policy(
        &allow_cfg,
        allowed_tab,
        "cookies",
        &json!({ "action": "get", "urls": ["https://allowed.example/a"] })
    )
    .is_ok());
    assert!(enforce_browser_operation_origin_policy(
        &allow_cfg,
        allowed_tab,
        "cookies",
        &json!({ "action": "get", "url": "https://allowed.example/a" })
    )
    .is_ok());

    assert!(enforce_browser_operation_origin_policy(
        &allow_cfg,
        allowed_tab,
        "cdp",
        &json!({ "method": "Page.navigate", "params": { "url": "https://evil.example/" } })
    )
    .is_err());
    assert!(enforce_browser_operation_origin_policy(
        &allow_cfg,
        allowed_tab,
        "cdp",
        &json!({ "method": "Network.getAllCookies", "params": {} })
    )
    .is_err());
    assert!(enforce_browser_operation_origin_policy(
        &allow_cfg,
        allowed_tab,
        "cdp",
        &json!({ "method": "Network.getCookies", "params": { "urls": ["https://evil.example/"] } })
    )
    .is_err());
    assert!(enforce_browser_operation_origin_policy(
        &allow_cfg,
        allowed_tab,
        "cdp",
        &json!({ "method": "Network.setCookie", "params": { "domain": "evil.example" } })
    )
    .is_err());
    assert!(enforce_browser_operation_origin_policy(
        &allow_cfg,
        allowed_tab,
        "cdp",
        &json!({ "method": "Storage.setCookies", "params": { "cookies": [{ "name": "x", "value": "1", "url": "https://evil.example/" }] } })
    )
    .is_err());
    assert!(enforce_browser_operation_origin_policy(
        &allow_cfg,
        allowed_tab,
        "cdp",
        &json!({ "method": "Network.setCookies", "params": { "cookies": [{ "name": "x", "value": "1", "domain": ".evil.example" }] } })
    )
    .is_err());
    assert!(enforce_browser_operation_origin_policy(
        &allow_cfg,
        allowed_tab,
        "cdp",
        &json!({ "method": "Storage.setCookies", "params": { "cookies": [{ "name": "x", "value": "1", "url": "https://allowed.example/", "domain": "allowed.example" }] } })
    )
    .is_ok());
    assert!(enforce_browser_operation_origin_policy(
        &allow_cfg,
        allowed_tab,
        "cdp",
        &json!({ "method": "Page.navigate", "params": { "url": "https://allowed.example/ok" } })
    )
    .is_ok());

    // 4. Configured origin_policies (without allowed_origins) also blocks bypass ops on about:blank.
    let cap_cfg = BrowserUseConfig {
        origin_policies: vec![BrowserOriginPolicy {
            origin: "https://readonly.example".to_string(),
            allow_read: true,
            allow_write: false,
            allow_upload: false,
            allow_download: false,
            allow_raw_cdp: false,
            allow_cookies: false,
        }],
        ..Default::default()
    };
    assert!(enforce_origin_capability(&cap_cfg, "about:blank", "cookies").is_err());
    assert!(enforce_origin_capability(&cap_cfg, "about:blank", "eval").is_err());
    assert!(enforce_origin_capability(&cap_cfg, "about:blank", "cdp").is_err());
    assert!(enforce_origin_capability(&cap_cfg, "about:blank", "state").is_ok());
}

#[tokio::test]
async fn virtual_scroll_skips_scroll_into_view_when_in_viewport_and_disconnected_stays_stale() {
    use crate::ax::{AxElement, AxRect, AxSnapshot};
    use crate::browser::cdp_dom::{
        ACTIONABILITY_FN_JS, DOM_CLICK_ELEMENT_JS, VIEWPORT_RECT_DEEP_JS,
    };

    // Part A: Execute ACTIONABILITY_FN_JS and VIEWPORT_RECT_DEEP_JS in QuickJS to verify
    // scrollIntoView is skipped for in-viewport elements (preventing virtual list recycling)
    // and still invoked when clipped or outside the viewport.
    let rt = rquickjs::Runtime::new().unwrap();
    let ctx = rquickjs::Context::full(&rt).unwrap();
    ctx.with(|ctx| {
        let script = format!(
            r#"
            {VIEWPORT_RECT_DEEP_JS}
            const probeFn = ({ACTIONABILITY_FN_JS});
            const mkWin = (w, h) => ({{
              innerWidth: w,
              innerHeight: h,
              getComputedStyle: (node) => node.__style || {{ display: 'block', visibility: 'visible', overflowX: 'visible', overflowY: 'visible' }},
            }});
            const win = mkWin(1280, 900);
            const makeEl = (rect, parentEl) => {{
              let scrolls = 0;
              const doc = {{
                defaultView: win,
                body: null,
                documentElement: null,
                elementFromPoint: () => null,
              }};
              const el = {{
                nodeType: 1,
                tagName: 'BUTTON',
                isConnected: true,
                disabled: false,
                parentElement: parentEl || null,
                ownerDocument: doc,
                getAttribute: () => null,
                getBoundingClientRect: () => rect,
                scrollIntoView: () => {{ scrolls += 1; }},
                getScrolls: () => scrolls,
              }};
              doc.elementFromPoint = () => el;
              return el;
            }};

            // 1. Element fully inside viewport & scrollable virtual list container -> 0 scrollIntoView calls.
            const virtContainer = {{
              nodeType: 1,
              parentElement: null,
              __style: {{ overflowY: 'auto', overflowX: 'hidden' }},
              getBoundingClientRect: () => ({{ left: 0, top: 80, right: 1200, bottom: 700, width: 1200, height: 620 }}),
            }};
            const visibleRowBtn = makeEl(
              {{ left: 500, top: 130, right: 600, bottom: 162, width: 100, height: 32 }},
              virtContainer
            );
            const resVisible = probeFn.call(visibleRowBtn);
            if (!resVisible.ready || visibleRowBtn.getScrolls() !== 0) {{
              throw new Error('in-viewport virtual row must not trigger scrollIntoView: scrolls=' + visibleRowBtn.getScrolls());
            }}
            scrollElementIntoViewDeep(visibleRowBtn);
            if (visibleRowBtn.getScrolls() !== 0) {{
              throw new Error('scrollElementIntoViewDeep must skip in-viewport element');
            }}

            // 2. Element clipped outside scrollable container -> must call scrollIntoView.
            const clippedRowBtn = makeEl(
              {{ left: 500, top: 750, right: 600, bottom: 782, width: 100, height: 32 }},
              virtContainer
            );
            probeFn.call(clippedRowBtn);
            if (clippedRowBtn.getScrolls() !== 1) {{
              throw new Error('clipped row must call scrollIntoView: scrolls=' + clippedRowBtn.getScrolls());
            }}

            // 3. Element above top of viewport -> must call scrollIntoView.
            const offscreenBtn = makeEl(
              {{ left: 20, top: -40, right: 120, bottom: -8, width: 100, height: 32 }},
              null
            );
            scrollElementIntoViewDeep(offscreenBtn);
            if (offscreenBtn.getScrolls() !== 1) {{
              throw new Error('off-viewport element must call scrollIntoView');
            }}

            // 4. DOM_CLICK_ELEMENT_JS skips scrollIntoView when already fully inside viewport & container.
            const domClickFn = ({DOM_CLICK_ELEMENT_JS});
            globalThis.MouseEvent = function(type, init) {{ return {{ type, ...init }}; }};
            const clickInView = makeEl(
              {{ left: 20, top: 200, right: 120, bottom: 232, width: 100, height: 32 }},
              virtContainer
            );
            clickInView.dispatchEvent = () => true;
            clickInView.focus = () => {{}};
            domClickFn.call(clickInView, 70, 216, 0, 1);
            if (clickInView.getScrolls() !== 0) {{
              throw new Error('DOM_CLICK_ELEMENT_JS must skip scrollIntoView when in view');
            }}
            const clickClipped = makeEl(
              {{ left: 20, top: 750, right: 120, bottom: 782, width: 100, height: 32 }},
              virtContainer
            );
            clickClipped.dispatchEvent = () => true;
            clickClipped.focus = () => {{}};
            domClickFn.call(clickClipped, 70, 536, 0, 1);
            if (clickClipped.getScrolls() !== 1) {{
              throw new Error('DOM_CLICK_ELEMENT_JS must call scrollIntoView when clipped');
            }}
            'ok'
            "#
        );
        let out: String = ctx.eval(script).unwrap();
        assert_eq!(out, "ok");
    });

    // Part B: When an element is genuinely disconnected from the DOM (e.g. SPA modal closed
    // or route changed), click(element_index) MUST return STALE_ELEMENT_REF and NEVER blindly
    // click stale snapshot coordinates.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_url = format!(
        "ws://127.0.0.1:{}/devtools/browser/stale-no-blind-click",
        listener.local_addr().unwrap().port()
    );
    let clicked_pts = Arc::new(Mutex::new(Vec::<(f64, f64)>::new()));
    let clicked_srv = Arc::clone(&clicked_pts);

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let pts = Arc::clone(&clicked_srv);
            tokio::spawn(async move {
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                while let Some(Ok(Message::Text(raw))) = ws.next().await {
                    let req: Value = serde_json::from_str(&raw).unwrap();
                    let id = req["id"].as_u64().unwrap();
                    let method = req["method"].as_str().unwrap_or("");
                    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                    let result = match method {
                        "Target.getTargets" => json!({
                            "targetInfos": [{
                                "targetId": "tab-v",
                                "type": "page",
                                "title": "SPA Page",
                                "url": "http://127.0.0.1:18766/spa"
                            }]
                        }),
                        "Target.attachToTarget" => json!({ "sessionId": "sid-v" }),
                        "DOM.resolveNode" => json!({ "object": { "objectId": "obj-row" } }),
                        "Runtime.callFunctionOn" => json!({
                            "result": {
                                "value": {
                                    "ok": false,
                                    "ready": false,
                                    "found": false,
                                    "occluded": false,
                                    "reason": "element is disconnected"
                                }
                            }
                        }),
                        "Input.dispatchMouseEvent" => {
                            if params.get("type").and_then(Value::as_str) == Some("mousePressed") {
                                pts.lock().push((
                                    params["x"].as_f64().unwrap_or(0.0),
                                    params["y"].as_f64().unwrap_or(0.0),
                                ));
                            }
                            json!({})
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
    let mut cfg = AutomationConfig::default();
    cfg.browser_use.cdp_endpoint = Some(ws_url);
    let svc = BrowserService::new(AbortSwitch::new());
    svc.tab_snapshots.write().insert(
        "tab-v".to_string(),
        AxSnapshot {
            title: Some("SPA Page".to_string()),
            url: Some("http://127.0.0.1:18766/spa".to_string()),
            elements: vec![AxElement {
                index: 1,
                depth: 0,
                role: "button".to_string(),
                subrole: None,
                name: Some("Closed Modal Button".to_string()),
                value: None,
                placeholder: None,
                description: None,
                focused: false,
                disabled: false,
                selected: false,
                expanded: None,
                selected_text: None,
                actions: Vec::new(),
                bounds: Some(AxRect {
                    x: 500.0,
                    y: 130.0,
                    width: 100.0,
                    height: 32.0,
                }),
                backend_id: Some("5000".to_string()),
                frame_id: None,
            }],
            ..Default::default()
        },
    );

    let err = svc
        .execute_command(
            "click",
            &json!({ "tab_id": "tab-v", "element_index": 1, "timeout_ms": 100 }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .expect_err("disconnected DOM element must return STALE_ELEMENT_REF");
    assert_eq!(err.error_code(), "STALE_ELEMENT_REF");
    assert!(
        clicked_pts.lock().is_empty(),
        "must never blindly click stale snapshot coordinates"
    );
}

#[tokio::test]
async fn managed_browser_launch_discovers_runtime_proxy_port_and_injects_ca_spki_list() {
    use crate::browser::discovery::build_managed_launch_args_with_spki;
    use crate::browser::proxy_trust::{
        compute_ca_cert_spki_sha256_base64, read_runtime_proxy_port, spki_sha256_base64_from_pem,
    };

    // 1. Verify X.509 SPKI SHA-256 base64 matches OpenSSL byte-for-byte.
    let test_ca_pem = include_str!("../../../bifrost-tls/testdata/test-rsa-ca.crt");
    let expected_spki = "vmLJR3JZ6VC8j+XRdT1OPmQAt0pKsFscMDpSXtrKESE=";
    assert_eq!(
        spki_sha256_base64_from_pem(test_ca_pem).as_deref(),
        Some(expected_spki)
    );
    assert_eq!(spki_sha256_base64_from_pem("not a cert"), None);
    assert_eq!(
        spki_sha256_base64_from_pem("-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----"),
        None
    );

    // 2. Verify runtime.json port discovery and edge cases.
    let dir = tempdir().unwrap();
    assert_eq!(read_runtime_proxy_port(dir.path()), None);
    std::fs::write(dir.path().join("runtime.json"), "not-json").unwrap();
    assert_eq!(read_runtime_proxy_port(dir.path()), None);
    std::fs::write(dir.path().join("runtime.json"), r#"{"pid":123,"port":0}"#).unwrap();
    assert_eq!(read_runtime_proxy_port(dir.path()), None);
    std::fs::write(
        dir.path().join("runtime.json"),
        r#"{"pid":123,"port":19908}"#,
    )
    .unwrap();
    assert_eq!(read_runtime_proxy_port(dir.path()), Some(19908));

    // 3. Verify SPKI flag is injected ONLY when proxy_port is Some.
    let no_proxy_args = build_managed_launch_args_with_spki(
        9222,
        dir.path(),
        None,
        Some(expected_spki),
        true,
        None,
    );
    assert!(!no_proxy_args
        .iter()
        .any(|a| a.starts_with("--proxy-server=")
            || a.starts_with("--ignore-certificate-errors-spki-list=")));
    let with_proxy_args = build_managed_launch_args_with_spki(
        9222,
        dir.path(),
        Some(19908),
        Some(expected_spki),
        true,
        Some("https://example.com"),
    );
    assert!(with_proxy_args.contains(&"--proxy-server=http://127.0.0.1:19908".to_string()));
    assert!(with_proxy_args.contains(&format!(
        "--ignore-certificate-errors-spki-list={expected_spki}"
    )));

    // 4. End-to-end launch test (Unix executable stub) verifying local CLI/MCP `proxy_port=None`
    //    auto-discovers `runtime.json` port AND injects CA SPKI trust flag into managed browser argv.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let certs_dir = dir.path().join("certs");
        std::fs::create_dir_all(&certs_dir).unwrap();
        std::fs::write(certs_dir.join("ca.crt"), test_ca_pem).unwrap();
        assert_eq!(
            compute_ca_cert_spki_sha256_base64(dir.path()).as_deref(),
            Some(expected_spki)
        );

        let cdp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cdp_port = cdp_listener.local_addr().unwrap().port();
        let ready = Arc::new(AtomicBool::new(false));
        let ready_srv = Arc::clone(&ready);
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = cdp_listener.accept().await {
                let is_ready = ready_srv.load(Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut buf = [0u8; 512];
                    let _ = sock.read(&mut buf).await;
                    let resp = if !is_ready {
                        "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    } else {
                        let body = r#"{"Browser":"MockChrome/152"}"#;
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let argv_dump = dir.path().join("chrome-argv.txt");
        let stub_exe = dir.path().join("fake-chrome.sh");
        std::fs::write(
            &stub_exe,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{0}.tmp\" && mv \"{0}.tmp\" \"{0}\"\n",
                argv_dump.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&stub_exe, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut cfg = AutomationConfig::default();
        cfg.browser_use.managed_cdp_port = cdp_port;
        cfg.browser_use.preferred_browser = stub_exe.display().to_string();
        cfg.browser_use.use_bifrost_proxy = true;
        cfg.browser_use.headless = true;

        let ready_flip = Arc::clone(&ready);
        let argv_wait = argv_dump.clone();
        tokio::spawn(async move {
            for _ in 0..100 {
                if argv_wait.exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            ready_flip.store(true, Ordering::SeqCst);
        });

        let svc = BrowserService::new(AbortSwitch::new());
        *svc.active_ports_override.lock() = Some(Vec::new());
        let launched = svc
            .execute_command(
                "launch",
                &json!({ "url": "https://example.com" }),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None, // Local CLI/MCP passes None!
            )
            .await
            .unwrap();
        assert_eq!(launched["already_running"], false);
        assert_eq!(launched["proxy_port"], 19908);
        assert_eq!(launched["proxy_ca_spki_trusted"], true);

        let dumped = std::fs::read_to_string(&argv_dump).unwrap();
        assert!(
            dumped.contains("--proxy-server=http://127.0.0.1:19908"),
            "Chrome must receive --proxy-server from runtime.json: {dumped}"
        );
        assert!(
            dumped.contains(&format!(
                "--ignore-certificate-errors-spki-list={expected_spki}"
            )),
            "Chrome must receive CA SPKI pin for managed profile: {dumped}"
        );
        assert_eq!(launched["profile_mode"], "default");
        assert!(
            !dumped.contains("--user-data-dir="),
            "default launch must use user default profile without --user-data-dir: {dumped}"
        );
        assert!(
            !dir.path().join("browser-profile").exists(),
            "default launch must not create isolated browser-profile directory"
        );

        // Also verify missing ca.crt + explicit proxy_port override emits proxy_ca_warning.
        std::fs::remove_file(certs_dir.join("ca.crt")).unwrap();
        ready.store(false, Ordering::SeqCst);
        let ready_flip2 = Arc::clone(&ready);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(60)).await;
            ready_flip2.store(true, Ordering::SeqCst);
        });
        let launched2 = svc
            .execute_command(
                "launch",
                &json!({ "proxy_port": 28888 }),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(launched2["proxy_port"], 28888);
        assert_eq!(launched2["proxy_ca_spki_trusted"], false);
        assert!(launched2["proxy_ca_warning"]
            .as_str()
            .unwrap()
            .contains("ca.crt"));
    }
}
