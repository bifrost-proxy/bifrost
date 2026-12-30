use serde_json::{json, Value};

use crate::config::{AutomationError, Result};

use super::CachedBrowserScreenshot;

/// Normalizes structured locator objects (`target`, `from`, `to`) and polymorphic single/array
/// selection inputs (`values`/`labels`/`indices`) into canonical flat keys while keeping all
/// legacy flat parameters 100% compatible.
pub(crate) fn normalize_browser_args(op: &str, args: &Value) -> Value {
    let Some(obj) = args.as_object() else {
        return args.clone();
    };
    let has_target = obj.get("target").is_some_and(Value::is_object);
    let has_from_to = op == "drag"
        && (obj.get("from").is_some_and(Value::is_object)
            || obj.get("to").is_some_and(Value::is_object));
    let has_poly_select = op == "select_option"
        && (obj.get("values").is_some_and(Value::is_string)
            || obj.get("labels").is_some_and(Value::is_string)
            || obj.get("indices").is_some_and(Value::is_number)
            || obj.get("value").is_some_and(Value::is_array)
            || obj.get("label").is_some_and(Value::is_array)
            || obj.get("index").is_some_and(Value::is_array));
    if !has_target && !has_from_to && !has_poly_select {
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
        if !out.contains_key("selector") {
            if let Some(sel) = target_obj.get("selector") {
                out.insert("selector".to_string(), sel.clone());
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
        if !out.contains_key("screenshot_id") {
            if let Some(sid) = target_obj.get("screenshot_id") {
                out.insert("screenshot_id".to_string(), sid.clone());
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
                if !out.contains_key(&format!("{prefix}element_index")) {
                    if let Some(idx) = loc.get("element_index").or_else(|| loc.get("index")) {
                        out.insert(format!("{prefix}element_index"), idx.clone());
                    }
                }
                if !out.contains_key(&format!("{prefix}selector")) {
                    if let Some(sel) = loc.get("selector") {
                        out.insert(format!("{prefix}selector"), sel.clone());
                    }
                }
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
                if !out.contains_key("screenshot_id") {
                    if let Some(sid) = loc.get("screenshot_id") {
                        out.insert("screenshot_id".to_string(), sid.clone());
                    }
                }
                if !out.contains_key("snapshot_id") {
                    if let Some(sid) = loc.get("snapshot_id") {
                        out.insert("snapshot_id".to_string(), sid.clone());
                    }
                }
            }
        }
    }
    if op == "select_option" {
        for (singular, plural) in [
            ("value", "values"),
            ("label", "labels"),
            ("index", "indices"),
        ] {
            if out.get(singular).is_some_and(Value::is_array) {
                if let Some(arr) = out.remove(singular) {
                    if !out.contains_key(plural) {
                        out.insert(plural.to_string(), arr);
                    }
                }
            }
        }
        for key in ["values", "labels", "indices"] {
            if let Some(val) = out.get(key) {
                if val.is_string() || val.is_number() {
                    let wrapped = Value::Array(vec![val.clone()]);
                    out.insert(key.to_string(), wrapped);
                }
            }
        }
    }
    Value::Object(out)
}

/// Applies `coordinate_space` (`viewport` | `document` | `image`) to browser pointer operations.
/// Returns `Ok(true)` when `document` space needs live viewport scroll offsets inside the CDP session.
pub(crate) fn apply_cached_browser_coordinate_space(
    op: &str,
    args: &mut Value,
    cached_shots: &[CachedBrowserScreenshot],
) -> Result<bool> {
    if !matches!(op, "click" | "hover" | "drag" | "scroll") {
        return Ok(false);
    }
    let Some(raw_space) = args
        .get("coordinate_space")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(false);
    };
    let space = raw_space.to_ascii_lowercase();
    match space.as_str() {
        "viewport" | "css_viewport" => Ok(false),
        "document" | "css_document" => {
            let has_points = has_pointer_coords(op, args);
            Ok(has_points)
        }
        "image" => {
            if !has_pointer_coords(op, args) {
                return Ok(false);
            }
            let req_sid = args
                .get("screenshot_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let shot = match req_sid {
                Some(sid) => cached_shots
                    .iter()
                    .rev()
                    .find(|s| s.screenshot_id == sid)
                    .ok_or_else(|| {
                        AutomationError::InvalidArgument(format!(
                            "screenshot_id '{sid}' not found in recent tab screenshots; capture a fresh screenshot first"
                        ))
                    })?,
                None => cached_shots.last().ok_or_else(|| {
                    AutomationError::InvalidArgument(
                        "coordinate_space 'image' requires a prior browser screenshot for this tab"
                            .to_string(),
                    )
                })?,
            };
            if let Some(obj) = args.as_object_mut() {
                if op == "drag" {
                    if let (Some(fx), Some(fy)) = (
                        obj.get("from_x").and_then(Value::as_f64),
                        obj.get("from_y").and_then(Value::as_f64),
                    ) {
                        let (mx, my) = shot.map_image_to_css(fx, fy);
                        obj.insert("from_x".to_string(), json!(mx));
                        obj.insert("from_y".to_string(), json!(my));
                    }
                    if let (Some(tx), Some(ty)) = (
                        obj.get("to_x").and_then(Value::as_f64),
                        obj.get("to_y").and_then(Value::as_f64),
                    ) {
                        let (mx, my) = shot.map_image_to_css(tx, ty);
                        obj.insert("to_x".to_string(), json!(mx));
                        obj.insert("to_y".to_string(), json!(my));
                    }
                } else if let (Some(x), Some(y)) = (
                    obj.get("x").and_then(Value::as_f64),
                    obj.get("y").and_then(Value::as_f64),
                ) {
                    let (mx, my) = shot.map_image_to_css(x, y);
                    obj.insert("x".to_string(), json!(mx));
                    obj.insert("y".to_string(), json!(my));
                }
            }
            Ok(shot.is_document_space)
        }
        other => Err(AutomationError::InvalidArgument(format!(
            "invalid browser coordinate_space '{other}' (expected 'viewport', 'document', or 'image')"
        ))),
    }
}

fn has_pointer_coords(op: &str, args: &Value) -> bool {
    if op == "drag" {
        (args.get("from_x").and_then(Value::as_f64).is_some()
            && args.get("from_y").and_then(Value::as_f64).is_some())
            || (args.get("to_x").and_then(Value::as_f64).is_some()
                && args.get("to_y").and_then(Value::as_f64).is_some())
    } else {
        args.get("x").and_then(Value::as_f64).is_some()
            && args.get("y").and_then(Value::as_f64).is_some()
    }
}

pub(crate) fn apply_document_scroll_offset(
    op: &str,
    args: &mut Value,
    scroll_x: f64,
    scroll_y: f64,
) {
    let Some(obj) = args.as_object_mut() else {
        return;
    };
    if op == "drag" {
        if let (Some(fx), Some(fy)) = (
            obj.get("from_x").and_then(Value::as_f64),
            obj.get("from_y").and_then(Value::as_f64),
        ) {
            obj.insert("from_x".to_string(), json!(fx - scroll_x));
            obj.insert("from_y".to_string(), json!(fy - scroll_y));
        }
        if let (Some(tx), Some(ty)) = (
            obj.get("to_x").and_then(Value::as_f64),
            obj.get("to_y").and_then(Value::as_f64),
        ) {
            obj.insert("to_x".to_string(), json!(tx - scroll_x));
            obj.insert("to_y".to_string(), json!(ty - scroll_y));
        }
    } else if let (Some(x), Some(y)) = (
        obj.get("x").and_then(Value::as_f64),
        obj.get("y").and_then(Value::as_f64),
    ) {
        obj.insert("x".to_string(), json!(x - scroll_x));
        obj.insert("y".to_string(), json!(y - scroll_y));
    }
}

pub(crate) fn is_crash_recovery_operation(op: &str, args: &Value) -> bool {
    match op {
        "reload" | "navigate" => true,
        "cdp" => matches!(
            args.get("method").and_then(Value::as_str),
            Some("Page.reload" | "Page.navigate")
        ),
        _ => false,
    }
}
