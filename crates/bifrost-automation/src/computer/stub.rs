use serde_json::Value;

use crate::ax::AxSnapshot;
use crate::computer::{
    AppSummary, AxQueryOptions, ComputerBackend, DisplayBounds, KeyAction, MouseButton,
    ScreenshotOutput, ScrollDirection, ScrollUnit, WindowSummary,
};
use crate::config::{AutomationError, Result};
use crate::keymap::{KeyChord, Modifiers};
use crate::policy::AbortSwitch;

/// Placeholder backend for platforms where native Computer Use is scheduled for Phase 2.
pub struct StubComputerBackend;

fn unsupported(op: &str) -> AutomationError {
    AutomationError::Unsupported(format!(
        "native Computer Use '{op}' is currently implemented on macOS (current OS: {}); Browser Use via CDP is available on all platforms",
        std::env::consts::OS
    ))
}

impl ComputerBackend for StubComputerBackend {
    fn list_apps(&self) -> Result<Vec<AppSummary>> {
        Err(unsupported("apps"))
    }
    fn list_windows(&self) -> Result<Vec<WindowSummary>> {
        Err(unsupported("windows"))
    }
    fn activate_app(&self, _app: &str) -> Result<()> {
        Err(unsupported("activate"))
    }
    fn get_ax_tree(
        &self,
        _app: Option<&str>,
        _pid: Option<u32>,
        _opts: AxQueryOptions,
    ) -> Result<AxSnapshot> {
        Err(unsupported("state"))
    }
    fn screenshot(
        &self,
        _window_id: Option<u64>,
        _max_width: u32,
        _blocked_window_ids: &[u64],
    ) -> Result<ScreenshotOutput> {
        Err(unsupported("screenshot"))
    }
    fn click(&self, _x: f64, _y: f64, _button: MouseButton, _click_count: u32) -> Result<()> {
        Err(unsupported("click"))
    }
    fn type_text(&self, _text: &str) -> Result<()> {
        Err(unsupported("type_text"))
    }
    fn press_key(&self, _chord: &KeyChord) -> Result<()> {
        Err(unsupported("press_key"))
    }
    fn scroll(
        &self,
        _x: Option<f64>,
        _y: Option<f64>,
        _direction: ScrollDirection,
        _amount: i32,
    ) -> Result<()> {
        Err(unsupported("scroll"))
    }
    fn drag(&self, _from_x: f64, _from_y: f64, _to_x: f64, _to_y: f64) -> Result<()> {
        Err(unsupported("drag"))
    }
    fn paste(&self, _text: &str) -> Result<()> {
        Err(unsupported("paste"))
    }
    fn ax_press(&self, _element_index: usize) -> Result<bool> {
        Err(unsupported("ax_press"))
    }
    fn ax_set_value(&self, _element_index: usize, _value: &str) -> Result<bool> {
        Err(unsupported("set_value"))
    }
    fn ax_perform_action(&self, _element_index: usize, _action: &str) -> Result<bool> {
        Err(unsupported("perform_action"))
    }
    fn ax_select_text(
        &self,
        _element_index: usize,
        _text: Option<&str>,
        _prefix: Option<&str>,
        _suffix: Option<&str>,
        _start: Option<usize>,
        _length: Option<usize>,
    ) -> Result<bool> {
        Err(unsupported("select_text"))
    }
    fn ax_select_text_with_mode(
        &self,
        _element_index: usize,
        _text: Option<&str>,
        _prefix: Option<&str>,
        _suffix: Option<&str>,
        _start: Option<usize>,
        _length: Option<usize>,
        _selection_type: Option<&str>,
    ) -> Result<bool> {
        Err(unsupported("select_text"))
    }
    fn list_displays(&self) -> Result<Vec<DisplayBounds>> {
        Err(unsupported("displays"))
    }
    fn list_installed_apps(&self) -> Result<Vec<AppSummary>> {
        Err(unsupported("apps"))
    }
    fn get_document_text(
        &self,
        _app: Option<&str>,
        _pid: Option<u32>,
        _max_chars: usize,
    ) -> Result<Option<String>> {
        Err(unsupported("state"))
    }
    fn screenshot_with_display(
        &self,
        _window_id: Option<u64>,
        _display_index: Option<usize>,
        _max_width: u32,
        _blocked_window_ids: &[u64],
    ) -> Result<ScreenshotOutput> {
        Err(unsupported("screenshot"))
    }
    fn screenshot_with_options(
        &self,
        _window_id: Option<u64>,
        _display_index: Option<usize>,
        _all_displays: bool,
        _max_width: u32,
        _blocked_window_ids: &[u64],
    ) -> Result<ScreenshotOutput> {
        Err(unsupported("screenshot"))
    }
    fn click_with_options(
        &self,
        _x: f64,
        _y: f64,
        _button: MouseButton,
        _click_count: u32,
        _modifiers: Modifiers,
        _duration_ms: u64,
    ) -> Result<()> {
        Err(unsupported("click"))
    }
    fn scroll_with_unit(
        &self,
        _x: Option<f64>,
        _y: Option<f64>,
        _direction: ScrollDirection,
        _amount: i32,
        _unit: ScrollUnit,
    ) -> Result<()> {
        Err(unsupported("scroll"))
    }
    fn mouse_move(&self, _x: f64, _y: f64) -> Result<()> {
        Err(unsupported("mouse_move"))
    }
    fn cursor_position(&self) -> Result<(f64, f64)> {
        Err(unsupported("cursor_position"))
    }
    fn manage_window(
        &self,
        _window_id: Option<u64>,
        _app: Option<&str>,
        _focus: bool,
        _x: Option<f64>,
        _y: Option<f64>,
        _width: Option<f64>,
        _height: Option<f64>,
    ) -> Result<Value> {
        Err(unsupported("window_manage"))
    }
    fn manage_window_with_action(
        &self,
        _window_id: Option<u64>,
        _app: Option<&str>,
        _focus: bool,
        _x: Option<f64>,
        _y: Option<f64>,
        _width: Option<f64>,
        _height: Option<f64>,
        _action: Option<&str>,
    ) -> Result<Value> {
        Err(unsupported("window_manage"))
    }
    fn drag_start(&self, _x: f64, _y: f64, _modifiers: Modifiers) -> Result<()> {
        Err(unsupported("drag_start"))
    }
    fn drag_move(
        &self,
        _x: f64,
        _y: f64,
        _steps: usize,
        _duration_ms: u64,
        _modifiers: Modifiers,
        _abort: &AbortSwitch,
    ) -> Result<()> {
        Err(unsupported("drag_move"))
    }
    fn drag_end(&self, _x: f64, _y: f64, _modifiers: Modifiers) -> Result<()> {
        Err(unsupported("drag_end"))
    }
    fn clipboard_get(&self) -> Result<Value> {
        Err(unsupported("clipboard_get"))
    }
    fn clipboard_set(
        &self,
        _text: &str,
        _html: Option<&str>,
        _markdown: Option<&str>,
    ) -> Result<()> {
        Err(unsupported("clipboard_set"))
    }
    fn press_key_with_options(
        &self,
        _chord: &KeyChord,
        _duration_ms: u64,
        _action: KeyAction,
    ) -> Result<()> {
        Err(unsupported("press_key"))
    }
    fn drag_with_options(
        &self,
        _path: &[(f64, f64)],
        _duration_ms: u64,
        _steps: usize,
        _modifiers: Modifiers,
        _abort: &AbortSwitch,
    ) -> Result<()> {
        Err(unsupported("drag"))
    }
    fn paste_rich(&self, _text: &str, _html: Option<&str>, _markdown: Option<&str>) -> Result<()> {
        Err(unsupported("paste"))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use parking_lot::{Mutex, RwLock};
    use serde_json::{json, Value};

    use super::*;
    use crate::ax::{AxElement, AxRect};
    use crate::computer::ComputerService;
    use crate::config::AutomationConfig;
    use crate::policy::AutomationScope;

    #[test]
    fn stub_backend_reports_unsupported_for_all_ops() {
        let b = StubComputerBackend;
        let chord = crate::keymap::parse_key_chord("Return").unwrap();
        let abort = AbortSwitch::new();
        assert!(matches!(
            b.list_apps(),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.list_windows(),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.activate_app("x"),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.get_ax_tree(None, None, AxQueryOptions::default()),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.screenshot(None, 1920, &[]),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.click(0.0, 0.0, MouseButton::Left, 1),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.type_text("a"),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.press_key(&chord),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.press_key_with_options(&chord, 50, KeyAction::Down),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.scroll(None, None, ScrollDirection::Down, 1),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.drag(0.0, 0.0, 1.0, 1.0),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.drag_with_options(
                &[(0.0, 0.0), (1.0, 1.0)],
                100,
                4,
                Modifiers::default(),
                &abort
            ),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(b.paste("a"), Err(AutomationError::Unsupported(_))));
        assert!(matches!(
            b.paste_rich("a", Some("<b>a</b>"), Some("**a**")),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.ax_press(1),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.ax_set_value(1, "v"),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.ax_perform_action(1, "AXShowMenu"),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.ax_select_text(1, Some("a"), None, None, None, None),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.ax_select_text_with_mode(1, Some("a"), None, None, None, None, Some("cursor_after")),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.list_displays(),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.screenshot_with_display(None, Some(1), 1920, &[]),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.click_with_options(0.0, 0.0, MouseButton::Left, 1, Modifiers::default(), 50),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.scroll_with_unit(None, None, ScrollDirection::Down, 2, ScrollUnit::Page),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.mouse_move(10.0, 20.0),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.cursor_position(),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.manage_window(Some(1), None, true, None, None, None, None),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.manage_window_with_action(
                Some(1),
                None,
                false,
                None,
                None,
                None,
                None,
                Some("minimize")
            ),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.list_installed_apps(),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.get_document_text(None, None, 1000),
            Err(AutomationError::Unsupported(_))
        ));
        assert!(matches!(
            b.screenshot_with_options(None, None, true, 1920, &[]),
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
        assert_eq!(b.ui_busy_and_signature().unwrap(), (false, String::new()));
        assert!(b.frontmost_app().unwrap().is_none());
        assert!(!b.is_screen_locked());
        b.ensure_escape_listener(&abort);
        b.on_takeover_start(&abort);
        b.on_takeover_end();
    }

    struct MockBackend {
        calls: Mutex<Vec<String>>,
        windows: RwLock<Vec<WindowSummary>>,
        installed_apps: RwLock<Vec<AppSummary>>,
        frontmost: RwLock<Option<AppSummary>>,
        locked: RwLock<bool>,
        flags: RwLock<[bool; 4]>,
        last_blocked_ids: Mutex<Vec<u64>>,
        last_all_displays: Mutex<bool>,
        document_text: RwLock<Option<String>>,
        busy_polls: Mutex<std::collections::VecDeque<(bool, String)>>,
        clipboard: RwLock<Value>,
        active_drag: Mutex<Option<(f64, f64)>>,
    }

    fn mk_win(
        id: u64,
        app: &str,
        bundle: &str,
        pid: u32,
        rect: (f64, f64, f64, f64),
    ) -> WindowSummary {
        WindowSummary {
            id,
            app: app.into(),
            bundle_id: Some(bundle.into()),
            pid,
            title: app.into(),
            x: rect.0,
            y: rect.1,
            width: rect.2,
            height: rect.3,
            minimized: None,
            is_private_browser: None,
        }
    }

    fn mk_app(id: &str, name: &str, pid: u32) -> AppSummary {
        AppSummary {
            id: id.into(),
            name: name.into(),
            pid,
            active: true,
        }
    }

    fn mk_el(index: usize, role: &str, name: &str, ph: Option<&str>) -> AxElement {
        AxElement {
            index,
            depth: 0,
            role: role.into(),
            subrole: None,
            name: Some(name.into()),
            value: Some("hello world".into()),
            placeholder: ph.map(str::to_string),
            description: None,
            focused: index == 2,
            disabled: false,
            selected: false,
            expanded: None,
            selected_text: None,
            actions: vec!["AXPress".into()],
            bounds: Some(AxRect {
                x: 100.0,
                y: 50.0,
                width: 40.0,
                height: 20.0,
            }),
            backend_id: Some(format!("el-{index}")),
            frame_id: None,
        }
    }

    impl MockBackend {
        fn new() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                windows: RwLock::new(vec![mk_win(
                    101,
                    "Notes",
                    "com.apple.Notes",
                    42,
                    (0.0, 0.0, 800.0, 600.0),
                )]),
                installed_apps: RwLock::new(Vec::new()),
                frontmost: RwLock::new(Some(mk_app("com.apple.Notes", "Notes", 42))),
                locked: RwLock::new(false),
                flags: RwLock::new([false, false, true, true]),
                last_blocked_ids: Mutex::new(Vec::new()),
                last_all_displays: Mutex::new(false),
                document_text: RwLock::new(None),
                busy_polls: Mutex::new(std::collections::VecDeque::new()),
                clipboard: RwLock::new(json!({"text": "", "types": []})),
                active_drag: Mutex::new(None),
            }
        }
        fn push(&self, s: String) {
            self.calls.lock().push(s);
        }
    }

    impl ComputerBackend for MockBackend {
        fn list_apps(&self) -> Result<Vec<AppSummary>> {
            Ok(vec![mk_app("com.apple.Notes", "Notes", 42)])
        }
        fn list_installed_apps(&self) -> Result<Vec<AppSummary>> {
            Ok(self.installed_apps.read().clone())
        }
        fn ui_busy_and_signature(&self) -> Result<(bool, String)> {
            if let Some(next) = self.busy_polls.lock().pop_front() {
                return Ok(next);
            }
            Ok((false, "idle|3".into()))
        }
        fn get_document_text(
            &self,
            _app: Option<&str>,
            _pid: Option<u32>,
            max_chars: usize,
        ) -> Result<Option<String>> {
            Ok(self
                .document_text
                .read()
                .as_ref()
                .map(|s| s.chars().take(max_chars).collect()))
        }
        fn list_windows(&self) -> Result<Vec<WindowSummary>> {
            Ok(self.windows.read().clone())
        }
        fn frontmost_app(&self) -> Result<Option<AppSummary>> {
            Ok(self.frontmost.read().clone())
        }
        fn is_screen_locked(&self) -> bool {
            *self.locked.read()
        }
        fn activate_app(&self, app: &str) -> Result<()> {
            self.push(format!("act:{app}"));
            Ok(())
        }
        fn get_ax_tree(
            &self,
            app: Option<&str>,
            _: Option<u32>,
            o: AxQueryOptions,
        ) -> Result<AxSnapshot> {
            self.push(format!("ax:{},{}", o.max_depth, o.max_nodes));
            Ok(AxSnapshot {
                title: Some("Note".into()),
                url: None,
                app: app.map(str::to_string).or(Some("Notes".into())),
                focused_element: Some(2),
                elements: vec![
                    mk_el(1, "AXButton", "New", None),
                    mk_el(2, "AXTextField", "Search", Some("Find notes")),
                ],
                ..Default::default()
            })
        }
        fn screenshot(
            &self,
            wid: Option<u64>,
            mw: u32,
            blocked: &[u64],
        ) -> Result<ScreenshotOutput> {
            *self.last_blocked_ids.lock() = blocked.to_vec();
            self.push(format!("shot:{wid:?},{mw}"));
            Ok(ScreenshotOutput {
                mime_type: "image/jpeg".into(),
                data_base64: "/9j/".into(),
                width: Some(1600),
                height: Some(1200),
                logical_width: Some(800.0),
                logical_height: Some(600.0),
                scale_x: Some(2.0),
                scale_y: Some(2.0),
                origin_x: Some(100.0),
                origin_y: Some(50.0),
                window_id: wid,
                display_index: None,
                app: Some("Notes".into()),
                coordinate_space: Some("image".into()),
                ..ScreenshotOutput::default()
            })
        }
        fn click(&self, x: f64, y: f64, b: MouseButton, n: u32) -> Result<()> {
            self.push(format!("click:{x},{y},{b:?},{n}"));
            Ok(())
        }
        fn type_text(&self, t: &str) -> Result<()> {
            self.push(format!("type:{t}"));
            Ok(())
        }
        fn press_key(&self, c: &KeyChord) -> Result<()> {
            self.push(format!("key:{}", c.dom_key));
            Ok(())
        }
        fn press_key_with_options(&self, c: &KeyChord, ms: u64, a: KeyAction) -> Result<()> {
            self.push(format!("key:{},{ms},{a:?}", c.dom_key));
            Ok(())
        }
        fn scroll(&self, x: Option<f64>, y: Option<f64>, d: ScrollDirection, n: i32) -> Result<()> {
            self.push(format!("scroll:{x:?},{y:?},{d:?},{n}"));
            Ok(())
        }
        fn drag(&self, fx: f64, fy: f64, tx: f64, ty: f64) -> Result<()> {
            self.push(format!("drag:{fx},{fy}->{tx},{ty}"));
            Ok(())
        }
        fn drag_with_options(
            &self,
            p: &[(f64, f64)],
            ms: u64,
            s: usize,
            m: Modifiers,
            ab: &AbortSwitch,
        ) -> Result<()> {
            ab.check()?;
            self.push(format!("drag_o:{},{ms},{s},{}", p.len(), m.shift));
            Ok(())
        }
        fn paste(&self, t: &str) -> Result<()> {
            self.push(format!("paste:{t}"));
            Ok(())
        }
        fn paste_rich(&self, t: &str, h: Option<&str>, m: Option<&str>) -> Result<()> {
            self.push(format!("paste_r:{t},{},{}", h.is_some(), m.is_some()));
            Ok(())
        }
        fn ax_press(&self, i: usize) -> Result<bool> {
            self.push(format!("axp:{i}"));
            Ok(self.flags.read()[0])
        }
        fn ax_set_value(&self, i: usize, v: &str) -> Result<bool> {
            self.push(format!("axv:{i},{v}"));
            Ok(self.flags.read()[1])
        }
        fn ax_perform_action(&self, i: usize, a: &str) -> Result<bool> {
            self.push(format!("axa:{i},{a}"));
            Ok(self.flags.read()[2])
        }
        fn screenshot_with_options(
            &self,
            wid: Option<u64>,
            display_index: Option<usize>,
            all_displays: bool,
            mw: u32,
            blocked: &[u64],
        ) -> Result<ScreenshotOutput> {
            *self.last_all_displays.lock() = all_displays;
            let mut shot = self.screenshot(wid, mw, blocked)?;
            shot.display_index = display_index;
            Ok(shot)
        }
        fn manage_window_with_action(
            &self,
            window_id: Option<u64>,
            app: Option<&str>,
            focus: bool,
            _x: Option<f64>,
            _y: Option<f64>,
            _width: Option<f64>,
            _height: Option<f64>,
            action: Option<&str>,
        ) -> Result<Value> {
            self.push(format!("wm:{window_id:?},{app:?},{focus},{action:?}"));
            Ok(json!({
                "window": {
                    "window_id": window_id,
                    "app": app,
                    "focused": focus,
                    "action": action,
                }
            }))
        }
        fn drag_start(&self, x: f64, y: f64, _modifiers: Modifiers) -> Result<()> {
            *self.active_drag.lock() = Some((x, y));
            self.push(format!("drag_start:{x},{y}"));
            Ok(())
        }
        fn drag_move(
            &self,
            x: f64,
            y: f64,
            steps: usize,
            duration_ms: u64,
            _modifiers: Modifiers,
            abort: &AbortSwitch,
        ) -> Result<()> {
            abort.check()?;
            if self.active_drag.lock().is_none() {
                return Err(AutomationError::InvalidArgument(
                    "drag_move requires an active drag_start".into(),
                ));
            }
            *self.active_drag.lock() = Some((x, y));
            self.push(format!("drag_move:{x},{y},{steps},{duration_ms}"));
            Ok(())
        }
        fn drag_end(&self, x: f64, y: f64, _modifiers: Modifiers) -> Result<()> {
            *self.active_drag.lock() = None;
            self.push(format!("drag_end:{x},{y}"));
            Ok(())
        }
        fn clipboard_get(&self) -> Result<Value> {
            Ok(self.clipboard.read().clone())
        }
        fn clipboard_set(
            &self,
            text: &str,
            html: Option<&str>,
            markdown: Option<&str>,
        ) -> Result<()> {
            let mut types = vec!["public.utf8-plain-text"];
            if html.is_some() {
                types.push("public.html");
            }
            if markdown.is_some() {
                types.push("net.daringfireball.markdown");
            }
            *self.clipboard.write() = json!({
                "text": text,
                "html": html,
                "markdown": markdown,
                "types": types,
            });
            Ok(())
        }
        fn ax_select_text(
            &self,
            i: usize,
            t: Option<&str>,
            _: Option<&str>,
            _: Option<&str>,
            s: Option<usize>,
            l: Option<usize>,
        ) -> Result<bool> {
            self.push(format!("axs:{i},{t:?},{s:?},{l:?}"));
            Ok(self.flags.read()[3])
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
    fn coordinates_state_query_and_ax_primitives() {
        let mock = Arc::new(MockBackend::new());
        let svc = ComputerService::new(mock.clone(), AbortSwitch::new());
        let cfg = fast_cfg();

        assert!(matches!(
            ctrl(
                &svc,
                "click",
                json!({"x": 200, "y": 100, "coordinate_space": "image"}),
                &cfg
            ),
            Err(AutomationError::InvalidArgument(_))
        ));
        assert_eq!(
            obs(&svc, "screenshot", json!({}), &cfg).unwrap()["scale_x"],
            2.0
        );
        let c = ctrl(
            &svc,
            "click",
            json!({"x": 200, "y": 100, "coordinate_space": "image"}),
            &cfg,
        )
        .unwrap();
        assert_eq!(
            (c["clicked"]["x"].as_f64(), c["clicked"]["y"].as_f64()),
            (Some(200.0), Some(100.0))
        );

        let st = obs(
            &svc,
            "state",
            json!({"app": "Notes", "query": "find notes", "max_depth": 20, "max_nodes": 500, "include_screenshot": true}),
            &cfg,
        )
        .unwrap();
        assert_eq!(st["element_count"].as_u64(), Some(1));
        assert_eq!(st["total_element_count"].as_u64(), Some(2));
        assert_eq!(st["focused_element"].as_u64(), Some(2));
        assert_eq!(
            ctrl(&svc, "click", json!({"element_index": 1}), &cfg).unwrap()["clicked"]["x"],
            120.0
        );

        mock.flags.write()[0] = true;
        assert_eq!(
            ctrl(&svc, "click", json!({"element_index": 1}), &cfg).unwrap()["clicked"]["method"],
            "ax_press"
        );
        assert_eq!(
            ctrl(
                &svc,
                "click",
                json!({"element_index": 1, "prefer_ax": false}),
                &cfg
            )
            .unwrap()["clicked"]["method"],
            "coordinate"
        );

        mock.flags.write()[1] = true;
        assert_eq!(
            ctrl(
                &svc,
                "set_value",
                json!({"element_index": 2, "value": "direct"}),
                &cfg
            )
            .unwrap()["set_value"]["method"],
            "ax_set_value"
        );
        mock.flags.write()[1] = false;
        assert_eq!(
            ctrl(
                &svc,
                "set_value",
                json!({"element_index": 2, "value": "fb"}),
                &cfg
            )
            .unwrap()["set_value"]["method"],
            "click_paste_fallback"
        );

        assert_eq!(
            ctrl(
                &svc,
                "perform_secondary_action",
                json!({"element_index": 1}),
                &cfg
            )
            .unwrap()["performed"]["action"],
            "AXShowMenu"
        );
        assert_eq!(
            ctrl(
                &svc,
                "select_text",
                json!({"element_index": 2, "text": "world", "prefix": "hello "}),
                &cfg
            )
            .unwrap()["selected_text"]["text"],
            "world"
        );
        mock.flags.write()[2] = false;
        assert!(ctrl(&svc, "perform_action", json!({"element_index": 1}), &cfg).is_err());
    }

    #[test]
    fn policy_guards_lock_rate_shortcut_approval_and_zorder_hittest() {
        let mock = Arc::new(MockBackend::new());
        let svc = ComputerService::new(mock.clone(), AbortSwitch::new());
        let mut cfg = fast_cfg();

        *mock.frontmost.write() = Some(mk_app("com.1password.1password", "1Password", 99));
        assert!(matches!(
            ctrl(&svc, "type_text", json!({"text": "x"}), &cfg),
            Err(AutomationError::PolicyDenied(_))
        ));
        assert!(matches!(
            obs(&svc, "screenshot", json!({}), &cfg),
            Err(AutomationError::PolicyDenied(_))
        ));

        *mock.frontmost.write() = Some(mk_app("com.apple.Notes", "Notes", 42));
        *mock.windows.write() = vec![
            mk_win(
                202,
                "1Password",
                "com.1password.1password",
                99,
                (10.0, 10.0, 200.0, 200.0),
            ),
            mk_win(
                101,
                "Notes",
                "com.apple.Notes",
                42,
                (0.0, 0.0, 800.0, 600.0),
            ),
        ];
        assert!(matches!(
            ctrl(&svc, "click", json!({"x": 50, "y": 50}), &cfg),
            Err(AutomationError::PolicyDenied(_))
        ));
        assert!(matches!(
            ctrl(
                &svc,
                "drag",
                json!({"from_x": 50, "from_y": 50, "to_x": 300, "to_y": 300}),
                &cfg
            ),
            Err(AutomationError::PolicyDenied(_))
        ));
        assert!(matches!(
            obs(&svc, "screenshot", json!({"window_id": 202}), &cfg),
            Err(AutomationError::PolicyDenied(_))
        ));
        obs(&svc, "screenshot", json!({}), &cfg).unwrap();
        assert_eq!(*mock.last_blocked_ids.lock(), vec![202]);

        *mock.locked.write() = true;
        assert!(matches!(
            ctrl(
                &svc,
                "type_text",
                json!({"text": "a", "app": "Notes"}),
                &cfg
            ),
            Err(AutomationError::PermissionDenied(_))
        ));
        *mock.locked.write() = false;

        assert!(matches!(
            ctrl(
                &svc,
                "press_key",
                json!({"key": "Super+q", "app": "Notes"}),
                &cfg
            ),
            Err(AutomationError::PolicyDenied(_))
        ));
        assert!(matches!(
            ctrl(
                &svc,
                "key_down",
                json!({"key": "Super+Alt+Escape", "app": "Notes"}),
                &cfg
            ),
            Err(AutomationError::PolicyDenied(_))
        ));

        cfg.computer_use.require_app_approval = true;
        assert!(matches!(
            ctrl(
                &svc,
                "type_text",
                json!({"text": "hi", "app": "Notes"}),
                &cfg
            ),
            Err(AutomationError::PolicyDenied(_))
        ));
        ctrl(&svc, "approve_app", json!({"app": "Notes"}), &cfg).unwrap();
        assert_eq!(
            obs(&svc, "status", json!({}), &cfg).unwrap()["approvals"]["session"],
            json!(["notes"])
        );
        assert_eq!(
            obs(&svc, "status", json!({"verbose": true}), &cfg).unwrap()["approved_apps"],
            json!(["notes"])
        );
        ctrl(
            &svc,
            "type_text",
            json!({"text": "hi", "app": "Notes"}),
            &cfg,
        )
        .unwrap();
        ctrl(&svc, "deny_app", json!({"app": "Notes"}), &cfg).unwrap();
        assert!(matches!(
            ctrl(
                &svc,
                "type_text",
                json!({"text": "hi", "app": "Notes"}),
                &cfg
            ),
            Err(AutomationError::PolicyDenied(_))
        ));

        cfg.computer_use.require_app_approval = false;
        cfg.computer_use.max_actions_per_minute = 2;
        let rl = ComputerService::new(mock, AbortSwitch::new());
        ctrl(&rl, "type_text", json!({"text": "1", "app": "Notes"}), &cfg).unwrap();
        ctrl(&rl, "type_text", json!({"text": "2", "app": "Notes"}), &cfg).unwrap();
        assert!(matches!(
            ctrl(&rl, "type_text", json!({"text": "3", "app": "Notes"}), &cfg),
            Err(AutomationError::PolicyDenied(_))
        ));
    }

    #[test]
    fn hardened_drag_keys_paste_settle_and_abort() {
        let mock = Arc::new(MockBackend::new());
        let abort = AbortSwitch::new();
        let svc = ComputerService::new(mock.clone(), abort.clone());
        let cfg = fast_cfg();

        obs(&svc, "screenshot", json!({}), &cfg).unwrap();
        let dr = ctrl(
            &svc,
            "drag",
            json!({"app": "Notes", "coordinate_space": "image", "path": [[20, 40], [100, 40], [100, 160]], "steps": 20, "duration_ms": 100, "modifiers": ["Shift"]}),
            &cfg,
        )
        .unwrap();
        assert_eq!(dr["dragged"]["waypoints"].as_u64(), Some(3));
        assert_eq!(dr["dragged"]["steps"].as_u64(), Some(20));
        assert_eq!(dr["dragged"]["from"], json!([110.0, 70.0]));

        assert_eq!(
            ctrl(&svc, "key_down", json!({"key": "a", "app": "Notes"}), &cfg).unwrap()["action"],
            "down"
        );
        assert_eq!(
            ctrl(&svc, "key_up", json!({"key": "a", "app": "Notes"}), &cfg).unwrap()["action"],
            "up"
        );
        assert_eq!(
            ctrl(
                &svc,
                "press_key",
                json!({"key": "Return", "duration_ms": 50, "settle_ms": 15, "app": "Notes"}),
                &cfg
            )
            .unwrap()["duration_ms"],
            50
        );

        let p = ctrl(
            &svc,
            "paste",
            json!({"text": "hi", "html": "<b>hi</b>", "markdown": "**hi**", "app": "Notes"}),
            &cfg,
        )
        .unwrap();
        assert_eq!(p["has_html"].as_bool(), Some(true));
        assert_eq!(p["has_markdown"].as_bool(), Some(true));

        assert!(obs(&svc, "click", json!({"x": 1, "y": 2}), &cfg).is_err());
        assert!(obs(&svc, "apps", json!({}), &cfg).is_ok());
        assert!(obs(&svc, "windows", json!({"app": "Notes"}), &cfg).is_ok());
        ctrl(
            &svc,
            "activate",
            json!({"app": "Notes", "settle": false}),
            &cfg,
        )
        .unwrap();
        ctrl(
            &svc,
            "scroll",
            json!({"direction": "up", "amount": 3, "x": 10, "y": 20}),
            &cfg,
        )
        .unwrap();
        ctrl(&svc, "abort", json!({"reason": "esc"}), &cfg).unwrap();
        assert!(abort.is_aborted());
        assert!(obs(&svc, "apps", json!({}), &cfg).is_err());
        ctrl(&svc, "abort", json!({"reset": true}), &cfg).unwrap();
        assert!(!abort.is_aborted());

        // Settle sleep is interrupted promptly when abort is triggered mid-settle.
        let abort_bg = abort.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(30));
            abort_bg.trigger("esc during settle");
        });
        let res = ctrl(
            &svc,
            "type_text",
            json!({"text": "x", "app": "Notes", "settle_ms": 500}),
            &cfg,
        );
        handle.join().unwrap();
        assert!(matches!(res, Err(AutomationError::Aborted(_))));
    }

    #[test]
    fn staged_drag_window_actions_clipboard_installed_apps_and_document_text() {
        let mock = Arc::new(MockBackend::new());
        let svc = ComputerService::new(mock.clone(), AbortSwitch::new());
        let cfg = fast_cfg();

        // Take a session-scoped screenshot first (origin=(100,50), scale=(2,2)) to verify smart coordinate mapping on staged drag.
        obs(
            &svc,
            "screenshot",
            json!({"all_displays": true, "_session_id": "drag-session"}),
            &cfg,
        )
        .unwrap();
        assert!(*mock.last_all_displays.lock());

        // drag_move without prior drag_start fails cleanly.
        assert!(matches!(
            ctrl(&svc, "drag_move", json!({"x": 40, "y": 60}), &cfg),
            Err(AutomationError::InvalidArgument(_))
        ));

        // Happy path: drag_start -> drag_move -> drag_end (session smart image coords: (20,40) -> (110,70)).
        let ds = ctrl(
            &svc,
            "drag_start",
            json!({"x": 20, "y": 40, "_session_id": "drag-session"}),
            &cfg,
        )
        .unwrap();
        assert_eq!(ds["drag_started"], json!({"x": 110.0, "y": 70.0}));
        let dm = ctrl(
            &svc,
            "drag_move",
            json!({"x": 100, "y": 120, "steps": 6, "duration_ms": 50, "_session_id": "drag-session"}),
            &cfg,
        )
        .unwrap();
        assert_eq!(dm["drag_moved"]["x"], 150.0);
        assert_eq!(dm["drag_moved"]["y"], 110.0);
        assert_eq!(dm["drag_moved"]["steps"], 6);
        let de = ctrl(
            &svc,
            "drag_end",
            json!({"x": 200, "y": 200, "coordinate_space": "logical"}),
            &cfg,
        )
        .unwrap();
        assert_eq!(de["drag_ended"], json!({"x": 200.0, "y": 200.0}));

        // Z-order hit-test blocks staged drag over a blocked window.
        mock.windows.write().insert(
            0,
            mk_win(
                202,
                "1Password",
                "com.1password.1password",
                99,
                (10.0, 10.0, 120.0, 120.0),
            ),
        );
        assert!(matches!(
            ctrl(
                &svc,
                "drag_start",
                json!({"x": 50, "y": 50, "coordinate_space": "logical"}),
                &cfg
            ),
            Err(AutomationError::PolicyDenied(_))
        ));
        mock.windows.write().remove(0);

        // Extended window_manage actions: minimize, close, fullscreen, and invalid action.
        for act in ["minimize", "close", "fullscreen"] {
            let wm = ctrl(
                &svc,
                "window_manage",
                json!({"window_id": 101, "action": act}),
                &cfg,
            )
            .unwrap();
            assert_eq!(wm["window"]["action"], act);
        }
        assert!(matches!(
            ctrl(
                &svc,
                "window_manage",
                json!({"window_id": 101, "action": "explode"}),
                &cfg
            ),
            Err(AutomationError::InvalidArgument(_))
        ));

        // clipboard_get & clipboard_set require Control scope; Observe is denied.
        assert!(matches!(
            obs(&svc, "clipboard_get", json!({}), &cfg),
            Err(AutomationError::PolicyDenied(_))
        ));
        assert!(matches!(
            obs(&svc, "clipboard_set", json!({"text": "x"}), &cfg),
            Err(AutomationError::PolicyDenied(_))
        ));
        assert!(matches!(
            ctrl(&svc, "clipboard_set", json!({}), &cfg),
            Err(AutomationError::InvalidArgument(_))
        ));
        let cset = ctrl(
            &svc,
            "clipboard_set",
            json!({"text": "hello", "html": "<b>hello</b>", "markdown": "**hello**"}),
            &cfg,
        )
        .unwrap();
        assert_eq!(cset["chars"], 5);
        assert_eq!(cset["has_html"], true);
        assert_eq!(cset["has_markdown"], true);
        let cget = ctrl(&svc, "clipboard_get", json!({}), &cfg).unwrap();
        assert_eq!(cget["text"], "hello");
        assert_eq!(cget["html"], "<b>hello</b>");
        assert_eq!(cget["markdown"], "**hello**");

        // apps with include_installed appends non-running apps deduplicated by bundle ID and lowercase name.
        let mk_inst = |id: &str, name: &str| AppSummary {
            id: id.into(),
            name: name.into(),
            pid: 0,
            active: false,
        };
        *mock.installed_apps.write() = vec![
            mk_inst("COM.APPLE.NOTES", "Notes Duplicate"),
            mk_inst("other.bundle", "notes"),
            mk_inst("com.apple.TextEdit", "TextEdit"),
            mk_inst("com.apple.TextEdit", "TextEdit Copy"),
        ];
        let running_only = obs(&svc, "apps", json!({}), &cfg).unwrap();
        assert_eq!(running_only["apps"].as_array().unwrap().len(), 1);
        let with_inst = obs(&svc, "apps", json!({"include_installed": true}), &cfg).unwrap();
        let list = with_inst["apps"].as_array().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[1]["id"], "com.apple.TextEdit");
        assert_eq!(list[1]["pid"], 0);
        assert_eq!(list[1]["active"], false);

        // state with include_document_text extracts & truncates document_text.
        *mock.document_text.write() = Some("Long document body for testing".into());
        let st_no_doc = obs(&svc, "state", json!({}), &cfg).unwrap();
        assert!(st_no_doc.get("document_text").is_none());
        let st_doc = obs(
            &svc,
            "state",
            json!({"include_document_text": true, "document_max_chars": 13}),
            &cfg,
        )
        .unwrap();
        assert_eq!(st_doc["document_text"], "Long document");
    }

    #[test]
    fn ax_aware_adaptive_settle_batch_orchestration_and_pending_approvals() {
        let mock = Arc::new(MockBackend::new());
        let abort = AbortSwitch::new();
        let svc = ComputerService::new(mock.clone(), abort.clone());
        let mut cfg = fast_cfg();

        // AX-aware adaptive settle: waits while busy == true, then waits for 2 consecutive identical idle polls.
        {
            let mut q = mock.busy_polls.lock();
            q.push_back((true, "loading|1".into()));
            q.push_back((true, "loading|2".into()));
            q.push_back((false, "ready|3".into()));
            q.push_back((false, "ready|3".into()));
        }
        ctrl(
            &svc,
            "type_text",
            json!({"text": "a", "app": "Notes", "settle_ms": 1200, "adaptive_settle": true}),
            &cfg,
        )
        .unwrap();
        assert!(mock.busy_polls.lock().is_empty());

        // batch validation: missing steps, >50 steps, missing command, nested batch, Observe scope, disabled config.
        assert!(matches!(
            obs(&svc, "batch", json!({"steps": []}), &cfg),
            Err(AutomationError::PolicyDenied(_))
        ));
        assert!(matches!(
            ctrl(&svc, "batch", json!({}), &cfg),
            Err(AutomationError::InvalidArgument(_))
        ));
        let too_many: Vec<Value> = (0..51).map(|_| json!({"command": "apps"})).collect();
        assert!(matches!(
            ctrl(&svc, "batch", json!({"steps": too_many}), &cfg),
            Err(AutomationError::InvalidArgument(_))
        ));
        assert!(matches!(
            ctrl(&svc, "batch", json!({"steps": [{"args": {}}]}), &cfg),
            Err(AutomationError::InvalidArgument(_))
        ));
        assert!(matches!(
            ctrl(
                &svc,
                "batch",
                json!({"steps": [{"command": "batch", "args": {"steps": []}}]}),
                &cfg
            ),
            Err(AutomationError::InvalidArgument(_))
        ));
        cfg.computer_use.enabled = false;
        assert!(matches!(
            ctrl(&svc, "batch", json!({"steps": []}), &cfg),
            Err(AutomationError::PolicyDenied(_))
        ));
        cfg.computer_use.enabled = true;

        // batch happy path.
        let ok_batch = ctrl(
            &svc,
            "batch",
            json!({
                "steps": [
                    {"command": "apps"},
                    {"command": "type_text", "args": {"text": "hi", "app": "Notes"}},
                    {"command": "clipboard_set", "args": {"text": "clip"}}
                ]
            }),
            &cfg,
        )
        .unwrap();
        assert_eq!(ok_batch["ok"], true);
        assert_eq!(ok_batch["total"], 3);
        assert_eq!(ok_batch["completed"], 3);
        assert_eq!(ok_batch["stopped_on_error"], false);
        assert_eq!(ok_batch["results"].as_array().unwrap().len(), 3);

        // batch stop_on_error: true halts at failing step.
        let stop_batch = ctrl(
            &svc,
            "batch",
            json!({
                "stop_on_error": true,
                "steps": [
                    {"command": "apps"},
                    {"command": "activate", "args": {"app": "1Password"}},
                    {"command": "apps"}
                ]
            }),
            &cfg,
        )
        .unwrap();
        assert_eq!(stop_batch["ok"], false);
        assert_eq!(stop_batch["total"], 3);
        assert_eq!(stop_batch["completed"], 1);
        assert_eq!(stop_batch["stopped_on_error"], true);
        assert_eq!(stop_batch["results"].as_array().unwrap().len(), 2);
        assert_eq!(stop_batch["results"][1]["ok"], false);

        // batch stop_on_error: false continues past regular errors, but still halts on Abort.
        let cont_batch = ctrl(
            &svc,
            "batch",
            json!({
                "stop_on_error": false,
                "steps": [
                    {"command": "activate", "args": {"app": "1Password"}},
                    {"command": "apps"}
                ]
            }),
            &cfg,
        )
        .unwrap();
        assert_eq!(cont_batch["total"], 2);
        assert_eq!(cont_batch["completed"], 1);
        assert_eq!(cont_batch["stopped_on_error"], false);
        assert_eq!(cont_batch["results"][1]["ok"], true);

        let abort_batch = ctrl(
            &svc,
            "batch",
            json!({
                "stop_on_error": false,
                "steps": [
                    {"command": "abort", "args": {"reason": "esc"}},
                    {"command": "apps"},
                    {"command": "windows"}
                ]
            }),
            &cfg,
        )
        .unwrap();
        assert_eq!(abort_batch["completed"], 1);
        assert_eq!(abort_batch["stopped_on_error"], true);
        assert_eq!(abort_batch["results"].as_array().unwrap().len(), 2);
        abort.reset();

        // Pending approvals workflow: unapproved app lands in approvals.pending, then clears on approve_app.
        cfg.computer_use.require_app_approval = true;
        assert!(matches!(
            ctrl(
                &svc,
                "type_text",
                json!({"text": "wait", "app": "Notes", "bundle_id": "com.apple.Notes"}),
                &cfg
            ),
            Err(AutomationError::PolicyDenied(_))
        ));
        let st_pending = obs(&svc, "status", json!({}), &cfg).unwrap();
        assert_eq!(
            st_pending["approvals"]["pending"],
            json!(["com.apple.notes"])
        );
        ctrl(
            &svc,
            "approve_app",
            json!({"app": "Notes", "bundle_id": "com.apple.Notes", "mode": "session"}),
            &cfg,
        )
        .unwrap();
        let st_cleared = obs(&svc, "status", json!({}), &cfg).unwrap();
        assert_eq!(st_cleared["approvals"]["pending"], json!([]));
    }
}
