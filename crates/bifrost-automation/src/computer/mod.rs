pub(crate) mod app_match;
mod approval_channel;
mod ax_scope;
#[cfg(test)]
pub(crate) mod coverage_tests;
pub(crate) mod helper_install;
#[cfg(any(target_os = "macos", test))]
mod helper_lifetime;
pub mod helper_protocol;
#[cfg(any(target_os = "macos", test))]
mod helper_recovery;
mod image_meta;
pub(crate) use image_meta::parse_region_value;
#[cfg(target_os = "macos")]
pub(crate) mod macos;
pub(crate) mod macos_capture;
#[cfg(target_os = "macos")]
pub mod macos_helper_app;
#[cfg(target_os = "macos")]
pub(crate) mod macos_objc;
#[cfg(target_os = "macos")]
mod macos_overlay;
#[cfg(any(target_os = "macos", test))]
pub(crate) mod macos_privacy;
#[cfg(target_os = "macos")]
pub(crate) mod macos_sck;
#[cfg(target_os = "macos")]
pub(crate) mod macos_window;
mod service_ops;
mod session;
#[cfg(any(not(target_os = "macos"), test))]
mod stub;
#[cfg(test)]
mod test_backend;
mod window_ops;
#[cfg(any(target_os = "macos", test))]
mod window_target;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::RwLock;
use serde_json::{json, Value};
use tracing::{debug, info};

pub use helper_protocol::{
    CuaHelperClient, CuaHelperEndpoint, CuaHelperStatus, CuaHelperUpgradeAction,
    HelperCaptureRequest, CUA_HELPER_LEGACY_PROTOCOL_VERSION, CUA_HELPER_PROTOCOL_VERSION,
};

pub use macos_capture::{
    compute_redaction_rects, compute_sck_target_pixel_size, find_unexcluded_blocked_window_ids,
    format_capture_method, is_helper_capture_fallback_allowed, merge_blocked_apps,
    read_image_dimensions, resolve_app_primary_window, scan_installed_apps_in,
    union_display_bounds, AppSummary, AxQueryOptions, CaptureRegion, DisplayBounds, KeyAction,
    MouseButton, ScreenshotFormat, ScreenshotFrame, ScreenshotOutput, ScrollDirection, ScrollUnit,
    WindowSummary,
};
use macos_capture::{
    crop_screenshot_output, effective_screenshot_max_width, opt_bool, opt_f64, opt_str, opt_u64,
    parse_capture_region, parse_drag_points, parse_modifiers, req_idx, req_str,
};
use service_ops::compact_element_summary;

use crate::ax::{truncate_inline, AxElement, AxSnapshot};
use crate::config::{AutomationConfig, AutomationError, ComputerUseConfig, Result};
use crate::keymap::{parse_key_chord, KeyChord, Modifiers};
use crate::permissions::{probe_permissions, PermissionsReport};
use crate::policy::{
    computer_action_tier, enforce_app_policy, enforce_high_risk_shortcut, enforce_scope,
    AbortSwitch, ActionRateLimiter, ActionTier, AppApprovalStore, AutomationScope,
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
    /// Fast path listing only currently visible on-screen windows (skipping offscreen
    /// minimized-window AX enumeration). Defaults to `list_windows()`.
    fn list_on_screen_windows(&self) -> Result<Vec<WindowSummary>> {
        self.list_windows()
    }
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
    #[cfg(target_os = "macos")]
    fn ax_press_at(&self, _pid: i32, _x: f64, _y: f64) -> Result<bool> {
        Ok(false)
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
    #[allow(clippy::too_many_arguments)]
    fn screenshot_with_context(
        &self,
        window_id: Option<u64>,
        display_index: Option<usize>,
        all_displays: bool,
        format: ScreenshotFormat,
        max_width: u32,
        blocked_window_ids: &[u64],
        _blocked_apps: &[String],
    ) -> Result<ScreenshotOutput> {
        self.screenshot_with_format(
            window_id,
            display_index,
            all_displays,
            format,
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
    fn clipboard_get_with_options(&self, _include_rich: bool, _max_chars: usize) -> Result<Value> {
        self.clipboard_get()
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
    fn paste_rich_with_restore_status(
        &self,
        text: &str,
        html: Option<&str>,
        markdown: Option<&str>,
    ) -> Result<bool> {
        self.paste_rich(text, html, markdown)?;
        Ok(true)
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
pub(crate) struct Target<'a> {
    pub(crate) app: Option<&'a str>,
    pub(crate) bundle: Option<&'a str>,
}

impl Target<'_> {
    fn is_omitted(self) -> bool {
        self.app.is_none() && self.bundle.is_none()
    }
}

const SCREENSHOT_FRAME_AUTO_TTL: Duration = Duration::from_secs(60);

thread_local! {
    /// Per-request on-screen window memoization slot.
    /// `None` means no active request scope; `Some(None)` means active scope not yet populated;
    /// `Some(Some(wins))` means populated for the current single request.
    static REQUEST_ON_SCREEN_WINDOWS: std::cell::RefCell<Option<Option<Vec<WindowSummary>>>> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) fn with_request_on_screen_windows_scope<T>(f: impl FnOnce() -> T) -> T {
    struct Reset(Option<Option<Vec<WindowSummary>>>);
    impl Drop for Reset {
        fn drop(&mut self) {
            REQUEST_ON_SCREEN_WINDOWS.with(|slot| {
                *slot.borrow_mut() = self.0.take();
            });
        }
    }
    let prev = REQUEST_ON_SCREEN_WINDOWS.with(|slot| slot.replace(Some(None)));
    let _guard = Reset(prev);
    f()
}

#[derive(Debug, Clone)]
pub(crate) struct CachedScreenshotFrame {
    pub(crate) frame: ScreenshotFrame,
    pub(crate) captured_at: std::time::Instant,
    pub(crate) session_id: Option<String>,
}

/// Desktop-mutating Control operations serialize after policy and approval checks so
/// concurrent workers never interleave keystrokes, clicks, drags, or clipboard writes,
/// while interactive approval waits, read-only queries, and emergency aborts never block.
pub(crate) fn requires_desktop_mutation_lock(op: &str) -> bool {
    computer_action_tier(op) == ActionTier::Control
        && !matches!(
            op,
            "abort" | "approve_app" | "deny_app" | "clear_app_approval" | "batch"
        )
}

pub struct ComputerService {
    #[cfg(any(target_os = "macos", test))]
    helper_owner: std::sync::OnceLock<std::fs::File>,
    #[cfg(target_os = "macos")]
    approval_stream: Option<std::net::TcpStream>,
    pub(crate) backend: Arc<dyn ComputerBackend>,
    pub(crate) abort_switch: AbortSwitch,
    last_snapshot: Arc<RwLock<Option<AxSnapshot>>>,
    last_snapshot_id: Arc<RwLock<Option<String>>>,
    scoped_snapshots: Arc<RwLock<ax_scope::ScopedAxStore<AxSnapshot>>>,
    scoped_snapshot_ids: Arc<RwLock<ax_scope::ScopedAxStore<String>>>,
    snapshot_baselines: Arc<RwLock<std::collections::HashMap<String, AxSnapshot>>>,
    snapshot_seq: Arc<std::sync::atomic::AtomicU64>,
    last_screenshot_frame: Arc<RwLock<Option<CachedScreenshotFrame>>>,
    rate_limiter: Arc<ActionRateLimiter>,
    pub(crate) desktop_mutation_lock: Arc<parking_lot::Mutex<()>>,
    #[cfg(any(target_os = "macos", test))]
    cursors: Arc<parking_lot::Mutex<session::BackgroundCursors>>,
    pub(crate) approvals: AppApprovalStore,
    pub(crate) data_dir: Option<PathBuf>,
    pub(crate) rate_limit_dir: Option<PathBuf>,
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
            #[cfg(target_os = "macos")]
            approval_stream: None,
            backend,
            abort_switch,
            last_snapshot: Arc::default(),
            last_snapshot_id: Arc::default(),
            scoped_snapshots: Arc::default(),
            scoped_snapshot_ids: Arc::default(),
            snapshot_baselines: Arc::default(),
            snapshot_seq: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            last_screenshot_frame: Arc::default(),
            rate_limiter: Arc::default(),
            desktop_mutation_lock: Arc::default(),
            #[cfg(any(target_os = "macos", test))]
            cursors: Arc::default(),
            approvals,
            #[cfg(any(target_os = "macos", test))]
            helper_owner: Default::default(),
            data_dir: None,
            rate_limit_dir: None,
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

    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn retain_helper(&self) {
        if let Some(dir) = self
            .data_dir
            .as_deref()
            .filter(|_| self.helper_owner.get().is_none())
        {
            match helper_lifetime::acquire(dir) {
                Ok(lease) => {
                    let _ = self.helper_owner.set(lease);
                }
                Err(err) => tracing::warn!(%err, "Cannot retain the CUA helper"),
            }
        }
    }

    pub fn with_rate_limit_dir(mut self, dir: PathBuf) -> Self {
        self.rate_limit_dir = Some(dir);
        self
    }

    pub(crate) fn effective_rate_limit_dir(&self) -> Option<&Path> {
        self.rate_limit_dir.as_deref().or(self.data_dir.as_deref())
    }

    pub fn with_data_dir(mut self, data_dir: PathBuf) -> Self {
        #[cfg(any(target_os = "macos", test))]
        self.helper_owner.take();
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
        #[cfg(any(target_os = "macos", test))]
        self.cursors.lock().clear();
    }

    pub fn has_persistent_state(&self) -> bool {
        self.last_snapshot.read().is_some()
            || self.last_screenshot_frame.read().is_some()
            || self.abort_switch.is_aborted()
    }

    pub fn clear_session_screenshot_frame(&self, session_id: &str) {
        let mut guard = self.last_screenshot_frame.write();
        if guard.as_ref().and_then(|c| c.session_id.as_deref()) == Some(session_id) {
            *guard = None;
        }
    }

    pub fn permissions_report(&self) -> PermissionsReport {
        self.data_dir
            .as_deref()
            .map(crate::permissions::permissions_for_data_dir)
            .unwrap_or_else(probe_permissions)
    }

    pub fn execute_command(
        &self,
        op: &str,
        args: &Value,
        scope: AutomationScope,
        config: &AutomationConfig,
    ) -> Result<Value> {
        let normalized = normalize_computer_args(op, args);
        let ax_scope = ax_scope::AxScopeContext::from_args(&normalized);
        ax_scope::with_ax_scope(ax_scope, || {
            with_request_on_screen_windows_scope(|| {
                self.execute_command_scoped(op, &normalized, scope, config)
            })
        })
    }

    fn execute_command_scoped(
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
                self.reset_abort();
            } else {
                self.trigger_abort(opt_str(args, "reason").unwrap_or("aborted by command"));
            }
            return Ok(serde_json::to_value(self.abort_status())?);
        }
        if op == "status" {
            return self.exec_status(args, cfg);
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
        if tier == ActionTier::Control && self.backend.is_screen_locked() {
            return Err(AutomationError::PermissionDenied(
                "macOS screen is locked; unlock device before Computer Use".into(),
            ));
        }
        #[cfg(all(target_os = "macos", not(test)))]
        if let Some(dir) = self.data_dir.as_deref() {
            return helper_protocol::execute_on_helper(dir, op, args, config, self);
        }
        // Complete any untargeted point approval BEFORE acquiring desktop_mutation_lock so
        // a 60s interactive approval wait never stalls other workers targeting approved apps.
        if requires_desktop_mutation_lock(op) {
            self.enforce_pre_lock_point_policy(op, args, cfg, target)?;
        }
        let _desktop_mutation_guard =
            requires_desktop_mutation_lock(op).then(|| self.desktop_mutation_lock.lock());
        self.abort_switch.check()?;
        #[cfg(target_os = "macos")]
        let _mouse_takeover_guard = {
            macos_objc::sync_mouse_takeover_policy(cfg.abort_on_mouse_takeover);
            if tier == ActionTier::Control {
                let is_bg = window_target::destination().is_some();
                if cfg.abort_on_mouse_takeover && !is_bg {
                    macos_objc::arm_foreground_mouse_takeover_window(15_000);
                }
                Some(macos_objc::ForegroundMouseTakeoverGuard::enter(
                    cfg.abort_on_mouse_takeover,
                    is_bg,
                ))
            } else {
                None
            }
        };
        if tier == ActionTier::Control {
            self.rate_limiter.check_and_record_for(
                "computer_use",
                cfg.max_actions_per_minute,
                self.effective_rate_limit_dir(),
            )?;
            if cfg.enable_escape_abort {
                self.backend.ensure_escape_listener(&self.abort_switch);
            }
            self.abort_switch.mark_takeover_active(15_000);
            self.backend.on_takeover_start(&self.abort_switch);
        }

        debug!(op = %op, target_app = ?target.app, "executing computer use operation");
        if args.get("element_index").is_some_and(|v| !v.is_null()) {
            self.validate_snapshot_id(args)?;
        }
        match op {
            "apps" => self.exec_apps(args),
            "windows" => self.exec_windows(target.app),
            "activate" => {
                let app = req_str(args, "app", "activate")?;
                self.backend.activate_app(app)?;
                self.settle_after_control(args, cfg)?;
                let mut out = json!({ "activated": app });
                if let Some(fm) = self.frontmost_app_summary() {
                    out["frontmost_app"] = fm;
                }
                Ok(out)
            }
            "launch_app" => {
                let app = req_str(args, "app", "launch_app")?.trim();
                if app.is_empty() {
                    return Err(invalid_arg("launch_app requires non-empty 'app'"));
                }
                let already_running = self.backend.list_apps().ok().is_some_and(|apps| {
                    let needle = app.to_ascii_lowercase();
                    apps.iter().any(|a| {
                        a.name.eq_ignore_ascii_case(&needle) || a.id.eq_ignore_ascii_case(&needle)
                    })
                });
                self.backend.activate_app(app)?;
                self.settle_after_control(args, cfg)?;
                let mut out = json!({ "launched": app, "already_running": already_running });
                if let Some(fm) = self.frontmost_app_summary() {
                    out["frontmost_app"] = fm;
                }
                Ok(out)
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
                self.activate_opt(target.app)?;
                self.backend.type_text(text)?;
                self.settle_after_control(args, cfg)?;
                let mut out = json!({
                    "typed_chars": text.chars().count(),
                    "text_preview": truncate_inline(text, 80),
                });
                if let Some(fm) = self.frontmost_app_summary() {
                    out["frontmost_app"] = fm;
                }
                Ok(out)
            }
            "press_key" | "key_down" | "key_up" => self.exec_key(op, args, cfg, target.app),
            "scroll" => self.exec_scroll(args, cfg, target),
            "drag" => self.exec_drag(args, cfg, target),
            "drag_start" | "drag_move" | "drag_end" => self.exec_drag_stage(op, args, cfg, target),
            "clipboard_get" => {
                let include_rich = opt_bool(args, "include_rich").unwrap_or(false);
                let max_chars = opt_u64(args, "max_chars")
                    .map(|v| (v as usize).clamp(100, 100_000))
                    .unwrap_or(8_000);
                self.backend
                    .clipboard_get_with_options(include_rich, max_chars)
            }
            "clipboard_set" => self.exec_clipboard_set(args),
            "paste" => {
                let text = req_str(args, "text", "paste")?;
                let (html, md) = (opt_str(args, "html"), opt_str(args, "markdown"));
                self.activate_opt(target.app)?;
                let restored = self
                    .backend
                    .paste_rich_with_restore_status(text, html, md)?;
                self.settle_after_control(args, cfg)?;
                let mut out = json!({
                    "pasted_chars": text.chars().count(),
                    "has_html": html.is_some(),
                    "has_markdown": md.is_some(),
                });
                if !restored {
                    out["clipboard_restored"] = json!(false);
                }
                if let Some(fm) = self.frontmost_app_summary() {
                    out["frontmost_app"] = fm;
                }
                Ok(out)
            }
            other => Err(invalid_arg(format!(
                "unknown computer_use command '{other}'"
            ))),
        }
    }

    fn exec_click(&self, args: &Value, cfg: &ComputerUseConfig, t: Target<'_>) -> Result<Value> {
        let btn = match opt_str(args, "button")
            .unwrap_or("left")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "left" | "l" => MouseButton::Left,
            "right" | "r" => MouseButton::Right,
            "middle" | "m" => MouseButton::Middle,
            other => {
                return Err(invalid_arg(format!(
                    "invalid mouse button '{other}' (expected 'left', 'right', or 'middle')"
                )));
            }
        };
        let count = opt_u64(args, "click_count").unwrap_or(1).clamp(1, 3) as u32;
        let modifiers = parse_modifiers(args.get("modifiers"))?;
        let duration_ms = opt_u64(args, "duration_ms").unwrap_or(0).min(5_000);
        let has_xy = args.get("x").is_some_and(|v| !v.is_null())
            || args.get("y").is_some_and(|v| !v.is_null());
        let mut fallback_from: Option<&'static str> = None;
        let mut target_summary: Option<Value> = None;
        if let Some(idx) = opt_u64(args, "element_index").map(|v| v as usize) {
            if !has_xy
                && btn == MouseButton::Left
                && count == 1
                && duration_ms == 0
                && modifiers == Modifiers::default()
                && opt_bool(args, "prefer_ax").unwrap_or(true)
            {
                let el = self.prepare_element(idx, args, cfg, t)?;
                let summary = compact_element_summary(&el);
                if self.backend.ax_press(idx)? {
                    self.settle_after_control(args, cfg)?;
                    info!(
                        element_index = idx,
                        "computer click dispatched via ax_press"
                    );
                    return Ok(json!({
                        "clicked": {
                            "element_index": idx,
                            "target": summary,
                            "method": "ax_press"
                        }
                    }));
                }
                fallback_from = Some("ax_press");
                target_summary = Some(summary);
            } else {
                let el = self.lookup_element(idx)?;
                target_summary = Some(compact_element_summary(&el));
            }
        }
        let coord_space = if args.get("element_index").is_some_and(|v| !v.is_null()) {
            "logical"
        } else {
            self.effective_coordinate_space(args)
        };
        let (x, y) = self.resolve_coordinates(args)?;
        if t.is_omitted() {
            self.enforce_point_policy(args, cfg, x, y)?;
        }
        #[cfg(target_os = "macos")]
        if let Some(pid) = window_target::destination() {
            if fallback_from.is_none()
                && modifiers == Modifiers::default()
                && self.backend.ax_press_at(pid, x, y)?
            {
                self.notify_cursor_click(x, y, btn);
                self.settle_after_control(args, cfg)?;
                return Ok(
                    json!({"clicked":{"x":x, "y":y, "method":"ax_press", "coordinate_space":coord_space}}),
                );
            }
            fallback_from = Some("ax_press");
        }
        // An unsupported AX control needs a real click. Activate only at this boundary.
        let click = || {
            self.activate_opt(t.app)?;
            self.notify_cursor_click(x, y, btn);
            self.backend
                .click_with_options(x, y, btn, count, modifiers, duration_ms)
        };
        #[cfg(target_os = "macos")]
        window_target::with_destination(None, click)?;
        #[cfg(not(target_os = "macos"))]
        click()?;
        self.settle_after_control(args, cfg)?;
        info!(x, y, ?btn, count, duration_ms, "computer click dispatched");
        let mut clicked = json!({
            "x": x,
            "y": y,
            "button": btn,
            "click_count": count,
            "duration_ms": duration_ms,
            "method": "coordinate",
            "coordinate_space": coord_space,
        });
        if let Some(summary) = target_summary {
            clicked["target"] = summary;
        }
        if let Some(from) = fallback_from {
            clicked["fallback_from"] = json!(from);
        }
        Ok(json!({ "clicked": clicked }))
    }

    fn exec_mouse_move(
        &self,
        args: &Value,
        cfg: &ComputerUseConfig,
        t: Target<'_>,
    ) -> Result<Value> {
        let is_relative = opt_bool(args, "relative").unwrap_or(false);
        let coord_space = if is_relative || args.get("element_index").is_some_and(|v| !v.is_null())
        {
            "logical"
        } else {
            self.effective_coordinate_space(args)
        };
        // Process-directed events never move the user's physical pointer.
        // Serialize the read/post/update only for native background moves.
        #[cfg(any(target_os = "macos", test))]
        let cursor = window_target::destination()
            .zip(opt_u64(args, "window_id"))
            .map(|key| (key, self.cursors.lock()));
        let (x, y) = if is_relative {
            let (dx, dy) = (opt_f64(args, "dx"), opt_f64(args, "dy"));
            if dx.is_none() && dy.is_none() {
                return Err(AutomationError::InvalidArgument(
                    "relative mouse_move requires 'dx' and/or 'dy'".into(),
                ));
            }
            #[cfg(any(target_os = "macos", test))]
            let last = cursor.as_ref().and_then(|(key, positions)| {
                positions.get(key).copied().map(window_target::to_screen)
            });
            #[cfg(not(any(target_os = "macos", test)))]
            let last: Option<(f64, f64)> = None;
            let (cx, cy) = match last {
                Some(point) => point,
                None => self.backend.cursor_position()?,
            };
            (cx + dx.unwrap_or(0.0), cy + dy.unwrap_or(0.0))
        } else {
            self.resolve_coordinates(args)?
        };
        if t.is_omitted() {
            self.enforce_point_policy(args, cfg, x, y)?;
        }
        self.activate_opt(t.app)?;
        self.notify_cursor_move(x, y);
        self.backend.mouse_move(x, y)?;
        #[cfg(any(target_os = "macos", test))]
        if let Some((key, mut positions)) = cursor {
            positions.insert(key, window_target::to_local((x, y)));
        }
        if opt_bool(args, "settle") == Some(true) || opt_u64(args, "settle_ms").is_some() {
            self.settle_after_control(args, cfg)?;
        }
        Ok(json!({
            "moved": { "x": x, "y": y, "relative": is_relative, "coordinate_space": coord_space }
        }))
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
        let summary = compact_element_summary(&el);
        let (method, fallback_from) = if self.backend.ax_set_value(idx, val)? {
            ("ax_set_value", None)
        } else {
            let b = el.bounds.as_ref().ok_or_else(|| {
                AutomationError::InvalidArgument(format!(
                    "element_index {idx} has no bounds for set_value fallback"
                ))
            })?;
            let (cx, cy) = b.center();
            let replace = || {
                self.backend.click(cx, cy, MouseButton::Left, 1)?;
                self.backend.press_key(&parse_key_chord("Super+a")?)?;
                self.backend.paste(val)
            };
            #[cfg(target_os = "macos")]
            if window_target::destination().is_some() {
                window_target::with_destination(None, || {
                    self.activate_opt(t.app)?;
                    replace()
                })?;
            } else {
                replace()?;
            }
            #[cfg(not(target_os = "macos"))]
            replace()?;
            ("click_paste_fallback", Some("ax_set_value"))
        };
        self.settle_after_control(args, cfg)?;
        let mut inner = json!({
            "element_index": idx,
            "target": summary,
            "method": method,
            "chars": val.chars().count(),
            "value_preview": truncate_inline(val, 80),
        });
        if let Some(from) = fallback_from {
            inner["fallback_from"] = json!(from);
        }
        Ok(json!({ "set_value": inner }))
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
        let el = self.prepare_element(idx, args, cfg, t)?;
        if !self.backend.ax_perform_action(idx, action)? {
            return Err(AutomationError::ComputerUse(format!(
                "AX action '{action}' failed on element_index {idx}"
            )));
        }
        self.settle_after_control(args, cfg)?;
        Ok(json!({
            "performed": {
                "element_index": idx,
                "target": compact_element_summary(&el),
                "action": action
            }
        }))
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
        let el = self.prepare_element(idx, args, cfg, t)?;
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
        Ok(json!({
            "selected_text": {
                "element_index": idx,
                "target": compact_element_summary(&el),
                "text": text,
                "start": start,
                "length": length,
                "selection_type": selection_type.unwrap_or("select")
            }
        }))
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
        self.activate_opt(app)?;
        self.backend
            .press_key_with_options(&chord, duration_ms, action)?;
        if op == "press_key" {
            self.settle_after_control(args, cfg)?;
        }
        let mut out = json!({ "pressed": key, "action": action, "duration_ms": duration_ms });
        if let Some(fm) = self.frontmost_app_summary() {
            out["frontmost_app"] = fm;
        }
        Ok(out)
    }

    fn exec_scroll(&self, args: &Value, cfg: &ComputerUseConfig, t: Target<'_>) -> Result<Value> {
        let dir = match opt_str(args, "direction")
            .unwrap_or("down")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "up" | "u" => ScrollDirection::Up,
            "down" | "d" => ScrollDirection::Down,
            "left" | "l" => ScrollDirection::Left,
            "right" | "r" => ScrollDirection::Right,
            other => {
                return Err(invalid_arg(format!(
                    "invalid scroll direction '{other}' (expected 'up', 'down', 'left', or 'right')"
                )));
            }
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
        #[cfg(any(target_os = "macos", test))]
        let target = window_target::destination().zip(opt_u64(args, "window_id"));
        let coords = if args.get("element_index").is_some_and(|v| !v.is_null())
            || args.get("x").is_some_and(|v| !v.is_null())
            || args.get("y").is_some_and(|v| !v.is_null())
        {
            let pt = self.resolve_coordinates(args)?;
            if t.is_omitted() {
                self.enforce_point_policy(args, cfg, pt.0, pt.1)?;
            }
            Some(pt)
        } else {
            #[cfg(any(target_os = "macos", test))]
            {
                target
                    .and_then(|key| self.cursors.lock().get(&key).copied())
                    .map(window_target::to_screen)
            }
            #[cfg(not(any(target_os = "macos", test)))]
            {
                None
            }
        };
        self.activate_opt(t.app)?;
        self.backend.scroll_with_unit(
            coords.map(|c| c.0),
            coords.map(|c| c.1),
            dir,
            amount,
            unit,
        )?;
        #[cfg(any(target_os = "macos", test))]
        if let (Some(key), Some(point)) = (target, coords) {
            self.cursors
                .lock()
                .insert(key, window_target::to_local(point));
        }
        self.settle_after_control(args, cfg)?;
        let used_space = self.effective_coordinate_space(args);
        let mut scrolled = json!({
            "direction": dir,
            "amount": amount,
            "unit": unit,
            "coordinate_space": used_space,
        });
        if let Some((px, py)) = coords {
            scrolled["x"] = json!(px);
            scrolled["y"] = json!(py);
        }
        Ok(json!({ "scrolled": scrolled }))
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
        self.activate_opt(t.app)?;
        let (first, last) = (pts[0], pts[pts.len() - 1]);
        self.notify_cursor_drag(first.0, first.1);
        self.backend
            .drag_with_options(&pts, duration_ms, steps, mods, &self.abort_switch)?;
        self.notify_cursor_move(last.0, last.1);
        self.settle_after_control(args, cfg)?;
        Ok(json!({
            "dragged": {
                "from": [first.0, first.1],
                "to": [last.0, last.1],
                "waypoints": pts.len(),
                "steps": steps,
                "duration_ms": duration_ms,
                "coordinate_space": space
            }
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
                self.activate_opt(t.app)?;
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

    fn activate_opt(&self, app: Option<&str>) -> Result<()> {
        #[cfg(target_os = "macos")]
        if window_target::destination().is_some() {
            return Ok(());
        }
        if let Some(a) = app.map(str::trim).filter(|s| !s.is_empty()) {
            self.backend.activate_app(a)?;
        }
        Ok(())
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
        self.activate_opt(t.app)?;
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
        #[cfg(target_os = "macos")]
        if let Some(stream) = &self.approval_stream {
            let decision = self.approvals.check(cfg, app, bundle);
            if decision.is_err() && !self.approvals.snapshot().pending.is_empty() {
                approval_channel::ask_host(stream, app, bundle, wait_ms)?;
                self.abort_switch.check()?;
                if let Some(key) = bundle.or(app) {
                    self.approvals.approve(key);
                }
                return Ok(());
            }
            return decision;
        }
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
            enforce_app_policy(cfg, t.app, t.bundle)?;
            let resolved = window_ops::resolve_target_policy_identities(self.backend.as_ref(), t);
            let mut any_resolved_approved = false;
            for (resolved_app, resolved_bundle) in &resolved {
                let effective_app = resolved_app.as_deref().or(t.app);
                let effective_bundle = resolved_bundle.as_deref().or(t.bundle);
                enforce_app_policy(cfg, effective_app, effective_bundle)?;
                if self.approvals.is_denied(effective_app, effective_bundle) {
                    return Err(AutomationError::PolicyDenied(format!(
                        "target app '{}' was explicitly denied by local approval policy",
                        effective_app.or(effective_bundle).unwrap_or("unknown")
                    )));
                }
                if self.approvals.is_approved(effective_app, effective_bundle) {
                    any_resolved_approved = true;
                }
            }
            if cfg.block_private_browser_windows {
                self.enforce_target_window_privacy(op, args, cfg, t)?;
            }
            if any_resolved_approved && !self.approvals.is_denied(t.app, t.bundle) {
                return Ok(());
            }
            return self.enforce_app_and_approval(cfg, t.app, t.bundle, wait_ms);
        }
        if matches!(op, "apps" | "windows") {
            return enforce_app_policy(cfg, None, None);
        }
        if let Some(w) = self.find_scoped_window(op, args) {
            crate::policy::enforce_window_privacy_policy_with_hint(
                cfg,
                Some(&w.app),
                w.bundle_id.as_deref(),
                Some(&w.title),
                w.is_private_browser,
            )?;
            return self.enforce_app_and_approval(
                cfg,
                Some(&w.app),
                w.bundle_id.as_deref(),
                wait_ms,
            );
        }
        if computer_action_tier(op) == ActionTier::Control || matches!(op, "state" | "screenshot") {
            if let Some(fm) = self.backend.frontmost_app()? {
                if cfg.block_private_browser_windows {
                    if let Ok(windows) = self.backend.list_windows() {
                        if let Some(w) = windows
                            .iter()
                            .find(|w| w.minimized != Some(true) && w.pid == fm.pid)
                        {
                            crate::policy::enforce_window_privacy_policy_with_hint(
                                cfg,
                                Some(&w.app),
                                w.bundle_id.as_deref(),
                                Some(&w.title),
                                w.is_private_browser,
                            )?;
                        }
                    }
                }
                return self.enforce_app_and_approval(cfg, Some(&fm.name), Some(&fm.id), wait_ms);
            }
        }
        enforce_app_policy(cfg, None, None)
    }

    fn enforce_target_window_privacy(
        &self,
        op: &str,
        args: &Value,
        cfg: &ComputerUseConfig,
        t: Target<'_>,
    ) -> Result<()> {
        if matches!(op, "apps" | "windows") {
            return Ok(());
        }
        let Ok(windows) = self.backend.list_windows() else {
            return Ok(());
        };
        if let Some(wid) = opt_u64(args, "window_id") {
            if let Some(w) = windows.iter().find(|w| w.id == wid) {
                return crate::policy::enforce_window_privacy_policy_with_hint(
                    cfg,
                    Some(&w.app),
                    w.bundle_id.as_deref(),
                    Some(&w.title),
                    w.is_private_browser,
                );
            }
        }
        if let Some(w) = resolve_app_primary_window(&windows, t.app, t.bundle) {
            crate::policy::enforce_window_privacy_policy_with_hint(
                cfg,
                Some(&w.app),
                w.bundle_id.as_deref(),
                Some(&w.title),
                w.is_private_browser,
            )?;
        }
        Ok(())
    }

    fn find_scoped_window(&self, op: &str, args: &Value) -> Option<WindowSummary> {
        let windows = self.backend.list_windows().ok()?;
        if matches!(op, "screenshot" | "window_manage" | "state") {
            if let Some(wid) = opt_u64(args, "window_id") {
                return windows.into_iter().find(|w| w.id == wid);
            }
        }
        if let Some(pid) = opt_u64(args, "pid").map(|v| v as u32) {
            if let Some(w) = windows.into_iter().find(|w| w.pid == pid) {
                return Some(w);
            }
            if let Ok(apps) = self.backend.list_apps() {
                if let Some(a) = apps.into_iter().find(|a| a.pid == pid) {
                    #[cfg(target_os = "macos")]
                    let is_private_browser =
                        (crate::policy::is_browser_app(Some(&a.name), Some(&a.id))
                            && macos_privacy::is_private_browser_pid(a.pid))
                        .then_some(true);
                    #[cfg(not(target_os = "macos"))]
                    let is_private_browser = None;
                    return Some(WindowSummary {
                        id: 0,
                        app: a.name,
                        bundle_id: Some(a.id),
                        pid: a.pid,
                        title: String::new(),
                        x: 0.0,
                        y: 0.0,
                        width: 0.0,
                        height: 0.0,
                        minimized: None,
                        is_private_browser,
                    });
                }
            }
        }
        None
    }

    fn enforce_pre_lock_point_policy(
        &self,
        op: &str,
        args: &Value,
        cfg: &ComputerUseConfig,
        t: Target<'_>,
    ) -> Result<()> {
        if !t.is_omitted() {
            return Ok(());
        }
        if op == "drag" {
            let space = self.effective_coordinate_space(args);
            if let Ok(raw_pts) = parse_drag_points(args) {
                for (rx, ry) in raw_pts {
                    if let Ok((px, py)) = self.map_coord(rx, ry, space) {
                        self.enforce_point_policy(args, cfg, px, py)?;
                    }
                }
            }
            return Ok(());
        }
        if matches!(
            op,
            "click"
                | "mouse_move"
                | "hover"
                | "scroll"
                | "drag_start"
                | "drag_move"
                | "drag_end"
                | "set_value"
                | "perform_action"
                | "perform_secondary_action"
                | "select_text"
        ) {
            if let Ok((x, y)) = self.resolve_coordinates(args) {
                self.enforce_point_policy(args, cfg, x, y)?;
            }
        }
        Ok(())
    }

    pub(crate) fn request_on_screen_windows(&self) -> Result<Vec<WindowSummary>> {
        if let Some(cached) =
            REQUEST_ON_SCREEN_WINDOWS.with(|slot| slot.borrow().as_ref().and_then(|o| o.clone()))
        {
            return Ok(cached);
        }
        let wins = self.backend.list_on_screen_windows()?;
        REQUEST_ON_SCREEN_WINDOWS.with(|slot| {
            if let Some(inner) = slot.borrow_mut().as_mut() {
                *inner = Some(wins.clone());
            }
        });
        Ok(wins)
    }

    fn enforce_point_policy(
        &self,
        args: &Value,
        cfg: &ComputerUseConfig,
        x: f64,
        y: f64,
    ) -> Result<()> {
        let wait_ms = Self::approval_wait_ms(args, cfg);
        let windows = self.request_on_screen_windows()?;
        if let Some(w) = windows.iter().find(|w| {
            w.minimized != Some(true)
                && x >= w.x
                && x <= w.x + w.width
                && y >= w.y
                && y <= w.y + w.height
        }) {
            crate::policy::enforce_window_privacy_policy_with_hint(
                cfg,
                Some(&w.app),
                w.bundle_id.as_deref(),
                Some(&w.title),
                w.is_private_browser,
            )?;
            self.enforce_app_and_approval(cfg, Some(&w.app), w.bundle_id.as_deref(), wait_ms)?;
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
        let region = parse_capture_region(args)?;
        let requested_max_width = opt_u64(args, "max_width").map(|v| v.min(u32::MAX as u64) as u32);
        let max_width = effective_screenshot_max_width(
            requested_max_width,
            cfg.max_screenshot_width,
            all_displays,
        );
        // Apply the output budget only once, after cropping the redacted native frame.
        let capture_width = if region.is_some() { 0 } else { max_width };
        let capture_format = if region.is_some() {
            ScreenshotFormat::Png
        } else {
            format
        };
        let app_target = opt_str(args, "app")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let bundle_target = opt_str(args, "bundle_id")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let wait_ms = Self::approval_wait_ms(args, cfg);
        let windows = self.backend.list_windows()?;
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
        #[cfg(target_os = "macos")]
        let helper_shot = if let Some(dir) = self.data_dir.as_deref() {
            if !macos_capture::is_running_in_cua_helper() {
                let helper_req = HelperCaptureRequest {
                    window_id: wid,
                    app: app_target.map(str::to_string),
                    bundle_id: bundle_target.map(str::to_string),
                    display_index,
                    all_displays,
                    format: capture_format,
                    max_width: Some(capture_width),
                    blocked_window_ids: blocked.clone(),
                    blocked_apps: cfg.blocked_apps.clone(),
                    strict_app_window,
                };
                match helper_protocol::try_capture_screenshot_via_helper(dir, &helper_req) {
                    Some(res) => Some(res?),
                    None => None,
                }
            } else {
                None
            }
        } else {
            None
        };
        #[cfg(not(target_os = "macos"))]
        let helper_shot: Option<ScreenshotOutput> = None;

        let mut shot = match helper_shot {
            Some(s) => s,
            None => self.backend.screenshot_with_context(
                wid,
                display_index,
                all_displays,
                capture_format,
                capture_width,
                &blocked,
                &cfg.blocked_apps,
            )?,
        };
        if shot.window_id.is_none() {
            shot.window_id = wid;
        }
        if shot.app.is_none() {
            shot.app = resolved_window.map(|w| w.app.clone());
        }
        shot.max_width = Some(max_width);
        shot.viewport_width = shot.logical_width;
        shot.viewport_height = shot.logical_height;
        if let Some(reg) = region {
            shot = crop_screenshot_output(shot, reg, format, max_width)?;
        }
        if shot.image_width.is_none() {
            shot.image_width = shot.width;
        }
        if shot.image_height.is_none() {
            shot.image_height = shot.height;
        }
        if let Some(frame) = ScreenshotFrame::from_output(&shot) {
            let session_id = opt_str(args, "_session_id")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            *self.last_screenshot_frame.write() = Some(CachedScreenshotFrame {
                frame,
                captured_at: std::time::Instant::now(),
                session_id,
            });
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
            .list_on_screen_windows()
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
        let deadline = std::time::Instant::now() + Duration::from_millis(max_ms);
        let initial = max_ms.min(50);
        self.sleep_abortable(initial)?;
        let (mut prev_busy, mut prev_sig) = self.poll_ui_settle();
        loop {
            let now = std::time::Instant::now();
            if now >= deadline {
                break;
            }
            let remaining_ms = deadline.saturating_duration_since(now).as_millis() as u64;
            if remaining_ms == 0 {
                break;
            }
            let step = remaining_ms.min(50);
            self.sleep_abortable(step)?;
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
        // Only auto-map against a cached screenshot frame when the caller belongs to an
        // explicit session (e.g. a REPL `_session_id`). Standalone anonymous CLI invocations
        // without `_session_id` stay in `"logical"` space unless `--coordinate-space image`
        // is requested explicitly, preventing cross-command coordinate contamination within TTL.
        let Some(req_session) = opt_str(args, "_session_id")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return "logical";
        };
        let guard = self.last_screenshot_frame.read();
        if let Some(cached) = guard.as_ref() {
            if cached.session_id.as_deref() == Some(req_session)
                && cached.captured_at.elapsed() <= SCREENSHOT_FRAME_AUTO_TTL
            {
                return "image";
            }
        }
        "logical"
    }

    pub(super) fn next_snapshot_id(&self) -> String {
        let seq = self
            .snapshot_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        format!("cs_{seq}")
    }

    pub(super) fn validate_snapshot_id(&self, args: &Value) -> Result<()> {
        let Some(expected) = opt_str(args, "snapshot_id")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(());
        };
        let scope = ax_scope::current_ax_scope();
        let current = {
            let scoped = self.scoped_snapshot_ids.read();
            scoped.get(&scope).cloned()
        }
        .or_else(|| {
            if scope.is_unscoped() {
                self.last_snapshot_id.read().clone()
            } else {
                None
            }
        });
        if current.as_deref() != Some(expected) {
            return Err(AutomationError::coded(
                "STALE_SNAPSHOT",
                "conflict",
                format!(
                    "stale snapshot_id '{expected}' (current: '{}'); AX element indices may have shifted",
                    current.as_deref().unwrap_or("none")
                ),
                "Call `state` to refresh the accessibility tree and retry with the new snapshot_id and element_index.",
                true,
                Some(json!({
                    "expected_snapshot_id": expected,
                    "current_snapshot_id": current,
                })),
            ));
        }
        Ok(())
    }

    fn lookup_element(&self, idx: usize) -> Result<AxElement> {
        let scope = ax_scope::current_ax_scope();
        {
            let scoped = self.scoped_snapshots.read();
            if let Some(snap) = scoped.get(&scope) {
                return snap.find_by_index(idx).cloned().ok_or_else(|| {
                    AutomationError::NotFound(format!(
                        "element_index {idx} not found in scoped AX snapshot"
                    ))
                });
            }
        }
        if !scope.is_unscoped() {
            return Err(invalid_arg(
                "no cached AX state for the requested session/app; call 'state' for that target before targeting by element_index",
            ));
        }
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
                .map(|c| c.frame.map_image_point(x, y))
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

/// Normalizes structured locator objects (`target`, `from`, `to`) into flat canonical keys
/// while preserving all existing flat parameters for full backward compatibility.
pub(crate) fn normalize_computer_args(op: &str, args: &Value) -> Value {
    let Some(obj) = args.as_object() else {
        return args.clone();
    };
    let has_target = obj.get("target").is_some_and(Value::is_object);
    let has_from_to = op == "drag"
        && (obj.get("from").is_some_and(Value::is_object)
            || obj.get("to").is_some_and(Value::is_object));
    if !has_target && !has_from_to {
        return args.clone();
    }
    let mut out = obj.clone();
    if let Some(target_obj) = out.remove("target").and_then(|v| match v {
        Value::Object(m) => Some(m),
        _ => None,
    }) {
        if !out.contains_key("element_index") {
            if let Some(idx) = target_obj
                .get("element_index")
                .or_else(|| target_obj.get("index"))
            {
                out.insert("element_index".to_string(), idx.clone());
            }
        }
        if !out.contains_key("x") {
            if let Some(x) = target_obj.get("x") {
                out.insert("x".to_string(), x.clone());
            }
        }
        if !out.contains_key("y") {
            if let Some(y) = target_obj.get("y") {
                out.insert("y".to_string(), y.clone());
            }
        }
        if !out.contains_key("coordinate_space") {
            if let Some(cs) = target_obj
                .get("coordinate_space")
                .or_else(|| target_obj.get("space"))
            {
                out.insert("coordinate_space".to_string(), cs.clone());
            }
        }
        if !out.contains_key("snapshot_id") {
            if let Some(sid) = target_obj.get("snapshot_id") {
                out.insert("snapshot_id".to_string(), sid.clone());
            }
        }
    }
    if op == "drag" {
        for (key, prefix) in [("from", "from_"), ("to", "to_")] {
            if let Some(loc) = out.remove(key).and_then(|v| match v {
                Value::Object(m) => Some(m),
                _ => None,
            }) {
                if !out.contains_key(&format!("{prefix}x")) {
                    if let Some(x) = loc.get("x") {
                        out.insert(format!("{prefix}x"), x.clone());
                    }
                }
                if !out.contains_key(&format!("{prefix}y")) {
                    if let Some(y) = loc.get("y") {
                        out.insert(format!("{prefix}y"), y.clone());
                    }
                }
                if !out.contains_key("coordinate_space") {
                    if let Some(cs) = loc.get("coordinate_space").or_else(|| loc.get("space")) {
                        out.insert("coordinate_space".to_string(), cs.clone());
                    }
                }
            }
        }
    }
    Value::Object(out)
}
