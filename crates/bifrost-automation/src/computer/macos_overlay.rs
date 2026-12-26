use std::ffi::{c_char, c_void, CString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use parking_lot::RwLock;
use tracing::debug;

use crate::computer::helper_protocol::CuaHelperClient;
use crate::computer::macos_capture::main_display_bounds;
use crate::computer::{MouseButton, ScrollUnit};

pub(crate) fn mouse_button_name(button: MouseButton) -> &'static str {
    match button {
        MouseButton::Left => "left",
        MouseButton::Right => "right",
        MouseButton::Middle => "middle",
    }
}

pub(crate) const K_CG_SCROLL_EVENT_UNIT_PIXEL: u32 = 0;
pub(crate) const K_CG_SCROLL_EVENT_UNIT_LINE: u32 = 1;

/// Computes `open` invocation argument pairs (`-b` first for bundle IDs, falling back to `-a`).
pub(crate) fn activate_open_command_args(app: &str) -> Vec<(&'static str, &str)> {
    let trimmed = app.trim();
    if trimmed.contains('.') {
        vec![("-b", trimmed), ("-a", trimmed)]
    } else {
        vec![("-a", trimmed)]
    }
}

/// Maps `ScrollUnit` and requested amount into CoreGraphics `(units, delta)`.
pub(crate) fn scroll_unit_and_delta(unit: ScrollUnit, amount: i32) -> (u32, i32) {
    let base = amount.abs().max(1);
    match unit {
        ScrollUnit::Pixel => (K_CG_SCROLL_EVENT_UNIT_PIXEL, base),
        ScrollUnit::Line => (K_CG_SCROLL_EVENT_UNIT_LINE, base),
        ScrollUnit::Page => (K_CG_SCROLL_EVENT_UNIT_LINE, base.saturating_mul(12)),
    }
}

/// Computes a UTF-16 `(location, length)` range for `AXSelectedTextRange`, honoring
/// `selection_type` (`"select"` default, `"cursor_before"`, `"cursor_after"`).
pub(crate) fn compute_utf16_selection_range_with_mode(
    current: &str,
    text: Option<&str>,
    prefix: Option<&str>,
    suffix: Option<&str>,
    start: Option<usize>,
    length: Option<usize>,
    selection_type: Option<&str>,
) -> Option<(usize, usize)> {
    let (loc, len) = if let Some(s) = start {
        let total = current.encode_utf16().count();
        let loc: usize = current.chars().take(s).map(char::len_utf16).sum();
        let len = match length {
            Some(l) => current.chars().skip(s).take(l).map(char::len_utf16).sum(),
            None => total.saturating_sub(loc),
        };
        (loc, len)
    } else if let Some(needle) = text {
        let p = prefix.unwrap_or("");
        let s = suffix.unwrap_or("");
        let full = format!("{p}{needle}{s}");
        let byte_pos = current.find(&full)?;
        let target_start = byte_pos + p.len();
        let target_end = target_start + needle.len();
        (
            current[..target_start].encode_utf16().count(),
            current[target_start..target_end].encode_utf16().count(),
        )
    } else {
        (0, current.encode_utf16().count())
    };

    match selection_type.unwrap_or("select") {
        "cursor_before" => Some((loc, 0)),
        "cursor_after" => Some((loc.saturating_add(len), 0)),
        _ => Some((loc, len)),
    }
}

/// Generates `steps + 1` smoothly interpolated points along a polyline path.
pub(crate) fn interpolate_drag_path(path: &[(f64, f64)], steps: usize) -> Vec<(f64, f64)> {
    if path.len() < 2 {
        return path.to_vec();
    }
    let total_steps = steps.clamp(2, 120);
    let seg_lens: Vec<f64> = path
        .windows(2)
        .map(|p| (p[1].0 - p[0].0).hypot(p[1].1 - p[0].1))
        .collect();
    let total_len: f64 = seg_lens.iter().sum();
    if total_len <= f64::EPSILON {
        return vec![path[path.len() - 1]; total_steps + 1];
    }

    let mut out = Vec::with_capacity(total_steps + 1);
    out.push(path[0]);
    for step in 1..total_steps {
        let target = total_len * (step as f64 / total_steps as f64);
        let mut acc = 0.0;
        let mut pt = path[path.len() - 1];
        for (i, &seg) in seg_lens.iter().enumerate() {
            if acc + seg >= target && seg > 0.0 {
                let t = ((target - acc) / seg).clamp(0.0, 1.0);
                pt = (
                    path[i].0 + (path[i + 1].0 - path[i].0) * t,
                    path[i].1 + (path[i + 1].1 - path[i].1) * t,
                );
                break;
            }
            acc += seg;
        }
        out.push(pt);
    }
    out.push(path[path.len() - 1]);
    out
}

pub(crate) fn truncate_document_text(text: &str, max_chars: usize) -> Option<String> {
    if max_chars == 0 || text.trim().is_empty() {
        return None;
    }
    Some(text.chars().take(max_chars).collect())
}

type ObjcId = *mut c_void;
type ObjcClass = *mut c_void;
type ObjcSel = *mut c_void;

pub(crate) const HUD_TEXT: &str = "● Bifrost Remote Control Active — Press Esc to Stop";

const NS_UTF8_STRING_ENCODING: usize = 4;
const NS_WINDOW_STYLE_MASK_BORDERLESS: usize = 0;
const NS_BACKING_STORE_BUFFERED: usize = 2;
const NS_STATUS_WINDOW_LEVEL: isize = 25;
const NS_TEXT_ALIGNMENT_CENTER: isize = 1;
const NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES: usize = 1 << 0;
const NS_WINDOW_COLLECTION_BEHAVIOR_STATIONARY: usize = 1 << 4;
const NS_WINDOW_COLLECTION_BEHAVIOR_IGNORES_CYCLE: usize = 1 << 6;
const NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY: usize = 1 << 8;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct NSPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct NSSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct NSRect {
    origin: NSPoint,
    size: NSSize,
}

#[link(name = "objc", kind = "dylib")]
extern "C" {
    fn objc_getClass(name: *const c_char) -> ObjcClass;
    fn sel_registerName(name: *const c_char) -> ObjcSel;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

#[link(name = "AppKit", kind = "framework")]
extern "C" {
    static NSApp: ObjcId;
}

extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_async_f(
        queue: *const c_void,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
}

static HUD_ACTIVE: AtomicBool = AtomicBool::new(false);
static HUD_WINDOW: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ACTIVE_DATA_DIR: RwLock<Option<PathBuf>> = RwLock::new(None);

/// Registers the active Bifrost data directory so takeover HUD and virtual cursor updates
/// can be routed to a running `Bifrost Computer Use.app` helper.
pub fn set_active_data_dir(dir: &Path) {
    *ACTIVE_DATA_DIR.write() = Some(dir.to_path_buf());
}

/// Returns the currently registered Bifrost data directory, if any.
pub fn active_data_dir() -> Option<PathBuf> {
    ACTIVE_DATA_DIR.read().clone()
}

fn resolve_data_dir(explicit: Option<&Path>) -> Option<PathBuf> {
    explicit.map(Path::to_path_buf).or_else(active_data_dir)
}

struct AutoreleasePool(*mut c_void);

impl AutoreleasePool {
    fn new() -> Self {
        // SAFETY: Balanced with objc_autoreleasePoolPop in Drop.
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}

impl Drop for AutoreleasePool {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Token came from objc_autoreleasePoolPush on this thread.
            unsafe { objc_autoreleasePoolPop(self.0) };
        }
    }
}

fn get_class(name: &str) -> ObjcClass {
    let Ok(cstr) = CString::new(name) else {
        return std::ptr::null_mut();
    };
    // SAFETY: Null-terminated ASCII class name passed to libobjc.
    unsafe { objc_getClass(cstr.as_ptr()) }
}

fn get_sel(name: &str) -> ObjcSel {
    let Ok(cstr) = CString::new(name) else {
        return std::ptr::null_mut();
    };
    // SAFETY: Null-terminated ASCII selector name passed to libobjc.
    unsafe { sel_registerName(cstr.as_ptr()) }
}

unsafe fn msg_id0(obj: ObjcId, sel: ObjcSel) -> ObjcId {
    let f: extern "C" fn(ObjcId, ObjcSel) -> ObjcId =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel)
}

unsafe fn msg_bool0(obj: ObjcId, sel: ObjcSel) -> bool {
    let f: extern "C" fn(ObjcId, ObjcSel) -> i8 =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel) != 0
}

unsafe fn msg_void0(obj: ObjcId, sel: ObjcSel) {
    let f: extern "C" fn(ObjcId, ObjcSel) = std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel);
}

unsafe fn msg_void_bool(obj: ObjcId, sel: ObjcSel, val: bool) {
    let f: extern "C" fn(ObjcId, ObjcSel, i8) = std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, i8::from(val));
}

unsafe fn msg_void_isize(obj: ObjcId, sel: ObjcSel, val: isize) {
    let f: extern "C" fn(ObjcId, ObjcSel, isize) =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, val);
}

unsafe fn msg_void_usize(obj: ObjcId, sel: ObjcSel, val: usize) {
    let f: extern "C" fn(ObjcId, ObjcSel, usize) =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, val);
}

unsafe fn msg_void_f64(obj: ObjcId, sel: ObjcSel, val: f64) {
    let f: extern "C" fn(ObjcId, ObjcSel, f64) = std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, val);
}

unsafe fn msg_void_id(obj: ObjcId, sel: ObjcSel, arg: ObjcId) {
    let f: extern "C" fn(ObjcId, ObjcSel, ObjcId) =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, arg);
}

unsafe fn msg_id_rect(obj: ObjcId, sel: ObjcSel, rect: NSRect) -> ObjcId {
    let f: extern "C" fn(ObjcId, ObjcSel, NSRect) -> ObjcId =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, rect)
}

unsafe fn msg_id_window_init(
    obj: ObjcId,
    sel: ObjcSel,
    rect: NSRect,
    style: usize,
    backing: usize,
    defer: bool,
) -> ObjcId {
    let f: extern "C" fn(ObjcId, ObjcSel, NSRect, usize, usize, i8) -> ObjcId =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, rect, style, backing, i8::from(defer))
}

unsafe fn msg_id_rgba(obj: ObjcId, sel: ObjcSel, r: f64, g: f64, b: f64, a: f64) -> ObjcId {
    let f: extern "C" fn(ObjcId, ObjcSel, f64, f64, f64, f64) -> ObjcId =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, r, g, b, a)
}

unsafe fn msg_id_f64_f64(obj: ObjcId, sel: ObjcSel, a: f64, b: f64) -> ObjcId {
    let f: extern "C" fn(ObjcId, ObjcSel, f64, f64) -> ObjcId =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, a, b)
}

unsafe fn rust_to_nsstring(s: &str) -> ObjcId {
    let cls = get_class("NSString");
    if cls.is_null() {
        return std::ptr::null_mut();
    }
    let alloc = msg_id0(cls, get_sel("alloc"));
    if alloc.is_null() {
        return std::ptr::null_mut();
    }
    let f: extern "C" fn(ObjcId, ObjcSel, *const u8, usize, usize) -> ObjcId =
        std::mem::transmute(objc_msgSend as *const c_void);
    let init = f(
        alloc,
        get_sel("initWithBytes:length:encoding:"),
        s.as_ptr(),
        s.len(),
        NS_UTF8_STRING_ENCODING,
    );
    if init.is_null() {
        return std::ptr::null_mut();
    }
    msg_id0(init, get_sel("autorelease"))
}

/// Computes the AppKit bottom-left origin `(x, y, width, height)` for the top-center HUD pill.
pub(crate) fn compute_hud_pill_frame(
    screen_x: f64,
    screen_y: f64,
    screen_w: f64,
    screen_h: f64,
) -> (f64, f64, f64, f64) {
    let pill_w = 430.0_f64.min((screen_w - 32.0).max(240.0));
    let pill_h = 34.0;
    let x = screen_x + (screen_w - pill_w) * 0.5;
    let y = screen_y + (screen_h - pill_h - 42.0).max(12.0);
    (x, y, pill_w, pill_h)
}

pub(crate) fn is_overlay_disabled() -> bool {
    cfg!(test)
        || std::env::var("BIFROST_DISABLE_TAKEOVER_OVERLAY")
            .as_deref()
            .is_ok_and(|v| v == "1")
}

fn is_main_thread() -> bool {
    let cls = get_class("NSThread");
    if cls.is_null() {
        return false;
    }
    // SAFETY: Standard Foundation +[NSThread isMainThread] class method.
    unsafe { msg_bool0(cls, get_sel("isMainThread")) }
}

fn is_appkit_main_loop_running() -> bool {
    // SAFETY: Reading AppKit's global NSApp pointer; only message-sends when non-null.
    unsafe { !NSApp.is_null() && msg_bool0(NSApp, get_sel("isRunning")) }
}

/// Must ONLY be called on the main thread with an initialized AppKit environment.
unsafe fn apply_native_hud_on_main_thread(active: bool) {
    let _pool = AutoreleasePool::new();
    if !active {
        let win = HUD_WINDOW.load(Ordering::SeqCst);
        if !win.is_null() {
            msg_void_id(win, get_sel("orderOut:"), std::ptr::null_mut());
        }
        return;
    }

    let mut win = HUD_WINDOW.load(Ordering::SeqCst);
    if win.is_null() {
        let (sx, sy, sw, sh) = main_display_bounds();
        let (px, py, pw, ph) = compute_hud_pill_frame(sx, sy, sw, sh);
        let frame = NSRect {
            origin: NSPoint { x: px, y: py },
            size: NSSize {
                width: pw,
                height: ph,
            },
        };
        let win_cls = get_class("NSWindow");
        let color_cls = get_class("NSColor");
        let tf_cls = get_class("NSTextField");
        let font_cls = get_class("NSFont");
        if win_cls.is_null() || color_cls.is_null() || tf_cls.is_null() {
            return;
        }
        let alloc = msg_id0(win_cls, get_sel("alloc"));
        win = msg_id_window_init(
            alloc,
            get_sel("initWithContentRect:styleMask:backing:defer:"),
            frame,
            NS_WINDOW_STYLE_MASK_BORDERLESS,
            NS_BACKING_STORE_BUFFERED,
            false,
        );
        if win.is_null() {
            return;
        }
        msg_void_bool(win, get_sel("setReleasedWhenClosed:"), false);
        msg_void_isize(win, get_sel("setLevel:"), NS_STATUS_WINDOW_LEVEL);
        msg_void_bool(win, get_sel("setIgnoresMouseEvents:"), true);
        msg_void_bool(win, get_sel("setOpaque:"), false);
        msg_void_bool(win, get_sel("setHasShadow:"), true);
        let clear = msg_id0(color_cls, get_sel("clearColor"));
        if !clear.is_null() {
            msg_void_id(win, get_sel("setBackgroundColor:"), clear);
        }
        let behavior = NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES
            | NS_WINDOW_COLLECTION_BEHAVIOR_STATIONARY
            | NS_WINDOW_COLLECTION_BEHAVIOR_IGNORES_CYCLE
            | NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY;
        msg_void_usize(win, get_sel("setCollectionBehavior:"), behavior);

        let content = msg_id0(win, get_sel("contentView"));
        if !content.is_null() {
            msg_void_bool(content, get_sel("setWantsLayer:"), true);
            let layer = msg_id0(content, get_sel("layer"));
            if !layer.is_null() {
                msg_void_f64(layer, get_sel("setCornerRadius:"), ph * 0.5);
                msg_void_bool(layer, get_sel("setMasksToBounds:"), true);
                let bg = msg_id_rgba(
                    color_cls,
                    get_sel("colorWithSRGBRed:green:blue:alpha:"),
                    0.08,
                    0.09,
                    0.12,
                    0.86,
                );
                if !bg.is_null() {
                    let cg_bg = msg_id0(bg, get_sel("CGColor"));
                    if !cg_bg.is_null() {
                        msg_void_id(layer, get_sel("setBackgroundColor:"), cg_bg);
                    }
                }
            }
            let label_frame = NSRect {
                origin: NSPoint { x: 12.0, y: 7.0 },
                size: NSSize {
                    width: (pw - 24.0).max(100.0),
                    height: 20.0,
                },
            };
            let tf = msg_id_rect(
                msg_id0(tf_cls, get_sel("alloc")),
                get_sel("initWithFrame:"),
                label_frame,
            );
            if !tf.is_null() {
                msg_void_bool(tf, get_sel("setEditable:"), false);
                msg_void_bool(tf, get_sel("setSelectable:"), false);
                msg_void_bool(tf, get_sel("setBezeled:"), false);
                msg_void_bool(tf, get_sel("setDrawsBackground:"), false);
                msg_void_isize(tf, get_sel("setAlignment:"), NS_TEXT_ALIGNMENT_CENTER);
                let white = msg_id0(color_cls, get_sel("whiteColor"));
                if !white.is_null() {
                    msg_void_id(tf, get_sel("setTextColor:"), white);
                }
                if !font_cls.is_null() {
                    let font =
                        msg_id_f64_f64(font_cls, get_sel("systemFontOfSize:weight:"), 13.0, 0.23);
                    if !font.is_null() {
                        msg_void_id(tf, get_sel("setFont:"), font);
                    }
                }
                let ns_text = rust_to_nsstring(HUD_TEXT);
                if !ns_text.is_null() {
                    msg_void_id(tf, get_sel("setStringValue:"), ns_text);
                }
                msg_void_id(content, get_sel("addSubview:"), tf);
                msg_void0(tf, get_sel("release"));
            }
        }
        HUD_WINDOW.store(win, Ordering::SeqCst);
    }

    if !win.is_null() {
        msg_void0(win, get_sel("orderFrontRegardless"));
    }
}

extern "C" fn main_queue_hud_work(ctx: *mut c_void) {
    let active = !ctx.is_null();
    // SAFETY: Dispatched onto libdispatch main queue (main thread).
    unsafe { apply_native_hud_on_main_thread(active) };
}

fn spawn_fallback_notification() {
    let _ = std::thread::Builder::new()
        .name("bifrost-cua-banner".to_string())
        .spawn(|| {
            let script =
                format!(r#"display notification "{HUD_TEXT}" with title "Bifrost Remote Control""#);
            let _ = Command::new("osascript")
                .args(["-e", &script])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        });
}

pub(super) static HELPER_OWNS_OVERLAY: AtomicBool = AtomicBool::new(false);

/// Shows or hides the persistent native macOS takeover overlay.
///
/// Prefers delegating to the running `Bifrost Computer Use.app` helper (full-screen glowing
/// border + top status pill + virtual cursor), falling back to the inline AppKit HUD pill
/// or macOS notification when no helper is active.
///
/// Strictly a no-op under `cfg!(test)` or when `BIFROST_DISABLE_TAKEOVER_OVERLAY=1`.
/// Never invokes AppKit `NSWindow` APIs off the main thread.
pub fn show_takeover_hud(active: bool) {
    if HELPER_OWNS_OVERLAY.load(Ordering::Relaxed) || is_overlay_disabled() {
        return;
    }
    if active {
        if HUD_ACTIVE.swap(true, Ordering::SeqCst) {
            return;
        }
    } else if !HUD_ACTIVE.swap(false, Ordering::SeqCst) {
        return;
    }

    if let Some(dir) = active_data_dir() {
        if let Some(client) = CuaHelperClient::connect(&dir) {
            let res = if active {
                client.overlay_show()
            } else {
                client.overlay_hide()
            };
            if res.is_ok() {
                debug!(active, "routed macOS takeover overlay to CUA helper app");
                return;
            }
        }
    }

    if is_main_thread() {
        // SAFETY: Verified we are executing on the AppKit main thread.
        unsafe { apply_native_hud_on_main_thread(active) };
        debug!(active, "updated native macOS takeover HUD on main thread");
        return;
    }

    if is_appkit_main_loop_running() {
        let ctx = if active {
            std::ptr::dangling_mut::<c_void>()
        } else {
            std::ptr::null_mut()
        };
        // SAFETY: Dispatches HUD update onto the active main queue runloop.
        unsafe {
            dispatch_async_f(
                std::ptr::addr_of!(_dispatch_main_q),
                ctx,
                main_queue_hud_work,
            );
        }
        debug!(active, "dispatched native macOS takeover HUD to main queue");
        return;
    }

    // CLI / daemon mode without an active AppKit main runloop: never call NSWindow off-main.
    if active {
        spawn_fallback_notification();
    }
}

/// Sends a fire-and-forget virtual cursor move notification to `Bifrost Computer Use.app`.
/// Strictly a no-op under `cfg!(test)` or when overlays are disabled.
pub fn notify_cursor_move(data_dir: Option<&Path>, x: f64, y: f64) {
    if is_overlay_disabled() {
        return;
    }
    if let Some(dir) = resolve_data_dir(data_dir) {
        if let Some(client) = CuaHelperClient::connect(&dir) {
            let _ = client.cursor_move(x, y);
        }
    }
}

/// Sends a fire-and-forget virtual cursor click + ripple notification to `Bifrost Computer Use.app`.
/// Strictly a no-op under `cfg!(test)` or when overlays are disabled.
pub fn notify_cursor_click(data_dir: Option<&Path>, x: f64, y: f64, button: &str) {
    if is_overlay_disabled() {
        return;
    }
    if let Some(dir) = resolve_data_dir(data_dir) {
        if let Some(client) = CuaHelperClient::connect(&dir) {
            let _ = client.cursor_click(x, y, button);
        }
    }
}

/// Sends a fire-and-forget virtual cursor drag notification to `Bifrost Computer Use.app`.
/// Strictly a no-op under `cfg!(test)` or when overlays are disabled.
pub fn notify_cursor_drag(data_dir: Option<&Path>, x: f64, y: f64) {
    if is_overlay_disabled() {
        return;
    }
    if let Some(dir) = resolve_data_dir(data_dir) {
        if let Some(client) = CuaHelperClient::connect(&dir) {
            let _ = client.cursor_drag(x, y);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hud_pill_frame_centers_at_top_of_display_and_clamps_small_screens() {
        let (x, y, w, h) = compute_hud_pill_frame(0.0, 0.0, 1512.0, 982.0);
        assert_eq!(w, 430.0);
        assert_eq!(h, 34.0);
        assert!((x - 541.0).abs() < 1e-6);
        assert!((y - 906.0).abs() < 1e-6);

        // Narrow display clamps width cleanly without overflowing margins.
        let (nx, ny, nw, nh) = compute_hud_pill_frame(-320.0, 0.0, 320.0, 200.0);
        assert_eq!(nw, 288.0);
        assert_eq!(nh, 34.0);
        assert!((nx - (-304.0)).abs() < 1e-6);
        assert!((ny - 124.0).abs() < 1e-6);

        // Overlay is strictly disabled under #[cfg(test)] and show_takeover_hud is a safe no-op.
        assert!(is_overlay_disabled());
        assert!(HUD_TEXT.contains("Press Esc to Stop"));
        let dir = PathBuf::from("/tmp/bifrost-cua-overlay-test");
        set_active_data_dir(&dir);
        assert_eq!(active_data_dir(), Some(dir.clone()));
        assert_eq!(resolve_data_dir(None), Some(dir.clone()));
        assert_eq!(
            resolve_data_dir(Some(Path::new("/tmp/override"))),
            Some(PathBuf::from("/tmp/override"))
        );
        show_takeover_hud(true);
        show_takeover_hud(false);
        notify_cursor_move(Some(&dir), 100.0, 200.0);
        notify_cursor_click(Some(&dir), 100.0, 200.0, "left");
        notify_cursor_drag(Some(&dir), 150.0, 250.0);
        assert!(!HUD_ACTIVE.load(Ordering::SeqCst));
    }

    #[test]
    fn macos_helper_functions_work_correctly() {
        assert_eq!(
            activate_open_command_args("com.google.Chrome"),
            vec![("-b", "com.google.Chrome"), ("-a", "com.google.Chrome")]
        );
        assert_eq!(activate_open_command_args("Notes"), vec![("-a", "Notes")]);

        assert_eq!(
            scroll_unit_and_delta(ScrollUnit::Pixel, 40),
            (K_CG_SCROLL_EVENT_UNIT_PIXEL, 40)
        );
        assert_eq!(
            scroll_unit_and_delta(ScrollUnit::Line, -3),
            (K_CG_SCROLL_EVENT_UNIT_LINE, 3)
        );
        assert_eq!(
            scroll_unit_and_delta(ScrollUnit::Page, 2),
            (K_CG_SCROLL_EVENT_UNIT_LINE, 24)
        );

        let text = "Hi 😀 world foo bar world";
        let range = compute_utf16_selection_range_with_mode(
            text,
            Some("world"),
            Some("bar "),
            None,
            None,
            None,
            None,
        )
        .expect("prefix match");
        let start = text.find("bar world").unwrap() + 4;
        let expected_loc = text[..start].encode_utf16().count();
        assert_eq!(range, (expected_loc, 5));
        assert_eq!(
            compute_utf16_selection_range_with_mode(
                text,
                Some("world"),
                Some("bar "),
                None,
                None,
                None,
                Some("cursor_before")
            ),
            Some((expected_loc, 0))
        );
        assert_eq!(
            compute_utf16_selection_range_with_mode(
                text,
                Some("world"),
                Some("bar "),
                None,
                None,
                None,
                Some("cursor_after")
            ),
            Some((expected_loc + 5, 0))
        );
        assert_eq!(
            compute_utf16_selection_range_with_mode(text, None, None, None, Some(3), Some(1), None),
            Some((3, 2))
        );
        assert_eq!(
            compute_utf16_selection_range_with_mode("abc", None, None, None, None, None, None),
            Some((0, 3))
        );
        assert!(compute_utf16_selection_range_with_mode(
            "abc",
            Some("missing"),
            None,
            None,
            None,
            None,
            None
        )
        .is_none());

        let pts = interpolate_drag_path(&[(0.0, 0.0), (100.0, 0.0), (100.0, 100.0)], 4);
        assert_eq!(pts.len(), 5);
        assert_eq!(pts[0], (0.0, 0.0));
        assert!((pts[2].0 - 100.0).abs() < 1e-6 && pts[2].1.abs() < 1e-6);
        assert_eq!(pts[4], (100.0, 100.0));
        assert_eq!(interpolate_drag_path(&[(5.0, 5.0), (5.0, 5.0)], 3).len(), 4);

        assert_eq!(
            truncate_document_text("hello world", 5).as_deref(),
            Some("hello")
        );
        assert_eq!(truncate_document_text("   ", 5), None);
        assert_eq!(truncate_document_text("hello", 0), None);
    }
}
