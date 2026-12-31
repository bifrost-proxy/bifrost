mod ax_tree;
use ax_tree::{ax_element_doc_text, find_document_text_in_tree, find_target_ax_window, walk_ax};
mod chromium;
pub(crate) mod ime;
mod scroll;

use std::collections::HashSet;
use std::ffi::c_void;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

use core_foundation::array::CFArray;
use core_foundation::base::{CFRelease, CFType, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use core_foundation_sys::base::CFHashCode;
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::ax::{AxElement, AxRect, AxSnapshot};
use crate::computer::macos_overlay::{
    compute_utf16_selection_range_with_mode, interpolate_drag_path, scroll_unit_and_delta,
    truncate_document_text,
};
use crate::computer::{
    macos_capture, macos_objc, macos_window, AppSummary, AxQueryOptions, ComputerBackend,
    DisplayBounds, KeyAction, MouseButton, ScreenshotFormat, ScreenshotOutput, ScrollDirection,
    ScrollUnit, WindowSummary,
};
use crate::config::{AutomationError, Result};
use crate::error::classify_macos_ax_error;
use crate::keymap::{KeyChord, Modifiers};
use crate::permissions::macos_is_accessibility_trusted;
use crate::policy::AbortSwitch;

type CGEventRef = *mut c_void;
type CGEventSourceRef = *mut c_void;
pub(crate) type AXUIElementRef = *mut c_void;
type AXValueRef = *mut c_void;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct CGPoint {
    pub(crate) x: f64,
    pub(crate) y: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct CGSize {
    pub(crate) width: f64,
    pub(crate) height: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct CFRangeC {
    location: isize,
    length: isize,
}

#[derive(Debug)]
struct OwnedAxRef(AXUIElementRef);

// SAFETY: AXUIElementRef is a CoreFoundation reference-counted handle guarded by Mutex.
unsafe impl Send for OwnedAxRef {}
// SAFETY: AXUIElementRef is only accessed through Mutex-guarded methods.
unsafe impl Sync for OwnedAxRef {}

impl OwnedAxRef {
    unsafe fn retain(raw: AXUIElementRef) -> Self {
        CFRetain(raw.cast());
        Self(raw)
    }
}

impl Clone for OwnedAxRef {
    fn clone(&self) -> Self {
        if self.0.is_null() {
            Self(std::ptr::null_mut())
        } else {
            // SAFETY: Retaining valid non-null CoreFoundation AXUIElementRef.
            unsafe { Self::retain(self.0) }
        }
    }
}

impl PartialEq for OwnedAxRef {
    fn eq(&self, other: &Self) -> bool {
        if self.0 == other.0 {
            return true;
        }
        if self.0.is_null() || other.0.is_null() {
            return false;
        }
        // SAFETY: Both pointers are retained non-null CoreFoundation AXUIElementRefs.
        unsafe { CFEqual(self.0.cast(), other.0.cast()) != 0 }
    }
}

impl Eq for OwnedAxRef {}

impl Hash for OwnedAxRef {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let code = if self.0.is_null() {
            0
        } else {
            // SAFETY: Non-null retained CoreFoundation AXUIElementRef.
            unsafe { CFHash(self.0.cast()) }
        };
        code.hash(state);
    }
}

impl Drop for OwnedAxRef {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Balanced with CFRetain in OwnedAxRef::retain.
            unsafe { CFRelease(self.0.cast()) };
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TypedKeyStep {
    Return,
    Tab,
    Unicode([u16; 2], usize),
}

pub(crate) fn plan_typed_key_steps(text: &str) -> Vec<TypedKeyStep> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(TypedKeyStep::Return);
            }
            '\n' => out.push(TypedKeyStep::Return),
            '\t' => out.push(TypedKeyStep::Tab),
            other => {
                let mut buf = [0u16; 2];
                let len = other.encode_utf16(&mut buf).len();
                out.push(TypedKeyStep::Unicode(buf, len));
            }
        }
    }
    out
}

pub(crate) fn dispatch_typed_key_steps(
    steps: &[TypedKeyStep],
    mut post: impl FnMut(u16, bool, u64, Option<&[u16]>) -> Result<()>,
) -> Result<()> {
    for &step in steps {
        match step {
            TypedKeyStep::Return => {
                post(36, true, 0, None)?;
                post(36, false, 0, None)?;
            }
            TypedKeyStep::Tab => {
                post(48, true, 0, None)?;
                post(48, false, 0, None)?;
            }
            TypedKeyStep::Unicode(buf, len) => {
                post(0, true, 0, Some(&buf[..len]))?;
                post(0, false, 0, Some(&buf[..len]))?;
            }
        }
    }
    Ok(())
}

fn build_ax_snapshot(app_title: Option<String>, walk_state: AxWalkState) -> AxSnapshot {
    let truncated = walk_state.truncated_by_nodes || walk_state.truncated_by_depth;
    let truncated_reason = if walk_state.truncated_by_nodes {
        Some("max_nodes".to_string())
    } else if walk_state.truncated_by_depth {
        Some("max_depth".to_string())
    } else {
        None
    };
    let omitted_nodes = (walk_state.omitted_nodes > 0).then_some(walk_state.omitted_nodes);
    AxSnapshot {
        title: app_title.clone(),
        url: None,
        app: app_title,
        focused_element: walk_state.focused_index,
        elements: walk_state.elements,
        truncated,
        truncated_reason,
        omitted_nodes,
        bounds_omitted: None,
        skipped_frames: Vec::new(),
    }
}

fn walk_ax_once(root: AXUIElementRef, opts: AxQueryOptions) -> AxWalkState {
    let focused_ref = ax_copy_attr(root, "AXFocusedUIElement");
    let target_window = opts
        .window_id
        .and_then(|wid| find_target_ax_window(root, wid));
    let walk_root = target_window.as_ref().map_or(root, |w| w.0);
    let mut walk_state = AxWalkState {
        max_depth: opts.max_depth.clamp(1, macos_capture::MAX_AX_DEPTH_LIMIT),
        max_nodes: opts.max_nodes.clamp(10, 3000),
        include_menu_bar: opts.include_menu_bar,
        focused_ref,
        focused_index: None,
        elements: Vec::new(),
        handles: Vec::new(),
        visited: HashSet::new(),
        truncated_by_nodes: false,
        truncated_by_depth: false,
        omitted_nodes: 0,
    };
    walk_ax(walk_root, 0, &mut walk_state);
    drop(target_window);
    if let Some(f) = focused_ref {
        unsafe { CFRelease(f) };
    }
    walk_state
}

/// Electron windows initially expose 5 chrome nodes (AXWindow + AXGroup + 3 traffic-light
/// AXButtons) before `AXWebArea` expands; treat those hollow Chromium/Electron snapshots as
/// 0 elements so `run_ax_walk_with_retries` retries after `AXManualAccessibility` activates.
pub(crate) fn effective_ax_walk_count(
    is_chromium_or_electron: bool,
    elements: &[AxElement],
) -> usize {
    if is_chromium_or_electron
        && elements.len() <= 8
        && !elements.iter().any(|e| e.role == "AXWebArea")
    {
        0
    } else {
        elements.len()
    }
}

pub(crate) fn select_best_app_pid(
    app: &str,
    windows: &[WindowSummary],
    running: &std::collections::HashMap<u32, macos_objc::RunningAppInfo>,
) -> Option<u32> {
    let query = app.trim();
    if query.is_empty() {
        return None;
    }
    let best_window = windows
        .iter()
        .enumerate()
        .filter_map(|(z_order, w)| {
            let exec = running
                .get(&w.pid)
                .and_then(|r| r.executable_name.as_deref());
            let rank = super::app_match::match_app_rank(
                query,
                Some(&w.app),
                w.bundle_id.as_deref(),
                exec,
            )?;
            let is_minimized = w.minimized == Some(true);
            Some(((rank, is_minimized, z_order), w.pid))
        })
        .min_by_key(|(key, _)| *key);
    let best_running = running
        .values()
        .filter_map(|r| {
            let rank = super::app_match::match_app_rank(
                query,
                r.name.as_deref(),
                r.bundle_id.as_deref(),
                r.executable_name.as_deref(),
            )?;
            Some(((rank, !r.active, r.pid), r.pid))
        })
        .min_by_key(|(key, _)| *key);
    match (best_window, best_running) {
        (Some(((w_rank, _, _), w_pid)), Some(((r_rank, _, _), r_pid))) => {
            if r_rank < w_rank {
                Some(r_pid)
            } else {
                Some(w_pid)
            }
        }
        (Some((_, w_pid)), None) => Some(w_pid),
        (None, Some((_, r_pid))) => Some(r_pid),
        (None, None) => None,
    }
}

pub(crate) fn should_retry_ax_walk(
    first_activation: bool,
    element_count: usize,
    attempt: usize,
) -> bool {
    const MAX_RETRIES: usize = 2;
    const HOLLOW_TREE_THRESHOLD: usize = 3;
    first_activation && attempt < MAX_RETRIES && element_count <= HOLLOW_TREE_THRESHOLD
}

pub(crate) fn run_ax_walk_with_retries<T>(
    first_activation: bool,
    retry_delays_ms: &[u64],
    mut walk_once: impl FnMut() -> T,
    element_count: impl Fn(&T) -> usize,
    mut on_sleep: impl FnMut(u64),
) -> T {
    let mut attempt = 0usize;
    loop {
        let state = walk_once();
        if should_retry_ax_walk(first_activation, element_count(&state), attempt) {
            let delay = retry_delays_ms[attempt.min(retry_delays_ms.len().saturating_sub(1))];
            attempt += 1;
            on_sleep(delay);
            continue;
        }
        return state;
    }
}

/// Enables both `AXEnhancedUserInterface` and `AXManualAccessibility` on an AXApplication root.
/// Returns `true` when `AXManualAccessibility` was not previously enabled and was accepted.
pub(crate) fn enable_ax_accessibility_for_app(root: AXUIElementRef) -> bool {
    if root.is_null() {
        return false;
    }
    let was_manual = ax_bool_attr(root, "AXManualAccessibility") == Some(true);
    ax_set_bool_attr(root, "AXEnhancedUserInterface", true);
    let rc = ax_set_bool_attr_rc(root, "AXManualAccessibility", true);
    !was_manual && rc == 0
}

pub struct MacOsComputerBackend {
    ax_handles: Mutex<super::ax_scope::ScopedAxStore<Arc<Vec<OwnedAxRef>>>>,
    ax_manual_activated_pids: Mutex<HashSet<u32>>,
    active_drag: Mutex<Option<(f64, f64)>>,
    held_keys: Mutex<Vec<(u16, u64)>>,
}

impl MacOsComputerBackend {
    pub fn new() -> Self {
        Self {
            ax_handles: Mutex::new(super::ax_scope::ScopedAxStore::default()),
            ax_manual_activated_pids: Mutex::new(HashSet::new()),
            active_drag: Mutex::new(None),
            held_keys: Mutex::new(Vec::new()),
        }
    }

    // Never retry timeouts, stale references, or permission failures as
    // physical clicks. Only explicit "unsupported" results permit fallback.
    fn press_result(rc: i32) -> Result<bool> {
        match rc {
            0 => Ok(true),
            -25206 | -25208 => Ok(false),
            _ => {
                let (code, label, hint, retryable) = classify_macos_ax_error(rc);
                Err(AutomationError::coded(
                    code,
                    "computer_use",
                    format!("AXPress failed ({label}, AXError={rc})"),
                    hint,
                    retryable,
                    None,
                ))
            }
        }
    }

    fn record_key_down(&self, keycode: u16, flags: u64) {
        let mut guard = self.held_keys.lock();
        if !guard.iter().any(|(kc, _)| *kc == keycode) {
            guard.push((keycode, flags));
        }
    }

    fn record_key_up(&self, keycode: u16) {
        self.held_keys.lock().retain(|(kc, _)| *kc != keycode);
    }

    fn drain_held_keys(&self) -> Vec<(u16, u64)> {
        std::mem::take(&mut *self.held_keys.lock())
    }

    fn release_tracked_inputs_with(
        &self,
        mut on_key_up: impl FnMut(u16, u64),
        mut on_mouse_up: impl FnMut(f64, f64),
    ) {
        let held = self.drain_held_keys();
        let drag = self.active_drag.lock().take();
        for (keycode, flags) in held {
            on_key_up(keycode, flags);
        }
        if let Some((lx, ly)) = drag {
            on_mouse_up(lx, ly);
        }
    }

    fn release_prior_drag_with(&self, mut on_mouse_up: impl FnMut(f64, f64)) {
        if let Some((px, py)) = self.active_drag.lock().take() {
            on_mouse_up(px, py);
        }
    }

    fn resolve_ax_root(
        &self,
        app: Option<&str>,
        pid: Option<u32>,
        auto_launch: bool,
    ) -> Result<AXUIElementRef> {
        let explicit_app = app.map(str::trim).filter(|s| !s.is_empty());
        let mut resolved_pid = pid.or_else(|| explicit_app.and_then(|a| self.resolve_app_pid(a)));
        if resolved_pid.is_none() && auto_launch {
            if let Some(target_app) = explicit_app {
                self.activate_app(target_app)?;
                for _ in 0..15 {
                    std::thread::sleep(Duration::from_millis(100));
                    resolved_pid = self.resolve_app_pid(target_app);
                    if resolved_pid.is_some() {
                        break;
                    }
                }
            }
        }
        if resolved_pid.is_none() && (explicit_app.is_some() || pid.is_some()) {
            let label = explicit_app
                .map(str::to_string)
                .unwrap_or_else(|| format!("pid {}", pid.unwrap_or(0)));
            return Err(AutomationError::coded(
                "APP_NOT_FOUND",
                "not_found",
                format!("target application '{label}' is not running or could not be resolved"),
                "Call `computer apps --include-installed` to check exact app name or bundle ID.",
                false,
                Some(json!({ "app": explicit_app, "pid": pid })),
            ));
        }
        let root = if let Some(p) = resolved_pid {
            // SAFETY: Creates owned AXUIElementRef for target PID.
            unsafe { AXUIElementCreateApplication(p as i32) }
        } else {
            // SAFETY: Queries system-wide AXFocusedApplication, falling back to frontmost PID.
            let sys = unsafe { AXUIElementCreateSystemWide() };
            let focused_app = ax_copy_attr(sys, "AXFocusedApplication");
            unsafe { CFRelease(sys.cast()) };
            match focused_app {
                Some(el) => el as AXUIElementRef,
                None => macos_objc::frontmost_application()
                    .map(|fm| unsafe { AXUIElementCreateApplication(fm.pid as i32) })
                    .ok_or_else(|| {
                        AutomationError::NotFound(
                            "no focused or frontmost application available for AX tree".to_string(),
                        )
                    })?,
            }
        };
        if root.is_null() {
            return Err(AutomationError::ComputerUse(
                "failed to create AXUIElementRef for target application".to_string(),
            ));
        }
        Ok(root)
    }

    pub(crate) fn resolve_target_pid_and_bundle(
        &self,
        app: Option<&str>,
        pid: Option<u32>,
    ) -> (Option<u32>, Option<String>) {
        let resolved_pid = pid
            .or_else(|| app.and_then(|a| self.resolve_app_pid(a)))
            .or_else(|| macos_objc::frontmost_application().map(|fm| fm.pid));
        let bundle = resolved_pid.and_then(macos_objc::running_application_bundle_id);
        (resolved_pid, bundle)
    }

    fn store_scoped_ax_handles(
        &self,
        mut scope: super::ax_scope::AxScopeContext,
        resolved_app: Option<&str>,
        resolved_pid: Option<u32>,
        resolved_bundle: Option<String>,
        handles: Vec<OwnedAxRef>,
    ) {
        if scope.bundle_id.is_none() {
            scope.bundle_id = resolved_bundle.map(|b| b.to_ascii_lowercase());
        }
        self.ax_handles
            .lock()
            .insert(&scope, resolved_app, resolved_pid, Arc::new(handles));
    }

    pub(crate) fn collect_ax_tree_for_root(
        &self,
        root: AXUIElementRef,
        app: Option<&str>,
        pid: Option<u32>,
        mut opts: AxQueryOptions,
        scope: super::ax_scope::AxScopeContext,
    ) -> AxSnapshot {
        let (resolved_pid, resolved_bundle) = self.resolve_target_pid_and_bundle(app, pid);
        let is_chromium_or_electron = super::window_target::is_chromium_or_electron_process(
            resolved_pid,
            resolved_bundle.as_deref(),
        );
        let already_activated =
            resolved_pid.is_some_and(|p| self.ax_manual_activated_pids.lock().contains(&p));
        let manual_newly_enabled = if already_activated {
            false
        } else {
            enable_ax_accessibility_for_app(root)
        };
        let app_title = ax_string_attr(root, "AXTitle").or_else(|| app.map(str::to_string));
        let first_activation = manual_newly_enabled
            || resolved_pid.is_some_and(|p| {
                let inserted = self.ax_manual_activated_pids.lock().insert(p);
                is_chromium_or_electron && inserted
            });
        opts.max_depth =
            macos_capture::effective_ax_max_depth(opts.max_depth, is_chromium_or_electron);

        let mut walk_state = run_ax_walk_with_retries(
            first_activation,
            &[100, 150],
            || walk_ax_once(root, opts),
            |s| effective_ax_walk_count(is_chromium_or_electron, &s.elements),
            |delay| std::thread::sleep(Duration::from_millis(delay)),
        );

        let handles = std::mem::take(&mut walk_state.handles);
        self.store_scoped_ax_handles(
            scope,
            app_title.as_deref(),
            resolved_pid,
            resolved_bundle,
            handles,
        );
        build_ax_snapshot(app_title, walk_state)
    }

    pub(crate) fn resolve_app_pid_pub(&self, app: &str) -> Option<u32> {
        self.resolve_app_pid(app)
    }

    fn get_retained_handle(&self, element_index: usize) -> Option<OwnedAxRef> {
        let scope = super::ax_scope::current_ax_scope();
        let guard = self.ax_handles.lock();
        let handles = guard.get(&scope)?;
        let entry = handles.get(element_index.checked_sub(1)?)?;
        (!entry.0.is_null()).then(|| unsafe { OwnedAxRef::retain(entry.0) })
    }

    fn resolve_app_pid(&self, app: &str) -> Option<u32> {
        let windows = self.list_windows().unwrap_or_default();
        let running = macos_objc::running_applications();
        select_best_app_pid(app, &windows, &running)
    }
}

impl Default for MacOsComputerBackend {
    fn default() -> Self {
        Self::new()
    }
}

const K_CG_HID_EVENT_TAP: u32 = 0;
pub(crate) const K_AX_VALUE_CGPOINT_TYPE: i32 = 1;
pub(crate) const K_AX_VALUE_CGSIZE_TYPE: i32 = 2;
const K_AX_VALUE_CFRANGE_TYPE: i32 = 4;

const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
const K_CG_EVENT_RIGHT_MOUSE_UP: u32 = 4;
pub(crate) const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
const K_CG_EVENT_OTHER_MOUSE_DOWN: u32 = 25;
const K_CG_EVENT_OTHER_MOUSE_UP: u32 = 26;

const K_CG_EVENT_FLAG_MASK_SHIFT: u64 = 0x0002_0000;
const K_CG_EVENT_FLAG_MASK_CONTROL: u64 = 0x0004_0000;
const K_CG_EVENT_FLAG_MASK_ALTERNATE: u64 = 0x0008_0000;
const K_CG_EVENT_FLAG_MASK_COMMAND: u64 = 0x0010_0000;
const K_CG_MOUSE_EVENT_CLICK_STATE: u32 = 1;
const K_CG_EVENT_SOURCE_STATE_PRIVATE: i32 = -1;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFEqual(cf1: CFTypeRef, cf2: CFTypeRef) -> u8;
    fn CFHash(cf: CFTypeRef) -> CFHashCode;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventSourceCreate(state_id: i32) -> CGEventSourceRef;
    fn CGEventCreate(source: CGEventSourceRef) -> CGEventRef;
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    fn CGWarpMouseCursorPosition(new_cursor_position: CGPoint) -> i32;
    fn CGAssociateMouseAndMouseCursorPosition(connected: bool) -> i32;
    pub(crate) fn CGEventCreateMouseEvent(
        source: CGEventSourceRef,
        mouse_type: u32,
        mouse_cursor_position: CGPoint,
        mouse_button: u32,
    ) -> CGEventRef;
    fn CGEventCreateKeyboardEvent(
        source: CGEventSourceRef,
        virtual_key: u16,
        key_down: bool,
    ) -> CGEventRef;
    fn CGEventKeyboardSetUnicodeString(
        event: CGEventRef,
        string_length: usize,
        unicode_string: *const u16,
    );
    fn CGEventCreateScrollWheelEvent(
        source: CGEventSourceRef,
        units: u32,
        wheel_count: u32,
        wheel1: i32,
        ...
    ) -> CGEventRef;
    fn CGEventSetFlags(event: CGEventRef, flags: u64);
    fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    fn CGEventPostToPid(pid: i32, event: CGEventRef);
    fn CGEventSetLocation(event: CGEventRef, location: CGPoint);
    fn CGEventPost(tap: u32, event: CGEventRef);
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    pub(crate) fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementCopyElementAtPosition(
        app: AXUIElementRef,
        x: f32,
        y: f32,
        element: *mut AXUIElementRef,
    ) -> i32;
    fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFTypeRef,
        value: *mut CFTypeRef,
    ) -> i32;
    fn AXUIElementIsAttributeSettable(
        element: AXUIElementRef,
        attribute: CFTypeRef,
        settable: *mut u8,
    ) -> i32;
    pub(crate) fn AXUIElementSetAttributeValue(
        element: AXUIElementRef,
        attribute: CFTypeRef,
        value: CFTypeRef,
    ) -> i32;
    fn AXUIElementPerformAction(element: AXUIElementRef, action: CFTypeRef) -> i32;
    fn AXUIElementCopyActionNames(element: AXUIElementRef, names: *mut CFTypeRef) -> i32;
    pub(crate) fn AXValueCreate(value_type: i32, value_ptr: *const c_void) -> AXValueRef;
    fn AXValueGetValue(value: AXValueRef, value_type: i32, value_ptr: *mut c_void) -> bool;
    pub(crate) fn _AXUIElementGetWindow(element: AXUIElementRef, wid: *mut u32) -> i32;
}

pub(crate) fn require_accessibility() -> Result<()> {
    if !macos_is_accessibility_trusted() {
        return Err(AutomationError::PermissionDenied(
            "macOS Accessibility permission is required. Open System Settings -> Privacy & Security -> Accessibility, or run `bifrost remote setup --install-helper --launch-helper --open` (and check `bifrost computer status`).".to_string(),
        ));
    }
    Ok(())
}

pub(crate) fn ax_copy_attr(element: AXUIElementRef, attr: &str) -> Option<CFTypeRef> {
    let cf_attr = CFString::new(attr);
    let mut out: CFTypeRef = std::ptr::null();
    // SAFETY: Valid AXUIElementRef and CFStringRef; caller owns non-null output.
    let rc = unsafe {
        AXUIElementCopyAttributeValue(
            element,
            cf_attr.as_concrete_TypeRef() as CFTypeRef,
            &mut out,
        )
    };
    (rc == 0 && !out.is_null()).then_some(out)
}

pub(crate) fn ax_string_attr(element: AXUIElementRef, attr: &str) -> Option<String> {
    let raw = ax_copy_attr(element, attr)?;
    // SAFETY: Ownership transferred from AXUIElementCopyAttributeValue (Create rule).
    let cf = unsafe { CFType::wrap_under_create_rule(raw) };
    if let Some(s) = cf.downcast::<CFString>() {
        return Some(s.to_string());
    }
    if let Some(b) = cf.downcast::<CFBoolean>() {
        return Some(bool::from(b).to_string());
    }
    if let Some(n) = cf.downcast::<CFNumber>() {
        return n
            .to_i64()
            .map(|i| i.to_string())
            .or_else(|| n.to_f64().map(|f| f.to_string()));
    }
    None
}

pub(crate) fn ax_bool_attr(element: AXUIElementRef, attr: &str) -> Option<bool> {
    let raw = ax_copy_attr(element, attr)?;
    // SAFETY: Ownership transferred from AXUIElementCopyAttributeValue (Create rule).
    let cf = unsafe { CFType::wrap_under_create_rule(raw) };
    cf.downcast::<CFBoolean>().map(bool::from).or_else(|| {
        cf.downcast::<CFNumber>()
            .and_then(|n| n.to_i64())
            .map(|v| v != 0)
    })
}

fn ax_extract_value<T: Default>(element: AXUIElementRef, attr: &str, value_type: i32) -> Option<T> {
    let raw = ax_copy_attr(element, attr)?;
    let mut out = T::default();
    // SAFETY: raw is an owned CFTypeRef released immediately after AXValueGetValue.
    let ok = unsafe {
        let ok = AXValueGetValue(raw as AXValueRef, value_type, (&mut out as *mut T).cast());
        CFRelease(raw);
        ok
    };
    ok.then_some(out)
}

fn ax_set_range(element: AXUIElementRef, range: CFRangeC) -> i32 {
    // SAFETY: Creates owned AXValueRef for CFRange, sets AXSelectedTextRange, and releases it.
    unsafe {
        let ax_val = AXValueCreate(K_AX_VALUE_CFRANGE_TYPE, (&range as *const CFRangeC).cast());
        if ax_val.is_null() {
            -25200
        } else {
            let attr = CFString::new("AXSelectedTextRange");
            let rc = AXUIElementSetAttributeValue(
                element,
                attr.as_concrete_TypeRef() as CFTypeRef,
                ax_val as CFTypeRef,
            );
            CFRelease(ax_val.cast());
            rc
        }
    }
}

pub(crate) fn ax_bounds(element: AXUIElementRef) -> Option<AxRect> {
    let pt: CGPoint = ax_extract_value(element, "AXPosition", K_AX_VALUE_CGPOINT_TYPE)?;
    let sz: CGSize = ax_extract_value(element, "AXSize", K_AX_VALUE_CGSIZE_TYPE)?;
    (sz.width > 0.0 && sz.height > 0.0).then_some(AxRect {
        x: pt.x,
        y: pt.y,
        width: sz.width,
        height: sz.height,
    })
}

fn ax_actions(element: AXUIElementRef) -> Vec<String> {
    let mut out: CFTypeRef = std::ptr::null();
    // SAFETY: Valid element pointer; non-null result follows Create rule.
    if unsafe { AXUIElementCopyActionNames(element, &mut out) } != 0 || out.is_null() {
        return Vec::new();
    }
    // SAFETY: Ownership transferred from AXUIElementCopyActionNames.
    let arr: CFArray<CFString> = unsafe { CFArray::wrap_under_create_rule(out.cast()) };
    arr.iter().map(|s| s.to_string()).collect()
}

pub(crate) fn ax_set_bool_attr_rc(element: AXUIElementRef, attr: &str, value: bool) -> i32 {
    let cf_attr = CFString::new(attr);
    let cf_val = if value {
        CFBoolean::true_value()
    } else {
        CFBoolean::false_value()
    };
    // SAFETY: Valid AXUIElementRef and CoreFoundation string/boolean references.
    unsafe {
        AXUIElementSetAttributeValue(
            element,
            cf_attr.as_concrete_TypeRef() as CFTypeRef,
            cf_val.as_concrete_TypeRef() as CFTypeRef,
        )
    }
}

fn ax_set_bool_attr(element: AXUIElementRef, attr: &str, value: bool) {
    let _ = ax_set_bool_attr_rc(element, attr, value);
}

pub(crate) fn ax_perform_str_action_rc(element: AXUIElementRef, action: &str) -> i32 {
    let cf_action = CFString::new(action);
    // SAFETY: Valid AXUIElementRef and CFStringRef action.
    unsafe { AXUIElementPerformAction(element, cf_action.as_concrete_TypeRef() as CFTypeRef) }
}

struct AxWalkState {
    max_depth: usize,
    max_nodes: usize,
    include_menu_bar: bool,
    focused_ref: Option<CFTypeRef>,
    focused_index: Option<usize>,
    elements: Vec<AxElement>,
    handles: Vec<OwnedAxRef>,
    visited: HashSet<OwnedAxRef>,
    truncated_by_nodes: bool,
    truncated_by_depth: bool,
    omitted_nodes: usize,
}

pub(crate) fn modifier_flags_from_modifiers(m: Modifiers) -> u64 {
    let mut flags = 0u64;
    if m.shift {
        flags |= K_CG_EVENT_FLAG_MASK_SHIFT;
    }
    if m.ctrl {
        flags |= K_CG_EVENT_FLAG_MASK_CONTROL;
    }
    if m.alt {
        flags |= K_CG_EVENT_FLAG_MASK_ALTERNATE;
    }
    if m.meta {
        flags |= K_CG_EVENT_FLAG_MASK_COMMAND;
    }
    flags
}

fn post_and_release(event: CGEventRef) -> Result<()> {
    if event.is_null() {
        return Err(AutomationError::ComputerUse(
            "CGEvent creation returned null".to_string(),
        ));
    }
    // SAFETY: Non-null CGEventRef created by CoreGraphics, posted then released once.
    unsafe {
        if let Some(pid) = super::window_target::destination() {
            CGEventPostToPid(pid, event);
        } else {
            CGEventPost(K_CG_HID_EVENT_TAP, event);
        }
        CFRelease(event.cast());
    }
    Ok(())
}

pub(crate) fn standalone_modifier_flag(keycode: u16) -> u64 {
    match keycode {
        54 | 55 => K_CG_EVENT_FLAG_MASK_COMMAND,
        56 | 60 => K_CG_EVENT_FLAG_MASK_SHIFT,
        58 | 61 => K_CG_EVENT_FLAG_MASK_ALTERNATE,
        59 | 62 => K_CG_EVENT_FLAG_MASK_CONTROL,
        _ => 0,
    }
}

pub(crate) fn modifier_keycodes_from_modifiers(m: Modifiers) -> Vec<u16> {
    let mut keys = Vec::new();
    if m.ctrl {
        keys.push(59);
    }
    if m.alt {
        keys.push(58);
    }
    if m.shift {
        keys.push(56);
    }
    if m.meta {
        keys.push(55);
    }
    keys
}

/// Plans the exact `(keycode, key_down, flags)` sequence for a key action.
/// - `Press` with modifiers releases the key with `flags = 0` and appends reverse-order
///   modifier key-up events with `flags = 0` so macOS HID modifier flags never stick.
/// - `Down` on a standalone modifier includes that modifier's flag; `Up` always clears flags.
pub(crate) type PlannedKeyEvent = (u16, bool, u64);

pub(crate) fn plan_key_events(
    keycode: u16,
    modifiers: Modifiers,
    action: KeyAction,
) -> (Option<PlannedKeyEvent>, Vec<PlannedKeyEvent>) {
    let mod_flags = modifier_flags_from_modifiers(modifiers);
    let standalone = standalone_modifier_flag(keycode);
    let down = matches!(action, KeyAction::Press | KeyAction::Down).then_some((
        keycode,
        true,
        mod_flags | standalone,
    ));
    let mut up = Vec::new();
    if matches!(action, KeyAction::Press | KeyAction::Up) {
        let up_flags = if action == KeyAction::Press || standalone != 0 {
            0
        } else {
            mod_flags
        };
        up.push((keycode, false, up_flags));
        if action == KeyAction::Press && mod_flags != 0 {
            for kc in modifier_keycodes_from_modifiers(modifiers)
                .into_iter()
                .rev()
            {
                up.push((kc, false, 0));
            }
        }
    }
    (down, up)
}

pub(crate) unsafe fn with_private_source<T>(f: impl FnOnce(CGEventSourceRef) -> T) -> T {
    let src = CGEventSourceCreate(K_CG_EVENT_SOURCE_STATE_PRIVATE);
    let out = f(src);
    if !src.is_null() {
        CFRelease(src.cast());
    }
    out
}

pub(crate) unsafe fn stamp_synthetic_event(ev: CGEventRef, flags: u64) {
    if !ev.is_null() {
        CGEventSetFlags(ev, flags);
        CGEventSetIntegerValueField(
            ev,
            macos_objc::K_CG_EVENT_SOURCE_USER_DATA,
            macos_objc::BIFROST_SYNTHETIC_EVENT_USER_DATA,
        );
    }
}

pub(crate) struct InputCleanupGuard<FMods: FnOnce(Modifiers), FCursor: FnOnce(f64, f64)> {
    saved_cursor: Option<(f64, f64)>,
    modifiers: Modifiers,
    release_mods: Option<FMods>,
    restore_cursor: Option<FCursor>,
}

impl<FMods: FnOnce(Modifiers), FCursor: FnOnce(f64, f64)> InputCleanupGuard<FMods, FCursor> {
    pub(crate) fn with_hooks(
        saved_cursor: Option<(f64, f64)>,
        modifiers: Modifiers,
        release_mods: FMods,
        restore_cursor: FCursor,
    ) -> Self {
        Self {
            saved_cursor,
            modifiers,
            release_mods: Some(release_mods),
            restore_cursor: Some(restore_cursor),
        }
    }
}

impl<FMods: FnOnce(Modifiers), FCursor: FnOnce(f64, f64)> Drop
    for InputCleanupGuard<FMods, FCursor>
{
    fn drop(&mut self) {
        if modifier_flags_from_modifiers(self.modifiers) != 0 {
            if let Some(f) = self.release_mods.take() {
                f(self.modifiers);
            }
        }
        if let Some((ox, oy)) = self.saved_cursor.take() {
            if let Some(f) = self.restore_cursor.take() {
                f(ox, oy);
            }
        }
    }
}

type DefaultInputCleanupGuard = InputCleanupGuard<fn(Modifiers), fn(f64, f64)>;

fn input_cleanup_guard(
    saved_cursor: Option<(f64, f64)>,
    modifiers: Modifiers,
) -> DefaultInputCleanupGuard {
    InputCleanupGuard::with_hooks(
        saved_cursor,
        modifiers,
        release_modifiers,
        restore_physical_cursor,
    )
}

fn release_modifiers(m: Modifiers) {
    for kc in modifier_keycodes_from_modifiers(m).into_iter().rev() {
        let _ = post_key_event(kc, false, 0, None);
    }
}

fn restore_physical_cursor(x: f64, y: f64) {
    // SAFETY: Warps cursor back to user's prior position and keeps mouse association active.
    unsafe {
        let _ = CGWarpMouseCursorPosition(CGPoint { x, y });
        let _ = CGAssociateMouseAndMouseCursorPosition(true);
    }
}

pub(crate) fn build_mouse_event(
    event_type: u32,
    pt: CGPoint,
    btn: u32,
    flags: u64,
    click_state: Option<i64>,
) -> CGEventRef {
    // SAFETY: Private CGEventSource isolates synthetic events from global HID modifier state.
    unsafe {
        with_private_source(|src| {
            let ev = CGEventCreateMouseEvent(src, event_type, pt, btn);
            stamp_synthetic_event(ev, flags);
            if let (false, Some(state)) = (ev.is_null(), click_state) {
                CGEventSetIntegerValueField(ev, K_CG_MOUSE_EVENT_CLICK_STATE, state);
            }
            ev
        })
    }
}

pub(crate) fn build_key_event(
    keycode: u16,
    key_down: bool,
    flags: u64,
    unicode: Option<&[u16]>,
) -> CGEventRef {
    // SAFETY: Private CGEventSource prevents inheriting or leaking global HID modifier flags,
    // and synthetic user-data tag distinguishes injected Escape keys from physical presses.
    unsafe {
        with_private_source(|src| {
            let ev = CGEventCreateKeyboardEvent(src, keycode, key_down);
            stamp_synthetic_event(ev, flags);
            if let (false, Some(units)) = (ev.is_null(), unicode) {
                CGEventKeyboardSetUnicodeString(ev, units.len(), units.as_ptr());
            }
            ev
        })
    }
}

pub(crate) fn build_scroll_event(cg_unit: u32, v: i32, h: i32) -> CGEventRef {
    // SAFETY: Private CGEventSource ensures scroll events carry zero stale modifier flags.
    unsafe {
        with_private_source(|src| {
            let ev = CGEventCreateScrollWheelEvent(src, cg_unit, 2, v, h);
            stamp_synthetic_event(ev, 0);
            ev
        })
    }
}

fn post_mouse_event(
    event_type: u32,
    pt: CGPoint,
    btn: u32,
    flags: u64,
    click_state: Option<i64>,
) -> Result<()> {
    post_and_release(build_mouse_event(event_type, pt, btn, flags, click_state))
}

fn post_key_event(keycode: u16, key_down: bool, flags: u64, unicode: Option<&[u16]>) -> Result<()> {
    post_and_release(build_key_event(keycode, key_down, flags, unicode))
}

impl ComputerBackend for MacOsComputerBackend {
    fn list_apps(&self) -> Result<Vec<AppSummary>> {
        let windows = self.list_windows()?;
        let running = macos_objc::running_applications();
        let mut by_pid = std::collections::BTreeMap::<u32, AppSummary>::new();
        for w in windows {
            by_pid.entry(w.pid).or_insert_with(|| {
                let info = running.get(&w.pid);
                AppSummary {
                    id: w
                        .bundle_id
                        .or_else(|| info.and_then(|i| i.bundle_id.clone()))
                        .unwrap_or_else(|| w.app.clone()),
                    name: w.app,
                    pid: w.pid,
                    active: info.is_some_and(|i| i.active),
                }
            });
        }
        Ok(by_pid.into_values().collect())
    }

    fn list_windows(&self) -> Result<Vec<WindowSummary>> {
        if let Some(cached) = super::window_target::cached_request_windows() {
            return Ok(cached);
        }
        let mut windows = macos_capture::list_windows_including_minimized_checked()?;
        // Window-scoped markers are normal-level, click-through windows.
        windows.retain(|w| w.pid != std::process::id());
        Ok(windows)
    }

    fn list_on_screen_windows(&self) -> Result<Vec<WindowSummary>> {
        if let Some(cached) = super::window_target::cached_request_windows() {
            return Ok(cached);
        }
        let mut windows = macos_capture::list_on_screen_windows_checked()?;
        windows.retain(|w| w.pid != std::process::id());
        Ok(windows)
    }

    fn frontmost_app(&self) -> Result<Option<AppSummary>> {
        Ok(macos_objc::frontmost_application().map(|info| {
            let name = info
                .name
                .or_else(|| info.bundle_id.clone())
                .unwrap_or_else(|| format!("pid:{}", info.pid));
            AppSummary {
                id: info.bundle_id.unwrap_or_else(|| name.clone()),
                name,
                pid: info.pid,
                active: true,
            }
        }))
    }

    fn list_displays(&self) -> Result<Vec<DisplayBounds>> {
        Ok(macos_capture::active_displays())
    }

    fn list_installed_apps(&self) -> Result<Vec<AppSummary>> {
        Ok(macos_capture::scan_installed_apps_in(
            &macos_capture::default_installed_app_dirs(),
        ))
    }

    fn ui_busy_and_signature(&self) -> Result<(bool, String)> {
        if !macos_is_accessibility_trusted() {
            return Ok((false, String::new()));
        }
        let Ok(root) = self.resolve_ax_root(None, None, false) else {
            return Ok((false, String::new()));
        };
        let app_busy = ax_bool_attr(root, "AXBusy").unwrap_or(false);
        let (win_busy, title, child_count) =
            if let Some(win_raw) = ax_copy_attr(root, "AXFocusedWindow") {
                let win_ref = win_raw as AXUIElementRef;
                let wb = ax_bool_attr(win_ref, "AXBusy").unwrap_or(false);
                let t = ax_string_attr(win_ref, "AXTitle").unwrap_or_default();
                let cc = ax_copy_attr(win_ref, "AXChildren")
                    .map(|raw| {
                        // SAFETY: Owned CFArray of AXUIElementRef children.
                        let arr: CFArray<CFType> =
                            unsafe { CFArray::wrap_under_create_rule(raw.cast()) };
                        arr.len()
                    })
                    .unwrap_or(0);
                // SAFETY: Releases owned AXFocusedWindow reference.
                unsafe { CFRelease(win_raw) };
                (wb, t, cc)
            } else {
                (false, String::new(), 0)
            };
        // SAFETY: Releases owned root AXUIElementRef.
        unsafe { CFRelease(root.cast()) };
        Ok((app_busy || win_busy, format!("{title}|{child_count}")))
    }

    fn get_document_text(
        &self,
        app: Option<&str>,
        pid: Option<u32>,
        max_chars: usize,
    ) -> Result<Option<String>> {
        require_accessibility()?;
        let limit = max_chars.clamp(1, 100_000);
        let root = self.resolve_ax_root(app, pid, false)?;
        if let Some(focused_raw) = ax_copy_attr(root, "AXFocusedUIElement") {
            let text = ax_element_doc_text(focused_raw as AXUIElementRef, limit);
            // SAFETY: Releases owned AXFocusedUIElement reference.
            unsafe { CFRelease(focused_raw) };
            if text.is_some() {
                unsafe { CFRelease(root.cast()) };
                return Ok(text);
            }
        }
        let mut visited = 0usize;
        let mut visited_refs = HashSet::new();
        let text = if let Some(win_raw) = ax_copy_attr(root, "AXFocusedWindow") {
            let win_ref = win_raw as AXUIElementRef;
            let found =
                find_document_text_in_tree(win_ref, 0, &mut visited, &mut visited_refs, limit)
                    .or_else(|| ax_element_doc_text(win_ref, limit));
            // SAFETY: Releases owned AXFocusedWindow reference.
            unsafe { CFRelease(win_raw) };
            found
        } else {
            find_document_text_in_tree(root, 0, &mut visited, &mut visited_refs, limit)
        };
        // SAFETY: Releases owned root AXUIElementRef.
        unsafe { CFRelease(root.cast()) };
        Ok(text)
    }

    fn is_screen_locked(&self) -> bool {
        macos_objc::is_screen_locked()
    }

    fn ensure_escape_listener(&self, abort: &AbortSwitch) {
        macos_objc::ensure_escape_listener(abort);
    }

    fn on_takeover_start(&self, abort: &AbortSwitch) {
        macos_objc::begin_takeover_session(abort);
    }

    fn on_takeover_end(&self) {
        let trusted = macos_is_accessibility_trusted();
        self.release_tracked_inputs_with(
            |keycode, _flags| {
                if trusted {
                    let _ = post_key_event(keycode, false, 0, None);
                }
            },
            |lx, ly| {
                if trusted {
                    let _ = post_mouse_event(
                        K_CG_EVENT_LEFT_MOUSE_UP,
                        CGPoint { x: lx, y: ly },
                        0,
                        0,
                        None,
                    );
                }
            },
        );
        ime::restore_pending_ime_now();
        macos_objc::end_takeover_session();
    }

    fn activate_app(&self, app: &str) -> Result<()> {
        macos_window::activate_app_macos(app)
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
        self.manage_window_with_action(window_id, app, focus, x, y, width, height, None)
    }

    fn manage_window_with_action(
        &self,
        window_id: Option<u64>,
        app: Option<&str>,
        focus: bool,
        x: Option<f64>,
        y: Option<f64>,
        width: Option<f64>,
        height: Option<f64>,
        action: Option<&str>,
    ) -> Result<Value> {
        macos_window::manage_window_with_action_macos(
            self, window_id, app, focus, x, y, width, height, action,
        )
    }

    fn get_ax_tree(
        &self,
        app: Option<&str>,
        pid: Option<u32>,
        opts: AxQueryOptions,
    ) -> Result<AxSnapshot> {
        require_accessibility()?;

        let scope = super::ax_scope::current_ax_scope();
        let root = match self.resolve_ax_root(app, pid, opts.auto_launch) {
            Ok(r) => r,
            Err(e) => {
                self.ax_handles.lock().clear_scope(&scope);
                return Err(e);
            }
        };
        let snap = self.collect_ax_tree_for_root(root, app, pid, opts, scope);
        unsafe { CFRelease(root.cast()) };
        Ok(snap)
    }

    // A plain coordinate click can often be delivered directly to an AX control.
    // Never retry an ambiguous timeout: the target may already have acted.
    fn ax_press_at(&self, pid: i32, x: f64, y: f64) -> Result<bool> {
        require_accessibility()?;
        // SAFETY: OwnedAxRef releases both Create/Copy results, including early returns.
        let app = OwnedAxRef(unsafe { AXUIElementCreateApplication(pid) });
        let mut raw = std::ptr::null_mut();
        if app.0.is_null()
            || unsafe { AXUIElementCopyElementAtPosition(app.0, x as f32, y as f32, &mut raw) } != 0
            || raw.is_null()
        {
            return Ok(false);
        }
        let element = OwnedAxRef(raw);
        Self::press_result(ax_perform_str_action_rc(element.0, "AXPress"))
    }

    fn ax_press(&self, element_index: usize) -> Result<bool> {
        require_accessibility()?;
        let Some(handle) = self.get_retained_handle(element_index) else {
            return Ok(false);
        };
        Self::press_result(ax_perform_str_action_rc(handle.0, "AXPress"))
    }

    fn ax_perform_action(&self, element_index: usize, action: &str) -> Result<bool> {
        require_accessibility()?;
        let Some(handle) = self.get_retained_handle(element_index) else {
            return Err(AutomationError::coded(
                "STALE_ELEMENT_REF",
                "not_found",
                format!("no retained AX handle for element_index {element_index}"),
                "Call `computer state` to refresh `element_index` before invoking AX actions.",
                true,
                Some(json!({ "element_index": element_index, "action": action })),
            ));
        };
        let rc = ax_perform_str_action_rc(handle.0, action);
        if rc == 0 {
            return Ok(true);
        }
        let (code, label, hint, retryable) = classify_macos_ax_error(rc);
        Err(AutomationError::coded(
            code,
            "computer_use",
            format!(
                "AX action '{action}' failed on element_index {element_index} ({label}, AXError={rc})"
            ),
            hint,
            retryable,
            Some(json!({
                "element_index": element_index,
                "action": action,
                "ax_error": rc,
                "ax_label": label
            })),
        ))
    }

    fn ax_set_value(&self, element_index: usize, value: &str) -> Result<bool> {
        require_accessibility()?;
        let Some(handle) = self.get_retained_handle(element_index) else {
            return Ok(false);
        };
        let attr = CFString::new("AXValue");
        let val = CFString::new(value);
        // SAFETY: Valid retained AXUIElementRef and CFStringRef attribute/value.
        Ok(unsafe {
            AXUIElementSetAttributeValue(
                handle.0,
                attr.as_concrete_TypeRef() as CFTypeRef,
                val.as_concrete_TypeRef() as CFTypeRef,
            ) == 0
        })
    }

    fn ax_select_text(
        &self,
        element_index: usize,
        text: Option<&str>,
        prefix: Option<&str>,
        suffix: Option<&str>,
        start: Option<usize>,
        length: Option<usize>,
    ) -> Result<bool> {
        self.ax_select_text_with_mode(element_index, text, prefix, suffix, start, length, None)
    }

    fn ax_select_text_with_mode(
        &self,
        element_index: usize,
        text: Option<&str>,
        prefix: Option<&str>,
        suffix: Option<&str>,
        start: Option<usize>,
        length: Option<usize>,
        selection_type: Option<&str>,
    ) -> Result<bool> {
        require_accessibility()?;
        let Some(handle) = self.get_retained_handle(element_index) else {
            return Err(AutomationError::coded(
                "STALE_ELEMENT_REF",
                "not_found",
                format!("no retained AX handle for element_index {element_index}"),
                "Call `computer state` to refresh `element_index`.",
                true,
                Some(json!({ "element_index": element_index })),
            ));
        };
        let Some(current) = ax_string_attr(handle.0, "AXValue") else {
            return Err(AutomationError::coded(
                "AX_ATTRIBUTE_UNSUPPORTED",
                "computer_use",
                format!("element_index {element_index} does not expose readable AXValue text"),
                "Verify the target is a text field/area via `computer state`.",
                false,
                Some(json!({ "element_index": element_index })),
            ));
        };
        let Some((loc, len)) = compute_utf16_selection_range_with_mode(
            &current,
            text,
            prefix,
            suffix,
            start,
            length,
            selection_type,
        ) else {
            return Err(AutomationError::coded(
                "ELEMENT_NOT_FOUND",
                "not_found",
                format!("requested text/range was not found inside element_index {element_index}"),
                "Inspect the element's current `value` via `computer state` and adjust text/start/length.",
                false,
                Some(json!({ "element_index": element_index, "value_len": current.chars().count() })),
            ));
        };
        let range = CFRangeC {
            location: loc as isize,
            length: len as isize,
        };
        let rc = ax_set_range(handle.0, range);
        if rc == 0 {
            return Ok(true);
        }
        let (code, label, hint, retryable) = classify_macos_ax_error(rc);
        Err(AutomationError::coded(
            code,
            "computer_use",
            format!(
                "AXSelectedTextRange failed on element_index {element_index} ({label}, AXError={rc})"
            ),
            hint,
            retryable,
            Some(json!({ "element_index": element_index, "ax_error": rc, "ax_label": label })),
        ))
    }

    fn screenshot(
        &self,
        window_id: Option<u64>,
        max_width: u32,
        blocked_window_ids: &[u64],
    ) -> Result<ScreenshotOutput> {
        self.screenshot_with_display(window_id, None, max_width, blocked_window_ids)
    }

    fn screenshot_with_display(
        &self,
        window_id: Option<u64>,
        display_index: Option<usize>,
        max_width: u32,
        blocked_window_ids: &[u64],
    ) -> Result<ScreenshotOutput> {
        self.screenshot_with_options(
            window_id,
            display_index,
            false,
            max_width,
            blocked_window_ids,
        )
    }

    fn screenshot_with_options(
        &self,
        window_id: Option<u64>,
        display_index: Option<usize>,
        all_displays: bool,
        max_width: u32,
        blocked_window_ids: &[u64],
    ) -> Result<ScreenshotOutput> {
        self.screenshot_with_format(
            window_id,
            display_index,
            all_displays,
            ScreenshotFormat::Jpeg,
            max_width,
            blocked_window_ids,
        )
    }

    fn screenshot_with_format(
        &self,
        window_id: Option<u64>,
        display_index: Option<usize>,
        all_displays: bool,
        format: ScreenshotFormat,
        max_width: u32,
        blocked_window_ids: &[u64],
    ) -> Result<ScreenshotOutput> {
        let windows = self.list_windows()?;
        macos_capture::capture_screenshot_with_format(
            window_id,
            display_index,
            all_displays,
            format,
            max_width,
            blocked_window_ids,
            &windows,
        )
    }

    fn screenshot_with_context(
        &self,
        window_id: Option<u64>,
        display_index: Option<usize>,
        all_displays: bool,
        format: ScreenshotFormat,
        max_width: u32,
        blocked_window_ids: &[u64],
        blocked_apps: &[String],
    ) -> Result<ScreenshotOutput> {
        let windows = self.list_windows()?;
        macos_capture::capture_screenshot_with_context(
            window_id,
            display_index,
            all_displays,
            format,
            max_width,
            blocked_window_ids,
            blocked_apps,
            &windows,
            macos_capture::is_running_in_cua_helper(),
        )
    }

    fn click(&self, x: f64, y: f64, button: MouseButton, click_count: u32) -> Result<()> {
        self.click_with_options(x, y, button, click_count, Modifiers::default(), 0)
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
        require_accessibility()?;
        let pt = CGPoint { x, y };
        let (down_ty, up_ty, btn) = match button {
            MouseButton::Left => (K_CG_EVENT_LEFT_MOUSE_DOWN, K_CG_EVENT_LEFT_MOUSE_UP, 0),
            MouseButton::Right => (K_CG_EVENT_RIGHT_MOUSE_DOWN, K_CG_EVENT_RIGHT_MOUSE_UP, 1),
            MouseButton::Middle => (K_CG_EVENT_OTHER_MOUSE_DOWN, K_CG_EVENT_OTHER_MOUSE_UP, 2),
        };
        let flags = modifier_flags_from_modifiers(modifiers);
        let hold_ms = duration_ms.min(5_000);
        let saved_cursor = super::window_target::destination()
            .is_none()
            .then(|| self.cursor_position().ok())
            .flatten();
        let _cleanup = input_cleanup_guard(saved_cursor, modifiers);
        post_mouse_event(K_CG_EVENT_MOUSE_MOVED, pt, 0, flags, None)?;
        for step in 1..=click_count.max(1) {
            post_mouse_event(down_ty, pt, btn, flags, Some(step as i64))?;
            if hold_ms > 0 {
                std::thread::sleep(Duration::from_millis(hold_ms));
            }
            post_mouse_event(up_ty, pt, btn, flags, Some(step as i64))?;
        }
        Ok(())
    }

    fn mouse_move(&self, x: f64, y: f64) -> Result<()> {
        require_accessibility()?;
        post_mouse_event(K_CG_EVENT_MOUSE_MOVED, CGPoint { x, y }, 0, 0, None)
    }

    fn cursor_position(&self) -> Result<(f64, f64)> {
        // SAFETY: CGEventCreate(NULL) returns an owned empty event carrying current cursor location.
        let ev = unsafe { CGEventCreate(std::ptr::null_mut()) };
        if ev.is_null() {
            return Err(AutomationError::ComputerUse(
                "CGEventCreate returned null while querying cursor position".to_string(),
            ));
        }
        let pt = unsafe {
            let loc = CGEventGetLocation(ev);
            CFRelease(ev.cast());
            loc
        };
        Ok((pt.x, pt.y))
    }

    fn type_text(&self, text: &str) -> Result<()> {
        require_accessibility()?;
        if let Some((pid, window)) = super::window_target::chromium_target() {
            if !chromium::is_foreground_window(pid, window)? {
                if chromium::insert(pid, window, text)? {
                    return Ok(());
                }
                chromium::ensure_foreground(pid, window)?;
            }
        }
        dispatch_typed_key_steps(&plan_typed_key_steps(text), post_key_event)
    }

    fn press_key(&self, chord: &KeyChord) -> Result<()> {
        self.press_key_with_options(chord, 0, KeyAction::Press)
    }

    fn press_key_with_options(
        &self,
        chord: &KeyChord,
        duration_ms: u64,
        action: KeyAction,
    ) -> Result<()> {
        require_accessibility()?;
        let keycode = chord.mac_keycode.ok_or_else(|| {
            AutomationError::InvalidArgument(format!(
                "key '{}' has no macOS virtual keycode mapping",
                chord.dom_key
            ))
        })?;
        if let Some((pid, window)) = super::window_target::chromium_target() {
            chromium::ensure_foreground(pid, window)?;
        }
        let _ime_guard =
            ime::should_guard_ime_for_key_chord(chord).then(ime::AsciiInputGuard::acquire);
        let (down_ev, up_evs) = plan_key_events(keycode, chord.modifiers, action);
        if let Some((kc, is_down, fl)) = down_ev {
            post_key_event(kc, is_down, fl, None)?;
            if action == KeyAction::Down {
                self.record_key_down(kc, fl);
            }
        }
        if action == KeyAction::Press && duration_ms > 0 {
            std::thread::sleep(Duration::from_millis(duration_ms.min(5_000)));
        }
        if !up_evs.is_empty() {
            for (kc, is_down, fl) in up_evs {
                post_key_event(kc, is_down, fl, None)?;
            }
            self.record_key_up(keycode);
        }
        Ok(())
    }

    fn scroll(
        &self,
        x: Option<f64>,
        y: Option<f64>,
        direction: ScrollDirection,
        amount: i32,
    ) -> Result<()> {
        self.scroll_with_unit(x, y, direction, amount, ScrollUnit::Line)
    }

    fn scroll_with_unit(
        &self,
        x: Option<f64>,
        y: Option<f64>,
        direction: ScrollDirection,
        amount: i32,
        unit: ScrollUnit,
    ) -> Result<()> {
        require_accessibility()?;
        let saved_cursor =
            (x.is_some() && y.is_some() && super::window_target::destination().is_none())
                .then(|| self.cursor_position().ok())
                .flatten();
        let _cleanup = input_cleanup_guard(saved_cursor, Modifiers::default());
        if let (Some(px), Some(py)) = (x, y) {
            if let Some(target) = super::window_target::target_window() {
                if scroll::try_scroll(target, (px, py), direction, amount, unit)? {
                    return Ok(());
                }
            }
            post_mouse_event(K_CG_EVENT_MOUSE_MOVED, CGPoint { x: px, y: py }, 0, 0, None)?;
        }
        let (cg_unit, delta) = scroll_unit_and_delta(unit, amount);
        let (v, h) = match direction {
            ScrollDirection::Up => (delta, 0),
            ScrollDirection::Down => (-delta, 0),
            ScrollDirection::Left => (0, delta),
            ScrollDirection::Right => (0, -delta),
        };
        let ev = build_scroll_event(cg_unit, v, h);
        if let (Some(px), Some(py)) = (x, y) {
            if !ev.is_null() {
                // A process-directed mouse move does not relocate the physical pointer.
                unsafe { CGEventSetLocation(ev, CGPoint { x: px, y: py }) };
            }
        }
        post_and_release(ev)
    }

    fn drag(&self, from_x: f64, from_y: f64, to_x: f64, to_y: f64) -> Result<()> {
        let abort = AbortSwitch::new();
        self.drag_with_options(
            &[(from_x, from_y), (to_x, to_y)],
            250,
            12,
            Modifiers::default(),
            &abort,
        )
    }

    fn drag_with_options(
        &self,
        path: &[(f64, f64)],
        duration_ms: u64,
        steps: usize,
        modifiers: Modifiers,
        abort: &AbortSwitch,
    ) -> Result<()> {
        require_accessibility()?;
        if path.len() < 2 {
            return Err(AutomationError::InvalidArgument(
                "drag requires at least 2 points".to_string(),
            ));
        }
        abort.check()?;

        let clamped_steps = steps.clamp(2, 120);
        let points = interpolate_drag_path(path, clamped_steps);
        let flags = modifier_flags_from_modifiers(modifiers);
        let _cleanup = input_cleanup_guard(None, modifiers);
        let step_delay = Duration::from_millis(duration_ms.min(10_000) / clamped_steps as u64);

        let mut last = CGPoint {
            x: points[0].0,
            y: points[0].1,
        };
        post_mouse_event(K_CG_EVENT_MOUSE_MOVED, last, 0, flags, None)?;
        post_mouse_event(K_CG_EVENT_LEFT_MOUSE_DOWN, last, 0, flags, None)?;

        for &(px, py) in &points[1..] {
            if let Err(err) = abort.check() {
                let _ = post_mouse_event(K_CG_EVENT_LEFT_MOUSE_UP, last, 0, flags, None);
                return Err(err);
            }
            if !step_delay.is_zero() {
                std::thread::sleep(step_delay);
            }
            last = CGPoint { x: px, y: py };
            post_mouse_event(K_CG_EVENT_LEFT_MOUSE_DRAGGED, last, 0, flags, None)?;
        }
        post_mouse_event(K_CG_EVENT_LEFT_MOUSE_UP, last, 0, flags, None)
    }

    fn drag_start(&self, x: f64, y: f64, modifiers: Modifiers) -> Result<()> {
        require_accessibility()?;
        let flags = modifier_flags_from_modifiers(modifiers);
        self.release_prior_drag_with(|px, py| {
            let _ = post_mouse_event(
                K_CG_EVENT_LEFT_MOUSE_UP,
                CGPoint { x: px, y: py },
                0,
                0,
                None,
            );
        });
        let pt = CGPoint { x, y };
        post_mouse_event(K_CG_EVENT_MOUSE_MOVED, pt, 0, flags, None)?;
        post_mouse_event(K_CG_EVENT_LEFT_MOUSE_DOWN, pt, 0, flags, None)?;
        *self.active_drag.lock() = Some((x, y));
        Ok(())
    }

    fn drag_move(
        &self,
        x: f64,
        y: f64,
        steps: usize,
        duration_ms: u64,
        modifiers: Modifiers,
        abort: &AbortSwitch,
    ) -> Result<()> {
        require_accessibility()?;
        abort.check()?;
        let start = self.active_drag.lock().ok_or_else(|| {
            AutomationError::InvalidArgument("drag_move requires an active drag_start".into())
        })?;
        let points = if steps <= 1 {
            vec![start, (x, y)]
        } else {
            interpolate_drag_path(&[start, (x, y)], steps.clamp(2, 120))
        };
        let flags = modifier_flags_from_modifiers(modifiers);
        let segs = (points.len() - 1).max(1) as u64;
        let step_delay = Duration::from_millis(duration_ms.min(10_000) / segs);
        let mut last = CGPoint {
            x: start.0,
            y: start.1,
        };
        for &(px, py) in &points[1..] {
            if let Err(err) = abort.check() {
                let _ = post_mouse_event(K_CG_EVENT_LEFT_MOUSE_UP, last, 0, flags, None);
                *self.active_drag.lock() = None;
                return Err(err);
            }
            if !step_delay.is_zero() {
                std::thread::sleep(step_delay);
            }
            last = CGPoint { x: px, y: py };
            post_mouse_event(K_CG_EVENT_LEFT_MOUSE_DRAGGED, last, 0, flags, None)?;
        }
        *self.active_drag.lock() = Some((last.x, last.y));
        Ok(())
    }

    fn drag_end(&self, x: f64, y: f64, modifiers: Modifiers) -> Result<()> {
        require_accessibility()?;
        let flags = modifier_flags_from_modifiers(modifiers);
        let _cleanup = input_cleanup_guard(None, modifiers);
        let prev = self.active_drag.lock().take();
        let pt = CGPoint { x, y };
        if let Some((px, py)) = prev {
            if (px - x).abs() > f64::EPSILON || (py - y).abs() > f64::EPSILON {
                let _ = post_mouse_event(K_CG_EVENT_LEFT_MOUSE_DRAGGED, pt, 0, flags, None);
            }
        }
        post_mouse_event(K_CG_EVENT_LEFT_MOUSE_UP, pt, 0, flags, None)
    }

    fn clipboard_get(&self) -> Result<Value> {
        macos_objc::read_pasteboard_summary()
    }

    fn clipboard_get_with_options(&self, include_rich: bool, max_chars: usize) -> Result<Value> {
        macos_objc::read_pasteboard_summary_with_options(include_rich, max_chars)
    }

    fn clipboard_set(&self, text: &str, html: Option<&str>, markdown: Option<&str>) -> Result<()> {
        macos_objc::write_pasteboard_with_fallback(text, html, markdown)
    }

    fn paste(&self, text: &str) -> Result<()> {
        self.paste_rich(text, None, None)
    }

    fn paste_rich(&self, text: &str, html: Option<&str>, markdown: Option<&str>) -> Result<()> {
        let _ = self.paste_rich_with_restore_status(text, html, markdown)?;
        Ok(())
    }

    fn paste_rich_with_restore_status(
        &self,
        text: &str,
        html: Option<&str>,
        markdown: Option<&str>,
    ) -> Result<bool> {
        require_accessibility()?;
        let chord = crate::keymap::parse_key_chord("Super+v")?;
        macos_objc::paste_with_clipboard_restore(text, html, markdown, || self.press_key(&chord))
    }
}

#[cfg(test)]
#[path = "macos_tests.rs"]
mod tests;
