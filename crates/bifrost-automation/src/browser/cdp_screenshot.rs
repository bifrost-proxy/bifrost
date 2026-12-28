use serde_json::{json, Value};

use crate::browser::cdp::{decode_png_dimensions_base64, CdpSession};
use crate::computer::{CaptureRegion, ScreenshotOutput};
use crate::config::{AutomationError, Result};

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct BrowserViewportMetrics {
    pub width: f64,
    pub height: f64,
    pub dpr: f64,
    pub scroll_x: f64,
    pub scroll_y: f64,
    pub doc_width: Option<f64>,
    pub doc_height: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct BrowserScreenshotOptions {
    pub full_page: bool,
    pub max_width: Option<u32>,
    pub region: Option<CaptureRegion>,
    pub clip_scale: Option<f64>,
}

fn parse_region_value(raw: &Value) -> Result<Option<CaptureRegion>> {
    if raw.is_null() {
        return Ok(None);
    }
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
                AutomationError::InvalidArgument(format!(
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
    Err(AutomationError::InvalidArgument(
        "screenshot 'region'/'clip' must be an object {x, y, width, height} or 'x,y,width,height' string"
            .to_string(),
    ))
}

pub(crate) fn parse_browser_screenshot_options(args: &Value) -> Result<BrowserScreenshotOptions> {
    let full_page = args
        .get("full_page")
        .or_else(|| args.get("fullPage"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let region_raw = args
        .get("region")
        .or_else(|| args.get("clip"))
        .or_else(|| args.get("crop"));
    let region = match region_raw {
        Some(raw) => parse_region_value(raw)?,
        None => None,
    };

    let clip_scale = match args
        .get("clip")
        .and_then(Value::as_object)
        .and_then(|o| o.get("scale"))
    {
        None | Some(Value::Null) => None,
        Some(v) => {
            let s = v
                .as_f64()
                .filter(|s| s.is_finite() && *s > 0.0)
                .ok_or_else(|| {
                    AutomationError::InvalidArgument(
                        "screenshot 'clip.scale' must be a positive finite number".to_string(),
                    )
                })?;
            Some(s)
        }
    };

    let max_width = match args.get("max_width").or_else(|| args.get("maxWidth")) {
        None | Some(Value::Null) => None,
        Some(v) => {
            let raw = v.as_u64().ok_or_else(|| {
                AutomationError::InvalidArgument(
                    "screenshot 'max_width' must be a non-negative integer".to_string(),
                )
            })?;
            if raw == 0 {
                None
            } else {
                Some((raw.min(u32::MAX as u64) as u32).clamp(320, 7680))
            }
        }
    };

    Ok(BrowserScreenshotOptions {
        full_page,
        max_width,
        region,
        clip_scale,
    })
}

pub(crate) fn build_capture_screenshot_params(
    opts: &BrowserScreenshotOptions,
    viewport: Option<BrowserViewportMetrics>,
) -> (Value, f64, Option<(f64, f64)>) {
    let dpr = viewport.map(|v| v.dpr).unwrap_or(1.0);
    let scroll_x = viewport.map(|v| v.scroll_x).unwrap_or(0.0);
    let scroll_y = viewport.map(|v| v.scroll_y).unwrap_or(0.0);

    if let Some(reg) = opts.region {
        let clip_x = if opts.full_page {
            reg.x
        } else {
            scroll_x + reg.x
        };
        let clip_y = if opts.full_page {
            reg.y
        } else {
            scroll_y + reg.y
        };
        let scale = if let Some(mw) = opts.max_width {
            let raw_w = reg.width * dpr;
            if raw_w > mw as f64 {
                (mw as f64) / raw_w
            } else {
                1.0
            }
        } else {
            opts.clip_scale.unwrap_or(1.0)
        };
        let mut params = json!({
            "format": "png",
            "clip": {
                "x": clip_x,
                "y": clip_y,
                "width": reg.width,
                "height": reg.height,
                "scale": scale,
            }
        });
        let extends_beyond = opts.full_page
            || viewport.is_some_and(|v| {
                reg.x < 0.0
                    || reg.y < 0.0
                    || reg.x + reg.width > v.width
                    || reg.y + reg.height > v.height
            });
        if extends_beyond {
            params["captureBeyondViewport"] = json!(true);
        }
        return (params, scale, None);
    }

    if let (Some(mw), Some(v)) = (opts.max_width, viewport) {
        if !opts.full_page {
            let raw_w = v.width * v.dpr;
            if raw_w > mw as f64 {
                let scale = (mw as f64) / raw_w;
                let params = json!({
                    "format": "png",
                    "clip": {
                        "x": v.scroll_x,
                        "y": v.scroll_y,
                        "width": v.width,
                        "height": v.height,
                        "scale": scale,
                    }
                });
                return (params, scale, None);
            }
        } else {
            let doc_w = v.doc_width.unwrap_or(v.width);
            let doc_h = v.doc_height.unwrap_or(v.height);
            let raw_w = doc_w * v.dpr;
            if raw_w > mw as f64 {
                let scale = (mw as f64) / raw_w;
                let params = json!({
                    "format": "png",
                    "captureBeyondViewport": true,
                    "clip": {
                        "x": 0.0,
                        "y": 0.0,
                        "width": doc_w,
                        "height": doc_h,
                        "scale": scale,
                    }
                });
                return (params, scale, Some((doc_w, doc_h)));
            }
        }
    }

    let params = if opts.full_page {
        json!({ "format": "png", "captureBeyondViewport": true })
    } else {
        json!({ "format": "png" })
    };
    (params, 1.0, None)
}

pub(crate) fn build_browser_screenshot_output(
    data: &str,
    dims: Option<(u32, u32)>,
    viewport: Option<BrowserViewportMetrics>,
    opts: &BrowserScreenshotOptions,
    applied_scale: f64,
    full_page_doc_dims: Option<(f64, f64)>,
) -> ScreenshotOutput {
    let width = dims.map(|(w, _)| w);
    let height = dims.map(|(_, h)| h);
    let viewport_width = viewport.map(|v| v.width);
    let viewport_height = viewport.map(|v| v.height);
    let dpr = viewport.map(|v| v.dpr);

    let (origin_x, origin_y, logical_width, logical_height, scale_x, scale_y) =
        if let Some(reg) = opts.region {
            let sx = width
                .map(|pw| pw as f64 / reg.width)
                .or_else(|| dpr.map(|d| d * applied_scale));
            let sy = height
                .map(|ph| ph as f64 / reg.height)
                .or_else(|| dpr.map(|d| d * applied_scale));
            (
                Some(reg.x),
                Some(reg.y),
                Some(reg.width),
                Some(reg.height),
                sx,
                sy,
            )
        } else if !opts.full_page {
            match (viewport, width, height) {
                (Some(v), Some(pw), Some(ph)) => (
                    Some(0.0),
                    Some(0.0),
                    Some(v.width),
                    Some(v.height),
                    Some(pw as f64 / v.width),
                    Some(ph as f64 / v.height),
                ),
                (Some(v), _, _) => (
                    Some(0.0),
                    Some(0.0),
                    Some(v.width),
                    Some(v.height),
                    Some(v.dpr * applied_scale),
                    Some(v.dpr * applied_scale),
                ),
                _ => (Some(0.0), Some(0.0), None, None, None, None),
            }
        } else if let Some((doc_w, doc_h)) = full_page_doc_dims {
            let sx = width
                .map(|pw| pw as f64 / doc_w)
                .or_else(|| dpr.map(|d| d * applied_scale));
            let sy = height
                .map(|ph| ph as f64 / doc_h)
                .or_else(|| dpr.map(|d| d * applied_scale));
            (Some(0.0), Some(0.0), Some(doc_w), Some(doc_h), sx, sy)
        } else {
            match (viewport, width, height) {
                (Some(v), Some(pw), Some(ph)) => {
                    let eff = v.dpr * applied_scale;
                    (
                        Some(0.0),
                        Some(0.0),
                        Some(pw as f64 / eff),
                        Some(ph as f64 / eff),
                        Some(eff),
                        Some(eff),
                    )
                }
                (Some(v), _, _) => (
                    Some(0.0),
                    Some(0.0),
                    Some(v.doc_width.unwrap_or(v.width)),
                    Some(v.doc_height.unwrap_or(v.height)),
                    Some(v.dpr * applied_scale),
                    Some(v.dpr * applied_scale),
                ),
                _ => (Some(0.0), Some(0.0), None, None, None, None),
            }
        };

    ScreenshotOutput {
        mime_type: "image/png".to_string(),
        data_base64: data.to_string(),
        width,
        height,
        image_width: width,
        image_height: height,
        viewport_width,
        viewport_height,
        logical_width,
        logical_height,
        scale_x,
        scale_y,
        device_pixel_ratio: dpr,
        origin_x,
        origin_y,
        region: opts.region,
        clip: opts.region,
        max_width: opts.max_width,
        coordinate_space: Some("css_viewport".to_string()),
        ..Default::default()
    }
}

impl CdpSession {
    pub(crate) async fn capture_screenshot_with_options(
        &mut self,
        opts: &BrowserScreenshotOptions,
    ) -> Result<ScreenshotOutput> {
        let viewport = self.read_viewport_metrics_full().await;
        let (params, applied_scale, full_page_doc_dims) =
            build_capture_screenshot_params(opts, viewport);
        let res = self.send_command("Page.captureScreenshot", params).await?;
        let data = res
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| AutomationError::BrowserCdp("missing screenshot data".to_string()))?;
        let dims = decode_png_dimensions_base64(data);
        Ok(build_browser_screenshot_output(
            data,
            dims,
            viewport,
            opts,
            applied_scale,
            full_page_doc_dims,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_screenshot_options_for_region_clip_and_max_width() {
        let defaults = parse_browser_screenshot_options(&json!({})).unwrap();
        assert!(!defaults.full_page);
        assert_eq!(defaults.max_width, None);
        assert_eq!(defaults.region, None);

        let csv = parse_browser_screenshot_options(&json!({
            "region": "100,200,320,240",
            "max_width": 1920
        }))
        .unwrap();
        assert_eq!(csv.max_width, Some(1920));
        assert_eq!(
            csv.region,
            Some(CaptureRegion {
                x: 100.0,
                y: 200.0,
                width: 320.0,
                height: 240.0
            })
        );

        let clip = parse_browser_screenshot_options(&json!({
            "fullPage": true,
            "clip": { "x": 10, "y": 20, "width": 400, "height": 300, "scale": 0.5 },
            "maxWidth": 0
        }))
        .unwrap();
        assert!(clip.full_page);
        assert_eq!(clip.max_width, None);
        assert_eq!(clip.clip_scale, Some(0.5));
        assert_eq!(clip.region.unwrap().width, 400.0);

        assert!(parse_browser_screenshot_options(&json!({ "max_width": -5 })).is_err());
        assert!(parse_browser_screenshot_options(&json!({ "region": "1,2,0,10" })).is_err());
        assert!(parse_browser_screenshot_options(
            &json!({ "clip": { "x": 0, "y": 0, "width": 10, "height": 10, "scale": 0 } })
        )
        .is_err());
    }

    #[test]
    fn builds_accurate_scaling_and_cropping_metadata() {
        let vp = BrowserViewportMetrics {
            width: 1440.0,
            height: 900.0,
            dpr: 2.0,
            scroll_x: 0.0,
            scroll_y: 120.0,
            doc_width: Some(1440.0),
            doc_height: Some(3600.0),
        };

        // 1. Coarse max_width=1920 downscale on 2x Retina viewport (2880 -> 1920)
        let opts_coarse = BrowserScreenshotOptions {
            full_page: false,
            max_width: Some(1920),
            region: None,
            clip_scale: None,
        };
        let (params, scale, doc_dims) = build_capture_screenshot_params(&opts_coarse, Some(vp));
        assert!((scale - (1920.0 / 2880.0)).abs() < 1e-6);
        assert_eq!(params["clip"]["x"], 0.0);
        assert_eq!(params["clip"]["y"], 120.0);
        assert_eq!(params["clip"]["width"], 1440.0);
        let out = build_browser_screenshot_output(
            "AAAA",
            Some((1920, 1200)),
            Some(vp),
            &opts_coarse,
            scale,
            doc_dims,
        );
        assert_eq!(out.width, Some(1920));
        assert_eq!(out.height, Some(1200));
        assert_eq!(out.image_width, Some(1920));
        assert_eq!(out.image_height, Some(1200));
        assert_eq!(out.viewport_width, Some(1440.0));
        assert_eq!(out.viewport_height, Some(900.0));
        assert_eq!(out.logical_width, Some(1440.0));
        assert_eq!(out.logical_height, Some(900.0));
        assert_eq!(out.origin_x, Some(0.0));
        assert_eq!(out.origin_y, Some(0.0));
        assert!((out.scale_x.unwrap() - (1920.0 / 1440.0)).abs() < 1e-6);
        assert!((out.scale_y.unwrap() - (1200.0 / 900.0)).abs() < 1e-6);
        assert_eq!(out.max_width, Some(1920));
        assert_eq!(out.region, None);

        // 2. Stage-2 1:1 native crop around a micro-target
        let reg = CaptureRegion {
            x: 500.0,
            y: 300.0,
            width: 320.0,
            height: 200.0,
        };
        let opts_crop = BrowserScreenshotOptions {
            full_page: false,
            max_width: None,
            region: Some(reg),
            clip_scale: None,
        };
        let (cparams, cscale, cdoc) = build_capture_screenshot_params(&opts_crop, Some(vp));
        assert_eq!(cscale, 1.0);
        assert_eq!(cparams["clip"]["x"], 500.0);
        assert_eq!(cparams["clip"]["y"], 420.0); // scroll_y(120) + reg.y(300)
        let cout = build_browser_screenshot_output(
            "AAAA",
            Some((640, 400)),
            Some(vp),
            &opts_crop,
            cscale,
            cdoc,
        );
        assert_eq!(cout.image_width, Some(640));
        assert_eq!(cout.image_height, Some(400));
        assert_eq!(cout.viewport_width, Some(1440.0));
        assert_eq!(cout.viewport_height, Some(900.0));
        assert_eq!(cout.origin_x, Some(500.0));
        assert_eq!(cout.origin_y, Some(300.0));
        assert_eq!(cout.logical_width, Some(320.0));
        assert_eq!(cout.logical_height, Some(200.0));
        assert_eq!(cout.scale_x, Some(2.0));
        assert_eq!(cout.scale_y, Some(2.0));
        assert_eq!(cout.region, Some(reg));
        assert_eq!(cout.clip, Some(reg));
    }

    #[test]
    fn covers_region_edge_cases_beyond_viewport_and_missing_png_dims() {
        // Null/empty/invalid region values
        assert_eq!(
            parse_browser_screenshot_options(&json!({ "region": null }))
                .unwrap()
                .region,
            None
        );
        assert_eq!(
            parse_browser_screenshot_options(&json!({ "region": "  " }))
                .unwrap()
                .region,
            None
        );
        assert!(parse_browser_screenshot_options(&json!({ "region": { "x": 1 } })).is_err());
        assert!(parse_browser_screenshot_options(&json!({ "region": 123 })).is_err());

        let vp = BrowserViewportMetrics {
            width: 1000.0,
            height: 800.0,
            dpr: 2.0,
            scroll_x: 10.0,
            scroll_y: 20.0,
            doc_width: Some(1200.0),
            doc_height: Some(2400.0),
        };

        // Region with full_page + max_width downscaling + beyond viewport
        let opts_reg_scaled = BrowserScreenshotOptions {
            full_page: true,
            max_width: Some(600),
            region: Some(CaptureRegion {
                x: 50.0,
                y: 100.0,
                width: 500.0,
                height: 400.0,
            }),
            clip_scale: None,
        };
        let (p1, s1, d1) = build_capture_screenshot_params(&opts_reg_scaled, Some(vp));
        assert_eq!(p1["clip"]["x"], 50.0);
        assert_eq!(p1["clip"]["y"], 100.0);
        assert!((s1 - 0.6).abs() < 1e-6);
        assert_eq!(p1["captureBeyondViewport"], true);
        // When PNG dims are missing, scale falls back to dpr * applied_scale
        let out_no_dims =
            build_browser_screenshot_output("bad", None, Some(vp), &opts_reg_scaled, s1, d1);
        assert!((out_no_dims.scale_x.unwrap() - 1.2).abs() < 1e-6);

        // Region with explicit clip_scale and extending beyond viewport (!full_page)
        let opts_clip_scale = BrowserScreenshotOptions {
            full_page: false,
            max_width: None,
            region: Some(CaptureRegion {
                x: 800.0,
                y: 100.0,
                width: 400.0,
                height: 200.0,
            }),
            clip_scale: Some(0.5),
        };
        let (p2, s2, _) = build_capture_screenshot_params(&opts_clip_scale, Some(vp));
        assert_eq!(s2, 0.5);
        assert_eq!(p2["captureBeyondViewport"], true);

        // Viewport and full_page without PNG dims or without viewport metrics
        let opts_vp = BrowserScreenshotOptions::default();
        let vp_no_dims =
            build_browser_screenshot_output("bad", None, Some(vp), &opts_vp, 1.0, None);
        assert_eq!(vp_no_dims.scale_x, Some(2.0));
        let vp_none = build_browser_screenshot_output("bad", None, None, &opts_vp, 1.0, None);
        assert_eq!(vp_none.scale_x, None);

        let opts_fp = BrowserScreenshotOptions {
            full_page: true,
            ..Default::default()
        };
        let fp_no_dims =
            build_browser_screenshot_output("bad", None, Some(vp), &opts_fp, 1.0, None);
        assert_eq!(fp_no_dims.logical_width, Some(1200.0));
        assert_eq!(fp_no_dims.logical_height, Some(2400.0));
        let fp_none = build_browser_screenshot_output("bad", None, None, &opts_fp, 1.0, None);
        assert_eq!(fp_none.logical_width, None);
    }
}
