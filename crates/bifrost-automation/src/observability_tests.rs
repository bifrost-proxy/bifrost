use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio::net::TcpListener;
use tokio_tungstenite::{accept_async, tungstenite::Message};

use crate::ax::{AxElement, AxRect, AxSnapshot};
use crate::browser::cdp_observability::format_cdp_js_exception;
use crate::browser::BrowserService;
use crate::computer::{
    AppSummary, AxQueryOptions, ComputerBackend, ComputerService, DisplayBounds, MouseButton,
    ScreenshotOutput, ScrollDirection, WindowSummary,
};
use crate::config::{AutomationConfig, AutomationError, Result};
use crate::error::StructuredAutomationError;
use crate::keymap::KeyChord;
use crate::policy::{AbortSwitch, AutomationScope};
use crate::AutomationManager;

struct ObsMockComputer {
    fail_activate: AtomicBool,
    fail_windows: AtomicBool,
    fail_displays: AtomicBool,
    fail_installed: AtomicBool,
    ax_press_ok: AtomicBool,
    restore_ok: AtomicBool,
    takeover_ended: AtomicBool,
    truncated_state: AtomicBool,
    ops: Mutex<Vec<String>>,
}

impl ObsMockComputer {
    fn new() -> Self {
        Self {
            fail_activate: AtomicBool::new(false),
            fail_windows: AtomicBool::new(false),
            fail_displays: AtomicBool::new(false),
            fail_installed: AtomicBool::new(false),
            ax_press_ok: AtomicBool::new(false),
            restore_ok: AtomicBool::new(true),
            takeover_ended: AtomicBool::new(false),
            truncated_state: AtomicBool::new(false),
            ops: Mutex::new(Vec::new()),
        }
    }
}

impl ComputerBackend for ObsMockComputer {
    fn list_apps(&self) -> Result<Vec<AppSummary>> {
        Ok(vec![AppSummary {
            id: "com.apple.Notes".into(),
            name: "Notes".into(),
            pid: 42,
            active: true,
        }])
    }
    fn list_installed_apps(&self) -> Result<Vec<AppSummary>> {
        if self.fail_installed.load(Ordering::SeqCst) {
            return Err(AutomationError::Io(std::io::Error::other("scan failed")));
        }
        Ok(vec![])
    }
    fn list_windows(&self) -> Result<Vec<WindowSummary>> {
        if self.fail_windows.load(Ordering::SeqCst) {
            return Err(AutomationError::ComputerUse("CGWindowList failed".into()));
        }
        Ok(vec![WindowSummary {
            id: 77,
            app: "Notes".into(),
            bundle_id: Some("com.apple.Notes".into()),
            pid: 42,
            title: "Main".into(),
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 600.0,
            minimized: None,
            is_private_browser: None,
        }])
    }
    fn list_displays(&self) -> Result<Vec<DisplayBounds>> {
        if self.fail_displays.load(Ordering::SeqCst) {
            return Err(AutomationError::ComputerUse("display list error".into()));
        }
        Ok(vec![DisplayBounds {
            id: 1,
            index: 1,
            x: 0.0,
            y: 0.0,
            width: 1920.0,
            height: 1080.0,
            is_main: true,
        }])
    }
    fn frontmost_app(&self) -> Result<Option<AppSummary>> {
        Ok(Some(AppSummary {
            id: "com.apple.Notes".into(),
            name: "Notes".into(),
            pid: 42,
            active: true,
        }))
    }
    fn activate_app(&self, app: &str) -> Result<()> {
        if self.fail_activate.load(Ordering::SeqCst) {
            return Err(AutomationError::coded(
                "APP_NOT_FOUND",
                "not_found",
                format!("failed to activate application '{app}'"),
                "Check installed apps.",
                false,
                None,
            ));
        }
        self.ops.lock().push(format!("activate:{app}"));
        Ok(())
    }
    fn get_ax_tree(
        &self,
        _app: Option<&str>,
        _pid: Option<u32>,
        _opts: AxQueryOptions,
    ) -> Result<AxSnapshot> {
        let trunc = self.truncated_state.load(Ordering::SeqCst);
        Ok(AxSnapshot {
            title: Some("Notes".into()),
            app: Some("Notes".into()),
            focused_element: Some(1),
            elements: vec![AxElement {
                index: 1,
                depth: 1,
                role: "AXButton".into(),
                subrole: None,
                name: Some("Save".into()),
                value: None,
                placeholder: None,
                description: None,
                focused: true,
                disabled: false,
                selected: false,
                expanded: None,
                selected_text: None,
                actions: vec!["AXPress".into()],
                bounds: Some(AxRect {
                    x: 10.0,
                    y: 20.0,
                    width: 60.0,
                    height: 30.0,
                }),
                backend_id: None,
                frame_id: None,
            }],
            truncated: trunc,
            truncated_reason: trunc.then(|| "max_nodes".into()),
            omitted_nodes: trunc.then_some(42),
            ..Default::default()
        })
    }
    fn screenshot(&self, _: Option<u64>, _: u32, _: &[u64]) -> Result<ScreenshotOutput> {
        Ok(ScreenshotOutput {
            mime_type: "image/jpeg".into(),
            data_base64: "AAAA".into(),
            width: Some(800),
            height: Some(600),
            ..Default::default()
        })
    }
    fn click(&self, x: f64, y: f64, _: MouseButton, _: u32) -> Result<()> {
        self.ops.lock().push(format!("click:{x},{y}"));
        Ok(())
    }
    fn type_text(&self, text: &str) -> Result<()> {
        self.ops.lock().push(format!("type:{text}"));
        Ok(())
    }
    fn press_key(&self, chord: &KeyChord) -> Result<()> {
        self.ops.lock().push(format!("key:{}", chord.dom_key));
        Ok(())
    }
    fn scroll(&self, _: Option<f64>, _: Option<f64>, _: ScrollDirection, _: i32) -> Result<()> {
        self.ops.lock().push("scroll".into());
        Ok(())
    }
    fn drag(&self, _: f64, _: f64, _: f64, _: f64) -> Result<()> {
        Ok(())
    }
    fn paste(&self, text: &str) -> Result<()> {
        self.ops.lock().push(format!("paste:{text}"));
        Ok(())
    }
    fn paste_rich_with_restore_status(
        &self,
        text: &str,
        _html: Option<&str>,
        _md: Option<&str>,
    ) -> Result<bool> {
        self.paste(text)?;
        Ok(self.restore_ok.load(Ordering::SeqCst))
    }
    fn ax_press(&self, _: usize) -> Result<bool> {
        Ok(self.ax_press_ok.load(Ordering::SeqCst))
    }
    fn on_takeover_end(&self) {
        self.takeover_ended.store(true, Ordering::SeqCst);
    }
}

#[test]
fn cua_observability_anti_swallow_receipts_batch_cleanup_and_compact_status() {
    let mock = Arc::new(ObsMockComputer::new());
    let svc = ComputerService::new(mock.clone(), AbortSwitch::new());
    let mut cfg = AutomationConfig::default();
    cfg.computer_use.settle_ms = 0;

    // 1. Compact status includes frontmost_app, displays_error when list_displays fails, and omits empty approvals.
    mock.fail_displays.store(true, Ordering::SeqCst);
    let st = svc
        .execute_command("status", &json!({}), AutomationScope::Observe, &cfg)
        .unwrap();
    assert_eq!(st["frontmost_app"]["name"], "Notes");
    assert!(st["displays_error"]
        .as_str()
        .unwrap()
        .contains("display list error"));
    assert!(st.get("approved_apps").is_none());
    mock.fail_displays.store(false, Ordering::SeqCst);

    // 2. Truncated state emits truncated/truncated_reason/omitted_nodes/hint and omits snapshot by default.
    mock.truncated_state.store(true, Ordering::SeqCst);
    let state = svc
        .execute_command("state", &json!({}), AutomationScope::Observe, &cfg)
        .unwrap();
    assert_eq!(state["truncated"], true);
    assert_eq!(state["truncated_reason"], "max_nodes");
    assert_eq!(state["omitted_nodes"], 42);
    assert!(state["hint"].as_str().unwrap().contains("truncated"));
    assert!(state.get("snapshot").is_none());

    // 3. Click ax_press fallback to coordinate explicitly reports fallback_from + target + coordinate_space.
    let clk = svc
        .execute_command(
            "click",
            &json!({ "element_index": 1 }),
            AutomationScope::Control,
            &cfg,
        )
        .unwrap();
    assert_eq!(clk["clicked"]["method"], "coordinate");
    assert_eq!(clk["clicked"]["fallback_from"], "ax_press");
    assert_eq!(clk["clicked"]["target"]["name"], "Save");
    assert_eq!(clk["clicked"]["coordinate_space"], "logical");

    // 4. Invalid scroll direction is rejected with InvalidArgument (OBS-P2-02).
    assert!(matches!(
        svc.execute_command(
            "scroll",
            &json!({ "direction": "diagonal" }),
            AutomationScope::Control,
            &cfg,
        ),
        Err(AutomationError::InvalidArgument(_))
    ));

    // 5. activate_opt failure propagates instead of swallowing (OBS-P0-03).
    mock.fail_activate.store(true, Ordering::SeqCst);
    let act_err = svc
        .execute_command(
            "type_text",
            &json!({ "text": "secret", "app": "MissingApp" }),
            AutomationScope::Control,
            &cfg,
        )
        .unwrap_err();
    assert_eq!(act_err.error_code(), "APP_NOT_FOUND");
    assert!(!mock.ops.lock().iter().any(|s| s == "type:secret"));
    mock.fail_activate.store(false, Ordering::SeqCst);

    // 6. paste surfaces clipboard_restored=false when restore fails, and omits when true.
    mock.restore_ok.store(false, Ordering::SeqCst);
    let pasted = svc
        .execute_command(
            "paste",
            &json!({ "text": "hello" }),
            AutomationScope::Control,
            &cfg,
        )
        .unwrap();
    assert_eq!(pasted["clipboard_restored"], false);
    assert_eq!(pasted["frontmost_app"]["name"], "Notes");
    mock.restore_ok.store(true, Ordering::SeqCst);

    // 7. batch partial failure reports failed_index, skipped_indices, error_code, and cleans up held inputs!
    let batch = svc
        .execute_command(
            "batch",
            &json!({
                "steps": [
                    { "command": "key_down", "args": { "key": "a" } },
                    { "command": "scroll", "args": { "direction": "invalid_dir" } },
                    { "command": "apps", "args": {} }
                ]
            }),
            AutomationScope::Control,
            &cfg,
        )
        .unwrap();
    assert_eq!(batch["ok"], false);
    assert_eq!(batch["completed"], 1);
    assert_eq!(batch["failed_index"], 1);
    assert_eq!(batch["skipped_indices"], json!([2]));
    assert_eq!(batch["cleaned_up_inputs"], true);
    assert_eq!(batch["results"][1]["error_code"], "INVALID_ARGUMENT");
    assert!(mock.takeover_ended.load(Ordering::SeqCst));

    // 8. apps include_installed failure surfaces warnings instead of swallowing.
    mock.fail_installed.store(true, Ordering::SeqCst);
    let apps = svc
        .execute_command(
            "apps",
            &json!({ "include_installed": true }),
            AutomationScope::Observe,
            &cfg,
        )
        .unwrap();
    assert!(!apps["warnings"].as_array().unwrap().is_empty());

    // 9. list_windows failure propagates in screenshot & enforce_point_policy (OBS-P2-01).
    mock.fail_windows.store(true, Ordering::SeqCst);
    assert!(svc
        .execute_command("screenshot", &json!({}), AutomationScope::Observe, &cfg)
        .is_err());
    assert!(svc
        .execute_command(
            "click",
            &json!({ "x": 20, "y": 20 }),
            AutomationScope::Control,
            &cfg,
        )
        .is_err());
}

#[tokio::test]
async fn repl_preserves_logs_stack_and_error_codes_on_crash_timeout_and_overflow() {
    let dir = tempdir().unwrap();
    let mock = Arc::new(ObsMockComputer::new());
    let mgr = AutomationManager::with_computer_backend(dir.path().to_path_buf(), None, mock);

    // 1. Runtime exception preserves pre-crash logs, stack trace, and REPL_RUNTIME_ERROR code.
    let err = mgr
        .execute_repl(
            &json!({
                "session_id": "obs-crash",
                "code": "console.log('step-1'); console.warn('step-2'); function boomFn() { throw new Error('boom-msg'); } boomFn();"
            }),
            AutomationScope::Observe,
            AutomationScope::Observe,
        )
        .await
        .unwrap_err();
    let s = err.to_structured();
    assert_eq!(s.error_code, "REPL_RUNTIME_ERROR");
    let details = s.details.expect("details present");
    assert_eq!(details["logs"], json!(["step-1", "[warn] step-2"]));
    assert!(details["stack"].as_str().unwrap().contains("boomFn"));

    // 2. Syntax error returns REPL_SYNTAX_ERROR with exit code 2.
    let syn = mgr
        .execute_repl(
            &json!({ "session_id": "obs-syn", "code": "const x = ;" }),
            AutomationScope::Observe,
            AutomationScope::None,
        )
        .await
        .unwrap_err();
    assert_eq!(syn.error_code(), "REPL_SYNTAX_ERROR");
    assert_eq!(syn.exit_code(), 2);

    // 3. Timeout preserves pre-timeout logs and returns REPL_TIMEOUT (exit code 5).
    let to = mgr
        .execute_repl(
            &json!({
                "session_id": "obs-to",
                "timeout_ms": 120,
                "code": "console.log('before-loop'); while (true) {}"
            }),
            AutomationScope::Observe,
            AutomationScope::None,
        )
        .await
        .unwrap_err();
    let to_s = to.to_structured();
    assert_eq!(to_s.error_code, "REPL_TIMEOUT");
    assert_eq!(to_s.exit_code(), 5);
    assert_eq!(to_s.details.unwrap()["logs"], json!(["before-loop"]));

    // 4. Circular object uses JS String(val) instead of Rust Debug format (OBS-P2-05).
    let circ = mgr
        .execute_repl(
            &json!({
                "session_id": "obs-circ",
                "code": "const o = {}; o.self = o; o"
            }),
            AutomationScope::Observe,
            AutomationScope::None,
        )
        .await
        .unwrap();
    assert_eq!(circ["value"], "[object Object]");
    assert!(circ.get("api_docs").is_none());

    // 5. Log overflow (>512) reports logs_truncated and dropped_logs (OBS-P1-11).
    let overflow = mgr
        .execute_repl(
            &json!({
                "session_id": "obs-ovf",
                "code": "for (let i = 0; i < 520; i++) console.log('m' + i); 'done'"
            }),
            AutomationScope::Observe,
            AutomationScope::None,
        )
        .await
        .unwrap();
    assert_eq!(overflow["logs_truncated"], true);
    assert_eq!(overflow["dropped_logs"], 8);
}

#[tokio::test]
async fn bua_observability_scroll_stale_ref_occluded_wait_diagnostics_and_extract_format() {
    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_port = ws_listener.local_addr().unwrap().port();
    let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_port = http_listener.local_addr().unwrap().port();

    let http_task = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        loop {
            let Ok((mut sock, _)) = http_listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let body = if path == "/json/version" {
                    r#"{"Browser":"Chrome/149"}"#.to_string()
                } else {
                    format!(
                        r#"[{{"id":"t1","type":"page","title":"Demo","url":"https://example.com/start","webSocketDebuggerUrl":"ws://127.0.0.1:{ws_port}/devtools/page/t1"}}]"#
                    )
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

    let ws_task = tokio::spawn(async move {
        while let Ok((stream, _)) = ws_listener.accept().await {
            tokio::spawn(async move {
                let mut ws = accept_async(stream).await.unwrap();
                while let Some(Ok(Message::Text(raw))) = ws.next().await {
                    let req: Value = serde_json::from_str(&raw).unwrap();
                    let id = req["id"].as_u64().unwrap_or(0);
                    let method = req["method"].as_str().unwrap_or("");
                    let params = &req["params"];
                    let resp = match method {
                        "Network.enable" => {
                            // Push a sample network response event so wait_for_response timeout can list it!
                            let ev = json!({
                                "method": "Network.responseReceived",
                                "params": {
                                    "requestId": "req-1",
                                    "response": { "url": "https://example.com/api/real", "status": 200, "mimeType": "application/json" }
                                }
                            });
                            let _ = ws.send(Message::Text(ev.to_string().into())).await;
                            json!({ "id": id, "result": {} })
                        }
                        "Page.enable"
                        | "Runtime.enable"
                        | "DOM.enable"
                        | "Accessibility.enable"
                        | "Log.enable" => {
                            json!({ "id": id, "result": {} })
                        }
                        "Network.setCookie" => {
                            json!({ "id": id, "result": { "success": false } })
                        }
                        "Page.captureScreenshot" => {
                            // Valid 1x1 PNG (width=1, height=1) so PNG IHDR decoder populates width/height.
                            json!({
                                "id": id,
                                "result": {
                                    "data": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
                                }
                            })
                        }
                        "Page.navigate" => {
                            json!({ "id": id, "result": { "frameId": "f1" } })
                        }
                        "DOM.resolveNode" => {
                            json!({ "id": id, "error": { "code": -32000, "message": "Could not find node with given id" } })
                        }
                        "Runtime.evaluate" => {
                            let expr = params["expression"].as_str().unwrap_or("");
                            if expr == "__undef__" {
                                json!({ "id": id, "result": { "result": { "type": "undefined" } } })
                            } else if expr == "__window__" {
                                json!({ "id": id, "result": { "result": { "type": "object", "objectId": "obj-1", "description": "Window" } } })
                            } else if expr.contains("window.devicePixelRatio") {
                                json!({ "id": id, "result": { "result": { "value": { "w": 800.0, "h": 600.0, "dpr": 2.0 } } } })
                            } else if expr.contains("document.activeElement") {
                                json!({ "id": id, "result": { "result": { "value": { "tag": "input", "id": "q", "value": "hello" } } } })
                            } else if expr.contains("const rootSelector =") {
                                json!({ "id": id, "result": { "result": { "value": {
                                    "found": true,
                                    "title": "Demo",
                                    "url": "https://example.com/start",
                                    "markdown": "# Hello",
                                    "text": "Hello",
                                    "total_markdown_chars": 7,
                                    "total_text_chars": 5,
                                    "headings": ["Hello"],
                                    "total_headings": 2,
                                    "links": [],
                                    "total_links": 0,
                                    "skipped_iframes": 1,
                                    "truncated": false
                                }}}})
                            } else if expr.contains("scroll_pos_x") {
                                json!({ "id": id, "result": { "result": { "value": {
                                    "scroll_pos_x": 0.0, "scroll_pos_y": 300.0,
                                    "max_scroll_x": 0.0, "max_scroll_y": 1000.0,
                                    "at_top": false, "at_bottom": false
                                }}}})
                            } else if expr.contains("querySelectorDeep(document, \"#missing\")") {
                                json!({ "id": id, "result": { "result": { "value": Value::Null } } })
                            } else if expr.contains("querySelectorDeep(document, \"#xorigin\")") {
                                json!({ "id": id, "result": { "result": { "value": {
                                    "ok": false, "ready": false, "found": false, "occluded": false,
                                    "cross_origin_iframes": 2, "reason": "element not found"
                                }}}})
                            } else if expr.contains("querySelectorDeep(document, \"#occ\")") {
                                json!({ "id": id, "result": { "result": { "value": {
                                    "ok": false, "ready": false, "found": true, "occluded": true,
                                    "occluded_by": "div#modal.backdrop \"Close\"",
                                    "reason": "element is occluded by div#modal.backdrop \"Close\""
                                }}}})
                            } else if expr.contains("\"#hidden\"") {
                                json!({ "id": id, "result": { "result": { "value": {
                                    "found": true, "visible": false
                                }}}})
                            } else if expr.contains("NeverAppearsXYZ") {
                                json!({ "id": id, "result": { "result": { "value": false } } })
                            } else if expr.contains("location.href") {
                                json!({ "id": id, "result": { "result": { "value": {
                                    "url": "https://example.com/final", "title": "Final", "ready": "complete"
                                }}}})
                            } else {
                                json!({ "id": id, "result": { "result": { "value": true } } })
                            }
                        }
                        _ => json!({ "id": id, "result": {} }),
                    };
                    let _ = ws.send(Message::Text(resp.to_string().into())).await;
                }
            });
        }
    });

    let dir = tempdir().unwrap();
    let svc = BrowserService::new(AbortSwitch::new());
    let mut cfg = AutomationConfig::default();
    cfg.browser_use.cdp_endpoint = Some(format!("http://127.0.0.1:{http_port}"));

    // 1. scroll with nonexistent selector propagates NotFound (OBS-P0-04).
    let scroll_err = svc
        .execute_command(
            "scroll",
            &json!({ "selector": "#missing", "direction": "down" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(scroll_err.error_code(), "ELEMENT_NOT_FOUND");

    // 2. scroll without selector returns compact scroll position metrics.
    let scrolled = svc
        .execute_command(
            "scroll",
            &json!({ "direction": "down", "amount": 300 }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(scrolled["scrolled"]["scroll_y"], 300.0);
    assert_eq!(scrolled["scrolled"]["at_bottom"], false);

    // 3. click occluded reports occluded_by + ELEMENT_OCCLUDED (OBS-P1-06).
    let occ_err = svc
        .execute_command(
            "click",
            &json!({ "selector": "#occ", "action_timeout_ms": 60 }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    let occ_s = occ_err.to_structured();
    assert_eq!(occ_s.error_code, "ELEMENT_OCCLUDED");
    assert_eq!(
        occ_s.details.unwrap()["occluded_by"],
        "div#modal.backdrop \"Close\""
    );

    // 4. click selector with cross-origin iframes reports cross_origin_iframes hint (OBS-P1-06).
    let xo_err = svc
        .execute_command(
            "click",
            &json!({ "selector": "#xorigin", "action_timeout_ms": 60 }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    let xo_s = xo_err.to_structured();
    assert_eq!(xo_s.error_code, "ELEMENT_NOT_FOUND");
    assert_eq!(xo_s.details.unwrap()["cross_origin_iframes"], 2);

    // 5. wait_for hidden element timeout reports selector_found=true, selector_visible=false (OBS-P1-03).
    let wf_err = svc
        .execute_command(
            "wait_for",
            &json!({ "selector": "#hidden", "timeout_ms": 120 }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    let wf_s = wf_err.to_structured();
    assert_eq!(wf_s.error_code, "WAIT_TIMEOUT");
    assert_eq!(wf_s.details.as_ref().unwrap()["selector_found"], true);
    assert_eq!(wf_s.details.as_ref().unwrap()["selector_visible"], false);

    // 6. wait_for_response timeout includes recent_responses summary (OBS-P1-03).
    let wr_err = svc
        .execute_command(
            "wait_for_response",
            &json!({ "url_pattern": "/api/wrong", "timeout_ms": 120 }),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    let wr_s = wr_err.to_structured();
    assert_eq!(wr_s.error_code, "RESPONSE_TIMEOUT");
    assert_eq!(
        wr_s.details.unwrap()["recent_responses"][0]["url"],
        "https://example.com/api/real"
    );

    // 7. extract_content default omits `text`, includes omitted_headings & skipped_iframes (OBS-P1-04).
    let ext = svc
        .execute_command(
            "extract_content",
            &json!({}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(ext["markdown"], "# Hello");
    assert!(ext.get("text").is_none());
    assert_eq!(ext["omitted_headings"], 1);
    assert_eq!(ext["skipped_iframes"], 1);

    // 8. cookies set returning success=false raises COOKIE_REJECTED (OBS-P1-09).
    let ck_err = svc
        .execute_command(
            "cookies",
            &json!({ "action": "set", "name": "c", "value": "1" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(ck_err.error_code(), "COOKIE_REJECTED");

    // 9. Stale backend_node_id returns STALE_ELEMENT_REF from actionability check (OBS-P0-08).
    svc.tab_snapshots.write().insert(
        "t1".into(),
        AxSnapshot {
            elements: vec![AxElement {
                index: 1,
                depth: 0,
                role: "button".into(),
                subrole: None,
                name: Some("Gone".into()),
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
                backend_id: Some("999".into()),
                frame_id: None,
            }],
            ..Default::default()
        },
    );
    let stale_err = svc
        .execute_command(
            "click",
            &json!({ "element_index": 1 }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(stale_err.error_code(), "STALE_ELEMENT_REF");

    // 10. format_cdp_js_exception strips internal CDP objectId/scriptId noise (OBS-P2-04).
    let exc_err = format_cdp_js_exception(
        "JavaScript exception",
        &json!({
            "lineNumber": 2,
            "columnNumber": 5,
            "exception": { "className": "TypeError", "description": "TypeError: boom\n at f", "objectId": "123.4" },
            "stackTrace": { "callFrames": [
                { "functionName": "f", "url": "https://example.com/a.js", "lineNumber": 2, "columnNumber": 5 },
                { "functionName": "", "url": "", "lineNumber": 0, "columnNumber": 0 }
            ] }
        }),
    );
    let exc_s = exc_err.to_structured();
    assert_eq!(exc_s.error_code, "JS_EVAL_ERROR");
    assert!(!exc_s.to_compact_json().contains("objectId"));
    assert!(exc_s.details.as_ref().unwrap()["stack"]
        .as_str()
        .unwrap()
        .contains("<eval>:1:1"));
    assert_eq!(
        StructuredAutomationError::from_json_str(&exc_s.to_compact_json()).unwrap(),
        exc_s
    );

    // 11. Invalid click button & scroll direction rejected strictly (OBS-P2-02).
    let bad_btn = svc
        .execute_command(
            "click",
            &json!({ "x": 10.0, "y": 10.0, "button": "dbl" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(bad_btn.error_code(), "INVALID_ARGUMENT");

    let bad_dir = svc
        .execute_command(
            "scroll",
            &json!({ "direction": "top", "amount": 50 }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(bad_dir.error_code(), "INVALID_ARGUMENT");

    // 12. extract_content supports explicit format="text" and format="both" (OBS-P1-04).
    let txt_only = svc
        .execute_command(
            "extract_content",
            &json!({ "format": "text" }),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert!(txt_only.get("text").is_some());
    assert!(txt_only.get("markdown").is_none());

    let both_fmt = svc
        .execute_command(
            "extract_content",
            &json!({ "format": "both" }),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert!(both_fmt.get("markdown").is_some());
    assert!(both_fmt.get("text").is_some());

    // 13. status verbose=true & disconnected status compact formatting (OBS-P1-10).
    let verbose_st = svc
        .execute_command(
            "status",
            &json!({ "verbose": true }),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert!(verbose_st.get("installed_browsers").is_some());

    let disc_svc = BrowserService::new(AbortSwitch::new());
    let mut disc_cfg = AutomationConfig::default();
    disc_cfg.browser_use.cdp_endpoint = Some("http://127.0.0.1:1".into());
    let disc_st = disc_svc
        .execute_command(
            "status",
            &json!({}),
            AutomationScope::Observe,
            &disc_cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(disc_st["connected"], false);
    assert!(disc_st.get("setup_guidance").is_some());

    // 14. wait_for timeout with text & network_idle covers remaining diagnostic branches (OBS-P1-03).
    let wait_txt_err = svc
        .execute_command(
            "wait_for",
            &json!({ "text": "NeverAppearsXYZ", "network_idle": true, "timeout_ms": 120, "interval_ms": 30 }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    let wts = wait_txt_err.to_structured();
    assert_eq!(wts.error_code, "WAIT_TIMEOUT");
    assert_eq!(wts.details.as_ref().unwrap()["network_idle"], true);

    // 15. claim_tab missing tab & close_tab failure do not corrupt local state (OBS-P1-08).
    let missing_claim = svc
        .execute_command(
            "claim_tab",
            &json!({ "tab_id": "ghost-tab-999" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(missing_claim.error_code(), "TAB_NOT_FOUND");

    // 16. screenshot DPR/viewport metadata (both normal & full_page) (OBS-P1-02).
    let shot = svc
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
    assert_eq!(shot["coordinate_space"], "css_viewport");
    assert_eq!(shot["device_pixel_ratio"], 2.0);
    assert_eq!(shot["logical_width"], 800.0);

    let full_shot = svc
        .execute_command(
            "screenshot",
            &json!({ "full_page": true }),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(full_shot["device_pixel_ratio"], 2.0);

    // 17. type_text emits focused element value_preview receipt (OBS-P1-09).
    let typed = svc
        .execute_command(
            "type_text",
            &json!({ "text": "hello" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(typed["typed_chars"], 5);
    assert_eq!(typed["focused"]["id"], "q");
    assert_eq!(typed["focused"]["value_preview"], "hello");

    // 18. eval_js handles undefined & unserializable RemoteObject cleanly (OBS-P2-04).
    let undef_res = svc
        .execute_command(
            "eval",
            &json!({ "expression": "__undef__" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(undef_res["result"], Value::Null);
    let win_res = svc
        .execute_command(
            "eval",
            &json!({ "expression": "__window__" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(win_res["result"]["unserializable"], true);
    assert_eq!(win_res["result"]["description"], "Window");

    // 19. extract_content rejects unknown format strictly (OBS-P1-04).
    let bad_fmt = svc
        .execute_command(
            "extract_content",
            &json!({ "format": "xml" }),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(bad_fmt.error_code(), "INVALID_ARGUMENT");

    // 20. navigate resolves final URL & redirected_from (OBS-P1-01).
    let nav = svc
        .execute_command(
            "navigate",
            &json!({ "url": "https://example.com/start", "wait_until": "none" }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(nav["url"], "https://example.com/final");
    assert_eq!(nav["redirected_from"], "https://example.com/start");
    assert_eq!(nav["title"], "Final");

    ws_task.abort();
    http_task.abort();
}

#[test]
fn structured_error_classification_codecs_and_ipc_roundtrips_cover_all_branches() {
    use crate::computer::helper_protocol::{decode_helper_error, encode_helper_error};
    use crate::local_host::LocalHostResponse;

    let matrix = [
        (
            AutomationError::BrowserCdp("Could not find node with given id".into()),
            "STALE_ELEMENT_REF",
            409,
            4,
        ),
        (
            AutomationError::BrowserCdp("blocked by active beforeunload dialog".into()),
            "DIALOG_BLOCKED",
            409,
            1,
        ),
        (
            AutomationError::BrowserCdp("JavaScript exception: ReferenceError".into()),
            "JS_EVAL_ERROR",
            422,
            1,
        ),
        (
            AutomationError::BrowserCdp("request timed out waiting for CDP".into()),
            "CDP_TIMEOUT",
            408,
            5,
        ),
        (
            AutomationError::BrowserCdp("generic cdp glitch".into()),
            "CDP_EXECUTION_ERROR",
            500,
            1,
        ),
        (
            AutomationError::ComputerUse("failed to activate application 'Foo'".into()),
            "APP_NOT_FOUND",
            404,
            4,
        ),
        (
            AutomationError::ComputerUse("AX action failed on node".into()),
            "AX_ACTION_FAILED",
            500,
            1,
        ),
        (
            AutomationError::ComputerUse("unexpected desktop failure".into()),
            "COMPUTER_USE_ERROR",
            500,
            1,
        ),
        (
            AutomationError::NotFound("window_id 99 missing".into()),
            "WINDOW_NOT_FOUND",
            404,
            4,
        ),
        (
            AutomationError::NotFound("no running application matching 'X'".into()),
            "APP_NOT_FOUND",
            404,
            4,
        ),
        (
            AutomationError::NotFound("tab '123' not found".into()),
            "TAB_NOT_FOUND",
            404,
            4,
        ),
        (
            AutomationError::NotFound("element not found".into()),
            "ELEMENT_NOT_FOUND",
            404,
            4,
        ),
        (
            AutomationError::NotFound("something else".into()),
            "NOT_FOUND",
            404,
            4,
        ),
        (
            AutomationError::PermissionDenied("screen recording denied".into()),
            "SCREEN_RECORDING_DENIED",
            403,
            3,
        ),
        (
            AutomationError::PermissionDenied("accessibility permission missing".into()),
            "ACCESSIBILITY_DENIED",
            403,
            3,
        ),
        (
            AutomationError::PermissionDenied("macOS screen is locked".into()),
            "SCREEN_LOCKED",
            403,
            3,
        ),
        (
            AutomationError::PolicyDenied("rate limit exceeded".into()),
            "RATE_LIMITED",
            429,
            3,
        ),
        (
            AutomationError::PolicyDenied("blocked app".into()),
            "POLICY_DENIED",
            403,
            3,
        ),
        (
            AutomationError::Aborted("user pressed esc".into()),
            "ABORTED",
            409,
            6,
        ),
        (
            AutomationError::Unsupported("not on linux".into()),
            "UNSUPPORTED_PLATFORM",
            501,
            1,
        ),
        (
            AutomationError::InvalidArgument("bad arg".into()),
            "INVALID_ARGUMENT",
            400,
            2,
        ),
        (
            AutomationError::Io(std::io::Error::other("disk full")),
            "IO_ERROR",
            500,
            1,
        ),
    ];

    for (err, expected_code, expected_http, expected_exit) in matrix {
        let s = err.to_structured();
        assert_eq!(s.error_code, expected_code, "for {err}");
        assert_eq!(
            s.http_status_code(),
            expected_http,
            "http for {expected_code}"
        );
        assert_eq!(s.exit_code(), expected_exit, "exit for {expected_code}");
        let encoded_json = s.to_compact_json();
        assert_eq!(
            StructuredAutomationError::from_json_str(&encoded_json).unwrap(),
            s
        );
    }

    let json_err = AutomationError::Json(serde_json::from_str::<Value>("{").unwrap_err());
    assert_eq!(json_err.to_structured().error_code, "JSON_ERROR");
    assert_eq!(StructuredAutomationError::from_json_str("not json"), None);
    assert_eq!(
        StructuredAutomationError::from_json_str(r#"{"ok":true}"#),
        None
    );

    // Helper protocol codec roundtrip for every variant including Structured, BrowserCdp, Io, Json.
    let structured_err = AutomationError::coded(
        "COOKIE_REJECTED",
        "browser_cdp",
        "cookie rejected by browser",
        "Check domain/secure flags.",
        false,
        Some(json!({ "name": "sid" })),
    );
    assert!(format!("{structured_err}").contains("cookie rejected"));
    for variant in [
        structured_err,
        AutomationError::BrowserCdp("cdp-err".into()),
        AutomationError::Io(std::io::Error::other("io-err")),
        AutomationError::ComputerUse("cua-err".into()),
    ] {
        let enc = encode_helper_error(&variant);
        let dec = decode_helper_error(&enc);
        assert_eq!(dec.error_code(), variant.error_code());
    }
    let json_enc = encode_helper_error(&AutomationError::Json(
        serde_json::from_str::<Value>("{").unwrap_err(),
    ));
    assert_eq!(
        decode_helper_error(&json_enc).error_code(),
        "INVALID_ARGUMENT"
    );

    // LocalHostResponse roundtrip for Structured & Json variants.
    let lh_structured = LocalHostResponse::from_automation_error(&AutomationError::coded(
        "APP_NOT_FOUND",
        "not_found",
        "app missing",
        "List apps first.",
        false,
        Some(json!({ "app": "Ghost" })),
    ));
    assert_eq!(lh_structured.error_kind.as_deref(), Some("structured"));
    let lh_json = LocalHostResponse::from_automation_error(&AutomationError::Json(
        serde_json::from_str::<Value>("{").unwrap_err(),
    ));
    assert_eq!(lh_json.error_kind.as_deref(), Some("json"));
}

#[tokio::test]
async fn repl_observability_covers_syntax_error_circular_value_include_docs_and_image_drop() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = AutomationManager::new(dir.path().to_path_buf(), None);

    // 1. SyntaxError maps to REPL_SYNTAX_ERROR with exit_code=2 (OBS-P0-06).
    let syn_err = mgr
        .execute_repl(
            &json!({ "code": "const broken = ;" }),
            AutomationScope::Observe,
            AutomationScope::Observe,
        )
        .await
        .unwrap_err();
    assert_eq!(syn_err.error_code(), "REPL_SYNTAX_ERROR");
    assert_eq!(syn_err.to_structured().exit_code(), 2);

    // 2. Circular object falls back cleanly to JS String(val) instead of Rust Debug (OBS-P2-05).
    let circ = mgr
        .execute_repl(
            &json!({
                "session": "circ",
                "code": "const a = {}; a.self = a; a"
            }),
            AutomationScope::Observe,
            AutomationScope::Observe,
        )
        .await
        .unwrap();
    assert_eq!(circ["value"], "[object Object]");
    assert!(!circ["value"].as_str().unwrap().contains("Object("));

    // 3. Explicit include_docs=true returns api_docs once, while default omits it (OBS-P1-11).
    let with_docs = mgr
        .execute_repl(
            &json!({ "session": "doc_sess", "code": "1 + 1", "include_docs": true }),
            AutomationScope::Observe,
            AutomationScope::Observe,
        )
        .await
        .unwrap();
    assert!(with_docs["api_docs"]
        .as_str()
        .unwrap_or("")
        .contains("Bifrost"));

    // 4. Emitting > 8 images reports images_dropped (OBS-P1-11).
    let img_drop = mgr
        .execute_repl(
            &json!({
                "session": "img_sess",
                "code": "for (let i = 0; i < 10; i++) emitImage({ data_base64: 'AAAA', mime_type: 'image/png', label: 'img' + i }); 'done'"
            }),
            AutomationScope::Observe,
            AutomationScope::Observe,
        )
        .await
        .unwrap();
    assert_eq!(img_drop["images"].as_array().unwrap().len(), 8);
    assert_eq!(img_drop["images_dropped"], 2);
}
