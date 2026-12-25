use std::collections::HashSet;
#[cfg(target_os = "macos")]
use std::ffi::c_void;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};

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

use crate::config::{AutomationError, ComputerUseConfig, Result};
use crate::keymap::Modifiers;
#[cfg(target_os = "macos")]
use crate::permissions::macos_has_screen_recording_permission;
use crate::policy::enforce_app_policy;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSummary {
    pub id: String,
    pub name: String,
    pub pid: u32,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowSummary {
    pub id: u64,
    pub app: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    pub pid: u32,
    pub title: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenshotFormat {
    #[default]
    Jpeg,
    Png,
}

impl ScreenshotFormat {
    pub fn parse(raw: Option<&str>) -> Result<Self> {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            None => Ok(Self::Jpeg),
            Some(s) => match s.to_ascii_lowercase().as_str() {
                "jpeg" | "jpg" | "image/jpeg" => Ok(Self::Jpeg),
                "png" | "image/png" => Ok(Self::Png),
                other => Err(AutomationError::InvalidArgument(format!(
                    "unsupported screenshot format '{other}' (expected 'jpeg' or 'png')"
                ))),
            },
        }
    }

    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn uti(self) -> &'static str {
        match self {
            Self::Jpeg => "public.jpeg",
            Self::Png => "public.png",
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn ext(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
        }
    }
}

/// Resolves the primary (frontmost in z-order) on-screen window matching `app` and/or `bundle_id`.
/// Prefers exact case-insensitive matches over substring matches, and prefers substantial windows
/// (`width >= 50 && height >= 50`) over tiny invisible helper windows.
pub fn resolve_app_primary_window<'a>(
    windows: &'a [WindowSummary],
    app: Option<&str>,
    bundle_id: Option<&str>,
) -> Option<&'a WindowSummary> {
    let app_needle = app
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let bundle_needle = bundle_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    if app_needle.is_none() && bundle_needle.is_none() {
        return None;
    }

    let is_substantial = |w: &&WindowSummary| w.width >= 50.0 && w.height >= 50.0;
    let exact_match = |w: &&WindowSummary| {
        app_needle.as_deref().is_some_and(|n| {
            w.app.eq_ignore_ascii_case(n)
                || w.bundle_id
                    .as_deref()
                    .is_some_and(|b| b.eq_ignore_ascii_case(n))
        }) || bundle_needle.as_deref().is_some_and(|n| {
            w.bundle_id
                .as_deref()
                .is_some_and(|b| b.eq_ignore_ascii_case(n))
        })
    };
    let contains_match = |w: &&WindowSummary| {
        app_needle.as_deref().is_some_and(|n| {
            w.app.to_ascii_lowercase().contains(n)
                || w.bundle_id
                    .as_deref()
                    .is_some_and(|b| b.to_ascii_lowercase().contains(n))
        }) || bundle_needle.as_deref().is_some_and(|n| {
            w.bundle_id
                .as_deref()
                .is_some_and(|b| b.to_ascii_lowercase().contains(n))
        })
    };

    windows
        .iter()
        .find(|w| exact_match(w) && is_substantial(w))
        .or_else(|| windows.iter().find(|w| exact_match(w)))
        .or_else(|| {
            windows
                .iter()
                .find(|w| contains_match(w) && is_substantial(w))
        })
        .or_else(|| windows.iter().find(|w| contains_match(w)))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScreenshotOutput {
    pub mime_type: String,
    pub data_base64: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_width: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_height: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale_x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale_y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinate_space: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AxQueryOptions {
    pub max_depth: usize,
    pub max_nodes: usize,
    #[serde(default)]
    pub auto_launch: bool,
}

impl Default for AxQueryOptions {
    fn default() -> Self {
        Self {
            max_depth: 16,
            max_nodes: 1200,
            auto_launch: false,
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

fn unescape_xml(raw: &str) -> String {
    raw.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn extract_xml_plist_string(xml: &str, key: &str) -> Option<String> {
    let needle = format!("<key>{key}</key>");
    let after_key = xml.split_once(&needle)?.1;
    let open = after_key.find("<string>")?;
    let rest = &after_key[open + "<string>".len()..];
    let close = rest.find("</string>")?;
    let val = unescape_xml(rest[..close].trim());
    (!val.is_empty()).then_some(val)
}

fn parse_app_bundle_plist(plist_path: &Path) -> (Option<String>, Option<String>) {
    if let Ok(bytes) = std::fs::read(plist_path) {
        if let Ok(xml) = std::str::from_utf8(&bytes) {
            if xml.contains("<key>") {
                let bid = extract_xml_plist_string(xml, "CFBundleIdentifier");
                let name = extract_xml_plist_string(xml, "CFBundleDisplayName")
                    .or_else(|| extract_xml_plist_string(xml, "CFBundleName"));
                if bid.is_some() || name.is_some() {
                    return (bid, name);
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = Command::new("plutil")
            .args(["-convert", "json", "-o", "-"])
            .arg(plist_path)
            .output()
        {
            if out.status.success() {
                if let Ok(v) = serde_json::from_slice::<Value>(&out.stdout) {
                    let str_field = |k: &str| {
                        v.get(k)
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    };
                    let bid = str_field("CFBundleIdentifier");
                    let name =
                        str_field("CFBundleDisplayName").or_else(|| str_field("CFBundleName"));
                    return (bid, name);
                }
            }
        }
    }
    (None, None)
}

/// Scans `dirs` for `*.app` bundles and extracts `CFBundleIdentifier` and display/bundle names
/// from `Contents/Info.plist` (pure-Rust XML parser with macOS `plutil` binary-plist fallback).
pub fn scan_installed_apps_in(dirs: &[PathBuf]) -> Vec<AppSummary> {
    let (mut apps, mut seen_ids, mut seen_names) = (Vec::new(), HashSet::new(), HashSet::new());
    for entries in dirs.iter().filter_map(|d| std::fs::read_dir(d).ok()) {
        for path in entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
            let Some(stem) = path
                .file_name()
                .and_then(|s| s.to_str())
                .and_then(|n| n.strip_suffix(".app").or_else(|| n.strip_suffix(".APP")))
            else {
                continue;
            };
            let plist = path.join("Contents/Info.plist");
            let (bid, pname) = if plist.is_file() {
                parse_app_bundle_plist(&plist)
            } else {
                (None, None)
            };
            let name = pname.unwrap_or_else(|| stem.to_string());
            let id = bid.unwrap_or_else(|| name.clone());
            let (ik, nk) = (
                id.trim().to_ascii_lowercase(),
                name.trim().to_ascii_lowercase(),
            );
            if (!ik.is_empty() && !seen_ids.insert(ik))
                || (!nk.is_empty() && !seen_names.insert(nk))
            {
                continue;
            }
            apps.push(AppSummary {
                id,
                name,
                pid: 0,
                active: false,
            });
        }
    }
    apps.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    apps
}

#[cfg(target_os = "macos")]
pub(crate) fn default_installed_app_dirs() -> Vec<PathBuf> {
    if cfg!(test) {
        return Vec::new();
    }
    let mut dirs = vec![
        PathBuf::from("/Applications"),
        PathBuf::from("/System/Applications"),
    ];
    if let Ok(home) = std::env::var("HOME") {
        dirs.push(PathBuf::from(home).join("Applications"));
    }
    dirs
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
        ..ComputerUseConfig::default()
    };
    enforce_app_policy(&blocked_only, Some(&w.app), w.bundle_id.as_deref()).is_err()
}

#[derive(Debug, Clone)]
pub struct ScreenshotFrame {
    pub origin_x: f64,
    pub origin_y: f64,
    pub scale_x: f64,
    pub scale_y: f64,
    pub logical_width: f64,
    pub logical_height: f64,
    pub image_width: u32,
    pub image_height: u32,
    pub window_id: Option<u64>,
    pub app: Option<String>,
}

impl ScreenshotFrame {
    pub fn from_output(shot: &ScreenshotOutput) -> Option<Self> {
        let pos = |o: Option<f64>, d: f64| o.filter(|&v| v > 0.0).unwrap_or(d);
        let image_width = shot.width.filter(|&w| w > 0)?;
        let image_height = shot.height.filter(|&h| h > 0)?;
        let logical_width = pos(shot.logical_width, image_width as f64);
        let logical_height = pos(shot.logical_height, image_height as f64);
        Some(Self {
            origin_x: shot.origin_x.unwrap_or(0.0),
            origin_y: shot.origin_y.unwrap_or(0.0),
            scale_x: pos(shot.scale_x, image_width as f64 / logical_width),
            scale_y: pos(shot.scale_y, image_height as f64 / logical_height),
            logical_width,
            logical_height,
            image_width,
            image_height,
            window_id: shot.window_id,
            app: shot.app.clone(),
        })
    }

    pub fn map_image_point(&self, x: f64, y: f64) -> (f64, f64) {
        (
            self.origin_x + x / self.scale_x,
            self.origin_y + y / self.scale_y,
        )
    }
}

/// Pure-Rust PNG (IHDR) and JPEG (SOF0/SOF2/SOFn) pixel dimension parser.
pub fn read_image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() >= 24 && bytes[0..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
        if &bytes[12..16] != b"IHDR" {
            return None;
        }
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return (w > 0 && h > 0).then_some((w, h));
    }
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut pos = 2usize;
    while pos < bytes.len() {
        while pos < bytes.len() && bytes[pos] != 0xFF {
            pos += 1;
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let marker = bytes[pos];
        pos += 1;
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            continue;
        }
        if pos + 2 > bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > bytes.len() {
            break;
        }
        if matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        ) {
            if seg_len < 7 {
                return None;
            }
            let h = u16::from_be_bytes([bytes[pos + 3], bytes[pos + 4]]) as u32;
            let w = u16::from_be_bytes([bytes[pos + 5], bytes[pos + 6]]) as u32;
            return (w > 0 && h > 0).then_some((w, h));
        }
        pos += seg_len;
    }
    None
}

#[cfg(target_os = "macos")]
mod cg {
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
        pub fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> CFTypeRef;
        pub fn CGWindowListCreateImage(b: CGRect, opt: u32, wid: u32, img_opt: u32) -> CGImageRef;
        pub fn CGWindowListCreateImageFromArray(
            b: CGRect,
            arr: CFTypeRef,
            img_opt: u32,
        ) -> CGImageRef;
        pub fn CGImageGetWidth(image: CGImageRef) -> usize;
        pub fn CGImageGetHeight(image: CGImageRef) -> usize;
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
pub fn list_on_screen_windows() -> Vec<WindowSummary> {
    let opts = K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS;
    // SAFETY: CoreGraphics returns an owned CFArrayRef of CFDictionaryRef or null.
    let raw = unsafe { CGWindowListCopyWindowInfo(opts, 0) };
    if raw.is_null() {
        return Vec::new();
    }
    // SAFETY: Ownership transferred under Copy rule.
    let list: CFArray<CFDictionary<CFString, CFType>> =
        unsafe { CFArray::wrap_under_create_rule(raw.cast()) };
    let running = crate::computer::macos_objc::running_applications();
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
        });
    }
    windows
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
fn encode_cgimage(image: CGImageRef, max_width: u32, format: ScreenshotFormat) -> Option<Vec<u8>> {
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
fn create_rgba_bitmap_ctx(w: usize, h: usize) -> Option<CGContextRef> {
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
        let (w, h) = (CGImageGetWidth(img), CGImageGetHeight(img));
        let Some(ctx) = create_rgba_bitmap_ctx(w, h) else {
            CGImageRelease(img);
            return None;
        };
        CGContextDrawImage(ctx, CGRect::new(0.0, 0.0, w as f64, h as f64), img);
        CGImageRelease(img);
        CGContextSetRGBFillColor(ctx, 0.0, 0.0, 0.0, 1.0);
        for &(x, y, rw, rh) in rects {
            CGContextFillRect(ctx, CGRect::new(x, y, rw, rh));
        }
        let redacted = CGBitmapContextCreateImage(ctx);
        CGContextRelease(ctx);
        if redacted.is_null() {
            return None;
        }
        let out = encode_cgimage(redacted, 0, format);
        CGImageRelease(redacted);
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

    // Prefer in-memory CoreGraphics + ImageIO capture for window-scoped, display-scoped,
    // multi-display union, or excluded-window shots; fall back to `screencapture` when allowed.
    let explicit_rect = resolved_display_index.is_some() || use_union;
    let bytes = if window_id.is_some() || !blocked_window_ids.is_empty() || explicit_rect {
        if let Some(in_mem) = try_cgimage_capture(
            window_id,
            display_rect,
            explicit_rect,
            max_width,
            blocked_window_ids,
            format,
        ) {
            downscale_image_with_sips(in_mem, max_width, format)
        } else if let Some(wid) = window_id {
            screencapture_sck_window_bytes(wid, max_width, format)?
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
                let blocked_set: HashSet<u64> = blocked_window_ids.iter().copied().collect();
                let blocked_wins: Vec<WindowSummary> = windows
                    .iter()
                    .filter(|w| blocked_set.contains(&w.id))
                    .cloned()
                    .collect();
                let redacted = (blocked_wins.len() == blocked_set.len()
                    && logical_width > 0.0
                    && logical_height > 0.0)
                    .then(|| read_image_dimensions(&raw))
                    .flatten()
                    .and_then(|(w, h)| {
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
                    out
                } else {
                    ensure_fallback_allowed_with_blocked_windows(window_id, blocked_window_ids)?;
                    raw
                }
            } else {
                raw
            }
        }
    } else {
        capture_via_screencapture(None, None, None, max_width, format)?
    };

    let dims = read_image_dimensions(&bytes);
    let (scale_x, scale_y) = match dims {
        Some((w, h)) if logical_width > 0.0 && logical_height > 0.0 => (
            Some(w as f64 / logical_width),
            Some(h as f64 / logical_height),
        ),
        _ => (None, None),
    };

    Ok(ScreenshotOutput {
        mime_type: format.mime_type().to_string(),
        data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        width: dims.map(|d| d.0),
        height: dims.map(|d| d.1),
        logical_width: Some(logical_width),
        logical_height: Some(logical_height),
        scale_x,
        scale_y,
        origin_x: Some(origin_x),
        origin_y: Some(origin_y),
        window_id,
        display_index: resolved_display_index,
        app: target_app,
        coordinate_space: Some("image".to_string()),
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
    let status = cmd.status()?;
    if !status.success() {
        let _ = std::fs::remove_file(&tmp);
        return Err(AutomationError::ComputerUse(format!(
            "screencapture failed with exit {status}"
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
mod tests {
    use super::*;

    fn mk_win(id: u64, x: f64, y: f64, width: f64, height: f64) -> WindowSummary {
        WindowSummary {
            id,
            app: "1Password".into(),
            bundle_id: Some("com.1password.1password".into()),
            pid: 1,
            title: "Vault".into(),
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn screenshot_frame_maps_image_to_logical_points() {
        let shot = ScreenshotOutput {
            mime_type: "image/jpeg".into(),
            width: Some(1920),
            height: Some(1080),
            logical_width: Some(960.0),
            logical_height: Some(540.0),
            scale_x: Some(2.0),
            scale_y: Some(2.0),
            origin_x: Some(10.0),
            origin_y: Some(20.0),
            ..Default::default()
        };
        let frame = ScreenshotFrame::from_output(&shot).expect("frame");
        assert_eq!(frame.map_image_point(100.0, 200.0), (60.0, 120.0));
    }

    #[test]
    fn fallback_guard_blocks_split_screen_blocked_windows() {
        let err = ensure_fallback_allowed_with_blocked_windows(None, &[999]).unwrap_err();
        assert!(matches!(err, AutomationError::PolicyDenied(_)));
        assert!(err
            .to_string()
            .contains("sensitive blocked app window is visible on screen"));
        assert!(ensure_fallback_allowed_with_blocked_windows(None, &[]).is_ok());
        assert!(ensure_fallback_allowed_with_blocked_windows(Some(101), &[999]).is_ok());
    }

    #[test]
    fn multi_display_bounds_resolution_handles_negative_secondary_screen() {
        let mk = |id, index, x, y, width, height, is_main| DisplayBounds {
            id,
            index,
            x,
            y,
            width,
            height,
            is_main,
        };
        let d = vec![
            mk(1, 1, 0.0, 0.0, 1512.0, 982.0, true),
            mk(2, 2, -1920.0, -100.0, 1920.0, 1080.0, false),
        ];
        assert_eq!(
            resolve_display_rect(&d, None).unwrap(),
            (0.0, 0.0, 1512.0, 982.0, None)
        );
        assert_eq!(
            resolve_display_rect(&d, Some(2)).unwrap(),
            (-1920.0, -100.0, 1920.0, 1080.0, Some(2))
        );
        assert!(matches!(
            resolve_display_rect(&d, Some(0)),
            Err(AutomationError::InvalidArgument(_))
        ));
        assert!(matches!(
            resolve_display_rect(&d, Some(3)),
            Err(AutomationError::InvalidArgument(_))
        ));
        assert_eq!(
            resolve_display_rect(&[], None).unwrap(),
            (0.0, 0.0, 1.0, 1.0, None)
        );
        assert_eq!(
            union_display_bounds(&d),
            Some((-1920.0, -100.0, 3432.0, 1082.0))
        );
        assert_eq!(
            resolve_display_rect_with_options(&d, None, true).unwrap(),
            (-1920.0, -100.0, 3432.0, 1082.0, None)
        );
        assert_eq!(
            resolve_display_rect_with_options(&d, Some(2), true).unwrap(),
            (-1920.0, -100.0, 1920.0, 1080.0, Some(2))
        );
        assert_eq!(
            resolve_display_rect_with_options(&d[..1], None, true).unwrap(),
            (0.0, 0.0, 1512.0, 982.0, None)
        );
        assert_eq!(union_display_bounds(&[]), None);

        let shot = ScreenshotOutput {
            mime_type: "image/jpeg".into(),
            width: Some(1920),
            height: Some(1080),
            logical_width: Some(1920.0),
            logical_height: Some(1080.0),
            scale_x: Some(1.0),
            scale_y: Some(1.0),
            origin_x: Some(-1920.0),
            origin_y: Some(-100.0),
            display_index: Some(2),
            ..Default::default()
        };
        assert_eq!(
            ScreenshotFrame::from_output(&shot)
                .unwrap()
                .map_image_point(100.0, 200.0),
            (-1820.0, 100.0)
        );
    }

    #[test]
    fn compute_redaction_rects_covers_overlap_retina_negative_origin_and_offscreen() {
        // 1x scale: full overlap, partial top-left & bottom-right overlap, off-screen, zero-size.
        let wins = vec![
            mk_win(1, 10.0, 20.0, 100.0, 50.0),
            mk_win(2, -50.0, -20.0, 150.0, 120.0),
            mk_win(3, 950.0, 750.0, 200.0, 100.0),
            mk_win(4, 1200.0, 0.0, 100.0, 100.0),
            mk_win(5, -300.0, 10.0, 100.0, 100.0),
            mk_win(6, 50.0, 50.0, 0.0, 40.0),
        ];
        assert_eq!(
            compute_redaction_rects(0.0, 0.0, 1.0, 1.0, 1000, 800, &wins),
            vec![
                (10.0, 730.0, 100.0, 50.0),
                (0.0, 700.0, 100.0, 100.0),
                (950.0, 0.0, 50.0, 50.0),
            ]
        );

        // Full-image cover clamps cleanly to the entire bitmap.
        let cover = vec![mk_win(7, -100.0, -100.0, 2000.0, 2000.0)];
        assert_eq!(
            compute_redaction_rects(0.0, 0.0, 1.0, 1.0, 1000, 800, &cover),
            vec![(0.0, 0.0, 1000.0, 800.0)]
        );

        // Retina 2x scale.
        assert_eq!(
            compute_redaction_rects(0.0, 0.0, 2.0, 2.0, 2000, 1600, &wins[..1]),
            vec![(20.0, 1460.0, 200.0, 100.0)]
        );

        // Negative display origin.
        let neg_win = vec![mk_win(8, -1820.0, 0.0, 300.0, 200.0)];
        assert_eq!(
            compute_redaction_rects(-1920.0, -100.0, 1.0, 1.0, 1920, 1080, &neg_win),
            vec![(100.0, 780.0, 300.0, 200.0)]
        );

        // Invalid dimensions or scale yield empty result.
        assert!(compute_redaction_rects(0.0, 0.0, 0.0, 1.0, 1000, 800, &wins).is_empty());
        assert!(compute_redaction_rects(0.0, 0.0, 1.0, 1.0, 0, 800, &wins).is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn main_display_bounds_and_active_displays_return_positive_dimensions() {
        let (_, _, w, h) = main_display_bounds();
        assert!(w > 0.0 && h > 0.0);
        let displays = active_displays();
        assert!(!displays.is_empty());
        assert_eq!(displays[0].index, 1);
        assert!(displays.iter().all(|d| d.width > 0.0 && d.height > 0.0));
        assert!(displays.iter().any(|d| d.is_main));
    }

    #[test]
    fn screenshot_format_parsing_and_app_primary_window_resolution() {
        assert_eq!(
            ScreenshotFormat::parse(None).unwrap(),
            ScreenshotFormat::Jpeg
        );
        assert_eq!(
            ScreenshotFormat::parse(Some("  ")).unwrap(),
            ScreenshotFormat::Jpeg
        );
        assert_eq!(
            ScreenshotFormat::parse(Some("jpg")).unwrap(),
            ScreenshotFormat::Jpeg
        );
        assert_eq!(
            ScreenshotFormat::parse(Some("image/jpeg")).unwrap(),
            ScreenshotFormat::Jpeg
        );
        assert_eq!(
            ScreenshotFormat::parse(Some("PNG")).unwrap(),
            ScreenshotFormat::Png
        );
        assert_eq!(
            ScreenshotFormat::parse(Some("image/png")).unwrap(),
            ScreenshotFormat::Png
        );
        assert!(ScreenshotFormat::parse(Some("webp")).is_err());
        assert_eq!(ScreenshotFormat::Jpeg.mime_type(), "image/jpeg");
        assert_eq!(ScreenshotFormat::Png.mime_type(), "image/png");

        let windows = vec![
            WindowSummary {
                id: 1,
                app: "Microsoft Edge".into(),
                bundle_id: Some("com.microsoft.edgemac".into()),
                pid: 10,
                title: "Helper".into(),
                x: 0.0,
                y: 0.0,
                width: 10.0,
                height: 10.0,
            },
            WindowSummary {
                id: 2,
                app: "Microsoft Edge Helper".into(),
                bundle_id: Some("com.microsoft.edgemac.helper".into()),
                pid: 11,
                title: "Overlay".into(),
                x: 0.0,
                y: 0.0,
                width: 800.0,
                height: 600.0,
            },
            WindowSummary {
                id: 3,
                app: "Microsoft Edge".into(),
                bundle_id: Some("com.microsoft.edgemac".into()),
                pid: 10,
                title: "Main Window".into(),
                x: 20.0,
                y: 30.0,
                width: 1200.0,
                height: 900.0,
            },
        ];

        // Prefers exact app name + substantial window over tiny exact match and substring match.
        assert_eq!(
            resolve_app_primary_window(&windows, Some("Microsoft Edge"), None).map(|w| w.id),
            Some(3)
        );
        // Substring match resolves cleanly when exact match does not exist.
        assert_eq!(
            resolve_app_primary_window(&windows, Some("edge"), None).map(|w| w.id),
            Some(2)
        );
        // Bundle ID exact match resolves substantial window.
        assert_eq!(
            resolve_app_primary_window(&windows, None, Some("com.microsoft.edgemac")).map(|w| w.id),
            Some(3)
        );
        // Tiny-only exact match and tiny-only substring match still resolve when no substantial window exists.
        assert_eq!(
            resolve_app_primary_window(&windows[..1], Some("Microsoft Edge"), None).map(|w| w.id),
            Some(1)
        );
        assert_eq!(
            resolve_app_primary_window(&windows[..1], Some("edge"), None).map(|w| w.id),
            Some(1)
        );
        assert!(resolve_app_primary_window(&windows, Some("NonExistent"), None).is_none());
        assert!(resolve_app_primary_window(&windows, None, None).is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn redact_blocked_windows_image_supports_jpeg_and_png_and_rejects_invalid_bytes() {
        assert!(
            redact_blocked_windows_image(&[], &[(0.0, 0.0, 4.0, 4.0)], ScreenshotFormat::Jpeg)
                .is_none()
        );
        assert!(redact_blocked_windows_image(
            b"not-an-image",
            &[(0.0, 0.0, 4.0, 4.0)],
            ScreenshotFormat::Jpeg
        )
        .is_none());
        let (sample_jpeg, sample_png) = unsafe {
            let ctx = create_rgba_bitmap_ctx(16, 16).expect("ctx");
            CGContextSetRGBFillColor(ctx, 1.0, 1.0, 1.0, 1.0);
            CGContextFillRect(ctx, CGRect::new(0.0, 0.0, 16.0, 16.0));
            let img = CGBitmapContextCreateImage(ctx);
            CGContextRelease(ctx);
            let jpeg = encode_cgimage(img, 0, ScreenshotFormat::Jpeg).expect("encode jpeg");
            let png = encode_cgimage(img, 0, ScreenshotFormat::Png).expect("encode png");
            CGImageRelease(img);
            (jpeg, png)
        };
        assert!(sample_png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(read_image_dimensions(&sample_png), Some((16, 16)));
        assert_eq!(
            redact_blocked_windows_image(&sample_jpeg, &[], ScreenshotFormat::Jpeg).as_deref(),
            Some(sample_jpeg.as_slice())
        );
        let redacted = redact_blocked_windows_image(
            &sample_jpeg,
            &[(0.0, 0.0, 8.0, 8.0)],
            ScreenshotFormat::Jpeg,
        )
        .expect("redacted jpeg");
        assert_eq!(read_image_dimensions(&redacted), Some((16, 16)));
        assert_ne!(redacted, sample_jpeg);

        let redacted_png = redact_blocked_windows_image(
            &sample_png,
            &[(0.0, 0.0, 8.0, 8.0)],
            ScreenshotFormat::Png,
        )
        .expect("redacted png");
        assert!(redacted_png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(read_image_dimensions(&redacted_png), Some((16, 16)));
        assert_ne!(redacted_png, sample_png);

        assert_eq!(
            downscale_image_with_sips(sample_jpeg.clone(), 0, ScreenshotFormat::Jpeg),
            sample_jpeg
        );
        assert_eq!(
            downscale_image_with_sips(sample_jpeg.clone(), 32, ScreenshotFormat::Jpeg),
            sample_jpeg
        );
        let resized_jpg = downscale_image_with_sips(sample_jpeg, 8, ScreenshotFormat::Jpeg);
        assert_eq!(read_image_dimensions(&resized_jpg), Some((8, 8)));
        let resized_png = downscale_image_with_sips(sample_png, 8, ScreenshotFormat::Png);
        assert!(resized_png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(read_image_dimensions(&resized_png), Some((8, 8)));
    }
}
