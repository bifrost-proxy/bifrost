use base64::Engine as _;
use serde_json::{json, Value};

pub const MAX_MCP_TEXT_BYTES: usize = 32_768;
/// Total inline base64 image payload budget per MCP tool response (2 MiB).
pub const MAX_MCP_INLINE_IMAGE_BYTES: usize = 2 * 1024 * 1024;
const MIN_PER_IMAGE_BUDGET_BYTES: usize = 64 * 1024;

/// Truncates oversized MCP text blocks to at most `MAX_MCP_TEXT_BYTES` while ALWAYS
/// returning a strictly valid JSON object (`truncated: true`, `original_bytes`, `preview`,
/// `tail_preview`, `hint`) so strict JSON-parsing MCP clients never fail on cut mid-token output.
pub(crate) fn truncate_mcp_text_block(text: String) -> String {
    if text.len() <= MAX_MCP_TEXT_BYTES {
        return text;
    }
    let total_bytes = text.len();
    let mut head_budget = 20_480usize.min(total_bytes);
    let mut tail_budget = 4_096usize.min(total_bytes.saturating_sub(head_budget));

    loop {
        let mut head_end = head_budget.min(total_bytes);
        while head_end > 0 && !text.is_char_boundary(head_end) {
            head_end -= 1;
        }
        let mut tail_start = total_bytes.saturating_sub(tail_budget);
        if tail_start < head_end {
            tail_start = head_end;
        }
        while tail_start < total_bytes && !text.is_char_boundary(tail_start) {
            tail_start += 1;
        }
        let omitted = tail_start.saturating_sub(head_end);
        let envelope = json!({
            "truncated": true,
            "original_bytes": total_bytes,
            "max_bytes": MAX_MCP_TEXT_BYTES,
            "omitted_bytes": omitted,
            "hint": "Output exceeded 32 KiB MCP text limit; pass --query/--selector/--max-chars or an output path to avoid truncation.",
            "preview": &text[..head_end],
            "tail_preview": &text[tail_start..],
        });
        let serialized = serde_json::to_string(&envelope).unwrap_or_else(|_| {
            format!(
                r#"{{"truncated":true,"original_bytes":{total_bytes},"max_bytes":{MAX_MCP_TEXT_BYTES}}}"#
            )
        });
        if serialized.len() <= MAX_MCP_TEXT_BYTES || (head_budget == 0 && tail_budget == 0) {
            return serialized;
        }
        head_budget = (head_budget * 3) / 4;
        tail_budget = (tail_budget * 3) / 4;
        if head_budget < 64 {
            head_budget = 0;
        }
        if tail_budget < 64 {
            tail_budget = 0;
        }
    }
}

fn offload_single_pdf_object(
    obj: &mut serde_json::Map<String, Value>,
    output_path: Option<&str>,
    inline_base64: bool,
) {
    if inline_base64 {
        return;
    }
    let is_pdf = obj
        .get("mime_type")
        .and_then(Value::as_str)
        .is_some_and(|m| m.eq_ignore_ascii_case("application/pdf"));
    if !is_pdf {
        return;
    }
    let Some(b64) = obj
        .get("data_base64")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return;
    };
    let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(b64.trim()) else {
        return;
    };
    let dest = match output_path.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => std::path::PathBuf::from(p),
        None => std::env::temp_dir().join(format!("bifrost-pdf-{}.pdf", uuid::Uuid::new_v4())),
    };
    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::write(&dest, &raw) {
        Ok(()) => {
            obj.remove("data_base64");
            obj.insert("saved_to".to_string(), json!(dest.display().to_string()));
            obj.insert("byte_length".to_string(), json!(raw.len()));
        }
        Err(e) => {
            obj.remove("data_base64");
            obj.insert("byte_length".to_string(), json!(raw.len()));
            obj.insert(
                "offload_error".to_string(),
                json!(format!(
                    "failed to write PDF to '{}': {e}; pass a writable `output` path or `inline_base64: true`",
                    dest.display()
                )),
            );
        }
    }
}

/// Offloads PDF base64 artifacts at the top level (`browser_print_pdf`) and inside
/// nested REPL return payloads (`automation_repl` wraps results in `value`).
pub(crate) fn offload_mcp_pdf_artifacts(
    value: &mut Value,
    output_path: Option<&str>,
    inline_base64: bool,
) {
    let Some(obj) = value.as_object_mut() else {
        return;
    };
    offload_single_pdf_object(obj, output_path, inline_base64);
    if let Some(nested) = obj.get_mut("value") {
        match nested {
            Value::Object(inner) => {
                offload_single_pdf_object(inner, output_path, inline_base64);
            }
            Value::Array(items) => {
                for item in items.iter_mut() {
                    if let Some(inner) = item.as_object_mut() {
                        offload_single_pdf_object(inner, None, inline_base64);
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn try_downsample_image_base64(mime: &str, b64: &str, target_b64_bytes: usize) -> Option<String> {
    if !mime.eq_ignore_ascii_case("image/png") {
        return None;
    }
    let raw = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .ok()?;
    let img = image::load_from_memory_with_format(&raw, image::ImageFormat::Png).ok()?;
    let (orig_w, orig_h) = (img.width(), img.height());
    if orig_w < 2 || orig_h < 2 {
        return None;
    }
    let mut best: Option<String> = None;
    for scale in [0.75_f64, 0.55, 0.4, 0.25, 0.15] {
        let new_w = ((orig_w as f64) * scale).round().max(1.0) as u32;
        let new_h = ((orig_h as f64) * scale).round().max(1.0) as u32;
        let resized = img.resize_exact(new_w, new_h, image::imageops::FilterType::Triangle);
        let mut cursor = std::io::Cursor::new(Vec::new());
        if resized
            .write_to(&mut cursor, image::ImageFormat::Png)
            .is_ok()
        {
            let encoded = base64::engine::general_purpose::STANDARD.encode(cursor.into_inner());
            if encoded.len() < b64.len() {
                let fits = encoded.len() <= target_b64_bytes;
                best = Some(encoded);
                if fits {
                    return best;
                }
            }
        }
    }
    best
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn try_downsample_image_base64(
    _mime: &str,
    _b64: &str,
    _target_b64_bytes: usize,
) -> Option<String> {
    None
}

/// Enforces `max_total_bytes` across all inline MCP `image` blocks in a single tool response.
/// When total base64 bytes exceed the cap, large PNGs are progressively downsampled where
/// supported and excess images are omitted with explicit metadata warnings attached to `value`.
pub(crate) fn enforce_mcp_image_budget_with_cap(
    images: &mut Vec<(String, String)>,
    value: &mut Value,
    max_total_bytes: usize,
) {
    let original_bytes: usize = images.iter().map(|(_, data)| data.len()).sum();
    if original_bytes <= max_total_bytes {
        return;
    }

    let total_count = images.len();
    let per_image_target = (max_total_bytes / total_count.max(1)).max(MIN_PER_IMAGE_BUDGET_BYTES);
    let mut downsampled_count = 0usize;
    let mut omitted_count = 0usize;
    let mut returned_bytes = 0usize;
    let mut kept: Vec<(String, String)> = Vec::with_capacity(total_count);

    for (mime, mut data) in images.drain(..) {
        if data.len() > per_image_target {
            if let Some(smaller) = try_downsample_image_base64(&mime, &data, per_image_target) {
                data = smaller;
                downsampled_count += 1;
            }
        }
        if returned_bytes + data.len() <= max_total_bytes {
            returned_bytes += data.len();
            kept.push((mime, data));
        } else {
            // Try fitting into the remaining budget before omitting.
            let remaining = max_total_bytes.saturating_sub(returned_bytes);
            if remaining >= MIN_PER_IMAGE_BUDGET_BYTES {
                if let Some(smaller) = try_downsample_image_base64(&mime, &data, remaining) {
                    if returned_bytes + smaller.len() <= max_total_bytes {
                        returned_bytes += smaller.len();
                        kept.push((mime, smaller));
                        downsampled_count += 1;
                        continue;
                    }
                }
            }
            omitted_count += 1;
        }
    }

    let included_count = kept.len();
    *images = kept;

    let warning = format!(
        "Inline MCP image payload ({original_bytes} bytes across {total_count} image(s)) exceeded the {max_total_bytes} byte limit; returned {included_count} image(s) ({returned_bytes} bytes, downsampled={downsampled_count}, omitted={omitted_count}). Capture fewer screenshots per call or crop smaller regions."
    );
    let summary = json!({
        "max_bytes": max_total_bytes,
        "original_bytes": original_bytes,
        "returned_bytes": returned_bytes,
        "total": total_count,
        "included": included_count,
        "downsampled": downsampled_count,
        "omitted": omitted_count,
    });
    if let Some(obj) = value.as_object_mut() {
        obj.insert("image_budget_warning".to_string(), json!(warning));
        obj.insert("inline_images_summary".to_string(), summary);
    } else {
        let prev = std::mem::replace(value, Value::Null);
        *value = json!({
            "value": prev,
            "image_budget_warning": warning,
            "inline_images_summary": summary,
        });
    }
}

pub(crate) fn format_mcp_tool_content_with_pdf(
    mut value: Value,
    keep_snapshot: bool,
    pdf_output_path: Option<&str>,
    pdf_inline_base64: bool,
) -> Vec<Value> {
    let mut blocks = Vec::new();
    let mut images: Vec<(String, String)> = Vec::new();

    offload_mcp_pdf_artifacts(&mut value, pdf_output_path, pdf_inline_base64);

    if let Some(obj) = value.as_object_mut() {
        let top_is_image = obj
            .get("mime_type")
            .and_then(Value::as_str)
            .map(|m| m.starts_with("image/"))
            .unwrap_or(true);
        if top_is_image && obj.get("data_base64").and_then(Value::as_str).is_some() {
            if let Some(b64) = obj
                .remove("data_base64")
                .and_then(|v| v.as_str().map(str::to_string))
            {
                let mime = obj
                    .get("mime_type")
                    .and_then(Value::as_str)
                    .unwrap_or("image/png")
                    .to_string();
                images.push((mime, b64));
            }
        } else if let Some(shot) = obj.get_mut("screenshot").and_then(Value::as_object_mut) {
            if let Some(b64) = shot
                .remove("data_base64")
                .and_then(|v| v.as_str().map(str::to_string))
            {
                let mime = shot
                    .get("mime_type")
                    .and_then(Value::as_str)
                    .unwrap_or("image/png")
                    .to_string();
                images.push((mime, b64));
            }
        }
        if let Some(arr) = obj.get_mut("images").and_then(Value::as_array_mut) {
            for item in arr.iter_mut() {
                if let Some(img_obj) = item.as_object_mut() {
                    let is_img = img_obj
                        .get("mime_type")
                        .and_then(Value::as_str)
                        .map(|m| m.starts_with("image/"))
                        .unwrap_or(true);
                    if is_img && img_obj.get("data_base64").and_then(Value::as_str).is_some() {
                        if let Some(b64) = img_obj
                            .remove("data_base64")
                            .and_then(|v| v.as_str().map(str::to_string))
                        {
                            let mime = img_obj
                                .get("mime_type")
                                .and_then(Value::as_str)
                                .unwrap_or("image/png")
                                .to_string();
                            images.push((mime, b64));
                        }
                    }
                }
            }
        }
    }

    enforce_mcp_image_budget_with_cap(&mut images, &mut value, MAX_MCP_INLINE_IMAGE_BYTES);

    let lifted_ax_text = value
        .as_object_mut()
        .and_then(|obj| obj.remove("ax_text"))
        .and_then(|v| v.as_str().map(str::to_string));
    if let Some(ax_text) = lifted_ax_text {
        if !keep_snapshot {
            if let Some(obj) = value.as_object_mut() {
                obj.remove("snapshot");
            }
        }
        blocks.push(json!({ "type": "text", "text": truncate_mcp_text_block(ax_text) }));
    }

    let summary = serde_json::to_string(&value).unwrap_or_else(|_| "{}".to_string());
    blocks.push(json!({ "type": "text", "text": truncate_mcp_text_block(summary) }));

    for (mime, data) in images {
        blocks.push(json!({
            "type": "image",
            "data": data,
            "mimeType": mime
        }));
    }
    blocks
}

pub fn enrich_mcp_error_guidance(tool_name: &str, err: String) -> String {
    if let Some(structured) =
        bifrost_automation::error::StructuredAutomationError::from_json_str(&err)
    {
        return structured.to_compact_json();
    }
    if err.contains("Next step:") {
        return err;
    }
    let lower = err.to_ascii_lowercase();
    if lower.contains("no saved connection")
        || lower.contains("expired or revoked")
        || lower.contains("ambiguous remote target")
    {
        return format!(
            "{err}\nNext step: Call `list_devices` to inspect local readiness and paired remote devices, pass `device: \"local\"` to run locally, or run `bifrost remote conn up <pair-code>` to pair a remote device."
        );
    }
    if lower.contains("screen is locked") {
        return format!(
            "{err}\nNext step: Unlock the macOS screen before running interactive Computer Use actions (read-only observe tools such as `computer_status`, `computer_apps`, `computer_windows`, `computer_state`, and `computer_screenshot` work while locked)."
        );
    }
    if lower.contains("computer use.app is not running") || lower.contains("helper is not running")
    {
        if err.contains("bifrost remote setup --launch-helper --open") {
            return err;
        }
        return format!(
            "{err}\nNext step: Run `bifrost remote setup --launch-helper --open` (or check `bifrost remote doctor`) to start Bifrost Computer Use.app."
        );
    }
    if lower.contains("accessibility permission")
        || lower.contains("screen recording permission")
        || (lower.contains("permission denied") && tool_name.starts_with("computer_"))
    {
        if err.contains("bifrost remote setup") {
            return err;
        }
        return format!(
            "{err}\nNext step: Run `bifrost remote setup --install-helper --launch-helper --open` (and check `bifrost computer status` or `bifrost remote doctor`) to grant macOS permissions."
        );
    }
    if lower.contains("extension bridge")
        || lower.contains("cdp connect")
        || lower.contains("cdp version probe")
        || lower.contains("cdp tab list")
        || lower.contains("no open browser")
    {
        if err.contains("bifrost browser status") {
            return err;
        }
        return format!(
            "{err}\nNext step: Run `bifrost browser status` (auto-enables codex_compat if ChatGPT/Codex extension is installed) or choose a plugin: (A) Bifrost extension (`bifrost remote setup --install-extension` + load unpacked in chrome://extensions or edge://extensions); (B) ChatGPT/Codex official extension (`bifrost remote setup --enable-codex-compat`). Fallback: `bifrost browser launch` or start Chrome/Edge with `--remote-debugging-port=9222`."
        );
    }
    if lower.contains("automation aborted") {
        return format!(
            "{err}\nNext step: Reset the emergency kill-switch via `computer_abort({{\"reset\": true}})` or `bifrost computer abort --reset`."
        );
    }
    if lower.contains("per-app approval") {
        return format!(
            "{err}\nNext step: Approve the target app via `computer_approve_app` or `bifrost computer approve-app \"<app>\" --mode session`."
        );
    }
    err
}
