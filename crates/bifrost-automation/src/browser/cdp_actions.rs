use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{json, Value};

use crate::ax::AxSnapshot;
use crate::browser::cdp::{
    mouse_button_dom_code, normalize_console_level, quad_rect, CdpSession, DOM_CLICK_ELEMENT_JS,
};
pub use crate::browser::cdp_ax::{
    collect_child_frame_ids, is_interactive_ax_role, parse_cdp_ax_nodes, parse_cdp_ax_tree,
};
use crate::browser::cdp_content::{
    query_selector_deep_expr, DEEP_QUERY_SELECTOR_JS, DEFAULT_ACTION_TIMEOUT_MS,
    DEFAULT_EXTRACT_MAX_CHARS,
};
use crate::browser::cdp_dom::{
    DEEP_ELEMENT_FROM_POINT_JS, DOM_DRAG_FALLBACK_JS, VIEWPORT_RECT_DEEP_JS,
    WAIT_FOR_SELECTOR_VISIBLE_JS,
};
use crate::browser::cdp_extra::{dispatch_extra_tab_command, ResolvedElementRef};
use crate::computer::MouseButton;
use crate::config::{AutomationError, Result};
use crate::keymap::parse_key_chord;

pub const DEFAULT_AX_MAX_DEPTH: usize = 16;
pub const DEFAULT_AX_MAX_NODES: usize = 1200;
pub const MAX_BOUNDS_ELEMENTS: usize = 500;

#[derive(Debug, Clone)]
pub struct AxCaptureOptions {
    pub max_depth: usize,
    pub max_nodes: usize,
    pub include_bounds: bool,
}

impl Default for AxCaptureOptions {
    fn default() -> Self {
        Self {
            max_depth: DEFAULT_AX_MAX_DEPTH,
            max_nodes: DEFAULT_AX_MAX_NODES,
            include_bounds: true,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ResolvedTabIndices {
    pub element: Option<ResolvedElementRef>,
    pub from_element: Option<ResolvedElementRef>,
    pub to_element: Option<ResolvedElementRef>,
}

const MODERN_SET_VALUE_JS: &str = r#"function(v) {
  const el = this;
  if (!el) throw new Error('target element is null');
  const doc = el.ownerDocument || document;
  const win = (doc && doc.defaultView) || window;
  if (typeof el.scrollIntoView === 'function') el.scrollIntoView({ block: 'center', inline: 'center' });
  if (typeof el.focus === 'function') el.focus();
  if (el.isContentEditable) {
    const sel = win.getSelection ? win.getSelection() : null;
    if (sel && doc.createRange) { const r = doc.createRange(); r.selectNodeContents(el); sel.removeAllRanges(); sel.addRange(r); }
    let ok = false;
    try { ok = doc.execCommand('insertText', false, v); } catch (_) {}
    if (!ok) {
      el.textContent = v;
      try { el.dispatchEvent(new (win.InputEvent || InputEvent)('input', { bubbles: true, composed: true, data: v, inputType: 'insertText' })); }
      catch (_) { el.dispatchEvent(new (win.Event || Event)('input', { bubbles: true, composed: true })); }
    }
    el.dispatchEvent(new (win.Event || Event)('change', { bubbles: true, composed: true }));
    return { kind: 'contenteditable', value: el.textContent ?? '' };
  }
  const tag = (el.tagName || '').toUpperCase();
  if (tag === 'SELECT') {
    const opts = Array.from(el.options || []);
    const m = opts.find(o => o.value === v) || opts.find(o => (o.textContent || '').trim() === v);
    if (!m) throw new Error('no matching <option> for value: ' + v);
    el.value = m.value;
    el.dispatchEvent(new (win.Event || Event)('input', { bubbles: true, composed: true }));
    el.dispatchEvent(new (win.Event || Event)('change', { bubbles: true, composed: true }));
    return { kind: 'select', value: el.value, label: (m.textContent || '').trim() };
  }
  const proto = tag === 'TEXTAREA' ? win.HTMLTextAreaElement?.prototype : tag === 'INPUT' ? win.HTMLInputElement?.prototype : null;
  const desc = proto ? Object.getOwnPropertyDescriptor(proto, 'value') : null;
  if (desc && typeof desc.set === 'function') desc.set.call(el, v); else el.value = v;
  el.dispatchEvent(new (win.Event || Event)('input', { bubbles: true, composed: true }));
  el.dispatchEvent(new (win.Event || Event)('change', { bubbles: true, composed: true }));
  return { kind: tag === 'TEXTAREA' ? 'textarea' : tag === 'INPUT' ? 'input' : 'generic', value: el.value };
}"#;

const SELECT_OPTION_JS: &str = r#"function(value, label, index) {
  const el = this;
  if (!el) throw new Error('target element is null');
  const tag = (el.tagName || '').toUpperCase();
  if (tag !== 'SELECT') throw new Error('target element is not a <select> (got ' + tag + ')');
  if (typeof el.focus === 'function') el.focus();
  const opts = Array.from(el.options || []);
  let idx = -1;
  if (value !== null && value !== undefined) idx = opts.findIndex(o => o.value === value);
  else if (label !== null && label !== undefined) idx = opts.findIndex(o => (o.textContent || '').trim() === label || o.label === label);
  else if (index !== null && index !== undefined && index >= 0 && index < opts.length) idx = index;
  if (idx < 0 || idx >= opts.length) throw new Error('no matching <option> found in <select>');
  const m = opts[idx];
  el.selectedIndex = idx;
  el.value = m.value;
  el.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
  el.dispatchEvent(new Event('change', { bubbles: true, composed: true }));
  return { selected_value: m.value, selected_label: (m.textContent || '').trim(), selected_index: idx };
}"#;

// Chrome Native Messaging caps host -> extension messages at 1 MiB; bounding total raw upload
// bytes to 512 KiB guarantees base64 + JSON framing stays safely below the 1 MiB wire limit.
const MAX_EXTENSION_UPLOAD_TOTAL_BYTES: u64 = 512 * 1024;

const EXTENSION_UPLOAD_FILES_JS: &str = r#"function(entries) {
  const el = this;
  if (!el) throw new Error('target file input is null');
  const dt = new DataTransfer();
  for (const item of entries) {
    const bin = atob(item.b64);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    dt.items.add(new File([bytes], item.name, { type: item.mime || 'application/octet-stream' }));
  }
  el.files = dt.files;
  el.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
  el.dispatchEvent(new Event('change', { bubbles: true, composed: true }));
  return el.files.length;
}"#;

pub(crate) async fn dispatch_tab_command(
    session: &mut CdpSession,
    op: &str,
    tab_id: &str,
    args: &Value,
    indices: &ResolvedTabIndices,
) -> Result<Value> {
    let selector = opt_trimmed_str(args, "selector");
    match op {
        "navigate" => {
            let url = require_str(args, "navigate", "url")?;
            let wait_until = args
                .get("wait_until")
                .and_then(Value::as_str)
                .unwrap_or("load");
            let nav = session
                .navigate(url, wait_until, opt_u64(args, "timeout_ms", 15_000))
                .await?;
            Ok(json!({ "tab_id": tab_id, "url": url, "result": nav }))
        }
        "back" => {
            let mut res = session.navigate_history(false).await?;
            res["tab_id"] = json!(tab_id);
            Ok(res)
        }
        "forward" => {
            let mut res = session.navigate_history(true).await?;
            res["tab_id"] = json!(tab_id);
            Ok(res)
        }
        "reload" => {
            let ignore_cache = args
                .get("ignore_cache")
                .or_else(|| args.get("ignoreCache"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let wait_until = args
                .get("wait_until")
                .and_then(Value::as_str)
                .unwrap_or("load");
            let mut res = session
                .reload_page(
                    ignore_cache,
                    wait_until,
                    opt_u64(args, "timeout_ms", 15_000),
                )
                .await?;
            res["tab_id"] = json!(tab_id);
            Ok(res)
        }
        "activate_tab" => session.activate_tab(tab_id).await,
        "extract_content" => {
            let max_chars = args
                .get("max_chars")
                .and_then(Value::as_u64)
                .map(|v| v as usize)
                .unwrap_or(DEFAULT_EXTRACT_MAX_CHARS);
            let full_page = opt_bool(args, "full_page", false);
            let mut res = session
                .extract_content_with_options(selector, max_chars, full_page)
                .await?;
            res["tab_id"] = json!(tab_id);
            Ok(res)
        }
        "screenshot" => Ok(serde_json::to_value(
            session
                .capture_screenshot(opt_bool(args, "full_page", false))
                .await?,
        )?),
        "click" => {
            maybe_wait_actionable(session, indices.element.as_ref(), selector, args).await?;
            let (x, y) = resolve_point_from_args(
                session,
                indices.element.as_ref(),
                args,
                "selector",
                "x",
                "y",
            )
            .await?;
            let button = match args.get("button").and_then(Value::as_str).unwrap_or("left") {
                "right" | "r" => MouseButton::Right,
                "middle" | "m" => MouseButton::Middle,
                _ => MouseButton::Left,
            };
            let click_count = opt_u64(args, "click_count", 1).clamp(1, 3) as u32;
            let force = opt_bool(args, "force", false);
            let method = Box::pin(session.click_target(
                indices.element.as_ref(),
                selector,
                x,
                y,
                button,
                click_count,
                force,
            ))
            .await?;
            let mut clicked = json!({
                "x": x,
                "y": y,
                "button": button,
                "click_count": click_count,
                "method": method,
            });
            if method == "dom_fallback" {
                clicked["visibility_state"] = json!("hidden");
            }
            Ok(json!({
                "tab_id": tab_id,
                "clicked": clicked
            }))
        }
        "hover" => {
            maybe_wait_actionable(session, indices.element.as_ref(), selector, args).await?;
            let (x, y) = resolve_point_from_args(
                session,
                indices.element.as_ref(),
                args,
                "selector",
                "x",
                "y",
            )
            .await?;
            Box::pin(session.hover_point(x, y)).await?;
            Ok(json!({ "tab_id": tab_id, "hovered": { "x": x, "y": y } }))
        }
        "drag" => {
            let from_selector = opt_trimmed_str(args, "from_selector");
            let to_selector = opt_trimmed_str(args, "to_selector");
            let (fx, fy) = resolve_point_from_args(
                session,
                indices.from_element.as_ref(),
                args,
                "from_selector",
                "from_x",
                "from_y",
            )
            .await?;
            let (tx, ty) = resolve_point_from_args(
                session,
                indices.to_element.as_ref(),
                args,
                "to_selector",
                "to_x",
                "to_y",
            )
            .await?;
            let steps = opt_u64(args, "steps", 10).clamp(1, 100) as u32;
            let duration_ms = opt_u64(args, "duration_ms", 200).min(10_000);
            let method = Box::pin(session.drag_target(
                from_selector,
                to_selector,
                fx,
                fy,
                tx,
                ty,
                steps,
                duration_ms,
            ))
            .await?;
            let mut dragged = json!({
                "from_x": fx, "from_y": fy, "to_x": tx, "to_y": ty,
                "steps": steps, "duration_ms": duration_ms,
                "method": method,
            });
            if method == "dom_fallback" {
                dragged["visibility_state"] = json!("hidden");
            }
            Ok(json!({
                "tab_id": tab_id,
                "dragged": dragged
            }))
        }
        "type_text" => {
            let text = require_str(args, "type_text", "text")?;
            if let Some(target) = indices.element.as_ref() {
                let (oopif_sid, _) = session.oopif_context(Some(target));
                session
                    .focus_backend_node_in_session(target.backend_node_id, oopif_sid.as_deref())
                    .await?;
            } else if let Some(sel) = selector {
                session.focus_selector(sel).await?;
            }
            session.insert_text(text).await?;
            Ok(json!({ "tab_id": tab_id, "typed_chars": text.chars().count() }))
        }
        "set_value" => {
            let value = require_str(args, "set_value", "value")?;
            if indices.element.is_none() && selector.is_none() {
                return Err(AutomationError::InvalidArgument(
                    "set_value requires 'element_index' or 'selector'".to_string(),
                ));
            }
            maybe_wait_actionable(session, indices.element.as_ref(), selector, args).await?;
            let (oopif_sid, _) = session.oopif_context(indices.element.as_ref());
            let detail = session
                .set_element_value_in_session(
                    indices.element.as_ref().map(|t| t.backend_node_id),
                    selector,
                    value,
                    oopif_sid.as_deref(),
                )
                .await?;
            Ok(json!({
                "tab_id": tab_id,
                "element_index": args.get("element_index").and_then(Value::as_u64),
                "selector": selector,
                "value_len": value.chars().count(),
                "detail": detail,
            }))
        }
        "select_option" => {
            if indices.element.is_none() && selector.is_none() {
                return Err(AutomationError::InvalidArgument(
                    "select_option requires 'element_index' or 'selector'".to_string(),
                ));
            }
            let opt_val = args.get("value").and_then(Value::as_str);
            let opt_label = args.get("label").and_then(Value::as_str);
            let opt_index = args
                .get("index")
                .and_then(Value::as_u64)
                .map(|v| v as usize);
            if opt_val.is_none() && opt_label.is_none() && opt_index.is_none() {
                return Err(AutomationError::InvalidArgument(
                    "select_option requires one of 'value', 'label', or 'index'".to_string(),
                ));
            }
            maybe_wait_actionable(session, indices.element.as_ref(), selector, args).await?;
            let (oopif_sid, _) = session.oopif_context(indices.element.as_ref());
            let res = session
                .select_option_in_session(
                    indices.element.as_ref().map(|t| t.backend_node_id),
                    selector,
                    opt_val,
                    opt_label,
                    opt_index,
                    oopif_sid.as_deref(),
                )
                .await?;
            Ok(json!({
                "tab_id": tab_id,
                "selected_value": res["selected_value"],
                "selected_label": res["selected_label"],
                "selected_index": res["selected_index"],
            }))
        }
        "upload_file" => {
            let files: Vec<String> = if let Some(arr) = args.get("files").and_then(Value::as_array)
            {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            } else if let Some(single) = args.get("file").and_then(Value::as_str) {
                vec![single.to_string()]
            } else {
                Vec::new()
            };
            let (oopif_sid, _) = session.oopif_context(indices.element.as_ref());
            let res = session
                .upload_files_in_session(
                    indices.element.as_ref().map(|t| t.backend_node_id),
                    selector,
                    &files,
                    oopif_sid.as_deref(),
                )
                .await?;
            Ok(json!({
                "tab_id": tab_id,
                "uploaded_count": res["uploaded_count"],
                "files": res["files"],
            }))
        }
        "press_key" => {
            let key = require_str(args, "press_key", "key")?;
            let chord = parse_key_chord(key)?;
            if let Some(target) = indices.element.as_ref() {
                let (oopif_sid, _) = session.oopif_context(Some(target));
                session
                    .focus_backend_node_in_session(target.backend_node_id, oopif_sid.as_deref())
                    .await?;
            } else if let Some(sel) = selector {
                session.focus_selector(sel).await?;
            }
            session.press_key(&chord).await?;
            Ok(json!({ "tab_id": tab_id, "pressed": key }))
        }
        "scroll" => {
            let (x, y) = resolve_point_from_args(
                session,
                indices.element.as_ref(),
                args,
                "selector",
                "x",
                "y",
            )
            .await
            .unwrap_or((300.0, 300.0));
            let amount = args
                .get("amount")
                .and_then(Value::as_f64)
                .unwrap_or(400.0)
                .abs();
            let (dx, dy) = match args
                .get("direction")
                .and_then(Value::as_str)
                .unwrap_or("down")
                .to_ascii_lowercase()
                .as_str()
            {
                "up" | "u" => (0.0, -amount),
                "left" | "l" => (-amount, 0.0),
                "right" | "r" => (amount, 0.0),
                _ => (0.0, amount),
            };
            session.scroll(x, y, dx, dy).await?;
            Ok(json!({
                "tab_id": tab_id,
                "scrolled": { "x": x, "y": y, "delta_x": dx, "delta_y": dy }
            }))
        }
        "handle_dialog" => {
            let res = session
                .handle_dialog(
                    opt_bool(args, "accept", true),
                    args.get("prompt_text").and_then(Value::as_str),
                )
                .await?;
            Ok(json!({
                "tab_id": tab_id,
                "accepted": res["accepted"],
                "prompt_text": res["prompt_text"],
                "dialog": res["dialog"],
            }))
        }
        "wait_for" => {
            let res = session
                .wait_for(
                    selector,
                    args.get("text").and_then(Value::as_str),
                    opt_bool(args, "network_idle", false),
                    opt_u64(args, "timeout_ms", 10_000),
                    opt_u64(args, "interval_ms", 150),
                )
                .await?;
            Ok(json!({
                "tab_id": tab_id,
                "matched": res["matched"],
                "elapsed_ms": res["elapsed_ms"],
                "selector": res["selector"],
                "text": res["text"],
                "network_idle": res["network_idle"],
            }))
        }
        "console" => {
            let clear = opt_bool(args, "clear", false);
            let level_filter = args
                .get("level")
                .and_then(Value::as_str)
                .map(normalize_console_level);
            let _ = session.drain_events(Duration::from_millis(30)).await;
            let messages: Vec<_> = session
                .console_messages()
                .iter()
                .filter(|m| {
                    level_filter
                        .as_deref()
                        .map(|w| m.level == w)
                        .unwrap_or(true)
                })
                .cloned()
                .collect();
            let pending_dialog = session.pending_dialog().cloned();
            let downloads: Vec<_> = session.downloads().iter().cloned().collect();
            if clear {
                session.clear_console();
            }
            Ok(json!({
                "tab_id": tab_id,
                "messages": messages,
                "pending_dialog": pending_dialog,
                "downloads": downloads,
            }))
        }
        "downloads" => {
            let download_dir = opt_trimmed_str(args, "download_dir");
            let fallback_dir = opt_trimmed_str(args, "_fallback_download_dir");
            let wait_ms = opt_u64(args, "wait_ms", 0);
            let mut res = session
                .manage_downloads_with_fallback(download_dir, fallback_dir, wait_ms)
                .await?;
            res["tab_id"] = json!(tab_id);
            Ok(res)
        }
        "cookies" => {
            let mut res = session.manage_cookies(args).await?;
            res["tab_id"] = json!(tab_id);
            Ok(res)
        }
        "storage" => {
            let mut res = session.manage_storage(args).await?;
            res["tab_id"] = json!(tab_id);
            Ok(res)
        }
        "eval" => {
            let expr = require_str(args, "eval", "expression")?;
            let result = session.eval_js(expr).await?;
            Ok(json!({ "tab_id": tab_id, "result": result }))
        }
        "cdp" => {
            let method = require_str(args, "cdp", "method")?;
            let params = args.get("params").cloned().unwrap_or_else(|| json!({}));
            let result = session.send_command(method, params).await?;
            Ok(json!({ "tab_id": tab_id, "method": method, "result": result }))
        }
        "set_viewport" | "print_pdf" | "wait_for_response" | "history" => {
            Box::pin(dispatch_extra_tab_command(session, op, tab_id, args)).await
        }
        other => Err(AutomationError::InvalidArgument(format!(
            "unknown browser_use command '{other}'"
        ))),
    }
}

fn require_str<'a>(args: &'a Value, op: &str, key: &str) -> Result<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| AutomationError::InvalidArgument(format!("{op} requires '{key}'")))
}

fn opt_bool(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn opt_u64(args: &Value, key: &str, default: u64) -> u64 {
    args.get(key).and_then(Value::as_u64).unwrap_or(default)
}

fn opt_trimmed_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

async fn maybe_wait_actionable(
    session: &mut CdpSession,
    target: Option<&ResolvedElementRef>,
    selector: Option<&str>,
    args: &Value,
) -> Result<()> {
    if !opt_bool(args, "auto_wait", true) {
        return Ok(());
    }
    if target.is_none() && selector.is_none() {
        return Ok(());
    }
    let timeout_ms = opt_u64(args, "action_timeout_ms", DEFAULT_ACTION_TIMEOUT_MS);
    let force = opt_bool(args, "force", false);
    let (oopif_sid, _) = session.oopif_context(target);
    session
        .ensure_actionable_with_options(
            target.map(|t| t.backend_node_id),
            selector,
            timeout_ms,
            force,
            oopif_sid.as_deref(),
        )
        .await
}

async fn resolve_point_from_args(
    session: &mut CdpSession,
    target: Option<&ResolvedElementRef>,
    args: &Value,
    sel_key: &str,
    x_key: &str,
    y_key: &str,
) -> Result<(f64, f64)> {
    if let Some(t) = target {
        let (oopif_sid, offset) = session.oopif_context(Some(t));
        return session
            .resolve_backend_node_center_in_session(
                t.backend_node_id,
                oopif_sid.as_deref(),
                t.oopif_target_id(),
                offset,
            )
            .await;
    }
    if let Some(sel) = opt_trimmed_str(args, sel_key) {
        return session.resolve_selector_center(sel).await;
    }
    match (
        args.get(x_key).and_then(Value::as_f64),
        args.get(y_key).and_then(Value::as_f64),
    ) {
        (Some(x), Some(y)) => Ok((x, y)),
        _ => Err(AutomationError::InvalidArgument(format!(
            "specify element_index, '{sel_key}', or both '{x_key}' and '{y_key}'"
        ))),
    }
}

impl CdpSession {
    pub async fn capture_ax_snapshot(
        &mut self,
        title: Option<String>,
        url: Option<String>,
    ) -> Result<AxSnapshot> {
        self.capture_ax_snapshot_with_options(title, url, &AxCaptureOptions::default())
            .await
    }

    pub async fn capture_ax_snapshot_with_options(
        &mut self,
        title: Option<String>,
        url: Option<String>,
        opts: &AxCaptureOptions,
    ) -> Result<AxSnapshot> {
        self.enable_default_domains().await?;
        let depth = opts.max_depth.clamp(1, 32);
        let max_nodes = opts.max_nodes.clamp(10, 5000);

        let main_res = self
            .send_command("Accessibility.getFullAXTree", json!({ "depth": depth }))
            .await?;
        let main_nodes = main_res
            .get("nodes")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        let mut elements = parse_cdp_ax_nodes(main_nodes, None, max_nodes, 1);

        if elements.len() < max_nodes {
            let mut known_frame_ids = HashSet::new();
            if let Ok(frame_tree) = self.send_command("Page.getFrameTree", json!({})).await {
                if let Some(root_id) = frame_tree
                    .pointer("/frameTree/frame/id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    known_frame_ids.insert(root_id.to_string());
                }
                for fid in collect_child_frame_ids(&frame_tree) {
                    known_frame_ids.insert(fid.clone());
                    if elements.len() >= max_nodes {
                        break;
                    }
                    let remaining = max_nodes - elements.len();
                    let next_idx = elements.len() + 1;
                    match self
                        .send_command(
                            "Accessibility.getFullAXTree",
                            json!({ "depth": depth, "frameId": fid }),
                        )
                        .await
                    {
                        Ok(res) => {
                            let nodes = res
                                .get("nodes")
                                .and_then(Value::as_array)
                                .map(Vec::as_slice)
                                .unwrap_or(&[]);
                            elements.extend(parse_cdp_ax_nodes(
                                nodes,
                                Some(&fid),
                                remaining,
                                next_idx,
                            ));
                        }
                        Err(_) if !self.is_broken() => continue,
                        Err(e) => return Err(e),
                    }
                }
            }
            if elements.len() < max_nodes {
                let remaining = max_nodes - elements.len();
                let next_idx = elements.len() + 1;
                let oopif_nodes = self
                    .collect_oopif_ax_elements(
                        &known_frame_ids,
                        depth,
                        remaining,
                        next_idx,
                        opts.include_bounds,
                    )
                    .await?;
                elements.extend(oopif_nodes);
            }
        }

        if opts.include_bounds {
            let mut fetched = 0usize;
            for el in &mut elements {
                if fetched >= MAX_BOUNDS_ELEMENTS {
                    break;
                }
                if el.bounds.is_some()
                    || el
                        .frame_id
                        .as_deref()
                        .is_some_and(|f| f.starts_with("oopif:"))
                {
                    continue;
                }
                if !is_interactive_ax_role(&el.role) {
                    continue;
                }
                let Some(node_id) = el.backend_id.as_deref().and_then(|s| s.parse::<i64>().ok())
                else {
                    continue;
                };
                fetched += 1;
                match self
                    .send_command("DOM.getBoxModel", json!({ "backendNodeId": node_id }))
                    .await
                {
                    Ok(res) => {
                        if let Some(quad) = res
                            .pointer("/model/border")
                            .or_else(|| res.pointer("/model/content"))
                            .and_then(Value::as_array)
                        {
                            if let Ok(rect) = quad_rect(quad) {
                                if rect.width > 0.0 || rect.height > 0.0 {
                                    el.bounds = Some(rect);
                                }
                            }
                        }
                    }
                    Err(_) if !self.is_broken() => continue,
                    Err(e) => return Err(e),
                }
            }
        }

        let focused_element = elements.iter().find(|e| e.focused).map(|e| e.index);
        Ok(AxSnapshot {
            title,
            url,
            app: None,
            focused_element,
            elements,
        })
    }

    pub async fn resolve_backend_node_object_id(&mut self, backend_node_id: i64) -> Result<String> {
        self.resolve_backend_node_object_id_in_session(backend_node_id, None)
            .await
    }

    pub async fn resolve_selector_object_id(&mut self, selector: &str) -> Result<String> {
        let sel_json = serde_json::to_string(selector)?;
        let res = self
            .send_command(
                "Runtime.evaluate",
                json!({
                    "expression": query_selector_deep_expr(&sel_json),
                    "returnByValue": false,
                    "awaitPromise": false
                }),
            )
            .await?;
        if let Some(exc) = res.get("exceptionDetails") {
            return Err(AutomationError::BrowserCdp(format!(
                "invalid selector '{selector}': {exc}"
            )));
        }
        if res.pointer("/result/subtype").and_then(Value::as_str) == Some("null")
            || res.pointer("/result/type").and_then(Value::as_str) == Some("undefined")
        {
            return Err(AutomationError::NotFound(format!(
                "no element matched CSS selector '{selector}'"
            )));
        }
        res.pointer("/result/objectId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                AutomationError::NotFound(format!(
                    "selector '{selector}' did not resolve to a DOM object"
                ))
            })
    }

    pub async fn resolve_target_object_id(
        &mut self,
        backend_node_id: Option<i64>,
        selector: Option<&str>,
    ) -> Result<String> {
        self.resolve_target_object_id_in_session(backend_node_id, selector, None)
            .await
    }

    pub(crate) async fn resolve_target_object_id_in_session(
        &mut self,
        backend_node_id: Option<i64>,
        selector: Option<&str>,
        oopif_session_id: Option<&str>,
    ) -> Result<String> {
        if let Some(node_id) = backend_node_id {
            return self
                .resolve_backend_node_object_id_in_session(node_id, oopif_session_id)
                .await;
        }
        if let Some(sel) = selector.map(str::trim).filter(|s| !s.is_empty()) {
            return self.resolve_selector_object_id(sel).await;
        }
        Err(AutomationError::InvalidArgument(
            "specify either 'element_index' or 'selector'".to_string(),
        ))
    }

    pub async fn resolve_selector_center(&mut self, selector: &str) -> Result<(f64, f64)> {
        let sel_json = serde_json::to_string(selector)?;
        let expr = format!(
            "(() => {{\
                {DEEP_QUERY_SELECTOR_JS}\
                {VIEWPORT_RECT_DEEP_JS}\
                const el = querySelectorDeep(document, {sel_json});\
                if (!el) return null;\
                scrollElementIntoViewDeep(el);\
                const r = getViewportRectDeep(el);\
                return {{ x: r.left + r.width / 2, y: r.top + r.height / 2, width: r.width, height: r.height }};\
            }})()"
        );
        let val = self.eval_js(&expr).await?;
        if val.is_null() {
            return Err(AutomationError::NotFound(format!(
                "no element matched CSS selector '{selector}'"
            )));
        }
        match (
            val.get("x").and_then(Value::as_f64),
            val.get("y").and_then(Value::as_f64),
        ) {
            (Some(x), Some(y)) => Ok((x, y)),
            _ => Err(AutomationError::BrowserCdp(format!(
                "failed to compute bounding rect center for selector '{selector}'"
            ))),
        }
    }

    pub async fn focus_selector(&mut self, selector: &str) -> Result<()> {
        let object_id = self.resolve_selector_object_id(selector).await?;
        let res = self
            .send_command(
                "Runtime.callFunctionOn",
                json!({
                    "objectId": object_id,
                    "functionDeclaration": "function() { if (typeof this.scrollIntoView === 'function') this.scrollIntoView({ block: 'center', inline: 'center' }); if (typeof this.focus === 'function') this.focus(); }",
                    "returnByValue": true
                }),
            )
            .await?;
        if let Some(exc) = res.get("exceptionDetails") {
            return Err(AutomationError::BrowserCdp(format!(
                "failed to focus selector '{selector}': {exc}"
            )));
        }
        Ok(())
    }

    pub async fn set_backend_node_value(
        &mut self,
        backend_node_id: i64,
        value: &str,
    ) -> Result<Value> {
        self.set_element_value(Some(backend_node_id), None, value)
            .await
    }

    pub async fn set_selector_value(&mut self, selector: &str, value: &str) -> Result<Value> {
        self.set_element_value(None, Some(selector), value).await
    }

    pub async fn set_element_value(
        &mut self,
        backend_node_id: Option<i64>,
        selector: Option<&str>,
        value: &str,
    ) -> Result<Value> {
        self.set_element_value_in_session(backend_node_id, selector, value, None)
            .await
    }

    pub(crate) async fn set_element_value_in_session(
        &mut self,
        backend_node_id: Option<i64>,
        selector: Option<&str>,
        value: &str,
        oopif_session_id: Option<&str>,
    ) -> Result<Value> {
        let object_id = self
            .resolve_target_object_id_in_session(backend_node_id, selector, oopif_session_id)
            .await?;
        let res = self
            .send_scoped_command(
                oopif_session_id,
                "Runtime.callFunctionOn",
                json!({
                    "objectId": object_id,
                    "functionDeclaration": MODERN_SET_VALUE_JS,
                    "arguments": [{ "value": value }],
                    "returnByValue": true
                }),
            )
            .await?;
        if let Some(exc) = res.get("exceptionDetails") {
            return Err(AutomationError::BrowserCdp(format!(
                "set_value failed: {exc}"
            )));
        }
        Ok(res
            .pointer("/result/value")
            .cloned()
            .unwrap_or_else(|| json!({ "kind": "unknown" })))
    }

    pub async fn select_option(
        &mut self,
        backend_node_id: Option<i64>,
        selector: Option<&str>,
        value: Option<&str>,
        label: Option<&str>,
        index: Option<usize>,
    ) -> Result<Value> {
        self.select_option_in_session(backend_node_id, selector, value, label, index, None)
            .await
    }

    pub(crate) async fn select_option_in_session(
        &mut self,
        backend_node_id: Option<i64>,
        selector: Option<&str>,
        value: Option<&str>,
        label: Option<&str>,
        index: Option<usize>,
        oopif_session_id: Option<&str>,
    ) -> Result<Value> {
        if value.is_none() && label.is_none() && index.is_none() {
            return Err(AutomationError::InvalidArgument(
                "select_option requires one of 'value', 'label', or 'index'".to_string(),
            ));
        }
        let object_id = self
            .resolve_target_object_id_in_session(backend_node_id, selector, oopif_session_id)
            .await?;
        let res = self
            .send_scoped_command(
                oopif_session_id,
                "Runtime.callFunctionOn",
                json!({
                    "objectId": object_id,
                    "functionDeclaration": SELECT_OPTION_JS,
                    "arguments": [{ "value": value }, { "value": label }, { "value": index }],
                    "returnByValue": true
                }),
            )
            .await?;
        if let Some(exc) = res.get("exceptionDetails") {
            return Err(AutomationError::BrowserCdp(format!(
                "select_option failed: {exc}"
            )));
        }
        let val = res.pointer("/result/value").cloned().unwrap_or(Value::Null);
        Ok(json!({
            "selected_value": val.get("selected_value").cloned().unwrap_or(Value::Null),
            "selected_label": val.get("selected_label").cloned().unwrap_or(Value::Null),
            "selected_index": val.get("selected_index").cloned().unwrap_or(Value::Null),
        }))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn click_target(
        &mut self,
        target: Option<&ResolvedElementRef>,
        selector: Option<&str>,
        x: f64,
        y: f64,
        button: MouseButton,
        click_count: u32,
        force: bool,
    ) -> Result<&'static str> {
        let btn_code = mouse_button_dom_code(button);
        let count = click_count.max(1);
        // When `force` is requested on a concrete DOM target, dispatch directly on the element
        // so occluding overlays do not intercept a coordinate pointer click.
        if force && (target.is_some() || selector.is_some()) {
            if let Ok(None) = self
                .try_dom_click_element(target, selector, x, y, btn_code, count)
                .await
            {
                return Ok("dom_force");
            }
        }
        if self.ensure_visible_for_mouse_input().await? {
            self.dispatch_cdp_mouse_click(x, y, button, click_count)
                .await?;
            return Ok("cdp_input");
        }

        if target.is_some() || selector.is_some() {
            match self
                .try_dom_click_element(target, selector, x, y, btn_code, count)
                .await
            {
                Ok(None) => return Ok("dom_fallback"),
                Ok(Some(reason)) => {
                    return Err(AutomationError::BrowserCdp(format!(
                        "tab is hidden (visibilityState='hidden') and DOM click fallback failed: {reason}"
                    )));
                }
                Err(err) => return Err(err),
            }
        }

        self.dispatch_dom_click_at_point(x, y, button, click_count)
            .await?;
        Ok("dom_fallback")
    }

    /// Returns `Ok(None)` when the target element was clicked, or `Ok(Some(reason))` if not found.
    async fn try_dom_click_element(
        &mut self,
        target: Option<&ResolvedElementRef>,
        selector: Option<&str>,
        x: f64,
        y: f64,
        btn_code: u8,
        count: u32,
    ) -> Result<Option<String>> {
        if let Some(el_ref) = target {
            let (oopif_sid, offset) = self.oopif_context(Some(el_ref));
            let local_x = x - offset.0;
            let local_y = y - offset.1;
            let object_id = self
                .resolve_backend_node_object_id_in_session(
                    el_ref.backend_node_id,
                    oopif_sid.as_deref(),
                )
                .await?;
            let res = self
                .send_scoped_command(
                    oopif_sid.as_deref(),
                    "Runtime.callFunctionOn",
                    json!({
                        "objectId": object_id,
                        "functionDeclaration": DOM_CLICK_ELEMENT_JS,
                        "arguments": [
                            { "value": local_x },
                            { "value": local_y },
                            { "value": btn_code },
                            { "value": count }
                        ],
                        "returnByValue": true
                    }),
                )
                .await?;
            if let Some(exc) = res.get("exceptionDetails") {
                return Err(AutomationError::BrowserCdp(format!(
                    "DOM click fallback threw exception: {exc}"
                )));
            }
            if res.pointer("/result/value/found").and_then(Value::as_bool) == Some(true) {
                return Ok(None);
            }
            let reason = res
                .pointer("/result/value/reason")
                .and_then(Value::as_str)
                .unwrap_or("element could not be clicked")
                .to_string();
            return Ok(Some(reason));
        }

        if let Some(sel) = selector.map(str::trim).filter(|s| !s.is_empty()) {
            let sel_json = serde_json::to_string(sel)?;
            let sx = if x.is_finite() { x } else { 0.0 };
            let sy = if y.is_finite() { y } else { 0.0 };
            let expr = format!(
                "(() => {{\
                    {DEEP_QUERY_SELECTOR_JS}\
                    const el = querySelectorDeep(document, {sel_json});\
                    if (!el) return {{ found: false, reason: 'selector not found' }};\
                    return ({DOM_CLICK_ELEMENT_JS}).call(el, {sx}, {sy}, {btn_code}, {count});\
                }})()"
            );
            let val = self.eval_js(&expr).await?;
            if val.get("found").and_then(Value::as_bool) == Some(true) {
                return Ok(None);
            }
            let reason = val
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("selector not found")
                .to_string();
            return Ok(Some(reason));
        }
        Ok(Some("target element not found".to_string()))
    }

    pub async fn hover_point(&mut self, x: f64, y: f64) -> Result<()> {
        if self.ensure_visible_for_mouse_input().await? {
            self.send_command(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseMoved", "x": x, "y": y }),
            )
            .await?;
            return Ok(());
        }
        let sx = if x.is_finite() { x } else { 0.0 };
        let sy = if y.is_finite() { y } else { 0.0 };
        let expr = format!(
            "(() => {{\
                const el = document.elementFromPoint ? document.elementFromPoint({sx}, {sy}) : null;\
                if (!el) return false;\
                const init = {{ bubbles: true, cancelable: true, composed: true, view: window, clientX: {sx}, clientY: {sy} }};\
                if (typeof PointerEvent === 'function') {{\
                    el.dispatchEvent(new PointerEvent('pointerover', Object.assign({{ pointerId: 1, pointerType: 'mouse', isPrimary: true }}, init)));\
                    el.dispatchEvent(new PointerEvent('pointermove', Object.assign({{ pointerId: 1, pointerType: 'mouse', isPrimary: true }}, init)));\
                }}\
                el.dispatchEvent(new MouseEvent('mouseover', init));\
                el.dispatchEvent(new MouseEvent('mousemove', init));\
                return true;\
            }})()"
        );
        self.eval_js(&expr).await?;
        Ok(())
    }

    pub async fn drag_points(
        &mut self,
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        steps: u32,
        duration_ms: u64,
    ) -> Result<()> {
        let _ = self
            .drag_target(None, None, from_x, from_y, to_x, to_y, steps, duration_ms)
            .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn drag_target(
        &mut self,
        from_selector: Option<&str>,
        to_selector: Option<&str>,
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        steps: u32,
        duration_ms: u64,
    ) -> Result<&'static str> {
        if self.ensure_visible_for_mouse_input().await? {
            let clamped_steps = steps.clamp(1, 100);
            let step_delay_ms = duration_ms.min(10_000) / u64::from(clamped_steps);
            self.send_command(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseMoved", "x": from_x, "y": from_y }),
            )
            .await?;
            self.send_command(
                "Input.dispatchMouseEvent",
                json!({ "type": "mousePressed", "x": from_x, "y": from_y, "button": "left", "clickCount": 1, "buttons": 1 }),
            )
            .await?;
            for i in 1..=clamped_steps {
                if step_delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(step_delay_ms)).await;
                }
                let t = f64::from(i) / f64::from(clamped_steps);
                self.send_command(
                    "Input.dispatchMouseEvent",
                    json!({
                        "type": "mouseMoved",
                        "x": from_x + (to_x - from_x) * t,
                        "y": from_y + (to_y - from_y) * t,
                        "button": "left",
                        "buttons": 1
                    }),
                )
                .await?;
            }
            self.send_command(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseReleased", "x": to_x, "y": to_y, "button": "left", "clickCount": 1, "buttons": 0 }),
            )
            .await?;
            return Ok("cdp_input");
        }

        let from_sel_json = match from_selector.map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => serde_json::to_string(s)?,
            None => "null".to_string(),
        };
        let to_sel_json = match to_selector.map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => serde_json::to_string(s)?,
            None => "null".to_string(),
        };
        let sfx = if from_x.is_finite() { from_x } else { 0.0 };
        let sfy = if from_y.is_finite() { from_y } else { 0.0 };
        let stx = if to_x.is_finite() { to_x } else { 0.0 };
        let sty = if to_y.is_finite() { to_y } else { 0.0 };
        let expr = format!(
            "(() => {{ {DEEP_QUERY_SELECTOR_JS} {DEEP_ELEMENT_FROM_POINT_JS} return ({DOM_DRAG_FALLBACK_JS})({from_sel_json}, {to_sel_json}, {sfx}, {sfy}, {stx}, {sty}); }})()"
        );
        let val = self.eval_js(&expr).await?;
        if val.get("ok").and_then(Value::as_bool) != Some(true) {
            let reason = val
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("drag source/target element not found");
            return Err(AutomationError::BrowserCdp(format!(
                "tab is hidden (visibilityState='hidden') and DOM drag fallback failed: {reason}"
            )));
        }
        Ok("dom_fallback")
    }

    pub async fn upload_files(
        &mut self,
        backend_node_id: Option<i64>,
        selector: Option<&str>,
        files: &[String],
    ) -> Result<Value> {
        self.upload_files_in_session(backend_node_id, selector, files, None)
            .await
    }

    pub(crate) async fn upload_files_in_session(
        &mut self,
        backend_node_id: Option<i64>,
        selector: Option<&str>,
        files: &[String],
        oopif_session_id: Option<&str>,
    ) -> Result<Value> {
        if files.is_empty() {
            return Err(AutomationError::InvalidArgument(
                "upload_file requires a non-empty 'files' array".to_string(),
            ));
        }
        self.enable_default_domains().await?;
        let mut resolved_object_id: Option<String> = None;
        let cdp_res = if let Some(node_id) = backend_node_id {
            self.send_scoped_command(
                oopif_session_id,
                "DOM.setFileInputFiles",
                json!({ "files": files, "backendNodeId": node_id }),
            )
            .await
        } else if let Some(sel) = selector.map(str::trim).filter(|s| !s.is_empty()) {
            let object_id = self.resolve_selector_object_id(sel).await?;
            resolved_object_id = Some(object_id.clone());
            self.send_command(
                "DOM.setFileInputFiles",
                json!({ "files": files, "objectId": object_id }),
            )
            .await
        } else {
            return Err(AutomationError::InvalidArgument(
                "upload_file requires either 'element_index' or 'selector'".to_string(),
            ));
        };

        if let Err(err) = cdp_res {
            let not_allowed = err.to_string().to_ascii_lowercase().contains("not allowed");
            if !self.is_extension_transport() || !not_allowed {
                return Err(err);
            }
            // Chromium blocks `DOM.setFileInputFiles` over `chrome.debugger.sendCommand`
            // with `-32000 Not allowed`; fall back to constructing a real `FileList` via
            // `DataTransfer` inside the target `<input type="file">`.
            let object_id = match resolved_object_id {
                Some(oid) => oid,
                None => {
                    self.resolve_target_object_id_in_session(
                        backend_node_id,
                        selector,
                        oopif_session_id,
                    )
                    .await?
                }
            };
            let mut entries = Vec::with_capacity(files.len());
            let mut total_bytes: u64 = 0;
            for raw_path in files {
                let path = Path::new(raw_path);
                let meta = std::fs::metadata(path)?;
                total_bytes = total_bytes.saturating_add(meta.len());
                if total_bytes > MAX_EXTENSION_UPLOAD_TOTAL_BYTES {
                    return Err(AutomationError::InvalidArgument(format!(
                        "upload_file total size exceeds extension native messaging limit ({} bytes)",
                        MAX_EXTENSION_UPLOAD_TOTAL_BYTES
                    )));
                }
                let bytes = std::fs::read(path)?;
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("upload.bin");
                entries.push(json!({
                    "name": name,
                    "mime": "application/octet-stream",
                    "b64": base64::engine::general_purpose::STANDARD.encode(&bytes),
                }));
            }
            let res = self
                .send_scoped_command(
                    oopif_session_id,
                    "Runtime.callFunctionOn",
                    json!({
                        "objectId": object_id,
                        "functionDeclaration": EXTENSION_UPLOAD_FILES_JS,
                        "arguments": [{ "value": entries }],
                        "returnByValue": true
                    }),
                )
                .await?;
            if let Some(exc) = res.get("exceptionDetails") {
                return Err(AutomationError::BrowserCdp(format!(
                    "upload_file DataTransfer fallback failed: {exc}"
                )));
            }
        }
        Ok(json!({ "uploaded_count": files.len(), "files": files }))
    }

    pub async fn handle_dialog(
        &mut self,
        accept: bool,
        prompt_text: Option<&str>,
    ) -> Result<Value> {
        let _ = self.drain_events(Duration::from_millis(20)).await;
        let mut params = json!({ "accept": accept });
        if let Some(text) = prompt_text {
            params["promptText"] = json!(text);
        }
        self.send_command("Page.handleJavaScriptDialog", params)
            .await?;
        let handled = self.take_pending_dialog();
        Ok(json!({ "accepted": accept, "prompt_text": prompt_text, "dialog": handled }))
    }

    pub async fn wait_for(
        &mut self,
        selector: Option<&str>,
        text: Option<&str>,
        network_idle: bool,
        timeout_ms: u64,
        interval_ms: u64,
    ) -> Result<Value> {
        let sel = selector.map(str::trim).filter(|s| !s.is_empty());
        let txt = text.filter(|s| !s.is_empty());
        if sel.is_none() && txt.is_none() && !network_idle {
            return Err(AutomationError::InvalidArgument(
                "wait_for requires at least one of 'selector', 'text', or 'network_idle'"
                    .to_string(),
            ));
        }
        let clamped_timeout = if timeout_ms == 0 {
            10_000
        } else {
            timeout_ms.clamp(100, 60_000)
        };
        let clamped_interval = if interval_ms == 0 {
            150
        } else {
            interval_ms.clamp(20, 5_000)
        };

        let start = Instant::now();
        let deadline = start + Duration::from_millis(clamped_timeout);
        let mut last_resource_count: Option<u64> = None;
        let mut stable_ticks: u32 = 0;

        loop {
            let mut sel_ok = true;
            if let Some(selector_str) = sel {
                let sel_json = serde_json::to_string(selector_str)?;
                let expr = format!(
                    "(() => {{ {DEEP_QUERY_SELECTOR_JS} return ({WAIT_FOR_SELECTOR_VISIBLE_JS})({sel_json}); }})()"
                );
                let val = self.eval_js(&expr).await?;
                sel_ok = val.as_bool() == Some(true)
                    || (val.get("found").and_then(Value::as_bool) == Some(true)
                        && val.get("visible").and_then(Value::as_bool) == Some(true));
            }
            let mut text_ok = true;
            if sel_ok {
                if let Some(needle) = txt {
                    let needle_json = serde_json::to_string(needle)?;
                    let expr = format!(
                        "Boolean(document.body && ((document.body.innerText || document.body.textContent || '').includes({needle_json})))"
                    );
                    text_ok = self.eval_js(&expr).await?.as_bool() == Some(true);
                }
            }
            let mut idle_ok = true;
            if sel_ok && text_ok && network_idle {
                let val = self
                    .eval_js("(() => ({ ready: document.readyState === 'complete', count: (window.performance && performance.getEntriesByType) ? performance.getEntriesByType('resource').length : 0 }))()")
                    .await?;
                let ready = val.get("ready").and_then(Value::as_bool).unwrap_or(true);
                let count = val.get("count").and_then(Value::as_u64).unwrap_or(0);
                if ready {
                    if last_resource_count == Some(count) {
                        stable_ticks += 1;
                    } else {
                        last_resource_count = Some(count);
                        stable_ticks = 0;
                    }
                    idle_ok = stable_ticks >= 1;
                } else {
                    stable_ticks = 0;
                    idle_ok = false;
                }
            }

            if sel_ok && text_ok && idle_ok {
                return Ok(json!({
                    "matched": true,
                    "elapsed_ms": start.elapsed().as_millis() as u64,
                    "selector": sel,
                    "text": txt,
                    "network_idle": network_idle,
                }));
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(AutomationError::BrowserCdp(format!(
                    "wait_for timed out after {clamped_timeout}ms (selector={sel:?}, text={txt:?}, network_idle={network_idle})"
                )));
            }
            tokio::time::sleep((deadline - now).min(Duration::from_millis(clamped_interval))).await;
        }
    }
}
