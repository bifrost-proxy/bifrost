use std::sync::Arc;

use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};

use crate::ax::{AxElement, AxRect, AxSnapshot};
use crate::computer::{
    AppSummary, AxQueryOptions, ComputerBackend, ComputerService, DisplayBounds, KeyAction,
    MouseButton, ScreenshotOutput, ScrollDirection, ScrollUnit, WindowSummary,
};
use crate::config::{AutomationConfig, AutomationError, Result};
use crate::keymap::{parse_key_chord, KeyChord, Modifiers};
use crate::policy::{AbortSwitch, AppApprovalStore, AutomationScope};

use super::test_backend::MinimalBackend;

pub(crate) struct CovMockBackend {
    pub(super) calls: Mutex<Vec<String>>,
    pub(crate) windows: RwLock<Vec<WindowSummary>>,
    displays: RwLock<Vec<DisplayBounds>>,
    pub(crate) frontmost: RwLock<Option<AppSummary>>,
    ax_flags: RwLock<[bool; 4]>,
    include_bounds: RwLock<bool>,
    snapshot_counter: Mutex<usize>,
    empty_shot_dims: RwLock<bool>,
    pub(super) cursor: RwLock<(f64, f64)>,
    window_poll_shift: Mutex<usize>,
}

impl CovMockBackend {
    pub(crate) fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            windows: RwLock::new(vec![
                WindowSummary {
                    id: 10,
                    app: "Notes".into(),
                    bundle_id: Some("com.apple.Notes".into()),
                    pid: 100,
                    title: "Daily".into(),
                    x: 0.0,
                    y: 0.0,
                    width: 600.0,
                    height: 500.0,
                    minimized: None,
                    is_private_browser: None,
                },
                WindowSummary {
                    id: 20,
                    app: "Safari".into(),
                    bundle_id: Some("com.apple.Safari".into()),
                    pid: 200,
                    title: "Docs".into(),
                    x: 610.0,
                    y: 0.0,
                    width: 400.0,
                    height: 500.0,
                    minimized: None,
                    is_private_browser: None,
                },
            ]),
            displays: RwLock::new(vec![
                DisplayBounds {
                    id: 1,
                    index: 1,
                    x: 0.0,
                    y: 0.0,
                    width: 1512.0,
                    height: 982.0,
                    is_main: true,
                },
                DisplayBounds {
                    id: 2,
                    index: 2,
                    x: -1920.0,
                    y: 0.0,
                    width: 1920.0,
                    height: 1080.0,
                    is_main: false,
                },
            ]),
            frontmost: RwLock::new(Some(AppSummary {
                id: "com.apple.Notes".into(),
                name: "Notes".into(),
                pid: 100,
                active: true,
            })),
            ax_flags: RwLock::new([false, false, true, true]),
            include_bounds: RwLock::new(true),
            snapshot_counter: Mutex::new(0),
            empty_shot_dims: RwLock::new(false),
            cursor: RwLock::new((100.0, 200.0)),
            window_poll_shift: Mutex::new(0),
        }
    }

    fn record(&self, msg: String) {
        self.calls.lock().push(msg);
    }
}

impl ComputerBackend for CovMockBackend {
    fn list_apps(&self) -> Result<Vec<AppSummary>> {
        Ok(vec![AppSummary {
            id: "com.apple.Notes".into(),
            name: "Notes".into(),
            pid: 100,
            active: true,
        }])
    }
    fn list_windows(&self) -> Result<Vec<WindowSummary>> {
        let mut wins = self.windows.read().clone();
        let mut shift = self.window_poll_shift.lock();
        if *shift > 0 {
            if let Some(first) = wins.first_mut() {
                first.x += (*shift as f64) * 10.0;
            }
            *shift -= 1;
        }
        Ok(wins)
    }
    fn list_displays(&self) -> Result<Vec<DisplayBounds>> {
        Ok(self.displays.read().clone())
    }
    fn frontmost_app(&self) -> Result<Option<AppSummary>> {
        Ok(self.frontmost.read().clone())
    }
    fn activate_app(&self, app: &str) -> Result<()> {
        self.record(format!("activate:{app}"));
        Ok(())
    }
    fn get_ax_tree(
        &self,
        app: Option<&str>,
        _pid: Option<u32>,
        opts: AxQueryOptions,
    ) -> Result<AxSnapshot> {
        self.record(format!("ax_tree:{app:?},auto_launch={}", opts.auto_launch));
        let mut counter = self.snapshot_counter.lock();
        *counter += 1;
        let bounds = if *self.include_bounds.read() {
            Some(AxRect {
                x: 20.0,
                y: 30.0,
                width: 40.0,
                height: 20.0,
            })
        } else {
            None
        };
        let mk_el = |index,
                     role: &str,
                     name: &str,
                     value: Option<String>,
                     focused,
                     actions: Vec<&str>,
                     bid: &str| {
            AxElement {
                index,
                depth: 0,
                role: role.into(),
                subrole: None,
                name: Some(name.into()),
                value,
                placeholder: None,
                description: None,
                focused,
                disabled: false,
                selected: false,
                expanded: None,
                selected_text: None,
                actions: actions.into_iter().map(str::to_string).collect(),
                bounds: bounds.clone(),
                backend_id: Some(bid.into()),
                frame_id: None,
            }
        };
        Ok(AxSnapshot {
            title: Some("Win".into()),
            url: None,
            app: app.map(str::to_string).or(Some("Notes".into())),
            focused_element: Some(1),
            elements: vec![
                mk_el(
                    1,
                    "AXTextField",
                    "Editor",
                    Some(format!("v{}", *counter)),
                    true,
                    vec!["AXPress", "AXConfirm"],
                    "e1",
                ),
                mk_el(2, "AXButton", "Save", None, false, vec!["AXPress"], "e2"),
                mk_el(
                    3,
                    "AXStaticText",
                    "Status",
                    Some("Ready".into()),
                    false,
                    vec![],
                    "e3",
                ),
            ],
            ..Default::default()
        })
    }
    fn screenshot(
        &self,
        window_id: Option<u64>,
        _max_width: u32,
        _blocked_window_ids: &[u64],
    ) -> Result<ScreenshotOutput> {
        if *self.empty_shot_dims.read() {
            return Ok(ScreenshotOutput {
                mime_type: "image/png".into(),
                data_base64: "AAAA".into(),
                ..ScreenshotOutput::default()
            });
        }
        Ok(ScreenshotOutput {
            mime_type: "image/png".into(),
            data_base64: "AAAA".into(),
            width: Some(1000),
            height: Some(800),
            logical_width: Some(500.0),
            logical_height: Some(400.0),
            scale_x: Some(2.0),
            scale_y: Some(2.0),
            origin_x: Some(10.0),
            origin_y: Some(20.0),
            window_id,
            display_index: None,
            app: Some("Notes".into()),
            coordinate_space: Some("image".into()),
            ..ScreenshotOutput::default()
        })
    }
    fn screenshot_with_display(
        &self,
        window_id: Option<u64>,
        display_index: Option<usize>,
        max_width: u32,
        blocked_window_ids: &[u64],
    ) -> Result<ScreenshotOutput> {
        self.record(format!("shot_disp:{window_id:?},{display_index:?}"));
        let mut out = self.screenshot(window_id, max_width, blocked_window_ids)?;
        out.display_index = display_index;
        Ok(out)
    }
    fn click(&self, x: f64, y: f64, button: MouseButton, click_count: u32) -> Result<()> {
        self.record(format!("click:{x},{y},{button:?},{click_count}"));
        Ok(())
    }
    fn click_with_options(
        &self,
        x: f64,
        y: f64,
        button: MouseButton,
        click_count: u32,
        modifiers: Modifiers,
        duration_ms: u64,
    ) -> Result<()> {
        self.record(format!(
            "click_opt:{x},{y},{button:?},{click_count},{},{duration_ms}",
            modifiers.meta
        ));
        Ok(())
    }
    fn mouse_move(&self, x: f64, y: f64) -> Result<()> {
        *self.cursor.write() = (x, y);
        self.record(format!("move:{x},{y}"));
        Ok(())
    }
    fn cursor_position(&self) -> Result<(f64, f64)> {
        Ok(*self.cursor.read())
    }
    fn manage_window(
        &self,
        window_id: Option<u64>,
        app: Option<&str>,
        focus: bool,
        x: Option<f64>,
        y: Option<f64>,
        width: Option<f64>,
        height: Option<f64>,
    ) -> Result<Value> {
        self.record(format!(
            "win_manage:{window_id:?},{app:?},{focus},{x:?},{y:?},{width:?},{height:?}"
        ));
        Ok(json!({
            "window": {
                "window_id": window_id,
                "app": app,
                "focused": focus,
                "bounds": { "x": x.unwrap_or(0.0), "y": y.unwrap_or(0.0), "width": width.unwrap_or(600.0), "height": height.unwrap_or(500.0) }
            }
        }))
    }
    fn type_text(&self, text: &str) -> Result<()> {
        self.record(format!("type:{text}"));
        Ok(())
    }
    fn press_key(&self, chord: &KeyChord) -> Result<()> {
        self.record(format!("key:{}", chord.dom_key));
        Ok(())
    }
    fn press_key_with_options(
        &self,
        chord: &KeyChord,
        duration_ms: u64,
        action: KeyAction,
    ) -> Result<()> {
        self.record(format!(
            "key_opt:{},{duration_ms},{action:?}",
            chord.dom_key
        ));
        Ok(())
    }
    fn scroll(
        &self,
        x: Option<f64>,
        y: Option<f64>,
        direction: ScrollDirection,
        amount: i32,
    ) -> Result<()> {
        self.record(format!("scroll:{x:?},{y:?},{direction:?},{amount}"));
        Ok(())
    }
    fn scroll_with_unit(
        &self,
        x: Option<f64>,
        y: Option<f64>,
        direction: ScrollDirection,
        amount: i32,
        unit: ScrollUnit,
    ) -> Result<()> {
        self.record(format!(
            "scroll_u:{x:?},{y:?},{direction:?},{amount},{unit:?}"
        ));
        Ok(())
    }
    fn drag(&self, from_x: f64, from_y: f64, to_x: f64, to_y: f64) -> Result<()> {
        self.record(format!("drag:{from_x},{from_y}->{to_x},{to_y}"));
        Ok(())
    }
    fn drag_with_options(
        &self,
        path: &[(f64, f64)],
        duration_ms: u64,
        steps: usize,
        modifiers: Modifiers,
        abort: &AbortSwitch,
    ) -> Result<()> {
        abort.check()?;
        self.record(format!(
            "drag_opt:{},{duration_ms},{steps},{},{},{},{}",
            path.len(),
            modifiers.shift,
            modifiers.ctrl,
            modifiers.alt,
            modifiers.meta
        ));
        Ok(())
    }
    fn paste(&self, text: &str) -> Result<()> {
        self.record(format!("paste:{text}"));
        Ok(())
    }
    fn paste_rich(&self, text: &str, html: Option<&str>, markdown: Option<&str>) -> Result<()> {
        self.record(format!(
            "paste_rich:{text},{},{}",
            html.is_some(),
            markdown.is_some()
        ));
        Ok(())
    }
    #[cfg(target_os = "macos")]
    fn ax_press_at(&self, pid: i32, _x: f64, _y: f64) -> Result<bool> {
        assert_eq!(pid, 100);
        Ok(self.ax_flags.read()[0])
    }
    fn ax_press(&self, idx: usize) -> Result<bool> {
        self.record(format!("ax_press:{idx}"));
        Ok(self.ax_flags.read()[0])
    }
    fn ax_set_value(&self, idx: usize, val: &str) -> Result<bool> {
        self.record(format!("ax_set_value:{idx},{val}"));
        Ok(self.ax_flags.read()[1])
    }
    fn ax_perform_action(&self, idx: usize, action: &str) -> Result<bool> {
        self.record(format!("ax_action:{idx},{action}"));
        Ok(self.ax_flags.read()[2])
    }
    fn ax_select_text(
        &self,
        idx: usize,
        text: Option<&str>,
        prefix: Option<&str>,
        suffix: Option<&str>,
        start: Option<usize>,
        length: Option<usize>,
    ) -> Result<bool> {
        self.record(format!(
            "ax_select:{idx},{text:?},{prefix:?},{suffix:?},{start:?},{length:?}"
        ));
        Ok(self.ax_flags.read()[3])
    }
    fn ax_select_text_with_mode(
        &self,
        idx: usize,
        text: Option<&str>,
        prefix: Option<&str>,
        suffix: Option<&str>,
        start: Option<usize>,
        length: Option<usize>,
        selection_type: Option<&str>,
    ) -> Result<bool> {
        self.record(format!(
            "ax_select_m:{idx},{text:?},{prefix:?},{suffix:?},{start:?},{length:?},{selection_type:?}"
        ));
        Ok(self.ax_flags.read()[3])
    }
}

fn fast_cfg() -> AutomationConfig {
    let mut cfg = AutomationConfig::default();
    cfg.computer_use.settle_ms = 0;
    cfg
}

fn ctrl(svc: &ComputerService, op: &str, args: Value, cfg: &AutomationConfig) -> Result<Value> {
    svc.execute_command(op, &args, AutomationScope::Control, cfg)
}

fn obs(svc: &ComputerService, op: &str, args: Value, cfg: &AutomationConfig) -> Result<Value> {
    svc.execute_command(op, &args, AutomationScope::Observe, cfg)
}

#[test]
fn default_trait_methods_and_service_constructors() {
    let b = MinimalBackend::new();
    let abort = AbortSwitch::new();
    let chord = parse_key_chord("Return").unwrap();

    assert!(b.frontmost_app().unwrap().is_none());
    assert!(b.list_displays().unwrap().is_empty());
    assert!(b.list_installed_apps().unwrap().is_empty());
    assert_eq!(b.ui_busy_and_signature().unwrap(), (false, String::new()));
    assert!(b.get_document_text(None, None, 1000).unwrap().is_none());
    assert!(!b.is_screen_locked());
    assert!(!b.ax_press(1).unwrap());
    assert!(!b.ax_set_value(1, "x").unwrap());
    assert!(!b.ax_perform_action(1, "AXPress").unwrap());
    assert!(!b.ax_select_text(1, None, None, None, None, None).unwrap());
    assert!(!b
        .ax_select_text_with_mode(1, None, None, None, None, None, Some("cursor_before"))
        .unwrap());
    assert_eq!(
        b.screenshot_with_display(None, Some(2), 1920, &[])
            .unwrap()
            .mime_type,
        "image/png"
    );
    assert_eq!(
        b.screenshot_with_options(None, None, true, 1920, &[])
            .unwrap()
            .mime_type,
        "image/png"
    );
    b.click_with_options(3.0, 4.0, MouseButton::Left, 1, Modifiers::default(), 20)
        .unwrap();
    b.scroll_with_unit(None, None, ScrollDirection::Down, 2, ScrollUnit::Page)
        .unwrap();
    assert!(matches!(
        b.mouse_move(1.0, 2.0),
        Err(AutomationError::Unsupported(_))
    ));
    assert!(matches!(
        b.cursor_position(),
        Err(AutomationError::Unsupported(_))
    ));
    assert!(matches!(
        b.manage_window(None, None, true, None, None, None, None),
        Err(AutomationError::Unsupported(_))
    ));
    assert!(matches!(
        b.manage_window_with_action(None, None, false, None, None, None, None, Some("minimize")),
        Err(AutomationError::Unsupported(_))
    ));
    assert!(matches!(
        b.drag_start(1.0, 2.0, Modifiers::default()),
        Err(AutomationError::Unsupported(_))
    ));
    assert!(matches!(
        b.drag_move(3.0, 4.0, 4, 100, Modifiers::default(), &abort),
        Err(AutomationError::Unsupported(_))
    ));
    assert!(matches!(
        b.drag_end(3.0, 4.0, Modifiers::default()),
        Err(AutomationError::Unsupported(_))
    ));
    assert!(matches!(
        b.clipboard_get(),
        Err(AutomationError::Unsupported(_))
    ));
    assert!(matches!(
        b.clipboard_set("hi", None, None),
        Err(AutomationError::Unsupported(_))
    ));
    b.press_key_with_options(&chord, 0, KeyAction::Press)
        .unwrap();
    b.paste_rich("hello", Some("<b>h</b>"), Some("**h**"))
        .unwrap();
    b.ensure_escape_listener(&abort);
    b.on_takeover_start(&abort);
    b.on_takeover_end();

    // Default drag_with_options: valid path, <2 points, and aborted.
    b.drag_with_options(
        &[(1.0, 2.0), (5.0, 6.0), (9.0, 10.0)],
        100,
        4,
        Modifiers::default(),
        &abort,
    )
    .unwrap();
    assert!(matches!(
        b.drag_with_options(&[(1.0, 2.0)], 100, 4, Modifiers::default(), &abort),
        Err(AutomationError::InvalidArgument(_))
    ));
    abort.trigger("stop");
    assert!(matches!(
        b.drag_with_options(
            &[(1.0, 2.0), (3.0, 4.0)],
            100,
            4,
            Modifiers::default(),
            &abort
        ),
        Err(AutomationError::Aborted(_))
    ));
    abort.reset();

    let calls = b.calls.lock();
    assert!(calls.iter().any(|c| c == "press:Enter"));
    assert!(calls.iter().any(|c| c == "paste:hello"));
    assert!(calls.iter().any(|c| c == "drag:1,2->9,10"));

    // Default backend constructor and permissions_report.
    let default_svc = ComputerService::with_default_backend(AbortSwitch::new());
    let perms = default_svc.permissions_report();
    assert!(!perms.platform.is_empty());
    let with_app = ComputerService::with_default_backend_and_approvals(
        AbortSwitch::new(),
        AppApprovalStore::new(),
    );
    with_app.on_abort();
}

#[test]
fn windows_filtering_state_diff_screenshot_and_approvals_branches() {
    let mock = Arc::new(CovMockBackend::new());
    let svc = ComputerService::new(mock.clone(), AbortSwitch::new());
    let mut cfg = fast_cfg();

    // Windows without filter returns all windows.
    let all_wins = obs(&svc, "windows", json!({}), &cfg).unwrap();
    assert_eq!(all_wins["windows"].as_array().unwrap().len(), 2);

    // Windows filtered by bundle_id substring (does not match app name "Safari" directly if searching "com.apple.safari").
    let by_bundle = obs(&svc, "windows", json!({"app": "com.apple.safari"}), &cfg).unwrap();
    assert_eq!(by_bundle["windows"].as_array().unwrap().len(), 1);
    assert_eq!(by_bundle["windows"][0]["app"], "Safari");

    // Windows filtered by non-matching app.
    let none_wins = obs(&svc, "windows", json!({"app": "NonExistent"}), &cfg).unwrap();
    assert!(none_wins["windows"].as_array().unwrap().is_empty());

    // State with pid (triggers find_scoped_window for "state") and disable_diff: false (first full, second diff),
    // then disable_diff: true.
    let s1 = obs(&svc, "state", json!({"pid": 100}), &cfg).unwrap();
    assert_eq!(s1["is_diff"], false);
    assert!(s1.get("snapshot").is_none());
    assert!(s1.get("screenshot").is_none());

    let s2 = obs(&svc, "state", json!({"pid": 100, "query": "   "}), &cfg).unwrap();
    assert_eq!(s2["is_diff"], true);
    assert!(
        s2.get("snapshot").is_none(),
        "diff state must omit bulky snapshot by default"
    );

    let s2_explicit = obs(
        &svc,
        "state",
        json!({"pid": 100, "include_snapshot": true}),
        &cfg,
    )
    .unwrap();
    assert_eq!(s2_explicit["is_diff"], true);
    assert!(s2_explicit.get("snapshot").is_some());

    let s3 = obs(
        &svc,
        "state",
        json!({"disable_diff": true, "include_screenshot": true}),
        &cfg,
    )
    .unwrap();
    assert_eq!(s3["is_diff"], false);
    assert!(s3["screenshot"].is_object());

    // Screenshot with window_id found & allowed, --app window resolution, format validation, and empty dims.
    obs(&svc, "screenshot", json!({"window_id": 10}), &cfg).unwrap();
    obs(&svc, "screenshot", json!({"window_id": 999}), &cfg).unwrap();
    let app_shot = obs(
        &svc,
        "screenshot",
        json!({"app": "Safari", "format": "png"}),
        &cfg,
    )
    .unwrap();
    assert_eq!(app_shot["window_id"], 20);
    let missing_app_shot =
        obs(&svc, "screenshot", json!({"app": "NoSuchWindowApp"}), &cfg).unwrap_err();
    assert!(matches!(missing_app_shot, AutomationError::NotFound(_)));
    let bad_fmt_shot = obs(&svc, "screenshot", json!({"format": "bmp"}), &cfg).unwrap_err();
    assert!(matches!(bad_fmt_shot, AutomationError::InvalidArgument(_)));
    *mock.empty_shot_dims.write() = true;
    obs(&svc, "screenshot", json!({}), &cfg).unwrap();
    *mock.empty_shot_dims.write() = false;

    // Frontmost app None falls through enforce_request_policy to enforce_app_policy(cfg, None, None).
    *mock.frontmost.write() = None;
    obs(&svc, "screenshot", json!({}), &cfg).unwrap();
    *mock.frontmost.write() = Some(AppSummary {
        id: "com.apple.Notes".into(),
        name: "Notes".into(),
        pid: 100,
        active: true,
    });

    // approve_app / deny_app edge cases: missing args, whitespace, bundle_id only, disabled config.
    assert!(matches!(
        ctrl(&svc, "approve_app", json!({}), &cfg),
        Err(AutomationError::InvalidArgument(_))
    ));
    assert!(matches!(
        ctrl(&svc, "deny_app", json!({"app": "   "}), &cfg),
        Err(AutomationError::InvalidArgument(_))
    ));
    let approved_bundle = ctrl(
        &svc,
        "approve_app",
        json!({"bundle_id": "com.apple.Notes"}),
        &cfg,
    )
    .unwrap();
    assert_eq!(approved_bundle["approved"], "com.apple.Notes");
    let denied_both = ctrl(
        &svc,
        "deny_app",
        json!({"app": "Notes", "bundle_id": "com.apple.Notes"}),
        &cfg,
    )
    .unwrap();
    assert_eq!(denied_both["denied"], "Notes");

    cfg.computer_use.enabled = false;
    assert!(matches!(
        ctrl(&svc, "approve_app", json!({"app": "Notes"}), &cfg),
        Err(AutomationError::PolicyDenied(_))
    ));
    cfg.computer_use.enabled = true;

    // Abort default reason (no reason arg) and reset.
    let aborted = ctrl(&svc, "abort", json!({}), &cfg).unwrap();
    assert_eq!(aborted["aborted"], true);
    assert_eq!(aborted["reason"], "aborted by command");
    let reset = ctrl(&svc, "abort", json!({"reset": true}), &cfg).unwrap();
    assert_eq!(reset["aborted"], false);
}

#[test]
fn click_set_value_actions_select_text_and_unknown_command_branches() {
    let mock = Arc::new(CovMockBackend::new());
    let svc = ComputerService::new(mock.clone(), AbortSwitch::new());
    let mut cfg = fast_cfg();
    cfg.computer_use.enable_escape_abort = false;

    // Unknown command and missing/invalid args return InvalidArgument.
    for (op, args) in [
        ("totally_unknown_op", json!({})),
        ("activate", json!({})),
        ("type_text", json!({})),
        ("paste", json!({})),
        ("press_key", json!({})),
        ("set_value", json!({})),
        ("set_value", json!({"element_index": 1})),
        ("perform_action", json!({})),
        ("select_text", json!({})),
        ("click", json!({"element_index": 1})),
        ("click", json!({"x": 10})),
        (
            "click",
            json!({"x": 10, "y": 20, "coordinate_space": "physical"}),
        ),
    ] {
        assert!(matches!(
            ctrl(&svc, op, args, &cfg),
            Err(AutomationError::InvalidArgument(_))
        ));
    }

    // Click buttons: right, r, middle, m, double-click, left fallback.
    for (btn, expected_btn, count) in [
        ("right", "right", 1),
        ("r", "right", 1),
        ("middle", "middle", 1),
        ("m", "middle", 2),
        ("l", "left", 5),
    ] {
        let res = ctrl(
            &svc,
            "click",
            json!({"x": 100, "y": 100, "button": btn, "click_count": count}),
            &cfg,
        )
        .unwrap();
        assert_eq!(res["clicked"]["button"], expected_btn);
        assert_eq!(res["clicked"]["click_count"], count.min(3));
    }
    assert!(matches!(
        ctrl(
            &svc,
            "click",
            json!({"x": 100, "y": 100, "button": "other"}),
            &cfg
        ),
        Err(AutomationError::InvalidArgument(_))
    ));

    // Populate AX state with bounds=None to test no-bounds error paths on click & set_value fallback.
    *mock.include_bounds.write() = false;
    obs(&svc, "state", json!({}), &cfg).unwrap();

    // Missing element_index -> NotFound.
    assert!(matches!(
        ctrl(&svc, "click", json!({"element_index": 99}), &cfg),
        Err(AutomationError::NotFound(_))
    ));
    // Element without bounds on coordinate click -> InvalidArgument.
    assert!(matches!(
        ctrl(
            &svc,
            "click",
            json!({"element_index": 1, "prefer_ax": false}),
            &cfg
        ),
        Err(AutomationError::InvalidArgument(_))
    ));
    // Element without bounds on set_value fallback -> InvalidArgument.
    mock.ax_flags.write()[1] = false;
    assert!(matches!(
        ctrl(
            &svc,
            "set_value",
            json!({"element_index": 1, "value": "abc"}),
            &cfg
        ),
        Err(AutomationError::InvalidArgument(_))
    ));

    // Populate AX state WITH bounds.
    *mock.include_bounds.write() = true;
    obs(&svc, "state", json!({}), &cfg).unwrap();

    // perform_action with default ("AXPress"), custom ("AXConfirm"), whitespace falling back to default.
    let a1 = ctrl(&svc, "perform_action", json!({"element_index": 1}), &cfg).unwrap();
    assert_eq!(a1["performed"]["action"], "AXPress");
    let a2 = ctrl(
        &svc,
        "perform_action",
        json!({"element_index": 1, "action": "AXConfirm"}),
        &cfg,
    )
    .unwrap();
    assert_eq!(a2["performed"]["action"], "AXConfirm");
    let a3 = ctrl(
        &svc,
        "perform_secondary_action",
        json!({"element_index": 1, "action": "  "}),
        &cfg,
    )
    .unwrap();
    assert_eq!(a3["performed"]["action"], "AXShowMenu");

    // select_text with start/length/suffix and failure when backend returns false.
    let st = ctrl(
        &svc,
        "select_text",
        json!({"element_index": 1, "start": 0, "length": 3, "suffix": "!"}),
        &cfg,
    )
    .unwrap();
    assert_eq!(st["selected_text"]["start"], 0);
    assert_eq!(st["selected_text"]["length"], 3);

    mock.ax_flags.write()[3] = false;
    assert!(matches!(
        ctrl(&svc, "select_text", json!({"element_index": 1}), &cfg),
        Err(AutomationError::ComputerUse(_))
    ));

    // prepare_element point policy check when element center is inside a blocked window.
    mock.windows.write().insert(
        0,
        WindowSummary {
            id: 30,
            app: "1Password".into(),
            bundle_id: Some("com.1password.1password".into()),
            pid: 300,
            title: "Vault".into(),
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
            minimized: None,
            is_private_browser: None,
        },
    );
    assert!(matches!(
        ctrl(&svc, "perform_action", json!({"element_index": 1}), &cfg),
        Err(AutomationError::PolicyDenied(_))
    ));
}

#[test]
fn keys_scroll_and_drag_comprehensive_branches() {
    let mock = Arc::new(CovMockBackend::new());
    let svc = ComputerService::new(mock.clone(), AbortSwitch::new());
    let cfg = fast_cfg();

    // press_key with explicit actions: press, down, up, and invalid action.
    assert_eq!(
        ctrl(
            &svc,
            "press_key",
            json!({"key": "a", "action": "press", "duration_ms": 99999}),
            &cfg
        )
        .unwrap()["duration_ms"],
        5000
    );
    assert_eq!(
        ctrl(
            &svc,
            "press_key",
            json!({"key": "a", "action": "down"}),
            &cfg
        )
        .unwrap()["action"],
        "down"
    );
    assert_eq!(
        ctrl(
            &svc,
            "press_key",
            json!({"key": "Super+q", "action": "up"}),
            &cfg
        )
        .unwrap()["action"],
        "up"
    );
    assert!(matches!(
        ctrl(
            &svc,
            "press_key",
            json!({"key": "a", "action": "hold"}),
            &cfg
        ),
        Err(AutomationError::InvalidArgument(_))
    ));

    // Prepare state & screenshot for scroll & drag tests.
    obs(&svc, "state", json!({}), &cfg).unwrap();
    obs(&svc, "screenshot", json!({}), &cfg).unwrap();

    // Scroll all 4 directions, default amount, no coords, element_index, and image coords.
    let s_def = ctrl(&svc, "scroll", json!({}), &cfg).unwrap();
    assert_eq!(s_def["scrolled"]["direction"], "down");
    assert_eq!(s_def["scrolled"]["amount"], 5);

    for (dir_in, expected) in [
        ("u", "up"),
        ("up", "up"),
        ("l", "left"),
        ("left", "left"),
        ("r", "right"),
        ("right", "right"),
        ("down", "down"),
    ] {
        let r = ctrl(&svc, "scroll", json!({"direction": dir_in}), &cfg).unwrap();
        assert_eq!(r["scrolled"]["direction"], expected);
    }

    ctrl(
        &svc,
        "scroll",
        json!({"direction": "down", "element_index": 1}),
        &cfg,
    )
    .unwrap();
    ctrl(
        &svc,
        "scroll",
        json!({"direction": "up", "x": 100, "y": 100, "coordinate_space": "image"}),
        &cfg,
    )
    .unwrap();

    // Drag validation errors: short path, malformed path pairs, missing endpoints, invalid modifiers.
    for args in [
        json!({"path": [[1, 2]]}),
        json!({"path": [[1], [2, 3]]}),
        json!({"path": [["a", 2], [3, 4]]}),
        json!({"from_x": 1, "from_y": 2, "to_x": 3}),
        json!({"from_x": 1, "from_y": 2, "to_x": 3, "to_y": 4, "modifiers": [123]}),
        json!({"from_x": 1, "from_y": 2, "to_x": 3, "to_y": 4, "modifiers": ["hyper"]}),
    ] {
        assert!(matches!(
            ctrl(&svc, "drag", args, &cfg),
            Err(AutomationError::InvalidArgument(_))
        ));
    }

    // Drag with all valid modifier aliases.
    let dr = ctrl(
        &svc,
        "drag",
        json!({
            "from_x": 10, "from_y": 20, "to_x": 50, "to_y": 60,
            "modifiers": ["shift", "ctrl", "control", "alt", "option", "super", "cmd", "command", "meta"]
        }),
        &cfg,
    )
    .unwrap();
    assert_eq!(dr["dragged"]["waypoints"], 2);
}

#[test]
fn p0_p1_launch_window_manage_displays_smart_coords_scroll_move_approvals_and_adaptive_settle() {
    let dir = tempfile::tempdir().unwrap();
    let approvals = AppApprovalStore::with_storage(dir.path().join("approvals.json"));
    let mock = Arc::new(CovMockBackend::new());
    let abort = AbortSwitch::new();
    let svc = ComputerService::with_approvals(mock.clone(), abort.clone(), approvals);
    let mut cfg = fast_cfg();

    // Compact status omits empty approvals; verbose status includes full approvals snapshot.
    let st = obs(&svc, "status", json!({}), &cfg).unwrap();
    assert_eq!(st["displays"].as_array().unwrap().len(), 2);
    assert!(st.get("approvals").is_none());
    let st_verbose = obs(&svc, "status", json!({"verbose": true}), &cfg).unwrap();
    assert_eq!(st_verbose["approvals"]["always"], json!([]));

    // launch_app: validation, policy enforcement, and success.
    assert!(matches!(
        ctrl(&svc, "launch_app", json!({}), &cfg),
        Err(AutomationError::InvalidArgument(_))
    ));
    assert!(matches!(
        ctrl(&svc, "launch_app", json!({"app": "   "}), &cfg),
        Err(AutomationError::InvalidArgument(_))
    ));
    assert!(matches!(
        ctrl(&svc, "launch_app", json!({"app": "1Password"}), &cfg),
        Err(AutomationError::PolicyDenied(_))
    ));
    let launched = ctrl(&svc, "launch_app", json!({"app": "com.apple.Notes"}), &cfg).unwrap();
    assert_eq!(launched["launched"], "com.apple.Notes");

    // state auto_launch defaults to true when app is provided, false otherwise, and honors override.
    obs(&svc, "state", json!({"app": "Notes"}), &cfg).unwrap();
    obs(
        &svc,
        "state",
        json!({"app": "Notes", "auto_launch": false}),
        &cfg,
    )
    .unwrap();
    obs(&svc, "state", json!({}), &cfg).unwrap();
    assert!(mock
        .calls
        .lock()
        .iter()
        .any(|c| c == "ax_tree:Some(\"Notes\"),auto_launch=true"));
    assert!(mock
        .calls
        .lock()
        .iter()
        .any(|c| c == "ax_tree:Some(\"Notes\"),auto_launch=false"));
    assert!(mock
        .calls
        .lock()
        .iter()
        .any(|c| c == "ax_tree:None,auto_launch=false"));

    // window_manage validation & execution + window_id policy scoping.
    for args in [
        json!({}),
        json!({"x": 10}),
        json!({"width": 400}),
        json!({"width": 0, "height": 400}),
    ] {
        assert!(matches!(
            ctrl(&svc, "window_manage", args, &cfg),
            Err(AutomationError::InvalidArgument(_))
        ));
    }
    let wm = ctrl(
        &svc,
        "window_manage",
        json!({"window_id": 10, "focus": true, "x": 50, "y": 60, "width": 800, "height": 600}),
        &cfg,
    )
    .unwrap();
    assert_eq!(wm["window"]["focused"], true);
    assert_eq!(wm["window"]["bounds"]["width"], 800.0);

    // window_manage targeting a blocked window_id and mouse_move into a blocked window are denied by policy.
    mock.windows.write().push(WindowSummary {
        id: 202,
        app: "1Password".into(),
        bundle_id: Some("com.1password.1password".into()),
        pid: 999,
        title: "Vault".into(),
        x: 900.0,
        y: 900.0,
        width: 200.0,
        height: 200.0,
        minimized: None,
        is_private_browser: None,
    });
    assert!(matches!(
        ctrl(
            &svc,
            "window_manage",
            json!({"window_id": 202, "focus": true}),
            &cfg
        ),
        Err(AutomationError::PolicyDenied(_))
    ));
    assert!(matches!(
        ctrl(
            &svc,
            "mouse_move",
            json!({"x": 950, "y": 950, "coordinate_space": "logical"}),
            &cfg
        ),
        Err(AutomationError::PolicyDenied(_))
    ));
    mock.windows.write().pop();

    // Coordinate space defaults: anonymous CLI calls stay in logical space unless explicit
    // `coordinate_space: "image"` is passed; session-scoped REPL calls auto-map within TTL.
    let c_before = ctrl(&svc, "click", json!({"x": 100, "y": 80}), &cfg).unwrap();
    assert_eq!(
        (
            c_before["clicked"]["x"].as_f64(),
            c_before["clicked"]["y"].as_f64()
        ),
        (Some(100.0), Some(80.0))
    );

    let shot = obs(&svc, "screenshot", json!({"display_index": 2}), &cfg).unwrap();
    assert_eq!(shot["display_index"], 2);

    // Anonymous click without `_session_id` and without `coordinate_space` stays logical.
    let c_anon = ctrl(&svc, "click", json!({"x": 100, "y": 80}), &cfg).unwrap();
    assert_eq!(
        (
            c_anon["clicked"]["x"].as_f64(),
            c_anon["clicked"]["y"].as_f64()
        ),
        (Some(100.0), Some(80.0))
    );
    assert_eq!(c_anon["clicked"]["coordinate_space"], "logical");

    // Anonymous click with explicit `coordinate_space: "image"` maps (100,80) -> (60,60).
    let c_explicit_img = ctrl(
        &svc,
        "click",
        json!({"x": 100, "y": 80, "coordinate_space": "image"}),
        &cfg,
    )
    .unwrap();
    assert_eq!(
        (
            c_explicit_img["clicked"]["x"].as_f64(),
            c_explicit_img["clicked"]["y"].as_f64()
        ),
        (Some(60.0), Some(60.0))
    );

    // Session-scoped screenshot + click with matching `_session_id` auto-maps to "image".
    let _ = obs(
        &svc,
        "screenshot",
        json!({"display_index": 2, "_session_id": "repl-1"}),
        &cfg,
    )
    .unwrap();
    let c_smart = ctrl(
        &svc,
        "click",
        json!({"x": 100, "y": 80, "modifiers": ["Super"], "duration_ms": 25, "_session_id": "repl-1"}),
        &cfg,
    )
    .unwrap();
    assert_eq!(
        (
            c_smart["clicked"]["x"].as_f64(),
            c_smart["clicked"]["y"].as_f64()
        ),
        (Some(60.0), Some(60.0))
    );
    assert_eq!(c_smart["clicked"]["duration_ms"], 25);

    // Explicit logical overrides session smart default.
    let c_logical = ctrl(
        &svc,
        "click",
        json!({"x": 100, "y": 80, "coordinate_space": "logical", "_session_id": "repl-1"}),
        &cfg,
    )
    .unwrap();
    assert_eq!(
        (
            c_logical["clicked"]["x"].as_f64(),
            c_logical["clicked"]["y"].as_f64()
        ),
        (Some(100.0), Some(80.0))
    );

    // Element click with modifiers skips ax_press and uses coordinate click_with_options.
    mock.ax_flags.write()[0] = true;
    let c_mod_el = ctrl(
        &svc,
        "click",
        json!({"element_index": 1, "modifiers": ["Cmd"]}),
        &cfg,
    )
    .unwrap();
    assert_eq!(c_mod_el["clicked"]["method"], "coordinate");

    // Scroll units: pixel, page, fractional pages, invalid unit, invalid pages.
    let spx = ctrl(
        &svc,
        "scroll",
        json!({"direction": "down", "amount": 120, "unit": "pixel"}),
        &cfg,
    )
    .unwrap();
    assert_eq!(spx["scrolled"]["unit"], "pixel");
    let spg = ctrl(
        &svc,
        "scroll",
        json!({"direction": "down", "pages": 2}),
        &cfg,
    )
    .unwrap();
    assert_eq!(spg["scrolled"]["unit"], "page");
    assert_eq!(spg["scrolled"]["amount"], 2);
    let sfr = ctrl(
        &svc,
        "scroll",
        json!({"direction": "up", "pages": 0.5}),
        &cfg,
    )
    .unwrap();
    assert_eq!(sfr["scrolled"]["unit"], "line");
    assert_eq!(sfr["scrolled"]["amount"], 6);
    assert!(matches!(
        ctrl(&svc, "scroll", json!({"unit": "meters"}), &cfg),
        Err(AutomationError::InvalidArgument(_))
    ));
    assert!(matches!(
        ctrl(&svc, "scroll", json!({"pages": 0}), &cfg),
        Err(AutomationError::InvalidArgument(_))
    ));

    // select_text with cursor_before / cursor_after / invalid selection_type.
    let sb = ctrl(
        &svc,
        "select_text",
        json!({"element_index": 1, "text": "v1", "selection_type": "cursor_before"}),
        &cfg,
    )
    .unwrap();
    assert_eq!(sb["selected_text"]["selection_type"], "cursor_before");
    let sa = ctrl(
        &svc,
        "select_text",
        json!({"element_index": 1, "text": "v1", "selection_type": "cursor_after"}),
        &cfg,
    )
    .unwrap();
    assert_eq!(sa["selected_text"]["selection_type"], "cursor_after");
    assert!(matches!(
        ctrl(
            &svc,
            "select_text",
            json!({"element_index": 1, "selection_type": "bad"}),
            &cfg
        ),
        Err(AutomationError::InvalidArgument(_))
    ));

    // mouse_move & hover: absolute logical, element_index, relative dx/dy, missing relative delta.
    let m1 = ctrl(
        &svc,
        "mouse_move",
        json!({"x": 150, "y": 250, "coordinate_space": "logical"}),
        &cfg,
    )
    .unwrap();
    assert_eq!(
        (
            m1["moved"]["x"].as_f64(),
            m1["moved"]["y"].as_f64(),
            m1["moved"]["relative"].as_bool()
        ),
        (Some(150.0), Some(250.0), Some(false))
    );
    let m2 = ctrl(&svc, "hover", json!({"element_index": 1}), &cfg).unwrap();
    assert_eq!(
        (m2["moved"]["x"].as_f64(), m2["moved"]["y"].as_f64()),
        (Some(40.0), Some(40.0))
    );
    let m3 = ctrl(
        &svc,
        "mouse_move",
        json!({"relative": true, "dx": 15, "dy": -10}),
        &cfg,
    )
    .unwrap();
    assert_eq!(
        (
            m3["moved"]["x"].as_f64(),
            m3["moved"]["y"].as_f64(),
            m3["moved"]["relative"].as_bool()
        ),
        (Some(55.0), Some(30.0), Some(true))
    );
    assert!(matches!(
        ctrl(&svc, "mouse_move", json!({"relative": true}), &cfg),
        Err(AutomationError::InvalidArgument(_))
    ));

    // Persistent approve_app (always/session/invalid), deny_app, clear_app_approval.
    cfg.computer_use.require_app_approval = true;
    assert!(matches!(
        ctrl(
            &svc,
            "approve_app",
            json!({"app": "Notes", "mode": "forever"}),
            &cfg
        ),
        Err(AutomationError::InvalidArgument(_))
    ));
    let ap = ctrl(
        &svc,
        "approve_app",
        json!({"app": "Notes", "mode": "always"}),
        &cfg,
    )
    .unwrap();
    assert_eq!(ap["mode"], "always");
    assert_eq!(ap["approvals"]["always"], json!(["notes"]));
    let cl = ctrl(&svc, "clear_app_approval", json!({"app": "Notes"}), &cfg).unwrap();
    assert_eq!(cl["cleared"], "Notes");
    assert_eq!(cl["approvals"]["always"], json!([]));
    cfg.computer_use.require_app_approval = false;

    // Adaptive settle: window shifts once then stabilizes across 2 consecutive polls.
    *mock.window_poll_shift.lock() = 1;
    ctrl(
        &svc,
        "type_text",
        json!({"text": "ok", "app": "Notes", "settle_ms": 600, "adaptive_settle": true}),
        &cfg,
    )
    .unwrap();
    assert_eq!(*mock.window_poll_shift.lock(), 0);
}

#[test]
fn reads_png_and_jpeg_image_dimensions_and_rejects_invalid_headers() {
    use crate::computer::read_image_dimensions;

    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&1920u32.to_be_bytes());
    png.extend_from_slice(&1080u32.to_be_bytes());
    assert_eq!(read_image_dimensions(&png), Some((1920, 1080)));
    let mut zero_png = png.clone();
    zero_png[16..20].copy_from_slice(&0u32.to_be_bytes());
    assert_eq!(read_image_dimensions(&zero_png), None);
    let mut bad_chunk = png;
    bad_chunk[12..16].copy_from_slice(b"IDAT");
    assert_eq!(read_image_dimensions(&bad_chunk), None);

    let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x06, b'J', b'F', b'I', b'F'];
    jpg.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08]);
    jpg.extend_from_slice(&900u16.to_be_bytes());
    jpg.extend_from_slice(&1440u16.to_be_bytes());
    jpg.extend_from_slice(&[0x03, 0x01, 0x11, 0x00, 0xFF, 0xD9]);
    assert_eq!(read_image_dimensions(&jpg), Some((1440, 900)));

    let mut prog = vec![0xFF, 0xD8, 0xFF, 0xD0, 0xFF, 0xFF, 0xC2, 0x00, 0x0B, 0x08];
    prog.extend_from_slice(&1200u16.to_be_bytes());
    prog.extend_from_slice(&1920u16.to_be_bytes());
    prog.extend_from_slice(&[0x03, 0x01, 0x11, 0x00, 0xFF, 0xD9]);
    assert_eq!(read_image_dimensions(&prog), Some((1920, 1200)));

    for bad in [
        &[][..],
        b"not an image",
        &[0xFF, 0xD8, 0xFF, 0xD9],
        &[0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x04, 0x08, 0x00],
        &[0xFF, 0xD8, 0xFF, 0xDA, 0x00, 0x02],
    ] {
        assert_eq!(read_image_dimensions(bad), None);
    }
}

#[test]
fn scan_installed_apps_parses_info_plist_dedups_and_handles_fallbacks() {
    use crate::computer::scan_installed_apps_in;
    use std::path::Path;

    let (dir1, dir2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mk_bundle = |root: &Path, name: &str, plist: Option<&str>| {
        let contents = root.join(name).join("Contents");
        std::fs::create_dir_all(&contents).unwrap();
        if let Some(xml) = plist {
            std::fs::write(contents.join("Info.plist"), xml).unwrap();
        }
    };
    mk_bundle(dir1.path(), "Notes.app", Some("<plist><dict><key>CFBundleIdentifier</key><string>com.apple.Notes</string><key>CFBundleDisplayName</key><string>Notes &amp; Docs</string></dict></plist>"));
    mk_bundle(dir1.path(), "Tool.app", Some("<plist><dict><key>CFBundleIdentifier</key><string>dev.bifrost.Tool</string><key>CFBundleName</key><string>BifrostTool</string></dict></plist>"));
    mk_bundle(dir1.path(), "PlainApp.app", None);
    std::fs::create_dir_all(dir1.path().join("Utilities")).unwrap();
    std::fs::write(dir1.path().join("readme.txt"), "hi").unwrap();
    mk_bundle(dir2.path(), "NotesCopy.app", Some("<plist><dict><key>CFBundleIdentifier</key><string>COM.APPLE.NOTES</string><key>CFBundleName</key><string>Notes Duplicate</string></dict></plist>"));

    let apps = scan_installed_apps_in(&[
        dir1.path().to_path_buf(),
        dir2.path().to_path_buf(),
        dir1.path().join("missing"),
    ]);
    assert_eq!(apps.len(), 3);
    assert_eq!(
        (
            apps[0].name.as_str(),
            apps[0].id.as_str(),
            apps[0].pid,
            apps[0].active
        ),
        ("BifrostTool", "dev.bifrost.Tool", 0, false)
    );
    assert_eq!(
        (apps[1].name.as_str(), apps[1].id.as_str()),
        ("Notes & Docs", "com.apple.Notes")
    );
    assert_eq!(
        (apps[2].name.as_str(), apps[2].id.as_str()),
        ("PlainApp", "PlainApp")
    );
}

#[test]
fn interactive_approval_wait_unblocks_on_approve_and_fails_on_deny_or_abort() {
    let mock = Arc::new(CovMockBackend::new());
    let abort = AbortSwitch::new();
    let approvals = AppApprovalStore::new();
    let svc = Arc::new(ComputerService::with_approvals(
        mock,
        abort.clone(),
        approvals,
    ));
    let mut cfg = fast_cfg();
    cfg.computer_use.require_app_approval = true;
    cfg.computer_use.approval_wait_timeout_ms = 2_000;

    // Background approve_app unblocks a waiting CUA command.
    let (svc_bg, cfg_bg) = (svc.clone(), cfg.clone());
    let h1 = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        ctrl(&svc_bg, "approve_app", json!({"app": "Notes"}), &cfg_bg).unwrap();
    });
    let res = ctrl(
        &svc,
        "type_text",
        json!({"text": "ok", "app": "Notes"}),
        &cfg,
    )
    .unwrap();
    assert_eq!(res["typed_chars"], 2);
    h1.join().unwrap();

    // Per-call wait_for_approval_ms overrides config timeout (0) and returns immediately on deny_app.
    cfg.computer_use.approval_wait_timeout_ms = 0;
    let (svc_deny, cfg_deny) = (svc.clone(), cfg.clone());
    let h2 = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(80));
        ctrl(&svc_deny, "deny_app", json!({"app": "Safari"}), &cfg_deny).unwrap();
    });
    assert!(matches!(
        ctrl(
            &svc,
            "activate",
            json!({"app": "Safari", "wait_for_approval_ms": 2000}),
            &cfg
        ),
        Err(AutomationError::PolicyDenied(_))
    ));
    h2.join().unwrap();

    // Abort while waiting immediately returns AutomationError::Aborted.
    let abort_bg = abort.clone();
    let h3 = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(80));
        abort_bg.trigger("esc pressed");
    });
    assert!(matches!(
        ctrl(
            &svc,
            "activate",
            json!({"app": "Mail", "wait_for_approval_ms": 2000}),
            &cfg
        ),
        Err(AutomationError::Aborted(_))
    ));
    h3.join().unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn targeted_input_activates_only_for_unsupported_controls() {
    let mock = Arc::new(CovMockBackend::new());
    let svc = ComputerService::new(mock.clone(), AbortSwitch::new());
    let cfg = fast_cfg();
    obs(&svc, "state", json!({"app":"Notes"}), &cfg).unwrap();
    let args = json!({"app":"Notes","element_index":1,"value":"test"});
    let at = json!({"app":"Notes","x":30,"y":40});
    let target = super::window_target::Destination {
        pid: 100,
        ..Default::default()
    };
    super::window_target::with_destination(Some(target), || {
        *mock.ax_flags.write() = [true; 4];
        for (op, input) in [
            ("click", args.clone()),
            ("click", at.clone()),
            ("set_value", args.clone()),
            ("type_text", json!({"app":"Notes","text":"test"})),
            ("press_key", json!({"app":"Notes","key":"Enter"})),
        ] {
            ctrl(&svc, op, input, &cfg).unwrap();
        }
        assert!(!mock.calls.lock().iter().any(|s| s.starts_with("activate:")));
        *mock.ax_flags.write() = [false; 4];
        for (op, input) in [("click", args.clone()), ("click", at), ("set_value", args)] {
            mock.calls.lock().clear();
            ctrl(&svc, op, input, &cfg).unwrap();
            assert_eq!(
                mock.calls
                    .lock()
                    .iter()
                    .filter(|s| *s == "activate:Notes")
                    .count(),
                1
            );
            assert_eq!(super::window_target::destination(), Some(100));
        }
    });
}

#[test]
fn virtual_cursor_tracks_window_motion_for_scroll_and_relative_moves() {
    use super::window_target::{route, with_destination};

    let mock = Arc::new(CovMockBackend::new());
    let svc = ComputerService::new(mock.clone(), AbortSwitch::new());
    let cfg = fast_cfg();
    let send = |op: &str, mut args: Value| {
        args["app"] = json!("Notes");
        args["window_id"] = json!(10);
        let target = route(op, &args, Some(&mock.windows.read()[0])).unwrap();
        with_destination(Some(target), || ctrl(&svc, op, args, &cfg)).unwrap()
    };

    mock.windows.write()[0].y = 100.0;
    send(
        "mouse_move",
        json!({"x":120,"y":140,"coordinate_space":"logical"}),
    );
    // Move the window across displays while the user's pointer is elsewhere.
    {
        let mut windows = mock.windows.write();
        windows[0].x = -900.0;
        windows[0].y = 50.0;
    }
    *mock.cursor.write() = (600.0, 400.0);
    let scroll = send("scroll", json!({"direction":"down","amount":4}));
    assert_eq!(scroll["scrolled"]["x"], -780.0);
    assert_eq!(scroll["scrolled"]["y"], 90.0);
    assert!(mock
        .calls
        .lock()
        .iter()
        .any(|s| s.starts_with("scroll_u:Some(-780.0),Some(90.0)")));
    let moved = send("mouse_move", json!({"relative":true,"dx":5,"dy":-3}));
    assert_eq!(moved["moved"]["x"], -775.0);
    assert_eq!(moved["moved"]["y"], 87.0);
    assert!(mock.calls.lock().iter().any(|s| s == "move:-775,87"));

    svc.on_abort();
    let after_abort = send("scroll", json!({"direction":"up"}));
    assert!(after_abort["scrolled"].get("x").is_none());
    assert!(after_abort["scrolled"].get("y").is_none());
}

#[cfg(target_os = "macos")]
#[test]
fn macos_live_region_preserves_native_sampling() {
    if std::env::var_os("BIFROST_TEST_SCREEN_CAPTURE").is_none() {
        return;
    }
    assert!(crate::permissions::macos_has_screen_recording_permission());
    let svc = ComputerService::with_default_backend(AbortSwitch::new());
    let mut cfg = fast_cfg();
    cfg.computer_use.max_screenshot_width = 320;
    let overview = obs(&svc, "screenshot", json!({"format":"png"}), &cfg).unwrap();
    let crop = obs(
        &svc,
        "screenshot",
        json!({"format":"png","region":{"x":10,"y":10,"width":60,"height":40}}),
        &cfg,
    )
    .unwrap();
    assert!(crop["scale_x"].as_f64().unwrap() > overview["scale_x"].as_f64().unwrap());
    assert_eq!(crop["image_width"], crop["width"]);
    assert_eq!(crop["viewport_width"], overview["logical_width"]);
    eprintln!(
        "overview width {} scale {}, crop width {} scale {}",
        overview["width"], overview["scale_x"], crop["width"], crop["scale_x"]
    );
}

#[test]
fn mouse_move_skips_default_settle_and_honors_explicit_settle_and_request_window_scope() {
    let mock = Arc::new(CovMockBackend::new());
    let svc = ComputerService::new(mock.clone(), AbortSwitch::new());
    let mut cfg = AutomationConfig::default();
    cfg.computer_use.enabled = true;
    cfg.computer_use.settle_ms = 200;

    // Default mouse_move skips 200ms settle.
    let t0 = std::time::Instant::now();
    let mv = svc
        .execute_command(
            "mouse_move",
            &json!({ "x": 100, "y": 100, "coordinate_space": "logical" }),
            AutomationScope::Control,
            &cfg,
        )
        .expect("default mouse_move");
    assert_eq!(mv["moved"]["x"], 100.0);
    assert!(
        t0.elapsed() < std::time::Duration::from_millis(120),
        "default mouse_move should not sleep settle_ms=200, took {:?}",
        t0.elapsed()
    );

    // Explicit settle_ms is still honored on mouse_move.
    let t1 = std::time::Instant::now();
    let _ = svc
        .execute_command(
            "mouse_move",
            &json!({ "x": 110, "y": 100, "coordinate_space": "logical", "settle_ms": 60 }),
            AutomationScope::Control,
            &cfg,
        )
        .expect("explicit settle mouse_move");
    assert!(t1.elapsed() >= std::time::Duration::from_millis(50));

    // Per-request window scope memoizes within a single scope and refreshes across scopes.
    let count_inside = crate::computer::with_request_on_screen_windows_scope(|| {
        let w1 = svc.request_on_screen_windows().unwrap();
        let w2 = svc.request_on_screen_windows().unwrap();
        assert_eq!(w1.len(), w2.len());
        w1.len()
    });
    assert!(count_inside >= 1);
}

#[tokio::test]
async fn check_browser_abort_uses_short_ttl_cache_and_clears_on_trigger_abort() {
    let dir = tempfile::tempdir().unwrap();
    let abort = AbortSwitch::new();
    ComputerService::clear_browser_abort_poll_cache();

    // First call populates TTL cache (no running helper => non-aborted).
    ComputerService::check_browser_abort(&abort, dir.path())
        .await
        .expect("first non-aborted check");
    // Second call hits 200ms TTL cache immediately.
    ComputerService::check_browser_abort(&abort, dir.path())
        .await
        .expect("cached non-aborted check");

    // Triggering abort clears cache and fails immediately.
    let svc = ComputerService::new(Arc::new(CovMockBackend::new()), abort.clone());
    svc.trigger_abort("test esc");
    assert!(ComputerService::check_browser_abort(&abort, dir.path())
        .await
        .is_err());

    svc.reset_abort();
    ComputerService::check_browser_abort(&abort, dir.path())
        .await
        .expect("check succeeds after reset");
}

#[test]
fn window_manage_accepts_focus_unminimize_restore_move_resize_action_aliases() {
    let mock = Arc::new(CovMockBackend::new());
    let svc = ComputerService::new(mock, AbortSwitch::new());
    let mut cfg = AutomationConfig::default();
    cfg.computer_use.enabled = true;
    cfg.computer_use.settle_ms = 0;

    for alias in ["focus", "unminimize", "restore"] {
        let res = svc
            .execute_command(
                "window_manage",
                &json!({ "window_id": 101, "action": alias }),
                AutomationScope::Control,
                &cfg,
            )
            .unwrap_or_else(|e| panic!("alias {alias} should succeed: {e}"));
        assert_eq!(res["window"]["focused"], true);
    }

    let mv = svc
        .execute_command(
            "window_manage",
            &json!({ "window_id": 101, "action": "move", "x": 120, "y": 140 }),
            AutomationScope::Control,
            &cfg,
        )
        .expect("move alias");
    assert_eq!(mv["window"]["bounds"]["x"], 120.0);
    assert_eq!(mv["window"]["bounds"]["y"], 140.0);

    let rs = svc
        .execute_command(
            "window_manage",
            &json!({ "window_id": 101, "action": "resize", "width": 640, "height": 420 }),
            AutomationScope::Control,
            &cfg,
        )
        .expect("resize alias");
    assert_eq!(rs["window"]["bounds"]["width"], 640.0);
    assert_eq!(rs["window"]["bounds"]["height"], 420.0);

    assert!(matches!(
        svc.execute_command(
            "window_manage",
            &json!({ "window_id": 101, "action": "move" }),
            AutomationScope::Control,
            &cfg,
        ),
        Err(AutomationError::InvalidArgument(_))
    ));
    assert!(matches!(
        svc.execute_command(
            "window_manage",
            &json!({ "window_id": 101, "action": "resize" }),
            AutomationScope::Control,
            &cfg,
        ),
        Err(AutomationError::InvalidArgument(_))
    ));
}
