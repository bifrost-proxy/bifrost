use std::collections::HashSet;
use std::ffi::c_void;
use std::hash::{Hash, Hasher};
use std::process::Command;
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
    activate_open_command_args, compute_utf16_selection_range_with_mode, interpolate_drag_path,
    scroll_unit_and_delta, truncate_document_text,
};
use crate::computer::{
    macos_capture, macos_objc, AppSummary, AxQueryOptions, ComputerBackend, DisplayBounds,
    KeyAction, MouseButton, ScreenshotFormat, ScreenshotOutput, ScrollDirection, ScrollUnit,
    WindowSummary,
};
use crate::config::{AutomationError, Result};
use crate::keymap::{KeyChord, Modifiers};
use crate::permissions::macos_is_accessibility_trusted;
use crate::policy::AbortSwitch;

type CGEventRef = *mut c_void;
type CGEventSourceRef = *mut c_void;
type AXUIElementRef = *mut c_void;
type AXValueRef = *mut c_void;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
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

pub struct MacOsComputerBackend {
    ax_handles: Mutex<Vec<OwnedAxRef>>,
    active_drag: Mutex<Option<(f64, f64)>>,
}

impl MacOsComputerBackend {
    pub fn new() -> Self {
        Self {
            ax_handles: Mutex::new(Vec::new()),
            active_drag: Mutex::new(None),
        }
    }

    fn resolve_ax_root(
        &self,
        app: Option<&str>,
        pid: Option<u32>,
        auto_launch: bool,
    ) -> Option<AXUIElementRef> {
        let mut resolved_pid = pid.or_else(|| app.and_then(|a| self.resolve_app_pid(a)));
        if resolved_pid.is_none() && auto_launch {
            if let Some(target_app) = app {
                if self.activate_app(target_app).is_ok() {
                    for _ in 0..15 {
                        std::thread::sleep(Duration::from_millis(100));
                        resolved_pid = self.resolve_app_pid(target_app);
                        if resolved_pid.is_some() {
                            break;
                        }
                    }
                }
            }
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
                    .map(|fm| unsafe { AXUIElementCreateApplication(fm.pid as i32) })?,
            }
        };
        (!root.is_null()).then_some(root)
    }

    fn get_retained_handle(&self, element_index: usize) -> Option<OwnedAxRef> {
        let guard = self.ax_handles.lock();
        let entry = guard.get(element_index.checked_sub(1)?)?;
        (!entry.0.is_null()).then(|| unsafe { OwnedAxRef::retain(entry.0) })
    }

    fn resolve_app_pid(&self, app: &str) -> Option<u32> {
        let needle = app.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return None;
        }
        self.list_windows()
            .ok()?
            .into_iter()
            .find(|w| {
                w.app.to_ascii_lowercase().contains(&needle)
                    || w.bundle_id
                        .as_deref()
                        .is_some_and(|b| b.to_ascii_lowercase().contains(&needle))
            })
            .map(|w| w.pid)
            .or_else(|| {
                macos_objc::running_applications()
                    .into_values()
                    .find(|r| {
                        r.name
                            .as_deref()
                            .is_some_and(|n| n.to_ascii_lowercase().contains(&needle))
                            || r.bundle_id
                                .as_deref()
                                .is_some_and(|b| b.to_ascii_lowercase().contains(&needle))
                    })
                    .map(|r| r.pid)
            })
    }
}

impl Default for MacOsComputerBackend {
    fn default() -> Self {
        Self::new()
    }
}

const K_CG_HID_EVENT_TAP: u32 = 0;
const K_AX_VALUE_CGPOINT_TYPE: i32 = 1;
const K_AX_VALUE_CGSIZE_TYPE: i32 = 2;
const K_AX_VALUE_CFRANGE_TYPE: i32 = 4;

const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
const K_CG_EVENT_RIGHT_MOUSE_UP: u32 = 4;
const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
const K_CG_EVENT_OTHER_MOUSE_DOWN: u32 = 25;
const K_CG_EVENT_OTHER_MOUSE_UP: u32 = 26;

const K_CG_EVENT_FLAG_MASK_SHIFT: u64 = 0x0002_0000;
const K_CG_EVENT_FLAG_MASK_CONTROL: u64 = 0x0004_0000;
const K_CG_EVENT_FLAG_MASK_ALTERNATE: u64 = 0x0008_0000;
const K_CG_EVENT_FLAG_MASK_COMMAND: u64 = 0x0010_0000;
const K_CG_MOUSE_EVENT_CLICK_STATE: u32 = 1;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFEqual(cf1: CFTypeRef, cf2: CFTypeRef) -> u8;
    fn CFHash(cf: CFTypeRef) -> CFHashCode;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventCreate(source: CGEventSourceRef) -> CGEventRef;
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    fn CGEventCreateMouseEvent(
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
    fn CGEventPost(tap: u32, event: CGEventRef);
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFTypeRef,
        value: *mut CFTypeRef,
    ) -> i32;
    fn AXUIElementSetAttributeValue(
        element: AXUIElementRef,
        attribute: CFTypeRef,
        value: CFTypeRef,
    ) -> i32;
    fn AXUIElementPerformAction(element: AXUIElementRef, action: CFTypeRef) -> i32;
    fn AXUIElementCopyActionNames(element: AXUIElementRef, names: *mut CFTypeRef) -> i32;
    fn AXValueCreate(value_type: i32, value_ptr: *const c_void) -> AXValueRef;
    fn AXValueGetValue(value: AXValueRef, value_type: i32, value_ptr: *mut c_void) -> bool;
    fn _AXUIElementGetWindow(element: AXUIElementRef, wid: *mut u32) -> i32;
}

fn require_accessibility() -> Result<()> {
    if !macos_is_accessibility_trusted() {
        return Err(AutomationError::PermissionDenied(
            "macOS Accessibility permission is required. Open System Settings -> Privacy & Security -> Accessibility, or run `bifrost remote setup --install-helper --launch-helper --open` (and check `bifrost computer status`).".to_string(),
        ));
    }
    Ok(())
}

fn ax_copy_attr(element: AXUIElementRef, attr: &str) -> Option<CFTypeRef> {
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

fn ax_string_attr(element: AXUIElementRef, attr: &str) -> Option<String> {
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

fn ax_bool_attr(element: AXUIElementRef, attr: &str) -> Option<bool> {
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

fn ax_bounds(element: AXUIElementRef) -> Option<AxRect> {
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

fn ax_set_bool_attr(element: AXUIElementRef, attr: &str, value: bool) {
    let cf_attr = CFString::new(attr);
    let cf_val = if value {
        CFBoolean::true_value()
    } else {
        CFBoolean::false_value()
    };
    // SAFETY: Valid AXUIElementRef and CoreFoundation string/boolean references.
    unsafe {
        let _ = AXUIElementSetAttributeValue(
            element,
            cf_attr.as_concrete_TypeRef() as CFTypeRef,
            cf_val.as_concrete_TypeRef() as CFTypeRef,
        );
    }
}

fn ax_perform_str_action(element: AXUIElementRef, action: &str) -> bool {
    let cf_action = CFString::new(action);
    // SAFETY: Valid AXUIElementRef and CFStringRef action.
    unsafe { AXUIElementPerformAction(element, cf_action.as_concrete_TypeRef() as CFTypeRef) == 0 }
}

fn ax_element_doc_text(element: AXUIElementRef, max_chars: usize) -> Option<String> {
    ax_string_attr(element, "AXValue")
        .and_then(|s| truncate_document_text(&s, max_chars))
        .or_else(|| {
            ax_string_attr(element, "AXDocument")
                .and_then(|s| truncate_document_text(&s, max_chars))
        })
}

fn find_document_text_in_tree(
    element: AXUIElementRef,
    depth: usize,
    visited: &mut usize,
    visited_refs: &mut HashSet<OwnedAxRef>,
    max_chars: usize,
) -> Option<String> {
    if element.is_null() || depth > 10 || *visited >= 400 {
        return None;
    }
    // SAFETY: Retaining valid non-null AXUIElementRef to break cyclic AX trees (e.g. Chromium).
    if !visited_refs.insert(unsafe { OwnedAxRef::retain(element) }) {
        return None;
    }
    *visited += 1;
    if let Some(role) = ax_string_attr(element, "AXRole") {
        if depth > 0 && role == "AXApplication" {
            return None;
        }
        if matches!(role.as_str(), "AXTextArea" | "AXWebArea") {
            if let Some(text) = ax_element_doc_text(element, max_chars) {
                return Some(text);
            }
        }
    }
    let children_raw = ax_copy_attr(element, "AXChildren")?;
    // SAFETY: Owned CFArray of AXUIElementRef children.
    let children: CFArray<CFType> = unsafe { CFArray::wrap_under_create_rule(children_raw.cast()) };
    for child in children.iter() {
        if let Some(found) = find_document_text_in_tree(
            child.as_CFTypeRef() as AXUIElementRef,
            depth + 1,
            visited,
            visited_refs,
            max_chars,
        ) {
            return Some(found);
        }
    }
    None
}

struct AxWalkState {
    max_depth: usize,
    max_nodes: usize,
    focused_ref: Option<CFTypeRef>,
    focused_index: Option<usize>,
    elements: Vec<AxElement>,
    handles: Vec<OwnedAxRef>,
    visited: HashSet<OwnedAxRef>,
}

fn non_empty(s: &Option<String>) -> bool {
    s.as_deref().is_some_and(|v| !v.trim().is_empty())
}

fn walk_ax(element: AXUIElementRef, depth: usize, state: &mut AxWalkState) {
    if element.is_null() || depth > state.max_depth || state.elements.len() >= state.max_nodes {
        return;
    }
    // SAFETY: Retain element inside `visited` (keyed by CFHash + CFEqual) to prevent cyclic
    // or self-referential AXChildren loops (such as Chromium/Edge AXApplication self-loops).
    if !state.visited.insert(unsafe { OwnedAxRef::retain(element) }) {
        return;
    }

    let role = ax_string_attr(element, "AXRole").unwrap_or_else(|| "AXUnknown".to_string());
    // Chromium/Edge can expose nested AXApplication proxies inside AXChildren even when their
    // underlying CF references differ; an AXApplication is only valid as the depth-0 root.
    if depth > 0 && role == "AXApplication" {
        return;
    }
    let is_app_root = depth == 0 && role == "AXApplication";
    let subrole = ax_string_attr(element, "AXSubrole");
    let title = ax_string_attr(element, "AXTitle");
    let desc = ax_string_attr(element, "AXDescription");
    let value = ax_string_attr(element, "AXValue");
    let placeholder = ax_string_attr(element, "AXPlaceholderValue");
    let selected_text = ax_string_attr(element, "AXSelectedText");
    let mut focused = ax_bool_attr(element, "AXFocused").unwrap_or(false);
    let disabled = ax_bool_attr(element, "AXEnabled").is_some_and(|e| !e);
    let selected = ax_bool_attr(element, "AXSelected").unwrap_or(false);
    let expanded = ax_bool_attr(element, "AXExpanded");
    let name = title.or_else(|| desc.clone());
    let actions = ax_actions(element);
    let bounds = ax_bounds(element);

    let matches_focused_root = state
        .focused_ref
        .is_some_and(|f| unsafe { CFEqual(element.cast(), f) != 0 });
    if matches_focused_root {
        focused = true;
    }

    let interesting = focused
        || !actions.is_empty()
        || non_empty(&name)
        || non_empty(&value)
        || non_empty(&placeholder)
        || non_empty(&selected_text)
        || depth <= 1;

    if interesting {
        let index = state.elements.len() + 1;
        if (matches_focused_root || focused) && state.focused_index.is_none() {
            state.focused_index = Some(index);
        }
        // SAFETY: Retaining valid non-null AXUIElementRef for native AX actions.
        state.handles.push(unsafe { OwnedAxRef::retain(element) });
        state.elements.push(AxElement {
            index,
            depth,
            role,
            subrole,
            name,
            value,
            placeholder,
            description: desc,
            focused,
            disabled,
            selected,
            expanded,
            selected_text,
            actions,
            bounds,
            backend_id: None,
            frame_id: None,
        });
    }

    if depth == state.max_depth || state.elements.len() >= state.max_nodes {
        return;
    }

    if let Some(children_raw) = ax_copy_attr(element, "AXChildren") {
        // SAFETY: Owned CFArray of AXUIElementRef.
        let children: CFArray<CFType> =
            unsafe { CFArray::wrap_under_create_rule(children_raw.cast()) };
        for child in children.iter() {
            if state.elements.len() >= state.max_nodes {
                break;
            }
            walk_ax(child.as_CFTypeRef() as AXUIElementRef, depth + 1, state);
        }
    }
    if is_app_root && state.elements.len() < state.max_nodes {
        if let Some(windows_raw) = ax_copy_attr(element, "AXWindows") {
            // SAFETY: Owned CFArray of AXUIElementRef windows; visited set deduplicates any
            // windows already traversed via AXChildren.
            let windows: CFArray<CFType> =
                unsafe { CFArray::wrap_under_create_rule(windows_raw.cast()) };
            for win in windows.iter() {
                if state.elements.len() >= state.max_nodes {
                    break;
                }
                walk_ax(win.as_CFTypeRef() as AXUIElementRef, depth + 1, state);
            }
        }
    }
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
        CGEventPost(K_CG_HID_EVENT_TAP, event);
        CFRelease(event.cast());
    }
    Ok(())
}

fn post_mouse_event(
    event_type: u32,
    pt: CGPoint,
    btn: u32,
    flags: u64,
    click_state: Option<i64>,
) -> Result<()> {
    // SAFETY: CoreGraphics mouse event creation with optional flags/click state.
    let ev = unsafe { CGEventCreateMouseEvent(std::ptr::null_mut(), event_type, pt, btn) };
    if !ev.is_null() {
        if flags != 0 {
            unsafe { CGEventSetFlags(ev, flags) };
        }
        if let Some(state) = click_state {
            unsafe { CGEventSetIntegerValueField(ev, K_CG_MOUSE_EVENT_CLICK_STATE, state) };
        }
    }
    post_and_release(ev)
}

fn post_key_event(keycode: u16, key_down: bool, flags: u64, unicode: Option<&[u16]>) -> Result<()> {
    // SAFETY: CoreGraphics keyboard event creation with optional flags/unicode payload.
    let ev = unsafe { CGEventCreateKeyboardEvent(std::ptr::null_mut(), keycode, key_down) };
    if !ev.is_null() {
        if flags != 0 {
            unsafe { CGEventSetFlags(ev, flags) };
        }
        if let Some(units) = unicode {
            unsafe { CGEventKeyboardSetUnicodeString(ev, units.len(), units.as_ptr()) };
        }
    }
    post_and_release(ev)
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
        Ok(macos_capture::list_on_screen_windows())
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
        let Some(root) = self.resolve_ax_root(None, None, false) else {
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
        let Some(root) = self.resolve_ax_root(app, pid, false) else {
            return Ok(None);
        };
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
        if let Some((lx, ly)) = self.active_drag.lock().take() {
            if macos_is_accessibility_trusted() {
                let _ = post_mouse_event(
                    K_CG_EVENT_LEFT_MOUSE_UP,
                    CGPoint { x: lx, y: ly },
                    0,
                    0,
                    None,
                );
            }
        }
        macos_objc::end_takeover_session();
    }

    fn activate_app(&self, app: &str) -> Result<()> {
        if macos_objc::activate_running_application(app) {
            return Ok(());
        }
        let mut last_status = None;
        for (flag, arg) in activate_open_command_args(app) {
            let status = Command::new("open").args([flag, arg]).status()?;
            if status.success() {
                return Ok(());
            }
            last_status = Some(status);
        }
        Err(AutomationError::ComputerUse(format!(
            "failed to activate application '{app}': exit {:?}",
            last_status
        )))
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
        require_accessibility()?;

        let windows = self.list_windows().unwrap_or_default();
        let matched_summary = window_id.and_then(|wid| windows.iter().find(|w| w.id == wid));
        let target_pid = matched_summary
            .map(|w| w.pid)
            .or_else(|| app.and_then(|a| self.resolve_app_pid(a)))
            .or_else(|| macos_objc::frontmost_application().map(|a| a.pid))
            .ok_or_else(|| {
                AutomationError::NotFound(format!(
                    "no running application found for window_manage (window_id={window_id:?}, app={app:?})"
                ))
            })?;

        // SAFETY: Creates owned AXUIElementRef for target PID; released before returning.
        let app_ref = unsafe { AXUIElementCreateApplication(target_pid as i32) };
        if app_ref.is_null() {
            return Err(AutomationError::ComputerUse(format!(
                "failed to create AXUIElement for pid {target_pid}"
            )));
        }

        let Some(ax_windows_raw) = ax_copy_attr(app_ref, "AXWindows") else {
            unsafe { CFRelease(app_ref.cast()) };
            return Err(AutomationError::NotFound(format!(
                "application pid {target_pid} exposes no AXWindows"
            )));
        };
        // SAFETY: Owned CFArray of AXUIElementRef windows.
        let ax_windows: CFArray<CFType> =
            unsafe { CFArray::wrap_under_create_rule(ax_windows_raw.cast()) };

        let mut selected: Option<(AXUIElementRef, Option<u64>)> = None;
        if let Some(target_wid) = window_id {
            for win in ax_windows.iter() {
                let win_ref = win.as_CFTypeRef() as AXUIElementRef;
                let mut wnum: u32 = 0;
                // SAFETY: Private Apple SPI returning CGWindowID for an AXUIElement window.
                if unsafe { _AXUIElementGetWindow(win_ref, &mut wnum) } == 0
                    && wnum as u64 == target_wid
                {
                    selected = Some((win_ref, Some(target_wid)));
                    break;
                }
            }
            if selected.is_none() {
                if let Some(summary) = matched_summary {
                    for win in ax_windows.iter() {
                        let win_ref = win.as_CFTypeRef() as AXUIElementRef;
                        if ax_string_attr(win_ref, "AXTitle").as_deref() == Some(&summary.title) {
                            selected = Some((win_ref, Some(target_wid)));
                            break;
                        }
                    }
                }
            }
        }
        if selected.is_none() {
            if let Some(first) = ax_windows.iter().next() {
                let win_ref = first.as_CFTypeRef() as AXUIElementRef;
                let mut wnum: u32 = 0;
                let wid = (unsafe { _AXUIElementGetWindow(win_ref, &mut wnum) } == 0)
                    .then_some(wnum as u64);
                selected = Some((win_ref, wid));
            }
        }

        let Some((win_ref, resolved_wid)) = selected else {
            drop(ax_windows);
            unsafe { CFRelease(app_ref.cast()) };
            return Err(AutomationError::NotFound(format!(
                "no matching AX window found for pid {target_pid}"
            )));
        };

        if focus {
            let _ = macos_objc::activate_running_application_by_pid(target_pid);
            let _ = ax_perform_str_action(win_ref, "AXRaise");
            ax_set_bool_attr(win_ref, "AXMain", true);
        }

        if let (Some(px), Some(py)) = (x, y) {
            let pt = CGPoint { x: px, y: py };
            // SAFETY: Creates owned AXValueRef for CGPoint, sets AXPosition, then releases it.
            unsafe {
                let val = AXValueCreate(K_AX_VALUE_CGPOINT_TYPE, (&pt as *const CGPoint).cast());
                if !val.is_null() {
                    let attr = CFString::new("AXPosition");
                    let _ = AXUIElementSetAttributeValue(
                        win_ref,
                        attr.as_concrete_TypeRef() as CFTypeRef,
                        val as CFTypeRef,
                    );
                    CFRelease(val.cast());
                }
            }
        }

        if let (Some(w), Some(h)) = (width, height) {
            let sz = CGSize {
                width: w,
                height: h,
            };
            // SAFETY: Creates owned AXValueRef for CGSize, sets AXSize, then releases it.
            unsafe {
                let val = AXValueCreate(K_AX_VALUE_CGSIZE_TYPE, (&sz as *const CGSize).cast());
                if !val.is_null() {
                    let attr = CFString::new("AXSize");
                    let _ = AXUIElementSetAttributeValue(
                        win_ref,
                        attr.as_concrete_TypeRef() as CFTypeRef,
                        val as CFTypeRef,
                    );
                    CFRelease(val.cast());
                }
            }
        }

        match action {
            Some("minimize") => ax_set_bool_attr(win_ref, "AXMinimized", true),
            Some("fullscreen") => ax_set_bool_attr(win_ref, "AXFullScreen", true),
            Some("close") => {
                if let Some(btn_raw) = ax_copy_attr(win_ref, "AXCloseButton") {
                    let _ = ax_perform_str_action(btn_raw as AXUIElementRef, "AXPress");
                    // SAFETY: Releases owned AXCloseButton reference.
                    unsafe { CFRelease(btn_raw) };
                }
            }
            _ => {}
        }

        let updated_bounds = ax_bounds(win_ref);
        let title = ax_string_attr(win_ref, "AXTitle");
        drop(ax_windows);
        unsafe { CFRelease(app_ref.cast()) };

        Ok(json!({
            "window": {
                "window_id": resolved_wid.or(window_id),
                "pid": target_pid,
                "title": title,
                "focused": focus,
                "action": action,
                "bounds": updated_bounds,
            }
        }))
    }

    fn get_ax_tree(
        &self,
        app: Option<&str>,
        pid: Option<u32>,
        opts: AxQueryOptions,
    ) -> Result<AxSnapshot> {
        require_accessibility()?;

        let Some(root) = self.resolve_ax_root(app, pid, opts.auto_launch) else {
            self.ax_handles.lock().clear();
            return Ok(AxSnapshot {
                app: app.map(str::to_string),
                ..Default::default()
            });
        };

        // Best-effort enable full accessibility tree for Chromium/Electron/Feishu/VSCode/Slack.
        ax_set_bool_attr(root, "AXEnhancedUserInterface", true);

        let focused_ref = ax_copy_attr(root, "AXFocusedUIElement");
        let app_title = ax_string_attr(root, "AXTitle").or_else(|| app.map(str::to_string));

        let mut walk_state = AxWalkState {
            max_depth: opts.max_depth.clamp(1, 32),
            max_nodes: opts.max_nodes.clamp(10, 3000),
            focused_ref,
            focused_index: None,
            elements: Vec::new(),
            handles: Vec::new(),
            visited: HashSet::new(),
        };
        walk_ax(root, 0, &mut walk_state);

        if let Some(f) = focused_ref {
            unsafe { CFRelease(f) };
        }
        unsafe { CFRelease(root.cast()) };

        *self.ax_handles.lock() = walk_state.handles;
        Ok(AxSnapshot {
            title: app_title.clone(),
            url: None,
            app: app_title,
            focused_element: walk_state.focused_index,
            elements: walk_state.elements,
        })
    }

    fn ax_press(&self, element_index: usize) -> Result<bool> {
        self.ax_perform_action(element_index, "AXPress")
    }

    fn ax_perform_action(&self, element_index: usize, action: &str) -> Result<bool> {
        require_accessibility()?;
        let Some(handle) = self.get_retained_handle(element_index) else {
            return Ok(false);
        };
        Ok(ax_perform_str_action(handle.0, action))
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
            return Ok(false);
        };
        let current = ax_string_attr(handle.0, "AXValue").unwrap_or_default();
        let Some((loc, len)) = compute_utf16_selection_range_with_mode(
            &current,
            text,
            prefix,
            suffix,
            start,
            length,
            selection_type,
        ) else {
            return Ok(false);
        };
        let range = CFRangeC {
            location: loc as isize,
            length: len as isize,
        };
        // SAFETY: Creates owned AXValueRef for CFRange, sets AXSelectedTextRange, and releases it.
        Ok(unsafe {
            let ax_val = AXValueCreate(K_AX_VALUE_CFRANGE_TYPE, (&range as *const CFRangeC).cast());
            if ax_val.is_null() {
                return Ok(false);
            }
            let attr = CFString::new("AXSelectedTextRange");
            let rc = AXUIElementSetAttributeValue(
                handle.0,
                attr.as_concrete_TypeRef() as CFTypeRef,
                ax_val as CFTypeRef,
            );
            CFRelease(ax_val.cast());
            rc == 0
        })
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
        let windows = self.list_windows().unwrap_or_default();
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
        for ch in text.chars() {
            let mut buf = [0u16; 2];
            let units = ch.encode_utf16(&mut buf);
            post_key_event(0, true, 0, Some(units))?;
            post_key_event(0, false, 0, Some(units))?;
        }
        Ok(())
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
        let flags = modifier_flags_from_modifiers(chord.modifiers);
        if matches!(action, KeyAction::Press | KeyAction::Down) {
            post_key_event(keycode, true, flags, None)?;
        }
        if action == KeyAction::Press && duration_ms > 0 {
            std::thread::sleep(Duration::from_millis(duration_ms.min(5_000)));
        }
        if matches!(action, KeyAction::Press | KeyAction::Up) {
            post_key_event(keycode, false, flags, None)?;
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
        if let (Some(px), Some(py)) = (x, y) {
            post_mouse_event(K_CG_EVENT_MOUSE_MOVED, CGPoint { x: px, y: py }, 0, 0, None)?;
        }
        let (cg_unit, delta) = scroll_unit_and_delta(unit, amount);
        let (v, h) = match direction {
            ScrollDirection::Up => (delta, 0),
            ScrollDirection::Down => (-delta, 0),
            ScrollDirection::Left => (0, delta),
            ScrollDirection::Right => (0, -delta),
        };
        let ev = unsafe { CGEventCreateScrollWheelEvent(std::ptr::null_mut(), cg_unit, 2, v, h) };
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

    fn clipboard_set(&self, text: &str, html: Option<&str>, markdown: Option<&str>) -> Result<()> {
        macos_objc::write_pasteboard_with_fallback(text, html, markdown)
    }

    fn paste(&self, text: &str) -> Result<()> {
        self.paste_rich(text, None, None)
    }

    fn paste_rich(&self, text: &str, html: Option<&str>, markdown: Option<&str>) -> Result<()> {
        require_accessibility()?;
        let chord = crate::keymap::parse_key_chord("Super+v")?;
        macos_objc::paste_with_clipboard_restore(text, html, markdown, || self.press_key(&chord))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_window_and_app_listing_succeeds_safely() {
        let backend = MacOsComputerBackend::new();
        let windows = backend.list_windows().expect("list_windows");
        let apps = backend.list_apps().expect("list_apps");
        assert!(apps.len() <= windows.len());
        let displays = backend.list_displays().expect("list_displays");
        assert!(!displays.is_empty());
        let (cx, cy) = backend.cursor_position().expect("cursor_position");
        assert!(cx.is_finite() && cy.is_finite());
        let _ = backend.frontmost_app().expect("frontmost");
        let _ = backend.is_screen_locked();
        let _ = backend.list_installed_apps().expect("installed_apps");
        let _ = backend.ui_busy_and_signature().expect("ui_busy");
        let sw = AbortSwitch::new();
        backend.on_takeover_start(&sw);
        backend.on_takeover_end();
        assert_eq!(
            truncate_document_text("hello world", 5).as_deref(),
            Some("hello")
        );
        assert_eq!(truncate_document_text("   ", 5), None);
        assert_eq!(truncate_document_text("hello", 0), None);
    }

    #[test]
    fn macos_modifier_flags_maps_all_modifiers() {
        let chord = crate::keymap::parse_key_chord("Ctrl+Alt+Shift+Super+c").unwrap();
        assert_eq!(
            modifier_flags_from_modifiers(chord.modifiers),
            K_CG_EVENT_FLAG_MASK_CONTROL
                | K_CG_EVENT_FLAG_MASK_ALTERNATE
                | K_CG_EVENT_FLAG_MASK_SHIFT
                | K_CG_EVENT_FLAG_MASK_COMMAND
        );
    }

    #[test]
    fn owned_ax_ref_and_walk_ax_deduplicate_cyclic_elements() {
        let pid = std::process::id() as i32;
        // SAFETY: Creating valid owned CoreFoundation AXUIElementRefs for current process + system-wide.
        let raw_a = unsafe { AXUIElementCreateApplication(pid) };
        let raw_b = unsafe { AXUIElementCreateApplication(pid) };
        let raw_sys = unsafe { AXUIElementCreateSystemWide() };
        assert!(!raw_a.is_null() && !raw_b.is_null() && !raw_sys.is_null());

        let ref_a = OwnedAxRef(raw_a);
        let ref_b = OwnedAxRef(raw_b);
        let ref_sys = OwnedAxRef(raw_sys);

        // Two independently created AXUIElementRefs for the same PID must hash and compare equal.
        assert_eq!(ref_a, ref_b);
        assert_ne!(ref_a, ref_sys);
        let null_a = OwnedAxRef(std::ptr::null_mut());
        let null_b = OwnedAxRef(std::ptr::null_mut());
        assert_eq!(null_a, null_b);
        assert_ne!(null_a, ref_a);
        assert_ne!(ref_a, null_a);

        let mut set = HashSet::new();
        assert!(set.insert(OwnedAxRef(std::ptr::null_mut())));
        assert!(set.insert(unsafe { OwnedAxRef::retain(ref_a.0) }));
        assert!(
            !set.insert(unsafe { OwnedAxRef::retain(ref_b.0) }),
            "CFEqual AXUIElementRef must be deduplicated in HashSet"
        );
        assert!(set.insert(unsafe { OwnedAxRef::retain(ref_sys.0) }));
        assert_eq!(set.len(), 3);

        // walk_ax ignores null and skips already-visited elements (breaking self-loops).
        let mut walk_state = AxWalkState {
            max_depth: 3,
            max_nodes: 50,
            focused_ref: None,
            focused_index: None,
            elements: Vec::new(),
            handles: Vec::new(),
            visited: HashSet::new(),
        };
        walk_ax(std::ptr::null_mut(), 0, &mut walk_state);
        assert!(walk_state.elements.is_empty());

        walk_ax(ref_a.0, 0, &mut walk_state);
        let count_after_first = walk_state.elements.len();
        assert!(count_after_first >= 1);
        // Re-entering with a distinct CF handle for the same AXApplication must be skipped.
        walk_ax(ref_b.0, 1, &mut walk_state);
        assert_eq!(walk_state.elements.len(), count_after_first);

        // find_document_text_in_tree also skips already-visited refs without incrementing visit count.
        let mut doc_visited_count = 0usize;
        let mut doc_visited_refs = HashSet::new();
        doc_visited_refs.insert(unsafe { OwnedAxRef::retain(ref_a.0) });
        assert_eq!(
            find_document_text_in_tree(
                ref_b.0,
                0,
                &mut doc_visited_count,
                &mut doc_visited_refs,
                256
            ),
            None
        );
        assert_eq!(doc_visited_count, 0);
        assert_eq!(
            find_document_text_in_tree(
                std::ptr::null_mut(),
                0,
                &mut doc_visited_count,
                &mut doc_visited_refs,
                256
            ),
            None
        );

        // Exercise screenshot_with_options & screenshot_with_format dispatch safely (passes with or without Screen Recording permission).
        let backend = MacOsComputerBackend::new();
        let _ = backend.screenshot_with_options(None, Some(999), false, 320, &[]);
        let _ =
            backend.screenshot_with_format(None, Some(999), false, ScreenshotFormat::Png, 320, &[]);
    }
}
