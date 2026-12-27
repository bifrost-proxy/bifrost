use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::ax::truncate_inline;
use crate::browser::cdp::CdpSession;
use crate::browser::cdp_dom::{DEEP_QUERY_SELECTOR_JS, WAIT_FOR_SELECTOR_VISIBLE_JS};
use crate::browser::BrowserStatusReport;
use crate::config::{AutomationError, Result};

/// Parses a CDP `exceptionDetails` object into a compact, high-signal structured error
/// without dumping internal `scriptId` / `objectId` noise.
pub(crate) fn format_cdp_js_exception(prefix: &str, exc: &Value) -> AutomationError {
    let class_name = exc
        .pointer("/exception/className")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let description = exc
        .pointer("/exception/description")
        .and_then(Value::as_str)
        .or_else(|| exc.pointer("/exception/value").and_then(Value::as_str))
        .or_else(|| exc.get("text").and_then(Value::as_str))
        .unwrap_or("Uncaught JavaScript exception");

    let first_line = description.lines().next().unwrap_or(description).trim();
    let line = exc.get("lineNumber").and_then(Value::as_u64);
    let col = exc.get("columnNumber").and_then(Value::as_u64);

    let stack_frames: Vec<String> = exc
        .pointer("/stackTrace/callFrames")
        .and_then(Value::as_array)
        .map(|frames| {
            frames
                .iter()
                .take(5)
                .map(|f| {
                    let fname = f
                        .get("functionName")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("<anonymous>");
                    let url = f.get("url").and_then(Value::as_str).unwrap_or("");
                    let l = f.get("lineNumber").and_then(Value::as_u64).unwrap_or(0) + 1;
                    let c = f.get("columnNumber").and_then(Value::as_u64).unwrap_or(0) + 1;
                    if url.is_empty() {
                        format!("at {fname} (<eval>:{l}:{c})")
                    } else {
                        format!("at {fname} ({}:{l}:{c})", truncate_inline(url, 80))
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    let mut details = serde_json::Map::new();
    if let Some(cls) = class_name {
        details.insert("name".to_string(), json!(cls));
    }
    if let Some(l) = line {
        details.insert("line".to_string(), json!(l + 1));
    }
    if let Some(c) = col {
        details.insert("column".to_string(), json!(c + 1));
    }
    if !stack_frames.is_empty() {
        details.insert("stack".to_string(), json!(stack_frames.join("\n")));
    }

    AutomationError::coded(
        "JS_EVAL_ERROR",
        "browser_cdp",
        format!("{prefix}: {}", truncate_inline(first_line, 240)),
        "Fix the JavaScript expression or CSS selector and retry.",
        false,
        (!details.is_empty()).then_some(Value::Object(details)),
    )
}

/// Builds a compact (~450-650 B) browser status payload by default; emits the full
/// `BrowserStatusReport` only when `verbose == true`.
pub(crate) fn build_compact_browser_status(
    report: &BrowserStatusReport,
    claimed_tabs: &[String],
    headless: bool,
    verbose: bool,
) -> Result<Value> {
    let headless = crate::browser::discovery::is_headless_signature(
        report.browser_version.as_deref(),
        report.user_agent.as_deref(),
    ) || headless;
    if verbose {
        let mut val = serde_json::to_value(report)?;
        if let Some(obj) = val.as_object_mut() {
            obj.insert("claimed_tabs".to_string(), json!(claimed_tabs));
            obj.insert("headless".to_string(), json!(headless));
        }
        return Ok(val);
    }

    let mut obj = serde_json::Map::new();
    obj.insert("enabled".to_string(), json!(report.enabled));
    obj.insert("connected".to_string(), json!(report.connected));
    obj.insert("connection_mode".to_string(), json!(report.connection_mode));
    obj.insert("endpoint".to_string(), json!(report.endpoint));
    if let Some(ver) = &report.browser_version {
        obj.insert("browser_version".to_string(), json!(ver));
    }
    obj.insert("open_tabs".to_string(), json!(report.open_tabs));
    obj.insert("headless".to_string(), json!(headless));
    if !claimed_tabs.is_empty() {
        obj.insert("claimed_tabs".to_string(), json!(claimed_tabs));
    }
    if !report.connected {
        obj.insert("setup_guidance".to_string(), json!(report.setup_guidance));
        obj.insert(
            "installed_browsers".to_string(),
            json!(report
                .installed_browsers
                .iter()
                .map(|b| b.name.as_str())
                .collect::<Vec<_>>()),
        );
    }
    if report.extension.bridge_connected {
        obj.insert(
            "extension_mode".to_string(),
            json!(report.extension.bridge_mode),
        );
    }
    Ok(Value::Object(obj))
}

impl CdpSession {
    pub(crate) async fn read_page_nav_summary(&mut self) -> Option<(String, String, String)> {
        if self.pending_dialog().is_some() || self.is_broken() {
            return None;
        }
        let val = self
            .eval_js(
                "({url:location.href||'',title:document.title||'',ready:document.readyState||''})",
            )
            .await
            .ok()?;
        let url = val.get("url").and_then(Value::as_str)?.to_string();
        let title = val
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let ready = val
            .get("ready")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        Some((url, title, ready))
    }

    pub(crate) async fn read_viewport_metrics(&mut self) -> Option<(f64, f64, f64)> {
        if self.pending_dialog().is_some() || self.is_broken() {
            return None;
        }
        let val = self
            .eval_js(
                "({w:window.innerWidth||0,h:window.innerHeight||0,dpr:window.devicePixelRatio||1})",
            )
            .await
            .ok()?;
        let w = val.get("w").and_then(Value::as_f64)?;
        let h = val.get("h").and_then(Value::as_f64)?;
        let dpr = val.get("dpr").and_then(Value::as_f64).unwrap_or(1.0);
        (w > 0.0 && h > 0.0 && dpr > 0.0).then_some((w, h, dpr))
    }

    pub(crate) async fn read_focused_element_preview(&mut self) -> Option<Value> {
        if self.pending_dialog().is_some() || self.is_broken() {
            return None;
        }
        let val = self
            .eval_js(
                "(() => {\
                    let el = document.activeElement;\
                    while (el && el.shadowRoot && el.shadowRoot.activeElement) el = el.shadowRoot.activeElement;\
                    if (!el || el === document.body || el === document.documentElement) return null;\
                    const tag = (el.tagName || '').toLowerCase();\
                    const val = typeof el.value === 'string' ? el.value : (el.isContentEditable ? (el.textContent || '') : null);\
                    return { tag, id: el.id || null, value: val };\
                })()",
            )
            .await
            .ok()?;
        let obj = val.as_object()?;
        let mut out = serde_json::Map::new();
        if let Some(tag) = obj.get("tag").and_then(Value::as_str) {
            out.insert("tag".to_string(), json!(tag));
        }
        if let Some(id) = obj
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            out.insert("id".to_string(), json!(id));
        }
        if let Some(v) = obj.get("value").and_then(Value::as_str) {
            out.insert("value_preview".to_string(), json!(truncate_inline(v, 80)));
        }
        Some(Value::Object(out))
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
        let mut last_sel_found = false;
        let mut last_sel_visible = false;
        let mut last_ready_state: Option<String> = None;

        loop {
            let mut sel_ok = true;
            if let Some(selector_str) = sel {
                let sel_json = serde_json::to_string(selector_str)?;
                let expr = format!(
                    "(() => {{ {DEEP_QUERY_SELECTOR_JS} return ({WAIT_FOR_SELECTOR_VISIBLE_JS})({sel_json}); }})()"
                );
                let val = self.eval_js(&expr).await?;
                if let Some(b) = val.as_bool() {
                    last_sel_found = b;
                    last_sel_visible = b;
                    sel_ok = b;
                } else {
                    last_sel_found = val.get("found").and_then(Value::as_bool).unwrap_or(false);
                    last_sel_visible = val.get("visible").and_then(Value::as_bool).unwrap_or(false);
                    sel_ok = last_sel_found && last_sel_visible;
                }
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
                    .eval_js("(() => ({ ready: document.readyState === 'complete', readyState: document.readyState || '', count: (window.performance && performance.getEntriesByType) ? performance.getEntriesByType('resource').length : 0 }))()")
                    .await?;
                let ready = val.get("ready").and_then(Value::as_bool).unwrap_or(true);
                if let Some(rs) = val.get("readyState").and_then(Value::as_str) {
                    last_ready_state = Some(rs.to_string());
                }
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
                let _ = self.drain_events(Duration::from_millis(10)).await;
                let summary = self.read_page_nav_summary().await;
                let pending_dialog = self.pending_dialog().cloned();
                let mut details = serde_json::Map::new();
                if let Some(s) = sel {
                    details.insert("selector".to_string(), json!(s));
                    details.insert("selector_found".to_string(), json!(last_sel_found));
                    details.insert("selector_visible".to_string(), json!(last_sel_visible));
                }
                if let Some(t) = txt {
                    details.insert("text".to_string(), json!(truncate_inline(t, 80)));
                }
                if network_idle {
                    details.insert("network_idle".to_string(), json!(true));
                }
                if let Some((u, title, rs)) = summary {
                    details.insert("url".to_string(), json!(u));
                    if !title.is_empty() {
                        details.insert("title".to_string(), json!(truncate_inline(&title, 80)));
                    }
                    details.insert("ready_state".to_string(), json!(rs));
                } else if let Some(rs) = last_ready_state {
                    details.insert("ready_state".to_string(), json!(rs));
                }
                if let Some(dlg) = &pending_dialog {
                    details.insert("pending_dialog".to_string(), json!(dlg));
                }
                let hint = if pending_dialog.is_some() {
                    "A JS dialog is blocking the page; call `browser handle-dialog` first."
                } else if sel.is_some() && last_sel_found && !last_sel_visible {
                    "Selector exists in DOM but is hidden (display:none/visibility:hidden/zero size); expand/reveal it or inspect `browser state`."
                } else {
                    "Call `browser state` to inspect current DOM/URL or increase `timeout_ms`."
                };
                return Err(AutomationError::coded(
                    "WAIT_TIMEOUT",
                    "timeout",
                    format!(
                        "wait_for timed out after {clamped_timeout}ms (selector={sel:?}, text={txt:?}, network_idle={network_idle})"
                    ),
                    hint,
                    true,
                    Some(Value::Object(details)),
                ));
            }
            tokio::time::sleep((deadline - now).min(Duration::from_millis(clamped_interval))).await;
        }
    }
}
