use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

use crate::ax::{AxElement, AxRect, AxSnapshot};
use crate::browser::BrowserService;
use crate::computer::{
    AppSummary, AxQueryOptions, ComputerBackend, ComputerService, MouseButton, ScreenshotOutput,
    ScrollDirection, WindowSummary,
};
use crate::config::{AutomationConfig, AutomationError, Result};
use crate::keymap::{KeyChord, Modifiers};
use crate::policy::{AbortSwitch, AutomationScope};
use crate::repl::{render_repl_docs, ReplManager, MAX_IMAGES_PER_EVAL, MAX_SESSIONS};
use crate::AutomationManager;

struct ReplMockComputerBackend {
    calls: Mutex<Vec<String>>,
    clipboard: Mutex<String>,
}

impl ReplMockComputerBackend {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            clipboard: Mutex::new("initial-clip".to_string()),
        }
    }

    fn take_calls(&self) -> Vec<String> {
        std::mem::take(&mut *self.calls.lock())
    }
}

impl ComputerBackend for ReplMockComputerBackend {
    fn list_apps(&self) -> Result<Vec<AppSummary>> {
        Ok(vec![AppSummary {
            id: "com.apple.Notes".into(),
            name: "Notes".into(),
            pid: 101,
            active: true,
        }])
    }

    fn list_windows(&self) -> Result<Vec<WindowSummary>> {
        Ok(vec![WindowSummary {
            id: 42,
            app: "Notes".into(),
            bundle_id: Some("com.apple.Notes".into()),
            pid: 101,
            title: "Scratchpad".into(),
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 600.0,
            minimized: None,
            is_private_browser: None,
        }])
    }

    fn activate_app(&self, app: &str) -> Result<()> {
        self.calls.lock().push(format!("activate:{app}"));
        Ok(())
    }

    fn get_ax_tree(
        &self,
        _app: Option<&str>,
        _pid: Option<u32>,
        _opts: AxQueryOptions,
    ) -> Result<AxSnapshot> {
        Ok(AxSnapshot {
            app: Some("Notes".into()),
            title: Some("Scratchpad".into()),
            url: None,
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
                    width: 80.0,
                    height: 30.0,
                }),
                backend_id: None,
                frame_id: None,
            }],
            ..Default::default()
        })
    }

    fn screenshot(
        &self,
        _window_id: Option<u64>,
        _max_width: u32,
        _blocked_window_ids: &[u64],
    ) -> Result<ScreenshotOutput> {
        Ok(ScreenshotOutput {
            mime_type: "image/png".into(),
            data_base64: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB".into(),
            width: Some(640),
            height: Some(480),
            ..ScreenshotOutput::default()
        })
    }

    fn click(&self, x: f64, y: f64, button: MouseButton, count: u32) -> Result<()> {
        self.calls
            .lock()
            .push(format!("click:{x},{y},{button:?},{count}"));
        Ok(())
    }

    fn mouse_move(&self, x: f64, y: f64) -> Result<()> {
        self.calls.lock().push(format!("move:{x},{y}"));
        Ok(())
    }

    fn type_text(&self, text: &str) -> Result<()> {
        self.calls.lock().push(format!("type:{text}"));
        Ok(())
    }

    fn press_key(&self, chord: &KeyChord) -> Result<()> {
        self.calls.lock().push(format!("key:{}", chord.dom_key));
        Ok(())
    }

    fn scroll(
        &self,
        _x: Option<f64>,
        _y: Option<f64>,
        dir: ScrollDirection,
        amount: i32,
    ) -> Result<()> {
        self.calls.lock().push(format!("scroll:{dir:?},{amount}"));
        Ok(())
    }

    fn drag(&self, fx: f64, fy: f64, tx: f64, ty: f64) -> Result<()> {
        self.calls.lock().push(format!("drag:{fx},{fy}->{tx},{ty}"));
        Ok(())
    }

    fn drag_start(&self, x: f64, y: f64, _m: Modifiers) -> Result<()> {
        self.calls.lock().push(format!("drag_start:{x},{y}"));
        Ok(())
    }

    fn drag_move(
        &self,
        x: f64,
        y: f64,
        _steps: usize,
        _dur: u64,
        _m: Modifiers,
        _abort: &AbortSwitch,
    ) -> Result<()> {
        self.calls.lock().push(format!("drag_move:{x},{y}"));
        Ok(())
    }

    fn drag_end(&self, x: f64, y: f64, _m: Modifiers) -> Result<()> {
        self.calls.lock().push(format!("drag_end:{x},{y}"));
        Ok(())
    }

    fn paste(&self, text: &str) -> Result<()> {
        self.calls.lock().push(format!("paste:{text}"));
        Ok(())
    }

    fn clipboard_get(&self) -> Result<Value> {
        Ok(json!({ "text": self.clipboard.lock().clone() }))
    }

    fn clipboard_set(
        &self,
        text: &str,
        _html: Option<&str>,
        _markdown: Option<&str>,
    ) -> Result<()> {
        *self.clipboard.lock() = text.to_string();
        Ok(())
    }

    fn manage_window(
        &self,
        window_id: Option<u64>,
        app: Option<&str>,
        focus: bool,
        _x: Option<f64>,
        _y: Option<f64>,
        _w: Option<f64>,
        _h: Option<f64>,
    ) -> Result<Value> {
        Ok(json!({ "window_id": window_id, "app": app, "focused": focus }))
    }

    fn ax_press(&self, idx: usize) -> Result<bool> {
        self.calls.lock().push(format!("ax_press:{idx}"));
        Ok(true)
    }

    fn ax_set_value(&self, idx: usize, val: &str) -> Result<bool> {
        self.calls.lock().push(format!("ax_set:{idx}={val}"));
        Ok(true)
    }

    fn ax_perform_action(&self, idx: usize, action: &str) -> Result<bool> {
        self.calls.lock().push(format!("ax_act:{idx}:{action}"));
        Ok(true)
    }

    fn ax_select_text(
        &self,
        idx: usize,
        text: Option<&str>,
        _prefix: Option<&str>,
        _suffix: Option<&str>,
        _start: Option<usize>,
        _length: Option<usize>,
    ) -> Result<bool> {
        self.calls
            .lock()
            .push(format!("ax_sel:{idx}:{}", text.unwrap_or("")));
        Ok(true)
    }
}

async fn spawn_mock_cdp_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let endpoint = format!("ws://127.0.0.1:{port}/devtools/browser/repl-mock");

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                    return;
                };
                while let Some(Ok(Message::Text(txt))) = ws.next().await {
                    let req: Value = match serde_json::from_str(&txt) {
                        Ok(v) => v,
                        Err(_) => continue,
                    };
                    let id = req["id"].as_u64().unwrap_or(0);
                    let method = req["method"].as_str().unwrap_or("");
                    let result = match method {
                        "Browser.getVersion" => json!({ "product": "Chrome/134.0-mock" }),
                        "Target.getTargets" => json!({
                            "targetInfos": [
                                { "targetId": "tab-1", "type": "page", "title": "Home", "url": "https://example.com/home" },
                                { "targetId": "tab-2", "type": "page", "title": "Docs", "url": "https://example.com/docs" }
                            ]
                        }),
                        "Target.createTarget" => json!({ "targetId": "tab-3" }),
                        "Target.closeTarget" => json!({ "success": true }),
                        "Target.attachToTarget" => json!({ "sessionId": "sid-repl-1" }),
                        "Target.activateTarget" => json!({}),
                        "Accessibility.getFullAXTree" => json!({
                            "nodes": [
                                { "nodeId": "1", "backendDOMNodeId": 77, "role": { "value": "button" }, "name": { "value": "Submit" } }
                            ]
                        }),
                        "DOM.getBoxModel" => json!({
                            "model": { "content": [0.0, 0.0, 100.0, 0.0, 100.0, 40.0, 0.0, 40.0] }
                        }),
                        "Page.navigate" => {
                            let _ = ws
                                .send(Message::Text(
                                    json!({
                                        "method": "Page.loadEventFired",
                                        "sessionId": "sid-repl-1",
                                        "params": {}
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                            json!({ "frameId": "frame-1" })
                        }
                        "Page.captureScreenshot" => {
                            json!({ "data": "R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7" })
                        }
                        "Runtime.evaluate" => {
                            let expr = req["params"]["expression"].as_str().unwrap_or("");
                            json!({ "result": { "value": format!("eval:{expr}") } })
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

    endpoint
}

fn make_test_manager() -> (
    tempfile::TempDir,
    AutomationManager,
    Arc<ReplMockComputerBackend>,
) {
    let dir = tempdir().unwrap();
    let backend = Arc::new(ReplMockComputerBackend::new());
    let mut cfg = AutomationConfig::default();
    cfg.computer_use.settle_ms = 0;
    cfg.save(dir.path()).unwrap();
    let mgr =
        AutomationManager::with_computer_backend(dir.path().to_path_buf(), None, backend.clone());
    (dir, mgr, backend)
}

async fn eval_obs(mgr: &AutomationManager, sid: &str, code: &str) -> Result<Value> {
    mgr.execute_repl(
        &json!({ "session_id": sid, "code": code }),
        AutomationScope::Observe,
        AutomationScope::None,
    )
    .await
}

#[tokio::test]
async fn repl_persists_state_isolates_sessions_and_handles_reset_and_close() {
    let (_dir, mgr, _backend) = make_test_manager();

    // Turn 1: declare let, const, var, function, globalThis in default session.
    let r1 = mgr
        .execute_repl(
            &json!({
                "code": "let count = 1; const factor = 10; var tag = 'v1'; function bump(n) { count += n; return count * factor; } globalThis.extra = 7; bump(2)"
            }),
            AutomationScope::Observe,
            AutomationScope::None,
        )
        .await
        .unwrap();
    assert_eq!(r1["session_id"], "default");
    assert_eq!(r1["eval_count"], 1);
    assert_eq!(r1["value"], 30);
    // First call omits api_docs by default (opt-in via include_docs: true).
    assert!(r1.get("api_docs").is_none());
    let r1_docs = mgr
        .execute_repl(
            &json!({ "code": "1", "include_docs": true }),
            AutomationScope::Observe,
            AutomationScope::None,
        )
        .await
        .unwrap();
    assert!(r1_docs["api_docs"]
        .as_str()
        .unwrap()
        .contains("Bifrost Automation JS REPL"));

    // Turn 2: reuse all persistent bindings; api_docs omitted on subsequent calls.
    let r2 = mgr
        .execute_repl(
            &json!({
                "code": "bump(3) + extra + (tag === 'v1' ? 1 : 0)"
            }),
            AutomationScope::Observe,
            AutomationScope::None,
        )
        .await
        .unwrap();
    assert_eq!(r2["eval_count"], 3);
    assert_eq!(r2["value"], 68);
    assert!(r2.get("api_docs").is_none());

    // Isolated second session does not see `count` or `extra`.
    let r_other = mgr
        .execute_repl(
            &json!({
                "session_id": "other-session",
                "code": "({ hasCount: typeof count !== 'undefined', hasExtra: typeof extra !== 'undefined' })"
            }),
            AutomationScope::Observe,
            AutomationScope::None,
        )
        .await
        .unwrap();
    assert_eq!(r_other["session_id"], "other-session");
    assert_eq!(r_other["eval_count"], 1);
    assert_eq!(r_other["value"]["hasCount"], false);
    assert_eq!(r_other["value"]["hasExtra"], false);

    // Reset with code clears state and restarts eval_count at 1 with fresh api_docs.
    let r_reset = mgr
        .execute_repl(
            &json!({
                "reset": true,
                "code": "typeof count === 'undefined' && typeof extra === 'undefined'"
            }),
            AutomationScope::Observe,
            AutomationScope::None,
        )
        .await
        .unwrap();
    assert_eq!(r_reset["eval_count"], 1);
    assert_eq!(r_reset["value"], true);
    assert!(r_reset.get("api_docs").is_none());

    // Reset without code succeeds and sets reset=true.
    let r_reset_only = mgr
        .execute_repl(
            &json!({ "session_id": "other-session", "reset": true }),
            AutomationScope::Observe,
            AutomationScope::None,
        )
        .await
        .unwrap();
    assert_eq!(r_reset_only["reset"], true);
    assert_eq!(r_reset_only["eval_count"], 0);
    assert!(r_reset_only.get("api_docs").is_none());

    // Close session.
    let r_close = mgr
        .execute_repl(
            &json!({ "session_id": "other-session", "close": true }),
            AutomationScope::Observe,
            AutomationScope::None,
        )
        .await
        .unwrap();
    assert_eq!(
        r_close,
        json!({ "session_id": "other-session", "closed": true })
    );
}

#[tokio::test]
async fn repl_enforces_orthogonal_scopes_and_try_catch_error_handling() {
    let (_dir, mgr, _backend) = make_test_manager();

    // Both None -> PolicyDenied.
    let err = mgr
        .execute_repl(
            &json!({ "code": "1 + 1" }),
            AutomationScope::None,
            AutomationScope::None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, AutomationError::PolicyDenied(_)));

    // Computer=Observe, Browser=None: computer.status & state succeed, click & browser.status throw PolicyDenied.
    let caught = mgr
        .execute_repl(
            &json!({
                "session_id": "scope-test",
                "code": r#"
                    const st = computer.status();
                    const ax = computer.state({ disable_diff: true });
                    const errors = [];
                    for (const fn of [
                      () => computer.click({ x: 1, y: 2 }),
                      () => browser.status(),
                    ]) {
                      try {
                        fn();
                      } catch (e) {
                        errors.push({ code: e.code, msg: e.message });
                      }
                    }
                    ({ enabled: st.enabled, elemCount: ax.element_count, errors });
                "#
            }),
            AutomationScope::Observe,
            AutomationScope::None,
        )
        .await
        .unwrap();
    assert_eq!(caught["value"]["enabled"], true);
    assert_eq!(caught["value"]["elemCount"], 1);
    let errs = caught["value"]["errors"].as_array().unwrap();
    assert_eq!(errs.len(), 2);
    assert_eq!(errs[0]["code"], "policy_denied");
    assert_eq!(errs[1]["code"], "policy_denied");

    // Uncaught PolicyDenied propagates as AutomationError::PolicyDenied.
    let uncaught = mgr
        .execute_repl(
            &json!({
                "session_id": "scope-test",
                "code": "computer.click({ x: 5, y: 5 })"
            }),
            AutomationScope::Observe,
            AutomationScope::Control,
        )
        .await
        .unwrap_err();
    assert_eq!(uncaught.error_code(), "POLICY_DENIED");
    assert_eq!(uncaught.kind(), "policy_denied");

    // Uncaught InvalidArgument propagates with INVALID_ARGUMENT error_code.
    let bad_arg = mgr
        .execute_repl(
            &json!({
                "session_id": "scope-test",
                "code": "computer.call('does_not_exist', {})"
            }),
            AutomationScope::Control,
            AutomationScope::None,
        )
        .await
        .unwrap_err();
    assert_eq!(bad_arg.error_code(), "INVALID_ARGUMENT");
    assert_eq!(bad_arg.kind(), "invalid_argument");
}

#[tokio::test]
async fn repl_exercises_computer_and_browser_wrappers_and_endpoint_injection() {
    let (_dir, mgr, backend) = make_test_manager();
    let ws_endpoint = spawn_mock_cdp_server().await;

    // Computer wrappers via multi-step loop + conditional.
    let comp_res = mgr
        .execute_repl(
            &json!({
                "session_id": "cua-full",
                "code": r#"
                    const apps = computer.apps().apps;
                    const wins = computer.windows('Notes').windows;
                    if (wins.length > 0) {
                      computer.activate('Notes');
                      computer.launchApp('Notes');
                      computer.click(15, 25);
                      computer.state({ disable_diff: true });
                      computer.click({ element_index: 1 });
                      computer.mouseMove({ x: 30, y: 40 });
                      computer.setValue({ element_index: 1, value: 'hi' });
                      computer.performAction({ element_index: 1, action: 'AXPress' });
                      computer.performSecondaryAction({ element_index: 1 });
                      computer.selectText({ element_index: 1, text: 'Save' });
                      computer.typeText('hello');
                      computer.pressKey('Enter');
                      computer.keyDown('a');
                      computer.keyUp('a');
                      computer.scroll({ direction: 'down', amount: 3 });
                      computer.drag({ from_x: 1, from_y: 2, to_x: 3, to_y: 4 });
                      computer.dragStart({ x: 1, y: 2 });
                      computer.dragMove({ x: 5, y: 6 });
                      computer.dragEnd({ x: 5, y: 6 });
                      computer.paste('world');
                      computer.clipboardSet('new-clip');
                      computer.windowManage({ app: 'Notes', focus: true });
                      computer.approveApp('Notes', 'session');
                      computer.denyApp('BadApp');
                      computer.clearAppApproval('BadApp');
                    }
                    const clip = computer.clipboardGet();
                    const batchRes = computer.batch([
                      { command: 'status', args: {} }
                    ]);
                    ({ appCount: apps.length, winCount: wins.length, clip: clip.text, batchDone: batchRes.completed });
                "#
            }),
            AutomationScope::Control,
            AutomationScope::None,
        )
        .await
        .unwrap();
    assert_eq!(comp_res["value"]["appCount"], 1);
    assert_eq!(comp_res["value"]["winCount"], 1);
    assert_eq!(comp_res["value"]["clip"], "new-clip");
    assert_eq!(comp_res["value"]["batchDone"], 1);
    let calls = backend.take_calls();
    assert!(calls.iter().any(|c| c == "activate:Notes"));
    assert!(calls.iter().any(|c| c == "type:hello"));
    assert!(calls.iter().any(|c| c == "paste:world"));

    // Browser wrappers against mock CDP server using args.endpoint default injection.
    let brow_res = mgr
        .execute_repl(
            &json!({
                "session_id": "browser-full",
                "endpoint": ws_endpoint,
                "code": r#"
                    const st = browser.status();
                    const tabs = browser.tabs().tabs;
                    const opened = browser.openTab('https://example.com/new');
                    browser.claimTab('tab-1');
                    browser.activateTab('tab-1');
                    const nav = browser.navigate('https://example.com/home', { tab_id: 'tab-1' });
                    const pageState = browser.state({ tab_id: 'tab-1', disable_diff: true });
                    browser.click({ tab_id: 'tab-1', element_index: 1 });
                    browser.typeText('abc', { tab_id: 'tab-1' });
                    browser.pressKey('Enter', { tab_id: 'tab-1' });
                    const ev = browser.eval('document.title', { tab_id: 'tab-1' });
                    const raw = browser.cdp('Browser.getVersion', {}, { tab_id: 'tab-1' });
                    const prof = browser.profiles();
                    browser.releaseTab('tab-1');
                    browser.closeTab(opened.id);
                    const fin = browser.finalizeTabs();
                    const bBatch = browser.batch([{ command: 'tabs', args: {} }]);
                    ({
                      selectionAPIs: [typeof browser.selectText, typeof browser.async.selectText],
                      connected: st.connected,
                      tabCount: tabs.length,
                      openedId: opened.id,
                      navOk: !!nav.tab_id,
                      elemCount: pageState.element_count,
                      evalResult: ev.result,
                      rawProduct: raw.result.product,
                      hasProfiles: Array.isArray(prof.profiles),
                      finOk: typeof fin.count === 'number',
                      batchDone: bBatch.completed
                    });
                "#
            }),
            AutomationScope::None,
            AutomationScope::Control,
        )
        .await
        .unwrap();
    assert_eq!(
        brow_res["value"]["selectionAPIs"],
        json!(["function", "function"])
    );
    assert_eq!(brow_res["value"]["connected"], true);
    assert_eq!(brow_res["value"]["tabCount"], 2);
    assert_eq!(brow_res["value"]["openedId"], "tab-3");
    assert_eq!(brow_res["value"]["navOk"], true);
    assert_eq!(brow_res["value"]["elemCount"], 1);
    assert_eq!(brow_res["value"]["evalResult"], "eval:document.title");
    assert_eq!(brow_res["value"]["rawProduct"], "Chrome/134.0-mock");
    assert_eq!(brow_res["value"]["hasProfiles"], true);
    assert_eq!(brow_res["value"]["finOk"], true);
    assert_eq!(brow_res["value"]["batchDone"], 1);
}

#[tokio::test]
async fn repl_interrupts_infinite_loops_on_timeout_and_abort_switch() {
    let (_dir, mgr, _backend) = make_test_manager();

    // 1. Timeout interrupts `while (true) {}`.
    let started = Instant::now();
    let err = mgr
        .execute_repl(
            &json!({
                "session_id": "loop-timeout",
                "timeout_ms": 150,
                "code": "while (true) {}"
            }),
            AutomationScope::Observe,
            AutomationScope::None,
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("timed out"),
        "expected timeout error, got: {err}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "timeout took too long: {:?}",
        started.elapsed()
    );

    // Session stays healthy after timeout.
    let ok = mgr
        .execute_repl(
            &json!({
                "session_id": "loop-timeout",
                "code": "2 + 2"
            }),
            AutomationScope::Observe,
            AutomationScope::None,
        )
        .await
        .unwrap();
    assert_eq!(ok["value"], 4);

    // 2. Timeout also interrupts `sleep(5000)`.
    let sleep_start = Instant::now();
    let sleep_err = mgr
        .execute_repl(
            &json!({
                "session_id": "loop-timeout",
                "timeout_ms": 150,
                "code": "sleep(5000)"
            }),
            AutomationScope::Observe,
            AutomationScope::None,
        )
        .await
        .unwrap_err();
    assert!(sleep_err.to_string().contains("timed out"));
    assert!(sleep_start.elapsed() < Duration::from_secs(3));

    // 3. AbortSwitch interrupts `while (true) {}` immediately.
    let mgr_arc = Arc::new(mgr);
    let abort_trigger = mgr_arc.clone();
    let trigger_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        abort_trigger.trigger_abort("physical Esc pressed");
    });

    let abort_start = Instant::now();
    let abort_err = mgr_arc
        .execute_repl(
            &json!({
                "session_id": "loop-abort",
                "timeout_ms": 10_000,
                "code": "while (true) {}"
            }),
            AutomationScope::Observe,
            AutomationScope::None,
        )
        .await
        .unwrap_err();
    trigger_task.await.unwrap();
    assert!(
        matches!(abort_err, AutomationError::Aborted(ref msg) if msg.contains("physical Esc")),
        "expected Aborted, got: {abort_err}"
    );
    assert!(abort_start.elapsed() < Duration::from_secs(3));

    // Reset abort and verify stack overflow is safely caught by QuickJS max_stack_size.
    mgr_arc.reset_abort();
    let stack_err = mgr_arc
        .execute_repl(
            &json!({
                "session_id": "loop-abort",
                "code": "function recurse() { return recurse() + 1; } recurse();"
            }),
            AutomationScope::Observe,
            AutomationScope::None,
        )
        .await
        .unwrap_err();
    assert_eq!(stack_err.error_code(), "REPL_RUNTIME_ERROR");
}

#[tokio::test]
async fn repl_captures_console_sleep_emit_image_and_auto_lifts_screenshots() {
    let (_dir, mgr, _backend) = make_test_manager();

    // Console + sleep + emitImage (direct, nested, default mime, invalid, cap at 8).
    let res = mgr
        .execute_repl(
            &json!({
                "session_id": "media",
                "code": r#"
                    console.log('hello', 42, { a: 1 }, null, undefined);
                    console.info('info-line');
                    console.warn('warn-line');
                    console.error('err-line', new Error('oops'));
                    sleep(15);
                    const bad1 = emitImage(null);
                    const bad2 = emitImage({ data_base64: '' });
                    const ok1 = emitImage({ mime_type: 'image/png', data_base64: 'AAA1' });
                    const ok2 = emitImage({ screenshot: { mime_type: 'image/jpeg', data_base64: 'BBB2' } });
                    const ok3 = emitImage({ data_base64: 'CCC3' });
                    let extras = 0;
                    for (let i = 0; i < 10; i++) {
                      if (emitImage({ mime_type: 'image/png', data_base64: 'IMG_' + i })) extras++;
                    }
                    ({ bad1, bad2, ok1, ok2, ok3, extras });
                "#
            }),
            AutomationScope::Observe,
            AutomationScope::None,
        )
        .await
        .unwrap();

    let logs = res["logs"].as_array().unwrap();
    assert_eq!(logs.len(), 4);
    assert_eq!(logs[0], "hello 42 {\"a\":1} null undefined");
    assert_eq!(logs[1], "info-line");
    assert_eq!(logs[2], "[warn] warn-line");
    assert!(logs[3].as_str().unwrap().starts_with("[error] err-line"));

    let images = res["images"].as_array().unwrap();
    assert_eq!(images.len(), MAX_IMAGES_PER_EVAL);
    assert_eq!(
        images[0],
        json!({ "mime_type": "image/png", "data_base64": "AAA1" })
    );
    assert_eq!(
        images[1],
        json!({ "mime_type": "image/jpeg", "data_base64": "BBB2" })
    );
    assert_eq!(
        images[2],
        json!({ "mime_type": "image/png", "data_base64": "CCC3" })
    );
    assert_eq!(res["value"]["bad1"], false);
    assert_eq!(res["value"]["bad2"], false);
    assert_eq!(res["value"]["extras"], MAX_IMAGES_PER_EVAL - 3);

    // Direct screenshot return auto-lifts into images & removes giant data_base64 from value.
    let shot_res = eval_obs(&mgr, "media", "computer.screenshot()")
        .await
        .unwrap();
    assert!(shot_res["value"].get("data_base64").is_none());
    assert_eq!(shot_res["value"]["lifted_to_images"], true);
    assert_eq!(shot_res["value"]["width"], 640);
    let lifted = shot_res["images"].as_array().unwrap();
    assert_eq!(lifted.len(), 1);
    assert_eq!(lifted[0]["mime_type"], "image/png");
    assert_eq!(lifted[0]["data_base64"], "iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB");

    // Nested state({ include_screenshot: true }) also lifts screenshot & deduplicates if emitted.
    let nested_res = eval_obs(
        &mgr,
        "media",
        "const s = computer.state({ include_screenshot: true, disable_diff: true }); emitImage(s); s;",
    )
    .await
    .unwrap();
    assert!(nested_res["value"]["screenshot"]
        .get("data_base64")
        .is_none());
    assert_eq!(nested_res["value"]["screenshot"]["lifted_to_images"], true);
    assert_eq!(nested_res["images"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn repl_supports_promises_and_top_level_await() {
    let (_dir, mgr, _backend) = make_test_manager();

    let p1 = eval_obs(&mgr, "async-s", "Promise.resolve({ answer: 42 })")
        .await
        .unwrap();
    assert_eq!(p1["value"], json!({ "answer": 42 }));

    let p2 = eval_obs(
        &mgr,
        "async-s",
        "(async () => { const x = await Promise.resolve(15); return x * 2; })()",
    )
    .await
    .unwrap();
    assert_eq!(p2["value"], 30);

    let p3 = eval_obs(
        &mgr,
        "async-s",
        "const v = await Promise.resolve(21); v * 2",
    )
    .await
    .unwrap();
    assert_eq!(p3["value"], 42);

    let rej = eval_obs(&mgr, "async-s", "Promise.reject(new Error('boom-async'))")
        .await
        .unwrap_err();
    assert!(rej.to_string().contains("boom-async"));

    let pending = eval_obs(&mgr, "async-s", "new Promise(() => {})")
        .await
        .unwrap_err();
    assert!(pending.to_string().contains("pending"));
}

#[tokio::test]
async fn repl_docs_topics_scope_tailoring_and_on_demand_injection() {
    let (_dir, mgr, _backend) = make_test_manager();

    // Direct docs rendering sizes and scope tailoring.
    let all_docs = render_repl_docs(None, AutomationScope::Control, AutomationScope::Control);
    assert!(
        all_docs.len() >= 1_500 && all_docs.len() <= 5_000,
        "docs len = {}",
        all_docs.len()
    );
    assert!(all_docs.contains("computer: CONTROL"));
    assert!(all_docs.contains("browser: CONTROL"));
    assert!(all_docs.contains("## Examples"));

    let comp_obs = render_repl_docs(
        Some("computer"),
        AutomationScope::Observe,
        AutomationScope::None,
    );
    assert!(comp_obs.contains("computer: OBSERVE"));
    assert!(comp_obs.contains("Control methods require `computer_use=control`"));
    assert!(!comp_obs.contains("## `browser`"));

    let brow_none = render_repl_docs(
        Some("browser"),
        AutomationScope::Control,
        AutomationScope::None,
    );
    assert!(brow_none.contains("Disabled for this session (`browser_use=none`)"));

    let examples = render_repl_docs(
        Some("examples"),
        AutomationScope::Observe,
        AutomationScope::Observe,
    );
    assert!(examples.contains("emitImage"));
    assert!(!examples.contains("## `computer`"));

    // AutomationManager::repl_docs wrapper.
    let docs_val = mgr.repl_docs(
        Some("browser"),
        AutomationScope::None,
        AutomationScope::Observe,
    );
    assert_eq!(docs_val["topic"], "browser");
    assert_eq!(docs_val["browser_scope"], "observe");
    assert!(docs_val["api_docs"]
        .as_str()
        .unwrap()
        .contains("browser: OBSERVE"));

    // include_docs: false suppresses first-call docs; help('browser') works inside JS.
    let r1 = mgr
        .execute_repl(
            &json!({
                "session_id": "docs-s",
                "include_docs": false,
                "code": "help('browser')"
            }),
            AutomationScope::Observe,
            AutomationScope::Control,
        )
        .await
        .unwrap();
    assert!(r1.get("api_docs").is_none());
    assert!(r1["value"].as_str().unwrap().contains("browser: CONTROL"));

    // docs_topic without code returns docs directly.
    let r2 = mgr
        .execute_repl(
            &json!({
                "session_id": "docs-s",
                "docs_topic": "examples"
            }),
            AutomationScope::Observe,
            AutomationScope::Control,
        )
        .await
        .unwrap();
    assert!(r2["api_docs"].as_str().unwrap().contains("## Examples"));
    assert_eq!(r2["value"], Value::Null);
}

#[tokio::test]
async fn repl_validates_args_evicts_lru_and_idle_sessions_and_handles_special_js_values() {
    let dir = tempdir().unwrap();
    let cfg = Arc::new(parking_lot::RwLock::new(AutomationConfig::default()));
    let abort = AbortSwitch::new();
    let computer = Arc::new(ComputerService::new(
        Arc::new(ReplMockComputerBackend::new()),
        abort.clone(),
    ));
    let browser = Arc::new(BrowserService::new(abort.clone()));

    let repl = ReplManager::new(
        dir.path().to_path_buf(),
        None,
        cfg,
        abort,
        computer,
        browser,
    )
    .with_idle_ttl(Duration::from_millis(80));

    // Missing code without reset/close/docs_topic -> InvalidArgument.
    assert!(matches!(
        repl.execute_repl(&json!({}), AutomationScope::Observe, AutomationScope::None)
            .await,
        Err(AutomationError::InvalidArgument(_))
    ));

    // Overlong or control-char session_id -> InvalidArgument.
    let long_id = "a".repeat(200);
    assert!(matches!(
        repl.execute_repl(
            &json!({ "session_id": long_id, "code": "1" }),
            AutomationScope::Observe,
            AutomationScope::None
        )
        .await,
        Err(AutomationError::InvalidArgument(_))
    ));
    assert!(matches!(
        repl.execute_repl(
            &json!({ "session_id": "bad\nid", "code": "1" }),
            AutomationScope::Observe,
            AutomationScope::None
        )
        .await,
        Err(AutomationError::InvalidArgument(_))
    ));

    // Special JS values: undefined, float, NaN, circular object fallback.
    let special = repl
        .execute_repl(
            &json!({
                "session_id": "special",
                "code": "const c = {}; c.self = c; console.log(c); 3.5"
            }),
            AutomationScope::Observe,
            AutomationScope::None,
        )
        .await
        .unwrap();
    assert_eq!(special["value"], 3.5);

    let undef = repl
        .execute_repl(
            &json!({ "session_id": "special", "code": "undefined" }),
            AutomationScope::Observe,
            AutomationScope::None,
        )
        .await
        .unwrap();
    assert_eq!(undef["value"], Value::Null);

    let circ = repl
        .execute_repl(
            &json!({ "session_id": "special", "code": "c" }),
            AutomationScope::Observe,
            AutomationScope::None,
        )
        .await
        .unwrap();
    assert!(circ["value"].is_string());

    // Idle TTL eviction.
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(repl.active_session_count(), 0);

    // LRU cap eviction (MAX_SESSIONS = 16).
    let repl_lru = ReplManager::new(
        dir.path().to_path_buf(),
        None,
        Arc::new(parking_lot::RwLock::new(AutomationConfig::default())),
        AbortSwitch::new(),
        Arc::new(ComputerService::new(
            Arc::new(ReplMockComputerBackend::new()),
            AbortSwitch::new(),
        )),
        Arc::new(BrowserService::new(AbortSwitch::new())),
    );
    for i in 0..(MAX_SESSIONS + 2) {
        repl_lru
            .execute_repl(
                &json!({ "session_id": format!("s-{i}"), "code": format!("{i}") }),
                AutomationScope::Observe,
                AutomationScope::None,
            )
            .await
            .unwrap();
    }
    assert_eq!(repl_lru.active_session_count(), MAX_SESSIONS);
}

#[tokio::test]
async fn repl_covers_helper_edge_cases_exceptions_and_browser_screenshot_lifting() {
    use super::{
        automation_err_to_host_json, check_interrupt_host_error, code_contains_await,
        map_js_failure_to_automation_error, thread_name_for_session, truncate_chars,
        InterruptControl, JsEvalFailure, MAX_LOGS_PER_EVAL,
    };

    let intr_sw = AbortSwitch::new();
    let intr = InterruptControl::new(intr_sw.clone());
    assert!(check_interrupt_host_error(&intr).is_none());
    intr.arm(1);
    assert!(check_interrupt_host_error(&intr)
        .unwrap()
        .contains("timeout"));
    intr_sw.trigger("stop");
    assert!(check_interrupt_host_error(&intr)
        .unwrap()
        .contains("aborted"));

    assert!(code_contains_await("await foo()") && !code_contains_await("const awaitable = 1;"));
    assert!(!code_contains_await("tiny"));
    assert_eq!(truncate_chars("abcdef", 10), "abcdef");
    assert_eq!(truncate_chars("abcdef", 3), "abc...(truncated)");
    assert_eq!(
        thread_name_for_session("my session/1"),
        "bifrost-repl-my_session_1"
    );

    for (err, kind) in [
        (AutomationError::PolicyDenied("p".into()), "policy_denied"),
        (
            AutomationError::PermissionDenied("p".into()),
            "permission_denied",
        ),
        (AutomationError::Aborted("a".into()), "aborted"),
        (
            AutomationError::InvalidArgument("i".into()),
            "invalid_argument",
        ),
        (AutomationError::BrowserCdp("b".into()), "browser_cdp"),
        (AutomationError::Unsupported("u".into()), "unsupported"),
        (AutomationError::NotFound("n".into()), "not_found"),
        (AutomationError::ComputerUse("c".into()), "execution_error"),
    ] {
        let parsed: Value = serde_json::from_str(&automation_err_to_host_json(&err)).unwrap();
        assert_eq!(parsed["__bifrost_err_kind"], kind);
        let mapped = map_js_failure_to_automation_error(
            JsEvalFailure {
                kind: Some(kind.to_string()),
                error_code: None,
                hint: None,
                details: None,
                stack: None,
                message: "msg".into(),
                is_syntax_error: false,
            },
            &[],
            0,
            1,
        );
        assert!(!mapped.to_string().is_empty());
    }

    assert!(render_repl_docs(
        Some("computer"),
        AutomationScope::None,
        AutomationScope::Control
    )
    .contains("Disabled for this session (`computer_use=none`)"));
    assert!(render_repl_docs(
        Some("browser"),
        AutomationScope::Control,
        AutomationScope::Observe
    )
    .contains("Control methods require `browser_use=control`"));
    assert!(render_repl_docs(
        Some("unknown"),
        AutomationScope::Observe,
        AutomationScope::Observe
    )
    .contains("## Examples"));

    let (_dir, mgr, _backend) = make_test_manager();
    let ws_endpoint = spawn_mock_cdp_server().await;

    assert!(eval_obs(&mgr, "edge", "throw { detail: 'custom-obj' };")
        .await
        .unwrap_err()
        .to_string()
        .contains("custom-obj"));
    assert!(eval_obs(&mgr, "edge", "throw { message: 'msg-only' };")
        .await
        .unwrap_err()
        .to_string()
        .contains("msg-only"));
    assert!(eval_obs(&mgr, "edge", "throw 'plain-string-err';")
        .await
        .unwrap_err()
        .to_string()
        .contains("plain-string-err"));
    assert!(eval_obs(&mgr, "edge", "throw null;").await.is_err());

    let edge_res = eval_obs(
        &mgr,
        "edge",
        "sleep(0); sleep(-5); sleep(NaN); __bifrost_computer('status', '{bad'); __bifrost_browser('status', '{bad'); __bifrost_emit_image('', 'EEE'); console.log('x'.repeat(5000)); for (let i = 0; i < 600; i++) console.log('l' + i); (() => {});",
    )
    .await
    .unwrap();
    assert_eq!(edge_res["value"], Value::Null);
    assert_eq!(edge_res["images"][0]["mime_type"], "image/png");
    let logs = edge_res["logs"].as_array().unwrap();
    assert_eq!(logs.len(), MAX_LOGS_PER_EVAL);
    assert!(logs[0].as_str().unwrap().ends_with("...(truncated)"));

    let bshot = mgr
        .execute_repl(
            &json!({ "session_id": "edge-b", "endpoint": ws_endpoint, "code": "browser.screenshot({ tab_id: 'tab-1' })" }),
            AutomationScope::None,
            AutomationScope::Observe,
        )
        .await
        .unwrap();
    assert!(bshot["value"].get("data_base64").is_none());
    assert_eq!(bshot["value"]["lifted_to_images"], true);
    assert_eq!(bshot["images"].as_array().unwrap().len(), 1);

    // AbortSwitch interrupts sleep(5000) promptly.
    let mgr_arc = Arc::new(mgr);
    let stopper = mgr_arc.clone();
    let t = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        stopper.trigger_abort("esc during sleep");
    });
    let sleep_aborted = eval_obs(&mgr_arc, "edge", "sleep(5000)").await.unwrap_err();
    t.await.unwrap();
    assert!(matches!(sleep_aborted, AutomationError::Aborted(_)));
}

#[tokio::test]
async fn bug09_repl_allows_multi_turn_top_level_const_and_let_redeclarations_safely() {
    use crate::repl::rewrite_top_level_lexical_declarations;

    // Lexer preserves strings, comments, template literals, regexes, property names, and nested blocks.
    let sample = concat!(
        "const a = \"const x = 1\";\n",
        "// const y = 2\n",
        "/* let z = 3 */\n",
        "let re = /a; const b = 1/g;\n",
        "const tpl = `let c = ${(() => { const inner = 5; return inner; })()}`;\n",
        "let obj = { const: 1, let: 2 }; obj.const + obj.let;\n",
        "for (let i = 0; i < 2; i++) { const loopVal = i; }\n",
        "const { p } = { p: 9 }; let [q] = [10];"
    );
    let rewritten = rewrite_top_level_lexical_declarations(sample);
    assert!(rewritten.starts_with("var a = \"const x = 1\";"));
    assert!(rewritten.contains("// const y = 2"));
    assert!(rewritten.contains("/* let z = 3 */"));
    assert!(rewritten.contains("var re = /a; const b = 1/g;"));
    assert!(rewritten.contains("const inner = 5;"));
    assert!(rewritten.contains("{ const: 1, let: 2 }"));
    assert!(rewritten.contains("for (let i = 0; i < 2; i++) { const loopVal = i; }"));
    assert!(rewritten.contains("var { p } = { p: 9 }; var [q] = [10];"));

    // Additional lexer edge cases: escapes, comments before binding, regex classes, EOF, UTF-8 idents.
    let edge = concat!(
        "const esc = \"a\\\"b\";\n",
        "const tplEsc = `x\\`y`;\n",
        "let // line comment\n commented = 1;\n",
        "const /* block comment */ blk = 2;\n",
        "const 名字 = 3;\n",
        "const re2 = /[a/b]\\/\\d+/gi;\n",
        "const div = 10 / 2\n / 1;\n",
        "const unclosedRegex = /abc\n",
        "const unclosed = /* trailing"
    );
    let edge_out = rewrite_top_level_lexical_declarations(edge);
    assert!(edge_out.contains("var esc = \"a\\\"b\";"));
    assert!(edge_out.contains("var tplEsc = `x\\`y`;"));
    assert!(edge_out.contains("var // line comment\n commented = 1;"));
    assert!(edge_out.contains("var /* block comment */ blk = 2;"));
    assert!(edge_out.contains("var 名字 = 3;"));
    assert!(edge_out.contains("var re2 = /[a/b]\\/\\d+/gi;"));
    assert_eq!(rewrite_top_level_lexical_declarations("let"), "let");
    assert_eq!(rewrite_top_level_lexical_declarations("let = 1"), "let = 1");

    // End-to-end multi-turn REPL execution with const/let/destructuring/top-level await!
    let dir = tempdir().unwrap();
    let mgr = AutomationManager::with_computer_backend(
        dir.path().to_path_buf(),
        None,
        Arc::new(ReplMockComputerBackend::new()),
    );

    let t1 = mgr
        .execute_repl(
            &json!({
                "session_id": "multi-turn-const",
                "code": "const tab = { id: 't1' }; let count = 1; const { id } = tab; [id, count]"
            }),
            AutomationScope::Observe,
            AutomationScope::Observe,
        )
        .await
        .unwrap();
    assert_eq!(t1["value"], json!(["t1", 1]));

    // Turn 2 redeclares `const tab`, `let count`, `const { id }` — must succeed without SyntaxError!
    let t2 = mgr
        .execute_repl(
            &json!({
                "session_id": "multi-turn-const",
                "code": "const tab = { id: 't2' }; let count = count + 41; const { id } = tab; [id, count]"
            }),
            AutomationScope::Observe,
            AutomationScope::Observe,
        )
        .await
        .unwrap();
    assert_eq!(t2["value"], json!(["t2", 42]));

    // Turn 3 with top-level await redeclaring `const tab` also succeeds!
    let t3 = mgr
        .execute_repl(
            &json!({
                "session_id": "multi-turn-const",
                "code": "const tab = await Promise.resolve({ id: 't3' }); tab.id"
            }),
            AutomationScope::Observe,
            AutomationScope::Observe,
        )
        .await
        .unwrap();
    assert_eq!(t3["value"], json!("t3"));

    // Redeclaring `class` across turns still surfaces QuickJS SyntaxError enriched with an actionable hint!
    mgr.execute_repl(
        &json!({ "session_id": "multi-turn-const", "code": "class Helper { static v() { return 1; } }" }),
        AutomationScope::Observe,
        AutomationScope::Observe,
    )
    .await
    .unwrap();
    let cls_err = mgr
        .execute_repl(
            &json!({ "session_id": "multi-turn-const", "code": "class Helper { static v() { return 2; } }" }),
            AutomationScope::Observe,
            AutomationScope::Observe,
        )
        .await
        .unwrap_err();
    let err_msg = cls_err.to_string();
    assert!(err_msg.contains("redeclaration"));
    assert!(err_msg.contains("Hint: persistent REPL sessions"));
}

struct DelayedMockComputerBackend {
    inner: ReplMockComputerBackend,
    delay: Duration,
}

impl DelayedMockComputerBackend {
    fn new(delay: Duration) -> Self {
        Self {
            inner: ReplMockComputerBackend::new(),
            delay,
        }
    }
}

impl ComputerBackend for DelayedMockComputerBackend {
    fn list_apps(&self) -> Result<Vec<AppSummary>> {
        std::thread::sleep(self.delay);
        self.inner.list_apps()
    }

    fn list_windows(&self) -> Result<Vec<WindowSummary>> {
        self.inner.list_windows()
    }

    fn activate_app(&self, app: &str) -> Result<()> {
        self.inner.activate_app(app)
    }

    fn get_ax_tree(
        &self,
        app: Option<&str>,
        pid: Option<u32>,
        opts: AxQueryOptions,
    ) -> Result<AxSnapshot> {
        self.inner.get_ax_tree(app, pid, opts)
    }

    fn screenshot(
        &self,
        window_id: Option<u64>,
        max_width: u32,
        blocked_window_ids: &[u64],
    ) -> Result<ScreenshotOutput> {
        self.inner
            .screenshot(window_id, max_width, blocked_window_ids)
    }

    fn click(&self, x: f64, y: f64, button: MouseButton, count: u32) -> Result<()> {
        self.inner.click(x, y, button, count)
    }

    fn mouse_move(&self, x: f64, y: f64) -> Result<()> {
        self.inner.mouse_move(x, y)
    }

    fn type_text(&self, text: &str) -> Result<()> {
        self.inner.type_text(text)
    }

    fn press_key(&self, chord: &KeyChord) -> Result<()> {
        self.inner.press_key(chord)
    }

    fn scroll(
        &self,
        x: Option<f64>,
        y: Option<f64>,
        dir: ScrollDirection,
        amount: i32,
    ) -> Result<()> {
        self.inner.scroll(x, y, dir, amount)
    }

    fn drag(&self, fx: f64, fy: f64, tx: f64, ty: f64) -> Result<()> {
        self.inner.drag(fx, fy, tx, ty)
    }

    fn paste(&self, text: &str) -> Result<()> {
        self.inner.paste(text)
    }
}

struct DelayedCdpTelemetry {
    max_concurrent_ops: Arc<std::sync::atomic::AtomicUsize>,
    attach_counts: Arc<Mutex<std::collections::HashMap<String, usize>>>,
}

async fn spawn_delayed_multi_tab_cdp_server(delay_ms: u64) -> (String, DelayedCdpTelemetry) {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let endpoint = format!("ws://127.0.0.1:{port}/devtools/browser/parallel-mock");

    let active_ops = Arc::new(AtomicUsize::new(0));
    let max_concurrent_ops = Arc::new(AtomicUsize::new(0));
    let attach_counts = Arc::new(Mutex::new(HashMap::<String, usize>::new()));

    let active_srv = active_ops.clone();
    let max_srv = max_concurrent_ops.clone();
    let attach_srv = attach_counts.clone();

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let active = active_srv.clone();
            let max_c = max_srv.clone();
            let attaches = attach_srv.clone();
            tokio::spawn(async move {
                let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                    return;
                };
                let mut attached_target = String::new();
                while let Some(Ok(Message::Text(txt))) = ws.next().await {
                    let req: Value = match serde_json::from_str(&txt) {
                        Ok(v) => v,
                        Err(_) => continue,
                    };
                    let id = req["id"].as_u64().unwrap_or(0);
                    let method = req["method"].as_str().unwrap_or("");
                    let result = match method {
                        "Browser.getVersion" => json!({ "product": "Chrome/134.0-parallel-mock" }),
                        "Target.getTargets" => json!({
                            "targetInfos": [
                                { "targetId": "tab-1", "type": "page", "title": "Tab One", "url": "https://example.com/1" },
                                { "targetId": "tab-2", "type": "page", "title": "Tab Two", "url": "https://example.com/2" },
                                { "targetId": "tab-3", "type": "page", "title": "Tab Three", "url": "https://example.com/3" }
                            ]
                        }),
                        "Target.attachToTarget" => {
                            let target_id = req["params"]["targetId"]
                                .as_str()
                                .unwrap_or("tab-1")
                                .to_string();
                            attached_target = target_id.clone();
                            *attaches.lock().entry(target_id.clone()).or_insert(0) += 1;
                            json!({ "sessionId": format!("sid-{target_id}") })
                        }
                        "Accessibility.getFullAXTree" => {
                            let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                            max_c.fetch_max(cur, Ordering::SeqCst);
                            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                            active.fetch_sub(1, Ordering::SeqCst);
                            json!({
                                "nodes": [
                                    {
                                        "nodeId": "1",
                                        "backendDOMNodeId": 10,
                                        "role": { "value": "button" },
                                        "name": { "value": format!("Action-{}", attached_target) }
                                    }
                                ]
                            })
                        }
                        "Runtime.evaluate" => {
                            let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                            max_c.fetch_max(cur, Ordering::SeqCst);
                            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                            active.fetch_sub(1, Ordering::SeqCst);
                            let expr = req["params"]["expression"].as_str().unwrap_or("");
                            json!({ "result": { "value": format!("{attached_target}:{expr}") } })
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

    (
        endpoint,
        DelayedCdpTelemetry {
            max_concurrent_ops,
            attach_counts,
        },
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repl_async_sleep_and_parallel_prove_true_wall_clock_concurrency() {
    let (_dir, mgr, _backend) = make_test_manager();

    // 3 x 150ms concurrent asyncSleep via Promise.all must complete in < 300ms (not >= 450ms).
    let start = Instant::now();
    let res = eval_obs(
        &mgr,
        "par-sleep",
        r#"
        await Promise.all([asyncSleep(150), sleep.async(150), asyncSleep(150)]);
        asyncSleep(0);
        asyncSleep(-10);
        asyncSleep(NaN);
        'done'
        "#,
    )
    .await
    .unwrap();
    let elapsed = start.elapsed();
    assert_eq!(res["value"], "done");
    assert!(
        elapsed >= Duration::from_millis(120) && elapsed < Duration::from_millis(320),
        "expected 3x150ms Promise.all to overlap concurrently, took {elapsed:?}"
    );

    // `parallel` accepts promises and thunks, and rejects non-arrays with TypeError.
    let start2 = Instant::now();
    let par_res = eval_obs(
        &mgr,
        "par-sleep",
        "await parallel([() => asyncSleep(120).then(() => 'a'), asyncSleep(120).then(() => 'b')])",
    )
    .await
    .unwrap();
    let elapsed2 = start2.elapsed();
    assert_eq!(par_res["value"], json!(["a", "b"]));
    assert!(
        elapsed2 < Duration::from_millis(280),
        "expected parallel([thunk, promise]) to overlap concurrently, took {elapsed2:?}"
    );

    let type_err = eval_obs(&mgr, "par-sleep", "parallel('not-an-array')")
        .await
        .unwrap_err();
    assert!(type_err.to_string().contains("TypeError"));

    // Promise.race cancels the losing 5000ms timer promptly instead of stalling eval.
    let race_start = Instant::now();
    let race_res = eval_obs(
        &mgr,
        "par-sleep",
        "await Promise.race([asyncSleep(40).then(() => 'winner'), asyncSleep(5000).then(() => 'loser')])",
    )
    .await
    .unwrap();
    assert_eq!(race_res["value"], "winner");
    assert!(
        race_start.elapsed() < Duration::from_millis(400),
        "Promise.race stalled on losing timer: {:?}",
        race_start.elapsed()
    );

    // Chained microtasks + async ops + cross-turn persistence work cleanly after Promise.race.
    let chain = eval_obs(
        &mgr,
        "par-sleep",
        "const [x, y] = await asyncSleep(20).then(() => Promise.all([Promise.resolve(10), asyncSleep(20).then(() => 32)])); x + y",
    )
    .await
    .unwrap();
    assert_eq!(chain["value"], 42);
    let persisted = eval_obs(&mgr, "par-sleep", "x + y").await.unwrap();
    assert_eq!(persisted["value"], 42);

    // Delayed stuck promise (after an async op resolves) fails fast instead of waiting 30s.
    let stuck_start = Instant::now();
    let stuck_err = eval_obs(
        &mgr,
        "par-sleep",
        "await asyncSleep(25).then(() => new Promise(() => {}))",
    )
    .await
    .unwrap_err();
    assert!(stuck_err.to_string().contains("pending"));
    assert!(
        stuck_start.elapsed() < Duration::from_secs(2),
        "stuck chained promise should fail fast, took {:?}",
        stuck_start.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repl_multi_tab_browser_async_and_computer_async_run_in_parallel() {
    use std::sync::atomic::Ordering;

    let (ws_endpoint, telemetry) = spawn_delayed_multi_tab_cdp_server(150).await;
    let dir = tempdir().unwrap();
    let mut cfg = AutomationConfig::default();
    cfg.computer_use.settle_ms = 0;
    cfg.save(dir.path()).unwrap();
    let backend = Arc::new(DelayedMockComputerBackend::new(Duration::from_millis(150)));
    let mgr = AutomationManager::with_computer_backend(dir.path().to_path_buf(), None, backend);

    // 1. Multi-tab browser.async.state + browser.async.eval across 3 independent tabs
    //    plus computer.async.apps() — 4 x 150ms operations in parallel!
    let start = Instant::now();
    let res = mgr
        .execute_repl(
            &json!({
                "session_id": "par-tabs",
                "endpoint": ws_endpoint,
                "code": r#"
                    const [e1, e2, s3, apps] = await Promise.all([
                        browser.async.eval('title', { tab_id: 'tab-1' }),
                        browser.async.eval('title', { tab_id: 'tab-2' }),
                        browser.async.state({ tab_id: 'tab-3', disable_diff: true, include_snapshot: true }),
                        computer.async.apps(),
                    ]);
                    ({
                        e1: e1.result,
                        e2: e2.result,
                        s3_btn: s3.snapshot.elements[0].name,
                        app_name: apps.apps[0].name,
                    })
                "#
            }),
            AutomationScope::Observe,
            AutomationScope::Control,
        )
        .await
        .unwrap();
    let elapsed = start.elapsed();

    assert_eq!(res["value"]["e1"], "tab-1:title");
    assert_eq!(res["value"]["e2"], "tab-2:title");
    assert_eq!(res["value"]["s3_btn"], "Action-tab-3");
    assert_eq!(res["value"]["app_name"], "Notes");
    assert!(
        telemetry.max_concurrent_ops.load(Ordering::SeqCst) >= 2,
        "expected >= 2 overlapping CDP calls on independent tabs, got {}",
        telemetry.max_concurrent_ops.load(Ordering::SeqCst)
    );
    assert!(
        elapsed < Duration::from_millis(420),
        "expected 4x150ms parallel browser+computer ops to complete < 420ms, took {elapsed:?}"
    );

    // 2. Concurrent calls targeting the SAME tab serialize cleanly on its per-tab lock
    //    and reuse the pooled CDP session (no duplicate Target.attachToTarget!).
    let attaches_before = *telemetry.attach_counts.lock().get("tab-1").unwrap_or(&0);
    let same_tab = mgr
        .execute_repl(
            &json!({
                "session_id": "par-tabs",
                "endpoint": ws_endpoint,
                "code": r#"
                    const [a, b] = await Promise.all([
                        browser.async.eval('first', { tab_id: 'tab-1' }),
                        browser.async.eval('second', { tab_id: 'tab-1' }),
                    ]);
                    [a.result, b.result]
                "#
            }),
            AutomationScope::Observe,
            AutomationScope::Control,
        )
        .await
        .unwrap();
    assert_eq!(same_tab["value"], json!(["tab-1:first", "tab-1:second"]));
    let attaches_after = *telemetry.attach_counts.lock().get("tab-1").unwrap_or(&0);
    assert_eq!(
        attaches_before, attaches_after,
        "same-tab concurrent calls should reuse the pooled session without re-attaching"
    );

    // 3. Promise.allSettled propagates structured host errors alongside fulfilled calls.
    let settled = mgr
        .execute_repl(
            &json!({
                "session_id": "par-tabs",
                "endpoint": ws_endpoint,
                "code": r#"
                    const results = await Promise.allSettled([
                        browser.async.eval('ok', { tab_id: 'tab-2' }),
                        computer.async.click({ x: 1, y: 2 }),
                        __bifrost_computer_async('status', '{bad').then(r => JSON.parse(r)),
                        __bifrost_browser_async('status', '{bad').then(r => JSON.parse(r)),
                    ]);
                    ({
                        okStatus: results[0].status,
                        okVal: results[0].value.result,
                        deniedStatus: results[1].status,
                        deniedCode: results[1].reason.code,
                        badCompErr: results[2].value.__bifrost_err_kind,
                        badBrowErr: results[3].value.__bifrost_err_kind,
                    })
                "#
            }),
            AutomationScope::Observe,
            AutomationScope::Control,
        )
        .await
        .unwrap();
    assert_eq!(settled["value"]["okStatus"], "fulfilled");
    assert_eq!(settled["value"]["okVal"], "tab-2:ok");
    assert_eq!(settled["value"]["deniedStatus"], "rejected");
    assert_eq!(settled["value"]["deniedCode"], "policy_denied");
    assert_eq!(settled["value"]["badCompErr"], "invalid_argument");
    assert_eq!(settled["value"]["badBrowErr"], "invalid_argument");

    // 4. Backward-compatible sync browser.* and computer.* still work in the same session.
    let sync_res = mgr
        .execute_repl(
            &json!({
                "session_id": "par-tabs",
                "endpoint": ws_endpoint,
                "code": "({ tab: browser.eval('sync', { tab_id: 'tab-1' }).result, apps: computer.apps().apps.length })"
            }),
            AutomationScope::Observe,
            AutomationScope::Control,
        )
        .await
        .unwrap();
    assert_eq!(sync_res["value"]["tab"], "tab-1:sync");
    assert_eq!(sync_res["value"]["apps"], 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repl_async_timeout_and_abort_switch_interrupt_awaits_cleanly() {
    let (slow_ws, _telemetry) = spawn_delayed_multi_tab_cdp_server(5_000).await;
    let dir = tempdir().unwrap();
    let mut cfg = AutomationConfig::default();
    cfg.computer_use.settle_ms = 0;
    cfg.save(dir.path()).unwrap();
    let backend = Arc::new(DelayedMockComputerBackend::new(Duration::from_millis(800)));
    let mgr = Arc::new(AutomationManager::with_computer_backend(
        dir.path().to_path_buf(),
        None,
        backend,
    ));

    // 1. Timeout interrupts `await asyncSleep(5000)`.
    let t0 = Instant::now();
    let sleep_to = mgr
        .execute_repl(
            &json!({
                "session_id": "async-guard",
                "timeout_ms": 150,
                "code": "await asyncSleep(5000)"
            }),
            AutomationScope::Observe,
            AutomationScope::Control,
        )
        .await
        .unwrap_err();
    assert_eq!(sleep_to.error_code(), "REPL_TIMEOUT");
    assert!(t0.elapsed() < Duration::from_secs(2));

    // 2. Timeout interrupts slow `await browser.async.eval(...)`.
    let t1 = Instant::now();
    let brow_to = mgr
        .execute_repl(
            &json!({
                "session_id": "async-guard",
                "endpoint": slow_ws,
                "timeout_ms": 150,
                "code": "await browser.async.eval('slow', { tab_id: 'tab-1' })"
            }),
            AutomationScope::Observe,
            AutomationScope::Control,
        )
        .await
        .unwrap_err();
    assert_eq!(brow_to.error_code(), "REPL_TIMEOUT");
    assert!(t1.elapsed() < Duration::from_secs(2));

    // 3. Timeout interrupts slow `await computer.async.apps()`.
    let t2 = Instant::now();
    let comp_to = mgr
        .execute_repl(
            &json!({
                "session_id": "async-guard",
                "timeout_ms": 150,
                "code": "await computer.async.apps()"
            }),
            AutomationScope::Observe,
            AutomationScope::Control,
        )
        .await
        .unwrap_err();
    assert_eq!(comp_to.error_code(), "REPL_TIMEOUT");
    assert!(t2.elapsed() < Duration::from_secs(2));

    // 4. AbortSwitch interrupts `await asyncSleep(5000)` promptly.
    let abort_trigger = mgr.clone();
    let trigger_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        abort_trigger.trigger_abort("esc during async await");
    });
    let t3 = Instant::now();
    let abort_err = mgr
        .execute_repl(
            &json!({
                "session_id": "async-guard",
                "timeout_ms": 10_000,
                "code": "await asyncSleep(5000)"
            }),
            AutomationScope::Observe,
            AutomationScope::Control,
        )
        .await
        .unwrap_err();
    trigger_task.await.unwrap();
    assert!(
        matches!(abort_err, AutomationError::Aborted(ref msg) if msg.contains("esc during async await")),
        "expected Aborted, got: {abort_err}"
    );
    assert!(t3.elapsed() < Duration::from_secs(2));

    // 5. After resetting abort, the same session remains healthy and usable.
    mgr.reset_abort();
    let ok = mgr
        .execute_repl(
            &json!({
                "session_id": "async-guard",
                "code": "await Promise.all([Promise.resolve(1), asyncSleep(10).then(() => 2)])"
            }),
            AutomationScope::Observe,
            AutomationScope::Control,
        )
        .await
        .unwrap();
    assert_eq!(ok["value"], json!([1, 2]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repl_async_edge_branches_errors_cancellation_and_sync_browser_timeout() {
    // Direct unit check for EvalCancellation when already cancelled before awaiting notified().
    let cancel = super::EvalCancellation::new();
    cancel.cancel();
    assert!(cancel.is_cancelled());
    tokio::time::timeout(Duration::from_millis(200), cancel.notified())
        .await
        .expect("already-cancelled EvalCancellation::notified must return immediately");

    let (slow_ws, _telemetry) = spawn_delayed_multi_tab_cdp_server(5_000).await;
    let dir = tempdir().unwrap();
    let mut cfg = AutomationConfig::default();
    cfg.computer_use.settle_ms = 0;
    cfg.save(dir.path()).unwrap();
    let backend = Arc::new(DelayedMockComputerBackend::new(Duration::from_millis(600)));
    let mgr = Arc::new(AutomationManager::with_computer_backend(
        dir.path().to_path_buf(),
        None,
        backend,
    ));

    // 1. Direct __bifrost_sleep_async(0 / negative / NaN) + Promise.race losing branch cleanup
    //    + microtask chaining into an async op when in_flight_async starts at 0.
    let res = mgr
        .execute_repl(
            &json!({
                "session_id": "async-edges",
                "code": r#"
                    const z0 = await __bifrost_sleep_async(0);
                    const zn = await __bifrost_sleep_async(-5);
                    const zNaN = await __bifrost_sleep_async(NaN);
                    const winner = await Promise.race([
                        asyncSleep(15).then(() => 'fast'),
                        asyncSleep(5000).then(() => 'slow'),
                    ]);
                    const chained = await Promise.resolve().then(() => asyncSleep(15).then(() => 'chained'));
                    ({ z0, zn, zNaN, winner, chained })
                "#
            }),
            AutomationScope::Observe,
            AutomationScope::Control,
        )
        .await
        .unwrap();
    assert_eq!(res["value"]["z0"], "null");
    assert_eq!(res["value"]["zn"], "null");
    assert_eq!(res["value"]["zNaN"], "null");
    assert_eq!(res["value"]["winner"], "fast");
    assert_eq!(res["value"]["chained"], "chained");

    // 2. browser.async.* surfaces host errors (e.g. scope denied / unknown op) as catchable rejections.
    let brow_err = mgr
        .execute_repl(
            &json!({
                "session_id": "async-edges",
                "endpoint": slow_ws,
                "code": r#"
                    let caught = null;
                    try {
                        await browser.async.call('nonexistent_op', {});
                    } catch (e) {
                        caught = { code: e.code || null, msg: e.message };
                    }
                    caught
                "#
            }),
            AutomationScope::Observe,
            AutomationScope::Observe,
        )
        .await
        .unwrap();
    assert!(
        brow_err["value"]["msg"].is_string(),
        "expected error message from browser.async failure: {brow_err}"
    );

    // 3. Synchronous browser.* timeout branch.
    let sync_brow_to = mgr
        .execute_repl(
            &json!({
                "session_id": "async-edges",
                "endpoint": slow_ws,
                "timeout_ms": 120,
                "code": "browser.eval('slow', { tab_id: 'tab-1' })"
            }),
            AutomationScope::Observe,
            AutomationScope::Control,
        )
        .await
        .unwrap_err();
    assert_eq!(sync_brow_to.error_code(), "REPL_TIMEOUT");

    // 4. Post-timeout calls to __bifrost_computer_async / __bifrost_browser_async / __bifrost_sleep_async
    //    inside catch handlers immediately return interrupt errors without spawning new work.
    let post_to = mgr
        .execute_repl(
            &json!({
                "session_id": "async-edges",
                "endpoint": slow_ws,
                "timeout_ms": 120,
                "code": r#"
                    try { sleep(500); } catch (_) {}
                    const r1 = await __bifrost_computer_async('apps', '{}');
                    const r2 = await __bifrost_browser_async('tabs', '{}');
                    const r3 = await __bifrost_sleep_async(50);
                    ({ r1, r2, r3 })
                "#
            }),
            AutomationScope::Observe,
            AutomationScope::Control,
        )
        .await
        .unwrap_err();
    assert_eq!(post_to.error_code(), "REPL_TIMEOUT");

    // 5. Loop-top deadline check in await_promise when deadline already expired before awaiting a pending promise.
    let loop_top_to = mgr
        .execute_repl(
            &json!({
                "session_id": "async-edges",
                "timeout_ms": 100,
                "code": r#"
                    const start = Date.now();
                    while (Date.now() - start < 120) {}
                    await new Promise(() => {})
                "#
            }),
            AutomationScope::Observe,
            AutomationScope::Control,
        )
        .await
        .unwrap_err();
    assert_eq!(loop_top_to.error_code(), "REPL_TIMEOUT");

    // 6. AbortSwitch interrupts in-flight browser.async.* and computer.async.* calls.
    let abort_mgr_b = mgr.clone();
    let t_b = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        abort_mgr_b.trigger_abort("abort during browser.async");
    });
    let err_b = mgr
        .execute_repl(
            &json!({
                "session_id": "async-edges",
                "endpoint": slow_ws,
                "timeout_ms": 5_000,
                "code": "await browser.async.eval('slow', { tab_id: 'tab-1' })"
            }),
            AutomationScope::Observe,
            AutomationScope::Control,
        )
        .await
        .unwrap_err();
    t_b.await.unwrap();
    assert!(matches!(err_b, AutomationError::Aborted(_)), "got: {err_b}");
    mgr.reset_abort();

    let abort_mgr_c = mgr.clone();
    let t_c = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        abort_mgr_c.trigger_abort("abort during computer.async");
    });
    let err_c = mgr
        .execute_repl(
            &json!({
                "session_id": "async-edges",
                "timeout_ms": 5_000,
                "code": "await computer.async.apps()"
            }),
            AutomationScope::Observe,
            AutomationScope::Control,
        )
        .await
        .unwrap_err();
    t_c.await.unwrap();
    assert!(matches!(err_c, AutomationError::Aborted(_)), "got: {err_c}");
    mgr.reset_abort();

    // 7. Loop-top abort check in await_promise when abort triggers synchronously before awaiting a pending promise.
    let err_sync_abort = mgr
        .execute_repl(
            &json!({
                "session_id": "async-edges",
                "timeout_ms": 5_000,
                "code": r#"
                    try { computer.abort('sync before await'); } catch (_) {}
                    await new Promise(() => {})
                "#
            }),
            AutomationScope::Control,
            AutomationScope::Control,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err_sync_abort, AutomationError::Aborted(_)),
        "expected Aborted, got: {err_sync_abort}"
    );
    mgr.reset_abort();
}

#[test]
fn top_level_await_detector_handles_long_scripts_arrows_comments_and_non_strict_calls() {
    use super::rewrite::code_has_top_level_await;

    // Must NOT misclassify await inside comments, strings, templates, regexes, property names, or nested functions.
    for sync_case in [
        "const x = 1; // await (foo())",
        "/* await Promise.resolve(1) */ const y = 2;",
        r#"const s = "await (async () => {})()";"#,
        "const t = `await ${1 + 2}`;",
        "const rx = e => /await\\(/i.test(e);",
        "const obj = { await: 1 }; obj.await;",
        "(async () => { const a = await Promise.resolve(1); return a; })();",
        "const f = async () => await Promise.resolve(1); f();",
        "async function run() { return await Promise.resolve(2); } run();",
        "class Runner { async go() { return await Promise.resolve(3); } }",
        "const svc = { async ping() { return await Promise.resolve(4); } };",
        "function await() { return 9; } var x = 1;",
    ] {
        assert!(
            !code_has_top_level_await(sync_case),
            "expected NO top-level await for: {sync_case}"
        );
    }

    // MUST detect real top-level await including non-strict `await (...)` IIFE pattern from run_torture.js.
    for async_case in [
        "const v = await Promise.resolve(1); v;",
        "const waitRes = await (async () => { const [x] = await Promise.all([1]); return x; })(); waitRes;",
        "const checks = []; function check(n, fn) { checks.push(n); }\nif (true) { const r = await (Promise.resolve(7)); checks.push(r); }",
        "for (let i = 0; i < 1; i++) { await (Promise.resolve(i)); }",
        "try { await [1, 2]; } catch (e) {}",
        "const s = `val=${await (Promise.resolve(9))}`;",
        "for await (const item of items) { console.log(item); }",
    ] {
        assert!(
            code_has_top_level_await(async_case),
            "expected top-level await for: {async_case}"
        );
    }
}

#[tokio::test]
async fn repl_executes_long_script_with_trailing_top_level_await_iife_and_complete_docs() {
    let (_dir, mgr, _backend) = make_test_manager();

    // Verify P1-4: long script with sync declarations, arrow regex, comments, and trailing `const x = await (async () => ...)();`
    let long_script = r#"
        const items = [];
        function add(name, fn) {
          items.push({ name, out: fn() });
        }
        // Arrow regex with flags must not confuse lexical scanner
        add("regex", () => ["Shadow Click"].some(s => /Shadow Click/i.test(s)));
        /* Block comment mentioning await (not real) */
        const meta = { await: "ok" };
        add("prop", () => meta.await);

        const waitRes = await (async () => {
          await asyncSleep(15);
          const vals = await Promise.all([Promise.resolve(20), Promise.resolve(22)]);
          return vals[0] + vals[1];
        })();
        const idx = items.length;
        ({ count: idx, waitRes, items });
    "#;

    let res = eval_obs(&mgr, "tla-long", long_script).await.unwrap();
    assert_eq!(res["value"]["count"], 2);
    assert_eq!(res["value"]["waitRes"], 42);
    assert_eq!(res["value"]["items"][0]["out"], true);
    assert_eq!(res["value"]["items"][1]["out"], "ok");

    // Persistent top-level bindings survive into Turn 2 even after a top-level await turn.
    let turn2 = eval_obs(&mgr, "tla-long", "waitRes + items.length")
        .await
        .unwrap();
    assert_eq!(turn2["value"], 44);

    // Verify P2-5: render_repl_docs includes full drag, cookies, storage, and multi-select selectOption parameters.
    let docs = render_repl_docs(
        Some("browser"),
        AutomationScope::Control,
        AutomationScope::Control,
    );
    for expected in [
        "from_selector",
        "to_selector",
        "from_x",
        "to_y",
        "values|labels|indices",
        "additive?",
        r#"cookies({action:"get"|"set"|"clear""#,
        r#"storage({storage_type|kind:"local"|"session""#,
        "tab_id",
    ] {
        assert!(
            docs.contains(expected),
            "browser REPL docs missing '{expected}':\n{docs}"
        );
    }
}

#[test]
fn top_level_await_detector_covers_escapes_unicode_concise_arrows_and_comments() {
    use super::rewrite::code_has_top_level_await;

    // Escaped quotes, escaped backtick in template, unicode identifiers, comments before `:` in object key
    let tricky_sync = r#"
        const s1 = "escaped \" await \\\" quote";
        const t1 = `escaped \` await \\\` ${1 + 2}`;
        const 变量α = 1;
        const obj = { await /* c */ : 1, b: 2 };
        const f1 = async () => "await"
        const f2 = async () => `await`
        const f3 = async () => /await/i
        const f4 = async () => (await Promise.resolve(1))
        const f5 = async () => [await Promise.resolve(2)]
        const f6 = async () => !await Promise.resolve(false)
        const f7 = async () =>
          1 +
          await Promise.resolve(3)
        const x = 1;
    "#;
    assert!(!code_has_top_level_await(tricky_sync));

    // After a newline-terminated concise arrow, a subsequent top-level `await` IS detected.
    let after_concise =
        "const f = async () => await Promise.resolve(1)\nconst v = await (Promise.resolve(2));";
    assert!(code_has_top_level_await(after_concise));

    // Object key with line comment before colon is still a key, not top-level await.
    assert!(!code_has_top_level_await(
        "const o = { await // comment\n : 1 };"
    ));
    // Empty/EOF after `await` in object literal returns true (not followed by `:`).
    assert!(code_has_top_level_await("const o = { await"));
}

async fn eval_ctrl(mgr: &AutomationManager, sid: &str, code: &str) -> Result<Value> {
    mgr.execute_repl(
        &json!({ "session_id": sid, "code": code }),
        AutomationScope::Control,
        AutomationScope::Control,
    )
    .await
}

#[tokio::test]
async fn repl_wait_for_element_and_signature_hints_work_sync_and_async() {
    let (_dir, mgr, _backend) = make_test_manager();

    // Sync computer.waitForElement finds existing button and returns snapshot_id
    let sync_res = eval_ctrl(
        &mgr,
        "wfe-1",
        "computer.waitForElement({ app: 'Notes', query: 'Save', timeout_ms: 500, poll_ms: 50 })",
    )
    .await
    .expect("sync waitForElement");
    assert_eq!(sync_res["value"]["found"], true);
    assert!(sync_res["value"]["snapshot_id"]
        .as_str()
        .unwrap()
        .starts_with("cs_"));
    assert_eq!(sync_res["value"]["attempts"], 1);

    // Async computer.async.waitForElement timeout returns found=false cleanly
    let timeout_res = eval_ctrl(
        &mgr,
        "wfe-2",
        "await computer.async.waitForElement({ app: 'Notes', query: 'NonExistentButtonXYZ', timeout_ms: 150, poll_ms: 50 })",
    )
    .await
    .expect("async waitForElement timeout");
    assert_eq!(timeout_res["value"]["found"], false);

    // InvalidArgument carries inline method signature hint & retryable flag
    let hint_res = eval_ctrl(
        &mgr,
        "wfe-3",
        r#"
        try {
          computer.click({ button: 'invalid_btn' });
          ({ threw: false });
        } catch (e) {
          ({ threw: true, code: e.code, hint: e.hint || '', retryable: e.retryable });
        }
        "#,
    )
    .await
    .expect("invalid arg catch");
    assert_eq!(hint_res["value"]["threw"], true);
    assert_eq!(hint_res["value"]["code"], "invalid_argument");
    assert!(hint_res["value"]["hint"]
        .as_str()
        .unwrap()
        .contains("Expected: computer.click("));
    assert_eq!(hint_res["value"]["retryable"], false);

    // Verify repl_method_signature_hint covers key browser & computer ops
    for (surface, op) in [
        ("computer", "state"),
        ("computer", "screenshot"),
        ("computer", "scroll"),
        ("computer", "drag"),
        ("computer", "set_value"),
        ("computer", "press_key"),
        ("browser", "state"),
        ("browser", "screenshot"),
        ("browser", "click"),
        ("browser", "hover"),
        ("browser", "drag"),
        ("browser", "scroll"),
        ("browser", "storage"),
        ("browser", "cookies"),
        ("browser", "select_option"),
        ("browser", "handle_dialog"),
    ] {
        assert!(
            super::repl_method_signature_hint(surface, op).is_some(),
            "missing hint for {surface}.{op}"
        );
    }
    assert!(super::repl_method_signature_hint("unknown", "noop").is_none());
}

#[tokio::test]
async fn repl_docs_and_error_hints_cover_tabs_state_shapes_new_tab_alias_and_top_level_return() {
    let (_dir, mgr, _backend) = make_test_manager();

    let browser_docs = super::render_repl_docs(
        Some("browser"),
        AutomationScope::Control,
        AutomationScope::Control,
    );
    assert!(browser_docs.contains("no top-level `return`"));
    assert!(browser_docs.contains("array is `.tabs`"));
    assert!(browser_docs.contains("snapshot?:{elements}"));
    assert!(browser_docs.contains("alias `newTab`"));
    assert!(browser_docs.contains("~10s per-CDP-command timeout"));

    let computer_docs = super::render_repl_docs(
        Some("computer"),
        AutomationScope::Control,
        AutomationScope::Control,
    );
    assert!(computer_docs.contains("coordinate_space?:'logical'|'image'"));

    // Top-level return syntax error includes trailing-expression hint
    let syn_err = mgr
        .execute_repl(
            &json!({ "session_id": "ergo-ret", "code": "const a = 1; return a;" }),
            AutomationScope::Observe,
            AutomationScope::Observe,
        )
        .await
        .unwrap_err()
        .to_structured();
    assert_eq!(syn_err.error_code, "REPL_SYNTAX_ERROR");
    assert!(syn_err
        .hint
        .as_deref()
        .is_some_and(|h| h.contains("final expression")));

    // TypeError: not a function includes tabs/state shape hint
    let type_err = mgr
        .execute_repl(
            &json!({ "session_id": "ergo-type", "code": "const obj = { tabs: [] }; obj.filter(x => x);" }),
            AutomationScope::Observe,
            AutomationScope::Observe,
        )
        .await
        .unwrap_err()
        .to_structured();
    assert_eq!(type_err.error_code, "REPL_RUNTIME_ERROR");
    assert!(type_err
        .hint
        .as_deref()
        .is_some_and(|h| h.contains("browser.tabs()") && h.contains("browser.state()")));

    // browser.newTab is bound as an alias for browser.openTab (sync + async)
    let alias_check = mgr
        .execute_repl(
            &json!({
                "session_id": "ergo-alias",
                "code": "({ sync: typeof browser.newTab, async: typeof browser.async.newTab })"
            }),
            AutomationScope::Observe,
            AutomationScope::Control,
        )
        .await
        .expect("alias check");
    assert_eq!(alias_check["value"]["sync"], "function");
    assert_eq!(alias_check["value"]["async"], "function");
}

#[tokio::test]
async fn repl_devtools_and_traffic_proxy_bridge_sync_async_and_scopes() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        for _ in 0..8 {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req_line = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_string();
                let body = if req_line.contains("/devtools/status") {
                    r#"{"online_pages":2}"#
                } else if req_line.contains("/commands") {
                    r#"{"ok":true}"#
                } else if req_line.contains("/devtools/pages") {
                    r#"{"pages":[{"page_id":"pg_mob"}]}"#
                } else if req_line.contains("/traffic?") {
                    r#"{"records":[{"id":"tr_1"}]}"#
                } else {
                    r#"{"ok":true}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    let (_dir, mgr, _backend) = make_test_manager();
    let base = format!("http://{addr}");

    // Sync + async happy path under Control scope
    let code = format!(
        r#"
        const st = devtools.status({{ admin_url: "{base}" }});
        const [pages, tr] = await Promise.all([
            devtools.async.pages({{ admin_url: "{base}" }}),
            traffic.async.list({{ admin_url: "{base}", limit: 5 }}),
        ]);
        const ev = devtools.eval("pg_mob", "1+1", {{ admin_url: "{base}" }});
        ({{ online: st.online_pages, page: pages.pages[0].page_id, tr: tr.records[0].id, evOk: ev.ok }});
        "#
    );
    let res = mgr
        .execute_repl(
            &json!({ "session_id": "proxy-ok", "code": code }),
            AutomationScope::Observe,
            AutomationScope::Control,
        )
        .await
        .expect("repl proxy bridge");
    assert_eq!(res["value"]["online"], json!(2));
    assert_eq!(res["value"]["page"], json!("pg_mob"));
    assert_eq!(res["value"]["tr"], json!("tr_1"));
    assert_eq!(res["value"]["evOk"], json!(true));

    // Observe scope denies devtools.eval (sync & async)
    let eval_denied = mgr
        .execute_repl(
            &json!({ "session_id": "proxy-obs", "code": format!(r#"devtools.eval("pg_mob", "1", {{ admin_url: "{base}" }})"#) }),
            AutomationScope::None,
            AutomationScope::Observe,
        )
        .await
        .unwrap_err();
    assert!(
        eval_denied.to_string().contains("control") || eval_denied.to_string().contains("Policy")
    );

    let eval_denied_async = mgr
        .execute_repl(
            &json!({ "session_id": "proxy-obs-a", "code": format!(r#"await devtools.async.eval("pg_mob", "1", {{ admin_url: "{base}" }})"#) }),
            AutomationScope::None,
            AutomationScope::Observe,
        )
        .await
        .unwrap_err();
    assert!(
        eval_denied_async.to_string().contains("control")
            || eval_denied_async.to_string().contains("Policy")
    );

    // browser_scope=None denies devtools.status & traffic.list even when computer_scope=Observe
    let none_sync = mgr
        .execute_repl(
            &json!({ "session_id": "proxy-none", "code": format!(r#"devtools.status({{ admin_url: "{base}" }})"#) }),
            AutomationScope::Observe,
            AutomationScope::None,
        )
        .await
        .unwrap_err();
    assert!(none_sync.to_string().contains("observe") || none_sync.to_string().contains("Policy"));

    let none_async = mgr
        .execute_repl(
            &json!({ "session_id": "proxy-none-a", "code": format!(r#"await traffic.async.list({{ admin_url: "{base}" }})"#) }),
            AutomationScope::Observe,
            AutomationScope::None,
        )
        .await
        .unwrap_err();
    assert!(
        none_async.to_string().contains("observe") || none_async.to_string().contains("Policy")
    );

    // Proxy not running surfaces structured error
    let down_err = mgr
        .execute_repl(
            &json!({ "session_id": "proxy-down", "code": r#"devtools.status({ admin_url: "http://127.0.0.1:1" })"# }),
            AutomationScope::None,
            AutomationScope::Observe,
        )
        .await
        .unwrap_err();
    assert!(
        down_err.to_string().contains("not reachable")
            || down_err.to_string().contains("PROXY_NOT_RUNNING")
    );

    server.abort();
}
