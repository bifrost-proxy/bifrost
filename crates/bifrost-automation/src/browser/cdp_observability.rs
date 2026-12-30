use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::ax::truncate_inline;
use crate::browser::cdp::CdpSession;
use crate::browser::cdp_dom::{DEEP_QUERY_SELECTOR_JS, ELEMENT_VISIBLE_FN_JS};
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
pub(crate) const DEFAULT_TAB_OP_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const MAX_TAB_OP_TIMEOUT: Duration = Duration::from_secs(120);
pub(crate) const MIN_TAB_OP_TIMEOUT: Duration = Duration::from_millis(500);
pub(crate) const SESSION_RETRY_MAX_ELAPSED: Duration = Duration::from_secs(10);

pub(crate) fn is_timeout_error(err: &AutomationError) -> bool {
    let lower = err.to_string().to_ascii_lowercase();
    lower.contains("timed out") || lower.contains("timeout")
}

/// Derives an overall wall-clock deadline for a single tab operation (including waiting for
/// `tab_lock` and executing CDP calls) so a stuck command cannot monopolize `tab_lock`.
pub(crate) fn tab_op_timeout_for(op: &str, args: &Value) -> Duration {
    let explicit_ms = args
        .get("timeout_ms")
        .or_else(|| args.get("timeoutMs"))
        .or_else(|| (op == "downloads").then(|| args.get("wait_ms")).flatten())
        .and_then(Value::as_u64)
        .filter(|ms| *ms > 0);

    let is_wait_op = matches!(
        op,
        "navigate"
            | "reload"
            | "wait_for"
            | "wait_for_response"
            | "downloads"
            | "click"
            | "hover"
            | "drag"
            | "type_text"
            | "select_text"
            | "set_value"
            | "select_option"
            | "upload_file"
    );
    if is_wait_op {
        match explicit_ms {
            Some(ms) => Duration::from_millis(ms.saturating_add(15_000))
                .clamp(Duration::from_secs(5), MAX_TAB_OP_TIMEOUT),
            None => DEFAULT_TAB_OP_TIMEOUT,
        }
    } else {
        match explicit_ms {
            Some(ms) => Duration::from_millis(ms).clamp(MIN_TAB_OP_TIMEOUT, MAX_TAB_OP_TIMEOUT),
            None => DEFAULT_TAB_OP_TIMEOUT,
        }
    }
}

/// Decides whether `with_tab_session_opts` should reconnect (`force_attach = true`) and replay
/// `op` once after `session.is_broken()`.
///
/// Prevents retry amplification where an already-slow or timed-out operation (for example a
/// 20s `state` failing with `Debugger unattached`) would blindly force-attach and re-run from
/// scratch, doubling latency to 40s+ and starving `tab_lock`.
pub(crate) fn should_retry_broken_session(
    was_cached: bool,
    is_extension_transport: bool,
    did_fresh_attach: bool,
    err: &AutomationError,
    op_elapsed: Duration,
    remaining_budget: Duration,
    op_timeout: Duration,
) -> bool {
    if is_timeout_error(err) || err.error_code() == "TARGET_CRASHED" {
        return false;
    }
    if !(was_cached || (is_extension_transport && !did_fresh_attach)) {
        return false;
    }
    let max_elapsed = SESSION_RETRY_MAX_ELAPSED.min(op_timeout / 2);
    if op_elapsed >= max_elapsed {
        return false;
    }
    let min_remaining = Duration::from_secs(3).min(op_timeout / 4);
    remaining_budget >= min_remaining
}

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
            "codex_extension_detected".to_string(),
            json!(report.codex_extension_detected),
        );
        obj.insert(
            "codex_compat_enabled".to_string(),
            json!(report.extension.codex_compat_enabled),
        );
        if let Some(ref ar) = report.auto_recovery {
            obj.insert("auto_recovery".to_string(), json!(ar));
        }
        if !report.recommended_actions.is_empty() {
            obj.insert(
                "recommended_actions".to_string(),
                json!(report.recommended_actions),
            );
        }
        if !report.next_steps.is_empty() {
            obj.insert("next_steps".to_string(), json!(report.next_steps));
        }
        obj.insert(
            "installed_browsers".to_string(),
            json!(report
                .installed_browsers
                .iter()
                .map(|b| b.name.as_str())
                .collect::<Vec<_>>()),
        );
    } else if let Some(ref ar) = report.auto_recovery {
        if ar.attempted {
            obj.insert("auto_recovery".to_string(), json!(ar));
        }
    }
    if report.extension.bridge_connected {
        obj.insert(
            "extension_mode".to_string(),
            json!(report.extension.bridge_mode),
        );
        if let Some(hv) = &report.extension.host_version {
            obj.insert("host_version".to_string(), json!(hv));
        }
        if report.extension.host_version_mismatch {
            obj.insert("host_version_mismatch".to_string(), json!(true));
            if let Some(expected) = &report.extension.expected_host_version {
                obj.insert("expected_host_version".to_string(), json!(expected));
            }
            if let Some(warning) = &report.extension.host_version_warning {
                obj.insert("host_version_warning".to_string(), json!(warning));
            }
        }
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
        self.read_viewport_metrics_full()
            .await
            .map(|v| (v.width, v.height, v.dpr))
    }

    pub(crate) async fn read_viewport_metrics_full(
        &mut self,
    ) -> Option<crate::browser::cdp_screenshot::BrowserViewportMetrics> {
        if self.pending_dialog().is_some() || self.is_broken() {
            return None;
        }
        let val = self
            .eval_js(
                "({w:window.innerWidth||0,h:window.innerHeight||0,dpr:window.devicePixelRatio||1,sx:window.scrollX||window.pageXOffset||0,sy:window.scrollY||window.pageYOffset||0,docW:Math.max((document.documentElement&&document.documentElement.scrollWidth)||0,(document.body&&document.body.scrollWidth)||0,window.innerWidth||0),docH:Math.max((document.documentElement&&document.documentElement.scrollHeight)||0,(document.body&&document.body.scrollHeight)||0,window.innerHeight||0)})",
            )
            .await
            .ok()?;
        let width = val.get("w").and_then(Value::as_f64)?;
        let height = val.get("h").and_then(Value::as_f64)?;
        let dpr = val.get("dpr").and_then(Value::as_f64).unwrap_or(1.0);
        if !(width > 0.0 && height > 0.0 && dpr > 0.0) {
            return None;
        }
        let scroll_x = val
            .get("sx")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let scroll_y = val
            .get("sy")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let doc_width = val
            .get("docW")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0);
        let doc_height = val
            .get("docH")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0);
        Some(crate::browser::cdp_screenshot::BrowserViewportMetrics {
            width,
            height,
            dpr,
            scroll_x,
            scroll_y,
            doc_width,
            doc_height,
        })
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

        const NETWORK_IDLE_QUIET_MS: u64 = 500;
        const STALE_INFLIGHT_MAX_AGE: Duration = Duration::from_secs(120);

        let mut network_temporarily_enabled = false;
        if network_idle {
            let network_already_enabled = self.is_domain_enabled("Network")
                || (self.domains_enabled()
                    && !self.disabled_domains.iter().any(|d| d == "Network"));
            if self.event_stream_supported
                && !network_already_enabled
                && self.send_command("Network.enable", json!({})).await.is_ok()
            {
                network_temporarily_enabled = true;
            }
            let initial_drain = if self.is_extension_transport() {
                Duration::ZERO
            } else {
                Duration::from_millis(10)
            };
            let _ = self.drain_events(initial_drain).await;
            self.prune_stale_network_inflight(STALE_INFLIGHT_MAX_AGE);
        }

        let start = Instant::now();
        let deadline = start + Duration::from_millis(clamped_timeout);
        let quiet_window =
            Duration::from_millis(NETWORK_IDLE_QUIET_MS.min((clamped_timeout / 2).max(100)));
        let mut idle_since: Option<Instant> = None;
        let mut last_sel_found = false;
        let mut last_sel_visible = false;
        let mut shadow = super::cdp_shadow::ShadowSearch::waiting();
        let mut last_ready_state: Option<String> = None;

        let outcome: Result<Value> = loop {
            let mut sel_ok = true;
            if let Some(selector_str) = sel {
                let sel_json = serde_json::to_string(selector_str)?;
                let expr = format!(
                    "(() => {{ {DEEP_QUERY_SELECTOR_JS} const el=querySelectorDeep(document, {sel_json}); if (!el) return {{found:false, visible:false}}; return ({ELEMENT_VISIBLE_FN_JS}).call(el); }})()"
                );
                let val = match self.eval_js(&expr).await {
                    Ok(v) => v,
                    Err(e) => break Err(e),
                };
                if let Some(b) = val.as_bool() {
                    last_sel_found = b;
                    last_sel_visible = b;
                    sel_ok = b;
                } else {
                    last_sel_found = val.get("found").and_then(Value::as_bool).unwrap_or(false);
                    last_sel_visible = val.get("visible").and_then(Value::as_bool).unwrap_or(false);
                    if !last_sel_found {
                        match self
                            .poll_shadow_selector(selector_str, &mut shadow, deadline)
                            .await
                        {
                            Ok(Some(object_id)) => {
                                match self.probe_object_visibility(&object_id).await {
                                    Ok((found, visible)) => {
                                        last_sel_found = found;
                                        last_sel_visible = visible;
                                    }
                                    Err(e) => break Err(e),
                                }
                            }
                            Ok(None) => {}
                            Err(e) => break Err(e),
                        }
                    }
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
                    text_ok = match self.eval_js(&expr).await {
                        Ok(v) => v.as_bool() == Some(true),
                        Err(e) => break Err(e),
                    };
                }
            }
            let mut idle_ok = true;
            if sel_ok && text_ok && network_idle {
                if self.is_extension_transport() {
                    let _ = self.drain_events(Duration::ZERO).await;
                } else {
                    let drain_step = deadline
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(20));
                    if let Err(e) = self.drain_events(drain_step).await {
                        break Err(e);
                    }
                }
                self.prune_stale_network_inflight(STALE_INFLIGHT_MAX_AGE);

                let val = match self
                    .eval_js(
                        "(() => ({ ready: document.readyState === 'complete', readyState: document.readyState || '' }))()",
                    )
                    .await
                {
                    Ok(v) => v,
                    Err(e) => break Err(e),
                };
                let ready = val.get("ready").and_then(Value::as_bool).unwrap_or(true);
                if let Some(rs) = val.get("readyState").and_then(Value::as_str) {
                    last_ready_state = Some(rs.to_string());
                }
                let in_flight = self.in_flight_request_count();
                let last_activity = self.last_network_activity();
                if ready && in_flight == 0 {
                    if let Some(act) = last_activity {
                        if idle_since.is_some_and(|since| act > since) {
                            idle_since = Some(act);
                        }
                    }
                    let since = *idle_since.get_or_insert_with(|| {
                        last_activity
                            .filter(|&a| a >= start)
                            .unwrap_or_else(Instant::now)
                    });
                    idle_ok = since.elapsed() >= quiet_window;
                } else {
                    idle_since = None;
                    idle_ok = false;
                }
            }

            if sel_ok && text_ok && idle_ok {
                break Ok(json!({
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
                    details.insert(
                        "in_flight_requests".to_string(),
                        json!(self.in_flight_request_count()),
                    );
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
                } else if network_idle && self.in_flight_request_count() > 0 {
                    "In-flight network requests did not settle before timeout; inspect pending API calls or increase `timeout_ms`."
                } else {
                    "Call `browser state` to inspect current DOM/URL or increase `timeout_ms`."
                };
                break Err(AutomationError::coded(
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
            let sleep_cap = if network_idle && !self.is_extension_transport() {
                Duration::from_millis(clamped_interval).min(Duration::from_millis(50))
            } else {
                Duration::from_millis(clamped_interval)
            };
            let step = (deadline - now).min(sleep_cap);
            if network_idle && !self.is_extension_transport() {
                if let Err(e) = self.drain_events(step).await {
                    break Err(e);
                }
            } else {
                tokio::time::sleep(step).await;
            }
        };

        if network_temporarily_enabled && !self.is_broken() {
            let _ = self.send_command("Network.disable", json!({})).await;
            self.clear_network_inflight();
        } else if network_idle {
            self.prune_stale_network_inflight(STALE_INFLIGHT_MAX_AGE);
        }

        outcome
    }
}
