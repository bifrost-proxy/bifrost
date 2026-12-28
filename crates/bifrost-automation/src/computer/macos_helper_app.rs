use std::ffi::{c_char, c_void, CString};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{json, Value};
use tracing::{debug, info, warn};

use crate::computer::helper_protocol::{
    encode_helper_error, remove_cua_helper_endpoint, write_cua_helper_endpoint, CuaHelperEndpoint,
    HelperRpcRequest, HelperRpcResponse, CUA_HELPER_BUNDLE_ID, CUA_HELPER_PROTOCOL_VERSION,
};
use crate::computer::macos_capture::{active_displays, set_running_in_cua_helper, DisplayBounds};
use crate::computer::macos_overlay::HUD_TEXT;
use crate::computer::{macos_objc, macos_sck, window_target, ComputerService};
use crate::config::{AutomationConfig, AutomationError, Result};
use crate::permissions::{
    macos_has_screen_recording_permission, macos_is_accessibility_trusted,
    macos_probe_automation_permission, request_system_permission_consent,
    require_permission_settings_url,
};
use crate::policy::{AbortSwitch, AppApprovalStore, AutomationScope};

type ObjcId = *mut c_void;
type ObjcClass = *mut c_void;
type ObjcSel = *mut c_void;
type CGPathRef = *mut c_void;

const NS_UTF8_STRING_ENCODING: usize = 4;
const NS_APPLICATION_ACTIVATION_POLICY_ACCESSORY: isize = 2;
const NS_WINDOW_STYLE_MASK_BORDERLESS: usize = 0;
const NS_BACKING_STORE_BUFFERED: usize = 2;
const NS_STATUS_WINDOW_LEVEL: isize = 25;
const NS_TEXT_ALIGNMENT_CENTER: isize = 1;
const NS_EVENT_TYPE_APPLICATION_DEFINED: usize = 15;
const NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES: usize = 1 << 0;
const NS_WINDOW_COLLECTION_BEHAVIOR_STATIONARY: usize = 1 << 4;
const NS_WINDOW_COLLECTION_BEHAVIOR_IGNORES_CYCLE: usize = 1 << 6;
const NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY: usize = 1 << 8;

const RIPPLE_DURATION_SECS: f64 = 0.35;
const RIPPLE_MIN_DIAMETER: f64 = 8.0;
const RIPPLE_MAX_DIAMETER: f64 = 44.0;
const CURSOR_LERP_FACTOR: f64 = 0.35;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct NSPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct NSSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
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
    fn objc_allocateClassPair(
        superclass: ObjcClass,
        name: *const c_char,
        extra_bytes: usize,
    ) -> ObjcClass;
    fn class_addMethod(
        cls: ObjcClass,
        name: ObjcSel,
        imp: *const c_void,
        types: *const c_char,
    ) -> i8;
    fn objc_registerClassPair(cls: ObjcClass);
}

#[link(name = "AppKit", kind = "framework")]
extern "C" {}

#[link(name = "Foundation", kind = "framework")]
extern "C" {
    static NSRunLoopCommonModes: ObjcId;
}

#[link(name = "QuartzCore", kind = "framework")]
extern "C" {}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPathCreateMutable() -> CGPathRef;
    fn CGPathMoveToPoint(path: CGPathRef, m: *const c_void, x: f64, y: f64);
    fn CGPathAddLineToPoint(path: CGPathRef, m: *const c_void, x: f64, y: f64);
    fn CGPathCloseSubpath(path: CGPathRef);
    fn CGPathRelease(path: CGPathRef);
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

unsafe fn msg_void_f32(obj: ObjcId, sel: ObjcSel, val: f32) {
    let f: extern "C" fn(ObjcId, ObjcSel, f32) = std::mem::transmute(objc_msgSend as *const c_void);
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

unsafe fn msg_void_point(obj: ObjcId, sel: ObjcSel, pt: NSPoint) {
    let f: extern "C" fn(ObjcId, ObjcSel, NSPoint) =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, pt);
}

unsafe fn msg_void_size(obj: ObjcId, sel: ObjcSel, sz: NSSize) {
    let f: extern "C" fn(ObjcId, ObjcSel, NSSize) =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, sz);
}

unsafe fn msg_void_rect(obj: ObjcId, sel: ObjcSel, rect: NSRect) {
    let f: extern "C" fn(ObjcId, ObjcSel, NSRect) =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, rect);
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

unsafe fn msg_bool_isize(obj: ObjcId, sel: ObjcSel, val: isize) -> bool {
    let f: extern "C" fn(ObjcId, ObjcSel, isize) -> i8 =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, val) != 0
}

unsafe fn msg_void_id_id(obj: ObjcId, sel: ObjcSel, a: ObjcId, b: ObjcId) {
    let f: extern "C" fn(ObjcId, ObjcSel, ObjcId, ObjcId) =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, a, b);
}

unsafe fn msg_void_id_bool(obj: ObjcId, sel: ObjcSel, a: ObjcId, b: bool) {
    let f: extern "C" fn(ObjcId, ObjcSel, ObjcId, i8) =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, a, i8::from(b));
}

unsafe fn make_cg_color(color_cls: ObjcClass, r: f64, g: f64, b: f64, a: f64) -> ObjcId {
    let ns_color = msg_id_rgba(
        color_cls,
        get_sel("colorWithSRGBRed:green:blue:alpha:"),
        r,
        g,
        b,
        a,
    );
    if ns_color.is_null() {
        return std::ptr::null_mut();
    }
    msg_id0(ns_color, get_sel("CGColor"))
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

/// Converts a CoreGraphics top-left display rectangle into an AppKit bottom-left global rectangle.
pub(crate) fn cg_display_to_appkit_rect(
    display: &DisplayBounds,
    main_height: f64,
) -> (f64, f64, f64, f64) {
    let x = display.x;
    let y = main_height - (display.y + display.height);
    (x, y, display.width.max(1.0), display.height.max(1.0))
}

/// Converts a global CoreGraphics top-left `(cg_x, cg_y)` point into local bottom-left AppKit
/// coordinates within `display` if the point lies inside `display`.
pub(crate) fn cg_point_to_display_local(
    cg_x: f64,
    cg_y: f64,
    display: &DisplayBounds,
) -> Option<(f64, f64)> {
    let inside_x = cg_x >= display.x && cg_x <= display.x + display.width;
    let inside_y = cg_y >= display.y && cg_y <= display.y + display.height;
    if !inside_x || !inside_y {
        return None;
    }
    let local_x = cg_x - display.x;
    let local_y = display.height - (cg_y - display.y);
    Some((local_x, local_y))
}

/// Smoothly interpolates virtual cursor position toward `target` for 30fps animation.
pub(crate) fn lerp_cursor(current: (f64, f64), target: (f64, f64), factor: f64) -> (f64, f64) {
    let dx = target.0 - current.0;
    let dy = target.1 - current.1;
    if dx.hypot(dy) < 0.5 {
        return target;
    }
    let k = factor.clamp(0.05, 1.0);
    (current.0 + dx * k, current.1 + dy * k)
}

pub(crate) type Rgba = (f64, f64, f64, f64);

/// Computes `(diameter, opacity)` for an expanding click ripple given elapsed seconds.
pub(crate) fn compute_ripple_frame(elapsed_secs: f64) -> Option<(f64, f32)> {
    if !(0.0..RIPPLE_DURATION_SECS).contains(&elapsed_secs) {
        return None;
    }
    let t = (elapsed_secs / RIPPLE_DURATION_SECS).clamp(0.0, 1.0);
    let ease = 1.0 - (1.0 - t) * (1.0 - t);
    let diameter = RIPPLE_MIN_DIAMETER + (RIPPLE_MAX_DIAMETER - RIPPLE_MIN_DIAMETER) * ease;
    let opacity = (0.95 * (1.0 - t)).clamp(0.0, 1.0) as f32;
    Some((diameter, opacity))
}

/// Computes smooth pulsing RGBA components for the outer cyan glow and inner violet shimmer.
pub(crate) fn compute_border_pulse_colors(phase_secs: f64) -> (Rgba, Rgba) {
    let wave = 0.5 + 0.5 * (phase_secs * 2.6).sin();
    let outer = (
        0.12 + 0.16 * wave,
        0.68 + 0.14 * wave,
        0.98,
        0.72 + 0.24 * wave,
    );
    let inner = (
        0.48 + 0.18 * (1.0 - wave),
        0.38 + 0.18 * wave,
        0.98,
        0.35 + 0.30 * wave,
    );
    (outer, inner)
}

#[derive(Debug, Clone)]
struct ClickRipple {
    x: f64,
    y: f64,
    button: String,
    started_at: Instant,
}

#[derive(Debug)]
pub(crate) struct HelperRuntimeState {
    revision: u64,
    target: Option<DisplayBounds>,
    visible: bool,
    cursor_target: Option<(f64, f64)>,
    cursor_current: Option<(f64, f64)>,
    cursor_visible: bool,
    controls_visible: bool,
    dragging: bool,
    ripple: Option<ClickRipple>,
    shutdown_requested: bool,
    started_at: Instant,
}

impl HelperRuntimeState {
    pub(crate) fn new() -> Self {
        Self {
            revision: 0,
            target: None,
            visible: false,
            cursor_target: None,
            cursor_current: None,
            cursor_visible: false,
            controls_visible: false,
            dragging: false,
            ripple: None,
            shutdown_requested: false,
            started_at: Instant::now(),
        }
    }
}

struct DisplayOverlayWindow {
    display: DisplayBounds,
    window: ObjcId,
    outer_layer: ObjcId,
    inner_layer: ObjcId,
    cursor_layer: ObjcId,
    ripple_layer: ObjcId,
    controls: Option<badge::Controls>,
}

struct OverlayController {
    target: Option<DisplayBounds>,
    last_tracking: Instant,
    app: ObjcId,
    windows: Vec<DisplayOverlayWindow>,
    state: Arc<Mutex<HelperRuntimeState>>,
    abort: AbortSwitch,
    was_visible: bool,
}

// SAFETY: OverlayController is exclusively constructed and accessed on the AppKit main thread.
unsafe impl Send for OverlayController {}

static MAIN_OVERLAY_CONTROLLER: Mutex<Option<OverlayController>> = Mutex::new(None);

mod badge;
mod cursor;
pub(crate) mod rpc;
use rpc::handle_helper_rpc_request;
#[cfg(test)]
use rpc::reset_missing_permission;

unsafe fn create_display_overlay_window(
    display: &DisplayBounds,
    main_height: f64,
    include_pill: bool,
) -> Option<DisplayOverlayWindow> {
    let (ax, ay, aw, ah) = cg_display_to_appkit_rect(display, main_height);
    let win_cls = get_class("NSWindow");
    let color_cls = get_class("NSColor");
    let layer_cls = get_class("CALayer");
    let shape_cls = get_class("CAShapeLayer");
    if win_cls.is_null() || color_cls.is_null() || layer_cls.is_null() || shape_cls.is_null() {
        return None;
    }

    let frame = NSRect {
        origin: NSPoint { x: ax, y: ay },
        size: NSSize {
            width: aw,
            height: ah,
        },
    };
    let win = msg_id_window_init(
        msg_id0(win_cls, get_sel("alloc")),
        get_sel("initWithContentRect:styleMask:backing:defer:"),
        frame,
        NS_WINDOW_STYLE_MASK_BORDERLESS,
        NS_BACKING_STORE_BUFFERED,
        false,
    );
    if win.is_null() {
        return None;
    }

    msg_void_bool(win, get_sel("setReleasedWhenClosed:"), false);
    // Never animate between frames when the target moves or is hidden.
    msg_void_isize(win, get_sel("setAnimationBehavior:"), 2);
    let scoped = display.index == 0;
    if !scoped {
        msg_void_isize(win, get_sel("setLevel:"), NS_STATUS_WINDOW_LEVEL);
    }
    msg_void_bool(win, get_sel("setIgnoresMouseEvents:"), true);
    msg_void_bool(win, get_sel("setOpaque:"), false);
    msg_void_bool(win, get_sel("setHasShadow:"), false);
    let clear = msg_id0(color_cls, get_sel("clearColor"));
    if !clear.is_null() {
        msg_void_id(win, get_sel("setBackgroundColor:"), clear);
    }
    let behavior = if scoped {
        0
    } else {
        NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES
    } | NS_WINDOW_COLLECTION_BEHAVIOR_STATIONARY
        | NS_WINDOW_COLLECTION_BEHAVIOR_IGNORES_CYCLE
        | NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY;
    msg_void_usize(win, get_sel("setCollectionBehavior:"), behavior);

    let content = msg_id0(win, get_sel("contentView"));
    if content.is_null() {
        return None;
    }
    msg_void_bool(content, get_sel("setWantsLayer:"), true);
    let root_layer = msg_id0(content, get_sel("layer"));
    if root_layer.is_null() {
        return None;
    }

    // A targeted action gets one narrow luminous edge. Keep the title bar,
    // window controls and content unobstructed, even on compact windows.
    let (line, corner, glow, opacity) = if scoped {
        (2.0, 14.0, 5.0, 0.78)
    } else {
        (5.0, 10.0, 18.0, 0.9)
    };
    msg_void_f64(root_layer, get_sel("setBorderWidth:"), line);
    msg_void_f64(root_layer, get_sel("setCornerRadius:"), corner);
    msg_void_f64(root_layer, get_sel("setShadowRadius:"), glow);
    msg_void_f32(root_layer, get_sel("setShadowOpacity:"), opacity);
    msg_void_size(
        root_layer,
        get_sel("setShadowOffset:"),
        NSSize {
            width: 0.0,
            height: 0.0,
        },
    );
    let cyan_cg = make_cg_color(color_cls, 0.22, 0.74, 0.97, 0.92);
    if !cyan_cg.is_null() {
        msg_void_id(root_layer, get_sel("setBorderColor:"), cyan_cg);
        msg_void_id(root_layer, get_sel("setShadowColor:"), cyan_cg);
    }

    // Keep the arrow and click feedback on scoped windows too. Only
    // display-wide overlays have an inner frame and status pill.
    let inner_layer = if scoped {
        std::ptr::null_mut()
    } else {
        msg_id0(layer_cls, get_sel("layer"))
    };
    if !inner_layer.is_null() {
        let inset_rect = NSRect {
            origin: NSPoint { x: 4.0, y: 4.0 },
            size: NSSize {
                width: (aw - 8.0).max(1.0),
                height: (ah - 8.0).max(1.0),
            },
        };
        msg_void_rect(inner_layer, get_sel("setFrame:"), inset_rect);
        msg_void_f64(inner_layer, get_sel("setBorderWidth:"), 2.0);
        msg_void_f64(inner_layer, get_sel("setCornerRadius:"), 8.0);
        let violet_cg = make_cg_color(color_cls, 0.54, 0.44, 0.98, 0.55);
        if !violet_cg.is_null() {
            msg_void_id(inner_layer, get_sel("setBorderColor:"), violet_cg);
        }
        msg_void_id(root_layer, get_sel("addSublayer:"), inner_layer);
    }

    // Top-center translucent status pill on the main display.
    if include_pill && !scoped {
        let pill_w = 450.0_f64.min((aw - 32.0).max(260.0));
        let pill_h = 36.0;
        let pill_x = (aw - pill_w) * 0.5;
        let pill_y = (ah - pill_h - 40.0).max(12.0);
        let pill_layer = msg_id0(layer_cls, get_sel("layer"));
        if !pill_layer.is_null() {
            msg_void_rect(
                pill_layer,
                get_sel("setFrame:"),
                NSRect {
                    origin: NSPoint {
                        x: pill_x,
                        y: pill_y,
                    },
                    size: NSSize {
                        width: pill_w,
                        height: pill_h,
                    },
                },
            );
            msg_void_f64(pill_layer, get_sel("setCornerRadius:"), 18.0);
            msg_void_f64(pill_layer, get_sel("setBorderWidth:"), 1.2);
            let bg_cg = make_cg_color(color_cls, 15.0 / 255.0, 23.0 / 255.0, 42.0 / 255.0, 0.88);
            if !bg_cg.is_null() {
                msg_void_id(pill_layer, get_sel("setBackgroundColor:"), bg_cg);
            }
            let border_cg = make_cg_color(color_cls, 0.22, 0.74, 0.97, 0.72);
            if !border_cg.is_null() {
                msg_void_id(pill_layer, get_sel("setBorderColor:"), border_cg);
            }
            msg_void_id(root_layer, get_sel("addSublayer:"), pill_layer);
        }

        let tf_cls = get_class("NSTextField");
        let font_cls = get_class("NSFont");
        if !tf_cls.is_null() {
            let label_frame = NSRect {
                origin: NSPoint {
                    x: pill_x + 14.0,
                    y: pill_y + 8.0,
                },
                size: NSSize {
                    width: (pill_w - 28.0).max(120.0),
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
    }

    // Concentric click-ripple ring layer (hidden until click arrives).
    let ripple_layer = msg_id0(layer_cls, get_sel("layer"));
    if !ripple_layer.is_null() {
        msg_void_f64(ripple_layer, get_sel("setBorderWidth:"), 2.5);
        msg_void_bool(ripple_layer, get_sel("setHidden:"), true);
        if !cyan_cg.is_null() {
            msg_void_id(ripple_layer, get_sel("setBorderColor:"), cyan_cg);
        }
        msg_void_id(root_layer, get_sel("addSublayer:"), ripple_layer);
    }

    // Animated virtual vector cursor layer (hidden until cursor coordinate arrives).
    let cursor_layer = msg_id0(shape_cls, get_sel("layer"));
    if !cursor_layer.is_null() {
        let arrow_path = cursor::build_cursor_arrow_path();
        if !arrow_path.is_null() {
            msg_void_id(cursor_layer, get_sel("setPath:"), arrow_path);
            CGPathRelease(arrow_path);
        }
        let fill_cg = make_cg_color(color_cls, 0.06, 0.09, 0.16, 0.96);
        let stroke_cg = make_cg_color(color_cls, 1.0, 1.0, 1.0, 0.98);
        if !fill_cg.is_null() {
            msg_void_id(cursor_layer, get_sel("setFillColor:"), fill_cg);
        }
        if !stroke_cg.is_null() {
            msg_void_id(cursor_layer, get_sel("setStrokeColor:"), stroke_cg);
        }
        msg_void_f64(cursor_layer, get_sel("setLineWidth:"), 1.8);
        msg_void_f64(cursor_layer, get_sel("setShadowRadius:"), 7.0);
        msg_void_f32(cursor_layer, get_sel("setShadowOpacity:"), 0.95);
        msg_void_size(
            cursor_layer,
            get_sel("setShadowOffset:"),
            NSSize {
                width: 0.0,
                height: 0.0,
            },
        );
        if !cyan_cg.is_null() {
            msg_void_id(cursor_layer, get_sel("setShadowColor:"), cyan_cg);
        }
        msg_void_bool(cursor_layer, get_sel("setHidden:"), true);
        msg_void_id(root_layer, get_sel("addSublayer:"), cursor_layer);
    }

    Some(DisplayOverlayWindow {
        display: display.clone(),
        window: win,
        outer_layer: root_layer,
        inner_layer,
        cursor_layer,
        ripple_layer,
        controls: scoped.then(badge::Controls::default),
    })
}

unsafe fn wake_and_stop_nsapp(app: ObjcId) {
    if app.is_null() {
        return;
    }
    msg_void_id(app, get_sel("stop:"), std::ptr::null_mut());
    // Post a dummy application-defined event so [NSApp run] wakes up immediately.
    let ev_cls = get_class("NSEvent");
    if !ev_cls.is_null() {
        let f: extern "C" fn(
            ObjcId,
            ObjcSel,
            usize,
            NSPoint,
            usize,
            f64,
            isize,
            ObjcId,
            i16,
            isize,
            isize,
        ) -> ObjcId = std::mem::transmute(objc_msgSend as *const c_void);
        let ev = f(
            ev_cls,
            get_sel("otherEventWithType:location:modifierFlags:timestamp:windowNumber:context:subtype:data1:data2:"),
            NS_EVENT_TYPE_APPLICATION_DEFINED,
            NSPoint::default(),
            0,
            0.0,
            0,
            std::ptr::null_mut(),
            0,
            0,
            0,
        );
        if !ev.is_null() {
            msg_void_id_bool(app, get_sel("postEvent:atStart:"), ev, true);
        }
    }
}

extern "C" fn overlay_timer_tick(_self: ObjcId, _cmd: ObjcSel, _timer: ObjcId) {
    let _pool = AutoreleasePool::new();
    let mut guard = MAIN_OVERLAY_CONTROLLER.lock();
    let Some(ctrl) = guard.as_mut() else {
        return;
    };

    // If local physical Esc abort fired, immediately hide overlay and drop warm stream.
    if ctrl.abort.is_aborted() {
        macos_sck::invalidate_warm_stream();
    }
    let (visible, target, mut cursor_pos, mut ripple, shutdown, phase_secs) = {
        let mut st = ctrl.state.lock();
        if st.visible && (ctrl.abort.is_aborted() || !ctrl.abort.is_takeover_active()) {
            st.hide();
        }
        if st.visible {
            if let Some(target) = st.cursor_target {
                let next = match st.cursor_current {
                    Some(cur) => lerp_cursor(cur, target, CURSOR_LERP_FACTOR),
                    None => target,
                };
                st.cursor_current = Some(next);
            }
            if let Some(ref rip) = st.ripple {
                if rip.started_at.elapsed().as_secs_f64() >= RIPPLE_DURATION_SECS {
                    st.ripple = None;
                }
            }
        }
        (
            st.visible,
            st.target.clone(),
            st.cursor_current,
            st.ripple.clone(),
            st.shutdown_requested,
            st.started_at.elapsed().as_secs_f64(),
        )
    };

    // SAFETY: Executing on the AppKit main runloop thread via NSTimer.
    unsafe {
        if shutdown {
            for w in &ctrl.windows {
                msg_void_id(w.window, get_sel("orderOut:"), std::ptr::null_mut());
            }
            wake_and_stop_nsapp(ctrl.app);
            return;
        }

        if !visible {
            if ctrl.was_visible {
                for w in &ctrl.windows {
                    msg_void_id(w.window, get_sel("orderOut:"), std::ptr::null_mut());
                }
                ctrl.was_visible = false;
            }
            return;
        }

        let mut target = target;
        let mut restack = false;
        if let Some(bounds) = &target {
            if ctrl.last_tracking.elapsed() >= Duration::from_millis(200) {
                ctrl.last_tracking = Instant::now();
                if let Ok(windows) = super::macos_capture::list_on_screen_windows_checked() {
                    // Activating or clicking the target can bring it above the
                    // marker. Reorder only when they are no longer adjacent.
                    let latest = windows
                        .iter()
                        .position(|w| w.id == u64::from(bounds.id))
                        .map(|index| {
                            restack = index == 0 || windows[index - 1].pid != std::process::id();
                            let window = &windows[index];
                            if let Some(overlay) = ctrl.windows.first_mut() {
                                if let Some(controls) = &mut overlay.controls {
                                    controls.probe(window.pid, bounds);
                                }
                            }
                            window_target::frame(window)
                        });
                    let mut state = ctrl.state.lock();
                    if state.target != target {
                        return;
                    }
                    if latest.is_none() {
                        state.hide();
                        return;
                    }
                    state.track_window(latest.clone());
                    cursor_pos = state.cursor_current;
                    ripple = state.ripple.clone();
                    target = latest;
                }
            }
        }
        if ctrl.target != target {
            for old in ctrl.windows.drain(..) {
                msg_void0(old.window, get_sel("close"));
                msg_void0(old.window, get_sel("release"));
            }
            let displays = active_displays();
            let height = displays
                .iter()
                .find(|d| d.is_main)
                .map_or(900., |d| d.height);
            let frames = target
                .as_ref()
                .map(std::slice::from_ref)
                .unwrap_or(&displays);
            ctrl.windows = frames
                .iter()
                .enumerate()
                .filter_map(|(i, d)| create_display_overlay_window(d, height, d.is_main || i == 0))
                .collect();
            ctrl.target = target;
            ctrl.was_visible = false;
        }
        let tx_cls = get_class("CATransaction");
        let color_cls = get_class("NSColor");
        if !tx_cls.is_null() {
            msg_void0(tx_cls, get_sel("begin"));
            msg_void_bool(tx_cls, get_sel("setDisableActions:"), true);
        }

        let ((or, og, ob, oa), (ir, ig, ib, ia)) = compute_border_pulse_colors(phase_secs);
        let outer_cg = if color_cls.is_null() {
            std::ptr::null_mut()
        } else {
            make_cg_color(color_cls, or, og, ob, oa)
        };
        let inner_cg = if color_cls.is_null() {
            std::ptr::null_mut()
        } else {
            make_cg_color(color_cls, ir, ig, ib, ia)
        };

        let mut cursor_visible = false;
        let mut controls_visible = false;
        for w in &mut ctrl.windows {
            if let Some(controls) = &mut w.controls {
                controls_visible = controls.draw(w.window, &w.display, cursor_pos);
            }
            if !ctrl.was_visible || restack {
                if let Some(target) = &ctrl.target {
                    // Keep the marker immediately above its window, behind the user's work.
                    let order: extern "C" fn(ObjcId, ObjcSel, isize, isize) =
                        std::mem::transmute(objc_msgSend as *const c_void);
                    order(
                        w.window,
                        get_sel("orderWindow:relativeTo:"),
                        1,
                        target.id as isize,
                    );
                } else {
                    msg_void0(w.window, get_sel("orderFrontRegardless"));
                }
            }
            if !outer_cg.is_null() {
                msg_void_id(w.outer_layer, get_sel("setBorderColor:"), outer_cg);
                msg_void_id(w.outer_layer, get_sel("setShadowColor:"), outer_cg);
            }
            if !w.inner_layer.is_null() && !inner_cg.is_null() {
                msg_void_id(w.inner_layer, get_sel("setBorderColor:"), inner_cg);
            }

            if !w.cursor_layer.is_null() {
                if let Some((cx, cy)) = cursor_pos {
                    if let Some((lx, ly)) = cg_point_to_display_local(cx, cy, &w.display) {
                        msg_void_bool(w.cursor_layer, get_sel("setHidden:"), false);
                        cursor_visible |= !msg_id0(w.cursor_layer, get_sel("path")).is_null();
                        msg_void_point(
                            w.cursor_layer,
                            get_sel("setPosition:"),
                            NSPoint { x: lx, y: ly },
                        );
                    } else {
                        msg_void_bool(w.cursor_layer, get_sel("setHidden:"), true);
                    }
                } else {
                    msg_void_bool(w.cursor_layer, get_sel("setHidden:"), true);
                }
            }

            if !w.ripple_layer.is_null() {
                let mut shown = false;
                if let Some(ref rip) = ripple {
                    if let Some((diameter, opacity)) =
                        compute_ripple_frame(rip.started_at.elapsed().as_secs_f64())
                    {
                        if let Some((lx, ly)) = cg_point_to_display_local(rip.x, rip.y, &w.display)
                        {
                            let r = diameter * 0.5;
                            let rip_rect = NSRect {
                                origin: NSPoint {
                                    x: lx - r,
                                    y: ly - r,
                                },
                                size: NSSize {
                                    width: diameter,
                                    height: diameter,
                                },
                            };
                            msg_void_rect(w.ripple_layer, get_sel("setFrame:"), rip_rect);
                            msg_void_f64(w.ripple_layer, get_sel("setCornerRadius:"), r);
                            msg_void_f32(w.ripple_layer, get_sel("setOpacity:"), opacity);
                            if !color_cls.is_null() {
                                let (rr, rg, rb) = match rip.button.as_str() {
                                    "right" => (0.98, 0.72, 0.24),
                                    "middle" => (0.68, 0.48, 0.98),
                                    _ => (0.22, 0.74, 0.97),
                                };
                                let rip_cg = make_cg_color(color_cls, rr, rg, rb, 0.95);
                                if !rip_cg.is_null() {
                                    msg_void_id(w.ripple_layer, get_sel("setBorderColor:"), rip_cg);
                                }
                            }
                            msg_void_bool(w.ripple_layer, get_sel("setHidden:"), false);
                            shown = true;
                        }
                    }
                }
                if !shown {
                    msg_void_bool(w.ripple_layer, get_sel("setHidden:"), true);
                }
            }
        }

        let mut state = ctrl.state.lock();
        if state.target == ctrl.target && state.visible {
            state.cursor_visible = cursor_visible;
            state.controls_visible = controls_visible;
        }
        drop(state);
        if !tx_cls.is_null() {
            msg_void0(tx_cls, get_sel("commit"));
        }
        ctrl.was_visible = true;
    }
}

unsafe fn register_timer_target_class() -> ObjcClass {
    let existing = get_class("BifrostOverlayTimerTarget");
    if !existing.is_null() {
        return existing;
    }
    let super_cls = get_class("NSObject");
    if super_cls.is_null() {
        return std::ptr::null_mut();
    }
    let Ok(cls_name) = CString::new("BifrostOverlayTimerTarget") else {
        return std::ptr::null_mut();
    };
    let cls = objc_allocateClassPair(super_cls, cls_name.as_ptr(), 0);
    if cls.is_null() {
        return std::ptr::null_mut();
    }
    let Ok(sig) = CString::new("v@:@") else {
        return std::ptr::null_mut();
    };
    let _ = class_addMethod(
        cls,
        get_sel("onTick:"),
        overlay_timer_tick as *const c_void,
        sig.as_ptr(),
    );
    objc_registerClassPair(cls);
    cls
}

struct EndpointFileGuard(PathBuf, String);

impl Drop for EndpointFileGuard {
    fn drop(&mut self) {
        if super::helper_protocol::read_cua_helper_endpoint(&self.0)
            .is_some_and(|e| e.token == self.1)
        {
            remove_cua_helper_endpoint(&self.0);
        }
    }
}

/// Runs the native `Bifrost Computer Use.app` helper daemon on the macOS AppKit main thread.
///
/// Initializes an accessory `NSApplication` (no Dock icon), builds full-screen click-through
/// glowing border + status pill + animated virtual cursor overlay windows on every active
/// display, installs an active global `Esc` abort tap, and serves authenticated loopback RPC
/// (`ping`, `overlay.*`, `cua.execute`, `abort.*`, `shutdown`).
pub fn run_macos_cua_helper_app(data_dir: &Path) -> Result<()> {
    if cfg!(test) {
        return Err(AutomationError::Unsupported(
            "run_macos_cua_helper_app must not launch NSApplication under #[cfg(test)]".into(),
        ));
    }

    let lifetime = super::helper_lifetime::Lifetime::start(data_dir)?;
    set_running_in_cua_helper(true);
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let token = uuid::Uuid::new_v4().to_string();

    let endpoint = CuaHelperEndpoint {
        port,
        token: token.clone(),
        pid: std::process::id(),
        bundle_id: CUA_HELPER_BUNDLE_ID.to_string(),
        protocol_version: CUA_HELPER_PROTOCOL_VERSION,
        accessibility_trusted: macos_is_accessibility_trusted(),
        screen_recording_granted: macos_has_screen_recording_permission(),
        automation_permission: macos_probe_automation_permission(false),
    };

    super::macos_overlay::HELPER_OWNS_OVERLAY.store(true, Ordering::Relaxed);
    let abort_switch = AbortSwitch::new();
    macos_objc::ensure_escape_listener(&abort_switch);

    let approvals = AppApprovalStore::with_storage(data_dir.join("automation-approvals.json"));
    // Helper ComputerService intentionally omits data_dir so it never recursively delegates to itself.
    let computer = Arc::new(
        ComputerService::with_default_backend_and_approvals(abort_switch.clone(), approvals)
            .with_rate_limit_dir(data_dir.to_path_buf()),
    );
    let state = Arc::new(Mutex::new(HelperRuntimeState::new()));
    let stop_server = Arc::new(AtomicBool::new(false));

    // Spawn authenticated loopback TCP RPC server on background thread.
    let srv_state = state.clone();
    let srv_computer = computer.clone();
    let srv_abort = abort_switch.clone();
    let srv_stop = stop_server.clone();
    let srv_data_dir = data_dir.to_path_buf();
    listener.set_nonblocking(true)?;
    let server_handle = std::thread::Builder::new()
        .name("bifrost-cua-helper-rpc".to_string())
        .spawn(move || {
            info!(
                port,
                pid = std::process::id(),
                "Bifrost Computer Use helper RPC server listening"
            );
            let mut lifetime = lifetime;
            let mut next_check = Instant::now();
            while !srv_stop.load(Ordering::SeqCst) {
                let now = Instant::now();
                if now >= next_check {
                    next_check = now + Duration::from_millis(250);
                    match lifetime.expired(now) {
                        Ok(false) => {}
                        Ok(true) => break,
                        Err(err) => {
                            warn!(%err, "CUA owner probe failed");
                            break;
                        }
                    }
                }
                match listener.accept() {
                    Ok((stream, _)) => {
                        let activity = lifetime.activity();
                        let tok = token.clone();
                        let st = srv_state.clone();
                        let comp = srv_computer.clone();
                        let ab = srv_abort.clone();
                        let dd = srv_data_dir.clone();
                        let _ = std::thread::Builder::new()
                            .name("bifrost-cua-helper-conn".to_string())
                            .spawn(move || {
                                let _ = stream.set_nonblocking(false);
                                let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
                                let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                                let Ok(mut writer) = stream.try_clone() else {
                                    return;
                                };
                                let mut reader = BufReader::new(stream);
                                let mut line = String::new();
                                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                                    return;
                                }
                                let request = serde_json::from_str::<HelperRpcRequest>(line.trim());
                                let _active = request
                                    .as_ref()
                                    .ok()
                                    .filter(|req| req.token == tok)
                                    .and_then(|req| activity.begin(&req.method));
                                let resp = match request {
                                    Ok(req) => handle_helper_rpc_request(
                                        req,
                                        &tok,
                                        &st,
                                        &comp,
                                        &ab,
                                        &dd,
                                        Some(&writer),
                                    ),
                                    Err(err) => {
                                        HelperRpcResponse::err(format!("invalid_argument: {err}"))
                                    }
                                };
                                if let Ok(mut out) = serde_json::to_string(&resp) {
                                    out.push('\n');
                                    let _ = writer.write_all(out.as_bytes());
                                    let _ = writer.flush();
                                }
                            });
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        if srv_state.lock().shutdown_requested {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(err) => {
                        warn!(error = %err, "CUA helper RPC accept error");
                        break;
                    }
                }
            }
            srv_abort.trigger("CUA helper exiting");
            srv_state.lock().shutdown_requested = true;
            debug!("Bifrost Computer Use helper RPC server stopped");
            lifetime
        })?;

    // SAFETY: Main-thread AppKit NSApplication initialization, window setup, and runloop.
    unsafe {
        let _pool = AutoreleasePool::new();
        let app_cls = get_class("NSApplication");
        if app_cls.is_null() {
            set_running_in_cua_helper(false);
            stop_server.store(true, Ordering::SeqCst);
            let _ = server_handle.join();
            return Err(AutomationError::ComputerUse(
                "NSApplication class unavailable".into(),
            ));
        }
        let app = msg_id0(app_cls, get_sel("sharedApplication"));
        let _ = msg_bool_isize(
            app,
            get_sel("setActivationPolicy:"),
            NS_APPLICATION_ACTIVATION_POLICY_ACCESSORY,
        );

        let displays = active_displays();
        let main_height = displays
            .iter()
            .find(|d| d.is_main)
            .or_else(|| displays.first())
            .map(|d| d.height)
            .unwrap_or(900.0);

        let mut windows = Vec::new();
        for (idx, disp) in displays.iter().enumerate() {
            let is_pill_display = disp.is_main || idx == 0;
            if let Some(w) = create_display_overlay_window(disp, main_height, is_pill_display) {
                windows.push(w);
            }
        }

        *MAIN_OVERLAY_CONTROLLER.lock() = Some(OverlayController {
            app,
            target: None,
            last_tracking: Instant::now(),
            windows,
            state: state.clone(),
            abort: abort_switch.clone(),
            was_visible: false,
        });

        let target_cls = register_timer_target_class();
        let timer_cls = get_class("NSTimer");
        let runloop_cls = get_class("NSRunLoop");
        if !target_cls.is_null() && !timer_cls.is_null() {
            let target = msg_id0(msg_id0(target_cls, get_sel("alloc")), get_sel("init"));
            let f: extern "C" fn(ObjcId, ObjcSel, f64, ObjcId, ObjcSel, ObjcId, i8) -> ObjcId =
                std::mem::transmute(objc_msgSend as *const c_void);
            let timer = f(
                timer_cls,
                get_sel("scheduledTimerWithTimeInterval:target:selector:userInfo:repeats:"),
                1.0 / 30.0,
                target,
                get_sel("onTick:"),
                std::ptr::null_mut(),
                1,
            );
            if !timer.is_null() && !runloop_cls.is_null() {
                let main_rl = msg_id0(runloop_cls, get_sel("mainRunLoop"));
                if !main_rl.is_null() && !NSRunLoopCommonModes.is_null() {
                    msg_void_id_id(
                        main_rl,
                        get_sel("addTimer:forMode:"),
                        timer,
                        NSRunLoopCommonModes,
                    );
                }
            }
        }

        write_cua_helper_endpoint(data_dir, &endpoint)?;
        let _cleanup_guard = EndpointFileGuard(data_dir.to_path_buf(), endpoint.token);

        msg_void0(app, get_sel("run"));
        *MAIN_OVERLAY_CONTROLLER.lock() = None;
    }

    macos_sck::invalidate_warm_stream();
    set_running_in_cua_helper(false);
    stop_server.store(true, Ordering::SeqCst);
    let _ = server_handle.join();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn reset_is_scoped_to_the_requested_missing_helper_service() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("tccutil");
        for id in ["accessibility", "screen_recording"] {
            reset_missing_permission(id, true, false, &tool).unwrap();
            reset_missing_permission(id, false, true, &tool).unwrap();
        }
        reset_missing_permission("automation", false, false, &tool).unwrap();
        reset_missing_permission("invalid", false, false, &tool).unwrap();
        std::fs::write(&tool, "#!/bin/sh\necho \"$@\" >> \"$0.log\"\n").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o700)).unwrap();
        for id in ["accessibility", "screen_recording"] {
            reset_missing_permission(id, false, false, &tool).unwrap();
        }
        assert_eq!(std::fs::read_to_string(dir.path().join("tccutil.log")).unwrap(),
            "reset Accessibility com.bifrost.computer-use\nreset ScreenCapture com.bifrost.computer-use\n");
        assert!(reset_missing_permission(
            "accessibility",
            false,
            false,
            Path::new("/usr/bin/false")
        )
        .is_err());
    }

    #[test]
    fn coordinate_and_animation_math_work_for_single_and_multi_display() {
        let primary = DisplayBounds {
            id: 1,
            index: 1,
            x: 0.0,
            y: 0.0,
            width: 1512.0,
            height: 982.0,
            is_main: true,
        };
        let secondary = DisplayBounds {
            id: 2,
            index: 2,
            x: 1512.0,
            y: 100.0,
            width: 1920.0,
            height: 1080.0,
            is_main: false,
        };

        assert_eq!(
            cg_display_to_appkit_rect(&primary, 982.0),
            (0.0, 0.0, 1512.0, 982.0)
        );
        assert_eq!(
            cg_display_to_appkit_rect(&secondary, 982.0),
            (1512.0, -198.0, 1920.0, 1080.0)
        );

        assert_eq!(
            cg_point_to_display_local(100.0, 50.0, &primary),
            Some((100.0, 932.0))
        );
        assert_eq!(cg_point_to_display_local(1600.0, 50.0, &primary), None);
        assert_eq!(
            cg_point_to_display_local(1612.0, 150.0, &secondary),
            Some((100.0, 1030.0))
        );

        let mid = lerp_cursor((0.0, 0.0), (100.0, 200.0), 0.5);
        assert!((mid.0 - 50.0).abs() < 1e-6 && (mid.1 - 100.0).abs() < 1e-6);
        assert_eq!(
            lerp_cursor((99.8, 199.9), (100.0, 200.0), 0.35),
            (100.0, 200.0)
        );

        let (d0, o0) = compute_ripple_frame(0.0).unwrap();
        assert!((d0 - RIPPLE_MIN_DIAMETER).abs() < 1e-6);
        assert!((o0 - 0.95).abs() < 1e-3);
        let (dm, om) = compute_ripple_frame(RIPPLE_DURATION_SECS * 0.5).unwrap();
        assert!(dm > RIPPLE_MIN_DIAMETER && dm < RIPPLE_MAX_DIAMETER);
        assert!(om > 0.0 && om < 0.95);
        assert!(compute_ripple_frame(RIPPLE_DURATION_SECS).is_none());
        assert!(compute_ripple_frame(-0.1).is_none());

        let (outer, inner) = compute_border_pulse_colors(0.5);
        assert!(outer.3 > 0.5 && outer.3 <= 1.0);
        assert!(inner.3 > 0.2 && inner.3 <= 1.0);
    }

    #[test]
    fn rpc_dispatcher_handles_auth_overlay_abort_and_shutdown_without_gui() {
        let dir = tempdir().unwrap();
        let abort = AbortSwitch::new();
        let computer = Arc::new(ComputerService::new(
            Arc::new(crate::computer::test_backend::MinimalBackend::new()),
            abort.clone(),
        ));
        let state = Arc::new(Mutex::new(HelperRuntimeState::new()));
        let tok = "test-tok";
        let call = |token: &str, method: &str, params: Value| {
            handle_helper_rpc_request(
                HelperRpcRequest {
                    token: token.into(),
                    method: method.into(),
                    params,
                },
                tok,
                &state,
                &computer,
                &abort,
                dir.path(),
                None,
            )
        };

        // Guard prevents launching NSApplication in #[cfg(test)].
        assert!(run_macos_cua_helper_app(dir.path()).is_err());

        assert!(!call("bad", "ping", json!({})).ok);

        let ping = call(tok, "ping", json!({}));
        assert!(ping.ok);
        let ping_body = ping.result.unwrap();
        assert_eq!(ping_body["bundle_id"], CUA_HELPER_BUNDLE_ID);
        assert_eq!(ping_body["protocol_version"], CUA_HELPER_PROTOCOL_VERSION);
        assert!(ping_body["automation_permission"].is_string());
        assert!(ping_body["screencapturekit_available"].is_boolean());
        assert_eq!(ping_body["capture_rpc_supported"], true);

        let cap_caps = call(tok, "capture.capabilities", json!({}));
        assert!(cap_caps.ok);
        let cap_caps_body = cap_caps.result.unwrap();
        assert!(cap_caps_body["available"].is_boolean());
        assert!(cap_caps_body["screen_recording_granted"].is_boolean());
        assert!(cap_caps_body["screen_locked"].is_boolean());

        {
            let _lock = crate::permissions::DRY_RUN_OPEN_LOCK.lock();
            std::env::set_var("BIFROST_AUTOMATION_DRY_RUN_OPEN", "1");
            let req_perm = call(
                tok,
                "permissions.request",
                json!({"permission_id": "screen_recording"}),
            );
            assert!(req_perm.ok);
            let req_body = req_perm.result.unwrap();
            assert_eq!(req_body["permission_id"], "screen_recording");
            assert!(req_body["accessibility_trusted"].is_boolean());
            assert!(req_body["screen_recording_granted"].is_boolean());
            assert!(req_body["automation_permission"].is_string());
            assert!(req_body.get("opened_url").is_none());
            assert!(
                !call(
                    tok,
                    "permissions.request",
                    json!({"permission_id": "unknown"})
                )
                .ok
            );
            assert!(!call(tok, "permissions.request", json!({})).ok);

            let opened = call(
                tok,
                "permissions.open",
                json!({"permission_id": "automation"}),
            );
            assert!(opened.ok);
            let opened_body = opened.result.unwrap();
            assert_eq!(opened_body["permission_id"], "automation");
            assert!(opened_body["opened_url"]
                .as_str()
                .unwrap_or_default()
                .contains("Privacy_Automation"));
            assert!(!call(tok, "permissions.open", json!({"permission_id": "unknown"})).ok);
            assert!(!call(tok, "permissions.open", json!({})).ok);
            std::env::remove_var("BIFROST_AUTOMATION_DRY_RUN_OPEN");
        }

        assert!(call(tok, "overlay.show", json!({})).ok);
        assert!(state.lock().visible);

        assert!(call(tok, "overlay.cursor_move", json!({"x": 40.0, "y": 80.0})).ok);
        assert_eq!(state.lock().cursor_target, Some((40.0, 80.0)));
        assert!(!call(tok, "overlay.cursor_move", json!({})).ok);

        assert!(
            call(
                tok,
                "overlay.cursor_click",
                json!({"x": 50.0, "y": 90.0, "button": "left"})
            )
            .ok
        );
        assert!(state.lock().ripple.is_some());

        assert!(call(tok, "overlay.cursor_drag", json!({"x": 70.0, "y": 110.0})).ok);
        assert!(state.lock().dragging);

        assert!(call(tok, "overlay.hide", json!({})).ok);
        assert!(!state.lock().visible);

        assert!(!call("bad", "inputs.release", json!({})).ok);
        assert_eq!(
            call(tok, "inputs.release", json!({})).result.unwrap()["released"],
            true
        );
        assert!(!call(tok, "cua.execute", json!({"op":"apps","approvals":42})).ok);
        let mut cfg = AutomationConfig::default();
        cfg.computer_use.enabled = true;
        cfg.computer_use.require_app_approval = true;
        let request = |approvals: Value| {
            call(
                tok,
                "cua.execute",
                json!({"op":"windows","args":{"app":"BifrostTestOnly"},"config":cfg,"approvals":approvals}),
            )
        };
        let mut decisions = crate::policy::AppApprovalsSnapshot::default();
        assert!(!request(json!(decisions)).ok);
        decisions.session.push("BifrostTestOnly".into());
        let allowed = request(json!(decisions));
        assert!(allowed.ok, "{:?}", allowed.error);
        decisions.denied.push("BifrostTestOnly".into());
        assert!(!request(json!(decisions)).ok);
        abort.trigger("esc");
        assert_eq!(
            call(tok, "abort.poll", json!({})).result.unwrap()["aborted"],
            true
        );
        let aborted_cap = call(tok, "capture.screenshot", json!({}));
        assert!(!aborted_cap.ok);
        assert!(aborted_cap
            .error
            .as_deref()
            .unwrap_or("")
            .starts_with("aborted:"));
        assert_eq!(
            call(tok, "abort.reset", json!({})).result.unwrap()["aborted"],
            false
        );
        assert!(!call(tok, "capture.screenshot", json!({"format": "bmp"})).ok);
        let blocked_cap = call(
            tok,
            "capture.screenshot",
            json!({"window_id": 999999, "blocked_window_ids": [999999]}),
        );
        assert!(!blocked_cap.ok);
        let blocked_err = blocked_cap.error.as_deref().unwrap_or("");
        assert!(
            blocked_err.starts_with("policy_denied:")
                || blocked_err.starts_with("permission_denied:")
        );
        let missing_app_cap = call(
            tok,
            "capture.screenshot",
            json!({"app": "BifrostNonExistentAppXYZ", "strict_app_window": true}),
        );
        assert!(!missing_app_cap.ok);
        let missing_err = missing_app_cap.error.as_deref().unwrap_or("");
        assert!(
            missing_err.starts_with("not_found:") || missing_err.starts_with("permission_denied:")
        );
        // Non-strict missing app falls back to display capture cleanly (succeeds when SR granted).
        let _ = call(
            tok,
            "capture.screenshot",
            json!({"app": "BifrostNonExistentAppXYZ", "strict_app_window": false, "max_width": 640}),
        );
        let _ = call(tok, "capture.screenshot", json!({"format": "jpeg"}));

        assert!(call(tok, "cua.execute", json!({"op": "status", "args": {}})).ok);
        let stale = call(
            tok,
            "cua.execute",
            json!({"op":"click", "args":{"window_id":u64::MAX}}),
        );
        assert!(!stale.ok);
        assert!(stale.error.unwrap().contains("no longer visible"));
        assert!(!call(tok, "cua.execute", json!({})).ok);
        assert!(!call(tok, "unknown.method", json!({})).ok);

        assert!(call(tok, "shutdown", json!({})).ok);
        assert!(state.lock().shutdown_requested);
    }
}
