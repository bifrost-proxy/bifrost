use std::collections::HashSet;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{AutomationError, Result};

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimized: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_private_browser: Option<bool>,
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScreenshotOutput {
    pub mime_type: String,
    pub data_base64: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewport_width: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewport_height: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll_x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll_y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_width: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_height: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale_x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale_y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_pixel_ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<CaptureRegion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip: Option<CaptureRegion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinate_space: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redacted_window_count: Option<usize>,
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
        // map_image_point returns input coordinates. Browser input always
        // uses the viewport, including when the PNG spans the document.
        let (dx, dy) = if shot.coordinate_space.as_deref() == Some("css_document") {
            (shot.scroll_x?, shot.scroll_y?)
        } else {
            (0.0, 0.0)
        };
        Some(Self {
            origin_x: shot.origin_x.unwrap_or(0.0) - dx,
            origin_y: shot.origin_y.unwrap_or(0.0) - dy,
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

/// Logical screen rectangle used to crop a captured screenshot.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CaptureRegion {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl CaptureRegion {
    pub fn validate(self) -> crate::config::Result<Self> {
        if !self.x.is_finite()
            || !self.y.is_finite()
            || !self.width.is_finite()
            || !self.height.is_finite()
            || self.width <= 0.0
            || self.height <= 0.0
        {
            return Err(crate::config::AutomationError::InvalidArgument(
                "screenshot 'region' requires finite x, y and positive width, height".to_string(),
            ));
        }
        Ok(self)
    }

    pub fn parse_csv(raw: &str) -> crate::config::Result<Self> {
        let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
        if parts.len() != 4 {
            return Err(crate::config::AutomationError::InvalidArgument(format!(
                "invalid screenshot region '{raw}' (expected 'x,y,width,height')"
            )));
        }
        let parse_num = |s: &str| {
            s.parse::<f64>().map_err(|_| {
                crate::config::AutomationError::InvalidArgument(format!(
                    "invalid number '{s}' in screenshot region '{raw}'"
                ))
            })
        };
        Self {
            x: parse_num(parts[0])?,
            y: parse_num(parts[1])?,
            width: parse_num(parts[2])?,
            height: parse_num(parts[3])?,
        }
        .validate()
    }
}

/// Parses optional `region` (or `crop` alias) from screenshot JSON arguments.
pub fn parse_capture_region(args: &Value) -> crate::config::Result<Option<CaptureRegion>> {
    parse_region_value(args.get("region").or_else(|| args.get("crop")))
}

pub(crate) fn parse_region_value(raw: Option<&Value>) -> Result<Option<CaptureRegion>> {
    let raw = match raw {
        None | Some(Value::Null) => return Ok(None),
        Some(v) => v,
    };
    if let Some(s) = raw.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        return Ok(Some(CaptureRegion::parse_csv(trimmed)?));
    }
    if let Some(obj) = raw.as_object() {
        let get = |k: &str| {
            obj.get(k).and_then(Value::as_f64).ok_or_else(|| {
                crate::config::AutomationError::InvalidArgument(format!(
                    "screenshot 'region.{k}' must be a finite number"
                ))
            })
        };
        return Ok(Some(
            CaptureRegion {
                x: get("x")?,
                y: get("y")?,
                width: get("width")?,
                height: get("height")?,
            }
            .validate()?,
        ));
    }
    Err(crate::config::AutomationError::InvalidArgument(
        "screenshot 'region' must be an object {x, y, width, height} or 'x,y,width,height' string"
            .to_string(),
    ))
}

/// Pixel crop rectangle plus resulting logical origin and size after clamping to captured image.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ComputedCropRect {
    pub px: u32,
    pub py: u32,
    pub pw: u32,
    pub ph: u32,
    pub origin_x: f64,
    pub origin_y: f64,
    pub logical_width: f64,
    pub logical_height: f64,
}

/// Maps a logical `CaptureRegion` into clamped pixel coordinates for `shot`.
pub fn compute_crop_pixel_rect(
    shot: &ScreenshotOutput,
    region: CaptureRegion,
) -> crate::config::Result<ComputedCropRect> {
    let region = region.validate()?;
    let (img_w, img_h) = match (shot.width, shot.height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => (w, h),
        _ => {
            return Err(crate::config::AutomationError::ComputerUse(
                "cannot crop screenshot without known pixel dimensions".to_string(),
            ));
        }
    };
    let origin_x = shot.origin_x.unwrap_or(0.0);
    let origin_y = shot.origin_y.unwrap_or(0.0);
    let scale_x = shot
        .scale_x
        .filter(|s| s.is_finite() && *s > 0.0)
        .or_else(|| {
            shot.logical_width
                .filter(|w| w.is_finite() && *w > 0.0)
                .map(|w| img_w as f64 / w)
        })
        .unwrap_or(1.0);
    let scale_y = shot
        .scale_y
        .filter(|s| s.is_finite() && *s > 0.0)
        .or_else(|| {
            shot.logical_height
                .filter(|h| h.is_finite() && *h > 0.0)
                .map(|h| img_h as f64 / h)
        })
        .unwrap_or(1.0);

    let x0 = ((region.x - origin_x) * scale_x)
        .floor()
        .clamp(0.0, img_w as f64) as u32;
    let y0 = ((region.y - origin_y) * scale_y)
        .floor()
        .clamp(0.0, img_h as f64) as u32;
    let x1 = ((region.x + region.width - origin_x) * scale_x)
        .ceil()
        .clamp(0.0, img_w as f64) as u32;
    let y1 = ((region.y + region.height - origin_y) * scale_y)
        .ceil()
        .clamp(0.0, img_h as f64) as u32;

    if x1 <= x0 || y1 <= y0 {
        return Err(crate::config::AutomationError::InvalidArgument(format!(
            "screenshot region ({}, {}, {}x{}) does not intersect captured image bounds",
            region.x, region.y, region.width, region.height
        )));
    }
    let pw = x1 - x0;
    let ph = y1 - y0;
    Ok(ComputedCropRect {
        px: x0,
        py: y0,
        pw,
        ph,
        origin_x: origin_x + (x0 as f64 / scale_x),
        origin_y: origin_y + (y0 as f64 / scale_y),
        logical_width: pw as f64 / scale_x,
        logical_height: ph as f64 / scale_y,
    })
}

/// Computes effective max pixel width for a screenshot request.
/// Multi-display (`all_displays`) defaults to up to 3840px when no explicit override is given
/// so dual-1080p desktops retain legible 1:1 text instead of 0.5x downscaling.
pub fn effective_screenshot_max_width(
    requested_max_width: Option<u32>,
    cfg_max_width: u32,
    all_displays: bool,
) -> u32 {
    if let Some(req) = requested_max_width {
        return req.clamp(320, 7680);
    }
    if all_displays {
        cfg_max_width.saturating_mul(2).clamp(2560, 3840)
    } else {
        cfg_max_width
    }
}

#[cfg(test)]
mod region_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_valid_and_rejects_invalid_capture_regions() {
        assert_eq!(parse_capture_region(&json!({})).unwrap(), None);
        assert_eq!(
            parse_capture_region(&json!({ "region": "10,20,300,400" })).unwrap(),
            Some(CaptureRegion {
                x: 10.0,
                y: 20.0,
                width: 300.0,
                height: 400.0,
            })
        );
        assert_eq!(
            parse_capture_region(
                &json!({ "crop": { "x": -100, "y": 0, "width": 200, "height": 150 } })
            )
            .unwrap(),
            Some(CaptureRegion {
                x: -100.0,
                y: 0.0,
                width: 200.0,
                height: 150.0,
            })
        );
        assert_eq!(
            parse_capture_region(&json!({ "region": "   " })).unwrap(),
            None
        );
        assert!(parse_capture_region(&json!({ "region": "1,2,3" })).is_err());
        assert!(parse_capture_region(&json!({ "region": "abc,2,3,4" })).is_err());
        assert!(parse_capture_region(&json!({ "region": "1,2,0,10" })).is_err());
        assert!(parse_capture_region(&json!({ "region": { "x": 1 } })).is_err());
        assert!(parse_capture_region(&json!({ "region": 42 })).is_err());
    }

    #[test]
    fn computes_crop_pixel_rect_and_all_displays_max_width() {
        let shot = ScreenshotOutput {
            mime_type: "image/png".into(),
            data_base64: String::new(),
            width: Some(1920),
            height: Some(1080),
            window_id: None,
            app: None,
            display_index: Some(2),
            origin_x: Some(1920.0),
            origin_y: Some(0.0),
            logical_width: Some(1920.0),
            logical_height: Some(1080.0),
            scale_x: Some(1.0),
            scale_y: Some(1.0),
            capture_method: None,
            redacted_window_count: None,
            ..ScreenshotOutput::default()
        };
        let crop = compute_crop_pixel_rect(
            &shot,
            CaptureRegion {
                x: 2020.0,
                y: 100.0,
                width: 400.0,
                height: 300.0,
            },
        )
        .unwrap();
        assert_eq!((crop.px, crop.py, crop.pw, crop.ph), (100, 100, 400, 300));
        assert_eq!(crop.origin_x, 2020.0);
        assert_eq!(crop.origin_y, 100.0);
        assert_eq!(crop.logical_width, 400.0);
        assert_eq!(crop.logical_height, 300.0);

        // Non-intersecting region is rejected.
        assert!(compute_crop_pixel_rect(
            &shot,
            CaptureRegion {
                x: 0.0,
                y: 0.0,
                width: 100.0,
                height: 100.0,
            }
        )
        .is_err());

        let mut no_dim = shot.clone();
        no_dim.width = None;
        assert!(compute_crop_pixel_rect(
            &no_dim,
            CaptureRegion {
                x: 1920.0,
                y: 0.0,
                width: 100.0,
                height: 100.0
            }
        )
        .is_err());
        let mut no_scale = shot.clone();
        no_scale.scale_x = None;
        no_scale.scale_y = None;
        let derived = compute_crop_pixel_rect(
            &no_scale,
            CaptureRegion {
                x: 1920.0,
                y: 0.0,
                width: 200.0,
                height: 100.0,
            },
        )
        .unwrap();
        assert_eq!((derived.pw, derived.ph), (200, 100));

        assert_eq!(effective_screenshot_max_width(None, 1920, false), 1920);
        assert_eq!(effective_screenshot_max_width(None, 1920, true), 3840);
        assert_eq!(effective_screenshot_max_width(Some(1280), 1920, true), 1280);
    }
}
