use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

use crate::ax::{AxElement, AxSnapshot};
use crate::browser::discovery::{CdpTargetInfo, DevToolsActivePortInfo};
use crate::browser::BrowserService;
use crate::config::{AutomationConfig, AutomationError, BrowserOriginPolicy};
use crate::policy::{AbortSwitch, AutomationScope};

#[tokio::test]
async fn browser_service_ws_devtools_active_port_policy_launch_and_errors() {
    // 1. Spawn a browser-level WebSocket CDP server (/devtools/browser/...)
    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_port = ws_listener.local_addr().unwrap().port();
    let ws_endpoint = format!("ws://127.0.0.1:{ws_port}/devtools/browser/dev-1");
    let drop_ws = Arc::new(AtomicUsize::new(0));
    let drop_ws_srv = drop_ws.clone();
    let empty_tabs = Arc::new(AtomicUsize::new(0));
    let empty_tabs_srv = empty_tabs.clone();

    tokio::spawn(async move {
        while let Ok((stream, _)) = ws_listener.accept().await {
            let drop_flag = drop_ws_srv.clone();
            let empty_flag = empty_tabs_srv.clone();
            tokio::spawn(async move {
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                while let Some(Ok(Message::Text(txt))) = ws.next().await {
                    let req: Value = serde_json::from_str(&txt).unwrap();
                    let id = req["id"].as_u64().unwrap();
                    let method = req["method"].as_str().unwrap();

                    if drop_flag.load(Ordering::SeqCst) > 0 && method == "Runtime.evaluate" {
                        drop_flag.fetch_sub(1, Ordering::SeqCst);
                        let _ = ws.send(Message::Close(None)).await;
                        break;
                    }

                    let result = match method {
                        "Browser.getVersion" => json!({ "product": "Chrome/132.0" }),
                        "Target.getTargets" => {
                            if empty_flag.load(Ordering::SeqCst) > 0 {
                                json!({ "targetInfos": [] })
                            } else {
                                json!({
                                    "targetInfos": [
                                        { "targetId": "bt-1", "type": "page", "title": "Main", "url": "https://example.com/home" },
                                        { "targetId": "bt-2", "type": "page", "title": "Docs", "url": "https://docs.example.com/ref" }
                                    ]
                                })
                            }
                        }
                        "Target.createTarget" => json!({ "targetId": "bt-3" }),
                        "Target.closeTarget" => json!({ "success": true }),
                        "Target.attachToTarget" => json!({ "sessionId": "flat-sid-1" }),
                        "Accessibility.getFullAXTree" => json!({
                            "nodes": [
                                { "nodeId": "1", "backendDOMNodeId": 55, "role": { "value": "button" }, "name": { "value": "Go" } }
                            ]
                        }),
                        "DOM.getBoxModel" => json!({
                            "model": { "content": [0.0, 0.0, 40.0, 0.0, 40.0, 20.0, 0.0, 20.0] }
                        }),
                        "Page.navigate" => {
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "method": "Page.loadEventFired", "sessionId": "flat-sid-1", "params": {} })
                                        .to_string()
                                        .into(),
                                ))
                                .await;
                            json!({ "frameId": "f-ws" })
                        }
                        "Runtime.evaluate" => json!({ "result": { "value": "ws-ok" } }),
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
    let abort = AbortSwitch::new();
    let service = BrowserService::new(abort.clone());
    *service.active_ports_override.lock() = Some(Vec::new());
    let mut cfg = AutomationConfig::default();
    cfg.browser_use.cdp_endpoint = Some(ws_endpoint.clone());

    // ws:// status, tabs, open_tab, state (disable_diff=true), navigate, click, eval, tab_id/tab_url selection
    let st = service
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
    assert_eq!(st["connected"], true);
    assert_eq!(st["connection_mode"], "devtools_active_port");
    assert_eq!(st["open_tabs"], 2);

    let tabs = service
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
    assert_eq!(tabs["tabs"].as_array().unwrap().len(), 2);

    let opened = service
        .execute_command(
            "open_tab",
            &json!({"url": "https://example.com/new"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(opened["id"], "bt-3");

    let state = service
        .execute_command(
            "state",
            &json!({"tab_id": "bt-1", "disable_diff": true, "include_bounds": false}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(state["is_diff"], false);

    // tab_url match + tab_id/tab_url not found + empty tabs error
    let eval_by_url = service
        .execute_command(
            "eval",
            &json!({"tab_url": "docs.example.com", "expression": "1"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(eval_by_url["tab_id"], "bt-2");
    assert!(service
        .execute_command(
            "eval",
            &json!({"tab_id": "missing-tab", "expression": "1"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .is_err());
    assert!(service
        .execute_command(
            "eval",
            &json!({"tab_url": "no-such-host", "expression": "1"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .is_err());

    empty_tabs.store(1, Ordering::SeqCst);
    assert!(service
        .execute_command(
            "eval",
            &json!({"expression": "1"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None
        )
        .await
        .is_err());
    empty_tabs.store(0, Ordering::SeqCst);

    // Navigate & click over ws:// flattened session
    let nav = service
        .execute_command(
            "navigate",
            &json!({"tab_id": "bt-1", "url": "https://example.com/next"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(nav["result"]["loaded"], true);
    service
        .execute_command(
            "click",
            &json!({"tab_id": "bt-1", "element_index": 1}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();

    // close_tab over ws:// + missing tab_id error
    assert!(service
        .execute_command(
            "close_tab",
            &json!({}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None
        )
        .await
        .is_err());
    service
        .execute_command(
            "close_tab",
            &json!({"tab_id": "bt-1"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();

    // Non-cached session breaking on first call returns Err without retry
    drop_ws.store(1, Ordering::SeqCst);
    assert!(service
        .execute_command(
            "eval",
            &json!({"tab_id": "bt-1", "expression": "1"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .is_err());

    // Cached session breaking AND retry also breaking
    service
        .execute_command(
            "eval",
            &json!({"tab_id": "bt-1", "expression": "1"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    drop_ws.store(2, Ordering::SeqCst);
    assert!(service
        .execute_command(
            "eval",
            &json!({"tab_id": "bt-1", "expression": "1"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .is_err());

    // resolve_backend_node_id & resolve_tab_indices error branches + to_element_index
    assert!(service
        .execute_command(
            "click",
            &json!({"tab_id": "bt-2", "element_index": 1}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .is_err());
    service.tab_snapshots.write().insert(
        "bt-2".to_string(),
        AxSnapshot {
            title: None,
            url: None,
            app: None,
            focused_element: None,
            elements: vec![
                AxElement {
                    index: 1,
                    depth: 0,
                    role: "button".to_string(),
                    subrole: None,
                    name: Some("NoBackend".to_string()),
                    value: None,
                    placeholder: None,
                    description: None,
                    focused: false,
                    disabled: false,
                    selected: false,
                    expanded: None,
                    selected_text: None,
                    actions: vec![],
                    bounds: None,
                    backend_id: None,
                    frame_id: None,
                },
                AxElement {
                    index: 2,
                    depth: 0,
                    role: "button".to_string(),
                    subrole: None,
                    name: Some("BadId".to_string()),
                    value: None,
                    placeholder: None,
                    description: None,
                    focused: false,
                    disabled: false,
                    selected: false,
                    expanded: None,
                    selected_text: None,
                    actions: vec![],
                    bounds: None,
                    backend_id: Some("not-i64".to_string()),
                    frame_id: None,
                },
                AxElement {
                    index: 3,
                    depth: 0,
                    role: "button".to_string(),
                    subrole: None,
                    name: Some("Good".to_string()),
                    value: None,
                    placeholder: None,
                    description: None,
                    focused: false,
                    disabled: false,
                    selected: false,
                    expanded: None,
                    selected_text: None,
                    actions: vec![],
                    bounds: None,
                    backend_id: Some("55".to_string()),
                    frame_id: None,
                },
            ],
            ..Default::default()
        },
    );
    assert!(service
        .execute_command(
            "click",
            &json!({"tab_id": "bt-2", "element_index": 99}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .is_err());
    assert!(service
        .execute_command(
            "click",
            &json!({"tab_id": "bt-2", "element_index": 1}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .is_err());
    assert!(service
        .execute_command(
            "click",
            &json!({"tab_id": "bt-2", "element_index": 2}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .is_err());
    service
        .execute_command(
            "drag",
            &json!({"tab_id": "bt-2", "from_element_index": 3, "to_element_index": 3, "steps": 1, "duration_ms": 0}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();

    // connect_tab error when ws_debugger_url is None
    let no_ws_target = CdpTargetInfo {
        id: "t-no-ws".to_string(),
        target_type: "page".to_string(),
        title: String::new(),
        url: "https://example.com".to_string(),
        ws_debugger_url: None,
    };
    assert!(service
        .connect_tab(&no_ws_target, dir.path())
        .await
        .is_err());

    // Policy & abort checks: disabled, abort trigger/reset, origin policy denial, navigate missing url
    let mut disabled_cfg = cfg.clone();
    disabled_cfg.browser_use.enabled = false;
    assert!(service
        .execute_command(
            "tabs",
            &json!({}),
            AutomationScope::Observe,
            &disabled_cfg,
            dir.path(),
            None
        )
        .await
        .is_err());

    abort.trigger("emergency");
    assert!(service
        .execute_command(
            "tabs",
            &json!({}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None
        )
        .await
        .is_err());
    abort.reset();

    assert!(service
        .execute_command(
            "navigate",
            &json!({}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None
        )
        .await
        .is_err());
    assert!(service
        .execute_command(
            "navigate",
            &json!({"url": "file:///etc/passwd"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .is_err());
    assert!(service
        .execute_command(
            "open_tab",
            &json!({"url": "file:///etc/passwd"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .is_err());

    // Status with active_ports fallback: HTTP active port, WS active port, and disconnected
    let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_port = http_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = http_listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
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
                    r#"{"Browser":"MockHttp/1.0","Protocol-Version":"1.3"}"#
                } else {
                    r#"[{"id":"h1","type":"page","title":"H","url":"https://example.com"}]"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let dead_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_port = dead_l.local_addr().unwrap().port();
    drop(dead_l);

    let mut auto_cfg = AutomationConfig::default();
    auto_cfg.browser_use.cdp_endpoint = None;
    auto_cfg.browser_use.managed_cdp_port = dead_port;

    // Fallback A: HTTP active port
    let rep_http = service
        .status_with_active_ports(
            &auto_cfg,
            dir.path(),
            None,
            vec![DevToolsActivePortInfo {
                browser_name: "Chrome".to_string(),
                port: http_port,
                ws_url: format!("ws://127.0.0.1:{http_port}/devtools/browser/x"),
                http_endpoint: format!("http://127.0.0.1:{http_port}"),
                file_path: "/tmp/DevToolsActivePort".to_string(),
            }],
        )
        .await;
    assert!(rep_http.connected);
    assert_eq!(rep_http.connection_mode, "http_cdp");

    // Fallback B: WS active port (http_endpoint is unreachable dead_port, ws_url is live ws_endpoint)
    let rep_ws = service
        .status_with_active_ports(
            &auto_cfg,
            dir.path(),
            None,
            vec![DevToolsActivePortInfo {
                browser_name: "Chrome".to_string(),
                port: ws_port,
                ws_url: ws_endpoint.clone(),
                http_endpoint: format!("http://127.0.0.1:{dead_port}"),
                file_path: "/tmp/DevToolsActivePort".to_string(),
            }],
        )
        .await;
    assert!(rep_ws.connected);
    assert_eq!(rep_ws.connection_mode, "devtools_active_port");
    assert_eq!(rep_ws.open_tabs, 2);

    // Fallback C: disconnected status (direct status() and status_with_active_ports with empty list)
    let rep_disc = service
        .status_with_active_ports(&auto_cfg, dir.path(), None, vec![])
        .await;
    assert!(!rep_disc.connected);
    assert_eq!(rep_disc.connection_mode, "disconnected");
    let _ = service.status(&cfg, dir.path()).await;

    // resolve_endpoint with default_ep reachable HTTP + explicit args["endpoint"] + unreachable fallback
    auto_cfg.browser_use.managed_cdp_port = http_port;
    let tabs_auto = service
        .execute_command(
            "tabs",
            &json!({}),
            AutomationScope::Observe,
            &auto_cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(tabs_auto["tabs"][0]["id"], "h1");

    let st_override = service
        .execute_command(
            "status",
            &json!({"endpoint": ws_endpoint}),
            AutomationScope::Observe,
            &auto_cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(st_override["connected"], true);

    auto_cfg.browser_use.managed_cdp_port = dead_port;
    assert!(service
        .execute_command(
            "tabs",
            &json!({}),
            AutomationScope::Observe,
            &auto_cfg,
            dir.path(),
            None
        )
        .await
        .is_err());

    // launch_managed_browser: already_running=true
    auto_cfg.browser_use.managed_cdp_port = http_port;
    let launch_running = service
        .execute_command(
            "launch",
            &json!({}),
            AutomationScope::Control,
            &auto_cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(launch_running["already_running"], true);

    // launch_managed_browser: origin policy denial on initial_url
    auto_cfg.browser_use.managed_cdp_port = dead_port;
    assert!(service
        .execute_command(
            "launch",
            &json!({"url": "file:///etc/passwd"}),
            AutomationScope::Control,
            &auto_cfg,
            dir.path(),
            None,
        )
        .await
        .is_err());

    // launch_managed_browser: spawn failure (non-executable preferred_browser) + real spawn happy path
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let bad_exe = dir.path().join("non-exec-browser");
        std::fs::write(&bad_exe, "not exec").unwrap();
        std::fs::set_permissions(&bad_exe, std::fs::Permissions::from_mode(0o644)).unwrap();
        auto_cfg.browser_use.preferred_browser = bad_exe.display().to_string();
        auto_cfg.browser_use.use_bifrost_proxy = false;
        assert!(service
            .launch_managed_browser(&auto_cfg, dir.path(), Some(18080), None)
            .await
            .is_err());

        // Happy path: mock executable script + delayed mock HTTP CDP listener on reserved free port
        let ok_exe = dir.path().join("mock-browser.sh");
        std::fs::write(&ok_exe, "#!/bin/sh\nsleep 2\n").unwrap();
        std::fs::set_permissions(&ok_exe, std::fs::Permissions::from_mode(0o755)).unwrap();

        let probe_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let launch_port = probe_l.local_addr().unwrap().port();
        drop(probe_l);

        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            if let Ok(l) = TcpListener::bind(format!("127.0.0.1:{launch_port}")).await {
                if let Ok((mut sock, _)) = l.accept().await {
                    let mut buf = [0u8; 512];
                    let _ = sock.read(&mut buf).await;
                    let body = r#"{"Browser":"MockLaunched/1.0","Protocol-Version":"1.3"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            }
        });

        auto_cfg.browser_use.managed_cdp_port = launch_port;
        auto_cfg.browser_use.preferred_browser = ok_exe.display().to_string();
        auto_cfg.browser_use.use_bifrost_proxy = true;
        let launched = service
            .launch_managed_browser(
                &auto_cfg,
                dir.path(),
                Some(18080),
                Some("https://example.com"),
            )
            .await
            .unwrap();
        assert_eq!(launched["already_running"], false);
        assert_eq!(launched["browser"], "MockLaunched/1.0");
        service.terminate_managed_child();
        assert!(service.managed_child.lock().is_none());

        // Timeout path: spawned child must be terminated and reaped instead of leaked.
        let dead_probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let unused_port = dead_probe.local_addr().unwrap().port();
        drop(dead_probe);
        auto_cfg.browser_use.managed_cdp_port = unused_port;
        auto_cfg.browser_use.cdp_endpoint = None;
        let timeout_err = service
            .launch_managed_browser_with_poll(
                &auto_cfg,
                dir.path(),
                None,
                None,
                1,
                Duration::from_millis(10),
            )
            .await
            .expect_err("launch should fail when CDP never becomes ready");
        assert!(timeout_err.to_string().contains("did not become ready"));
        assert!(service.managed_child.lock().is_none());
    }
}

#[tokio::test]
async fn browser_service_p0_p1_navigation_oopif_shadow_content_actionability_downloads_cookies_storage_and_origin_policy(
) {
    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_port = ws_listener.local_addr().unwrap().port();
    let ws_endpoint = format!("ws://127.0.0.1:{ws_port}/devtools/browser/p0p1");

    let history_index = Arc::new(AtomicUsize::new(1));
    let actionable_sel_polls = Arc::new(AtomicUsize::new(0));
    let actionable_node_polls = Arc::new(AtomicUsize::new(0));
    let fail_browser_dl_behavior = Arc::new(AtomicUsize::new(0));
    let recorded_evals = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let recorded_methods = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let detached_sessions = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));

    let hist_srv = history_index.clone();
    let sel_polls_srv = actionable_sel_polls.clone();
    let node_polls_srv = actionable_node_polls.clone();
    let dl_fail_srv = fail_browser_dl_behavior.clone();
    let evals_srv = recorded_evals.clone();
    let methods_srv = recorded_methods.clone();
    let detach_srv = detached_sessions.clone();

    tokio::spawn(async move {
        while let Ok((stream, _)) = ws_listener.accept().await {
            let hist = hist_srv.clone();
            let sel_polls = sel_polls_srv.clone();
            let node_polls = node_polls_srv.clone();
            let dl_fail = dl_fail_srv.clone();
            let evals = evals_srv.clone();
            let methods = methods_srv.clone();
            let detaches = detach_srv.clone();
            tokio::spawn(async move {
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                while let Some(Ok(Message::Text(txt))) = ws.next().await {
                    let req: Value = serde_json::from_str(&txt).unwrap();
                    let id = req["id"].as_u64().unwrap();
                    let method = req["method"].as_str().unwrap();
                    let sid = req
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                    methods.lock().push(method.to_string());

                    let reply = match method {
                        "Target.getTargets" => json!({
                            "id": id,
                            "result": {
                                "targetInfos": [
                                    { "targetId": "tab-1", "type": "page", "title": "Main", "url": "https://example.com/app" },
                                    { "targetId": "inproc-frame", "type": "iframe", "title": "InProc", "url": "https://example.com/inproc" },
                                    { "targetId": "oopif-99", "type": "iframe", "title": "CrossOrigin", "url": "https://pay.vendor.test/card" },
                                    { "targetId": "oopif-err", "type": "iframe", "title": "ErrFrame", "url": "https://err.vendor.test" },
                                    { "targetId": "oopif-nosid", "type": "iframe", "title": "NoSid", "url": "https://nosid.vendor.test" },
                                    { "targetId": "oopif-axerr", "type": "iframe", "title": "AxErr", "url": "https://axerr.vendor.test" }
                                ]
                            }
                        }),
                        "Target.attachToTarget" => {
                            let tid = params["targetId"].as_str().unwrap_or("");
                            match tid {
                                "tab-1" => {
                                    json!({ "id": id, "result": { "sessionId": "sid-main" } })
                                }
                                "oopif-99" => {
                                    json!({ "id": id, "result": { "sessionId": "sid-oopif-99" } })
                                }
                                "oopif-err" => {
                                    json!({ "id": id, "error": { "code": -1, "message": "cannot attach" } })
                                }
                                "oopif-nosid" => json!({ "id": id, "result": {} }),
                                "oopif-axerr" => {
                                    json!({ "id": id, "result": { "sessionId": "sid-oopif-axerr" } })
                                }
                                _ => json!({ "id": id, "result": { "sessionId": "sid-other" } }),
                            }
                        }
                        "Target.detachFromTarget" => {
                            if let Some(s) = params.get("sessionId").and_then(Value::as_str) {
                                detaches.lock().push(s.to_string());
                            }
                            json!({ "id": id, "result": {} })
                        }
                        "Target.activateTarget" => json!({ "id": id, "result": {} }),
                        "Page.bringToFront" => json!({ "id": id, "result": {} }),
                        "Page.getFrameTree" => json!({
                            "id": id,
                            "result": {
                                "frameTree": {
                                    "frame": { "id": "root-f" },
                                    "childFrames": [{ "frame": { "id": "inproc-frame" } }]
                                }
                            }
                        }),
                        "Accessibility.getFullAXTree" => {
                            if sid.as_deref() == Some("sid-oopif-99") {
                                json!({
                                    "id": id,
                                    "result": {
                                        "nodes": [{
                                            "nodeId": "oo-1",
                                            "backendDOMNodeId": 901,
                                            "role": { "value": "button" },
                                            "name": { "value": "Cross-Origin Pay" }
                                        }]
                                    }
                                })
                            } else if sid.as_deref() == Some("sid-oopif-axerr") {
                                json!({ "id": id, "error": { "code": -1, "message": "ax failed" } })
                            } else if params.get("frameId").and_then(Value::as_str)
                                == Some("inproc-frame")
                            {
                                json!({
                                    "id": id,
                                    "result": {
                                        "nodes": [{
                                            "nodeId": "ip-1",
                                            "backendDOMNodeId": 301,
                                            "role": { "value": "link" },
                                            "name": { "value": "InProc Link" }
                                        }]
                                    }
                                })
                            } else {
                                json!({
                                    "id": id,
                                    "result": {
                                        "nodes": [{
                                            "nodeId": "m-1",
                                            "backendDOMNodeId": 55,
                                            "role": { "value": "button" },
                                            "name": { "value": "Main Submit" }
                                        }]
                                    }
                                })
                            }
                        }
                        "DOM.getFrameOwner" => {
                            let fid = params.get("frameId").and_then(Value::as_str).unwrap_or("");
                            if matches!(fid, "oopif-99" | "oopif-axerr") {
                                json!({ "id": id, "result": { "backendNodeId": 500 } })
                            } else {
                                json!({ "id": id, "error": { "code": -32000, "message": "No frame with given id found" } })
                            }
                        }
                        "DOM.getBoxModel" => json!({
                            "id": id,
                            "result": { "model": { "border": [10, 20, 110, 20, 110, 60, 10, 60], "content": [10, 20, 110, 20, 110, 60, 10, 60] } }
                        }),
                        "DOM.resolveNode" => json!({
                            "id": id,
                            "result": { "object": { "objectId": "obj-55" } }
                        }),
                        "Page.getNavigationHistory" => {
                            let idx = hist.load(Ordering::SeqCst);
                            let entries = if idx == 99 {
                                json!([{ "url": "https://example.com/bad-entry" }, { "url": "https://example.com/bad2" }])
                            } else {
                                json!([
                                    { "id": 10, "url": "https://example.com/page0", "title": "Page 0" },
                                    { "id": 11, "url": "https://example.com/page1", "title": "Page 1" },
                                    { "id": 12, "url": "https://example.com/page2", "title": "Page 2" }
                                ])
                            };
                            let current = if idx == 99 { 1 } else { idx };
                            json!({ "id": id, "result": { "currentIndex": current, "entries": entries } })
                        }
                        "Page.navigateToHistoryEntry" => json!({ "id": id, "result": {} }),
                        "Page.reload" => {
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "method": "Page.loadEventFired", "sessionId": "sid-main", "params": {} })
                                        .to_string()
                                        .into(),
                                ))
                                .await;
                            json!({ "id": id, "result": {} })
                        }
                        "Browser.setDownloadBehavior" => {
                            if dl_fail.load(Ordering::SeqCst) > 0 {
                                json!({ "id": id, "error": { "code": -32601, "message": "not supported" } })
                            } else {
                                let _ = ws
                                    .send(Message::Text(
                                        json!({
                                            "method": "Browser.downloadWillBegin",
                                            "sessionId": "sid-main",
                                            "params": { "guid": "dl-guid-1", "url": "https://example.com/data.csv", "suggestedFilename": "data.csv" }
                                        })
                                        .to_string()
                                        .into(),
                                    ))
                                    .await;
                                let _ = ws
                                    .send(Message::Text(
                                        json!({
                                            "method": "Browser.downloadProgress",
                                            "sessionId": "sid-main",
                                            "params": { "guid": "dl-guid-1", "state": "completed" }
                                        })
                                        .to_string()
                                        .into(),
                                    ))
                                    .await;
                                json!({ "id": id, "result": {} })
                            }
                        }
                        "Page.setDownloadBehavior" => {
                            let _ = ws
                                .send(Message::Text(
                                    json!({
                                        "method": "Page.downloadWillBegin",
                                        "sessionId": "sid-main",
                                        "params": { "guid": "dl-guid-2", "url": "https://example.com/slow.zip", "suggestedFilename": "slow.zip" }
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                            json!({ "id": id, "result": {} })
                        }
                        "Network.getCookies" => json!({
                            "id": id,
                            "result": { "cookies": [{ "name": "sid", "value": "abc", "domain": "example.com" }] }
                        }),
                        "Network.setCookie" => json!({ "id": id, "result": { "success": true } }),
                        "Network.deleteCookies" | "Network.clearBrowserCookies" => {
                            json!({ "id": id, "result": {} })
                        }
                        "Runtime.callFunctionOn" => {
                            let fn_decl = params["functionDeclaration"].as_str().unwrap_or("");
                            if fn_decl.contains("isConnected") {
                                let n = node_polls.fetch_add(1, Ordering::SeqCst);
                                if n == 0 {
                                    json!({ "id": id, "result": { "result": { "value": { "ready": false, "found": true, "reason": "element is disabled" } } } })
                                } else {
                                    json!({ "id": id, "result": { "result": { "value": { "ready": true, "found": true } } } })
                                }
                            } else {
                                json!({ "id": id, "result": { "result": { "value": { "kind": "input", "value": "ok" } } } })
                            }
                        }
                        "Runtime.evaluate" => {
                            let expr = params["expression"].as_str().unwrap_or("");
                            evals.lock().push(expr.to_string());
                            let by_val = params
                                .get("returnByValue")
                                .and_then(Value::as_bool)
                                .unwrap_or(true);
                            if !by_val {
                                json!({ "id": id, "result": { "result": { "type": "object", "objectId": "obj-shadow" } } })
                            } else if expr.contains("const rootSelector =") {
                                if expr.contains("#absent-root") {
                                    json!({ "id": id, "result": { "result": { "value": { "found": false } } } })
                                } else {
                                    json!({ "id": id, "result": { "result": { "value": {
                                        "found": true,
                                        "title": "Demo Doc",
                                        "url": "https://example.com/app",
                                        "markdown": "# Demo Doc\n\nHello [world](https://example.com/w)",
                                        "text": "Demo Doc\nHello world",
                                        "headings": ["Demo Doc"],
                                        "links": [{ "text": "world", "href": "https://example.com/w" }],
                                        "truncated": false
                                    }}}})
                                }
                            } else if expr.contains("isConnected") {
                                if expr.contains("#always-hidden") {
                                    json!({ "id": id, "result": { "result": { "value": { "ready": false, "found": true, "reason": "element is hidden" } } } })
                                } else if expr.contains("#never-found") {
                                    json!({ "id": id, "result": { "result": { "value": { "ready": false, "found": false, "reason": "element not found" } } } })
                                } else {
                                    let n = sel_polls.fetch_add(1, Ordering::SeqCst);
                                    if n == 0 {
                                        json!({ "id": id, "result": { "result": { "value": { "ready": false, "found": true, "reason": "element is disabled" } } } })
                                    } else {
                                        json!({ "id": id, "result": { "result": { "value": { "ready": true, "found": true } } } })
                                    }
                                }
                            } else if expr.contains("getBoundingClientRect")
                                && expr.contains("scrollIntoView")
                            {
                                json!({ "id": id, "result": { "result": { "value": { "x": 88.0, "y": 99.0, "width": 50.0, "height": 20.0 } } } })
                            } else if expr.contains("localStorage.getItem") {
                                json!({ "id": id, "result": { "result": { "value": "dark" } } })
                            } else if expr.contains("sessionStorage")
                                && expr.contains("const entries =")
                            {
                                json!({ "id": id, "result": { "result": { "value": { "k1": "v1", "k2": "v2" } } } })
                            } else if expr.contains("localStorage")
                                || expr.contains("sessionStorage")
                            {
                                json!({ "id": id, "result": { "result": { "value": true } } })
                            } else if expr == "document.readyState" {
                                json!({ "id": id, "result": { "result": { "value": "complete" } } })
                            } else {
                                json!({ "id": id, "result": { "result": { "value": "ok" } } })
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
    let dl_dir = dir.path().join("downloads");
    std::fs::create_dir_all(&dl_dir).unwrap();
    std::fs::write(dl_dir.join("dl-guid-1"), b"csv-bytes").unwrap();

    let mut cfg = AutomationConfig::default();
    cfg.browser_use.cdp_endpoint = Some(ws_endpoint);
    cfg.browser_use.download_dir = Some(dl_dir.display().to_string());
    let service = BrowserService::new(AbortSwitch::new());

    let obs = |op: &'static str, args: Value, c: &AutomationConfig| {
        let (svc, p, cfg_c) = (&service, dir.path(), c.clone());
        async move {
            svc.execute_command(op, &args, AutomationScope::Observe, &cfg_c, p, None)
                .await
        }
    };
    let ctl = |op: &'static str, args: Value, c: &AutomationConfig| {
        let (svc, p, cfg_c) = (&service, dir.path(), c.clone());
        async move {
            svc.execute_command(op, &args, AutomationScope::Control, &cfg_c, p, None)
                .await
        }
    };

    // 1. OOPIF AX tree stitching: failed OOPIF detaches immediately; valid OOPIF stays attached for interaction
    let state = obs("state", json!({"include_snapshot": true}), &cfg)
        .await
        .unwrap();
    let elements = state["snapshot"]["elements"].as_array().unwrap();
    assert_eq!(elements.len(), 3);
    assert_eq!(elements[1]["frame_id"], "inproc-frame");
    assert_eq!(elements[2]["frame_id"], "oopif:oopif-99");
    assert_eq!(elements[2]["name"], "Cross-Origin Pay");
    assert!(detached_sessions
        .lock()
        .contains(&"sid-oopif-axerr".to_string()));
    assert!(!detached_sessions
        .lock()
        .contains(&"sid-oopif-99".to_string()));

    // 2. Standard navigation: back / forward / reload / activate_tab
    let back_ok = ctl("back", json!({}), &cfg).await.unwrap();
    assert_eq!(back_ok["navigated"], true);
    assert_eq!(back_ok["url"], "https://example.com/page0");
    assert_eq!(back_ok["title"], "Page 0");

    let fwd_ok = ctl("forward", json!({}), &cfg).await.unwrap();
    assert_eq!(fwd_ok["navigated"], true);
    assert_eq!(fwd_ok["url"], "https://example.com/page2");

    history_index.store(0, Ordering::SeqCst);
    let back_start = ctl("back", json!({}), &cfg).await.unwrap();
    assert_eq!(back_start["navigated"], false);
    assert_eq!(back_start["reason"], "already at start of history");

    history_index.store(2, Ordering::SeqCst);
    let fwd_end = ctl("forward", json!({}), &cfg).await.unwrap();
    assert_eq!(fwd_end["navigated"], false);
    assert_eq!(fwd_end["reason"], "already at end of history");

    history_index.store(99, Ordering::SeqCst);
    assert!(ctl("back", json!({}), &cfg).await.is_err());

    let rel_load = ctl(
        "reload",
        json!({"ignore_cache": true, "wait_until": "load"}),
        &cfg,
    )
    .await
    .unwrap();
    assert_eq!(rel_load["reloaded"], true);
    assert_eq!(rel_load["ignore_cache"], true);
    assert_eq!(rel_load["loaded"], true);

    let rel_none = ctl("reload", json!({"wait_until": "none"}), &cfg)
        .await
        .unwrap();
    assert_eq!(rel_none["loaded"], false);

    let act = ctl("activate_tab", json!({"tab_id": "tab-1"}), &cfg)
        .await
        .unwrap();
    assert_eq!(act["activated"], true);
    assert!(recorded_methods
        .lock()
        .iter()
        .any(|m| m == "Page.bringToFront"));
    assert!(recorded_methods
        .lock()
        .iter()
        .any(|m| m == "Target.activateTarget"));

    // 3. extract_content (allowed under Observe scope!) + Shadow DOM selector + NotFound
    let extracted = obs(
        "extract_content",
        json!({"selector": "main", "max_chars": 5000}),
        &cfg,
    )
    .await
    .unwrap();
    assert_eq!(extracted["title"], "Demo Doc");
    assert_eq!(extracted["headings"][0], "Demo Doc");
    assert_eq!(extracted["links"][0]["href"], "https://example.com/w");
    assert!(extracted["markdown"]
        .as_str()
        .unwrap()
        .contains("# Demo Doc"));
    assert!(
        obs("extract_content", json!({"selector": "#absent-root"}), &cfg)
            .await
            .is_err()
    );

    // 4. Shadow DOM piercing + Actionability auto-wait (retry -> pass, timeout -> Err, auto_wait=false bypass)
    let clicked_sel = ctl(
        "click",
        json!({"selector": "my-el >>> button", "action_timeout_ms": 500}),
        &cfg,
    )
    .await
    .unwrap();
    assert_eq!(clicked_sel["clicked"]["x"], 88.0);
    assert!(actionable_sel_polls.load(Ordering::SeqCst) >= 2);
    assert!(recorded_evals
        .lock()
        .iter()
        .any(|e| e.contains("querySelectorDeep") && e.contains("shadowRoot")));

    let clicked_idx = ctl(
        "click",
        json!({"element_index": 1, "action_timeout_ms": 500}),
        &cfg,
    )
    .await
    .unwrap();
    assert_eq!(clicked_idx["clicked"]["x"], 60.0);
    assert!(actionable_node_polls.load(Ordering::SeqCst) >= 2);

    // Timeout on permanently hidden selector -> BrowserCdp error
    assert!(matches!(
        ctl(
            "hover",
            json!({"selector": "#always-hidden", "action_timeout_ms": 80}),
            &cfg
        )
        .await,
        Err(AutomationError::BrowserCdp(_))
    ));
    // Timeout on missing selector -> NotFound error
    assert!(matches!(
        ctl(
            "click",
            json!({"selector": "#never-found", "action_timeout_ms": 80}),
            &cfg
        )
        .await,
        Err(AutomationError::NotFound(_))
    ));
    // auto_wait=false skips actionability check
    let bypass = ctl(
        "hover",
        json!({"selector": "#always-hidden", "auto_wait": false}),
        &cfg,
    )
    .await
    .unwrap();
    assert_eq!(bypass["hovered"]["x"], 88.0);

    // 5. Downloads: uses config.browser_use.download_dir fallback + disk-verified exists/bytes + Page.setDownloadBehavior fallback
    let dl1 = ctl("downloads", json!({}), &cfg).await.unwrap();
    assert_eq!(dl1["download_dir"], dl_dir.display().to_string());
    assert_eq!(dl1["downloads"][0]["state"], "completed");
    assert_eq!(
        dl1["downloads"][0]["local_path"],
        dl_dir.join("dl-guid-1").display().to_string()
    );
    assert_eq!(dl1["downloads"][0]["exists"], true);
    assert_eq!(dl1["downloads"][0]["bytes"], 9);

    fail_browser_dl_behavior.store(1, Ordering::SeqCst);
    let dl2 = ctl(
        "downloads",
        json!({"download_dir": dl_dir.display().to_string(), "wait_ms": 60}),
        &cfg,
    )
    .await
    .unwrap();
    assert_eq!(dl2["downloads"].as_array().unwrap().len(), 2);
    assert_eq!(
        dl2["downloads"][1]["local_path"],
        dl_dir.join("slow.zip").display().to_string()
    );
    assert_eq!(dl2["downloads"][1]["exists"], false);
    assert!(dl2["downloads"][1]["bytes"].is_null());

    // 6. Cookies: get / set / clear (named & all) + error paths
    let ck_get = ctl(
        "cookies",
        json!({"action": "get", "url": "https://example.com"}),
        &cfg,
    )
    .await
    .unwrap();
    assert_eq!(ck_get["cookies"][0]["name"], "sid");
    let ck_get_urls = ctl(
        "cookies",
        json!({"action": "get", "urls": ["https://example.com"]}),
        &cfg,
    )
    .await
    .unwrap();
    assert_eq!(ck_get_urls["action"], "get");
    let ck_set = ctl(
        "cookies",
        json!({
            "action": "set", "name": "theme", "value": "dark",
            "url": "https://example.com", "domain": "example.com", "path": "/",
            "secure": true, "http_only": true, "same_site": "Lax", "expires": 1900000000
        }),
        &cfg,
    )
    .await
    .unwrap();
    assert_eq!(ck_set["success"], true);
    let ck_del = ctl(
        "cookies",
        json!({"action": "clear", "name": "theme", "domain": "example.com"}),
        &cfg,
    )
    .await
    .unwrap();
    assert_eq!(ck_del["deleted"], "theme");
    assert!(ctl("cookies", json!({"action": "clear"}), &cfg)
        .await
        .is_err());
    let ck_clear = ctl("cookies", json!({"action": "clear", "all": true}), &cfg)
        .await
        .unwrap();
    assert_eq!(ck_clear["cleared_all"], true);
    for bad in [
        json!({"action": "set", "value": "x"}),
        json!({"action": "set", "name": "a"}),
        json!({"action": "bogus"}),
    ] {
        assert!(ctl("cookies", bad, &cfg).await.is_err());
    }

    // 7. Storage: local & session (get key, get all, set, remove, clear) + error paths
    let st_get = ctl(
        "storage",
        json!({"kind": "local", "action": "get", "key": "theme"}),
        &cfg,
    )
    .await
    .unwrap();
    assert_eq!(st_get["value"], "dark");
    let st_all = ctl("storage", json!({"kind": "session", "action": "get"}), &cfg)
        .await
        .unwrap();
    assert_eq!(st_all["count"], 2);
    assert_eq!(st_all["entries"]["k1"], "v1");
    assert_eq!(
        ctl(
            "storage",
            json!({"kind": "local", "action": "set", "key": "a", "value": "1"}),
            &cfg
        )
        .await
        .unwrap()["ok"],
        true
    );
    assert_eq!(
        ctl(
            "storage",
            json!({"kind": "session", "action": "remove", "key": "k1"}),
            &cfg
        )
        .await
        .unwrap()["ok"],
        true
    );
    assert_eq!(
        ctl("storage", json!({"kind": "local", "action": "clear"}), &cfg)
            .await
            .unwrap()["ok"],
        true
    );
    for bad in [
        json!({"kind": "indexeddb", "action": "get"}),
        json!({"kind": "local", "action": "set", "key": "a"}),
        json!({"kind": "local", "action": "set", "value": "1"}),
        json!({"kind": "local", "action": "remove"}),
        json!({"kind": "local", "action": "bogus"}),
    ] {
        assert!(ctl("storage", bad, &cfg).await.is_err());
    }

    // 8. Per-Origin Fine-Grained Capability Policy (enforce_origin_capability)
    let mut ro_cfg = cfg.clone();
    ro_cfg.browser_use.origin_policies = vec![BrowserOriginPolicy {
        origin: "https://example.com".to_string(),
        allow_read: true,
        allow_write: false,
        allow_upload: false,
        allow_download: false,
        allow_raw_cdp: false,
        allow_cookies: false,
    }];
    // Read ops succeed
    assert!(obs("state", json!({}), &ro_cfg).await.is_ok());
    assert!(obs("extract_content", json!({}), &ro_cfg).await.is_ok());
    assert!(obs("console", json!({}), &ro_cfg).await.is_ok());
    // Write / upload / download / raw CDP / cookies / storage denied with PolicyDenied
    for (op, payload) in [
        ("click", json!({"x": 10, "y": 10})),
        ("eval", json!({"expression": "1+1"})),
        (
            "upload_file",
            json!({"selector": "input", "files": ["/tmp/a"]}),
        ),
        ("downloads", json!({})),
        ("cdp", json!({"method": "Page.reload"})),
        ("cookies", json!({"action": "get"})),
        ("storage", json!({"action": "get"})),
    ] {
        let err = ctl(op, payload, &ro_cfg).await.unwrap_err();
        assert!(
            matches!(err, AutomationError::PolicyDenied(_)),
            "expected PolicyDenied for {op}, got {err:?}"
        );
    }
    // Denying allow_read blocks state & extract_content
    ro_cfg.browser_use.origin_policies[0].allow_read = false;
    assert!(matches!(
        obs("state", json!({}), &ro_cfg).await,
        Err(AutomationError::PolicyDenied(_))
    ));
    assert!(matches!(
        obs("extract_content", json!({}), &ro_cfg).await,
        Err(AutomationError::PolicyDenied(_))
    ));
}

#[tokio::test]
async fn default_profile_priority_and_explicit_isolated_profile_launch() {
    use crate::browser::extension::{
        bridge_endpoint_file_path, BridgeEndpointFile, BridgeProtocolMode,
    };
    use crate::browser::proxy_trust::{parse_launch_options, BrowserLaunchOptions};

    // 1. Validate parse_launch_options defaults, aliases, and conflict detection.
    let def = parse_launch_options(&json!({}), Some(9900)).unwrap();
    assert!(!def.isolated_profile);
    assert_eq!(def.proxy_port, Some(9900));
    assert!(def.profile_dir.is_none());
    assert!(def.profile_directory.is_none());

    assert!(
        parse_launch_options(&json!({"isolated_profile": true}), None)
            .unwrap()
            .isolated_profile
    );
    assert!(
        parse_launch_options(&json!({"isolated": true}), None)
            .unwrap()
            .isolated_profile
    );
    assert!(
        parse_launch_options(&json!({"profile": "isolated"}), None)
            .unwrap()
            .isolated_profile
    );
    assert!(
        parse_launch_options(&json!({"profile": "clean"}), None)
            .unwrap()
            .isolated_profile
    );
    assert!(
        parse_launch_options(&json!({"profile": "managed"}), None)
            .unwrap()
            .isolated_profile
    );
    let named = parse_launch_options(&json!({"profile": "Profile 2"}), None).unwrap();
    assert!(!named.isolated_profile);
    assert_eq!(named.profile_directory.as_deref(), Some("Profile 2"));
    let explicit_def = parse_launch_options(&json!({"profile": "default"}), None).unwrap();
    assert!(!explicit_def.isolated_profile);
    let custom_clean = std::env::temp_dir().join("bifrost-custom-clean");
    let custom_clean_str = custom_clean.display().to_string();
    let custom_dir_opts =
        parse_launch_options(&json!({"profile_dir": custom_clean_str}), None).unwrap();
    assert!(custom_dir_opts.isolated_profile);
    assert_eq!(
        custom_dir_opts.profile_dir.as_deref(),
        Some(custom_clean.as_path())
    );
    let conflict_dir = std::env::temp_dir().join("bifrost-conflict-x");
    let conflict_dir_str = conflict_dir.display().to_string();
    assert!(parse_launch_options(
        &json!({"isolated_profile": false, "profile_dir": conflict_dir_str}),
        None
    )
    .is_err());
    assert!(parse_launch_options(
        &json!({"isolated_profile": false, "profile": "isolated"}),
        None
    )
    .is_err());
    assert!(parse_launch_options(
        &json!({"isolated_profile": true, "profile": "default"}),
        None
    )
    .is_err());
    assert!(parse_launch_options(
        &json!({"profile": "default", "profile_dir": conflict_dir_str}),
        None
    )
    .is_err());

    // Helper to spawn a lightweight mock HTTP CDP server with distinct browser name and tab ID.
    async fn spawn_http_cdp(browser_name: &'static str, tab_id: &'static str) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first = req.lines().next().unwrap_or("");
                    let path = first.split_whitespace().nth(1).unwrap_or("/");
                    let body = if path.starts_with("/json/version") {
                        format!(r#"{{"Browser":"{browser_name}","Protocol-Version":"1.3"}}"#)
                    } else if path.starts_with("/json/list") {
                        format!(
                            r#"[{{"id":"{tab_id}","type":"page","title":"{browser_name}","url":"https://example.com"}}]"#
                        )
                    } else if path.starts_with("/json/new") {
                        format!(
                            r#"{{"id":"{tab_id}_new","type":"page","title":"Opened","url":"https://example.com/opened"}}"#
                        )
                    } else {
                        "[]".to_string()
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
        port
    }

    let user_devtools_port = spawn_http_cdp("UserDailyChrome/149", "user_tab_1").await;
    let managed_port = spawn_http_cdp("IsolatedManagedChrome/149", "managed_tab_1").await;

    let dir = tempdir().unwrap();
    let mut cfg = AutomationConfig::default();
    cfg.browser_use.cdp_endpoint = None;
    cfg.browser_use.managed_cdp_port = managed_port;
    cfg.browser_use.preferred_browser = "/nonexistent/should-not-spawn".to_string();

    let service = BrowserService::new(AbortSwitch::new());
    let active_ports = vec![DevToolsActivePortInfo {
        browser_name: "Google Chrome".to_string(),
        port: user_devtools_port,
        ws_url: format!("ws://127.0.0.1:{user_devtools_port}/devtools/browser/user"),
        http_endpoint: format!("http://127.0.0.1:{user_devtools_port}"),
        file_path: dir.path().join("DevToolsActivePort").display().to_string(),
    }];
    *service.active_ports_override.lock() = Some(active_ports.clone());

    // 2. status & resolve_endpoint (tabs) MUST prefer user DevToolsActivePort over managed_cdp_port.
    let status = service
        .status_with_active_ports(&cfg, dir.path(), None, active_ports)
        .await;
    assert!(status.connected);
    assert_eq!(
        status.endpoint,
        format!("http://127.0.0.1:{user_devtools_port}")
    );
    assert_eq!(
        status.browser_version.as_deref(),
        Some("UserDailyChrome/149")
    );

    let tabs = service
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
    assert_eq!(tabs["tabs"][0]["id"], "user_tab_1");

    // 3. Default `launch` MUST reuse the user's already-open DevToolsActivePort browser (NOT managed_cdp_port, NOT spawning a new browser).
    let reused_dt = service
        .execute_command(
            "launch",
            &json!({"url": "https://example.com/opened"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(reused_dt["already_running"], true);
    assert_eq!(reused_dt["profile_mode"], "default");
    assert_eq!(
        reused_dt["endpoint"],
        format!("http://127.0.0.1:{user_devtools_port}")
    );
    assert_eq!(reused_dt["tab_id"], "user_tab_1_new");

    // 4. Explicit `isolated_profile: true` bypasses user DevToolsActivePort and targets managed_cdp_port.
    let reused_iso = service
        .execute_command(
            "launch",
            &json!({"isolated_profile": true, "url": "https://example.com/opened"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(reused_iso["already_running"], true);
    assert_eq!(reused_iso["profile_mode"], "isolated");
    assert_eq!(
        reused_iso["endpoint"],
        format!("http://127.0.0.1:{managed_port}")
    );
    assert_eq!(reused_iso["tab_id"], "managed_tab_1_new");

    // 5. Explicit `endpoint` override in `launch` attaches to that exact HTTP or WS endpoint.
    let explicit_http = service
        .execute_command(
            "launch",
            &json!({"endpoint": format!("http://127.0.0.1:{managed_port}")}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(explicit_http["already_running"], true);
    assert_eq!(explicit_http["profile_mode"], "explicit_endpoint");
    assert_eq!(
        explicit_http["endpoint"],
        format!("http://127.0.0.1:{managed_port}")
    );

    // Explicit reachable & unreachable WebSocket CDP endpoints in `launch`.
    let ws_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_p = ws_l.local_addr().unwrap().port();
    let ws_ep = format!("ws://127.0.0.1:{ws_p}/devtools/browser/explicit-ws");
    tokio::spawn(async move {
        if let Ok((stream, _)) = ws_l.accept().await {
            if let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await {
                while let Some(Ok(tokio_tungstenite::tungstenite::Message::Text(txt))) =
                    ws.next().await
                {
                    let req: Value = serde_json::from_str(&txt).unwrap_or_default();
                    let id = req["id"].as_u64().unwrap_or(0);
                    let resp = json!({"id": id, "result": {"product": "ExplicitWsChrome/149", "userAgent": "UA"}});
                    let _ = ws
                        .send(tokio_tungstenite::tungstenite::Message::Text(
                            resp.to_string().into(),
                        ))
                        .await;
                }
            }
        }
    });
    let explicit_ws = service
        .execute_command(
            "launch",
            &json!({"endpoint": ws_ep}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(explicit_ws["already_running"], true);
    assert_eq!(explicit_ws["connection_mode"], "devtools_active_port");
    assert_eq!(explicit_ws["profile_mode"], "explicit_endpoint");

    let dead_ws_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_ws_p = dead_ws_l.local_addr().unwrap().port();
    drop(dead_ws_l);
    let dead_ws_err = service
        .execute_command(
            "launch",
            &json!({"endpoint": format!("ws://127.0.0.1:{dead_ws_p}/devtools/browser/dead")}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert!(dead_ws_err.to_string().contains("not reachable"));

    // Explicit custom `profile_dir` when `managed_cdp_port` is already occupied must fail honestly.
    let busy_err = service
        .execute_command(
            "launch",
            &json!({"isolated_profile": true, "profile_dir": dir.path().join("other-clean").display().to_string()}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert!(busy_err.to_string().contains("already in use"));

    // 6. Extension Bridge takes top priority over both DevToolsActivePort and managed_cdp_port in `launch`!
    let ext_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ext_port = ext_listener.local_addr().unwrap().port();
    let ext_token = "test-ext-token".to_string();
    let ext_token_srv = ext_token.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = ext_listener.accept().await {
            let tok = ext_token_srv.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncBufReadExt, BufReader};
                let (r, mut w) = sock.split();
                let mut reader = BufReader::new(r);
                let mut line = String::new();
                while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                    let req: Value = serde_json::from_str(&line).unwrap_or_default();
                    line.clear();
                    if req["token"].as_str() != Some(tok.as_str()) {
                        continue;
                    }
                    let id = req["id"].clone();
                    let op = req["op"].as_str().unwrap_or("");
                    let result = match op {
                        "ping" => json!({"ok": true, "mode": "bifrost"}),
                        "createTab" => json!({
                            "id": "ext_tab_42",
                            "title": "Ext Tab",
                            "url": req["params"]["url"].as_str().unwrap_or("about:blank")
                        }),
                        "listTabs" => {
                            json!({"tabs": [{"id": "ext_tab_1", "title": "Home", "url": "https://example.com"}]})
                        }
                        _ => json!({}),
                    };
                    let resp = json!({"id": id, "ok": true, "result": result});
                    let _ = w.write_all(format!("{resp}\n").as_bytes()).await;
                }
            });
        }
    });
    let ep_file = bridge_endpoint_file_path(dir.path());
    std::fs::create_dir_all(ep_file.parent().unwrap()).unwrap();
    let rec = BridgeEndpointFile {
        port: ext_port,
        token: ext_token,
        mode: BridgeProtocolMode::Bifrost,
        pid: std::process::id(),
        host_version: Some(env!("CARGO_PKG_VERSION").to_string()),
    };
    std::fs::write(&ep_file, serde_json::to_string(&rec).unwrap()).unwrap();

    let reused_ext = service
        .execute_command(
            "launch",
            &json!({"url": "https://example.com/via-ext"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(reused_ext["already_running"], true);
    assert_eq!(reused_ext["connection_mode"], "bifrost_extension");
    assert_eq!(reused_ext["endpoint"], "extension://bifrost_extension");
    assert_eq!(reused_ext["profile_mode"], "default");
    assert_eq!(reused_ext["tab_id"], "ext_tab_42");
    assert_eq!(reused_ext["url"], "https://example.com/via-ext");
    let _ = std::fs::remove_file(&ep_file);

    // 7. Launching with no running browser: default mode omits `--user-data-dir`, isolated mode passes `--user-data-dir`.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        *service.active_ports_override.lock() = Some(Vec::new());

        let argv_default = dir.path().join("argv-default.txt");
        let exe_default = dir.path().join("mock-default-chrome.sh");
        std::fs::write(
            &exe_default,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{0}.tmp\" && mv \"{0}.tmp\" \"{0}\"\n",
                argv_default.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&exe_default, std::fs::Permissions::from_mode(0o755)).unwrap();

        let free_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let default_launch_port = free_l.local_addr().unwrap().port();
        drop(free_l);

        let argv_default_wait = argv_default.clone();
        tokio::spawn(async move {
            for _ in 0..200 {
                if argv_default_wait.exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            if let Ok(l) = TcpListener::bind(format!("127.0.0.1:{default_launch_port}")).await {
                if let Ok((mut sock, _)) = l.accept().await {
                    let mut buf = [0u8; 512];
                    let _ = sock.read(&mut buf).await;
                    let body = r#"{"Browser":"DefaultProfileChrome/149","Protocol-Version":"1.3"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            }
        });

        cfg.browser_use.managed_cdp_port = default_launch_port;
        cfg.browser_use.preferred_browser = exe_default.display().to_string();
        cfg.browser_use.use_bifrost_proxy = false;

        let launched_default = service
            .execute_command(
                "launch",
                &json!({"profile_directory": "Profile 1"}),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(launched_default["already_running"], false);
        assert_eq!(launched_default["profile_mode"], "default");
        assert_eq!(launched_default["profile_directory"], "Profile 1");
        assert!(service.managed_child.lock().is_none());
        let dumped_default = std::fs::read_to_string(&argv_default).unwrap();
        assert!(!dumped_default.contains("--user-data-dir="));
        assert!(dumped_default.contains("--profile-directory=Profile 1"));
        assert!(!dir.path().join("browser-profile").exists());

        // Timeout in default-profile mode must NOT store/kill managed_child and must return actionable guidance.
        let dead_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_port = dead_l.local_addr().unwrap().port();
        drop(dead_l);
        cfg.browser_use.managed_cdp_port = dead_port;
        let err = service
            .launch_browser_with_poll(
                &cfg,
                dir.path(),
                BrowserLaunchOptions::default(),
                1,
                Duration::from_millis(10),
            )
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("default profile"));
        assert!(msg.contains("--isolated-profile"));
        assert!(service.managed_child.lock().is_none());

        // Explicit isolated profile with custom `--profile-dir` creates that dir and passes `--user-data-dir=`.
        let argv_iso = dir.path().join("argv-isolated.txt");
        let exe_iso = dir.path().join("mock-isolated-chrome.sh");
        std::fs::write(
            &exe_iso,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{0}.tmp\" && mv \"{0}.tmp\" \"{0}\"\nsleep 2\n",
                argv_iso.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&exe_iso, std::fs::Permissions::from_mode(0o755)).unwrap();

        let iso_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let iso_port = iso_l.local_addr().unwrap().port();
        drop(iso_l);
        let argv_iso_wait = argv_iso.clone();
        tokio::spawn(async move {
            for _ in 0..200 {
                if argv_iso_wait.exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            if let Ok(l) = TcpListener::bind(format!("127.0.0.1:{iso_port}")).await {
                if let Ok((mut sock, _)) = l.accept().await {
                    let mut buf = [0u8; 512];
                    let _ = sock.read(&mut buf).await;
                    let body = r#"{"Browser":"IsolatedChrome/149","Protocol-Version":"1.3"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            }
        });

        let custom_profile = dir.path().join("my-clean-profile");
        cfg.browser_use.managed_cdp_port = iso_port;
        cfg.browser_use.preferred_browser = exe_iso.display().to_string();
        let launched_iso = service
            .execute_command(
                "launch",
                &json!({"isolated_profile": true, "profile_dir": custom_profile.display().to_string()}),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(launched_iso["already_running"], false);
        assert_eq!(launched_iso["profile_mode"], "isolated");
        assert_eq!(
            launched_iso["profile_dir"],
            custom_profile.display().to_string()
        );
        assert!(custom_profile.is_dir());
        let dumped_iso = std::fs::read_to_string(&argv_iso).unwrap();
        assert!(dumped_iso.contains(&format!("--user-data-dir={}", custom_profile.display())));
        service.terminate_managed_child();
    }
}
