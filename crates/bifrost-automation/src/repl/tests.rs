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
