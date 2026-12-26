#[cfg(test)]
mod coverage_tests;
pub mod helper_protocol;
#[cfg(target_os = "macos")]
mod macos;
mod macos_capture;
#[cfg(target_os = "macos")]
pub mod macos_helper_app;
#[cfg(target_os = "macos")]
mod macos_objc;
#[cfg(target_os = "macos")]
mod macos_overlay;
#[cfg(any(not(target_os = "macos"), test))]
mod stub;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::RwLock;
use serde_json::{json, Value};
use tracing::{debug, info};

pub use helper_protocol::{CuaHelperClient, CuaHelperEndpoint, CuaHelperStatus};

pub use macos_capture::{
    compute_redaction_rects, read_image_dimensions, resolve_app_primary_window,
    scan_installed_apps_in, union_display_bounds, AppSummary, AxQueryOptions, DisplayBounds,
    KeyAction, MouseButton, ScreenshotFormat, ScreenshotFrame, ScreenshotOutput, ScrollDirection,
    ScrollUnit, WindowSummary,
};
use macos_capture::{
    opt_bool, opt_f64, opt_str, opt_u64, parse_drag_points, parse_modifiers, req_idx, req_str,
};

use crate::ax::{AxElement, AxSnapshot};
use crate::config::{AutomationConfig, AutomationError, ComputerUseConfig, Result};
use crate::keymap::{parse_key_chord, KeyChord, Modifiers};
use crate::permissions::{probe_permissions, PermissionsReport};
use crate::policy::{
    computer_action_tier, enforce_app_policy, enforce_high_risk_shortcut, enforce_scope,
    AbortSwitch, ActionRateLimiter, ActionTier, AppApprovalStore, ApprovalDecision,
    AutomationScope,
};

fn unsupported_op(op: &str) -> AutomationError {
    AutomationError::Unsupported(format!("{op} is not implemented by this backend"))
}

fn invalid_arg(msg: impl Into<String>) -> AutomationError {
    AutomationError::InvalidArgument(msg.into())
}

/// Platform abstraction for native desktop Computer Use operations.
pub trait ComputerBackend: Send + Sync {
    fn list_apps(&self) -> Result<Vec<AppSummary>>;
    fn list_windows(&self) -> Result<Vec<WindowSummary>>;
    fn activate_app(&self, app: &str) -> Result<()>;
    fn get_ax_tree(
        &self,
        app: Option<&str>,
        pid: Option<u32>,
        opts: AxQueryOptions,
    ) -> Result<AxSnapshot>;
    fn screenshot(
        &self,
        window_id: Option<u64>,
        max_width: u32,
        blocked_window_ids: &[u64],
    ) -> Result<ScreenshotOutput>;
    fn click(&self, x: f64, y: f64, button: MouseButton, click_count: u32) -> Result<()>;
    fn type_text(&self, text: &str) -> Result<()>;
    fn press_key(&self, chord: &KeyChord) -> Result<()>;
    fn scroll(
        &self,
        x: Option<f64>,
        y: Option<f64>,
        direction: ScrollDirection,
        amount: i32,
    ) -> Result<()>;
    fn drag(&self, from_x: f64, from_y: f64, to_x: f64, to_y: f64) -> Result<()>;
    fn paste(&self, text: &str) -> Result<()>;

    fn frontmost_app(&self) -> Result<Option<AppSummary>> {
        Ok(None)
    }
    fn list_displays(&self) -> Result<Vec<DisplayBounds>> {
        Ok(Vec::new())
    }
    fn list_installed_apps(&self) -> Result<Vec<AppSummary>> {
        Ok(Vec::new())
    }
    fn ui_busy_and_signature(&self) -> Result<(bool, String)> {
        Ok((false, String::new()))
    }
    fn get_document_text(
        &self,
        _app: Option<&str>,
        _pid: Option<u32>,
        _max_chars: usize,
    ) -> Result<Option<String>> {
        Ok(None)
    }
    fn is_screen_locked(&self) -> bool {
        false
    }
    fn ax_press(&self, _element_index: usize) -> Result<bool> {
        Ok(false)
    }
    fn ax_set_value(&self, _element_index: usize, _value: &str) -> Result<bool> {
        Ok(false)
    }
    fn ax_perform_action(&self, _element_index: usize, _action: &str) -> Result<bool> {
        Ok(false)
    }
    #[allow(clippy::too_many_arguments)]
    fn ax_select_text(
        &self,
        _element_index: usize,
        _text: Option<&str>,
        _prefix: Option<&str>,
        _suffix: Option<&str>,
        _start: Option<usize>,
        _length: Option<usize>,
    ) -> Result<bool> {
        Ok(false)
    }
    #[allow(clippy::too_many_arguments)]
    fn ax_select_text_with_mode(
        &self,
        element_index: usize,
        text: Option<&str>,
        prefix: Option<&str>,
        suffix: Option<&str>,
        start: Option<usize>,
        length: Option<usize>,
        _selection_type: Option<&str>,
    ) -> Result<bool> {
        self.ax_select_text(element_index, text, prefix, suffix, start, length)
    }
    fn screenshot_with_display(
        &self,
        window_id: Option<u64>,
        _display_index: Option<usize>,
        max_width: u32,
        blocked_window_ids: &[u64],
    ) -> Result<ScreenshotOutput> {
        self.screenshot(window_id, max_width, blocked_window_ids)
    }
    fn screenshot_with_options(
        &self,
        window_id: Option<u64>,
        display_index: Option<usize>,
        _all_displays: bool,
        max_width: u32,
        blocked_window_ids: &[u64],
    ) -> Result<ScreenshotOutput> {
        self.screenshot_with_display(window_id, display_index, max_width, blocked_window_ids)
    }
    fn screenshot_with_format(
        &self,
        window_id: Option<u64>,
        display_index: Option<usize>,
        all_displays: bool,
        _format: ScreenshotFormat,
        max_width: u32,
        blocked_window_ids: &[u64],
    ) -> Result<ScreenshotOutput> {
        self.screenshot_with_options(
            window_id,
            display_index,
            all_displays,
            max_width,
            blocked_window_ids,
        )
    }
    fn click_with_options(
        &self,
        x: f64,
        y: f64,
        button: MouseButton,
        click_count: u32,
        _modifiers: Modifiers,
        _duration_ms: u64,
    ) -> Result<()> {
        self.click(x, y, button, click_count)
    }
    fn scroll_with_unit(
        &self,
        x: Option<f64>,
        y: Option<f64>,
        direction: ScrollDirection,
        amount: i32,
        _unit: ScrollUnit,
    ) -> Result<()> {
        self.scroll(x, y, direction, amount)
    }
    fn mouse_move(&self, _x: f64, _y: f64) -> Result<()> {
        Err(unsupported_op("mouse_move"))
    }
    fn cursor_position(&self) -> Result<(f64, f64)> {
        Err(unsupported_op("cursor_position"))
    }
    #[allow(clippy::too_many_arguments)]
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
        Err(unsupported_op("window_manage"))
    }
    #[allow(clippy::too_many_arguments)]
    fn manage_window_with_action(
        &self,
        window_id: Option<u64>,
        app: Option<&str>,
        focus: bool,
        x: Option<f64>,
        y: Option<f64>,
        width: Option<f64>,
        height: Option<f64>,
        _action: Option<&str>,
    ) -> Result<Value> {
        self.manage_window(window_id, app, focus, x, y, width, height)
    }
    fn drag_start(&self, _x: f64, _y: f64, _modifiers: Modifiers) -> Result<()> {
        Err(unsupported_op("drag_start"))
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
        Err(unsupported_op("drag_move"))
    }
    fn drag_end(&self, _x: f64, _y: f64, _modifiers: Modifiers) -> Result<()> {
        Err(unsupported_op("drag_end"))
    }
    fn clipboard_get(&self) -> Result<Value> {
        Err(unsupported_op("clipboard_get"))
    }
    fn clipboard_set(&self, _t: &str, _h: Option<&str>, _m: Option<&str>) -> Result<()> {
        Err(unsupported_op("clipboard_set"))
    }
    fn press_key_with_options(
        &self,
        chord: &KeyChord,
        _duration_ms: u64,
        _action: KeyAction,
    ) -> Result<()> {
        self.press_key(chord)
    }
    fn drag_with_options(
        &self,
        path: &[(f64, f64)],
        _duration_ms: u64,
        _steps: usize,
        _modifiers: Modifiers,
        abort: &AbortSwitch,
    ) -> Result<()> {
        abort.check()?;
        if path.len() < 2 {
            return Err(invalid_arg("drag requires at least 2 points"));
        }
        let last = path[path.len() - 1];
        self.drag(path[0].0, path[0].1, last.0, last.1)
    }
    fn paste_rich(&self, text: &str, _html: Option<&str>, _markdown: Option<&str>) -> Result<()> {
        self.paste(text)
    }
    fn ensure_escape_listener(&self, _abort: &AbortSwitch) {}
    fn on_takeover_start(&self, _abort: &AbortSwitch) {}
    fn on_takeover_end(&self) {}
}

pub fn default_computer_backend() -> Arc<dyn ComputerBackend> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(macos::MacOsComputerBackend::new())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Arc::new(stub::StubComputerBackend)
    }
}

type UiSettleSignature = (Option<u32>, Vec<(u64, i64, i64, i64, i64)>, String);

#[derive(Clone, Copy)]
struct Target<'a> {
    app: Option<&'a str>,
    bundle: Option<&'a str>,
}

impl Target<'_> {
    fn is_omitted(self) -> bool {
        self.app.is_none() && self.bundle.is_none()
    }
}

pub struct ComputerService {
    backend: Arc<dyn ComputerBackend>,
    abort_switch: AbortSwitch,
    last_snapshot: RwLock<Option<AxSnapshot>>,
    last_screenshot_frame: RwLock<Option<ScreenshotFrame>>,
    rate_limiter: ActionRateLimiter,
    approvals: AppApprovalStore,
    data_dir: Option<PathBuf>,
}

impl ComputerService {
    pub fn new(backend: Arc<dyn ComputerBackend>, abort_switch: AbortSwitch) -> Self {
        Self::with_approvals(backend, abort_switch, AppApprovalStore::new())
    }

    pub fn with_approvals(
        backend: Arc<dyn ComputerBackend>,
        abort_switch: AbortSwitch,
        approvals: AppApprovalStore,
    ) -> Self {
        Self {
            backend,
            abort_switch,
            last_snapshot: RwLock::new(None),
            last_screenshot_frame: RwLock::new(None),
            rate_limiter: ActionRateLimiter::new(),
            approvals,
            data_dir: None,
        }
    }

    pub fn with_approvals_and_data_dir(
        backend: Arc<dyn ComputerBackend>,
        abort_switch: AbortSwitch,
        approvals: AppApprovalStore,
        data_dir: PathBuf,
    ) -> Self {
        Self::with_approvals(backend, abort_switch, approvals).with_data_dir(data_dir)
    }

    pub fn with_data_dir(mut self, data_dir: PathBuf) -> Self {
        #[cfg(target_os = "macos")]
        if !cfg!(test) {
            macos_overlay::set_active_data_dir(&data_dir);
        }
        self.data_dir = Some(data_dir);
        self
    }

    pub fn with_default_backend(abort_switch: AbortSwitch) -> Self {
        Self::new(default_computer_backend(), abort_switch)
    }

    pub fn with_default_backend_and_approvals(
        abort_switch: AbortSwitch,
        approvals: AppApprovalStore,
    ) -> Self {
        Self::with_approvals(default_computer_backend(), abort_switch, approvals)
    }

    fn notify_cursor_move(&self, _x: f64, _y: f64) {
        #[cfg(target_os = "macos")]
        macos_overlay::notify_cursor_move(self.data_dir.as_deref(), _x, _y);
    }

    fn notify_cursor_click(&self, _x: f64, _y: f64, _btn: MouseButton) {
        #[cfg(target_os = "macos")]
        macos_overlay::notify_cursor_click(
            self.data_dir.as_deref(),
            _x,
            _y,
            macos_overlay::mouse_button_name(_btn),
        );
    }

    fn notify_cursor_drag(&self, _x: f64, _y: f64) {
        #[cfg(target_os = "macos")]
        macos_overlay::notify_cursor_drag(self.data_dir.as_deref(), _x, _y);
    }

    pub fn on_abort(&self) {
        self.backend.on_takeover_end();
    }

    pub fn has_persistent_state(&self) -> bool {
        self.last_snapshot.read().is_some()
            || self.last_screenshot_frame.read().is_some()
            || self.abort_switch.is_aborted()
    }

    pub fn permissions_report(&self) -> PermissionsReport {
        probe_permissions()
    }

    pub fn execute_command(
        &self,
        op: &str,
        args: &Value,
        scope: AutomationScope,
        config: &AutomationConfig,
    ) -> Result<Value> {
        let tier = computer_action_tier(op);
        enforce_scope(scope, tier, "computer_use", op)?;
        let cfg = &config.computer_use;

        if op == "abort" {
            if opt_bool(args, "reset").unwrap_or(false) {
                self.abort_switch.reset();
            } else {
                self.abort_switch
                    .trigger(opt_str(args, "reason").unwrap_or("aborted by command"));
                self.backend.on_takeover_end();
            }
            return Ok(serde_json::to_value(self.abort_switch.status())?);
        }
        if op == "status" {
            let mut report = json!({
                "enabled": cfg.enabled,
                "abort": self.abort_switch.status(),
                "permissions": self.permissions_report(),
                "screen_locked": self.backend.is_screen_locked(),
                "displays": self.backend.list_displays().unwrap_or_default(),
                "approved_apps": self.approvals.list_approved(),
                "denied_apps": self.approvals.list_denied(),
                "approvals": self.approvals.snapshot(),
            });
            if let Some(dir) = self.data_dir.as_deref() {
                report["helper"] = json!(helper_protocol::probe_cua_helper_status(dir));
            }
            return Ok(report);
        }

        self.abort_switch.check()?;
        if op == "batch" {
            return self.exec_batch(args, scope, config);
        }
        let target = Target {
            app: opt_str(args, "app"),
            bundle: opt_str(args, "bundle_id"),
        };

        if matches!(op, "approve_app" | "deny_app" | "clear_app_approval") {
            return self.exec_approval(op, args, cfg, target);
        }

        self.enforce_request_policy(op, args, cfg, target)?;
        #[cfg(target_os = "macos")]
        if let Some(dir) = self.data_dir.as_deref() {
            if let Some(delegated) =
                helper_protocol::try_delegate_cua_to_helper(dir, op, args, config)
            {
                return delegated;
            }
        }
        if tier == ActionTier::Control {
            if self.backend.is_screen_locked() {
                return Err(AutomationError::PermissionDenied(
                    "macOS screen is locked; unlock device before Computer Use".into(),
                ));
            }
            self.rate_limiter
                .check_and_record(cfg.max_actions_per_minute)?;
            if cfg.enable_escape_abort {
                self.backend.ensure_escape_listener(&self.abort_switch);
            }
            self.abort_switch.mark_takeover_active(15_000);
            self.backend.on_takeover_start(&self.abort_switch);
        }

        debug!(op = %op, target_app = ?target.app, "executing computer use operation");
        match op {
            "apps" => self.exec_apps(args),
            "windows" => self.exec_windows(target.app),
            "activate" => {
                let app = req_str(args, "app", "activate")?;
                self.backend.activate_app(app)?;
                self.settle_after_control(args, cfg)?;
                Ok(json!({ "activated": app }))
            }
            "launch_app" => {
                let app = req_str(args, "app", "launch_app")?.trim();
                if app.is_empty() {
                    return Err(invalid_arg("launch_app requires non-empty 'app'"));
                }
                self.backend.activate_app(app)?;
                self.settle_after_control(args, cfg)?;
                Ok(json!({ "launched": app }))
            }
            "window_manage" => self.exec_window_manage(args, cfg, target),
            "state" => self.exec_state(args, cfg, target.app),
            "screenshot" => {
                let shot = self.capture_screenshot(args, cfg, true)?;
                Ok(serde_json::to_value(shot)?)
            }
            "click" => self.exec_click(args, cfg, target),
            "mouse_move" | "hover" => self.exec_mouse_move(args, cfg, target),
            "set_value" => self.exec_set_value(args, cfg, target),
            "perform_action" | "perform_secondary_action" => {
                self.exec_action(op, args, cfg, target)
            }
            "select_text" => self.exec_select_text(args, cfg, target),
            "type_text" => {
                let text = req_str(args, "text", "type_text")?;
                self.activate_opt(target.app);
                self.backend.type_text(text)?;
                self.settle_after_control(args, cfg)?;
                Ok(json!({ "typed_chars": text.chars().count() }))
            }
            "press_key" | "key_down" | "key_up" => self.exec_key(op, args, cfg, target.app),
            "scroll" => self.exec_scroll(args, cfg, target),
            "drag" => self.exec_drag(args, cfg, target),
            "drag_start" | "drag_move" | "drag_end" => self.exec_drag_stage(op, args, cfg, target),
            "clipboard_get" => self.backend.clipboard_get(),
            "clipboard_set" => self.exec_clipboard_set(args),
            "paste" => {
                let text = req_str(args, "text", "paste")?;
                let (html, md) = (opt_str(args, "html"), opt_str(args, "markdown"));
                self.activate_opt(target.app);
                self.backend.paste_rich(text, html, md)?;
                self.settle_after_control(args, cfg)?;
                Ok(
                    json!({ "pasted_chars": text.chars().count(), "has_html": html.is_some(), "has_markdown": md.is_some() }),
                )
            }
            other => Err(invalid_arg(format!(
                "unknown computer_use command '{other}'"
            ))),
        }
    }

    fn exec_approval(
        &self,
        op: &str,
        args: &Value,
        cfg: &ComputerUseConfig,
        t: Target<'_>,
    ) -> Result<Value> {
        if !cfg.enabled {
            return Err(AutomationError::PolicyDenied(
                "computer use is disabled on target device".into(),
            ));
        }
        let primary = t
            .app
            .or(t.bundle)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AutomationError::InvalidArgument(format!("{op} requires 'app' or 'bundle_id'"))
            })?;
        let mut resp = json!({});
        match op {
            "approve_app" => {
                let mode_str = opt_str(args, "mode")
                    .unwrap_or("session")
                    .to_ascii_lowercase();
                let decision = match mode_str.as_str() {
                    "always" => ApprovalDecision::Always,
                    "session" => ApprovalDecision::Session,
                    other => {
                        return Err(AutomationError::InvalidArgument(format!(
                            "invalid approve_app mode '{other}' (expected 'always' or 'session')"
                        )))
                    }
                };
                for v in [t.app, t.bundle].into_iter().flatten() {
                    self.approvals.set_decision(v, decision);
                }
                resp["approved"] = json!(primary);
                resp["mode"] = json!(mode_str);
            }
            "deny_app" => {
                for v in [t.app, t.bundle].into_iter().flatten() {
                    self.approvals.deny(v);
                }
                resp["denied"] = json!(primary);
            }
            _ => {
                for v in [t.app, t.bundle].into_iter().flatten() {
                    self.approvals.clear(v);
                }
                resp["cleared"] = json!(primary);
            }
        }
        resp["approved_apps"] = json!(self.approvals.list_approved());
        resp["denied_apps"] = json!(self.approvals.list_denied());
        resp["approvals"] = json!(self.approvals.snapshot());
        Ok(resp)
    }

    fn exec_apps(&self, args: &Value) -> Result<Value> {
        let mut apps = self.backend.list_apps()?;
        if opt_bool(args, "include_installed").unwrap_or(false) {
            let mut seen_ids: HashSet<String> = apps
                .iter()
                .map(|a| a.id.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
            let mut seen_names: HashSet<String> = apps
                .iter()
                .map(|a| a.name.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
            for installed in self.backend.list_installed_apps().unwrap_or_default() {
                let id_key = installed.id.trim().to_ascii_lowercase();
                let name_key = installed.name.trim().to_ascii_lowercase();
                let dup_id = !id_key.is_empty() && seen_ids.contains(&id_key);
                let dup_name = !name_key.is_empty() && seen_names.contains(&name_key);
                if dup_id || dup_name {
                    continue;
                }
                if !id_key.is_empty() {
                    seen_ids.insert(id_key);
                }
                if !name_key.is_empty() {
                    seen_names.insert(name_key);
                }
                apps.push(AppSummary {
                    id: installed.id,
                    name: installed.name,
                    pid: 0,
                    active: false,
                });
            }
        }
        Ok(json!({ "apps": apps }))
    }

    fn exec_batch(
        &self,
        args: &Value,
        scope: AutomationScope,
        config: &AutomationConfig,
    ) -> Result<Value> {
        if !config.computer_use.enabled {
            return Err(AutomationError::PolicyDenied(
                "computer use is disabled on target device".into(),
            ));
        }
        let steps = args
            .get("steps")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid_arg("batch requires 'steps' array"))?;
        if steps.len() > 50 {
            return Err(invalid_arg("batch supports at most 50 steps"));
        }
        let mut parsed_steps: Vec<(&str, &Value)> = Vec::with_capacity(steps.len());
        for (idx, step) in steps.iter().enumerate() {
            let cmd = step
                .get("command")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    invalid_arg(format!("batch step {idx} requires non-empty 'command'"))
                })?;
            if cmd.eq_ignore_ascii_case("batch") {
                return Err(invalid_arg("nested 'batch' commands are not allowed"));
            }
            parsed_steps.push((cmd, step));
        }

        let stop_on_error = opt_bool(args, "stop_on_error").unwrap_or(true);
        let empty_args = json!({});
        let total = parsed_steps.len();
        let mut completed = 0usize;
        let mut all_ok = true;
        let mut stopped_on_error = false;
        let mut results = Vec::with_capacity(total);
        for (index, (cmd, step)) in parsed_steps.into_iter().enumerate() {
            let step_args = step.get("args").unwrap_or(&empty_args);
            match self.execute_command(cmd, step_args, scope, config) {
                Ok(val) => {
                    completed += 1;
                    results
                        .push(json!({ "index": index, "command": cmd, "ok": true, "result": val }));
                }
                Err(err) => {
                    all_ok = false;
                    let is_aborted = matches!(err, AutomationError::Aborted(_));
                    results.push(json!({ "index": index, "command": cmd, "ok": false, "error": err.to_string() }));
                    if stop_on_error || is_aborted {
                        stopped_on_error = true;
                        break;
                    }
                }
            }
        }
        Ok(json!({
            "ok": all_ok,
            "total": total,
            "completed": completed,
            "stopped_on_error": stopped_on_error,
            "results": results,
        }))
    }

    fn exec_window_manage(
        &self,
        args: &Value,
        cfg: &ComputerUseConfig,
        t: Target<'_>,
    ) -> Result<Value> {
        let window_id = opt_u64(args, "window_id");
        let focus = opt_bool(args, "focus").unwrap_or(false);
        let (x, y) = (opt_f64(args, "x"), opt_f64(args, "y"));
        let (width, height) = (opt_f64(args, "width"), opt_f64(args, "height"));
        let action = opt_str(args, "action")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        if let Some(ref act) = action {
            if !matches!(act.as_str(), "minimize" | "close" | "fullscreen") {
                return Err(invalid_arg(format!(
                    "invalid window_manage action '{act}' (expected 'minimize', 'close', or 'fullscreen')"
                )));
            }
        }
        if x.is_some() != y.is_some() {
            return Err(invalid_arg(
                "window_manage requires both 'x' and 'y' when moving a window",
            ));
        }
        if width.is_some() != height.is_some() {
            return Err(invalid_arg(
                "window_manage requires both 'width' and 'height' when resizing a window",
            ));
        }
        if let (Some(w), Some(h)) = (width, height) {
            if w <= 0.0 || h <= 0.0 || !w.is_finite() || !h.is_finite() {
                return Err(invalid_arg(
                    "window_manage 'width' and 'height' must be positive finite numbers",
                ));
            }
        }
        if !focus && x.is_none() && width.is_none() && action.is_none() {
            return Err(invalid_arg(
                "window_manage requires at least one of 'focus', ('x','y'), ('width','height'), or 'action'",
            ));
        }
        let res = self.backend.manage_window_with_action(
            window_id,
            t.app,
            focus,
            x,
            y,
            width,
            height,
            action.as_deref(),
        )?;
        self.settle_after_control(args, cfg)?;
        Ok(res)
    }

    fn exec_windows(&self, app_filter: Option<&str>) -> Result<Value> {
        let windows = self.backend.list_windows()?;
        let filtered: Vec<WindowSummary> = match app_filter {
            Some(f) => {
                let n = f.to_ascii_lowercase();
                windows
                    .into_iter()
                    .filter(|w| {
                        w.app.to_ascii_lowercase().contains(&n)
                            || w.bundle_id
                                .as_deref()
                                .is_some_and(|b| b.to_ascii_lowercase().contains(&n))
                    })
                    .collect()
            }
            None => windows,
        };
        Ok(json!({ "windows": filtered }))
    }

    fn exec_state(
        &self,
        args: &Value,
        cfg: &ComputerUseConfig,
        app: Option<&str>,
    ) -> Result<Value> {
        let pid = opt_u64(args, "pid").map(|v| v as u32);
        let opts = AxQueryOptions {
            max_depth: opt_u64(args, "max_depth")
                .map(|v| (v as usize).clamp(1, 32))
                .unwrap_or(16),
            max_nodes: opt_u64(args, "max_nodes")
                .map(|v| (v as usize).clamp(10, 3000))
                .unwrap_or(1200),
            auto_launch: opt_bool(args, "auto_launch").unwrap_or(app.is_some()),
        };
        let query = opt_str(args, "query")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let disable_diff = opt_bool(args, "disable_diff").unwrap_or(false);
        let full = self.backend.get_ax_tree(app, pid, opts)?;
        let (total, focused) = (full.elements.len(), full.focused_element);

        let (returned, ax_text, is_diff) = {
            let mut guard = self.last_snapshot.write();
            let res = if let Some(q) = query {
                let filtered = full.filter_query(q);
                let text = filtered.render_full();
                (filtered, text, false)
            } else {
                let (text, diff) = if disable_diff {
                    (full.render_full(), false)
                } else {
                    full.render_diff(guard.as_ref())
                };
                (full.clone(), text, diff)
            };
            *guard = Some(full);
            res
        };
        let screenshot = if opt_bool(args, "include_screenshot").unwrap_or(false) {
            Some(self.capture_screenshot(args, cfg, false)?)
        } else {
            None
        };
        let emit_snapshot = opt_bool(args, "include_snapshot").unwrap_or(!is_diff);
        let mut payload = json!({
            "ax_text": ax_text, "is_diff": is_diff, "element_count": returned.elements.len(),
            "total_element_count": total, "focused_element": focused, "screenshot": screenshot,
        });
        if emit_snapshot {
            payload["snapshot"] = json!(returned);
        }
        if opt_bool(args, "include_document_text").unwrap_or(false) {
            let max_chars = opt_u64(args, "document_max_chars")
                .map(|v| (v as usize).clamp(1, 100_000))
                .unwrap_or(16_000);
            let doc = self.backend.get_document_text(app, pid, max_chars)?;
            payload["document_text"] = json!(doc);
        }
        Ok(payload)
    }

    fn exec_click(&self, args: &Value, cfg: &ComputerUseConfig, t: Target<'_>) -> Result<Value> {
        let btn = match opt_str(args, "button").unwrap_or("left") {
            "right" | "r" => MouseButton::Right,
            "middle" | "m" => MouseButton::Middle,
            _ => MouseButton::Left,
        };
        let count = opt_u64(args, "click_count").unwrap_or(1).clamp(1, 3) as u32;
        let modifiers = parse_modifiers(args.get("modifiers"))?;
        let duration_ms = opt_u64(args, "duration_ms").unwrap_or(0).min(5_000);
        let has_xy = args.get("x").is_some() || args.get("y").is_some();
        if let Some(idx) = opt_u64(args, "element_index").map(|v| v as usize) {
            if !has_xy
                && btn == MouseButton::Left
                && count == 1
                && duration_ms == 0
                && modifiers == Modifiers::default()
                && opt_bool(args, "prefer_ax").unwrap_or(true)
            {
                let _ = self.prepare_element(idx, args, cfg, t)?;
                if self.backend.ax_press(idx)? {
                    self.settle_after_control(args, cfg)?;
                    info!(
                        element_index = idx,
                        "computer click dispatched via ax_press"
                    );
                    return Ok(
                        json!({ "clicked": { "element_index": idx, "method": "ax_press" } }),
                    );
                }
            }
        }
        let (x, y) = self.resolve_coordinates(args)?;
        if t.is_omitted() {
            self.enforce_point_policy(args, cfg, x, y)?;
        }
        self.activate_opt(t.app);
        self.notify_cursor_click(x, y, btn);
        self.backend
            .click_with_options(x, y, btn, count, modifiers, duration_ms)?;
        self.settle_after_control(args, cfg)?;
        info!(x, y, ?btn, count, duration_ms, "computer click dispatched");
        Ok(
            json!({ "clicked": { "x": x, "y": y, "button": btn, "click_count": count, "duration_ms": duration_ms, "method": "coordinate" } }),
        )
    }

    fn exec_mouse_move(
        &self,
        args: &Value,
        cfg: &ComputerUseConfig,
        t: Target<'_>,
    ) -> Result<Value> {
        let is_relative = opt_bool(args, "relative").unwrap_or(false);
        let (x, y) = if is_relative {
            let (dx, dy) = (opt_f64(args, "dx"), opt_f64(args, "dy"));
            if dx.is_none() && dy.is_none() {
                return Err(AutomationError::InvalidArgument(
                    "relative mouse_move requires 'dx' and/or 'dy'".into(),
                ));
            }
            let (cx, cy) = self.backend.cursor_position()?;
            (cx + dx.unwrap_or(0.0), cy + dy.unwrap_or(0.0))
        } else {
            self.resolve_coordinates(args)?
        };
        if t.is_omitted() {
            self.enforce_point_policy(args, cfg, x, y)?;
        }
        self.activate_opt(t.app);
        self.notify_cursor_move(x, y);
        self.backend.mouse_move(x, y)?;
        self.settle_after_control(args, cfg)?;
        Ok(json!({ "moved": { "x": x, "y": y, "relative": is_relative } }))
    }

    fn exec_set_value(
        &self,
        args: &Value,
        cfg: &ComputerUseConfig,
        t: Target<'_>,
    ) -> Result<Value> {
        let idx = req_idx(args, "set_value")?;
        let val = req_str(args, "value", "set_value")?;
        let el = self.prepare_element(idx, args, cfg, t)?;
        let method = if self.backend.ax_set_value(idx, val)? {
            "ax_set_value"
        } else {
            let b = el.bounds.as_ref().ok_or_else(|| {
                AutomationError::InvalidArgument(format!(
                    "element_index {idx} has no bounds for set_value fallback"
                ))
            })?;
            let (cx, cy) = b.center();
            self.backend.click(cx, cy, MouseButton::Left, 1)?;
            self.backend.press_key(&parse_key_chord("Super+a")?)?;
            self.backend.paste(val)?;
            "click_paste_fallback"
        };
        self.settle_after_control(args, cfg)?;
        Ok(
            json!({ "set_value": { "element_index": idx, "method": method, "chars": val.chars().count() } }),
        )
    }

    fn exec_action(
        &self,
        op: &str,
        args: &Value,
        cfg: &ComputerUseConfig,
        t: Target<'_>,
    ) -> Result<Value> {
        let idx = req_idx(args, op)?;
        let def = if op == "perform_secondary_action" {
            "AXShowMenu"
        } else {
            "AXPress"
        };
        let action = opt_str(args, "action")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(def);
        let _ = self.prepare_element(idx, args, cfg, t)?;
        if !self.backend.ax_perform_action(idx, action)? {
            return Err(AutomationError::ComputerUse(format!(
                "AX action '{action}' failed on element_index {idx}"
            )));
        }
        self.settle_after_control(args, cfg)?;
        Ok(json!({ "performed": { "element_index": idx, "action": action } }))
    }

    fn exec_select_text(
        &self,
        args: &Value,
        cfg: &ComputerUseConfig,
        t: Target<'_>,
    ) -> Result<Value> {
        let idx = req_idx(args, "select_text")?;
        let (text, prefix, suffix) = (
            opt_str(args, "text"),
            opt_str(args, "prefix"),
            opt_str(args, "suffix"),
        );
        let (start, length) = (
            opt_u64(args, "start").map(|v| v as usize),
            opt_u64(args, "length").map(|v| v as usize),
        );
        let selection_type = opt_str(args, "selection_type")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(st) = selection_type {
            if !matches!(st, "select" | "cursor_before" | "cursor_after") {
                return Err(AutomationError::InvalidArgument(format!(
                    "invalid selection_type '{st}' (expected 'select', 'cursor_before', or 'cursor_after')"
                )));
            }
        }
        let _ = self.prepare_element(idx, args, cfg, t)?;
        if !self.backend.ax_select_text_with_mode(
            idx,
            text,
            prefix,
            suffix,
            start,
            length,
            selection_type,
        )? {
            return Err(AutomationError::ComputerUse(format!(
                "failed to select text on element_index {idx}"
            )));
        }
        self.settle_after_control(args, cfg)?;
        Ok(
            json!({ "selected_text": { "element_index": idx, "text": text, "start": start, "length": length, "selection_type": selection_type.unwrap_or("select") } }),
        )
    }

    fn exec_key(
        &self,
        op: &str,
        args: &Value,
        cfg: &ComputerUseConfig,
        app: Option<&str>,
    ) -> Result<Value> {
        let key = req_str(args, "key", op)?;
        let chord = parse_key_chord(key)?;
        let action = match op {
            "key_down" => KeyAction::Down,
            "key_up" => KeyAction::Up,
            _ => match opt_str(args, "action")
                .unwrap_or("press")
                .to_ascii_lowercase()
                .as_str()
            {
                "press" => KeyAction::Press,
                "down" => KeyAction::Down,
                "up" => KeyAction::Up,
                other => return Err(invalid_arg(format!("invalid key action '{other}'"))),
            },
        };
        if matches!(action, KeyAction::Press | KeyAction::Down) {
            enforce_high_risk_shortcut(cfg, &chord)?;
        }
        let duration_ms = opt_u64(args, "duration_ms").unwrap_or(0).min(5_000);
        self.activate_opt(app);
        self.backend
            .press_key_with_options(&chord, duration_ms, action)?;
        if op == "press_key" {
            self.settle_after_control(args, cfg)?;
        }
        Ok(json!({ "pressed": key, "action": action, "duration_ms": duration_ms }))
    }

    fn exec_scroll(&self, args: &Value, cfg: &ComputerUseConfig, t: Target<'_>) -> Result<Value> {
        let dir = match opt_str(args, "direction")
            .unwrap_or("down")
            .to_ascii_lowercase()
            .as_str()
        {
            "up" | "u" => ScrollDirection::Up,
            "left" | "l" => ScrollDirection::Left,
            "right" | "r" => ScrollDirection::Right,
            _ => ScrollDirection::Down,
        };
        let pages = opt_f64(args, "pages");
        let mut unit = match opt_str(args, "unit") {
            Some(raw) => match raw.to_ascii_lowercase().as_str() {
                "line" | "lines" => ScrollUnit::Line,
                "pixel" | "pixels" | "px" => ScrollUnit::Pixel,
                "page" | "pages" => ScrollUnit::Page,
                other => return Err(invalid_arg(format!("invalid scroll unit '{other}'"))),
            },
            None if pages.is_some() => ScrollUnit::Page,
            None => ScrollUnit::Line,
        };
        let amount = if let Some(p) = pages {
            if !p.is_finite() || p <= 0.0 {
                return Err(invalid_arg(
                    "scroll 'pages' must be a positive finite number",
                ));
            }
            if unit == ScrollUnit::Page && p.fract().abs() > f64::EPSILON {
                unit = ScrollUnit::Line;
                (p * 12.0).round().max(1.0) as i32
            } else {
                p.round().max(1.0) as i32
            }
        } else {
            args.get("amount")
                .and_then(Value::as_i64)
                .unwrap_or(if unit == ScrollUnit::Page { 1 } else { 5 }) as i32
        };
        let coords = if args.get("element_index").is_some()
            || args.get("x").is_some()
            || args.get("y").is_some()
        {
            let pt = self.resolve_coordinates(args)?;
            if t.is_omitted() {
                self.enforce_point_policy(args, cfg, pt.0, pt.1)?;
            }
            Some(pt)
        } else {
            None
        };
        self.backend.scroll_with_unit(
            coords.map(|c| c.0),
            coords.map(|c| c.1),
            dir,
            amount,
            unit,
        )?;
        Ok(json!({ "scrolled": { "direction": dir, "amount": amount, "unit": unit } }))
    }

    fn exec_drag(&self, args: &Value, cfg: &ComputerUseConfig, t: Target<'_>) -> Result<Value> {
        let space = self.effective_coordinate_space(args);
        let pts = parse_drag_points(args)?
            .into_iter()
            .map(|(x, y)| self.map_coord(x, y, space))
            .collect::<Result<Vec<_>>>()?;
        if t.is_omitted() {
            for &(px, py) in &pts {
                self.enforce_point_policy(args, cfg, px, py)?;
            }
        }
        let duration_ms = opt_u64(args, "duration_ms").unwrap_or(250).min(10_000);
        let steps = opt_u64(args, "steps").unwrap_or(12).clamp(2, 120) as usize;
        let mods = parse_modifiers(args.get("modifiers"))?;
        self.activate_opt(t.app);
        let (first, last) = (pts[0], pts[pts.len() - 1]);
        self.notify_cursor_drag(first.0, first.1);
        self.backend
            .drag_with_options(&pts, duration_ms, steps, mods, &self.abort_switch)?;
        self.notify_cursor_move(last.0, last.1);
        self.settle_after_control(args, cfg)?;
        Ok(json!({
            "dragged": { "from": [first.0, first.1], "to": [last.0, last.1], "waypoints": pts.len(), "steps": steps, "duration_ms": duration_ms }
        }))
    }

    fn exec_drag_stage(
        &self,
        op: &str,
        args: &Value,
        cfg: &ComputerUseConfig,
        t: Target<'_>,
    ) -> Result<Value> {
        let (x, y) = self.resolve_coordinates(args)?;
        if t.is_omitted() {
            self.enforce_point_policy(args, cfg, x, y)?;
        }
        let mods = parse_modifiers(args.get("modifiers"))?;
        match op {
            "drag_start" => {
                self.activate_opt(t.app);
                self.notify_cursor_drag(x, y);
                self.backend.drag_start(x, y, mods)?;
                Ok(json!({ "drag_started": { "x": x, "y": y } }))
            }
            "drag_move" => {
                let duration_ms = opt_u64(args, "duration_ms").unwrap_or(150).min(10_000);
                let steps = opt_u64(args, "steps").unwrap_or(8).clamp(1, 120) as usize;
                self.notify_cursor_drag(x, y);
                self.backend
                    .drag_move(x, y, steps, duration_ms, mods, &self.abort_switch)?;
                Ok(
                    json!({ "drag_moved": { "x": x, "y": y, "steps": steps, "duration_ms": duration_ms } }),
                )
            }
            _ => {
                self.notify_cursor_move(x, y);
                self.backend.drag_end(x, y, mods)?;
                self.settle_after_control(args, cfg)?;
                Ok(json!({ "drag_ended": { "x": x, "y": y } }))
            }
        }
    }

    fn exec_clipboard_set(&self, args: &Value) -> Result<Value> {
        let text = req_str(args, "text", "clipboard_set")?;
        let (html, md) = (opt_str(args, "html"), opt_str(args, "markdown"));
        self.backend.clipboard_set(text, html, md)?;
        Ok(
            json!({ "chars": text.chars().count(), "has_html": html.is_some(), "has_markdown": md.is_some() }),
        )
    }

    fn activate_opt(&self, app: Option<&str>) {
        if let Some(a) = app {
            let _ = self.backend.activate_app(a);
        }
    }

    fn prepare_element(
        &self,
        idx: usize,
        args: &Value,
        cfg: &ComputerUseConfig,
        t: Target<'_>,
    ) -> Result<AxElement> {
        let el = self.lookup_element(idx)?;
        if t.is_omitted() {
            if let Some(b) = el.bounds.as_ref() {
                let (cx, cy) = b.center();
                self.enforce_point_policy(args, cfg, cx, cy)?;
            }
        }
        self.activate_opt(t.app);
        Ok(el)
    }

    fn approval_wait_ms(args: &Value, cfg: &ComputerUseConfig) -> u64 {
        opt_u64(args, "wait_for_approval_ms").unwrap_or(cfg.approval_wait_timeout_ms)
    }

    fn enforce_app_and_approval(
        &self,
        cfg: &ComputerUseConfig,
        app: Option<&str>,
        bundle: Option<&str>,
        wait_ms: u64,
    ) -> Result<()> {
        enforce_app_policy(cfg, app, bundle)?;
        self.approvals
            .check_or_wait(cfg, app, bundle, wait_ms, &self.abort_switch)
    }

    fn enforce_request_policy(
        &self,
        op: &str,
        args: &Value,
        cfg: &ComputerUseConfig,
        t: Target<'_>,
    ) -> Result<()> {
        let wait_ms = Self::approval_wait_ms(args, cfg);
        if !t.is_omitted() {
            return self.enforce_app_and_approval(cfg, t.app, t.bundle, wait_ms);
        }
        if matches!(op, "apps" | "windows") {
            return enforce_app_policy(cfg, None, None);
        }
        if let Some(w) = self.find_scoped_window(op, args) {
            return self.enforce_app_and_approval(
                cfg,
                Some(&w.app),
                w.bundle_id.as_deref(),
                wait_ms,
            );
        }
        if computer_action_tier(op) == ActionTier::Control || matches!(op, "state" | "screenshot") {
            if let Some(fm) = self.backend.frontmost_app()? {
                return self.enforce_app_and_approval(cfg, Some(&fm.name), Some(&fm.id), wait_ms);
            }
        }
        enforce_app_policy(cfg, None, None)
    }

    fn find_scoped_window(&self, op: &str, args: &Value) -> Option<WindowSummary> {
        let windows = self.backend.list_windows().ok()?;
        if matches!(op, "screenshot" | "window_manage") {
            let wid = opt_u64(args, "window_id")?;
            return windows.into_iter().find(|w| w.id == wid);
        }
        if op == "state" {
            let pid = opt_u64(args, "pid")? as u32;
            return windows.into_iter().find(|w| w.pid == pid);
        }
        None
    }

    fn enforce_point_policy(
        &self,
        args: &Value,
        cfg: &ComputerUseConfig,
        x: f64,
        y: f64,
    ) -> Result<()> {
        let wait_ms = Self::approval_wait_ms(args, cfg);
        if let Ok(windows) = self.backend.list_windows() {
            if let Some(w) = windows
                .iter()
                .find(|w| x >= w.x && x <= w.x + w.width && y >= w.y && y <= w.y + w.height)
            {
                self.enforce_app_and_approval(cfg, Some(&w.app), w.bundle_id.as_deref(), wait_ms)?;
            }
        }
        Ok(())
    }

    fn capture_screenshot(
        &self,
        args: &Value,
        cfg: &ComputerUseConfig,
        strict_app_window: bool,
    ) -> Result<ScreenshotOutput> {
        let explicit_wid = opt_u64(args, "window_id");
        let display_index = opt_u64(args, "display_index").map(|v| v as usize);
        let all_displays = opt_bool(args, "all_displays").unwrap_or(false);
        let format = ScreenshotFormat::parse(opt_str(args, "format"))?;
        let app_target = opt_str(args, "app")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let bundle_target = opt_str(args, "bundle_id")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let wait_ms = Self::approval_wait_ms(args, cfg);
        let windows = self.backend.list_windows().unwrap_or_default();
        let blocked: Vec<u64> = windows
            .iter()
            .filter(|w| macos_capture::is_window_blocked(cfg, w))
            .map(|w| w.id)
            .collect();

        let wid = if let Some(id) = explicit_wid {
            Some(id)
        } else if display_index.is_none()
            && !all_displays
            && (app_target.is_some() || bundle_target.is_some())
        {
            if let Some(win) = resolve_app_primary_window(&windows, app_target, bundle_target) {
                Some(win.id)
            } else if strict_app_window {
                let label = app_target.or(bundle_target).unwrap_or("");
                return Err(AutomationError::NotFound(format!(
                    "no on-screen window found for app '{label}'"
                )));
            } else {
                None
            }
        } else {
            None
        };

        let resolved_window = wid.and_then(|id| windows.iter().find(|w| w.id == id));
        if let Some(id) = wid {
            if let Some(w) = resolved_window {
                self.enforce_app_and_approval(cfg, Some(&w.app), w.bundle_id.as_deref(), wait_ms)?;
            }
            if blocked.contains(&id) {
                return Err(AutomationError::PolicyDenied(format!(
                    "target window {id} belongs to a blocked application"
                )));
            }
        }
        let mut shot = self.backend.screenshot_with_format(
            wid,
            display_index,
            all_displays,
            format,
            cfg.max_screenshot_width,
            &blocked,
        )?;
        if shot.window_id.is_none() {
            shot.window_id = wid;
        }
        if shot.app.is_none() {
            shot.app = resolved_window.map(|w| w.app.clone());
        }
        if let Some(frame) = ScreenshotFrame::from_output(&shot) {
            *self.last_screenshot_frame.write() = Some(frame);
        }
        Ok(shot)
    }

    fn sleep_abortable(&self, ms: u64) -> Result<()> {
        let mut rem = ms;
        while rem > 0 {
            self.abort_switch.check()?;
            let slice = rem.min(50);
            std::thread::sleep(Duration::from_millis(slice));
            rem -= slice;
        }
        self.abort_switch.check()
    }

    fn poll_ui_settle(&self) -> (bool, UiSettleSignature) {
        let fm = self.backend.frontmost_app().ok().flatten().map(|a| a.pid);
        let wins = self
            .backend
            .list_windows()
            .unwrap_or_default()
            .into_iter()
            .take(16)
            .map(|w| {
                (
                    w.id,
                    w.x.round() as i64,
                    w.y.round() as i64,
                    w.width.round() as i64,
                    w.height.round() as i64,
                )
            })
            .collect();
        let (busy, ax_sig) = self
            .backend
            .ui_busy_and_signature()
            .unwrap_or((false, String::new()));
        (busy, (fm, wins, ax_sig))
    }

    fn settle_after_control(&self, args: &Value, cfg: &ComputerUseConfig) -> Result<()> {
        if opt_bool(args, "settle") == Some(false) {
            return Ok(());
        }
        let total_ms = opt_u64(args, "settle_ms")
            .unwrap_or(cfg.settle_ms)
            .min(10_000);
        if total_ms == 0 {
            return self.abort_switch.check();
        }
        let adaptive = opt_bool(args, "adaptive_settle").unwrap_or(total_ms > 200);
        if !adaptive {
            return self.sleep_abortable(total_ms);
        }

        let max_ms = total_ms.min(5_000);
        let initial = max_ms.min(200);
        self.sleep_abortable(initial)?;
        let mut elapsed = initial;
        let (mut prev_busy, mut prev_sig) = self.poll_ui_settle();
        while elapsed < max_ms {
            let step = (max_ms - elapsed).min(100);
            self.sleep_abortable(step)?;
            elapsed += step;
            let (busy, sig) = self.poll_ui_settle();
            if !busy && !prev_busy && sig == prev_sig {
                break;
            }
            prev_busy = busy;
            prev_sig = sig;
        }
        self.abort_switch.check()
    }

    fn effective_coordinate_space<'a>(&self, args: &'a Value) -> &'a str {
        if let Some(explicit) = opt_str(args, "coordinate_space") {
            return explicit;
        }
        if self.last_screenshot_frame.read().is_some() {
            "image"
        } else {
            "logical"
        }
    }

    fn lookup_element(&self, idx: usize) -> Result<AxElement> {
        let guard = self.last_snapshot.read();
        let snap = guard.as_ref().ok_or_else(|| {
            invalid_arg("no cached AX state; call 'state' before targeting by element_index")
        })?;
        snap.find_by_index(idx).cloned().ok_or_else(|| {
            AutomationError::NotFound(format!(
                "element_index {idx} not found in latest AX snapshot"
            ))
        })
    }

    fn map_coord(&self, x: f64, y: f64, space: &str) -> Result<(f64, f64)> {
        match space.to_ascii_lowercase().as_str() {
            "logical" => Ok((x, y)),
            "image" => self
                .last_screenshot_frame
                .read()
                .as_ref()
                .map(|f| f.map_image_point(x, y))
                .ok_or_else(|| invalid_arg("coordinate_space 'image' requires a prior screenshot")),
            other => Err(invalid_arg(format!("invalid coordinate_space '{other}'"))),
        }
    }

    fn resolve_coordinates(&self, args: &Value) -> Result<(f64, f64)> {
        if let Some(idx) = opt_u64(args, "element_index") {
            let el = self.lookup_element(idx as usize)?;
            let b = el.bounds.as_ref().ok_or_else(|| {
                invalid_arg(format!("element_index {idx} does not expose screen bounds"))
            })?;
            return Ok(b.center());
        }
        let space = self.effective_coordinate_space(args);
        match (
            args.get("x").and_then(Value::as_f64),
            args.get("y").and_then(Value::as_f64),
        ) {
            (Some(x), Some(y)) => self.map_coord(x, y, space),
            _ => Err(invalid_arg(
                "specify either 'element_index' or both 'x' and 'y'",
            )),
        }
    }
}
