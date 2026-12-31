use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio::net::TcpListener;
use tokio_tungstenite::{
    accept_async_with_config,
    tungstenite::{protocol::WebSocketConfig, Message},
};

use crate::browser::cdp::{
    cdp_websocket_config, CdpSession, CDP_WS_MAX_FRAME_SIZE, CDP_WS_MAX_MESSAGE_SIZE,
};
use crate::browser::cdp_actions::{parse_cdp_ax_nodes_with_stats, AxCaptureOptions};
use crate::browser::cdp_ax::PASSWORD_FIELD_REDACTED;
use crate::browser::extension::{
    host_launcher_script_path, refresh_existing_host_launcher_scripts, write_host_launcher_script,
    BridgeProtocolMode, ExtensionBridgeClient,
};
use crate::browser::extension_host::run_browser_host_with_io;
use crate::browser::extension_launcher::{
    extract_launcher_target_binary, is_shim_binary_path,
    resolve_verified_host_launcher_binary_with_fallbacks,
};
use crate::browser::BrowserService;
use crate::computer::coverage_tests::CovMockBackend;
use crate::computer::macos_capture::{is_window_blocked, resolve_app_primary_window};
use crate::computer::ComputerService;
use crate::computer::WindowSummary;
use crate::config::{AutomationConfig, BrowserOriginPolicy, BrowserUseConfig, ComputerUseConfig};
use crate::policy::{
    enforce_origin_capability, enforce_origin_policy, enforce_window_privacy_policy,
    is_browser_app, is_private_browser_window, is_private_browser_window_title, AbortSwitch,
    AutomationScope,
};

#[allow(clippy::too_many_arguments)]
fn mk_win(
    id: u64,
    app: &str,
    bundle_id: Option<&str>,
    pid: u32,
    title: &str,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    minimized: Option<bool>,
) -> WindowSummary {
    WindowSummary {
        id,
        app: app.to_string(),
        bundle_id: bundle_id.map(str::to_string),
        pid,
        title: title.to_string(),
        x,
        y,
        width: w,
        height: h,
        minimized,
        is_private_browser: None,
    }
}

async fn spawn_ws_cdp_server<F>(handler: F) -> String
where
    F: Fn(&str, Option<&str>, &Value) -> Option<Value> + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handler = Arc::new(handler);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let h = handler.clone();
            tokio::spawn(async move {
                let mut ws_cfg = WebSocketConfig::default();
                ws_cfg.max_message_size = Some(CDP_WS_MAX_MESSAGE_SIZE);
                ws_cfg.max_frame_size = Some(CDP_WS_MAX_FRAME_SIZE);
                let Ok(mut ws) = accept_async_with_config(stream, Some(ws_cfg)).await else {
                    return;
                };
                while let Some(Ok(Message::Text(txt))) = ws.next().await {
                    let Ok(req) = serde_json::from_str::<Value>(&txt) else {
                        continue;
                    };
                    let id = req.get("id").and_then(Value::as_u64).unwrap_or(0);
                    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                    let sid = req.get("sessionId").and_then(Value::as_str);
                    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                    if let Some(reply) = h(method, sid, &params) {
                        let out = if reply.get("method").is_some() && reply.get("id").is_none() {
                            reply
                        } else if reply.get("error").is_some() {
                            json!({ "id": id, "error": reply["error"] })
                        } else {
                            json!({ "id": id, "result": reply })
                        };
                        let _ = ws.send(Message::Text(out.to_string().into())).await;
                    }
                }
            });
        }
    });
    format!("ws://127.0.0.1:{port}/devtools/browser/test-v226")
}

// =========================================================================
// D1: Nested OOPIF (1-layer & 2-layer) click --element-index + non-oopif
//     cross-origin frame offset + hidden background tab OOPIF click
// =========================================================================

#[tokio::test]
async fn d1_double_nested_oopif_accumulates_offsets_on_state_click_and_background_point_click() {
    let mouse_clicks: Arc<Mutex<Vec<(f64, f64)>>> = Arc::new(Mutex::new(Vec::new()));
    let oopif2_dom_clicks: Arc<Mutex<Vec<(f64, f64)>>> = Arc::new(Mutex::new(Vec::new()));
    let bring_to_front_calls = Arc::new(AtomicUsize::new(0));
    let hidden = Arc::new(AtomicBool::new(false));
    let oopif2_pierce_succeeds = Arc::new(AtomicBool::new(true));

    let mc = mouse_clicks.clone();
    let dom_c = oopif2_dom_clicks.clone();
    let btf = bring_to_front_calls.clone();
    let hid = hidden.clone();
    let pierce_ok = oopif2_pierce_succeeds.clone();

    let ws_url = spawn_ws_cdp_server(move |method, sid, params| {
        let resp = match method {
            "Target.getTargets" => json!({
                "targetInfos": [
                    { "targetId": "tab-1", "type": "page", "title": "Host", "url": "http://127.0.0.1:8001/" },
                    // Intentionally list inner OOPIF before outer OOPIF to verify multi-pass discovery.
                    { "targetId": "oopif-inner", "type": "iframe", "url": "http://127.0.0.1:8003/inner" },
                    { "targetId": "oopif-outer", "type": "iframe", "url": "http://127.0.0.1:8002/outer" }
                ]
            }),
            "Target.attachToTarget" => {
                let tid = params["targetId"].as_str().unwrap_or("");
                json!({ "sessionId": format!("sid-{tid}") })
            }
            "Target.detachFromTarget" => json!({}),
            "Page.getFrameTree" => json!({
                "frameTree": { "frame": { "id": "root-frame" }, "childFrames": [] }
            }),
            "Page.bringToFront" => {
                btf.fetch_add(1, Ordering::SeqCst);
                hid.store(false, Ordering::SeqCst);
                json!({})
            }
            "DOM.getFrameOwner" => {
                let fid = params["frameId"].as_str().unwrap_or("");
                if fid == "oopif-outer" && sid == Some("sid-tab-1") {
                    json!({ "backendNodeId": 1001 })
                } else if fid == "oopif-inner" && sid == Some("sid-oopif-outer") {
                    json!({ "backendNodeId": 2002 })
                } else {
                    json!({ "error": { "code": -32000, "message": "Frame owner not in this session" } })
                }
            }
            "DOM.resolveNode" => {
                let bid = params["backendNodeId"].as_i64().unwrap_or(0);
                json!({ "object": { "objectId": format!("obj-{bid}") } })
            }
            "Runtime.callFunctionOn" => {
                let obj_id = params["objectId"].as_str().unwrap_or("");
                let fn_decl = params["functionDeclaration"].as_str().unwrap_or("");
                if fn_decl.contains("oopif_x") {
                    if obj_id == "obj-1001" {
                        // Outer OOPIF sits at (100, 200) with size 500x500
                        json!({ "result": { "value": { "oopif_x": 100.0, "oopif_y": 200.0, "oopif_w": 500.0, "oopif_h": 500.0 } } })
                    } else if obj_id == "obj-2002" {
                        // Inner OOPIF sits at (40, 379) inside outer OOPIF -> cumulative (140, 579)
                        json!({ "result": { "value": { "oopif_x": 40.0, "oopif_y": 379.0, "oopif_w": 400.0, "oopif_h": 200.0 } } })
                    } else {
                        json!({ "result": { "value": null } })
                    }
                } else if fn_decl.contains("center_x") {
                    // auto_wait=false center lookup inside inner OOPIF: local center (60.0, 50.5)
                    json!({ "result": { "value": { "center_x": 60.0, "center_y": 50.5, "local_x": 60.0, "local_y": 50.5, "reached_top": false } } })
                } else {
                    // Actionability check inside inner OOPIF: local (60.0, 50.5)
                    json!({
                        "result": {
                            "value": {
                                "ok": true,
                                "ready": true,
                                "found": true,
                                "occluded": false,
                                "x": 40.0,
                                "y": 40.0,
                                "cx": 60.0,
                                "cy": 50.5,
                                "click_x": 60.0,
                                "click_y": 50.5,
                                "reached_top": false
                            }
                        }
                    })
                }
            }
            "Accessibility.getFullAXTree" => {
                if sid == Some("sid-tab-1") {
                    json!({
                        "nodes": [{
                            "nodeId": "1",
                            "role": { "value": "RootWebArea" },
                            "name": { "value": "Host" },
                            "backendDOMNodeId": 10
                        }]
                    })
                } else if sid == Some("sid-oopif-outer") {
                    json!({
                        "nodes": [{
                            "nodeId": "2",
                            "role": { "value": "button" },
                            "name": { "value": "Outer Btn" },
                            "backendDOMNodeId": 110
                        }]
                    })
                } else if sid == Some("sid-oopif-inner") {
                    json!({
                        "nodes": [{
                            "nodeId": "3",
                            "role": { "value": "button" },
                            "name": { "value": "Inner Btn" },
                            "backendDOMNodeId": 220
                        }]
                    })
                } else {
                    json!({ "nodes": [] })
                }
            }
            "DOMSnapshot.captureSnapshot" => {
                if sid == Some("sid-oopif-outer") {
                    json!({
                        "strings": ["oopif-outer"],
                        "documents": [{
                            "frameId": 0,
                            "scrollOffsetX": 0.0,
                            "scrollOffsetY": 0.0,
                            "nodes": { "backendNodeId": [110] },
                            "layout": { "nodeIndex": [0], "bounds": [[10.0, 20.0, 80.0, 30.0]] }
                        }]
                    })
                } else if sid == Some("sid-oopif-inner") {
                    json!({
                        "strings": ["oopif-inner"],
                        "documents": [{
                            "frameId": 0,
                            "scrollOffsetX": 0.0,
                            "scrollOffsetY": 0.0,
                            "nodes": { "backendNodeId": [220] },
                            "layout": { "nodeIndex": [0], "bounds": [[40.0, 35.5, 40.0, 30.0]] }
                        }]
                    })
                } else {
                    json!({
                        "strings": ["root-frame"],
                        "documents": [{
                            "frameId": 0,
                            "scrollOffsetX": 0.0,
                            "scrollOffsetY": 0.0,
                            "nodes": { "backendNodeId": [10] },
                            "layout": { "nodeIndex": [0], "bounds": [[0.0, 0.0, 800.0, 900.0]] }
                        }]
                    })
                }
            }
            "Runtime.evaluate" => {
                let expr = params["expression"].as_str().unwrap_or("");
                if expr == "document.visibilityState" {
                    let st = if hid.load(Ordering::SeqCst) { "hidden" } else { "visible" };
                    json!({ "result": { "value": st } })
                } else if expr.contains("cross_origin_iframe") {
                    if sid == Some("sid-tab-1") {
                        json!({ "result": { "value": { "found": false, "cross_origin_iframe": true, "reason": "coordinate landed on cross-origin iframe" } } })
                    } else if sid == Some("sid-oopif-inner") && pierce_ok.load(Ordering::SeqCst) {
                        // Parse local x/y passed into deepElementFromPoint(document, sx, sy)
                        if let Some(pos) = expr.find("deepElementFromPoint(document, ") {
                            let rest = &expr[pos + "deepElementFromPoint(document, ".len()..];
                            if let Some(end) = rest.find(')') {
                                let parts: Vec<f64> = rest[..end]
                                    .split(',')
                                    .filter_map(|p| p.trim().parse::<f64>().ok())
                                    .collect();
                                if parts.len() == 2 {
                                    dom_c.lock().push((parts[0], parts[1]));
                                }
                            }
                        }
                        json!({ "result": { "value": { "found": true, "tag": "button" } } })
                    } else {
                        json!({ "result": { "value": { "found": false, "cross_origin_iframe": true, "reason": "nested cross-origin iframe" } } })
                    }
                } else {
                    json!({ "result": { "value": null } })
                }
            }
            "Input.dispatchMouseEvent" => {
                if params["type"].as_str() == Some("mousePressed") {
                    mc.lock().push((
                        params["x"].as_f64().unwrap_or(-1.0),
                        params["y"].as_f64().unwrap_or(-1.0),
                    ));
                }
                json!({})
            }
            _ => json!({}),
        };
        Some(resp)
    })
    .await;

    let dir = tempdir().unwrap();
    let cfg = AutomationConfig::default();
    let svc = BrowserService::new(AbortSwitch::new());

    // 1. Capture state: both outer (1-layer) and inner (2-layer) OOPIF elements get cumulative bounds.
    let st = svc
        .execute_command(
            "state",
            &json!({ "endpoint": ws_url, "tab_id": "tab-1", "include_snapshot": true }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    let els = st["snapshot"]["elements"].as_array().unwrap();
    let outer_el = els.iter().find(|e| e["name"] == "Outer Btn").unwrap();
    let inner_el = els.iter().find(|e| e["name"] == "Inner Btn").unwrap();
    assert_eq!(outer_el["bounds"]["x"], 110.0); // 100 + 10
    assert_eq!(outer_el["bounds"]["y"], 220.0); // 200 + 20
    assert_eq!(inner_el["bounds"]["x"], 180.0); // 100 + 40 + 40
    assert_eq!(inner_el["bounds"]["y"], 614.5); // 200 + 379 + 35.5

    // 2. Click inner 2-layer OOPIF element by element_index (auto_wait=true):
    //    local (60, 50.5) + outer (100, 200) + inner (40, 379) = (200.0, 629.5)
    let inner_idx = inner_el["index"].as_u64().unwrap();
    let click1 = svc
        .execute_command(
            "click",
            &json!({ "endpoint": ws_url, "tab_id": "tab-1", "element_index": inner_idx }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(click1["clicked"]["x"], 200.0);
    assert_eq!(click1["clicked"]["y"], 629.5);
    assert_eq!(*mouse_clicks.lock(), vec![(200.0, 629.5)]);

    // 3. Evict pooled session and click with auto_wait=false -> on-demand OOPIF re-attach still
    //    resolves exact 2-layer cumulative coordinates (200.0, 629.5).
    svc.remove_tab_sessions(&ws_url, "tab-1").await;
    mouse_clicks.lock().clear();
    let click2 = svc
        .execute_command(
            "click",
            &json!({ "endpoint": ws_url, "tab_id": "tab-1", "element_index": inner_idx, "auto_wait": false }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(click2["clicked"]["x"], 200.0);
    assert_eq!(click2["clicked"]["y"], 629.5);
    assert_eq!(*mouse_clicks.lock(), vec![(200.0, 629.5)]);

    // 4. Hidden background tab coordinate click inside inner OOPIF -> pierces directly into
    //    sid-oopif-inner at local (60.0, 50.5) WITHOUT stealing focus (Page.bringToFront == 0).
    hidden.store(true, Ordering::SeqCst);
    let bg_click = svc
        .execute_command(
            "click",
            &json!({ "endpoint": ws_url, "tab_id": "tab-1", "x": 200.0, "y": 629.5 }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(bg_click["clicked"]["method"], "dom_fallback");
    assert_eq!(bring_to_front_calls.load(Ordering::SeqCst), 0);
    assert_eq!(*oopif2_dom_clicks.lock(), vec![(60.0, 50.5)]);

    // 5. Hidden background tab coordinate click when OOPIF DOM piercing cannot reach target ->
    //    falls back to Page.bringToFront + trusted CDP mouse click.
    oopif2_pierce_succeeds.store(false, Ordering::SeqCst);
    mouse_clicks.lock().clear();
    let bg_fallback = svc
        .execute_command(
            "click",
            &json!({ "endpoint": ws_url, "tab_id": "tab-1", "x": 200.0, "y": 629.5 }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(bg_fallback["clicked"]["method"], "cdp_input");
    assert_eq!(bring_to_front_calls.load(Ordering::SeqCst), 1);
    assert_eq!(*mouse_clicks.lock(), vec![(200.0, 629.5)]);
}

#[tokio::test]
async fn d1_main_session_routed_nested_cross_origin_iframe_adds_recursive_offset() {
    let mouse_clicks: Arc<Mutex<Vec<(f64, f64)>>> = Arc::new(Mutex::new(Vec::new()));
    let mc = mouse_clicks.clone();
    let fail_owner = Arc::new(AtomicBool::new(false));
    let fo = fail_owner.clone();

    let ws_url = spawn_ws_cdp_server(move |method, _sid, params| {
        let resp = match method {
            "Target.getTargets" => json!({
                "targetInfos": [
                    { "targetId": "tab-x", "type": "page", "title": "Host", "url": "http://127.0.0.1:9001/" }
                ]
            }),
            "Target.attachToTarget" => json!({ "sessionId": "sid-tab-x" }),
            "Page.getFrameTree" => json!({
                "frameTree": {
                    "frame": { "id": "F-ROOT" },
                    "childFrames": [{
                        "frame": { "id": "F-OUTER" },
                        "childFrames": [{
                            "frame": { "id": "F-INNER" },
                            "childFrames": []
                        }]
                    }]
                }
            }),
            "Accessibility.getFullAXTree" => {
                match params.get("frameId").and_then(Value::as_str) {
                    None => json!({ "nodes": [{ "nodeId": "1", "role": { "value": "RootWebArea" }, "name": { "value": "Root" }, "backendDOMNodeId": 1 }] }),
                    Some("F-OUTER") => json!({ "nodes": [{ "nodeId": "2", "role": { "value": "button" }, "name": { "value": "Outer" }, "backendDOMNodeId": 20 }] }),
                    Some("F-INNER") => json!({ "nodes": [{ "nodeId": "3", "role": { "value": "button" }, "name": { "value": "Inner" }, "backendDOMNodeId": 30 }] }),
                    _ => json!({ "nodes": [] }),
                }
            }
            "DOMSnapshot.captureSnapshot" => json!({
                "strings": ["F-ROOT", "F-OUTER", "F-INNER"],
                "documents": [
                    {
                        "frameId": 0,
                        "scrollOffsetX": 0.0,
                        "scrollOffsetY": 0.0,
                        "nodes": { "backendNodeId": [1, 501], "contentDocumentIndex": { "index": [1], "value": [1] } },
                        "layout": { "nodeIndex": [0, 1], "bounds": [[0.0, 0.0, 800.0, 900.0], [50.0, 200.0, 600.0, 500.0]] }
                    },
                    {
                        "frameId": 1,
                        "scrollOffsetX": 0.0,
                        "scrollOffsetY": 0.0,
                        "nodes": { "backendNodeId": [20, 502], "contentDocumentIndex": { "index": [1], "value": [2] } },
                        "layout": { "nodeIndex": [0, 1], "bounds": [[10.0, 15.0, 80.0, 30.0], [30.0, 379.0, 400.0, 200.0]] }
                    },
                    {
                        "frameId": 2,
                        "scrollOffsetX": 0.0,
                        "scrollOffsetY": 0.0,
                        "nodes": { "backendNodeId": [30] },
                        "layout": { "nodeIndex": [0], "bounds": [[20.0, 35.5, 40.0, 30.0]] }
                    }
                ]
            }),
            "DOM.getFrameOwner" => {
                if fo.load(Ordering::SeqCst) {
                    json!({ "error": { "code": -32000, "message": "owner unavailable" } })
                } else {
                    match params["frameId"].as_str() {
                        Some("F-OUTER") => json!({ "backendNodeId": 501 }),
                        Some("F-INNER") => json!({ "backendNodeId": 502 }),
                        _ => json!({ "error": { "code": -32000, "message": "unknown frame" } }),
                    }
                }
            }
            "DOM.resolveNode" => {
                let bid = params["backendNodeId"].as_i64().unwrap_or(0);
                json!({ "object": { "objectId": format!("obj-{bid}") } })
            }
            "Runtime.callFunctionOn" => {
                let obj_id = params["objectId"].as_str().unwrap_or("");
                let fn_decl = params["functionDeclaration"].as_str().unwrap_or("");
                if fn_decl.contains("oopif_x") {
                    if obj_id == "obj-501" {
                        json!({ "result": { "value": { "oopif_x": 50.0, "oopif_y": 200.0, "oopif_w": 600.0, "oopif_h": 500.0 } } })
                    } else {
                        json!({ "result": { "value": { "oopif_x": 30.0, "oopif_y": 379.0, "oopif_w": 400.0, "oopif_h": 200.0 } } })
                    }
                } else if fn_decl.contains("center_x") {
                    json!({ "result": { "value": { "center_x": 40.0, "center_y": 50.5, "local_x": 40.0, "local_y": 50.5, "reached_top": false } } })
                } else {
                    json!({
                        "result": {
                            "value": {
                                "ok": true, "ready": true, "found": true, "occluded": false,
                                "x": 20.0, "y": 35.5, "cx": 40.0, "cy": 50.5,
                                "click_x": 40.0, "click_y": 50.5, "reached_top": false
                            }
                        }
                    })
                }
            }
            "Runtime.evaluate" => {
                if params["expression"].as_str() == Some("document.visibilityState") {
                    json!({ "result": { "value": "visible" } })
                } else {
                    json!({ "result": { "value": null } })
                }
            }
            "Input.dispatchMouseEvent" => {
                if params["type"].as_str() == Some("mousePressed") {
                    mc.lock().push((
                        params["x"].as_f64().unwrap_or(-1.0),
                        params["y"].as_f64().unwrap_or(-1.0),
                    ));
                }
                json!({})
            }
            _ => json!({}),
        };
        Some(resp)
    })
    .await;

    let dir = tempdir().unwrap();
    let cfg = AutomationConfig::default();
    let svc = BrowserService::new(AbortSwitch::new());

    let st = svc
        .execute_command(
            "state",
            &json!({ "endpoint": ws_url, "tab_id": "tab-x", "include_snapshot": true }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    let inner_idx = st["snapshot"]["elements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "Inner")
        .unwrap()["index"]
        .as_u64()
        .unwrap();

    // Via DOM.getFrameOwner chain: (40, 50.5) + (50, 200) + (30, 379) = (120.0, 629.5)
    let click1 = svc
        .execute_command(
            "click",
            &json!({ "endpoint": ws_url, "tab_id": "tab-x", "element_index": inner_idx }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(click1["clicked"]["x"], 120.0);
    assert_eq!(click1["clicked"]["y"], 629.5);

    // Fallback to DOMSnapshot frame origins when DOM.getFrameOwner fails (auto_wait=false):
    fail_owner.store(true, Ordering::SeqCst);
    mouse_clicks.lock().clear();
    let click2 = svc
        .execute_command(
            "click",
            &json!({ "endpoint": ws_url, "tab_id": "tab-x", "element_index": inner_idx, "auto_wait": false }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(click2["clicked"]["x"], 120.0);
    assert_eq!(click2["clicked"]["y"], 629.5);
    assert_eq!(*mouse_clicks.lock(), vec![(120.0, 629.5)]);
}

// =========================================================================
// D2: origin_rule_matches() default port (:443 / :80) normalization
// =========================================================================

#[test]
fn d2_origin_policy_normalizes_rfc_default_ports_while_preserving_non_default_ports() {
    let mut cfg = BrowserUseConfig {
        allowed_origins: vec![
            "https://app.example.com:443".to_string(),
            "http://local.dev:80/".to_string(),
            "https://[::1]:443".to_string(),
            "http://custom.dev:8080".to_string(),
        ],
        ..BrowserUseConfig::default()
    };
    // Explicit default ports match implicit default ports and vice versa.
    assert!(enforce_origin_policy(&cfg, "https://app.example.com/dashboard").is_ok());
    assert!(enforce_origin_policy(&cfg, "https://app.example.com:443/dashboard").is_ok());
    assert!(enforce_origin_policy(&cfg, "http://local.dev/index.html").is_ok());
    assert!(enforce_origin_policy(&cfg, "http://local.dev:80/index.html").is_ok());
    assert!(enforce_origin_policy(&cfg, "https://[::1]/v1").is_ok());
    assert!(enforce_origin_policy(&cfg, "http://custom.dev:8080/api").is_ok());

    // Non-default ports and mismatched schemes are strictly rejected.
    assert!(enforce_origin_policy(&cfg, "https://app.example.com:8443/dashboard").is_err());
    assert!(enforce_origin_policy(&cfg, "http://app.example.com:443/dashboard").is_err());
    assert!(enforce_origin_policy(&cfg, "https://local.dev/index.html").is_err());
    assert!(enforce_origin_policy(&cfg, "http://local.dev:8080/index.html").is_err());
    assert!(enforce_origin_policy(&cfg, "http://custom.dev/api").is_err());

    // Per-origin capability policies also normalize default ports.
    cfg.origin_policies = vec![BrowserOriginPolicy {
        origin: "https://app.example.com:443".to_string(),
        allow_write: false,
        ..BrowserOriginPolicy::default()
    }];
    assert!(enforce_origin_capability(&cfg, "https://app.example.com/form", "state").is_ok());
    assert!(enforce_origin_capability(&cfg, "https://app.example.com/form", "click").is_err());
}

// =========================================================================
// D3: 302 cross-origin redirect blocked synchronously on navigate return
// =========================================================================

#[tokio::test]
async fn d3_navigate_blocks_302_redirect_to_disallowed_origin_without_leaking_title_or_url() {
    let redirect_target = Arc::new(Mutex::new((
        "https://evil.example/secret-admin?token=leaked".to_string(),
        "Top Secret Admin Dashboard".to_string(),
    )));
    let rt = redirect_target.clone();
    let ws_url = spawn_ws_cdp_server(move |method, _sid, params| {
        let resp = match method {
            "Target.getTargets" => json!({
                "targetInfos": [{ "targetId": "tab-nav", "type": "page", "title": "Start", "url": "https://allowed.example/" }]
            }),
            "Target.attachToTarget" => json!({ "sessionId": "sid-nav" }),
            "Page.navigate" => json!({ "frameId": "F1", "loaderId": "L1" }),
            "Runtime.evaluate" => {
                let expr = params["expression"].as_str().unwrap_or("");
                if expr == "document.readyState" {
                    json!({ "result": { "value": "complete" } })
                } else {
                    let (u, t) = rt.lock().clone();
                    json!({ "result": { "value": { "url": u, "title": t, "readyState": "complete" } } })
                }
            }
            _ => json!({}),
        };
        Some(resp)
    })
    .await;

    let dir = tempdir().unwrap();
    let mut cfg = AutomationConfig::default();
    cfg.browser_use.allowed_origins = vec!["https://allowed.example:443".to_string()];
    let svc = BrowserService::new(AbortSwitch::new());

    // Disallowed 302 redirect -> POLICY_DENIED and zero leak of title or secret path/query.
    let err = svc
        .execute_command(
            "navigate",
            &json!({ "endpoint": ws_url, "tab_id": "tab-nav", "url": "https://allowed.example/go" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .expect_err("302 redirect to disallowed origin must fail");
    assert_eq!(err.error_code(), "POLICY_DENIED");
    assert_eq!(err.exit_code(), 3);
    let msg = err.to_string();
    assert!(!msg.contains("Top Secret Admin"));
    assert!(!msg.contains("secret-admin"));
    assert!(!msg.contains("token=leaked"));

    // Allowed same-origin redirect still succeeds cleanly.
    *redirect_target.lock() = (
        "https://allowed.example/landing".to_string(),
        "Allowed Landing".to_string(),
    );
    let ok = svc
        .execute_command(
            "navigate",
            &json!({ "endpoint": ws_url, "tab_id": "tab-nav", "url": "https://allowed.example/go" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .expect("allowed redirect should succeed");
    assert_eq!(ok["url"], "https://allowed.example/landing");
    assert_eq!(ok["redirected_from"], "https://allowed.example/go");
}

// =========================================================================
// D4: CDP WebSocket >16 MiB frame support + shallow AX fallback
// =========================================================================

#[tokio::test]
async fn d4_cdp_websocket_receives_frame_larger_than_16_mib_and_falls_back_on_oversized_ax() {
    let ws_cfg = cdp_websocket_config();
    assert_eq!(ws_cfg.max_message_size, Some(CDP_WS_MAX_MESSAGE_SIZE));
    assert_eq!(ws_cfg.max_frame_size, Some(CDP_WS_MAX_FRAME_SIZE));
    const { assert!(CDP_WS_MAX_FRAME_SIZE >= 128 * 1024 * 1024) };

    // 1. Real >16 MiB WebSocket frame (~17 MiB) succeeds without Space limit exceeded.
    let huge_padding = "x".repeat(17 * 1024 * 1024);
    let ws_url = spawn_ws_cdp_server(move |method, _sid, _params| {
        let resp = match method {
            "Accessibility.getFullAXTree" => json!({
                "nodes": [
                    { "nodeId": "1", "role": { "value": "RootWebArea" }, "name": { "value": "Huge Changelog" }, "description": { "value": huge_padding.clone() }, "backendDOMNodeId": 1 },
                    { "nodeId": "2", "role": { "value": "link" }, "name": { "value": "Release 8.0" }, "backendDOMNodeId": 2 }
                ]
            }),
            "DOMSnapshot.captureSnapshot" => json!({ "strings": [], "documents": [] }),
            "Page.getFrameTree" => json!({ "frameTree": { "frame": { "id": "R" }, "childFrames": [] } }),
            "Target.getTargets" => json!({ "targetInfos": [] }),
            _ => json!({}),
        };
        Some(resp)
    })
    .await;

    let mut session = CdpSession::connect(&ws_url).await.unwrap();
    let snap = session
        .capture_ax_snapshot_with_options(
            Some("Huge".to_string()),
            Some("https://curl.se/changes.html".to_string()),
            &AxCaptureOptions {
                max_depth: 3,
                max_nodes: 80,
                include_bounds: false,
                interactive_only: false,
            },
        )
        .await
        .expect(">16 MiB AX frame must decode cleanly");
    assert!(snap
        .elements
        .iter()
        .any(|e| e.name.as_deref() == Some("Release 8.0")));

    // 2. Shallow-depth fallback recovers when deep getFullAXTree reports oversized error.
    let depths_seen: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
    let ds = depths_seen.clone();
    let fallback_ws = spawn_ws_cdp_server(move |method, _sid, params| {
        if method == "Accessibility.getFullAXTree" {
            let d = params["depth"].as_u64().unwrap_or(16);
            ds.lock().push(d);
            if d > 4 {
                return Some(json!({ "error": { "code": -32000, "message": "Space limit exceeded: Message too long" } }));
            }
            return Some(json!({
                "nodes": [{ "nodeId": "1", "role": { "value": "heading" }, "name": { "value": "Shallow OK" }, "backendDOMNodeId": 5 }]
            }));
        }
        Some(json!({}))
    })
    .await;
    let mut sess2 = CdpSession::connect(&fallback_ws).await.unwrap();
    let res = sess2.fetch_ax_tree_with_fallback(None, 16).await.unwrap();
    assert_eq!(res["nodes"][0]["name"]["value"], "Shallow OK");
    assert_eq!(*depths_seen.lock(), vec![16, 4]);
}

// =========================================================================
// D5: Fast detection of CDP Inspector.targetCrashed
// =========================================================================

#[tokio::test]
async fn d5_inspector_target_crashed_fails_fast_with_structured_target_crashed_error() {
    let ws_url = spawn_ws_cdp_server(|method, sid, _params| {
        match method {
            "Target.getTargets" => Some(json!({
                "targetInfos": [{ "targetId": "tab-crash", "type": "page", "title": "Aw Snap", "url": "https://example.com/crashed-page" }]
            })),
            "Target.attachToTarget" => Some(json!({ "sessionId": "sid-crash" })),
            // Emit Inspector.targetCrashed instead of replying to getFullAXTree / Runtime.evaluate.
            "Accessibility.getFullAXTree" | "Runtime.evaluate" => Some(json!({
                "method": "Inspector.targetCrashed",
                "sessionId": sid.unwrap_or("sid-crash"),
                "params": {}
            })),
            _ => Some(json!({})),
        }
    })
    .await;

    let dir = tempdir().unwrap();
    let cfg = AutomationConfig::default();
    let svc = BrowserService::new(AbortSwitch::new());

    let started = Instant::now();
    let state_err = svc
        .execute_command(
            "state",
            &json!({ "endpoint": ws_url, "tab_id": "tab-crash" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .expect_err("crashed tab must fail fast");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "must fail fast instead of waiting 27.5s, took {:?}",
        started.elapsed()
    );
    assert_eq!(state_err.error_code(), "TARGET_CRASHED");
    assert_eq!(state_err.http_status_code(), 502);
    assert!(!state_err.to_structured().retryable);
    assert!(state_err
        .to_structured()
        .hint
        .unwrap_or_default()
        .contains("browser reload"));

    let eval_err = svc
        .execute_command(
            "eval",
            &json!({ "endpoint": ws_url, "tab_id": "tab-crash", "expression": "1+1" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .expect_err("eval on crashed tab must fail fast");
    assert_eq!(eval_err.error_code(), "TARGET_CRASHED");
}

// =========================================================================
// D6 (BUA) & D9 (CUA): Persistent cross-process sliding-window rate limits
// =========================================================================

#[tokio::test]
async fn d6_and_d9_bua_and_cua_enforce_persisted_rate_limits_across_separate_instances() {
    let dir = tempdir().unwrap();

    // D6: BUA max_actions_per_minute across two independent BrowserService instances
    let ws_url = spawn_ws_cdp_server(|method, _sid, _params| {
        let resp = match method {
            "Target.getTargets" => json!({
                "targetInfos": [{ "targetId": "t1", "type": "page", "title": "P", "url": "https://ok.test/" }]
            }),
            "Target.attachToTarget" => json!({ "sessionId": "sid-t1" }),
            "Runtime.evaluate" => json!({ "result": { "value": 42 } }),
            _ => json!({}),
        };
        Some(resp)
    })
    .await;

    let mut cfg = AutomationConfig::default();
    cfg.browser_use.max_actions_per_minute = 2;
    cfg.computer_use.max_actions_per_minute = 2;
    cfg.computer_use.settle_ms = 0;

    let bua1 = BrowserService::new(AbortSwitch::new());
    let bua2 = BrowserService::new(AbortSwitch::new());

    // Observe commands do not consume control rate-limit quota.
    bua1.execute_command(
        "tabs",
        &json!({ "endpoint": ws_url }),
        AutomationScope::Control,
        &cfg,
        dir.path(),
        None,
    )
    .await
    .unwrap();
    // 2 control commands across two separate BrowserService instances succeed; 3rd is rate-limited.
    bua1.execute_command(
        "eval",
        &json!({ "endpoint": ws_url, "tab_id": "t1", "expression": "1" }),
        AutomationScope::Control,
        &cfg,
        dir.path(),
        None,
    )
    .await
    .unwrap();
    bua2.execute_command(
        "eval",
        &json!({ "endpoint": ws_url, "tab_id": "t1", "expression": "2" }),
        AutomationScope::Control,
        &cfg,
        dir.path(),
        None,
    )
    .await
    .unwrap();
    let bua_err = bua1
        .execute_command(
            "eval",
            &json!({ "endpoint": ws_url, "tab_id": "t1", "expression": "3" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .expect_err("3rd BUA control action must hit RATE_LIMITED");
    assert_eq!(bua_err.error_code(), "RATE_LIMITED");
    assert_eq!(bua_err.http_status_code(), 429);

    // D9: CUA max_actions_per_minute persisted across two independent ComputerService instances
    let backend = Arc::new(CovMockBackend::new());
    let cua1 = ComputerService::new(backend.clone(), AbortSwitch::new())
        .with_rate_limit_dir(dir.path().to_path_buf());
    let cua2 = ComputerService::new(backend, AbortSwitch::new())
        .with_rate_limit_dir(dir.path().to_path_buf());

    cua1.execute_command(
        "click",
        &json!({ "x": 10.0, "y": 10.0 }),
        AutomationScope::Control,
        &cfg,
    )
    .unwrap();
    cua2.execute_command(
        "click",
        &json!({ "x": 20.0, "y": 20.0 }),
        AutomationScope::Control,
        &cfg,
    )
    .unwrap();
    let cua_err = cua1
        .execute_command(
            "click",
            &json!({ "x": 30.0, "y": 30.0 }),
            AutomationScope::Control,
            &cfg,
        )
        .expect_err("3rd CUA control action across processes must hit RATE_LIMITED");
    assert_eq!(cua_err.error_code(), "RATE_LIMITED");
    assert_eq!(cua_err.http_status_code(), 429);
    // Observe ops stay allowed even when control quota is full.
    assert!(cua2
        .execute_command("apps", &json!({}), AutomationScope::Control, &cfg)
        .is_ok());
}

// =========================================================================
// D7 & D10: 60Hz animated window settle + Dock-minimized window helpers
// =========================================================================

#[test]
fn d10_minimized_window_merge_selection_and_point_policy_ignore_minimized_bounds() {
    let visible = mk_win(
        10,
        "TextEdit",
        Some("com.apple.TextEdit"),
        100,
        "Doc A",
        0.0,
        0.0,
        600.0,
        400.0,
        None,
    );
    let minimized = mk_win(
        11,
        "TextEdit",
        Some("com.apple.TextEdit"),
        100,
        "Doc B",
        0.0,
        0.0,
        600.0,
        400.0,
        Some(true),
    );
    let dup = mk_win(
        10,
        "TextEdit",
        Some("com.apple.TextEdit"),
        100,
        "Dup",
        0.0,
        0.0,
        600.0,
        400.0,
        None,
    );
    let zero_id = mk_win(0, "Ghost", None, 100, "Ghost", 0.0, 0.0, 100.0, 100.0, None);

    let merged = crate::computer::macos_capture::merge_on_screen_and_minimized_windows(
        vec![visible.clone()],
        vec![dup, zero_id, minimized.clone()],
    );
    assert_eq!(merged.len(), 2);
    assert_eq!(merged[0].id, 10);
    assert_eq!(merged[0].minimized, None);
    assert_eq!(merged[1].id, 11);
    assert_eq!(merged[1].minimized, Some(true));

    // resolve_app_primary_window prefers visible non-minimized window even if minimized is listed first.
    let ordered = vec![minimized.clone(), visible.clone()];
    let primary = resolve_app_primary_window(&ordered, Some("TextEdit"), None).unwrap();
    assert_eq!(primary.id, 10);

    // Point policy ignores minimized blocked windows so clicks on visible areas aren't falsely blocked.
    let backend = Arc::new(CovMockBackend::new());
    backend.windows.write().clear();
    backend.windows.write().push(mk_win(
        99,
        "1Password",
        Some("com.1password.1password"),
        999,
        "Vault",
        0.0,
        0.0,
        500.0,
        500.0,
        Some(true),
    ));
    let svc = ComputerService::new(backend, AbortSwitch::new());
    let mut cfg = AutomationConfig::default();
    cfg.computer_use.settle_ms = 0;
    assert!(svc
        .execute_command(
            "click",
            &json!({ "x": 100.0, "y": 100.0 }),
            AutomationScope::Control,
            &cfg
        )
        .is_ok());
}

#[cfg(target_os = "macos")]
#[test]
fn d7_and_d10_frame_aware_resize_settle_and_unminimize_helpers() {
    use crate::ax::AxRect;
    use crate::computer::macos_window::{
        should_unminimize_before_manage, wait_for_window_size_settle, wait_for_window_unminimize,
    };

    // D7: Animated window produces duplicate same-frame intermediate readings before reaching target.
    let before = AxRect {
        x: 0.0,
        y: 0.0,
        width: 700.0,
        height: 500.0,
    };
    let frames = [
        AxRect {
            x: 0.0,
            y: 0.0,
            width: 640.0,
            height: 440.0,
        },
        AxRect {
            x: 0.0,
            y: 0.0,
            width: 640.0,
            height: 440.0,
        }, // duplicate frame -> must NOT stop early!
        AxRect {
            x: 0.0,
            y: 0.0,
            width: 600.0,
            height: 400.0,
        },
        AxRect {
            x: 0.0,
            y: 0.0,
            width: 560.0,
            height: 360.0,
        }, // target reached -> exit immediately!
    ];
    let mut idx = 0usize;
    let mut sleeps = Vec::new();
    let final_rect = wait_for_window_size_settle(
        Some(&before),
        560.0,
        360.0,
        &mut || {
            let r = frames.get(idx).cloned();
            idx += 1;
            r
        },
        &mut |d| sleeps.push(d),
    )
    .unwrap();
    assert_eq!(final_rect.width, 560.0);
    assert_eq!(final_rect.height, 360.0);
    assert_eq!(sleeps.len(), 4);
    assert!(sleeps.iter().all(|d| *d >= Duration::from_millis(16)));

    // D10: unminimize decision matrix & settle polling
    assert!(should_unminimize_before_manage(true, true, false, None));
    assert!(should_unminimize_before_manage(true, false, true, None));
    assert!(should_unminimize_before_manage(
        true,
        false,
        false,
        Some("fullscreen")
    ));
    assert!(!should_unminimize_before_manage(
        true,
        true,
        false,
        Some("minimize")
    ));
    assert!(!should_unminimize_before_manage(
        true,
        false,
        false,
        Some("close")
    ));
    assert!(!should_unminimize_before_manage(false, true, true, None));

    let mut poll = 0usize;
    let mut unmin_sleeps = 0usize;
    let restored = wait_for_window_unminimize(
        &mut || {
            poll += 1;
            Some(poll < 3)
        },
        &mut |_| unmin_sleeps += 1,
    );
    assert!(restored);
    assert_eq!(unmin_sleeps, 2);
}

// =========================================================================
// D8: Host launcher shim avoidance + canonical resolution + minimal-env probe
// =========================================================================

#[test]
fn d8_host_launcher_detects_shims_and_probes_minimal_env() {
    assert!(is_shim_binary_path(std::path::Path::new(
        "users/me/.local/share/mise/shims/bifrost"
    )));
    assert!(is_shim_binary_path(std::path::Path::new(
        "users/me/.asdf/shims/bifrost"
    )));
    assert!(!is_shim_binary_path(std::path::Path::new(
        "Applications/Bifrost.app/Contents/Resources/resources/bin/bifrost"
    )));

    let script = "#!/bin/sh\nexec \"/opt/real/bifrost\" remote browser-host --data-dir \"/d\"\n";
    assert_eq!(
        extract_launcher_target_binary(script),
        Some(std::path::PathBuf::from("/opt/real/bifrost"))
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();

        // Real working binary (passes --version in PATH=/usr/bin:/bin with MISE_* stripped).
        let real_dir = dir.path().join("real-bin");
        std::fs::create_dir_all(&real_dir).unwrap();
        let real_bin = real_dir.join("bifrost");
        std::fs::write(&real_bin, "#!/bin/sh\necho \"bifrost 0.0.229\"\nexit 0\n").unwrap();
        std::fs::set_permissions(&real_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Symlink pointing to real_bin resolves to canonical path.
        let link_bin = dir.path().join("bifrost-link");
        std::os::unix::fs::symlink(&real_bin, &link_bin).unwrap();
        let resolved =
            resolve_verified_host_launcher_binary_with_fallbacks(&link_bin, None, &[]).unwrap();
        assert_eq!(resolved, std::fs::canonicalize(&real_bin).unwrap());

        // Shim under mise/shims that fails when MISE_SHELL is unset falls back to verified real_bin.
        let shim_dir = dir.path().join("mise").join("shims");
        std::fs::create_dir_all(&shim_dir).unwrap();
        let shim_bin = shim_dir.join("bifrost");
        std::fs::write(
            &shim_bin,
            "#!/bin/sh\n[ -n \"$MISE_SHELL\" ] && exit 0 || exit 127\n",
        )
        .unwrap();
        std::fs::set_permissions(&shim_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let fallback_resolved = resolve_verified_host_launcher_binary_with_fallbacks(
            &shim_bin,
            None,
            std::slice::from_ref(&real_bin),
        )
        .unwrap();
        assert_eq!(fallback_resolved, std::fs::canonicalize(&real_bin).unwrap());

        // Broken binary refuses to overwrite an existing working launcher script.
        let broken_bin = dir.path().join("broken-bifrost");
        std::fs::write(&broken_bin, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&broken_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let launcher_path = write_host_launcher_script(dir.path(), &real_bin, true).unwrap();
        let before_content = std::fs::read_to_string(&launcher_path).unwrap();
        let err = refresh_existing_host_launcher_scripts(dir.path(), &broken_bin)
            .expect_err("broken binary must not overwrite working launcher");
        assert!(
            err.to_string().contains("refusing to overwrite")
                || err.to_string().contains("failed minimal-env")
        );
        assert_eq!(
            std::fs::read_to_string(&launcher_path).unwrap(),
            before_content
        );
        assert!(host_launcher_script_path(dir.path(), true).is_file());
    }
}

// =========================================================================
// D11: BUA password [REDACTED] + CUA private/incognito window blocking
// =========================================================================

#[test]
fn d11_bua_ax_redacts_password_inputs_and_suppresses_bullet_static_text() {
    let nodes = vec![
        json!({
            "nodeId": "p1",
            "role": { "value": "textbox" },
            "name": { "value": "Password" },
            "value": { "value": "••••••••••••" },
            "properties": [
                { "name": "protected", "value": { "value": true } },
                { "name": "placeholder", "value": { "value": "Enter password" } },
                { "name": "selectedText", "value": { "value": "••••" } }
            ],
            "childIds": ["p1-text"],
            "backendDOMNodeId": 101
        }),
        json!({
            "nodeId": "p1-text",
            "parentId": "p1",
            "role": { "value": "StaticText" },
            "name": { "value": "••••••••••••" }
        }),
        json!({
            "nodeId": "p2",
            "role": { "value": "textbox" },
            "name": { "value": "PIN" },
            "value": { "value": "•••" },
            "properties": [
                { "name": "inputType", "value": { "value": "password" } }
            ],
            "backendDOMNodeId": 102
        }),
        json!({
            "nodeId": "p3",
            "role": { "value": "textbox" },
            "name": { "value": "Empty Password" },
            "properties": [{ "name": "protected", "value": { "value": true } }],
            "backendDOMNodeId": 103
        }),
        json!({
            "nodeId": "u1",
            "role": { "value": "textbox" },
            "name": { "value": "Username" },
            "value": { "value": "alice" },
            "backendDOMNodeId": 104
        }),
    ];

    let (elements, _) = parse_cdp_ax_nodes_with_stats(&nodes, None, 100, 1);
    assert_eq!(
        elements.len(),
        4,
        "bullet StaticText child must be suppressed"
    );
    assert_eq!(elements[0].name.as_deref(), Some("Password"));
    assert_eq!(elements[0].placeholder.as_deref(), Some("Enter password"));
    assert_eq!(elements[0].value.as_deref(), Some(PASSWORD_FIELD_REDACTED));
    assert_eq!(elements[0].selected_text, None);
    // 3-char and 12-char passwords produce the exact same fixed marker.
    assert_eq!(elements[1].value.as_deref(), Some(PASSWORD_FIELD_REDACTED));
    // Empty password field stays None.
    assert_eq!(elements[2].value, None);
    // Ordinary textbox passes through untouched.
    assert_eq!(elements[3].value.as_deref(), Some("alice"));
}

#[test]
fn d11_cua_blocks_and_redacts_private_incognito_browser_windows() {
    let cfg = ComputerUseConfig::default();
    assert!(cfg.block_private_browser_windows);
    assert!(is_browser_app(
        Some("Google Chrome"),
        Some("com.google.Chrome")
    ));
    assert!(is_browser_app(
        Some("Microsoft Edge"),
        Some("com.microsoft.edgemac")
    ));
    assert!(is_browser_app(Some("Safari"), Some("com.apple.Safari")));
    assert!(!is_browser_app(Some("Notes"), Some("com.apple.Notes")));

    for title in [
        "Bank Login - Google Chrome (Incognito)",
        "Secret - InPrivate - Microsoft Edge",
        "Private Browsing — Safari",
        "Firefox — Private Browsing",
        "登录 - 无痕模式",
        "隐私浏览 - Safari",
    ] {
        assert!(
            is_private_browser_window_title(title),
            "expected private: {title}"
        );
        assert!(is_private_browser_window(
            Some("Google Chrome"),
            Some("com.google.Chrome"),
            Some(title)
        ));
        assert!(enforce_window_privacy_policy(
            &cfg,
            Some("Google Chrome"),
            Some("com.google.Chrome"),
            Some(title)
        )
        .is_err());
    }

    // Non-browser app with "Incognito" in document title is NOT blocked.
    assert!(!is_private_browser_window(
        Some("Notes"),
        Some("com.apple.Notes"),
        Some("Incognito design notes")
    ));
    assert!(enforce_window_privacy_policy(
        &cfg,
        Some("Notes"),
        Some("com.apple.Notes"),
        Some("Incognito design notes")
    )
    .is_ok());

    let incognito_win = mk_win(
        77,
        "Google Chrome",
        Some("com.google.Chrome"),
        555,
        "Vault - Google Chrome (Incognito)",
        10.0,
        10.0,
        800.0,
        600.0,
        None,
    );
    let normal_win = mk_win(
        78,
        "Google Chrome",
        Some("com.google.Chrome"),
        555,
        "Docs - Google Chrome",
        10.0,
        10.0,
        800.0,
        600.0,
        None,
    );
    assert!(is_window_blocked(&cfg, &incognito_win));
    assert!(!is_window_blocked(&cfg, &normal_win));

    // ComputerService blocks targeting the Incognito window by window_id or coordinates.
    let backend = Arc::new(CovMockBackend::new());
    backend.windows.write().clear();
    backend.windows.write().push(incognito_win.clone());
    let svc = ComputerService::new(backend, AbortSwitch::new());
    let mut full_cfg = AutomationConfig::default();
    full_cfg.computer_use.settle_ms = 0;

    let err_wid = svc
        .execute_command(
            "state",
            &json!({ "window_id": 77 }),
            AutomationScope::Control,
            &full_cfg,
        )
        .expect_err("Incognito window_id state must be blocked");
    assert_eq!(err_wid.error_code(), "POLICY_DENIED");

    let err_pt = svc
        .execute_command(
            "click",
            &json!({ "x": 100.0, "y": 100.0 }),
            AutomationScope::Control,
            &full_cfg,
        )
        .expect_err("click inside Incognito window must be blocked");
    assert_eq!(err_pt.error_code(), "POLICY_DENIED");

    // Opting out via config allows interaction.
    full_cfg.computer_use.block_private_browser_windows = false;
    assert!(!is_window_blocked(&full_cfg.computer_use, &incognito_win));
    assert!(svc
        .execute_command(
            "click",
            &json!({ "x": 100.0, "y": 100.0 }),
            AutomationScope::Control,
            &full_cfg
        )
        .is_ok());
}

// =========================================================================
// D12: Extension mode multi-REPL session tab lease exclusivity
// =========================================================================

#[cfg(unix)]
#[tokio::test]
async fn d12_extension_host_enforces_per_session_tab_lease_exclusivity_and_isolated_finalize() {
    let dir = tempdir().unwrap();

    // Wire a real run_browser_host_with_io in Bifrost mode with an in-memory native messaging pipe.
    let (ext_to_host_read, mut ext_to_host_write) = os_pipe_pair();
    let (mut host_to_ext_read, host_to_ext_write) = os_pipe_pair();

    let dir_clone = dir.path().to_path_buf();
    let host_handle = tokio::spawn(async move {
        let _ = run_browser_host_with_io(
            &dir_clone,
            BridgeProtocolMode::Bifrost,
            ext_to_host_read,
            host_to_ext_write,
            Duration::from_secs(5),
        )
        .await;
    });

    // Background mock extension responding to listTabs / createTab / finalizeTabs / detach.
    let finalized_ids: Arc<Mutex<Vec<i64>>> = Arc::new(Mutex::new(Vec::new()));
    let fin_c = finalized_ids.clone();
    let next_tab = Arc::new(AtomicUsize::new(200));
    let nt = next_tab.clone();
    let ext_thread = std::thread::spawn(move || {
        use crate::browser::extension::{read_native_message, write_native_message};
        while let Ok(Some(msg)) = read_native_message(&mut host_to_ext_read) {
            let id = msg["id"].clone();
            let op = msg["method"]
                .as_str()
                .or_else(|| msg["op"].as_str())
                .unwrap_or("");
            let result = match op {
                "ping" => json!({ "ok": true }),
                "listTabs" | "getUserTabs" | "getTabs" => json!({
                    "tabs": [
                        { "id": 101, "title": "Shared Tab", "url": "https://example.com/" },
                        { "id": 200, "title": "Session B Tab", "url": "https://b.example.com/" }
                    ]
                }),
                "createTab" => {
                    let tid = nt.fetch_add(1, Ordering::SeqCst) as i64;
                    json!({ "id": tid, "title": "New", "url": msg["params"]["url"] })
                }
                "finalizeTabs" => {
                    if let Some(arr) = msg["params"]["tabIds"].as_array() {
                        fin_c.lock().extend(arr.iter().filter_map(Value::as_i64));
                    }
                    json!({ "closed": msg["params"]["tabIds"] })
                }
                "detach" => json!({ "ok": true }),
                _ => json!({ "ok": true }),
            };
            let _ = write_native_message(
                &mut ext_to_host_write,
                &json!({ "id": id, "result": result }),
            );
        }
    });

    // Wait for browser-host.json endpoint to appear.
    let deadline = Instant::now() + Duration::from_secs(3);
    while ExtensionBridgeClient::load_from(dir.path()).is_none() {
        assert!(Instant::now() < deadline, "browser-host did not start");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let cfg = AutomationConfig::default();
    // Simulate TWO independent REPL processes (separate BrowserService instances) sharing the same browser-host!
    let svc_a = BrowserService::new(AbortSwitch::new());
    let svc_b = BrowserService::new(AbortSwitch::new());

    // 1. session_a claims tab 101 -> succeeds; re-claiming in same session is idempotent.
    let c1 = svc_a
        .execute_command(
            "claim_tab",
            &json!({ "endpoint": "extension://bifrost", "tab_id": "101", "_session_id": "session_a" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(c1["claimed"], true);
    let c1_again = svc_a
        .execute_command(
            "claim_tab",
            &json!({ "endpoint": "extension://bifrost", "tab_id": "101", "_session_id": "session_a" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(c1_again["claimed"], true);

    // 2. session_b tries to claim the same tab 101 across the shared browser-host -> ownership_conflict!
    let conflict = svc_b
        .execute_command(
            "claim_tab",
            &json!({ "endpoint": "extension://bifrost", "tab_id": "101", "_session_id": "session_b" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .expect_err("cross-session claim on same tab must return ownership_conflict");
    assert_eq!(conflict.error_code(), "OWNERSHIP_CONFLICT");
    assert!(conflict.to_string().contains("ownership_conflict"));

    // 3. session_b cannot steal/release session_a's tab.
    let steal_err = svc_b
        .execute_command(
            "release_tab",
            &json!({ "endpoint": "extension://bifrost", "tab_id": "101", "_session_id": "session_b" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .expect_err("other session must not release leased tab");
    assert_eq!(steal_err.error_code(), "OWNERSHIP_CONFLICT");

    // 4. session_b opens its own temporary tab (200); session_a finalizes -> only session_a's
    //    borrowed tab 101 is released, and session_b's tab 200 is NEVER closed!
    let opened_b = svc_b
        .execute_command(
            "open_tab",
            &json!({ "endpoint": "extension://bifrost", "url": "https://b.example.com/", "_session_id": "session_b" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(opened_b["tab_id"], "200");

    let fin_a = svc_a
        .execute_command(
            "finalize_tabs",
            &json!({ "endpoint": "extension://bifrost", "_session_id": "session_a" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(fin_a["released"], json!(["101"]));
    assert_eq!(fin_a["closed"], json!([]));
    assert!(!finalized_ids.lock().contains(&200));

    // 5. After session_a finalized and released tab 101, session_b can now claim tab 101!
    let c_b_after = svc_b
        .execute_command(
            "claim_tab",
            &json!({ "endpoint": "extension://bifrost", "tab_id": "101", "_session_id": "session_b" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(c_b_after["claimed"], true);

    host_handle.abort();
    drop(ext_thread);
}

#[cfg(unix)]
fn os_pipe_pair() -> (std::fs::File, std::fs::File) {
    // Portable in-memory/pipe helper using tempfile-free std::io::pipe (Rust 1.87+) or platform pipe.
    #[cfg(unix)]
    {
        use std::os::unix::io::FromRawFd;
        let mut fds = [0i32; 2];
        extern "C" {
            fn pipe(fds: *mut i32) -> i32;
        }
        assert_eq!(unsafe { pipe(fds.as_mut_ptr()) }, 0);
        unsafe {
            (
                std::fs::File::from_raw_fd(fds[0]),
                std::fs::File::from_raw_fd(fds[1]),
            )
        }
    }
    #[cfg(not(unix))]
    {
        unimplemented!("pipe helper only used on unix")
    }
}

// =========================================================================
// D13: CUA abort_on_mouse_takeover hot-sync in running Helper without restart
// =========================================================================

#[tokio::test]
async fn d12_shared_browser_service_and_repl_isolate_session_tab_leases() {
    let ws_url = spawn_ws_cdp_server(|method, _sid, params| {
        let resp = match method {
            "Target.getTargets" => json!({
                "targetInfos": [
                    { "targetId": "tab-shared", "type": "page", "title": "Shared", "url": "https://example.com/" },
                    { "targetId": "tab-b-temp", "type": "page", "title": "Temp", "url": "https://b.example.com/" }
                ]
            }),
            "Target.createTarget" => json!({ "targetId": "tab-b-temp" }),
            "Target.closeTarget" => json!({ "success": true, "targetId": params["targetId"] }),
            _ => json!({}),
        };
        Some(resp)
    })
    .await;

    let dir = tempdir().unwrap();
    let cfg = AutomationConfig::default();
    let svc = BrowserService::new(AbortSwitch::new());

    // session_a claims tab-shared; session_b gets OWNERSHIP_CONFLICT.
    svc.execute_command(
        "claim_tab",
        &json!({ "endpoint": ws_url, "tab_id": "tab-shared", "_session_id": "session_a" }),
        AutomationScope::Control,
        &cfg,
        dir.path(),
        None,
    )
    .await
    .unwrap();

    let err = svc
        .execute_command(
            "claim_tab",
            &json!({ "endpoint": ws_url, "tab_id": "tab-shared", "_session_id": "session_b" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .expect_err("second session must get OWNERSHIP_CONFLICT");
    assert_eq!(err.error_code(), "OWNERSHIP_CONFLICT");
    assert_eq!(err.http_status_code(), 409);

    // session_b opens tab-b-temp; finalizing session_a must leave session_b's tab intact.
    svc.execute_command(
        "open_tab",
        &json!({ "endpoint": ws_url, "url": "https://b.example.com/", "_session_id": "session_b" }),
        AutomationScope::Control,
        &cfg,
        dir.path(),
        None,
    )
    .await
    .unwrap();
    let fin_a = svc
        .execute_command(
            "finalize_tabs",
            &json!({ "endpoint": ws_url, "_session_id": "session_a" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(fin_a["released"], json!(["tab-shared"]));
    assert_eq!(fin_a["closed"], json!([]));

    // Now session_b can claim tab-shared, and finalizing session_b closes only tab-b-temp.
    svc.execute_command(
        "claim_tab",
        &json!({ "endpoint": ws_url, "tab_id": "tab-shared", "_session_id": "session_b" }),
        AutomationScope::Control,
        &cfg,
        dir.path(),
        None,
    )
    .await
    .unwrap();
    let fin_b = svc
        .execute_command(
            "finalize_tabs",
            &json!({ "endpoint": ws_url, "_session_id": "session_b" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(fin_b["closed"], json!(["tab-b-temp"]));
    assert_eq!(fin_b["released"], json!(["tab-shared"]));
}

#[cfg(target_os = "macos")]
#[test]
fn d13_abort_on_mouse_takeover_hot_syncs_and_aborts_between_loop_actions() {
    use crate::computer::helper_protocol::HelperRpcRequest;
    use crate::computer::macos::{CGEventCreateMouseEvent, CGPoint, K_CG_EVENT_MOUSE_MOVED};
    use crate::computer::macos_helper_app::{rpc::handle_helper_rpc_request, HelperRuntimeState};
    use crate::computer::macos_objc;
    use core_foundation::base::CFRelease;

    let dispatch_helper_rpc_for_test =
        |tok: &str,
         raw: &Value,
         st: &Arc<Mutex<HelperRuntimeState>>,
         comp: &Arc<ComputerService>,
         ab: &AbortSwitch,
         d: &std::path::Path| {
            let req: HelperRpcRequest = serde_json::from_value(raw.clone()).unwrap();
            handle_helper_rpc_request(req, tok, st, comp, ab, d, None)
        };

    let dir = tempdir().unwrap();
    let abort = AbortSwitch::new();
    let backend = Arc::new(CovMockBackend::new());
    let computer = Arc::new(ComputerService::new(backend, abort.clone()));
    let state = Arc::new(Mutex::new(HelperRuntimeState::new()));

    // Start with default abort_on_mouse_takeover = false.
    macos_objc::ensure_escape_listener(&abort);
    macos_objc::sync_mouse_takeover_policy(false);
    assert!(!macos_objc::mouse_takeover_policy_enabled());
    assert!(!macos_objc::is_foreground_mouse_takeover_armed());

    // Runtime edit of automation.json while Helper is already running -> abort.poll hot-syncs!
    let mut cfg = AutomationConfig::default();
    cfg.computer_use.abort_on_mouse_takeover = true;
    cfg.computer_use.settle_ms = 0;
    cfg.save(dir.path()).unwrap();

    let poll_resp = dispatch_helper_rpc_for_test(
        "tok",
        &json!({ "token": "tok", "method": "abort.poll", "params": {} }),
        &state,
        &computer,
        &abort,
        dir.path(),
    );
    assert!(poll_resp.ok);
    assert_eq!(
        poll_resp.result.as_ref().unwrap()["abort_on_mouse_takeover"],
        true
    );
    assert!(macos_objc::mouse_takeover_policy_enabled());

    // Execute a foreground control action via running Helper RPC -> arms inter-action window!
    let act1 = dispatch_helper_rpc_for_test(
        "tok",
        &json!({
            "token": "tok",
            "method": "cua.execute",
            "params": { "op": "mouse_move", "args": { "x": 100.0, "y": 100.0 }, "config": cfg }
        }),
        &state,
        &computer,
        &abort,
        dir.path(),
    );
    assert!(act1.ok, "first action should succeed: {:?}", act1.error);
    // Window stays armed between consecutive loop actions!
    assert!(macos_objc::is_foreground_mouse_takeover_armed());

    // Simulate external unmarked physical mouse moves between Action 1 and Action 2.
    unsafe {
        for x in [120.0, 210.0, 320.0] {
            let phys = CGEventCreateMouseEvent(
                std::ptr::null_mut(),
                K_CG_EVENT_MOUSE_MOVED,
                CGPoint { x, y: 150.0 },
                0,
            );
            macos_objc::invoke_escape_tap_for_test(K_CG_EVENT_MOUSE_MOVED, phys);
            CFRelease(phys.cast());
        }
    }
    assert!(
        abort.is_aborted(),
        "sustained unmarked mouse move must trigger abort"
    );

    // Subsequent action in loop is immediately rejected with ABORTED.
    let act2 = dispatch_helper_rpc_for_test(
        "tok",
        &json!({
            "token": "tok",
            "method": "cua.execute",
            "params": { "op": "mouse_move", "args": { "x": 150.0, "y": 150.0 }, "config": cfg }
        }),
        &state,
        &computer,
        &abort,
        dir.path(),
    );
    assert!(!act2.ok);
    let decoded =
        crate::computer::helper_protocol::decode_helper_error(&act2.error.unwrap_or_default());
    assert_eq!(decoded.error_code(), "ABORTED");

    // Reset + disable policy at runtime -> immediately disarms without restarting Helper.
    let _ = dispatch_helper_rpc_for_test(
        "tok",
        &json!({ "token": "tok", "method": "abort.reset", "params": {} }),
        &state,
        &computer,
        &abort,
        dir.path(),
    );
    cfg.computer_use.abort_on_mouse_takeover = false;
    cfg.save(dir.path()).unwrap();
    let poll_off = dispatch_helper_rpc_for_test(
        "tok",
        &json!({ "token": "tok", "method": "abort.poll", "params": {} }),
        &state,
        &computer,
        &abort,
        dir.path(),
    );
    assert_eq!(
        poll_off.result.as_ref().unwrap()["abort_on_mouse_takeover"],
        false
    );
    assert!(!macos_objc::mouse_takeover_policy_enabled());
    assert!(!macos_objc::is_foreground_mouse_takeover_armed());
}

#[tokio::test]
async fn d1_d4_d5_edge_branches_cover_parent_oopif_fallback_crash_events_and_error_classifiers() {
    use crate::config::AutomationError;

    // Error classifiers for OWNERSHIP_CONFLICT and TARGET_CRASHED
    let oc = AutomationError::BrowserCdp("ownership_conflict: tab 1 claimed".into());
    assert_eq!(oc.error_code(), "OWNERSHIP_CONFLICT");
    assert_eq!(oc.http_status_code(), 409);
    let tc = AutomationError::BrowserCdp("renderer crashed unexpectedly".into());
    assert_eq!(tc.error_code(), "TARGET_CRASHED");
    assert_eq!(tc.http_status_code(), 502);

    // 1. Target.targetCrashed for OTHER targetId is ignored; matching targetId or Inspector.detached triggers TARGET_CRASHED.
    let ws_url = spawn_ws_cdp_server(|method, sid, params| match method {
        "Target.attachToTarget" => Some(json!({ "sessionId": "sid-main" })),
        "Runtime.evaluate" => {
            let expr = params["expression"].as_str().unwrap_or("");
            if expr == "other_crash" {
                Some(json!({
                    "method": "Target.targetCrashed",
                    "params": { "targetId": "other-tab", "status": "crashed", "errorCode": 11 }
                }))
            } else if expr == "my_crash_err" {
                Some(json!({ "error": { "code": -32000, "message": "Target crashed" } }))
            } else if expr == "js_throw" {
                Some(json!({ "exceptionDetails": { "text": "Boom" } }))
            } else {
                Some(json!({ "result": { "value": 1 } }))
            }
        }
        "Page.getFrameTree" => Some(json!({
            "frameTree": {
                "frame": { "id": "R0" },
                "childFrames": [{
                    "frame": { "id": "P1" },
                    "childFrames": [{ "frame": { "id": "C2" }, "childFrames": [] }]
                }]
            }
        })),
        "DOM.getFrameOwner" => {
            let fid = params["frameId"].as_str().unwrap_or("");
            if fid == "P1" && sid == Some("sid-main") {
                Some(json!({ "backendNodeId": 701 }))
            } else if fid == "C2" && sid == Some("sid-main") {
                // Force parent-OOPIF attach fallback!
                Some(json!({ "error": { "code": -32000, "message": "not in main session" } }))
            } else if fid == "C2" && sid == Some("sid-P1") {
                Some(json!({ "backendNodeId": 702 }))
            } else {
                Some(json!({ "error": { "code": -32000, "message": "missing owner" } }))
            }
        }
        "DOM.resolveNode" => {
            let bid = params["backendNodeId"].as_i64().unwrap_or(0);
            Some(json!({ "object": { "objectId": format!("o-{bid}") } }))
        }
        "Runtime.callFunctionOn" => {
            let oid = params["objectId"].as_str().unwrap_or("");
            if oid == "o-701" {
                Some(json!({ "result": { "value": { "oopif_x": 15.0, "oopif_y": 25.0, "oopif_w": 300.0, "oopif_h": 300.0 } } }))
            } else {
                Some(json!({ "result": { "value": { "oopif_x": 5.0, "oopif_y": 10.0, "oopif_w": 100.0, "oopif_h": 100.0 } } }))
            }
        }
        "Target.detachFromTarget" => Some(json!({})),
        "DOMSnapshot.captureSnapshot" => Some(json!({ "strings": [], "documents": [] })),
        "Accessibility.getFullAXTree" => {
            Some(json!({ "error": { "code": -32000, "message": "Message too long" } }))
        }
        _ => Some(json!({})),
    })
    .await;

    // Parent-OOPIF fallback + root frame offset + missing frame error
    let ws_parent = spawn_ws_cdp_server(|method, sid, params| match method {
        "Target.attachToTarget" => {
            let tid = params["targetId"].as_str().unwrap_or("main");
            Some(json!({ "sessionId": format!("sid-{tid}") }))
        }
        "Target.detachFromTarget" => Some(json!({})),
        "Page.getFrameTree" => Some(json!({
            "frameTree": {
                "frame": { "id": "R0" },
                "childFrames": [{
                    "frame": { "id": "P1" },
                    "childFrames": [{ "frame": { "id": "C2" }, "childFrames": [] }]
                }]
            }
        })),
        "DOM.getFrameOwner" => {
            let fid = params["frameId"].as_str().unwrap_or("");
            if fid == "P1" && sid == Some("sid-tab-p") {
                Some(json!({ "backendNodeId": 701 }))
            } else if fid == "C2" && sid == Some("sid-P1") {
                Some(json!({ "backendNodeId": 702 }))
            } else {
                Some(json!({ "error": { "code": -32000, "message": "not here" } }))
            }
        }
        "DOM.resolveNode" => {
            let bid = params["backendNodeId"].as_i64().unwrap_or(0);
            Some(json!({ "object": { "objectId": format!("o-{bid}") } }))
        }
        "Runtime.callFunctionOn" => {
            let oid = params["objectId"].as_str().unwrap_or("");
            if oid == "o-701" {
                Some(json!({ "result": { "value": { "oopif_x": 15.0, "oopif_y": 25.0 } } }))
            } else {
                Some(json!({ "result": { "value": { "oopif_x": 5.0, "oopif_y": 10.0 } } }))
            }
        }
        "DOMSnapshot.captureSnapshot" => Some(json!({ "strings": [], "documents": [] })),
        "Target.getTargets" => Some(json!({ "targetInfos": [] })),
        _ => Some(json!({})),
    })
    .await;

    let mut sp = CdpSession::connect(&ws_parent).await.unwrap();
    sp.attach_to_target("tab-p").await.unwrap();
    assert_eq!(
        sp.resolve_child_frame_viewport_offset("R0", false)
            .await
            .unwrap(),
        (0.0, 0.0)
    );
    assert_eq!(
        sp.resolve_child_frame_viewport_offset("C2", true)
            .await
            .unwrap(),
        (20.0, 35.0)
    );
    assert!(sp
        .resolve_child_frame_viewport_offset("MISSING", false)
        .await
        .is_err());
    // No OOPIFs -> background click returns Ok(None)
    assert!(sp
        .dispatch_dom_click_in_oopif_at_point(10.0, 10.0, crate::computer::MouseButton::Left, 1)
        .await
        .unwrap()
        .is_none());

    // Crashed error response & eval_js_in_session exception & fetch_ax_tree_with_fallback all-fail
    let mut s = CdpSession::connect(&ws_url).await.unwrap();
    s.attach_to_target("my-tab").await.unwrap();
    assert!(!s.is_target_crashed());
    assert!(s
        .eval_js_in_session(Some("sid-sub"), "js_throw")
        .await
        .is_err());
    assert!(s.fetch_ax_tree_with_fallback(Some("F1"), 8).await.is_err());
    let crash_err = s.eval_js("my_crash_err").await.unwrap_err();
    assert_eq!(crash_err.error_code(), "TARGET_CRASHED");
    assert!(s.is_target_crashed());
    // Subsequent command or drain_events immediately short-circuits with TARGET_CRASHED.
    assert_eq!(
        s.eval_js("1").await.unwrap_err().error_code(),
        "TARGET_CRASHED"
    );
    assert_eq!(
        s.drain_events(Duration::from_millis(5))
            .await
            .unwrap_err()
            .error_code(),
        "TARGET_CRASHED"
    );

    // Event store records Target.targetCrashed (status + code) & Inspector.detached (target_closed).
    let mut s2 = CdpSession::connect(&ws_url).await.unwrap();
    s2.record_cdp_event(
        "Target.targetCrashed",
        &json!({ "status": "crashed", "errorCode": 11 }),
    );
    assert!(s2.is_target_crashed());
    let mut s3 = CdpSession::connect(&ws_url).await.unwrap();
    s3.record_cdp_event("Inspector.detached", &json!({ "reason": "target_closed" }));
    assert!(s3.is_target_crashed());
}

#[test]
fn d8_and_d10_launcher_and_minimized_helpers_cover_remaining_branches() {
    use crate::ax::AxRect;
    use crate::browser::extension_launcher::{
        probe_binary_in_minimal_env, resolve_verified_host_launcher_binary,
    };
    use crate::computer::macos_capture::{
        build_minimized_window_summary, collect_offscreen_candidate_pids,
        fallback_minimized_candidates, filter_offscreen_window_candidates,
    };

    // D8: unquoted launcher script, asdf/rtx shim paths, non-existent probe, and non-executable refusal
    assert_eq!(
        extract_launcher_target_binary(
            "#!/bin/sh\nexec /usr/local/bin/bifrost remote browser-host\n"
        ),
        Some(std::path::PathBuf::from("/usr/local/bin/bifrost"))
    );
    assert!(is_shim_binary_path(std::path::Path::new(
        "/a/rtx/shims/bifrost"
    )));
    assert!(is_shim_binary_path(std::path::Path::new(
        "/a/anyenv/shims/bifrost"
    )));
    assert!(!probe_binary_in_minimal_env(std::path::Path::new(
        "/definitely/missing/bifrost-bin"
    )));

    // Exercise default_real_binary_fallbacks via resolve_verified_host_launcher_binary on a shim path.
    let dir = tempdir().unwrap();
    let fake_mise_shim = dir
        .path()
        .join("mise")
        .join("shims")
        .join("nonexistent-bifrost-xyz");
    let _ = resolve_verified_host_launcher_binary(&fake_mise_shim, None);
    let fake_asdf_shim = dir
        .path()
        .join("asdf")
        .join("shims")
        .join("nonexistent-bifrost-xyz");
    let _ = resolve_verified_host_launcher_binary(&fake_asdf_shim, None);
    let fake_rtx_shim = dir
        .path()
        .join("rtx")
        .join("shims")
        .join("nonexistent-bifrost-xyz");
    let _ = resolve_verified_host_launcher_binary(&fake_rtx_shim, None);

    // Non-executable binary refuses to overwrite an existing working launcher script.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let good = dir.path().join("good-bifrost");
        std::fs::write(&good, "#!/bin/sh\necho \"bifrost 0.0.229\"\nexit 0\n").unwrap();
        std::fs::set_permissions(&good, std::fs::Permissions::from_mode(0o755)).unwrap();
        let non_exec = dir.path().join("non-exec-bifrost");
        std::fs::write(&non_exec, "not executable").unwrap();
        let existing_script = format!(
            "#!/bin/sh\nexec \"{}\" remote browser-host\n",
            good.display()
        );
        let err = resolve_verified_host_launcher_binary_with_fallbacks(
            &non_exec,
            Some(&existing_script),
            &[],
        )
        .unwrap_err();
        assert!(err.to_string().contains("non-executable"));
    }

    // D10: pure minimized-window filter / pid collection / summary building helpers
    let w_on = mk_win(
        1,
        "Notes",
        Some("com.apple.Notes"),
        10,
        "On",
        0.0,
        0.0,
        400.0,
        300.0,
        None,
    );
    let w_off_empty_title = mk_win(
        2,
        "TextEdit",
        Some("com.apple.TextEdit"),
        20,
        "",
        10.0,
        20.0,
        500.0,
        400.0,
        None,
    );
    let w_off_titled = mk_win(
        3,
        "TextEdit",
        Some("com.apple.TextEdit"),
        20,
        "Draft.rtf",
        10.0,
        20.0,
        500.0,
        400.0,
        None,
    );
    let w_self = mk_win(4, "Self", None, 999, "Me", 0.0, 0.0, 100.0, 100.0, None);
    let on_ids: std::collections::HashSet<u64> = [1].into_iter().collect();

    let off = filter_offscreen_window_candidates(
        vec![
            w_on,
            w_off_empty_title.clone(),
            w_off_titled.clone(),
            w_self,
        ],
        &on_ids,
        999,
    );
    assert_eq!(off.len(), 2);
    let fb = fallback_minimized_candidates(off.clone());
    assert_eq!(fb.len(), 1);
    assert_eq!(fb[0].id, 3);
    let pids = collect_offscreen_candidate_pids(&off);
    assert_eq!(pids.len(), 1);
    assert_eq!(pids[0].0, 20);

    let off_map: std::collections::HashMap<u64, WindowSummary> =
        off.into_iter().map(|w| (w.id, w)).collect();
    let merged_cg = build_minimized_window_summary(
        2,
        &off_map,
        "Recovered AX Title".into(),
        None,
        "TextEdit",
        Some("com.apple.TextEdit"),
        20,
    );
    assert_eq!(merged_cg.title, "Recovered AX Title");
    assert_eq!(merged_cg.minimized, Some(true));

    let synthetic_ax = build_minimized_window_summary(
        99,
        &off_map,
        "AX Only".into(),
        Some(AxRect {
            x: 5.0,
            y: 6.0,
            width: 320.0,
            height: 240.0,
        }),
        "TextEdit",
        Some("com.apple.TextEdit"),
        20,
    );
    assert_eq!(synthetic_ax.id, 99);
    assert_eq!(synthetic_ax.width, 320.0);
    assert_eq!(synthetic_ax.minimized, Some(true));
}

#[tokio::test]
async fn d1_d4_d5_remaining_cdp_oopif_and_extension_crash_paths() {
    use crate::browser::cdp::CdpSession;
    use crate::browser::cdp_actions::is_oversized_ax_error;
    use crate::browser::cdp_ax::{collect_frame_parent_map, parse_cdp_ax_nodes};
    use crate::browser::cdp_extra::ResolvedElementRef;
    use crate::computer::MouseButton;
    use crate::config::AutomationError;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // D4: all oversized AX error matchers
    assert!(is_oversized_ax_error(&AutomationError::BrowserCdp(
        "Message too long".into()
    )));
    assert!(is_oversized_ax_error(&AutomationError::BrowserCdp(
        "Space limit exceeded".into()
    )));
    assert!(is_oversized_ax_error(&AutomationError::BrowserCdp(
        "frame too large".into()
    )));
    assert!(is_oversized_ax_error(&AutomationError::BrowserCdp(
        "payload TOO LARGE".into()
    )));
    assert!(!is_oversized_ax_error(&AutomationError::BrowserCdp(
        "unrelated error".into()
    )));

    // D11/AX: collect_frame_parent_map missing frameTree & leaf without childFrames, plus password ancestor non-match
    assert_eq!(
        collect_frame_parent_map(&json!({})),
        (None, Default::default())
    );
    let (r_id, p_map) = collect_frame_parent_map(&json!({
        "frameTree": { "frame": { "id": "ROOT" } }
    }));
    assert_eq!(r_id.as_deref(), Some("ROOT"));
    assert!(p_map.is_empty());
    let ax_nodes = parse_cdp_ax_nodes(
        &[
            json!({
                "nodeId": "1",
                "role": { "value": "generic" },
                "childIds": ["2", "4"]
            }),
            json!({
                "nodeId": "2",
                "role": { "value": "textbox" },
                "properties": [{ "name": "inputType", "value": { "value": "password" } }],
                "value": { "value": "secret" },
                "childIds": ["3"]
            }),
            json!({
                "nodeId": "3",
                "role": { "value": "StaticText" },
                "name": { "value": "••••••" }
            }),
            json!({
                "nodeId": "4",
                "role": { "value": "generic" },
                "childIds": ["5"]
            }),
            json!({
                "nodeId": "5",
                "role": { "value": "StaticText" },
                "name": { "value": "visible text" }
            }),
        ],
        None,
        20,
        1,
    );
    assert!(ax_nodes
        .iter()
        .any(|n| n.value.as_deref() == Some("[REDACTED]")));
    assert!(ax_nodes
        .iter()
        .any(|n| n.name.as_deref() == Some("visible text")));

    // D1/D4/D5 WebSocket paths:
    // - fetch_ax_tree_with_fallback with depth=2 skipping fallback>=2 and succeeding at depth=1
    // - resolve_child_frame_viewport_offset with oopif: prefix, existing oopif_sessions key, parent in oopif_sessions, and failed parent attach
    // - discover_oopif_sessions_recursive with pre-existing frontier, attach error, missing sessionId
    // - dispatch_dom_click_in_oopif_at_point filtering negative/out-of-bounds/zero-dims/probe-error OOPIFs
    // - collect_oopif_ax_elements falling back from DOMSnapshot error to DOM.getBoxModel + handling attach error / missing sessionId
    // - try_dom_click_element for hidden tab with non-oopif child frame_id
    // - record_if_event ignoring Target.targetCrashed for other targetId, then failing fast on matching targetId
    // - Runtime.evaluate interrupted by Page.javascriptDialogOpening
    // - drain_events receiving Inspector.targetCrashed over WS
    let probe_err_count = Arc::new(AtomicUsize::new(0));
    let probe_err_c = Arc::clone(&probe_err_count);

    let ws_url = spawn_ws_cdp_server(move |method, sid, params| match method {
        "Target.attachToTarget" => {
            let tid = params["targetId"].as_str().unwrap_or("");
            match tid {
                "tab-main" => Some(json!({ "sessionId": "sid-main" })),
                "O1" => Some(json!({ "sessionId": "sid-O1" })),
                "O_ZERO" => Some(json!({ "sessionId": "sid-OZERO" })),
                "O_ERR_PROBE" => Some(json!({ "sessionId": "sid-OERR" })),
                "O_ATTACH_ERR" | "P_FAIL" => {
                    Some(json!({ "error": { "code": -32000, "message": "cannot attach" } }))
                }
                "O_NO_SID" => Some(json!({})),
                _ => Some(json!({ "sessionId": format!("sid-{tid}") })),
            }
        }
        "Target.detachFromTarget" => Some(json!({})),
        "Target.getTargets" => Some(json!({
            "targetInfos": [
                { "targetId": "O1", "type": "iframe", "url": "https://a.test/" },
                { "targetId": "O_ZERO", "type": "iframe", "url": "https://z.test/" },
                { "targetId": "O_ERR_PROBE", "type": "iframe", "url": "https://e.test/" },
                { "targetId": "O_ATTACH_ERR", "type": "iframe", "url": "https://x.test/" },
                { "targetId": "O_NO_SID", "type": "iframe", "url": "https://y.test/" }
            ]
        })),
        "Page.getFrameTree" => Some(json!({
            "frameTree": {
                "frame": { "id": "R0" },
                "childFrames": [
                    {
                        "frame": { "id": "O1" },
                        "childFrames": [{ "frame": { "id": "CHILD_OF_O1" }, "childFrames": [] }]
                    },
                    {
                        "frame": { "id": "P_FAIL" },
                        "childFrames": [{ "frame": { "id": "CHILD_OF_FAIL" }, "childFrames": [] }]
                    },
                    {
                        "frame": { "id": "LOCAL_CHILD" },
                        "childFrames": []
                    }
                ]
            }
        })),
        "DOM.getFrameOwner" => {
            let fid = params["frameId"].as_str().unwrap_or("");
            match (sid, fid) {
                (Some("sid-main"), "O1") => Some(json!({ "backendNodeId": 101 })),
                (Some("sid-main"), "O_ZERO") => Some(json!({ "backendNodeId": 102 })),
                (Some("sid-main"), "O_ERR_PROBE") => Some(json!({ "backendNodeId": 103 })),
                (Some("sid-main"), "O_ATTACH_ERR") => Some(json!({ "backendNodeId": 104 })),
                (Some("sid-main"), "O_NO_SID") => Some(json!({ "backendNodeId": 105 })),
                (Some("sid-main"), "P_FAIL") => Some(json!({ "backendNodeId": 106 })),
                (Some("sid-main"), "LOCAL_CHILD") => Some(json!({ "backendNodeId": 107 })),
                (Some("sid-O1"), "CHILD_OF_O1") => Some(json!({ "backendNodeId": 201 })),
                _ => Some(json!({ "error": { "code": -32000, "message": "not in session" } })),
            }
        }
        "DOM.resolveNode" => {
            let bid = params["backendNodeId"].as_i64().unwrap_or(0);
            Some(json!({ "object": { "objectId": format!("obj-{bid}") } }))
        }
        "Runtime.callFunctionOn" => {
            let oid = params["objectId"].as_str().unwrap_or("");
            match oid {
                "obj-101" => Some(json!({ "result": { "value": { "oopif_x": 100.0, "oopif_y": 200.0, "oopif_w": 150.0, "oopif_h": 150.0 } } })),
                "obj-102" => Some(json!({ "result": { "value": { "oopif_x": 50.0, "oopif_y": 50.0, "oopif_w": 0.0, "oopif_h": 0.0 } } })),
                "obj-103" => Some(json!({ "result": { "value": { "oopif_x": 100.0, "oopif_y": 200.0, "oopif_w": 80.0, "oopif_h": 80.0 } } })),
                "obj-104" | "obj-105" => Some(json!({ "result": { "value": { "oopif_x": 10.0, "oopif_y": 10.0, "oopif_w": 50.0, "oopif_h": 50.0 } } })),
                "obj-106" => Some(json!({ "result": { "value": { "oopif_x": 30.0, "oopif_y": 40.0, "oopif_w": 100.0, "oopif_h": 100.0 } } })),
                "obj-107" => Some(json!({ "result": { "value": { "oopif_x": 20.0, "oopif_y": 30.0, "oopif_w": 200.0, "oopif_h": 200.0 } } })),
                "obj-201" => Some(json!({ "result": { "value": { "oopif_x": 12.0, "oopif_y": 18.0, "oopif_w": 60.0, "oopif_h": 60.0 } } })),
                "obj-900" => Some(json!({ "result": { "value": { "ok": true, "found": true, "cx": 40.0, "cy": 50.0, "reached_top": true } } })),
                _ => Some(json!({ "result": { "value": { "ok": true } } })),
            }
        }
        "Accessibility.getFullAXTree" => {
            let depth = params["depth"].as_u64().unwrap_or(8);
            if sid == Some("sid-main") && depth >= 2 {
                Some(json!({ "error": { "code": -32000, "message": "Space limit exceeded" } }))
            } else {
                Some(json!({
                    "nodes": [
                        {
                            "nodeId": "1",
                            "backendDOMNodeId": 501,
                            "role": { "value": "button" },
                            "name": { "value": "Go" }
                        },
                        {
                            "nodeId": "2",
                            "backendDOMNodeId": 502,
                            "role": { "value": "button" },
                            "name": { "value": "ErrBox" }
                        },
                        {
                            "nodeId": "3",
                            "role": { "value": "button" },
                            "name": { "value": "NoBackend" }
                        }
                    ]
                }))
            }
        }
        "DOMSnapshot.captureSnapshot" => {
            Some(json!({ "error": { "code": -32000, "message": "snapshot unsupported" } }))
        }
        "DOM.getBoxModel" => {
            let bid = params["backendNodeId"].as_i64().unwrap_or(0);
            if bid == 502 {
                Some(json!({ "error": { "code": -32000, "message": "no box" } }))
            } else {
                Some(json!({ "model": { "border": [5.0, 6.0, 45.0, 6.0, 45.0, 26.0, 5.0, 26.0] } }))
            }
        }
        "Runtime.evaluate" => {
            let expr = params["expression"].as_str().unwrap_or("");
            if sid == Some("sid-OERR") {
                probe_err_c.fetch_add(1, Ordering::SeqCst);
                return Some(json!({ "error": { "code": -32000, "message": "transient probe err" } }));
            }
            if sid == Some("sid-OZERO") {
                return Some(json!({ "result": { "value": { "found": false } } }));
            }
            if sid == Some("sid-O1") && expr.contains("elementFromPoint") {
                return Some(json!({ "result": { "value": { "found": true, "tag": "button" } } }));
            }
            if expr.contains("document.visibilityState") {
                return Some(json!({ "result": { "value": true } }));
            }
            Some(json!({ "result": { "value": true } }))
        }
        _ => Some(json!({})),
    })
    .await;

    let mut sess = CdpSession::connect(&ws_url).await.unwrap();
    sess.attach_to_target("tab-main").await.unwrap();

    // fetch_ax_tree_with_fallback with depth=2 hits `fallback_depth >= depth` skip and succeeds at depth=1
    let ax = sess.fetch_ax_tree_with_fallback(None, 2).await.unwrap();
    assert!(ax["nodes"].is_array());

    // collect_oopif_ax_elements exercises DOMSnapshot error -> DOM.getBoxModel fallback, missing backend_id, box error, attach error, missing sid
    let stitched = sess
        .collect_oopif_ax_elements(&Default::default(), 4, 20, 1, true, false)
        .await
        .unwrap();
    let go = stitched
        .iter()
        .find(|e| e.name.as_deref() == Some("Go"))
        .unwrap();
    let b = go.bounds.as_ref().unwrap();
    assert!((b.x - 105.0).abs() < 0.01 && (b.y - 206.0).abs() < 0.01);

    // resolve_child_frame_viewport_offset with "oopif:" prefix, existing oopif key, child of existing oopif, and failed parent attach
    assert_eq!(
        sess.resolve_child_frame_viewport_offset("oopif:O1", false)
            .await
            .unwrap(),
        (100.0, 200.0)
    );
    assert_eq!(
        sess.resolve_child_frame_viewport_offset("O1", false)
            .await
            .unwrap(),
        (100.0, 200.0)
    );
    assert_eq!(
        sess.resolve_child_frame_viewport_offset("CHILD_OF_O1", false)
            .await
            .unwrap(),
        (112.0, 218.0)
    );
    assert!(sess
        .resolve_child_frame_viewport_offset("CHILD_OF_FAIL", false)
        .await
        .is_err());

    // dispatch_dom_click_in_oopif_at_point:
    // At (120, 220): O_ERR_PROBE (smaller area 80x80) errors non-fatally, O1 (150x150) matches, O_ZERO (zero dims) is tried last if needed.
    let hit = sess
        .dispatch_dom_click_in_oopif_at_point(120.0, 220.0, MouseButton::Left, 1)
        .await
        .unwrap();
    assert_eq!(hit.as_ref().and_then(|v| v["found"].as_bool()), Some(true));
    assert!(probe_err_count.load(Ordering::SeqCst) >= 1);
    // Point outside O_ERR_PROBE and O1 dims, negative for O1/O_ERR_PROBE, hits O_ZERO (zero dims -> found:false) -> None
    let miss = sess
        .dispatch_dom_click_in_oopif_at_point(60.0, 60.0, MouseButton::Left, 1)
        .await
        .unwrap();
    assert!(miss.is_none());
    // Point beyond O1/O_ERR_PROBE width/height (lx > width)
    let miss2 = sess
        .dispatch_dom_click_in_oopif_at_point(400.0, 400.0, MouseButton::Left, 1)
        .await
        .unwrap();
    assert!(miss2.is_none());

    // Hidden tab element click with non-oopif child frame_id hits try_dom_click_element child frame offset path
    let target_ref = ResolvedElementRef {
        backend_node_id: 900,
        frame_id: Some("LOCAL_CHILD".into()),
    };
    let dispatch = sess
        .click_target(
            Some(&target_ref),
            None,
            60.0,
            80.0,
            MouseButton::Left,
            1,
            true,
        )
        .await
        .unwrap();
    assert_eq!(dispatch, "dom_force");

    // WS server pushing asynchronous events: Target.targetCrashed (other target ignored), Page.javascriptDialogOpening during Runtime.evaluate, and Inspector.targetCrashed during drain_events
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        while let Some(Ok(msg)) = ws.next().await {
            let tokio_tungstenite::tungstenite::Message::Text(txt) = msg else {
                continue;
            };
            let req: Value = serde_json::from_str(&txt).unwrap();
            let id = req["id"].as_u64().unwrap_or(0);
            let method = req["method"].as_str().unwrap_or("");
            if method == "Target.attachToTarget" {
                let _ = ws
                    .send(tokio_tungstenite::tungstenite::Message::Text(
                        json!({ "id": id, "result": { "sessionId": "sid-ev" } })
                            .to_string()
                            .into(),
                    ))
                    .await;
            } else if method == "Runtime.evaluate" {
                let expr = req["params"]["expression"].as_str().unwrap_or("");
                if expr == "dialog" {
                    let _ = ws
                        .send(tokio_tungstenite::tungstenite::Message::Text(
                            json!({
                                "method": "Page.javascriptDialogOpening",
                                "sessionId": "sid-ev",
                                "params": { "type": "alert", "message": "hi" }
                            })
                            .to_string()
                            .into(),
                        ))
                        .await;
                } else {
                    // Send other-target crash event (must be ignored), then normal reply, then own Inspector.targetCrashed for drain_events
                    let _ = ws
                        .send(tokio_tungstenite::tungstenite::Message::Text(
                            json!({
                                "method": "Target.targetCrashed",
                                "params": { "targetId": "someone-else", "status": "crashed" }
                            })
                            .to_string()
                            .into(),
                        ))
                        .await;
                    let _ = ws
                        .send(tokio_tungstenite::tungstenite::Message::Text(
                            json!({ "id": id, "result": { "result": { "value": 42 } } })
                                .to_string()
                                .into(),
                        ))
                        .await;
                    let _ = ws
                        .send(tokio_tungstenite::tungstenite::Message::Text(
                            json!({
                                "method": "Inspector.targetCrashed",
                                "sessionId": "sid-ev",
                                "params": {}
                            })
                            .to_string()
                            .into(),
                        ))
                        .await;
                }
            } else {
                let _ = ws
                    .send(tokio_tungstenite::tungstenite::Message::Text(
                        json!({ "id": id, "result": {} }).to_string().into(),
                    ))
                    .await;
            }
        }
    });

    let mut ev_sess = CdpSession::connect(&format!("ws://{addr}")).await.unwrap();
    ev_sess.attach_to_target("our-tab").await.unwrap();
    let dlg_err = ev_sess.eval_js("dialog").await.unwrap_err();
    assert!(dlg_err.to_string().contains("JavaScript dialog opened"));
    assert_eq!(ev_sess.eval_js("ok").await.unwrap(), json!(42));
    assert!(!ev_sess.is_target_crashed());
    let drain_err = ev_sess
        .drain_events(Duration::from_millis(500))
        .await
        .unwrap_err();
    assert_eq!(drain_err.error_code(), "TARGET_CRASHED");

    // cdp_events status-only and code-only reason formatting
    ev_sess.record_cdp_event("Target.targetCrashed", &json!({ "status": "oom" }));
    ev_sess.record_cdp_event("Target.targetCrashed", &json!({ "errorCode": 9 }));

    // Extension transport: drain_events with Inspector.targetCrashed & send_raw_once returning "Target crashed"
    #[cfg(unix)]
    {
        use crate::browser::extension::BridgeProtocolMode;
        use crate::browser::extension_host::run_browser_host_with_io;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = tempdir().unwrap();
        let (in_r, in_w) = os_pipe_pair();
        let (out_r, out_w) = os_pipe_pair();
        let data_dir_c = dir.path().to_path_buf();
        let host_handle = tokio::spawn(async move {
            let _ = run_browser_host_with_io(
                &data_dir_c,
                BridgeProtocolMode::Bifrost,
                in_r,
                out_w,
                Duration::from_secs(5),
            )
            .await;
        });
        let mut ext_in = tokio::fs::File::from_std(in_w);
        let mut ext_out = tokio::fs::File::from_std(out_r);
        let ext_task = tokio::spawn(async move {
            let mut len_buf = [0u8; 4];
            while ext_out.read_exact(&mut len_buf).await.is_ok() {
                let len = u32::from_le_bytes(len_buf) as usize;
                let mut body = vec![0u8; len];
                if ext_out.read_exact(&mut body).await.is_err() {
                    break;
                }
                let req: Value = serde_json::from_slice(&body).unwrap();
                let id = req["id"].as_str().unwrap_or("").to_string();
                let op = req["method"].as_str().unwrap_or("");
                let reply = if op == "executeCdp" && req["params"]["method"] == "Runtime.evaluate" {
                    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": "Target crashed in extension" } })
                } else {
                    json!({ "jsonrpc": "2.0", "id": id, "result": { "ok": true } })
                };
                let bytes = serde_json::to_vec(&reply).unwrap();
                let _ = ext_in.write_all(&(bytes.len() as u32).to_le_bytes()).await;
                let _ = ext_in.write_all(&bytes).await;
                // Also emit an Inspector.targetCrashed native event right after attach for tab 88
                if op == "attach" && req["params"]["tabId"] == 88 {
                    let ev = json!({
                        "event": "cdpEvent",
                        "tabId": 88,
                        "method": "Inspector.targetCrashed",
                        "params": {}
                    });
                    let eb = serde_json::to_vec(&ev).unwrap();
                    let _ = ext_in.write_all(&(eb.len() as u32).to_le_bytes()).await;
                    let _ = ext_in.write_all(&eb).await;
                }
                let _ = ext_in.flush().await;
            }
        });

        let mut client_opt = None;
        for _ in 0..40 {
            if let Some(c) = crate::browser::extension::ExtensionBridgeClient::load_from(dir.path())
            {
                if c.ping().await {
                    client_opt = Some(c);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let client = client_opt.expect("bridge ready");

        // 1) Extension executeCdp error containing "Target crashed" -> TARGET_CRASHED
        let mut ext_sess = CdpSession::from_extension_bridge(client.clone(), 77);
        let err = ext_sess.eval_js("1+1").await.unwrap_err();
        assert_eq!(err.error_code(), "TARGET_CRASHED");

        // 2) Extension drain_events seeing Inspector.targetCrashed -> TARGET_CRASHED
        let _ = client.call("attach", json!({ "tabId": 88 })).await;
        tokio::time::sleep(Duration::from_millis(40)).await;
        let mut ext_sess2 = CdpSession::from_extension_bridge(client, 88);
        let err2 = ext_sess2
            .drain_events(Duration::from_millis(50))
            .await
            .unwrap_err();
        assert_eq!(err2.error_code(), "TARGET_CRASHED");

        ext_task.abort();
        host_handle.abort();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn d12_codex_compat_finalize_preserves_other_session_tabs_and_release_paths() {
    use crate::browser::extension::{BridgeProtocolMode, ExtensionBridgeClient};
    use crate::browser::extension_host::run_browser_host_with_io;
    use crate::browser::BrowserService;
    use crate::config::AutomationConfig;
    use crate::AutomationScope;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let dir = tempdir().unwrap();
    let (in_r, in_w) = os_pipe_pair();
    let (out_r, out_w) = os_pipe_pair();
    let data_dir_c = dir.path().to_path_buf();
    let host_handle = tokio::spawn(async move {
        let _ = run_browser_host_with_io(
            &data_dir_c,
            BridgeProtocolMode::CodexCompat,
            in_r,
            out_w,
            Duration::from_secs(5),
        )
        .await;
    });

    let seen_finalize_keep = Arc::new(parking_lot::Mutex::new(Vec::<Value>::new()));
    let seen_keep_c = Arc::clone(&seen_finalize_keep);

    let mut ext_in = tokio::fs::File::from_std(in_w);
    let mut ext_out = tokio::fs::File::from_std(out_r);
    let ext_task = tokio::spawn(async move {
        let mut len_buf = [0u8; 4];
        while ext_out.read_exact(&mut len_buf).await.is_ok() {
            let len = u32::from_le_bytes(len_buf) as usize;
            let mut body = vec![0u8; len];
            if ext_out.read_exact(&mut body).await.is_err() {
                break;
            }
            let req: Value = serde_json::from_slice(&body).unwrap();
            let id = req["id"].as_str().unwrap_or("").to_string();
            let op = req["method"].as_str().unwrap_or("");
            let params = &req["params"];
            let reply = match op {
                "createTab" => json!({ "jsonrpc": "2.0", "id": id, "result": { "tabId": "42" } }),
                "listTabs" | "getUserTabs" | "getTabs" => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "tabs": [{ "id": 42, "tabId": 42, "url": "https://example.com", "title": "Ex" }] }
                }),
                "finalizeTabs" => {
                    if let Some(arr) = params.get("keep").and_then(Value::as_array) {
                        *seen_keep_c.lock() = arr.clone();
                    }
                    json!({ "jsonrpc": "2.0", "id": id, "result": { "ok": true } })
                }
                _ => json!({ "jsonrpc": "2.0", "id": id, "result": { "ok": true } }),
            };
            let bytes = serde_json::to_vec(&reply).unwrap();
            let _ = ext_in.write_all(&(bytes.len() as u32).to_le_bytes()).await;
            let _ = ext_in.write_all(&bytes).await;
            let _ = ext_in.flush().await;
        }
    });

    let mut client_opt = None;
    for _ in 0..40 {
        if let Some(c) = ExtensionBridgeClient::load_from(dir.path()) {
            if c.ping().await {
                client_opt = Some(c);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let client = client_opt.expect("codex compat bridge ready");

    // releaseTab on unleased tab returns released=false
    let unrel = client
        .call(
            "releaseTab",
            json!({ "tabId": 999, "callerSessionId": "sess-a" }),
        )
        .await
        .unwrap();
    assert_eq!(unrel["released"], false);

    // createTab returning string tabId "42" is tracked under sess-a
    let _ = client
        .call(
            "createTab",
            json!({ "url": "https://example.com", "callerSessionId": "sess-a" }),
        )
        .await
        .unwrap();

    // sess-b finalizeTabs with empty keep preserves sess-a's tab 42 in keep!
    let _ = client
        .call(
            "finalizeTabs",
            json!({ "keep": [], "callerSessionId": "sess-b" }),
        )
        .await
        .unwrap();
    let kept = seen_finalize_keep.lock().clone();
    assert!(kept.iter().any(|e| e["tabId"] == 42));

    // BrowserUseService in CodexCompat mode: non-numeric tab_id on claim_tab -> InvalidArgument,
    // and cross-session release_tab -> OWNERSHIP_CONFLICT
    let svc = BrowserService::new(crate::policy::AbortSwitch::new());
    let mut cfg = AutomationConfig::default();
    cfg.browser_use.enabled = true;
    let err_non_num = svc
        .execute_command(
            "claim_tab",
            &json!({ "tab_id": "abc", "endpoint": "extension://active", "_session_id": "sess-a" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            Some(9900),
        )
        .await
        .unwrap_err();
    assert_eq!(err_non_num.error_code(), "TAB_NOT_FOUND");

    // Cross-session release_tab via extension bridge propagates OWNERSHIP_CONFLICT
    let err_rel = svc
        .execute_command(
            "release_tab",
            &json!({ "tab_id": "42", "endpoint": "extension://active", "_session_id": "sess-b" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            Some(9900),
        )
        .await
        .unwrap_err();
    assert_eq!(err_rel.error_code(), "OWNERSHIP_CONFLICT");

    // Claim tab 42 locally under sess-a, then sess-b release_tab hits local OWNERSHIP_CONFLICT
    let _ = svc
        .execute_command(
            "claim_tab",
            &json!({ "tab_id": "42", "endpoint": "extension://active", "_session_id": "sess-a" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            Some(9900),
        )
        .await
        .unwrap();
    let err_local_rel = svc
        .execute_command(
            "release_tab",
            &json!({ "tab_id": "42", "_session_id": "sess-b" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            Some(9900),
        )
        .await
        .unwrap_err();
    assert_eq!(err_local_rel.error_code(), "OWNERSHIP_CONFLICT");

    ext_task.abort();
    host_handle.abort();
}

#[test]
fn d6_d8_d10_d11_remaining_edge_branches() {
    use crate::browser::extension_launcher::{
        is_shim_binary_path, probe_binary_in_minimal_env, resolve_verified_host_launcher_binary,
        resolve_verified_host_launcher_binary_with_fallbacks,
    };
    use crate::policy::is_private_browser_window_title;
    use crate::rate_limit::ActionRateLimiter;

    // D11 policy empty title
    assert!(!is_private_browser_window_title("   "));

    // D8 nested shim path, anyenv fallback, directory candidate, and failing probe without existing launcher
    assert!(
        crate::browser::extension_launcher::is_cargo_test_harness_binary(std::path::Path::new(
            "/work/target/debug/deps/bifrost_cli-64a7628cd1e03345"
        ))
    );
    assert!(
        crate::browser::extension_launcher::is_cargo_test_harness_binary(std::path::Path::new(
            "/work/target/debug/build/bifrost-cli/8ee26448ae83eaf4/out/bifrost_cli-8ee26448ae83eaf4"
        ))
    );
    assert!(
        !crate::browser::extension_launcher::is_cargo_test_harness_binary(std::path::Path::new(
            "/usr/local/bin/bifrost"
        ))
    );
    assert!(
        !crate::browser::extension_launcher::is_cargo_test_harness_binary(std::path::Path::new(
            "/usr/local/bin/bifrost-8ee26448ae83eaf4"
        ))
    );
    assert!(is_shim_binary_path(std::path::Path::new(
        "/home/u/.mise/nested/shims/bifrost"
    )));
    let dir = tempdir().unwrap();
    let fake_anyenv = dir
        .path()
        .join("anyenv")
        .join("shims")
        .join("nonexistent-bifrost-xyz");
    let _ = resolve_verified_host_launcher_binary(&fake_anyenv, None);

    // Non-executable file fails probe (Command::output Err branch) and directory fails is_executable_file
    let non_exec = dir.path().join("plain-file");
    std::fs::write(&non_exec, "hello").unwrap();
    assert!(!probe_binary_in_minimal_env(&non_exec));
    let sub_dir = dir.path().join("a-dir");
    std::fs::create_dir(&sub_dir).unwrap();
    assert_eq!(
        resolve_verified_host_launcher_binary_with_fallbacks(&sub_dir, None, &[]).unwrap(),
        sub_dir
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let bad = dir.path().join("bad-exit");
        std::fs::write(&bad, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o755)).unwrap();
        let err =
            resolve_verified_host_launcher_binary_with_fallbacks(&bad, None, &[]).unwrap_err();
        assert!(err.to_string().contains("failed minimal-env"));
    }

    // D6/D9 rate_limit: stale lockfile cleanup + unwritable parent + target-is-directory rename fallback
    let rl_dir = dir.path().join("rl");
    let run_dir = rl_dir.join("run");
    std::fs::create_dir_all(&run_dir).unwrap();
    let lock_path = run_dir.join("rate-limit-browser_use.lock");
    std::fs::write(&lock_path, "").unwrap();
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("touch")
            .args(["-t", "202001010000"])
            .arg(&lock_path)
            .status();
    }
    let limiter = ActionRateLimiter::new();
    limiter
        .check_and_record_for("browser_use", 5, Some(&rl_dir))
        .unwrap();

    // Unwritable parent (regular file as data_dir) degrades gracefully without panic
    let blocker_file = dir.path().join("not-a-dir");
    std::fs::write(&blocker_file, "x").unwrap();
    let unwritable = ActionRateLimiter::new();
    unwritable
        .check_and_record_for("browser_use", 5, Some(&blocker_file))
        .unwrap();

    // Target state path is an existing non-empty directory -> exercises rename fallback cleanup
    let dir_state_root = dir.path().join("rl-dir-target");
    let dir_state = dir_state_root
        .join("run")
        .join("rate-limit-browser_use.json");
    std::fs::create_dir_all(dir_state.join("nested")).unwrap();
    let limiter_dir = ActionRateLimiter::new();
    limiter_dir
        .check_and_record_for("browser_use", 5, Some(&dir_state_root))
        .unwrap();

    // D10 macos_window helpers: wait_for_window_unminimize exhaustion + unminimized response field
    #[cfg(target_os = "macos")]
    {
        use crate::ax::AxRect;
        use crate::computer::macos_window::{
            build_window_manage_response, wait_for_window_unminimize, WindowGeometryReconcile,
        };
        let mut sleeps = 0usize;
        let ok = wait_for_window_unminimize(&mut || Some(true), &mut |_| sleeps += 1);
        assert!(!ok);
        assert!(sleeps > 0);
        let resp = build_window_manage_response(
            Some(77),
            123,
            Some("Doc".into()),
            true,
            true,
            Some("unminimize"),
            WindowGeometryReconcile {
                bounds: Some(AxRect {
                    x: 0.0,
                    y: 0.0,
                    width: 100.0,
                    height: 100.0,
                }),
                moved: None,
                resized: None,
                warnings: vec![],
            },
            vec![],
        );
        assert_eq!(resp["window"]["unminimized"], true);
    }
}
