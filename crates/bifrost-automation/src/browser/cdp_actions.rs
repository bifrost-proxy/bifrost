use std::collections::HashSet;
use std::time::Duration;

use serde_json::{json, Value};

use crate::ax::AxSnapshot;
use crate::browser::cdp::{
    mouse_button_dom_code, normalize_console_level, quad_rect, CdpSession, DOM_CLICK_ELEMENT_JS,
};
pub use crate::browser::cdp_ax::{
    ax_nodes_contain_iframe, collect_child_frame_ids, is_interactive_ax_role, parse_cdp_ax_nodes,
    parse_cdp_ax_nodes_with_options, parse_cdp_ax_nodes_with_password_ids,
    parse_cdp_ax_nodes_with_stats, parse_cdp_ax_tree, parse_dom_snapshot_bounds, DomSnapshotBounds,
};
use crate::browser::cdp_content::{
    query_selector_deep_expr, DEEP_QUERY_SELECTOR_JS, DEFAULT_ACTION_TIMEOUT_MS,
    DEFAULT_EXTRACT_MAX_CHARS,
};
use crate::browser::cdp_dom::{
    DEEP_ELEMENT_FROM_POINT_JS, DOM_DRAG_FALLBACK_JS, VIEWPORT_RECT_DEEP_JS,
};
use crate::browser::cdp_extra::{dispatch_extra_tab_command, ResolvedElementRef};
use crate::browser::cdp_forms::SelectOptionRequest;
use crate::computer::MouseButton;
use crate::config::{AutomationError, Result};
use crate::keymap::parse_key_chord;

pub const DEFAULT_AX_MAX_DEPTH: usize = 16;
pub const DEFAULT_AX_MAX_NODES: usize = 1200;
pub const MAX_BOUNDS_ELEMENTS: usize = 500;
const MAX_CODEX_CHILD_FRAMES: usize = 8;

#[derive(Debug, Clone)]
pub struct AxCaptureOptions {
    pub max_depth: usize,
    pub max_nodes: usize,
    pub include_bounds: bool,
    pub interactive_only: bool,
}

impl Default for AxCaptureOptions {
    fn default() -> Self {
        Self {
            max_depth: DEFAULT_AX_MAX_DEPTH,
            max_nodes: DEFAULT_AX_MAX_NODES,
            include_bounds: true,
            interactive_only: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ResolvedTabIndices {
    pub element: Option<ResolvedElementRef>,
    pub from_element: Option<ResolvedElementRef>,
    pub to_element: Option<ResolvedElementRef>,
}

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
            let final_url = nav
                .get("final_url")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(url);
            let mut out = json!({ "tab_id": tab_id, "url": final_url, "result": nav });
            if let Some(title) = nav.get("title").and_then(Value::as_str) {
                out["title"] = json!(title);
            }
            if final_url != url {
                out["redirected_from"] = json!(url);
            }
            Ok(out)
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
            if let Some((u, title, _)) = session.read_page_nav_summary().await {
                res["url"] = json!(u);
                if !title.is_empty() {
                    res["title"] = json!(title);
                }
            }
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
            let format = args
                .get("format")
                .and_then(Value::as_str)
                .unwrap_or("markdown");
            let mut res = session
                .extract_content_with_format(selector, max_chars, full_page, format)
                .await?;
            res["tab_id"] = json!(tab_id);
            Ok(res)
        }
        "screenshot" => {
            let opts = crate::browser::cdp_screenshot::parse_browser_screenshot_options(args)?;
            Ok(serde_json::to_value(
                session.capture_screenshot_with_options(&opts).await?,
            )?)
        }
        "click" => {
            let button = match args
                .get("button")
                .and_then(Value::as_str)
                .unwrap_or("left")
                .trim()
                .to_ascii_lowercase()
                .as_str()
            {
                "left" | "l" => MouseButton::Left,
                "right" | "r" => MouseButton::Right,
                "middle" | "m" => MouseButton::Middle,
                other => {
                    return Err(AutomationError::InvalidArgument(format!(
                        "invalid mouse button '{other}' (expected 'left', 'right', or 'middle')"
                    )));
                }
            };
            let probed_point =
                maybe_wait_actionable(session, indices.element.as_ref(), selector, args).await?;
            let (x, y) = match probed_point {
                Some(pt) => pt,
                None => {
                    resolve_point_from_args(
                        session,
                        indices.element.as_ref(),
                        args,
                        "selector",
                        "x",
                        "y",
                    )
                    .await?
                }
            };
            let click_count = opt_u64(args, "click_count", 1).clamp(1, 3) as u32;
            let force = opt_bool(args, "force", false);
            let click = Box::pin(session.click_target(
                indices.element.as_ref(),
                selector,
                x,
                y,
                button,
                click_count,
                force,
            ))
            .await;
            let method = match click {
                Ok(method) => method,
                Err(_) if session.pending_dialog().is_some() => {
                    return Ok(json!({"tab_id":tab_id,"pending_dialog":session.pending_dialog()}))
                }
                Err(err) => return Err(err),
            };
            let _ = session.drain_events(Duration::from_millis(10)).await;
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
            if let Some(idx) = args.get("element_index").and_then(Value::as_u64) {
                clicked["element_index"] = json!(idx);
            }
            if let Some(sel) = selector {
                clicked["selector"] = json!(sel);
            }
            let mut out = json!({
                "tab_id": tab_id,
                "clicked": clicked
            });
            if let Some(dlg) = session.pending_dialog() {
                out["pending_dialog"] = json!(dlg);
            }
            Ok(out)
        }
        "hover" => {
            let probed_point =
                maybe_wait_actionable(session, indices.element.as_ref(), selector, args).await?;
            let (x, y) = match probed_point {
                Some(pt) => pt,
                None => {
                    resolve_point_from_args(
                        session,
                        indices.element.as_ref(),
                        args,
                        "selector",
                        "x",
                        "y",
                    )
                    .await?
                }
            };
            let method = Box::pin(session.hover_target(x, y, selector)).await?;
            // A hidden renderer can defer compositor input until activation.
            // DOM events reach handlers but cannot establish CSS :hover.
            if method == "dom_fallback" {
                return Ok(json!({
                    "tab_id": tab_id,
                    "status": "partial",
                    "hovered": { "x": x, "y": y, "method": method, "css_hover": "unsupported" },
                    "warning": "Only DOM events were dispatched. CSS :hover is unavailable in a hidden tab. Activate the tab and hover again if the page requires CSS :hover."
                }));
            }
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
                // Synthetic events can run page handlers without performing
                // default browser actions such as moving a range thumb.
                dragged["native_drag"] = json!("unsupported");
                return Ok(json!({
                    "tab_id": tab_id,
                    "status": "partial",
                    "dragged": dragged,
                    "warning": "Only DOM events were dispatched. Check the result before retrying. Native dragging (e.g. sliders or text selection) requires activating the tab."
                }));
            }
            Ok(json!({
                "tab_id": tab_id,
                "dragged": dragged
            }))
        }
        "type_text" => {
            let text = require_str(args, "type_text", "text")?;
            let dispatch_key_events = args
                .get("dispatch_key_events")
                .or_else(|| args.get("dispatchKeyEvents"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if indices.element.is_some() || selector.is_some() {
                maybe_wait_actionable(session, indices.element.as_ref(), selector, args).await?;
            }
            if let Some(target) = indices.element.as_ref() {
                let (oopif_sid, _) = session.ensure_oopif_context(Some(target)).await?;
                session
                    .focus_backend_node_in_session(target.backend_node_id, oopif_sid.as_deref())
                    .await?;
            } else if let Some(sel) = selector {
                session.focus_selector(sel).await?;
            }
            let mut out = json!({ "tab_id": tab_id, "typed_chars": text.chars().count() });
            if dispatch_key_events {
                let progress = session.dispatch_text(text).await?;
                out["dispatch_key_events"] = json!(true);
                out["dispatched_events"] = json!(progress.dispatched);
                out["typed_chars"] = json!(progress.completed_chars);
                if let Some(dialog) = session.pending_dialog() {
                    out["pending_dialog"] = json!(dialog);
                    out["status"] = json!("partial");
                    out["requested_chars"] = json!(text.chars().count());
                }
            } else {
                session.insert_text(text).await?;
            }
            if let Some(focused) = session.read_focused_element_preview().await {
                out["focused"] = focused;
            }
            Ok(out)
        }
        "select_text" => {
            let text = require_str(args, op, "text")?;
            let mode = args["selection_type"].as_str().unwrap_or("select");
            if text.is_empty()
                || indices.element.is_some() == selector.is_some()
                || !matches!(mode, "select" | "cursor_before" | "cursor_after")
            {
                return Err(AutomationError::InvalidArgument(
                    "select_text requires one selector or element_index, nonempty text and selection_type select, cursor_before or cursor_after".into()));
            }
            maybe_wait_actionable(session, indices.element.as_ref(), selector, args).await?;
            let (sid, _) = session
                .ensure_oopif_context(indices.element.as_ref())
                .await?;
            let options = json!({"text":text,"mode":mode,"prefix":args["prefix"].as_str().unwrap_or_default(),
                "suffix":args["suffix"].as_str().unwrap_or_default()});
            let detail = session
                .select_text_in_session(
                    indices.element.as_ref().map(|e| e.backend_node_id),
                    selector,
                    options,
                    sid.as_deref(),
                )
                .await?;
            Ok(json!({"tab_id":tab_id,"selection_type":mode,"detail":detail}))
        }
        "set_value" => {
            let value = require_str(args, "set_value", "value")?;
            if indices.element.is_none() && selector.is_none() {
                return Err(AutomationError::InvalidArgument(
                    "set_value requires 'element_index' or 'selector'".to_string(),
                ));
            }
            maybe_wait_actionable(session, indices.element.as_ref(), selector, args).await?;
            let (oopif_sid, _) = session
                .ensure_oopif_context(indices.element.as_ref())
                .await?;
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
            let values: Vec<String> = args
                .get("values")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let labels: Vec<String> = args
                .get("labels")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let indices_arg: Vec<usize> = args
                .get("indices")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_u64)
                        .map(|v| v as usize)
                        .collect()
                })
                .unwrap_or_default();
            let additive = opt_bool(args, "additive", false);
            let req = SelectOptionRequest {
                value: opt_val,
                label: opt_label,
                index: opt_index,
                values,
                labels,
                indices: indices_arg,
                additive,
            };
            if !req.has_selection() {
                return Err(AutomationError::InvalidArgument(
                    "select_option requires one of 'value', 'label', 'index', 'values', 'labels', or 'indices'".to_string(),
                ));
            }
            let _ =
                maybe_wait_actionable(session, indices.element.as_ref(), selector, args).await?;
            let (oopif_sid, _) = session
                .ensure_oopif_context(indices.element.as_ref())
                .await?;
            let res = session
                .select_options_in_session(
                    indices.element.as_ref().map(|t| t.backend_node_id),
                    selector,
                    req,
                    oopif_sid.as_deref(),
                )
                .await?;
            let mut out = json!({
                "tab_id": tab_id,
                "selected_value": res["selected_value"],
                "selected_label": res["selected_label"],
                "selected_index": res["selected_index"],
            });
            for key in [
                "selected_values",
                "selected_labels",
                "selected_indices",
                "multiple",
            ] {
                if let Some(v) = res.get(key) {
                    out[key] = v.clone();
                }
            }
            Ok(out)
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
            let (oopif_sid, _) = session
                .ensure_oopif_context(indices.element.as_ref())
                .await?;
            let res = session
                .upload_files_in_session(
                    indices.element.as_ref().map(|t| t.backend_node_id),
                    selector,
                    &files,
                    oopif_sid.as_deref(),
                )
                .await?;
            let mut out = json!({
                "tab_id": tab_id,
                "uploaded_count": res["uploaded_count"],
                "files": res["files"],
            });
            if let Some(method) = res.get("method") {
                out["method"] = method.clone();
            }
            Ok(out)
        }
        "press_key" => {
            let key = require_str(args, "press_key", "key")?;
            let chord = parse_key_chord(key)?;
            if let Some(target) = indices.element.as_ref() {
                let (oopif_sid, _) = session.ensure_oopif_context(Some(target)).await?;
                session
                    .focus_backend_node_in_session(target.backend_node_id, oopif_sid.as_deref())
                    .await?;
            } else if let Some(sel) = selector {
                session.focus_selector(sel).await?;
            }
            session.press_key(&chord).await?;
            let _ = session.drain_events(Duration::from_millis(10)).await;
            let mut out = json!({ "tab_id": tab_id, "pressed": key });
            if let Some(dlg) = session.pending_dialog() {
                out["pending_dialog"] = json!(dlg);
            } else if let Some(focused) = session.read_focused_element_preview().await {
                out["focused"] = focused;
            }
            Ok(out)
        }
        "scroll" => {
            let has_explicit_target = indices.element.is_some()
                || selector.is_some()
                || args.get("x").is_some_and(|v| !v.is_null())
                || args.get("y").is_some_and(|v| !v.is_null());
            let (x, y) = if has_explicit_target {
                resolve_point_from_args(
                    session,
                    indices.element.as_ref(),
                    args,
                    "selector",
                    "x",
                    "y",
                )
                .await?
            } else {
                (300.0, 300.0)
            };
            let amount = args
                .get("amount")
                .and_then(Value::as_f64)
                .unwrap_or(400.0)
                .abs();
            let (dx, dy) = match args
                .get("direction")
                .and_then(Value::as_str)
                .unwrap_or("down")
                .trim()
                .to_ascii_lowercase()
                .as_str()
            {
                "up" | "u" => (0.0, -amount),
                "down" | "d" => (0.0, amount),
                "left" | "l" => (-amount, 0.0),
                "right" | "r" => (amount, 0.0),
                other => {
                    return Err(AutomationError::InvalidArgument(format!(
                        "invalid scroll direction '{other}' (expected 'up', 'down', 'left', or 'right')"
                    )));
                }
            };
            let scrolled = session.scroll_with_feedback(x, y, dx, dy).await?;
            Ok(json!({
                "tab_id": tab_id,
                "scrolled": scrolled,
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
        "inspect_style" => {
            session
                .inspect_style(tab_id, args, indices.element.as_ref())
                .await
        }
        "console" => {
            let clear = opt_bool(args, "clear", false);
            let level_filter = args
                .get("level")
                .and_then(Value::as_str)
                .map(normalize_console_level);
            let query_filter = args
                .get("query")
                .or_else(|| args.get("contains"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            let since_ms = args.get("since_ms").and_then(Value::as_u64);
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|v| (v as usize).clamp(1, 500));
            let cursor = args
                .get("cursor")
                .and_then(|v| {
                    v.as_u64()
                        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                })
                .unwrap_or(0) as usize;
            let _ = session.drain_events(Duration::from_millis(30)).await;
            let matched: Vec<_> = session
                .console_messages()
                .iter()
                .filter(|m| {
                    level_filter
                        .as_deref()
                        .map(|w| m.level == w)
                        .unwrap_or(true)
                })
                .filter(|m| since_ms.map(|s| m.timestamp_ms >= s).unwrap_or(true))
                .filter(|m| {
                    query_filter
                        .as_deref()
                        .map(|q| {
                            m.text.to_ascii_lowercase().contains(q)
                                || m.url
                                    .as_deref()
                                    .map(|u| u.to_ascii_lowercase().contains(q))
                                    .unwrap_or(false)
                        })
                        .unwrap_or(true)
                })
                .cloned()
                .collect();
            let total_matched = matched.len();
            let messages: Vec<_> = match limit {
                Some(lim) => matched.into_iter().skip(cursor).take(lim).collect(),
                None => matched.into_iter().skip(cursor).collect(),
            };
            let returned = messages.len();
            let next_cursor = (cursor + returned < total_matched).then_some(cursor + returned);
            let capture_window = session.capture_window_json();
            let pending_dialog = session.pending_dialog().cloned();
            let downloads: Vec<_> = session.downloads().iter().cloned().collect();
            if clear {
                session.clear_console();
            }
            let mut out = json!({
                "tab_id": tab_id,
                "total_matched": total_matched,
                "returned": returned,
                "truncated": next_cursor.is_some(),
                "next_cursor": next_cursor,
                "messages": messages,
                "capture_window": capture_window,
                "pending_dialog": pending_dialog,
                "downloads": downloads,
            });
            if !session.event_stream_supported {
                out["event_stream_supported"] = json!(false);
                out["warning"] = json!(
                    "Current browser bridge mode does not push CDP console/network events; use Direct CDP (`bifrost browser launch --isolated-profile`) or Bifrost unpacked extension for live console capture."
                );
            }
            if !session.disabled_domains.is_empty() {
                out["disabled_domains"] = json!(session.disabled_domains);
            }
            Ok(out)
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
            let result = if matches!(method, "Page.reload" | "Page.navigate") {
                session.send_crash_recovery_cdp(method, params).await?
            } else {
                session.send_command(method, params).await?
            };
            Ok(json!({ "tab_id": tab_id, "method": method, "result": result }))
        }
        "set_viewport" | "print_pdf" | "wait_for_response" | "history" | "network"
        | "network_detail" | "diagnose" | "perf" | "emulate" => {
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
) -> Result<Option<(f64, f64)>> {
    if !opt_bool(args, "auto_wait", true) {
        return Ok(None);
    }
    if target.is_none() && selector.is_none() {
        return Ok(None);
    }
    let timeout_ms = opt_u64(args, "action_timeout_ms", DEFAULT_ACTION_TIMEOUT_MS);
    let force = opt_bool(args, "force", false);
    let (oopif_sid, offset) = session.ensure_oopif_context(target).await?;
    let probed = session
        .ensure_actionable_point_with_frame_info(
            target.map(|t| t.backend_node_id),
            selector,
            timeout_ms,
            force,
            oopif_sid.as_deref(),
        )
        .await?;
    let Some(probed) = probed else {
        return Ok(None);
    };
    if let (Some(_), Some(tid)) = (
        oopif_sid.as_deref(),
        target.and_then(ResolvedElementRef::oopif_target_id),
    ) {
        let final_offset = session.refresh_oopif_offset(tid, false).await?;
        return Ok(Some((
            probed.click_point.0 + final_offset.0,
            probed.click_point.1 + final_offset.1,
        )));
    }
    if probed.reached_top == Some(false) {
        if let Some(fid) = target.and_then(|t| t.frame_id.as_deref()) {
            let final_offset = session
                .resolve_child_frame_viewport_offset(fid, false)
                .await?;
            let (bx, by) = probed.local_point.unwrap_or(probed.click_point);
            return Ok(Some((bx + final_offset.0, by + final_offset.1)));
        }
    }
    Ok(Some((
        probed.click_point.0 + offset.0,
        probed.click_point.1 + offset.1,
    )))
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
        let (oopif_sid, offset) = session.ensure_oopif_context(Some(t)).await?;
        return session
            .resolve_backend_node_center_in_session(
                t.backend_node_id,
                oopif_sid.as_deref(),
                t.frame_id.as_deref(),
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

        let main_res = self.fetch_ax_tree_with_fallback(None, depth).await?;
        let main_nodes = main_res
            .get("nodes")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        // Capture a single O(1) DOMSnapshot upfront when bounds are requested. It supplies
        // viewport bounds, DOM `<input type="password">` backendNodeIds for redaction, and
        // the same-process frame list in one CDP round-trip.
        let dom_snapshot = if opts.include_bounds {
            self.capture_dom_snapshot_bounds().await?
        } else {
            None
        };
        let empty_password_ids = HashSet::new();
        let password_backend_ids = dom_snapshot
            .as_ref()
            .map(|snap| &snap.password_backend_ids)
            .unwrap_or(&empty_password_ids);

        let (mut elements, mut omitted_nodes) = parse_cdp_ax_nodes_with_options(
            main_nodes,
            None,
            max_nodes,
            1,
            password_backend_ids,
            opts.interactive_only,
        );
        let mut skipped_frames: Vec<String> = Vec::new();

        if elements.len() < max_nodes {
            let mut known_frame_ids = HashSet::new();
            let (root_frame_id, child_fids) = if !self.supports_oopif_sessions() {
                if let Some(ref snap) = dom_snapshot {
                    (snap.root_frame_id.clone(), snap.child_frame_ids.clone())
                } else if !self.event_stream_supported
                    && omitted_nodes == 0
                    && !ax_nodes_contain_iframe(main_nodes)
                {
                    (None, Vec::new())
                } else {
                    self.fetch_frame_tree_ids().await?
                }
            } else {
                self.fetch_frame_tree_ids().await?
            };
            if let Some(root_id) = root_frame_id {
                known_frame_ids.insert(root_id);
            }
            let max_child_frames = if self.event_stream_supported {
                usize::MAX
            } else {
                MAX_CODEX_CHILD_FRAMES
            };
            for (frame_idx, fid) in child_fids.into_iter().enumerate() {
                if frame_idx >= max_child_frames {
                    known_frame_ids.insert(fid.clone());
                    if skipped_frames.len() < 5 {
                        skipped_frames.push(format!("{fid}:frame_limit"));
                    }
                    continue;
                }
                if elements.len() >= max_nodes {
                    known_frame_ids.insert(fid.clone());
                    if skipped_frames.len() < 5 {
                        skipped_frames.push(format!("{fid}:max_nodes"));
                    }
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
                        known_frame_ids.insert(fid.clone());
                        let nodes = res
                            .get("nodes")
                            .and_then(Value::as_array)
                            .map(Vec::as_slice)
                            .unwrap_or(&[]);
                        let (parsed, om) = parse_cdp_ax_nodes_with_options(
                            nodes,
                            Some(&fid),
                            remaining,
                            next_idx,
                            password_backend_ids,
                            opts.interactive_only,
                        );
                        omitted_nodes = omitted_nodes.saturating_add(om);
                        elements.extend(parsed);
                    }
                    Err(_) if !self.is_broken() => {
                        if skipped_frames.len() < 5 {
                            skipped_frames.push(format!("{fid}:ax_unavailable"));
                        }
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            }
            if elements.len() < max_nodes && self.supports_oopif_sessions() {
                let remaining = max_nodes - elements.len();
                let next_idx = elements.len() + 1;
                let oopif_nodes = self
                    .collect_oopif_ax_elements(
                        &known_frame_ids,
                        depth,
                        remaining,
                        next_idx,
                        opts.include_bounds,
                        opts.interactive_only,
                    )
                    .await?;
                elements.extend(oopif_nodes);
            }
        }

        let bounds_omitted = if opts.include_bounds {
            self.populate_ax_element_bounds(&mut elements, dom_snapshot.as_ref())
                .await?
        } else {
            0
        };

        let focused_element = elements.iter().find(|e| e.focused).map(|e| e.index);
        let truncated = omitted_nodes > 0;
        Ok(AxSnapshot {
            title,
            url,
            app: None,
            focused_element,
            elements,
            truncated,
            truncated_reason: truncated.then(|| "max_nodes".to_string()),
            omitted_nodes: (omitted_nodes > 0).then_some(omitted_nodes),
            bounds_omitted: (bounds_omitted > 0).then_some(bounds_omitted),
            skipped_frames,
        })
    }

    pub(crate) async fn fetch_ax_tree_with_fallback(
        &mut self,
        frame_id: Option<&str>,
        depth: usize,
    ) -> Result<Value> {
        let mut params = json!({ "depth": depth });
        if let Some(fid) = frame_id {
            params["frameId"] = json!(fid);
        }
        match self
            .send_command("Accessibility.getFullAXTree", params)
            .await
        {
            Ok(val) => Ok(val),
            Err(err) if !self.is_broken() && depth > 1 && is_oversized_ax_error(&err) => {
                for fallback_depth in [depth.min(4), 2, 1] {
                    if fallback_depth >= depth {
                        continue;
                    }
                    let mut retry_params = json!({ "depth": fallback_depth });
                    if let Some(fid) = frame_id {
                        retry_params["frameId"] = json!(fid);
                    }
                    if let Ok(val) = self
                        .send_command("Accessibility.getFullAXTree", retry_params)
                        .await
                    {
                        return Ok(val);
                    }
                    if self.is_broken() {
                        break;
                    }
                }
                Err(err)
            }
            Err(err) => Err(err),
        }
    }

    async fn capture_dom_snapshot_bounds(&mut self) -> Result<Option<DomSnapshotBounds>> {
        match self
            .send_command(
                "DOMSnapshot.captureSnapshot",
                json!({
                    "computedStyles": [],
                    "includePaintOrder": false,
                    "includeDOMRects": false
                }),
            )
            .await
        {
            Ok(val) => Ok(parse_dom_snapshot_bounds(&val)),
            Err(_) if !self.is_broken() => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn fetch_frame_tree_ids(&mut self) -> Result<(Option<String>, Vec<String>)> {
        match self.send_command("Page.getFrameTree", json!({})).await {
            Ok(frame_tree) => {
                let root_id = frame_tree
                    .pointer("/frameTree/frame/id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let child_fids = collect_child_frame_ids(&frame_tree);
                Ok((root_id, child_fids))
            }
            Err(_) if !self.is_broken() => Ok((None, Vec::new())),
            Err(e) => Err(e),
        }
    }

    async fn populate_ax_element_bounds(
        &mut self,
        elements: &mut [crate::ax::AxElement],
        dom_snapshot: Option<&DomSnapshotBounds>,
    ) -> Result<usize> {
        let mut bounds_omitted = 0usize;
        let mut fetched = 0usize;
        for el in elements {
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
            let Some(node_id) = el.backend_id.as_deref().and_then(|s| s.parse::<i64>().ok()) else {
                continue;
            };
            if fetched >= MAX_BOUNDS_ELEMENTS {
                bounds_omitted = bounds_omitted.saturating_add(1);
                continue;
            }
            if let Some(snap) = dom_snapshot {
                fetched += 1;
                if let Some(rect) = snap.bounds_by_backend_id.get(&node_id) {
                    el.bounds = Some(rect.clone());
                }
                continue;
            }
            // Fallback when DOMSnapshot.captureSnapshot is unsupported:
            // under CodexCompat (!event_stream_supported), avoid serial N+1 DOM.getBoxModel
            // storms (~3s/call when throttled) and degrade gracefully by omitting bounds.
            if !self.event_stream_supported {
                bounds_omitted = bounds_omitted.saturating_add(1);
                continue;
            }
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
        Ok(bounds_omitted)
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
            if let Some(object_id) = self
                .resolve_closed_shadow_selector_object_id(selector)
                .await?
            {
                return Ok(object_id);
            }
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
            if let Some(object_id) = self
                .resolve_closed_shadow_selector_object_id(selector)
                .await?
            {
                if let Some(pt) = self.resolve_object_viewport_center(&object_id).await? {
                    return Ok(pt);
                }
                return Err(AutomationError::BrowserCdp(format!(
                    "failed to compute bounding rect center for selector '{selector}'"
                )));
            }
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
                    "functionDeclaration": "function() { const el = (this && this.nodeType === 3) ? this.parentElement : this; if (!el) return; if (typeof el.scrollIntoView === 'function') el.scrollIntoView({ block: 'center', inline: 'center' }); if (typeof el.focus === 'function') el.focus(); }",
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
            match self
                .try_dom_click_element(target, selector, x, y, btn_code, count)
                .await
            {
                Ok(None) => return Ok("dom_force"),
                Ok(Some(reason)) => {
                    return Err(AutomationError::NotFound(format!(
                        "force click failed: {reason}"
                    )));
                }
                Err(err) => return Err(err),
            }
        }
        if !self.is_document_hidden().await? {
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

        match self
            .dispatch_dom_click_at_point(x, y, button, click_count)
            .await
        {
            Ok(_) => Ok("dom_fallback"),
            Err(err)
                if !self.is_broken()
                    && err
                        .to_string()
                        .to_ascii_lowercase()
                        .contains("cross-origin iframe") =>
            {
                if self
                    .send_command("Page.bringToFront", json!({}))
                    .await
                    .is_ok()
                    && !self.is_document_hidden().await?
                {
                    self.dispatch_cdp_mouse_click(x, y, button, click_count)
                        .await?;
                    return Ok("cdp_input");
                }
                Err(err)
            }
            Err(err) => Err(err),
        }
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
            let (oopif_sid, mut offset) = self.ensure_oopif_context(Some(el_ref)).await?;
            if oopif_sid.is_none() {
                if let Some(fid) = el_ref.frame_id.as_deref() {
                    if let Ok(frame_off) =
                        self.resolve_child_frame_viewport_offset(fid, false).await
                    {
                        offset = frame_off;
                    }
                }
            }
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
            if reason == "selector not found" {
                if let Some(object_id) = self.resolve_closed_shadow_selector_object_id(sel).await? {
                    return self
                        .click_object_dom(&object_id, sx, sy, btn_code, count)
                        .await;
                }
            }
            return Ok(Some(reason));
        }
        Ok(Some("target element not found".to_string()))
    }

    pub async fn hover_point(&mut self, x: f64, y: f64) -> Result<()> {
        let _ = self.hover_point_with_method(x, y).await?;
        Ok(())
    }

    pub(crate) async fn hover_point_with_method(&mut self, x: f64, y: f64) -> Result<&'static str> {
        self.hover_target(x, y, None).await
    }

    async fn hover_target(
        &mut self,
        x: f64,
        y: f64,
        selector: Option<&str>,
    ) -> Result<&'static str> {
        if !self.is_document_hidden().await? {
            self.send_command(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseMoved", "x": x, "y": y }),
            )
            .await?;
            return Ok("cdp_input");
        }
        let sx = if x.is_finite() { x } else { 0.0 };
        let sy = if y.is_finite() { y } else { 0.0 };
        let body = format!(
            "{DEEP_ELEMENT_FROM_POINT_JS} {VIEWPORT_RECT_DEEP_JS}\
                let hit = deepElementFromPoint(document, {sx}, {sy});\
                if (src) {{\
                    const top = getViewportRectDeep(src), local = src.getBoundingClientRect();\
                    hit = {{el:src, x:{sx} - top.left + local.left, y:{sy} - top.top + local.top}};\
                }}\
                if (!hit) return false;\
                const el = hit.el, view = el.ownerDocument.defaultView;\
                const init = {{ bubbles: true, cancelable: true, composed: true, view, clientX: hit.x, clientY: hit.y }};\
                if (typeof view.PointerEvent === 'function') {{\
                    const pointer = {{ ...init, pointerId: 1, pointerType: 'mouse', isPrimary: true }};\
                    el.dispatchEvent(new view.PointerEvent('pointerover', pointer));\
                    el.dispatchEvent(new view.PointerEvent('pointermove', pointer));\
                }}\
                el.dispatchEvent(new view.MouseEvent('mouseover', init));\
                el.dispatchEvent(new view.MouseEvent('mousemove', init));\
                return true;\
            "
        );
        let ok = self
            .run_pointer_fallback(selector, None, &body)
            .await?
            .as_bool()
            == Some(true);
        if !ok {
            return Err(AutomationError::NotFound(format!(
                "tab is hidden and DOM hover fallback found no element at ({sx}, {sy})"
            )));
        }
        Ok("dom_fallback")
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
        if !self.is_document_hidden().await? {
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
                let cur_x = from_x + (to_x - from_x) * t;
                let cur_y = from_y + (to_y - from_y) * t;
                if let Err(err) = self
                    .send_command(
                        "Input.dispatchMouseEvent",
                        json!({
                            "type": "mouseMoved",
                            "x": cur_x,
                            "y": cur_y,
                            "button": "left",
                            "buttons": 1
                        }),
                    )
                    .await
                {
                    let _ = self
                        .send_command(
                            "Input.dispatchMouseEvent",
                            json!({ "type": "mouseReleased", "x": cur_x, "y": cur_y, "button": "left", "clickCount": 1, "buttons": 0 }),
                        )
                        .await;
                    return Err(err);
                }
            }
            self.send_command(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseReleased", "x": to_x, "y": to_y, "button": "left", "clickCount": 1, "buttons": 0 }),
            )
            .await?;
            return Ok("cdp_input");
        }

        let sfx = if from_x.is_finite() { from_x } else { 0.0 };
        let sfy = if from_y.is_finite() { from_y } else { 0.0 };
        let stx = if to_x.is_finite() { to_x } else { 0.0 };
        let sty = if to_y.is_finite() { to_y } else { 0.0 };
        let body = format!(
            "{DEEP_ELEMENT_FROM_POINT_JS} return ({DOM_DRAG_FALLBACK_JS})(src, dst, {sfx}, {sfy}, {stx}, {sty});"
        );
        let val = self
            .run_pointer_fallback(from_selector, to_selector, &body)
            .await?;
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
        let pending = self.pending_dialog().cloned();
        self.send_command("Page.handleJavaScriptDialog", params)
            .await?;
        let handled = self.take_pending_dialog().or(pending);
        Ok(json!({ "accepted": accept, "prompt_text": prompt_text, "dialog": handled }))
    }
}

pub(crate) fn is_oversized_ax_error(err: &AutomationError) -> bool {
    let lower = err.to_string().to_ascii_lowercase();
    lower.contains("message too long")
        || lower.contains("space limit exceeded")
        || lower.contains("frame too large")
        || lower.contains("too large")
}
