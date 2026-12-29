use std::collections::HashSet;
#[cfg(target_os = "macos")]
use std::ffi::c_void;
#[cfg(target_os = "macos")]
use std::path::Path;
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};
#[cfg(any(target_os = "macos", test))]
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(target_os = "macos")]
use base64::Engine;
#[cfg(target_os = "macos")]
use core_foundation::array::CFArray;
#[cfg(target_os = "macos")]
use core_foundation::base::{CFRelease, CFType, CFTypeRef, TCFType};
#[cfg(target_os = "macos")]
use core_foundation::dictionary::CFDictionary;
#[cfg(target_os = "macos")]
use core_foundation::number::CFNumber;
#[cfg(target_os = "macos")]
use core_foundation::string::CFString;
#[cfg(target_os = "macos")]
use core_foundation_sys::base::kCFAllocatorDefault;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(target_os = "macos")]
pub(crate) use crate::computer::image_meta::default_installed_app_dirs;
pub use crate::computer::image_meta::{
    compute_crop_pixel_rect, effective_screenshot_max_width, parse_capture_region,
    read_image_dimensions, scan_installed_apps_in, AppSummary, CaptureRegion, ScreenshotFormat,
    ScreenshotFrame, ScreenshotOutput, WindowSummary,
};
use crate::config::{AutomationError, ComputerUseConfig, Result};
use crate::keymap::Modifiers;
#[cfg(target_os = "macos")]
use crate::permissions::macos_has_screen_recording_permission;
use crate::policy::enforce_app_policy;

/// Resolves the primary (frontmost in z-order) on-screen window matching `app` and/or `bundle_id`.
/// Enforces prioritized matching (`ExactBundleId > ExactName > ExactToken > NamePrefix`),
/// never mid-word substrings, and prefers visible substantial windows (`width >= 50 && height >= 50`).
pub fn resolve_app_primary_window<'a>(
    windows: &'a [WindowSummary],
    app: Option<&str>,
    bundle_id: Option<&str>,
) -> Option<&'a WindowSummary> {
    let app_q = app.map(str::trim).filter(|s| !s.is_empty());
    let bundle_q = bundle_id.map(str::trim).filter(|s| !s.is_empty());
    if app_q.is_none() && bundle_q.is_none() {
        return None;
    }

    windows
        .iter()
        .enumerate()
        .filter_map(|(z_order, w)| {
            let rank = super::app_match::match_window_rank(w, app_q, bundle_q, None)?;
            let is_minimized = w.minimized == Some(true);
            let is_tiny = !(w.width >= 50.0 && w.height >= 50.0);
            Some(((is_minimized, rank, is_tiny, z_order), w))
        })
        .min_by_key(|(key, _)| *key)
        .map(|(_, w)| w)
}

pub const DEFAULT_AX_MAX_DEPTH: usize = 16;
#[cfg(target_os = "macos")]
pub const CHROMIUM_DEFAULT_AX_MAX_DEPTH: usize = 36;
pub const MAX_AX_DEPTH_LIMIT: usize = 64;

/// Computes the effective AX traversal depth ceiling.
/// Chromium/Electron applications (e.g. VS Code / Electron 43, where Monaco editors sit at
/// depth ~31) automatically receive a deeper default traversal ceiling when the caller left
/// `max_depth` at the default, while explicit caller limits stay strictly respected up to 64.
#[cfg(target_os = "macos")]
pub(crate) fn effective_ax_max_depth(
    requested_max_depth: usize,
    is_chromium_or_electron: bool,
) -> usize {
    if is_chromium_or_electron && requested_max_depth == DEFAULT_AX_MAX_DEPTH {
        CHROMIUM_DEFAULT_AX_MAX_DEPTH
    } else {
        requested_max_depth.clamp(1, MAX_AX_DEPTH_LIMIT)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AxQueryOptions {
    pub max_depth: usize,
    pub max_nodes: usize,
    #[serde(default)]
    pub auto_launch: bool,
    /// When false (default), collapsed top-level AXMenuBar subtrees are skipped to cut AX bloat.
    #[serde(default)]
    pub include_menu_bar: bool,
    /// Optional target CGWindowID to scope AX traversal to a single AXWindow
    /// instead of walking every window of a multi-window application (e.g. Finder).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<u64>,
}

impl Default for AxQueryOptions {
    fn default() -> Self {
        Self {
            max_depth: DEFAULT_AX_MAX_DEPTH,
            max_nodes: 1200,
            auto_launch: false,
            include_menu_bar: false,
            window_id: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrollUnit {
    #[default]
    Line,
    Pixel,
    Page,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyAction {
    #[default]
    Press,
    Down,
    Up,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrollDirection {
    Up,
    Down,
    Left,
    Right,
}

/// Logical display geometry reported by the OS (1-based `index`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayBounds {
    pub id: u32,
    pub index: usize,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub is_main: bool,
}

/// Enforces that fallback full-screen capture (`screencapture`) is NEVER used when any
/// blocked sensitive application window is visible on screen (closes split-screen leaks).
#[cfg(any(target_os = "macos", test))]
pub(crate) fn ensure_fallback_allowed_with_blocked_windows(
    window_id: Option<u64>,
    blocked_window_ids: &[u64],
) -> Result<()> {
    if window_id.is_none() && !blocked_window_ids.is_empty() {
        return Err(AutomationError::PolicyDenied(
            "sensitive blocked app window is visible on screen and cannot be excluded by fallback capture"
                .to_string(),
        ));
    }
    Ok(())
}

#[cfg(any(target_os = "macos", test))]
static RUNNING_IN_CUA_HELPER: AtomicBool = AtomicBool::new(false);

#[cfg(any(target_os = "macos", test))]
pub(crate) fn set_running_in_cua_helper(val: bool) {
    RUNNING_IN_CUA_HELPER.store(val, Ordering::SeqCst);
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn is_running_in_cua_helper() -> bool {
    RUNNING_IN_CUA_HELPER.load(Ordering::SeqCst)
}

/// Computes target ScreenCaptureKit pixel dimensions from logical point dimensions,
/// native Retina scale factors, and optional `max_width` bounding box (`0` = native).
pub fn compute_sck_target_pixel_size(
    logical_w: f64,
    logical_h: f64,
    scale_x: f64,
    scale_y: f64,
    max_width: u32,
) -> (u32, u32) {
    let lw = if logical_w.is_finite() && logical_w > 0.0 {
        logical_w
    } else {
        1.0
    };
    let lh = if logical_h.is_finite() && logical_h > 0.0 {
        logical_h
    } else {
        1.0
    };
    let sx = if scale_x.is_finite() && scale_x > 0.0 {
        scale_x.clamp(0.25, 4.0)
    } else {
        1.0
    };
    let sy = if scale_y.is_finite() && scale_y > 0.0 {
        scale_y.clamp(0.25, 4.0)
    } else {
        1.0
    };
    let raw_w = (lw * sx).round().max(1.0);
    let raw_h = (lh * sy).round().max(1.0);
    if max_width > 0 && (raw_w > max_width as f64 || raw_h > max_width as f64) {
        let ratio = (max_width as f64) / raw_w.max(raw_h);
        let tw = (raw_w * ratio).round().max(1.0) as u32;
        let th = (raw_h * ratio).round().max(1.0) as u32;
        (tw, th)
    } else {
        (raw_w as u32, raw_h as u32)
    }
}

/// Returns any blocked window IDs that were NOT excluded by `SCContentFilter` so the caller
/// can apply fail-closed in-memory redaction (or deny the capture if bounds are incomplete).
pub fn find_unexcluded_blocked_window_ids(
    blocked_window_ids: &[u64],
    excluded_ids: &HashSet<u64>,
) -> Vec<u64> {
    let mut seen = HashSet::new();
    let mut missing = Vec::new();
    for &wid in blocked_window_ids {
        if !excluded_ids.contains(&wid) && seen.insert(wid) {
            missing.push(wid);
        }
    }
    missing
}

/// Merges default sensitive blocked apps with caller-supplied blocked apps (case-insensitive dedup).
pub fn merge_blocked_apps(default_apps: &[String], extra_apps: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in default_apps.iter().chain(extra_apps.iter()) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = trimmed.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(trimmed.to_string());
        }
    }
    out
}

/// Formats `capture_method` telemetry accurately, prefixing `helper_` for non-fallback captures
/// served by `Bifrost Computer Use.app`.
pub fn format_capture_method(base_method: &str, via_helper: bool) -> String {
    if !via_helper || base_method.starts_with("helper_") || base_method.ends_with("_fallback") {
        base_method.to_string()
    } else {
        format!("helper_{base_method}")
    }
}

/// Determines whether a helper capture RPC error may safely fall back to local capture.
/// Security, abort, and caller-validation errors MUST fail closed and never fall back.
pub fn is_helper_capture_fallback_allowed(err: &AutomationError) -> bool {
    !matches!(
        err,
        AutomationError::PolicyDenied(_)
            | AutomationError::Aborted(_)
            | AutomationError::InvalidArgument(_)
            | AutomationError::NotFound(_)
    )
}

/// Computes clamped CoreGraphics bitmap-space `(x, cg_y, w, h)` rectangles (bottom-left origin)
/// for blocked sensitive windows intersecting the captured image region.
pub fn compute_redaction_rects(
    origin_x: f64,
    origin_y: f64,
    scale_x: f64,
    scale_y: f64,
    img_w: u32,
    img_h: u32,
    blocked_windows: &[WindowSummary],
) -> Vec<(f64, f64, f64, f64)> {
    if img_w == 0
        || img_h == 0
        || !scale_x.is_finite()
        || !scale_y.is_finite()
        || scale_x <= 0.0
        || scale_y <= 0.0
    {
        return Vec::new();
    }
    let (max_w, max_h) = (img_w as f64, img_h as f64);
    let mut rects = Vec::new();
    for w in blocked_windows {
        if w.width <= 0.0 || w.height <= 0.0 {
            continue;
        }
        let x0 = ((w.x - origin_x) * scale_x).clamp(0.0, max_w);
        let x1 = ((w.x + w.width - origin_x) * scale_x).clamp(0.0, max_w);
        let y0 = ((w.y - origin_y) * scale_y).clamp(0.0, max_h);
        let y1 = ((w.y + w.height - origin_y) * scale_y).clamp(0.0, max_h);
        let (rw, rh) = (x1 - x0, y1 - y0);
        if rw > 0.0 && rh > 0.0 && rw.is_finite() && rh.is_finite() {
            rects.push((x0, max_h - y1, rw, rh));
        }
    }
    rects
}

/// Computes the bounding union rectangle across all active displays (supports negative coordinates).
pub fn union_display_bounds(displays: &[DisplayBounds]) -> Option<(f64, f64, f64, f64)> {
    let first = displays.first()?;
    let (mut min_x, mut min_y) = (first.x, first.y);
    let (mut max_x, mut max_y) = (first.x + first.width, first.y + first.height);
    for d in &displays[1..] {
        min_x = min_x.min(d.x);
        min_y = min_y.min(d.y);
        max_x = max_x.max(d.x + d.width);
        max_y = max_y.max(d.y + d.height);
    }
    Some((
        min_x,
        min_y,
        (max_x - min_x).max(1.0),
        (max_y - min_y).max(1.0),
    ))
}

/// Resolves the target display rectangle `(x, y, width, height, resolved_display_index)` for a
/// 1-based `display_index`, or defaults to the main display when `display_index` is `None`.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn resolve_display_rect(
    displays: &[DisplayBounds],
    display_index: Option<usize>,
) -> Result<(f64, f64, f64, f64, Option<usize>)> {
    if let Some(idx) = display_index {
        let d = displays.iter().find(|d| d.index == idx).ok_or_else(|| {
            AutomationError::InvalidArgument(format!(
                "display_index {idx} is out of range (available displays: 1..={})",
                displays.len()
            ))
        })?;
        return Ok((d.x, d.y, d.width.max(1.0), d.height.max(1.0), Some(d.index)));
    }
    if let Some(m) = displays
        .iter()
        .find(|d| d.is_main)
        .or_else(|| displays.first())
    {
        return Ok((m.x, m.y, m.width.max(1.0), m.height.max(1.0), None));
    }
    Ok((0.0, 0.0, 1.0, 1.0, None))
}

/// Resolves the target `DisplayBounds` for a single-display screenshot request.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn resolve_target_display(
    displays: &[DisplayBounds],
    resolved_display_index: Option<usize>,
) -> Option<&DisplayBounds> {
    match resolved_display_index {
        Some(idx) => displays.iter().find(|d| d.index == idx),
        None => displays
            .iter()
            .find(|d| d.is_main)
            .or_else(|| displays.first()),
    }
}

/// Resolves the target display rectangle `(x, y, width, height, resolved_display_index)`,
/// returning the multi-display union rectangle when `display_index` is `None`,
/// `all_displays` is `true`, and more than one display is active.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn resolve_display_rect_with_options(
    displays: &[DisplayBounds],
    display_index: Option<usize>,
    all_displays: bool,
) -> Result<(f64, f64, f64, f64, Option<usize>)> {
    if display_index.is_none() && all_displays && displays.len() > 1 {
        if let Some((x, y, w, h)) = union_display_bounds(displays) {
            return Ok((x, y, w, h, None));
        }
    }
    resolve_display_rect(displays, display_index)
}

pub(crate) fn opt_str<'a>(args: &'a Value, k: &str) -> Option<&'a str> {
    args.get(k).and_then(Value::as_str)
}
pub(crate) fn opt_u64(args: &Value, k: &str) -> Option<u64> {
    args.get(k).and_then(Value::as_u64)
}
pub(crate) fn opt_f64(args: &Value, k: &str) -> Option<f64> {
    args.get(k).and_then(Value::as_f64)
}
pub(crate) fn opt_bool(args: &Value, k: &str) -> Option<bool> {
    args.get(k).and_then(Value::as_bool)
}
pub(crate) fn req_str<'a>(args: &'a Value, k: &str, op: &str) -> Result<&'a str> {
    opt_str(args, k).ok_or_else(|| AutomationError::InvalidArgument(format!("{op} requires '{k}'")))
}
pub(crate) fn req_f64(args: &Value, k: &str, op: &str) -> Result<f64> {
    args.get(k)
        .and_then(Value::as_f64)
        .ok_or_else(|| AutomationError::InvalidArgument(format!("{op} requires '{k}'")))
}
pub(crate) fn req_idx(args: &Value, op: &str) -> Result<usize> {
    opt_u64(args, "element_index")
        .map(|v| v as usize)
        .ok_or_else(|| AutomationError::InvalidArgument(format!("{op} requires 'element_index'")))
}

pub(crate) fn parse_drag_points(args: &Value) -> Result<Vec<(f64, f64)>> {
    if let Some(arr) = args.get("path").and_then(Value::as_array) {
        if arr.len() < 2 {
            return Err(AutomationError::InvalidArgument(
                "drag 'path' requires at least 2 [x, y] points".into(),
            ));
        }
        return arr
            .iter()
            .map(|item| {
                let pair = item.as_array().filter(|a| a.len() == 2);
                pair.and_then(|p| Some((p[0].as_f64()?, p[1].as_f64()?)))
                    .ok_or_else(|| {
                        AutomationError::InvalidArgument(
                            "drag 'path' entries must be numeric [x, y] pairs".into(),
                        )
                    })
            })
            .collect();
    }
    Ok(vec![
        (
            req_f64(args, "from_x", "drag")?,
            req_f64(args, "from_y", "drag")?,
        ),
        (
            req_f64(args, "to_x", "drag")?,
            req_f64(args, "to_y", "drag")?,
        ),
    ])
}

pub(crate) fn parse_modifiers(val: Option<&Value>) -> Result<Modifiers> {
    let mut m = Modifiers::default();
    let Some(arr) = val.and_then(Value::as_array) else {
        return Ok(m);
    };
    for item in arr {
        let tok = item
            .as_str()
            .ok_or_else(|| AutomationError::InvalidArgument("modifiers must be strings".into()))?;
        match tok.trim().to_ascii_lowercase().as_str() {
            "shift" => m.shift = true,
            "ctrl" | "control" => m.ctrl = true,
            "alt" | "option" => m.alt = true,
            "super" | "cmd" | "command" | "meta" => m.meta = true,
            other => {
                return Err(AutomationError::InvalidArgument(format!(
                    "unknown modifier '{other}'"
                )))
            }
        }
    }
    Ok(m)
}

pub(crate) fn is_window_blocked(cfg: &ComputerUseConfig, w: &WindowSummary) -> bool {
    let blocked_only = ComputerUseConfig {
        enabled: true,
        allowed_apps: Vec::new(),
        blocked_apps: cfg.blocked_apps.clone(),
        block_private_browser_windows: cfg.block_private_browser_windows,
        ..ComputerUseConfig::default()
    };
    if enforce_app_policy(&blocked_only, Some(&w.app), w.bundle_id.as_deref()).is_err() {
        return true;
    }
    crate::policy::enforce_window_privacy_policy_with_hint(
        &blocked_only,
        Some(&w.app),
        w.bundle_id.as_deref(),
        Some(&w.title),
        w.is_private_browser,
    )
    .is_err()
}

/// Merges on-screen windows (front-to-back z-order) with off-screen Dock-minimized windows,
/// deduplicating by `WindowSummary.id` and tagging appended off-screen entries as minimized.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn merge_on_screen_and_minimized_windows(
    mut on_screen: Vec<WindowSummary>,
    minimized_candidates: Vec<WindowSummary>,
) -> Vec<WindowSummary> {
    let mut seen: HashSet<u64> = on_screen.iter().map(|w| w.id).collect();
    for mut win in minimized_candidates {
        if win.id == 0 || !seen.insert(win.id) {
            continue;
        }
        win.minimized = Some(true);
        on_screen.push(win);
    }
    on_screen
}

#[cfg(target_os = "macos")]
pub(crate) mod cg {
    use super::{c_void, CFTypeRef};

    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    pub struct CGPoint {
        pub x: f64,
        pub y: f64,
    }
    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    pub struct CGSize {
        pub width: f64,
        pub height: f64,
    }
    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    pub struct CGRect {
        pub origin: CGPoint,
        pub size: CGSize,
    }
    impl CGRect {
        pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
            Self {
                origin: CGPoint { x, y },
                size: CGSize { width, height },
            }
        }
        pub fn null_rect() -> Self {
            Self::new(f64::INFINITY, f64::INFINITY, 0.0, 0.0)
        }
    }

    pub type CGImageRef = *mut c_void;
    pub type CGContextRef = *mut c_void;
    pub type CGColorSpaceRef = *mut c_void;
    pub type CGImageSourceRef = *mut c_void;
    pub type CGImageDestinationRef = *mut c_void;
    pub type CFDataRef = *const c_void;
    pub type CFMutableDataRef = *mut c_void;

    pub const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
    pub const K_CG_WINDOW_LIST_OPTION_INCLUDING_WINDOW: u32 = 1 << 3;
    pub const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;
    pub const K_CG_WINDOW_IMAGE_DEFAULT: u32 = 0;
    pub const K_CG_WINDOW_IMAGE_BOUNDS_IGNORE_FRAMING: u32 = 1 << 0;
    pub const K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST: u32 = 1;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        pub fn CGMainDisplayID() -> u32;
        pub fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
        pub fn CGDisplayBounds(display: u32) -> CGRect;
        pub fn CGDisplayCreateImage(display: u32) -> CGImageRef;
        pub fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> CFTypeRef;
        pub fn CGWindowListCreateImage(b: CGRect, opt: u32, wid: u32, img_opt: u32) -> CGImageRef;
        pub fn CGWindowListCreateImageFromArray(
            b: CGRect,
            arr: CFTypeRef,
            img_opt: u32,
        ) -> CGImageRef;
        pub fn CGImageGetWidth(image: CGImageRef) -> usize;
        pub fn CGImageGetHeight(image: CGImageRef) -> usize;
        pub fn CGImageCreateWithImageInRect(image: CGImageRef, rect: CGRect) -> CGImageRef;
        pub fn CGImageRelease(image: CGImageRef);
        pub fn CGColorSpaceCreateDeviceRGB() -> CGColorSpaceRef;
        pub fn CGColorSpaceRelease(space: CGColorSpaceRef);
        pub fn CGBitmapContextCreate(
            data: *mut c_void,
            w: usize,
            h: usize,
            bpc: usize,
            bpr: usize,
            space: CGColorSpaceRef,
            bitmap_info: u32,
        ) -> CGContextRef;
        pub fn CGContextDrawImage(c: CGContextRef, rect: CGRect, image: CGImageRef);
        pub fn CGContextSetRGBFillColor(c: CGContextRef, r: f64, g: f64, b: f64, a: f64);
        pub fn CGContextFillRect(c: CGContextRef, rect: CGRect);
        pub fn CGBitmapContextCreateImage(c: CGContextRef) -> CGImageRef;
        pub fn CGContextRelease(c: CGContextRef);
    }

    #[link(name = "ImageIO", kind = "framework")]
    extern "C" {
        pub static kCGImageDestinationLossyCompressionQuality: CFTypeRef;
        pub static kCGImageDestinationImageMaxPixelSize: CFTypeRef;
        pub fn CGImageSourceCreateWithData(data: CFDataRef, options: CFTypeRef)
            -> CGImageSourceRef;
        pub fn CGImageSourceCreateImageAtIndex(
            isrc: CGImageSourceRef,
            index: usize,
            options: CFTypeRef,
        ) -> CGImageRef;
        pub fn CGImageDestinationCreateWithData(
            data: CFMutableDataRef,
            uti: CFTypeRef,
            count: usize,
            options: CFTypeRef,
        ) -> CGImageDestinationRef;
        pub fn CGImageDestinationAddImage(
            idst: CGImageDestinationRef,
            image: CGImageRef,
            properties: CFTypeRef,
        );
        pub fn CGImageDestinationFinalize(idst: CGImageDestinationRef) -> bool;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        pub fn CFArrayCreate(
            alloc: core_foundation_sys::base::CFAllocatorRef,
            values: *const *const c_void,
            num_values: isize,
            callbacks: *const c_void,
        ) -> CFTypeRef;
        pub fn CFDataCreate(
            alloc: core_foundation_sys::base::CFAllocatorRef,
            bytes: *const u8,
            length: isize,
        ) -> CFDataRef;
        pub fn CFDataCreateMutable(
            alloc: core_foundation_sys::base::CFAllocatorRef,
            capacity: isize,
        ) -> CFMutableDataRef;
        pub fn CFDataGetLength(the_data: CFMutableDataRef) -> isize;
        pub fn CFDataGetBytePtr(the_data: CFMutableDataRef) -> *const u8;
    }
}
#[cfg(target_os = "macos")]
use cg::*;

#[cfg(target_os = "macos")]
fn dict_str(dict: &CFDictionary<CFString, CFType>, key: &str) -> Option<String> {
    dict.find(CFString::new(key))
        .and_then(|v| v.downcast::<CFString>())
        .map(|s| s.to_string())
}

#[cfg(target_os = "macos")]
fn dict_i64(dict: &CFDictionary<CFString, CFType>, key: &str) -> Option<i64> {
    dict.find(CFString::new(key))
        .and_then(|v| v.downcast::<CFNumber>())
        .and_then(|n| n.to_i64())
}

#[cfg(target_os = "macos")]
fn dict_f64(dict: &CFDictionary<CFString, CFType>, key: &str) -> Option<f64> {
    dict.find(CFString::new(key))
        .and_then(|v| v.downcast::<CFNumber>())
        .and_then(|n| n.to_f64())
}

#[cfg(target_os = "macos")]
fn list_cg_windows_with_opts(
    opts: u32,
    running: &std::collections::HashMap<u32, crate::computer::macos_objc::RunningAppInfo>,
    detect_privacy: bool,
) -> Result<Vec<WindowSummary>> {
    // SAFETY: CoreGraphics returns an owned CFArrayRef of CFDictionaryRef or null.
    let raw = unsafe { CGWindowListCopyWindowInfo(opts, 0) };
    if raw.is_null() {
        return Err(AutomationError::ComputerUse(
            "CGWindowListCopyWindowInfo returned null".to_string(),
        ));
    }
    // SAFETY: Ownership transferred under Copy rule.
    let list: CFArray<CFDictionary<CFString, CFType>> =
        unsafe { CFArray::wrap_under_create_rule(raw.cast()) };
    let bounds_key = CFString::new("kCGWindowBounds");

    let mut windows = Vec::new();
    for entry in list.iter() {
        if dict_i64(&entry, "kCGWindowLayer").unwrap_or(0) != 0 {
            continue;
        }
        let Some(app) = dict_str(&entry, "kCGWindowOwnerName") else {
            continue;
        };
        let id = dict_i64(&entry, "kCGWindowNumber").unwrap_or(0) as u64;
        let pid = dict_i64(&entry, "kCGWindowOwnerPID").unwrap_or(0) as u32;
        let title = dict_str(&entry, "kCGWindowName").unwrap_or_default();
        let bundle_id = running.get(&pid).and_then(|i| i.bundle_id.clone());

        let (mut x, mut y, mut width, mut height) = (0.0, 0.0, 0.0, 0.0);
        if let Some(bdict) = entry
            .find(&bounds_key)
            .and_then(|v| v.downcast::<CFDictionary>())
        {
            // SAFETY: kCGWindowBounds is a CFDictionary<CFString, CFNumber>.
            let typed: CFDictionary<CFString, CFType> =
                unsafe { CFDictionary::wrap_under_get_rule(bdict.as_concrete_TypeRef()) };
            x = dict_f64(&typed, "X").unwrap_or(0.0);
            y = dict_f64(&typed, "Y").unwrap_or(0.0);
            width = dict_f64(&typed, "Width").unwrap_or(0.0);
            height = dict_f64(&typed, "Height").unwrap_or(0.0);
        }
        if width <= 0.0 || height <= 0.0 {
            continue;
        }
        windows.push(WindowSummary {
            id,
            app,
            bundle_id,
            pid,
            title,
            x,
            y,
            width,
            height,
            minimized: None,
            is_private_browser: None,
        });
    }
    if detect_privacy {
        crate::computer::macos_privacy::detect_macos_private_browser_windows(&mut windows);
    }
    Ok(windows)
}

/// Reads the true WindowServer composited frame (`kCGWindowBounds`) for a single `CGWindowID`.
/// Unlike `AXPosition`/`AXSize` (which on macOS 26 AppKit immediately report the target frame
/// while WindowServer is still animating for ~150-220ms), `CGWindowListCopyWindowInfo` reflects
/// the actual on-screen animated position and size frame by frame.
#[cfg(target_os = "macos")]
pub(crate) fn cg_window_bounds(window_id: u64) -> Option<crate::ax::AxRect> {
    let wid = u32::try_from(window_id).ok().filter(|&id| id > 0)?;
    // SAFETY: CoreGraphics returns an owned CFArrayRef of CFDictionaryRef or null.
    let raw = unsafe { CGWindowListCopyWindowInfo(K_CG_WINDOW_LIST_OPTION_INCLUDING_WINDOW, wid) };
    if raw.is_null() {
        return None;
    }
    // SAFETY: Ownership transferred under Copy rule.
    let list: CFArray<CFDictionary<CFString, CFType>> =
        unsafe { CFArray::wrap_under_create_rule(raw.cast()) };
    let entry = list.get(0)?;
    let bounds_key = CFString::new("kCGWindowBounds");
    let bdict = entry.find(&bounds_key)?.downcast::<CFDictionary>()?;
    // SAFETY: kCGWindowBounds is a CFDictionary<CFString, CFNumber>.
    let typed: CFDictionary<CFString, CFType> =
        unsafe { CFDictionary::wrap_under_get_rule(bdict.as_concrete_TypeRef()) };
    let x = dict_f64(&typed, "X")?;
    let y = dict_f64(&typed, "Y")?;
    let width = dict_f64(&typed, "Width")?;
    let height = dict_f64(&typed, "Height")?;
    (width > 0.0 && height > 0.0).then_some(crate::ax::AxRect {
        x,
        y,
        width,
        height,
    })
}

#[cfg(target_os = "macos")]
pub fn list_on_screen_windows_checked() -> Result<Vec<WindowSummary>> {
    let running = crate::computer::macos_objc::running_applications();
    list_cg_windows_with_opts(
        K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
        &running,
        true,
    )
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn filter_offscreen_window_candidates(
    all_windows: Vec<WindowSummary>,
    on_screen_ids: &HashSet<u64>,
    self_pid: u32,
) -> Vec<WindowSummary> {
    all_windows
        .into_iter()
        .filter(|w| {
            w.id != 0
                && w.pid != self_pid
                && !on_screen_ids.contains(&w.id)
                && w.width > 0.0
                && w.height > 0.0
        })
        .collect()
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn fallback_minimized_candidates(offscreen: Vec<WindowSummary>) -> Vec<WindowSummary> {
    offscreen
        .into_iter()
        .filter(|w| !w.title.trim().is_empty() && w.width >= 50.0 && w.height >= 50.0)
        .collect()
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn collect_offscreen_candidate_pids(
    offscreen: &[WindowSummary],
) -> Vec<(u32, String, Option<String>)> {
    let mut seen_pids = HashSet::new();
    let mut out = Vec::new();
    for w in offscreen {
        if seen_pids.insert(w.pid) {
            out.push((w.pid, w.app.clone(), w.bundle_id.clone()));
        }
    }
    out
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn build_minimized_window_summary(
    wid: u64,
    offscreen_by_id: &std::collections::HashMap<u64, WindowSummary>,
    ax_title: String,
    ax_rect: Option<crate::ax::AxRect>,
    app_name: &str,
    bundle_id: Option<&str>,
    pid: u32,
) -> WindowSummary {
    if let Some(mut cg_win) = offscreen_by_id.get(&wid).cloned() {
        if cg_win.title.trim().is_empty() && !ax_title.is_empty() {
            cg_win.title = ax_title;
        }
        cg_win.minimized = Some(true);
        return cg_win;
    }
    let b = ax_rect.unwrap_or(crate::ax::AxRect {
        x: 0.0,
        y: 0.0,
        width: 1.0,
        height: 1.0,
    });
    WindowSummary {
        id: wid,
        app: app_name.to_string(),
        bundle_id: bundle_id.map(str::to_string),
        pid,
        title: ax_title,
        x: b.x,
        y: b.y,
        width: b.width,
        height: b.height,
        minimized: Some(true),
        is_private_browser: None,
    }
}

#[cfg(target_os = "macos")]
pub fn list_windows_including_minimized_checked() -> Result<Vec<WindowSummary>> {
    use crate::computer::macos::{
        _AXUIElementGetWindow, ax_bool_attr, ax_bounds, ax_copy_attr, ax_string_attr,
        AXUIElementCreateApplication, AXUIElementRef,
    };
    use crate::permissions::macos_is_accessibility_trusted;
    use core_foundation::base::CFRelease;

    let running = crate::computer::macos_objc::running_applications();
    let on_screen = list_cg_windows_with_opts(
        K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
        &running,
        true,
    )?;
    let all_windows =
        list_cg_windows_with_opts(K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS, &running, false)?;
    let on_screen_ids: HashSet<u64> = on_screen.iter().map(|w| w.id).collect();
    let offscreen =
        filter_offscreen_window_candidates(all_windows, &on_screen_ids, std::process::id());
    if offscreen.is_empty() {
        return Ok(on_screen);
    }
    if !macos_is_accessibility_trusted() {
        return Ok(merge_on_screen_and_minimized_windows(
            on_screen,
            fallback_minimized_candidates(offscreen),
        ));
    }

    let offscreen_by_id: std::collections::HashMap<u64, WindowSummary> =
        offscreen.iter().cloned().map(|w| (w.id, w)).collect();
    let mut minimized = Vec::new();
    for (pid, app_name, bundle_id) in collect_offscreen_candidate_pids(&offscreen) {
        let app_ref = unsafe { AXUIElementCreateApplication(pid as i32) };
        if app_ref.is_null() {
            continue;
        }
        if let Some(ax_windows_raw) = ax_copy_attr(app_ref, "AXWindows") {
            let ax_windows: CFArray<CFType> =
                unsafe { CFArray::wrap_under_create_rule(ax_windows_raw.cast()) };
            for win in ax_windows.iter() {
                let win_ref = win.as_CFTypeRef() as AXUIElementRef;
                let mut wnum: u32 = 0;
                if ax_bool_attr(win_ref, "AXMinimized") != Some(true)
                    || unsafe { _AXUIElementGetWindow(win_ref, &mut wnum) } != 0
                    || wnum == 0
                {
                    continue;
                }
                let wid = u64::from(wnum);
                if on_screen_ids.contains(&wid) {
                    continue;
                }
                minimized.push(build_minimized_window_summary(
                    wid,
                    &offscreen_by_id,
                    ax_string_attr(win_ref, "AXTitle").unwrap_or_default(),
                    ax_bounds(win_ref),
                    &app_name,
                    bundle_id.as_deref(),
                    pid,
                ));
            }
        }
        unsafe { CFRelease(app_ref.cast()) };
    }
    Ok(merge_on_screen_and_minimized_windows(on_screen, minimized))
}
#[cfg(target_os = "macos")]
pub fn main_display_bounds() -> (f64, f64, f64, f64) {
    // SAFETY: CoreGraphics display geometry query with no pointer arguments.
    let rect = unsafe { CGDisplayBounds(CGMainDisplayID()) };
    (
        rect.origin.x,
        rect.origin.y,
        rect.size.width.max(1.0),
        rect.size.height.max(1.0),
    )
}

#[cfg(target_os = "macos")]
pub fn active_displays() -> Vec<DisplayBounds> {
    let main_id = unsafe { CGMainDisplayID() };
    let mut ids = [0u32; 32];
    let mut count: u32 = 0;
    // SAFETY: Passing stack buffer of 32 u32s with matching capacity.
    let rc = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    let fallback = [main_id];
    let slice: &[u32] = if rc == 0 && count > 0 {
        &ids[..(count as usize).min(ids.len())]
    } else {
        &fallback
    };
    slice
        .iter()
        .enumerate()
        .map(|(i, &id)| {
            // SAFETY: Valid active CGDirectDisplayID.
            let r = unsafe { CGDisplayBounds(id) };
            DisplayBounds {
                id,
                index: i + 1,
                x: r.origin.x,
                y: r.origin.y,
                width: r.size.width.max(1.0),
                height: r.size.height.max(1.0),
                is_main: id == main_id,
            }
        })
        .collect()
}

#[cfg(target_os = "macos")]
pub(crate) fn encode_cgimage(
    image: CGImageRef,
    max_width: u32,
    format: ScreenshotFormat,
) -> Option<Vec<u8>> {
    if image.is_null() {
        return None;
    }
    // SAFETY: Valid CGImageRef; all CF objects created here are released before returning.
    unsafe {
        let (img_w, img_h) = (
            CGImageGetWidth(image) as u32,
            CGImageGetHeight(image) as u32,
        );
        if img_w == 0 || img_h == 0 {
            return None;
        }
        let data = CFDataCreateMutable(kCFAllocatorDefault, 0);
        if data.is_null() {
            return None;
        }
        let uti = CFString::new(format.uti());
        let dest = CGImageDestinationCreateWithData(
            data,
            uti.as_concrete_TypeRef() as CFTypeRef,
            1,
            std::ptr::null(),
        );
        if dest.is_null() {
            CFRelease(data.cast());
            return None;
        }
        let cf_key = |k: CFTypeRef| {
            CFString::wrap_under_get_rule(k as core_foundation_sys::string::CFStringRef)
        };
        let mut pairs: Vec<(CFString, CFType)> = Vec::new();
        if format == ScreenshotFormat::Jpeg {
            pairs.push((
                cf_key(kCGImageDestinationLossyCompressionQuality),
                CFNumber::from(0.80f64).as_CFType(),
            ));
        }
        if max_width > 0 && (img_w > max_width || img_h > max_width) {
            pairs.push((
                cf_key(kCGImageDestinationImageMaxPixelSize),
                CFNumber::from(max_width as i64).as_CFType(),
            ));
        }
        let props = CFDictionary::from_CFType_pairs(&pairs);
        CGImageDestinationAddImage(dest, image, props.as_concrete_TypeRef() as CFTypeRef);
        let ok = CGImageDestinationFinalize(dest);
        CFRelease(dest.cast());
        let result = ok
            .then(|| (CFDataGetLength(data), CFDataGetBytePtr(data)))
            .filter(|&(len, ptr)| len > 0 && !ptr.is_null())
            .map(|(len, ptr)| std::slice::from_raw_parts(ptr, len as usize).to_vec());
        CFRelease(data.cast());
        result
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn create_rgba_bitmap_ctx(w: usize, h: usize) -> Option<CGContextRef> {
    let bpr = w.checked_mul(4).filter(|_| w > 0 && h > 0)?;
    // SAFETY: Creates a managed RGBA8 CoreGraphics bitmap context and releases its colorspace.
    unsafe {
        let cs = CGColorSpaceCreateDeviceRGB();
        if cs.is_null() {
            return None;
        }
        let ctx = CGBitmapContextCreate(
            std::ptr::null_mut(),
            w,
            h,
            8,
            bpr,
            cs,
            K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST,
        );
        CGColorSpaceRelease(cs);
        (!ctx.is_null()).then_some(ctx)
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn redact_and_encode_cgimage(
    img: CGImageRef,
    rects: &[(f64, f64, f64, f64)],
    max_width: u32,
    format: ScreenshotFormat,
) -> Option<Vec<u8>> {
    if img.is_null() {
        return None;
    }
    if rects.is_empty() {
        return encode_cgimage(img, max_width, format);
    }
    // SAFETY: Valid non-null CGImageRef; every allocated CG object is released before returning.
    unsafe {
        let (w, h) = (CGImageGetWidth(img), CGImageGetHeight(img));
        let ctx = create_rgba_bitmap_ctx(w, h)?;
        CGContextDrawImage(ctx, CGRect::new(0.0, 0.0, w as f64, h as f64), img);
        CGContextSetRGBFillColor(ctx, 0.0, 0.0, 0.0, 1.0);
        for &(x, y, rw, rh) in rects {
            CGContextFillRect(ctx, CGRect::new(x, y, rw, rh));
        }
        let redacted = CGBitmapContextCreateImage(ctx);
        CGContextRelease(ctx);
        if redacted.is_null() {
            return None;
        }
        let out = encode_cgimage(redacted, max_width, format);
        CGImageRelease(redacted);
        out
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn collect_blocked_windows(
    blocked_window_ids: &[u64],
    windows: &[WindowSummary],
    logical_width: f64,
    logical_height: f64,
) -> Option<Vec<WindowSummary>> {
    if blocked_window_ids.is_empty() {
        return Some(Vec::new());
    }
    let blocked_set: HashSet<u64> = blocked_window_ids.iter().copied().collect();
    let found: Vec<WindowSummary> = windows
        .iter()
        .filter(|w| blocked_set.contains(&w.id))
        .cloned()
        .collect();
    (found.len() == blocked_set.len() && logical_width > 0.0 && logical_height > 0.0)
        .then_some(found)
}

/// Fast single-display CoreGraphics capture (`CGDisplayCreateImage`) avoiding macOS 15+/26's
/// ~1s WindowServer pixel-readback stall on legacy `CGWindowListCreateImage`, while redacting
/// blocked sensitive windows in memory (fail-closed if blocked metadata is incomplete).
#[cfg(target_os = "macos")]
fn try_cgdisplay_capture(
    display: &DisplayBounds,
    max_width: u32,
    blocked_window_ids: &[u64],
    windows: &[WindowSummary],
    format: ScreenshotFormat,
) -> Option<Vec<u8>> {
    let blocked_wins =
        collect_blocked_windows(blocked_window_ids, windows, display.width, display.height)?;
    // SAFETY: CoreGraphics display image capture; returned CGImageRef is always released.
    let img = unsafe { CGDisplayCreateImage(display.id) };
    if img.is_null() {
        return None;
    }
    let out = if blocked_wins.is_empty() {
        encode_cgimage(img, max_width, format)
    } else {
        let (img_w, img_h) = unsafe { (CGImageGetWidth(img) as u32, CGImageGetHeight(img) as u32) };
        let rects = compute_redaction_rects(
            display.x,
            display.y,
            img_w as f64 / display.width,
            img_h as f64 / display.height,
            img_w,
            img_h,
            &blocked_wins,
        );
        redact_and_encode_cgimage(img, &rects, max_width, format)
    };
    // SAFETY: Non-null CGImageRef owned by this function.
    unsafe { CGImageRelease(img) };
    out
}

#[cfg(target_os = "macos")]
fn redact_blocked_windows_image(
    image_bytes: &[u8],
    rects: &[(f64, f64, f64, f64)],
    format: ScreenshotFormat,
) -> Option<Vec<u8>> {
    if image_bytes.is_empty() {
        return None;
    }
    if rects.is_empty() {
        return read_image_dimensions(image_bytes).map(|_| image_bytes.to_vec());
    }
    // SAFETY: Valid image bytes; every allocated CF/CG object is released before returning.
    unsafe {
        let cf_data = CFDataCreate(
            kCFAllocatorDefault,
            image_bytes.as_ptr(),
            image_bytes.len() as isize,
        );
        if cf_data.is_null() {
            return None;
        }
        let src = CGImageSourceCreateWithData(cf_data, std::ptr::null());
        if src.is_null() {
            CFRelease(cf_data);
            return None;
        }
        let img = CGImageSourceCreateImageAtIndex(src, 0, std::ptr::null());
        CFRelease(src.cast());
        CFRelease(cf_data);
        if img.is_null() {
            return None;
        }
        let out = redact_and_encode_cgimage(img, rects, 0, format);
        CGImageRelease(img);
        out
    }
}

#[cfg(target_os = "macos")]
fn try_cgimage_capture(
    window_id: Option<u64>,
    display_rect: CGRect,
    explicit_rect: bool,
    max_width: u32,
    blocked_window_ids: &[u64],
    format: ScreenshotFormat,
) -> Option<Vec<u8>> {
    // SAFETY: CoreGraphics image capture functions; returned CGImageRef is always released.
    let img: CGImageRef = unsafe {
        if let Some(wid) = window_id {
            CGWindowListCreateImage(
                CGRect::null_rect(),
                K_CG_WINDOW_LIST_OPTION_INCLUDING_WINDOW,
                wid as u32,
                K_CG_WINDOW_IMAGE_BOUNDS_IGNORE_FRAMING,
            )
        } else if !blocked_window_ids.is_empty() {
            let blocked: HashSet<u64> = blocked_window_ids.iter().copied().collect();
            let raw = CGWindowListCopyWindowInfo(K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY, 0);
            if raw.is_null() {
                return None;
            }
            let list: CFArray<CFDictionary<CFString, CFType>> =
                CFArray::wrap_under_create_rule(raw.cast());
            let key_num = CFString::new("kCGWindowNumber");
            let mut allowed_ids: Vec<*const c_void> = Vec::new();
            for entry in list.iter() {
                if let Some(wid) = entry
                    .find(&key_num)
                    .and_then(|v| v.downcast::<CFNumber>())
                    .and_then(|n| n.to_i64())
                {
                    let wid_u64 = wid as u64;
                    if !blocked.contains(&wid_u64) {
                        // CoreGraphics expects CGWindowID cast directly to const void*.
                        allowed_ids.push((wid_u64 as usize) as *const c_void);
                    }
                }
            }
            if allowed_ids.is_empty() {
                return None;
            }
            let arr = CFArrayCreate(
                kCFAllocatorDefault,
                allowed_ids.as_ptr(),
                allowed_ids.len() as isize,
                std::ptr::null(),
            );
            if arr.is_null() {
                return None;
            }
            let captured =
                CGWindowListCreateImageFromArray(display_rect, arr, K_CG_WINDOW_IMAGE_DEFAULT);
            CFRelease(arr);
            captured
        } else if explicit_rect {
            CGWindowListCreateImage(
                display_rect,
                K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY,
                0,
                K_CG_WINDOW_IMAGE_DEFAULT,
            )
        } else {
            return None;
        }
    };

    if img.is_null() {
        return None;
    }
    let encoded = encode_cgimage(img, max_width, format);
    // SAFETY: Non-null CGImageRef owned by this function.
    unsafe { CGImageRelease(img) };
    encoded
}

#[cfg(target_os = "macos")]
fn run_sips_resize(path: &Path, max_width: u32, format: ScreenshotFormat) {
    let mut cmd = Command::new("sips");
    cmd.args(["-Z", &max_width.to_string()]);
    if format == ScreenshotFormat::Jpeg {
        cmd.args(["--setProperty", "formatOptions", "80"]);
    }
    let _ = cmd
        .arg(path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(target_os = "macos")]
fn downscale_image_with_sips(bytes: Vec<u8>, max_width: u32, format: ScreenshotFormat) -> Vec<u8> {
    if max_width == 0 {
        return bytes;
    }
    if let Some((w, h)) = read_image_dimensions(&bytes) {
        if w <= max_width && h <= max_width {
            return bytes;
        }
    }
    let tmp = std::env::temp_dir().join(format!(
        "bifrost-cua-sips-{}.{}",
        uuid::Uuid::new_v4(),
        format.ext()
    ));
    if std::fs::write(&tmp, &bytes).is_err() {
        return bytes;
    }
    run_sips_resize(&tmp, max_width, format);
    let out = std::fs::read(&tmp).unwrap_or(bytes);
    let _ = std::fs::remove_file(&tmp);
    out
}

/// ScreenCaptureKit-backed window capture helper for macOS 15+ / 26.
///
/// On macOS 15+, `CGWindowListCreateImage` is deprecated and may return null; Apple's
/// `screencapture -x -t <jpg|png> -l <wid> -o` internally executes through the ScreenCaptureKit
/// pipeline without requiring a Swift/ObjC2 SCK async runtime.
#[cfg(target_os = "macos")]
pub(crate) fn screencapture_sck_window_bytes(
    window_id: u64,
    max_width: u32,
    format: ScreenshotFormat,
) -> Result<Vec<u8>> {
    capture_via_screencapture(Some(window_id), None, None, max_width, format)
}

#[cfg(target_os = "macos")]
pub fn capture_screenshot_with_format(
    window_id: Option<u64>,
    display_index: Option<usize>,
    all_displays: bool,
    format: ScreenshotFormat,
    max_width: u32,
    blocked_window_ids: &[u64],
    windows: &[WindowSummary],
) -> Result<ScreenshotOutput> {
    let default_blocked: Vec<String> = crate::config::DEFAULT_SENSITIVE_BLOCKED_APPS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    capture_screenshot_with_context(
        window_id,
        display_index,
        all_displays,
        format,
        max_width,
        blocked_window_ids,
        &default_blocked,
        windows,
        is_running_in_cua_helper(),
    )
}

#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)]
pub fn capture_screenshot_with_context(
    window_id: Option<u64>,
    display_index: Option<usize>,
    all_displays: bool,
    format: ScreenshotFormat,
    max_width: u32,
    blocked_window_ids: &[u64],
    blocked_apps: &[String],
    windows: &[WindowSummary],
    via_helper: bool,
) -> Result<ScreenshotOutput> {
    if let Some(wid) = window_id {
        if blocked_window_ids.contains(&wid) {
            return Err(AutomationError::PolicyDenied(format!(
                "target window {wid} belongs to a blocked application"
            )));
        }
    }
    if !macos_has_screen_recording_permission() {
        return Err(AutomationError::PermissionDenied(
            "macOS Screen Recording permission is required. Open System Settings -> Privacy & Security -> Screen & System Audio Recording, or run `bifrost remote setup --install-helper --launch-helper --open` (and check `bifrost computer status`).".to_string(),
        ));
    }

    let displays = active_displays();
    let use_union =
        window_id.is_none() && display_index.is_none() && all_displays && displays.len() > 1;
    let (disp_x, disp_y, disp_w, disp_h, resolved_display_index) =
        resolve_display_rect_with_options(&displays, display_index, all_displays)?;
    let display_rect = CGRect::new(disp_x, disp_y, disp_w, disp_h);

    let (origin_x, origin_y, logical_width, logical_height, target_app) =
        if let Some(wid) = window_id {
            if let Some(w) = windows.iter().find(|w| w.id == wid) {
                (w.x, w.y, w.width, w.height, Some(w.app.clone()))
            } else {
                (disp_x, disp_y, disp_w, disp_h, None)
            }
        } else {
            (disp_x, disp_y, disp_w, disp_h, None)
        };

    // 1. Primary path: Native ScreenCaptureKit (warm SCStream cache for repeat unfiltered
    //    captures, or SCScreenshotManager with SCContentFilter excludingWindows /
    //    desktopIndependentWindow). Eliminates the ~1.06s `/usr/sbin/screencapture` stall.
    let sck_result = if let Some(wid) = window_id {
        crate::computer::macos_sck::try_sck_window_capture(
            wid,
            &displays,
            windows,
            max_width,
            blocked_window_ids,
            format,
        )
    } else if use_union {
        crate::computer::macos_sck::try_sck_all_displays_capture(
            &displays,
            (disp_x, disp_y, disp_w, disp_h),
            max_width,
            blocked_window_ids,
            blocked_apps,
            windows,
            format,
        )
    } else {
        resolve_target_display(&displays, resolved_display_index).and_then(|d| {
            crate::computer::macos_sck::try_sck_display_capture(
                d,
                max_width,
                blocked_window_ids,
                blocked_apps,
                windows,
                format,
            )
        })
    };

    // 2. Graceful fallback chain when ScreenCaptureKit is unavailable or fails (older macOS,
    //    locked screen, or unsupported window): CGDisplayCreateImage -> CGWindowList -> screencapture.
    let explicit_rect = resolved_display_index.is_some() || use_union;
    let (bytes, capture_method): (Vec<u8>, &'static str) = if let Some(sck) = sck_result {
        let method = if sck.from_stream { "sck_stream" } else { "sck" };
        (sck.bytes, method)
    } else if let Some(in_mem) = (window_id.is_none() && !use_union)
        .then(|| resolve_target_display(&displays, resolved_display_index))
        .flatten()
        .and_then(|d| try_cgdisplay_capture(d, max_width, blocked_window_ids, windows, format))
    {
        (
            downscale_image_with_sips(in_mem, max_width, format),
            "cgdisplay",
        )
    } else if let Some(wid) = window_id {
        match screencapture_sck_window_bytes(wid, max_width, format) {
            Ok(out) => (out, "screencapture_fallback"),
            Err(sc_err) => match try_cgimage_capture(
                Some(wid),
                display_rect,
                explicit_rect,
                max_width,
                blocked_window_ids,
                format,
            ) {
                Some(in_mem) => (
                    downscale_image_with_sips(in_mem, max_width, format),
                    "cgwindowlist_fallback",
                ),
                None => return Err(sc_err),
            },
        }
    } else if !blocked_window_ids.is_empty() || explicit_rect {
        if let Some(in_mem) = try_cgimage_capture(
            window_id,
            display_rect,
            explicit_rect,
            max_width,
            blocked_window_ids,
            format,
        ) {
            (
                downscale_image_with_sips(in_mem, max_width, format),
                "cgwindowlist",
            )
        } else {
            let union_rect = use_union.then_some((disp_x, disp_y, disp_w, disp_h));
            let raw = capture_via_screencapture(
                None,
                resolved_display_index,
                union_rect,
                max_width,
                format,
            )?;
            if !blocked_window_ids.is_empty() {
                let redacted = collect_blocked_windows(
                    blocked_window_ids,
                    windows,
                    logical_width,
                    logical_height,
                )
                .and_then(|blocked_wins| {
                    let (w, h) = read_image_dimensions(&raw)?;
                    let rects = compute_redaction_rects(
                        origin_x,
                        origin_y,
                        w as f64 / logical_width,
                        h as f64 / logical_height,
                        w,
                        h,
                        &blocked_wins,
                    );
                    redact_blocked_windows_image(&raw, &rects, format)
                });
                if let Some(out) = redacted {
                    (out, "screencapture_fallback")
                } else {
                    ensure_fallback_allowed_with_blocked_windows(window_id, blocked_window_ids)?;
                    (raw, "screencapture_fallback")
                }
            } else {
                (raw, "screencapture_fallback")
            }
        }
    } else {
        (
            capture_via_screencapture(None, None, None, max_width, format)?,
            "screencapture_fallback",
        )
    };

    let dims = read_image_dimensions(&bytes);
    let (scale_x, scale_y) = match dims {
        Some((w, h)) if logical_width > 0.0 && logical_height > 0.0 => (
            Some(w as f64 / logical_width),
            Some(h as f64 / logical_height),
        ),
        _ => (None, None),
    };
    let redacted_window_count =
        (window_id.is_none() && !blocked_window_ids.is_empty()).then_some(blocked_window_ids.len());
    let reported_method = Some(format_capture_method(
        capture_method,
        via_helper || is_running_in_cua_helper(),
    ));

    Ok(ScreenshotOutput {
        mime_type: format.mime_type().to_string(),
        data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        width: dims.map(|d| d.0),
        height: dims.map(|d| d.1),
        image_width: dims.map(|d| d.0),
        image_height: dims.map(|d| d.1),
        logical_width: Some(logical_width),
        logical_height: Some(logical_height),
        scale_x,
        scale_y,
        device_pixel_ratio: scale_x,
        origin_x: Some(origin_x),
        origin_y: Some(origin_y),
        window_id,
        display_index: resolved_display_index,
        app: target_app,
        coordinate_space: Some("image".to_string()),
        capture_method: reported_method,
        redacted_window_count,
        ..Default::default()
    })
}

#[cfg(target_os = "macos")]
fn capture_via_screencapture(
    window_id: Option<u64>,
    display_index: Option<usize>,
    rect: Option<(f64, f64, f64, f64)>,
    max_width: u32,
    format: ScreenshotFormat,
) -> Result<Vec<u8>> {
    let tmp = std::env::temp_dir().join(format!(
        "bifrost-cua-shot-{}.{}",
        uuid::Uuid::new_v4(),
        format.ext()
    ));
    let mut cmd = Command::new("screencapture");
    cmd.arg("-x").arg("-t").arg(format.ext());
    if let Some(wid) = window_id {
        cmd.arg("-l").arg(wid.to_string()).arg("-o");
    } else if let Some(idx) = display_index {
        cmd.arg("-D").arg(idx.to_string());
    } else if let Some((x, y, w, h)) = rect {
        cmd.arg("-R").arg(format!(
            "{},{},{},{}",
            x.round() as i64,
            y.round() as i64,
            w.round().max(1.0) as i64,
            h.round().max(1.0) as i64
        ));
    }
    cmd.arg(&tmp);
    let output = cmd.output()?;
    if !output.status.success() {
        let _ = std::fs::remove_file(&tmp);
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            format!("exit {}", output.status)
        } else {
            stderr.chars().take(200).collect()
        };
        return Err(AutomationError::ComputerUse(format!(
            "screencapture failed: {detail}"
        )));
    }
    if max_width > 0 {
        let needs_resize = std::fs::read(&tmp)
            .ok()
            .and_then(|b| read_image_dimensions(&b))
            .map(|(w, h)| w > max_width || h > max_width)
            .unwrap_or(true);
        if needs_resize {
            run_sips_resize(&tmp, max_width, format);
        }
    }
    let bytes = std::fs::read(&tmp)?;
    let _ = std::fs::remove_file(&tmp);
    Ok(bytes)
}

#[cfg(test)]
#[path = "macos_capture_tests.rs"]
mod tests;

/// Crops an already captured `ScreenshotOutput` to `region` (in logical screen coordinates)
/// and updates its pixel/origin/logical metadata so subsequent `image`-space clicks stay aligned.
pub fn crop_screenshot_output(
    mut shot: ScreenshotOutput,
    region: CaptureRegion,
    format: ScreenshotFormat,
    max_width: u32,
) -> Result<ScreenshotOutput> {
    let crop = compute_crop_pixel_rect(&shot, region)?;
    #[cfg(target_os = "macos")]
    let (width, height) = {
        let raw = base64::engine::general_purpose::STANDARD
            .decode(shot.data_base64.as_bytes())
            .map_err(|e| {
                AutomationError::ComputerUse(format!("decode screenshot for crop: {e}"))
            })?;
        let cropped_bytes = unsafe {
            let cf_data = CFDataCreate(kCFAllocatorDefault, raw.as_ptr(), raw.len() as isize);
            if cf_data.is_null() {
                None
            } else {
                let isrc = CGImageSourceCreateWithData(cf_data, std::ptr::null());
                CFRelease(cf_data.cast());
                if isrc.is_null() {
                    None
                } else {
                    let img = CGImageSourceCreateImageAtIndex(isrc, 0, std::ptr::null());
                    CFRelease(isrc.cast());
                    if img.is_null() {
                        None
                    } else {
                        let sub = CGImageCreateWithImageInRect(
                            img,
                            CGRect::new(
                                crop.px as f64,
                                crop.py as f64,
                                crop.pw as f64,
                                crop.ph as f64,
                            ),
                        );
                        CGImageRelease(img);
                        if sub.is_null() {
                            None
                        } else {
                            let encoded = encode_cgimage(sub, max_width, format);
                            CGImageRelease(sub);
                            encoded
                        }
                    }
                }
            }
        }
        .ok_or_else(|| {
            AutomationError::ComputerUse("failed to crop screenshot image via CoreGraphics".into())
        })?;
        shot.data_base64 = base64::engine::general_purpose::STANDARD.encode(&cropped_bytes);
        shot.mime_type = format.mime_type().to_string();
        read_image_dimensions(&cropped_bytes).ok_or_else(|| {
            AutomationError::ComputerUse("missing dimensions for cropped screenshot".into())
        })?
    };
    #[cfg(not(target_os = "macos"))]
    let (width, height) = {
        let _ = (max_width, format);
        (crop.pw, crop.ph)
    };
    shot.width = Some(width);
    shot.height = Some(height);
    shot.image_width = shot.width;
    shot.image_height = shot.height;
    shot.origin_x = Some(crop.origin_x);
    shot.origin_y = Some(crop.origin_y);
    shot.logical_width = Some(crop.logical_width);
    shot.logical_height = Some(crop.logical_height);
    shot.scale_x = Some(width as f64 / crop.logical_width);
    shot.scale_y = Some(height as f64 / crop.logical_height);
    shot.region = Some(CaptureRegion {
        x: crop.origin_x,
        y: crop.origin_y,
        width: crop.logical_width,
        height: crop.logical_height,
    });
    shot.clip = shot.region;
    Ok(shot)
}
