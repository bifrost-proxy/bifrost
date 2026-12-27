use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{json, Value};

use crate::ax::{truncate_inline, AxElement};
use crate::browser::cdp::{quad_center, quad_rect, CdpSession, OopifSessionInfo};
use crate::browser::cdp_actions::{
    is_interactive_ax_role, parse_cdp_ax_nodes, MAX_BOUNDS_ELEMENTS,
};
use crate::browser::cdp_dom::VIEWPORT_RECT_DEEP_JS;
use crate::browser::discovery::{parse_history_scope, query_browser_history_with_warnings};
use crate::browser::extension::{
    normalize_extension_tabs, BridgeProtocolMode, ExtensionBridgeClient,
};
use crate::browser::{BrowserService, EXTENSION_ENDPOINT_PREFIX};
use crate::config::{AutomationConfig, AutomationError, Result};
use crate::policy::AutomationScope;

pub const MAX_BATCH_STEPS: usize = 50;
pub const DEFAULT_HISTORY_LIMIT: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedElementRef {
    pub backend_node_id: i64,
    pub frame_id: Option<String>,
}

impl ResolvedElementRef {
    pub fn from_id(backend_node_id: i64) -> Self {
        Self {
            backend_node_id,
            frame_id: None,
        }
    }

    pub fn oopif_target_id(&self) -> Option<&str> {
        self.frame_id
            .as_deref()
            .and_then(|f| f.strip_prefix("oopif:"))
    }
}

pub(crate) fn parse_batch_steps(args: &Value) -> Result<(Vec<(String, Value)>, bool)> {
    let stop_on_error = args
        .get("stop_on_error")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let raw_steps = args
        .get("steps")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| {
            AutomationError::InvalidArgument("batch requires a non-empty 'steps' array".to_string())
        })?;
    if raw_steps.len() > MAX_BATCH_STEPS {
        return Err(AutomationError::InvalidArgument(format!(
            "batch exceeds maximum of {MAX_BATCH_STEPS} steps (got {})",
            raw_steps.len()
        )));
    }
    let mut parsed = Vec::with_capacity(raw_steps.len());
    for (idx, step) in raw_steps.iter().enumerate() {
        let cmd = step
            .get("command")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AutomationError::InvalidArgument(format!(
                    "batch step {idx} requires non-empty 'command'"
                ))
            })?;
        if cmd == "batch" {
            return Err(AutomationError::InvalidArgument(
                "nested 'batch' commands are not allowed".to_string(),
            ));
        }
        let step_args = step.get("args").cloned().unwrap_or_else(|| json!({}));
        parsed.push((cmd.to_string(), step_args));
    }
    Ok((parsed, stop_on_error))
}

pub(crate) async fn dispatch_extra_tab_command(
    session: &mut CdpSession,
    op: &str,
    tab_id: &str,
    args: &Value,
) -> Result<Value> {
    match op {
        "set_viewport" => {
            let mut res = session.set_viewport(args).await?;
            res["tab_id"] = json!(tab_id);
            Ok(res)
        }
        "print_pdf" => {
            let mut res = session.print_pdf(args).await?;
            res["tab_id"] = json!(tab_id);
            Ok(res)
        }
        "wait_for_response" => {
            let url_pattern = args
                .get("url_pattern")
                .or_else(|| args.get("url"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AutomationError::InvalidArgument(
                        "wait_for_response requires non-empty 'url_pattern'".to_string(),
                    )
                })?;
            let status = args
                .get("status")
                .and_then(Value::as_u64)
                .map(|v| v.min(u16::MAX as u64) as u16);
            let include_body = args
                .get("include_body")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let timeout_ms = args
                .get("timeout_ms")
                .and_then(Value::as_u64)
                .unwrap_or(10_000);
            let mut res = session
                .wait_for_response(url_pattern, status, include_body, timeout_ms)
                .await?;
            res["tab_id"] = json!(tab_id);
            Ok(res)
        }
        "history" => {
            let scope = parse_history_scope(args)?;
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|v| v as usize)
                .filter(|&v| v > 0)
                .unwrap_or(DEFAULT_HISTORY_LIMIT);
            let mut res = session.get_navigation_history(limit).await?;
            res["tab_id"] = json!(tab_id);
            if scope == "all" {
                let query = args.get("query").and_then(Value::as_str);
                let (hist, warnings) = query_browser_history_with_warnings(query, limit);
                res["scope"] = json!("all");
                res["browser_history"] = json!(hist);
                if !warnings.is_empty() {
                    res["warnings"] = json!(warnings);
                }
            }
            Ok(res)
        }
        other => Err(AutomationError::InvalidArgument(format!(
            "unknown browser_use command '{other}'"
        ))),
    }
}

impl CdpSession {
    pub(crate) fn oopif_context(
        &self,
        target: Option<&ResolvedElementRef>,
    ) -> (Option<String>, (f64, f64)) {
        let Some(target_id) = target.and_then(ResolvedElementRef::oopif_target_id) else {
            return (None, (0.0, 0.0));
        };
        match self.oopif_sessions.get(target_id) {
            Some(info) => (
                Some(info.session_id.clone()),
                (info.offset_x, info.offset_y),
            ),
            None => (None, (0.0, 0.0)),
        }
    }

    pub(crate) async fn send_scoped_command(
        &mut self,
        oopif_session_id: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        if let Some(sid) = oopif_session_id {
            self.send_session_command(sid, method, params).await
        } else {
            self.send_command(method, params).await
        }
    }

    /// Cleanly detaches all currently attached flattened OOPIF sessions.
    pub(crate) async fn detach_oopif_sessions(&mut self) {
        if self.oopif_sessions.is_empty() {
            return;
        }
        let stale: Vec<OopifSessionInfo> = self.oopif_sessions.drain().map(|(_, v)| v).collect();
        if self.is_broken() || self.is_extension_transport() {
            return;
        }
        for info in stale {
            let _ = self
                .send_browser_command(
                    "Target.detachFromTarget",
                    json!({ "sessionId": info.session_id }),
                )
                .await;
            if self.is_broken() {
                break;
            }
        }
    }

    async fn resolve_oopif_iframe_offset(
        &mut self,
        target_id: &str,
        scroll_into_view: bool,
    ) -> (f64, f64) {
        let Ok(owner) = self
            .send_command("DOM.getFrameOwner", json!({ "frameId": target_id }))
            .await
        else {
            return (0.0, 0.0);
        };
        let Some(owner_node_id) = owner.get("backendNodeId").and_then(Value::as_i64) else {
            return (0.0, 0.0);
        };
        if let Ok(resolved) = self
            .send_command("DOM.resolveNode", json!({ "backendNodeId": owner_node_id }))
            .await
        {
            if let Some(obj_id) = resolved.pointer("/object/objectId").and_then(Value::as_str) {
                let fn_decl = if scroll_into_view {
                    "function() { if (typeof this.scrollIntoView === 'function') this.scrollIntoView({ block: 'center', inline: 'center' }); const r = this.getBoundingClientRect(); const cs = window.getComputedStyle ? window.getComputedStyle(this) : null; const bl = cs ? (parseFloat(cs.borderLeftWidth) || 0) : 0; const bt = cs ? (parseFloat(cs.borderTopWidth) || 0) : 0; const pl = cs ? (parseFloat(cs.paddingLeft) || 0) : 0; const pt = cs ? (parseFloat(cs.paddingTop) || 0) : 0; return { oopif_x: r.left + bl + pl, oopif_y: r.top + bt + pt }; }"
                } else {
                    "function() { const r = this.getBoundingClientRect(); const cs = window.getComputedStyle ? window.getComputedStyle(this) : null; const bl = cs ? (parseFloat(cs.borderLeftWidth) || 0) : 0; const bt = cs ? (parseFloat(cs.borderTopWidth) || 0) : 0; const pl = cs ? (parseFloat(cs.paddingLeft) || 0) : 0; const pt = cs ? (parseFloat(cs.paddingTop) || 0) : 0; return { oopif_x: r.left + bl + pl, oopif_y: r.top + bt + pt }; }"
                };
                if let Ok(call_res) = self
                    .send_command(
                        "Runtime.callFunctionOn",
                        json!({
                            "objectId": obj_id,
                            "functionDeclaration": fn_decl,
                            "returnByValue": true
                        }),
                    )
                    .await
                {
                    if let (Some(ox), Some(oy)) = (
                        call_res
                            .pointer("/result/value/oopif_x")
                            .and_then(Value::as_f64),
                        call_res
                            .pointer("/result/value/oopif_y")
                            .and_then(Value::as_f64),
                    ) {
                        if ox.is_finite() && oy.is_finite() {
                            return (ox, oy);
                        }
                    }
                }
            }
        }
        let Ok(box_res) = self
            .send_command("DOM.getBoxModel", json!({ "backendNodeId": owner_node_id }))
            .await
        else {
            return (0.0, 0.0);
        };
        let Some(quad) = box_res
            .pointer("/model/content")
            .or_else(|| box_res.pointer("/model/border"))
            .and_then(Value::as_array)
        else {
            return (0.0, 0.0);
        };
        match quad_rect(quad) {
            Ok(rect) => (rect.x, rect.y),
            Err(_) => (0.0, 0.0),
        }
    }

    pub(crate) async fn refresh_oopif_offset(
        &mut self,
        target_id: &str,
        scroll_into_view: bool,
    ) -> (f64, f64) {
        let offset = self
            .resolve_oopif_iframe_offset(target_id, scroll_into_view)
            .await;
        if let Some(info) = self.oopif_sessions.get_mut(target_id) {
            info.offset_x = offset.0;
            info.offset_y = offset.1;
        }
        offset
    }

    /// Best-effort discovery and AX tree stitching for cross-origin OOPIF (`type == "iframe"`)
    /// targets over WebSocket transport using flattened CDP sessions.
    /// Keeps successfully attached OOPIF sessions open in `self.oopif_sessions` with their
    /// parent iframe viewport offsets so subsequent interactive actions target them directly.
    pub(crate) async fn collect_oopif_ax_elements(
        &mut self,
        known_frame_ids: &HashSet<String>,
        depth: usize,
        remaining: usize,
        start_index: usize,
        include_bounds: bool,
    ) -> Result<Vec<AxElement>> {
        self.detach_oopif_sessions().await;
        if self.is_extension_transport() || remaining == 0 {
            return Ok(Vec::new());
        }
        let targets_res = match self
            .send_browser_command("Target.getTargets", json!({}))
            .await
        {
            Ok(v) => v,
            Err(_) if !self.is_broken() => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let oopif_ids: Vec<String> = targets_res
            .get("targetInfos")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|t| t.get("type").and_then(Value::as_str) == Some("iframe"))
            .filter_map(|t| t.get("targetId").and_then(Value::as_str))
            .filter(|id| !id.is_empty() && !known_frame_ids.contains(*id))
            .map(str::to_string)
            .collect();

        let mut stitched = Vec::new();
        let mut bounds_fetched = 0usize;
        for target_id in oopif_ids {
            if stitched.len() >= remaining {
                break;
            }
            let attach_res = match self
                .send_browser_command(
                    "Target.attachToTarget",
                    json!({ "targetId": target_id, "flatten": true }),
                )
                .await
            {
                Ok(v) => v,
                Err(_) if !self.is_broken() => continue,
                Err(e) => return Err(e),
            };
            let Some(sid) = attach_res.get("sessionId").and_then(Value::as_str) else {
                continue;
            };
            let sid = sid.to_string();
            let ax_res = self
                .send_session_command(
                    &sid,
                    "Accessibility.getFullAXTree",
                    json!({ "depth": depth }),
                )
                .await;
            match ax_res {
                Ok(res) => {
                    let (offset_x, offset_y) =
                        self.resolve_oopif_iframe_offset(&target_id, false).await;
                    self.oopif_sessions.insert(
                        target_id.clone(),
                        OopifSessionInfo {
                            session_id: sid.clone(),
                            offset_x,
                            offset_y,
                        },
                    );
                    let nodes = res
                        .get("nodes")
                        .and_then(Value::as_array)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    let frame_tag = format!("oopif:{target_id}");
                    let budget = remaining - stitched.len();
                    let next_idx = start_index + stitched.len();
                    let mut parsed = parse_cdp_ax_nodes(nodes, Some(&frame_tag), budget, next_idx);
                    if include_bounds {
                        for el in &mut parsed {
                            if bounds_fetched >= MAX_BOUNDS_ELEMENTS {
                                break;
                            }
                            if !is_interactive_ax_role(&el.role) {
                                continue;
                            }
                            let Some(node_id) =
                                el.backend_id.as_deref().and_then(|s| s.parse::<i64>().ok())
                            else {
                                continue;
                            };
                            bounds_fetched += 1;
                            match self
                                .send_session_command(
                                    &sid,
                                    "DOM.getBoxModel",
                                    json!({ "backendNodeId": node_id }),
                                )
                                .await
                            {
                                Ok(box_res) => {
                                    if let Some(quad) = box_res
                                        .pointer("/model/border")
                                        .or_else(|| box_res.pointer("/model/content"))
                                        .and_then(Value::as_array)
                                    {
                                        if let Ok(mut rect) = quad_rect(quad) {
                                            if rect.width > 0.0 || rect.height > 0.0 {
                                                rect.x += offset_x;
                                                rect.y += offset_y;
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
                    stitched.extend(parsed);
                }
                Err(_) if !self.is_broken() => {
                    let _ = self
                        .send_browser_command(
                            "Target.detachFromTarget",
                            json!({ "sessionId": sid }),
                        )
                        .await;
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(stitched)
    }

    pub(crate) async fn resolve_backend_node_center_in_session(
        &mut self,
        backend_node_id: i64,
        oopif_session_id: Option<&str>,
        oopif_target_id: Option<&str>,
        offset: (f64, f64),
    ) -> Result<(f64, f64)> {
        self.enable_default_domains().await?;
        if let Ok(resolved) = self
            .send_scoped_command(
                oopif_session_id,
                "DOM.resolveNode",
                json!({ "backendNodeId": backend_node_id }),
            )
            .await
        {
            if let Some(obj_id) = resolved.pointer("/object/objectId").and_then(Value::as_str) {
                let fn_decl = format!(
                    "function() {{ {VIEWPORT_RECT_DEEP_JS} const el = (this && this.nodeType === 3) ? this.parentElement : this; if (!el) return null; scrollElementIntoViewDeep(el); const r = getViewportRectDeep(el); if (!(r.width > 0 || r.height > 0)) return null; return {{ center_x: r.left + r.width / 2, center_y: r.top + r.height / 2 }}; }}"
                );
                if let Ok(call_res) = self
                    .send_scoped_command(
                        oopif_session_id,
                        "Runtime.callFunctionOn",
                        json!({
                            "objectId": obj_id,
                            "functionDeclaration": fn_decl,
                            "returnByValue": true
                        }),
                    )
                    .await
                {
                    if let (Some(cx), Some(cy)) = (
                        call_res
                            .pointer("/result/value/center_x")
                            .and_then(Value::as_f64),
                        call_res
                            .pointer("/result/value/center_y")
                            .and_then(Value::as_f64),
                    ) {
                        if cx.is_finite() && cy.is_finite() {
                            let final_offset = match (oopif_session_id, oopif_target_id) {
                                (Some(_), Some(tid)) => self.refresh_oopif_offset(tid, false).await,
                                _ => offset,
                            };
                            return Ok((cx + final_offset.0, cy + final_offset.1));
                        }
                    }
                }
            }
        }
        let final_offset = match (oopif_session_id, oopif_target_id) {
            (Some(_), Some(tid)) => self.refresh_oopif_offset(tid, true).await,
            _ => offset,
        };
        let res = self
            .send_scoped_command(
                oopif_session_id,
                "DOM.getBoxModel",
                json!({ "backendNodeId": backend_node_id }),
            )
            .await?;
        let quad = res
            .pointer("/model/content")
            .or_else(|| res.pointer("/model/border"))
            .and_then(Value::as_array)
            .ok_or_else(|| {
                AutomationError::BrowserCdp(format!(
                    "DOM.getBoxModel missing content quad for backendNodeId {backend_node_id}"
                ))
            })?;
        let (cx, cy) = quad_center(quad)?;
        Ok((cx + final_offset.0, cy + final_offset.1))
    }

    pub(crate) async fn focus_backend_node_in_session(
        &mut self,
        backend_node_id: i64,
        oopif_session_id: Option<&str>,
    ) -> Result<()> {
        self.enable_default_domains().await?;
        self.send_scoped_command(
            oopif_session_id,
            "DOM.focus",
            json!({ "backendNodeId": backend_node_id }),
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn resolve_backend_node_object_id_in_session(
        &mut self,
        backend_node_id: i64,
        oopif_session_id: Option<&str>,
    ) -> Result<String> {
        self.enable_default_domains().await?;
        let resolved = self
            .send_scoped_command(
                oopif_session_id,
                "DOM.resolveNode",
                json!({ "backendNodeId": backend_node_id }),
            )
            .await?;
        resolved
            .pointer("/object/objectId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                AutomationError::BrowserCdp(format!(
                    "DOM.resolveNode missing objectId for backendNodeId {backend_node_id}"
                ))
            })
    }

    pub(crate) fn find_matching_network_response(
        &self,
        pattern: &str,
        status: Option<u16>,
    ) -> Option<crate::browser::cdp::NetworkResponseEvent> {
        self.network_responses()
            .iter()
            .rev()
            .find(|r| matches_network_response(r, pattern, status))
            .cloned()
    }

    pub(crate) fn build_wait_for_response_timeout_error(
        &self,
        pattern: &str,
        status: Option<u16>,
        clamped_timeout: u64,
    ) -> AutomationError {
        let recent: Vec<Value> = self
            .network_responses()
            .iter()
            .rev()
            .take(5)
            .map(|r| {
                json!({
                    "status": r.status,
                    "url": truncate_inline(&r.url, 120),
                })
            })
            .collect();
        let failed: Vec<Value> = self
            .events
            .network_failed
            .iter()
            .rev()
            .take(3)
            .map(|(id, reason)| json!({ "request_id": id, "error": reason }))
            .collect();
        let mut details = json!({
            "url_pattern": pattern,
            "status": status,
            "observed_count": self.network_responses().len(),
            "recent_responses": recent,
            "event_stream_supported": self.event_stream_supported,
        });
        if !failed.is_empty() {
            details["failed_requests"] = json!(failed);
        }
        let hint = if !self.event_stream_supported {
            "Current browser bridge mode does not push CDP network events; use Direct CDP (`bifrost browser launch`) or Bifrost unpacked extension."
        } else if self.network_responses().is_empty() {
            "No network responses were observed before timeout; trigger the request after attaching or check if the request fired."
        } else {
            "Compare `details.recent_responses` against `url_pattern`/`status` and retry with the exact pattern or larger `timeout_ms`."
        };
        AutomationError::coded(
            "RESPONSE_TIMEOUT",
            "timeout",
            format!(
                "wait_for_response timed out after {clamped_timeout}ms (url_pattern='{pattern}', status={status:?})"
            ),
            hint,
            true,
            Some(details),
        )
    }

    pub(crate) async fn finalize_wait_for_response(
        &mut self,
        matched: crate::browser::cdp::NetworkResponseEvent,
        include_body: bool,
        start: Instant,
        deadline: Instant,
    ) -> Result<Value> {
        let mut body: Value = Value::Null;
        let mut base64_encoded = false;
        let mut body_error: Option<String> = None;
        let mut body_truncated = false;
        let mut body_total_chars: Option<usize> = None;
        if include_body && !matched.request_id.is_empty() {
            let (fetched_body, fetched_b64, fetched_err) =
                Box::pin(self.fetch_response_body_until(&matched.request_id, deadline)).await?;
            if let Some(s) = fetched_body.as_str() {
                const MAX_BODY_CHARS: usize = 32_768;
                let total_chars = s.chars().count();
                if total_chars > MAX_BODY_CHARS {
                    let clipped: String = s.chars().take(MAX_BODY_CHARS).collect();
                    body = Value::String(clipped);
                    body_truncated = true;
                    body_total_chars = Some(total_chars);
                } else {
                    body = fetched_body;
                }
            } else {
                body = fetched_body;
            }
            base64_encoded = fetched_b64;
            body_error = fetched_err;
        }
        Ok(build_wait_for_response_output(
            matched,
            body,
            base64_encoded,
            body_truncated,
            body_total_chars,
            body_error,
            start,
        ))
    }

    /// Waits for a buffered or newly arriving `Network.responseReceived` matching `url_pattern`
    /// (and optional HTTP `status`), optionally fetching the response body via `Network.getResponseBody`.
    pub async fn wait_for_response(
        &mut self,
        url_pattern: &str,
        status: Option<u16>,
        include_body: bool,
        timeout_ms: u64,
    ) -> Result<Value> {
        let pattern = url_pattern.trim();
        if pattern.is_empty() {
            return Err(AutomationError::InvalidArgument(
                "wait_for_response requires non-empty 'url_pattern'".to_string(),
            ));
        }
        self.enable_default_domains().await?;
        let clamped_timeout = clamp_wait_response_timeout_ms(timeout_ms);
        let start = Instant::now();
        let deadline = start + Duration::from_millis(clamped_timeout);

        let matched = loop {
            if let Some(found) = self.find_matching_network_response(pattern, status) {
                break found;
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(self.build_wait_for_response_timeout_error(
                    pattern,
                    status,
                    clamped_timeout,
                ));
            }
            let step = (deadline - now).min(Duration::from_millis(50));
            if self.is_extension_transport() {
                tokio::time::sleep(step).await;
                let _ = self.drain_events(Duration::ZERO).await;
            } else {
                self.drain_events(step).await?;
            }
        };

        self.finalize_wait_for_response(matched, include_body, start, deadline)
            .await
    }

    async fn fetch_response_body_until(
        &mut self,
        request_id: &str,
        deadline: Instant,
    ) -> Result<(Value, bool, Option<String>)> {
        // Give any already-in-flight `Network.loadingFinished` / `Network.loadingFailed`
        // frames right behind `Network.responseReceived` a brief chance to land before querying.
        if !self.is_request_loading_finished(request_id)
            && self.request_loading_failed(request_id).is_none()
        {
            let now = Instant::now();
            if now < deadline {
                let probe_wait = (deadline - now).min(Duration::from_millis(15));
                if self.is_extension_transport() {
                    let _ = self.drain_events(Duration::ZERO).await;
                } else {
                    self.drain_events(probe_wait).await?;
                }
            }
        }

        let mut post_finish_retries: u8 = 0;

        let last_error = loop {
            if let Some(fail_reason) = self.request_loading_failed(request_id) {
                return Ok((
                    Value::Null,
                    false,
                    Some(format!("request loading failed: {fail_reason}")),
                ));
            }

            let finished_before_call = self.is_request_loading_finished(request_id);
            match self
                .send_command(
                    "Network.getResponseBody",
                    json!({ "requestId": request_id }),
                )
                .await
            {
                Ok(res) => {
                    let body = res.get("body").cloned().unwrap_or(Value::Null);
                    let base64_encoded = res
                        .get("base64Encoded")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    return Ok((body, base64_encoded, None));
                }
                Err(e) if self.is_broken() => return Err(e),
                Err(e) => {
                    let err_text = e.to_string();
                    let retryable = is_retryable_response_body_error(&err_text);
                    if !retryable {
                        break Some(err_text);
                    }
                    if finished_before_call || self.is_request_loading_finished(request_id) {
                        post_finish_retries = post_finish_retries.saturating_add(1);
                        if post_finish_retries >= 3 {
                            break Some(err_text);
                        }
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        break Some(err_text);
                    }
                    let step = (deadline - now).min(Duration::from_millis(50));
                    if self.is_extension_transport() {
                        tokio::time::sleep(step).await;
                        let _ = self.drain_events(Duration::ZERO).await;
                    } else {
                        self.drain_events(step).await?;
                    }
                }
            }
        };

        Ok((Value::Null, false, last_error))
    }

    /// Configures viewport metrics (`Emulation.setDeviceMetricsOverride` / `clearDeviceMetricsOverride`)
    /// and optional `prefers-color-scheme` emulation (`Emulation.setEmulatedMedia`).
    pub async fn set_viewport(&mut self, args: &Value) -> Result<Value> {
        let reset = args.get("reset").and_then(Value::as_bool).unwrap_or(false);
        let width = args.get("width").and_then(Value::as_u64);
        let height = args.get("height").and_then(Value::as_u64);
        let device_scale_factor = args
            .get("device_scale_factor")
            .or_else(|| args.get("deviceScaleFactor"))
            .and_then(Value::as_f64)
            .unwrap_or(1.0);
        let mobile = args.get("mobile").and_then(Value::as_bool).unwrap_or(false);
        let color_scheme = args
            .get("color_scheme")
            .or_else(|| args.get("colorScheme"))
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());

        if let Some(ref scheme) = color_scheme {
            if !matches!(scheme.as_str(), "light" | "dark") {
                return Err(AutomationError::InvalidArgument(format!(
                    "unsupported color_scheme '{scheme}' (expected 'light' or 'dark')"
                )));
            }
        }

        if reset {
            self.send_command("Emulation.clearDeviceMetricsOverride", json!({}))
                .await?;
        } else if width.is_some() || height.is_some() {
            let (Some(w), Some(h)) = (width, height) else {
                return Err(AutomationError::InvalidArgument(
                    "set_viewport requires both 'width' and 'height'".to_string(),
                ));
            };
            if w == 0 || h == 0 {
                return Err(AutomationError::InvalidArgument(
                    "set_viewport 'width' and 'height' must be > 0".to_string(),
                ));
            }
            self.send_command(
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": w,
                    "height": h,
                    "deviceScaleFactor": device_scale_factor,
                    "mobile": mobile,
                }),
            )
            .await?;
        } else if color_scheme.is_none() {
            return Err(AutomationError::InvalidArgument(
                "set_viewport requires 'width'+'height', 'color_scheme', or 'reset': true"
                    .to_string(),
            ));
        }

        if let Some(ref scheme) = color_scheme {
            self.send_command(
                "Emulation.setEmulatedMedia",
                json!({
                    "features": [{ "name": "prefers-color-scheme", "value": scheme }]
                }),
            )
            .await?;
        }

        let mut out = json!({
            "reset": reset,
            "width": width,
            "height": height,
            "device_scale_factor": device_scale_factor,
            "mobile": mobile,
            "color_scheme": color_scheme,
        });
        if let Some((aw, ah, adpr)) = self.read_viewport_metrics().await {
            out["actual"] = json!({
                "width": aw,
                "height": ah,
                "device_pixel_ratio": adpr,
            });
        }
        Ok(out)
    }

    /// Renders the current page to PDF via `Page.printToPDF`.
    pub async fn print_pdf(&mut self, args: &Value) -> Result<Value> {
        let landscape = args
            .get("landscape")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let print_background = args
            .get("print_background")
            .or_else(|| args.get("printBackground"))
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let mut params = json!({
            "landscape": landscape,
            "printBackground": print_background,
        });
        if let Some(pw) = args
            .get("paper_width")
            .or_else(|| args.get("paperWidth"))
            .and_then(Value::as_f64)
        {
            params["paperWidth"] = json!(pw);
        }
        if let Some(ph) = args
            .get("paper_height")
            .or_else(|| args.get("paperHeight"))
            .and_then(Value::as_f64)
        {
            params["paperHeight"] = json!(ph);
        }
        let res = self.send_command("Page.printToPDF", params).await?;
        let data = res.get("data").and_then(Value::as_str).ok_or_else(|| {
            AutomationError::BrowserCdp("Page.printToPDF missing data".to_string())
        })?;
        let byte_length = base64::engine::general_purpose::STANDARD
            .decode(data.trim())
            .map(|b| b.len())
            .unwrap_or(0);
        Ok(json!({
            "mime_type": "application/pdf",
            "data_base64": data,
            "byte_length": byte_length,
        }))
    }

    /// Reads current tab navigation history via `Page.getNavigationHistory`.
    pub async fn get_navigation_history(&mut self, limit: usize) -> Result<Value> {
        self.enable_default_domains().await?;
        let clamped_limit = if limit == 0 {
            DEFAULT_HISTORY_LIMIT
        } else {
            limit.clamp(1, 500)
        };
        let history = self
            .send_command("Page.getNavigationHistory", json!({}))
            .await?;
        let mut current_index = history
            .get("currentIndex")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let raw_entries = history
            .get("entries")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let total_entries = raw_entries.len();
        let truncated = total_entries > clamped_limit;
        let entries = if truncated {
            let start = total_entries - clamped_limit;
            current_index = (current_index - start as i64).max(0);
            raw_entries[start..].to_vec()
        } else {
            raw_entries
        };
        let mut out = json!({
            "current_index": current_index,
            "entries": entries,
        });
        if truncated {
            out["truncated"] = json!(true);
            out["total_entries"] = json!(total_entries);
        }
        Ok(out)
    }
}

pub(crate) fn is_retryable_response_body_error(err_text: &str) -> bool {
    let lower = err_text.to_ascii_lowercase();
    lower.contains("no data found for resource")
        || lower.contains("no resource with given identifier")
        || lower.contains("not finished loading")
        || lower.contains("body is not available")
}

impl BrowserService {
    pub(crate) async fn exec_batch(
        &self,
        args: &Value,
        scope: AutomationScope,
        config: &AutomationConfig,
        data_dir: &Path,
        proxy_port: Option<u16>,
    ) -> Result<Value> {
        let (steps, stop_on_error) = parse_batch_steps(args)?;
        let inherited_endpoint = args
            .get("endpoint")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let inherited_tab_id = args
            .get("tab_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let total = steps.len();
        let mut results = Vec::with_capacity(total);
        let mut completed = 0usize;
        let mut all_ok = true;
        let mut stopped_on_error = false;
        let mut failed_index: Option<usize> = None;
        for (idx, (cmd, mut step_args)) in steps.into_iter().enumerate() {
            if let Some(obj) = step_args.as_object_mut() {
                if let Some(ep) = inherited_endpoint {
                    let has_ep = obj
                        .get("endpoint")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .is_some_and(|s| !s.is_empty());
                    if !has_ep {
                        obj.insert("endpoint".to_string(), json!(ep));
                    }
                }
                if let Some(tid) = inherited_tab_id {
                    let has_tid = obj
                        .get("tab_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .is_some_and(|s| !s.is_empty());
                    if !has_tid {
                        obj.insert("tab_id".to_string(), json!(tid));
                    }
                }
            }
            match Box::pin(
                self.execute_command(&cmd, &step_args, scope, config, data_dir, proxy_port),
            )
            .await
            {
                Ok(res) => {
                    completed += 1;
                    results.push(json!({
                        "index": idx,
                        "command": cmd,
                        "ok": true,
                        "result": res,
                    }));
                }
                Err(err) => {
                    all_ok = false;
                    if failed_index.is_none() {
                        failed_index = Some(idx);
                    }
                    let is_aborted = err.is_aborted();
                    let structured = err.to_structured();
                    let mut entry = json!({
                        "index": idx,
                        "command": cmd,
                        "ok": false,
                        "error_code": structured.error_code,
                        "error": structured.message,
                    });
                    if let Some(hint) = structured.hint {
                        entry["hint"] = json!(hint);
                    }
                    results.push(entry);
                    if stop_on_error || is_aborted {
                        stopped_on_error = true;
                        break;
                    }
                }
            }
        }
        let skipped_indices: Vec<usize> = if results.len() < total {
            (results.len()..total).collect()
        } else {
            Vec::new()
        };
        let mut out = json!({
            "ok": all_ok,
            "completed": completed,
            "total": total,
            "stop_on_error": stop_on_error,
            "stopped_on_error": stopped_on_error,
            "results": results,
        });
        if let Some(fi) = failed_index {
            out["failed_index"] = json!(fi);
        }
        if !skipped_indices.is_empty() {
            out["skipped_indices"] = json!(skipped_indices);
        }
        Ok(out)
    }

    pub(crate) async fn exec_finalize_tabs(
        &self,
        endpoint: &str,
        data_dir: &Path,
    ) -> Result<Value> {
        let mut claimed = Vec::new();
        let mut released = Vec::new();
        for ((_, id), origin) in self
            .claimed_tabs
            .write()
            .extract_if(|(ep, _), _| ep == endpoint)
        {
            match origin {
                super::TabOrigin::User => released.push(id),
                super::TabOrigin::Temporary => claimed.push(id),
            }
        }
        claimed.sort();
        released.sort();
        for tid in claimed.iter().chain(&released) {
            self.tab_snapshots.write().remove(tid);
            self.remove_tab_sessions(endpoint, tid).await;
        }
        if claimed.is_empty() && released.is_empty() {
            return Ok(json!({ "closed": [], "released": [], "errors": [], "count": 0 }));
        }
        if endpoint.starts_with(EXTENSION_ENDPOINT_PREFIX) {
            match Self::finalize_extension_tabs(data_dir, &claimed, &released).await {
                Ok(res) => {
                    let closed = res.get("closed").cloned().unwrap_or_else(|| json!(claimed));
                    let errors = res.get("errors").cloned().unwrap_or_else(|| json!([]));
                    let count = closed.as_array().map_or(claimed.len(), Vec::len);
                    return Ok(
                        json!({ "closed": closed, "released": released, "errors": errors, "count": count }),
                    );
                }
                Err(err) if !released.is_empty() => {
                    // Closing individual tabs cannot release a borrowed lease.
                    // Preserve the work set so the caller can retry finalization.
                    let mut tabs = self.claimed_tabs.write();
                    for (ids, origin) in [
                        (claimed, super::TabOrigin::Temporary),
                        (released, super::TabOrigin::User),
                    ] {
                        for id in ids {
                            tabs.entry((endpoint.to_owned(), id)).or_insert(origin);
                        }
                    }
                    return Err(err);
                }
                // No borrowed tabs. Close only pages we explicitly created.
                Err(_) => {}
            }
        }
        self.close_temporary_tabs(endpoint, data_dir, claimed, released)
            .await
    }

    async fn finalize_extension_tabs(
        data_dir: &Path,
        claimed: &[String],
        released: &[String],
    ) -> Result<Value> {
        let client = ExtensionBridgeClient::load_from(data_dir).ok_or_else(|| {
            AutomationError::BrowserCdp("extension bridge is not running".to_string())
        })?;
        if client.mode == BridgeProtocolMode::CodexCompat {
            // Handoff retains leases. Omit borrowed tabs to release them without
            // closing their pages, and temporary tabs to close them.
            let finished: HashSet<i64> = claimed
                .iter()
                .chain(released)
                .filter_map(|id| id.parse().ok())
                .collect();
            let session = client.call("listSessionTabs", json!({})).await?;
            // The normal list view tolerates malformed entries. Dropping even
            // one here could close an unrelated tab by omitting it from keep.
            let ids: Vec<i64> = normalize_extension_tabs(&session)
                .into_iter()
                .filter_map(|t| t.id.parse().ok())
                .collect();
            if session
                .get("tabs")
                .unwrap_or(&session)
                .as_array()
                .map(Vec::len)
                != Some(ids.len())
            {
                return Err(AutomationError::BrowserCdp(
                    "invalid extension session tab list".into(),
                ));
            }
            let keep: Vec<Value> = ids
                .into_iter()
                .filter(|id| !finished.contains(id))
                .map(|id| json!({ "tabId": id, "status": "handoff" }))
                .collect();
            return client.call("finalizeTabs", json!({ "keep": keep })).await;
        }
        // Bifrost finalizeTabs closes every supplied ID. Detach borrowed
        // tabs separately, even when there are no temporary tabs to close.
        for id in released {
            let tab_id = id.parse::<i64>().map_err(|_| {
                AutomationError::BrowserCdp(format!("invalid extension tab_id '{id}'"))
            })?;
            client.call("detach", json!({"tabId": tab_id})).await?;
        }
        if claimed.is_empty() {
            return Ok(json!({}));
        }
        let ids: Vec<i64> = claimed.iter().filter_map(|id| id.parse().ok()).collect();
        client.call("finalizeTabs", json!({ "tabIds": ids })).await
    }

    async fn close_temporary_tabs(
        &self,
        endpoint: &str,
        data_dir: &Path,
        claimed: Vec<String>,
        released: Vec<String>,
    ) -> Result<Value> {
        let mut closed = Vec::new();
        let mut errors = Vec::new();
        for tid in claimed {
            match self.close_tab_any(endpoint, data_dir, &tid).await {
                Ok(_) => closed.push(tid),
                Err(err) => errors.push(json!({ "tab_id": tid, "error": err.to_string() })),
            }
        }
        Ok(json!({
            "count": closed.len(),
            "released": released,
            "closed": closed,
            "errors": errors,
        }))
    }
}

pub(crate) fn matches_network_response(
    ev: &crate::browser::cdp::NetworkResponseEvent,
    pattern: &str,
    status: Option<u16>,
) -> bool {
    ev.url.contains(pattern) && status.map(|s| ev.status == s).unwrap_or(true)
}

pub(crate) fn clamp_wait_response_timeout_ms(timeout_ms: u64) -> u64 {
    if timeout_ms == 0 {
        10_000
    } else {
        timeout_ms.clamp(50, 60_000)
    }
}

pub(crate) fn parse_wait_for_response_args(
    args: &Value,
) -> Result<(String, Option<u16>, bool, u64)> {
    let url_pattern = args
        .get("url_pattern")
        .or_else(|| args.get("url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AutomationError::InvalidArgument(
                "wait_for_response requires non-empty 'url_pattern'".to_string(),
            )
        })?
        .to_string();
    let status = args
        .get("status")
        .and_then(Value::as_u64)
        .map(|s| s.min(u16::MAX as u64) as u16);
    let include_body = args
        .get("include_body")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let timeout_ms = args
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(10_000);
    Ok((
        url_pattern,
        status,
        include_body,
        clamp_wait_response_timeout_ms(timeout_ms),
    ))
}

pub(crate) fn build_wait_for_response_output(
    matched: crate::browser::cdp::NetworkResponseEvent,
    body: Value,
    base64_encoded: bool,
    body_truncated: bool,
    body_total_chars: Option<usize>,
    body_error: Option<String>,
    start: Instant,
) -> Value {
    let mut out = json!({
        "matched": true,
        "response": matched,
        "body": body,
        "base64_encoded": base64_encoded,
        "elapsed_ms": start.elapsed().as_millis() as u64,
    });
    if body_truncated {
        out["body_truncated"] = json!(true);
        if let Some(tc) = body_total_chars {
            out["body_total_chars"] = json!(tc);
        }
    }
    if let Some(err) = body_error {
        out["body_error"] = json!(err);
    }
    out
}

impl super::BrowserService {
    /// Lock-free concurrent `wait_for_response`: acquires the per-tab session lock only for
    /// short domain-enable, buffered-check, drain slices, and optional body fetch so concurrent
    /// commands (e.g. `Promise.all([waitForResponse, click])`) on the same tab never deadlock.
    pub(crate) async fn exec_wait_for_response(
        &self,
        endpoint: &str,
        target: &crate::browser::discovery::CdpTargetInfo,
        data_dir: &std::path::Path,
        args: &Value,
    ) -> Result<Value> {
        let (pattern, status, include_body, clamped_timeout) = parse_wait_for_response_args(args)?;
        let key = Self::session_pool_key(endpoint, &target.id);
        let mut rx = self.subscribe_network_responses(&key);
        let start = Instant::now();
        let deadline = start + Duration::from_millis(clamped_timeout);

        let initial_match = self
            .with_tab_session(endpoint, target, data_dir, |session| {
                let pat = pattern.clone();
                Box::pin(async move {
                    session.enable_default_domains().await?;
                    Ok(session.find_matching_network_response(&pat, status))
                })
            })
            .await?;

        let matched = if let Some(found) = initial_match {
            found
        } else {
            let tab_lock = self.tab_lock_for(&key);
            loop {
                self.abort_switch.check()?;
                let now = Instant::now();
                if now >= deadline {
                    return self
                        .with_tab_session(endpoint, target, data_dir, |session| {
                            let pat = pattern.clone();
                            Box::pin(async move {
                                Err(session.build_wait_for_response_timeout_error(
                                    &pat,
                                    status,
                                    clamped_timeout,
                                ))
                            })
                        })
                        .await;
                }

                let wait_step = (deadline - now).min(Duration::from_millis(25));
                let mut broadcast_hit = None;
                tokio::select! {
                    biased;
                    recv = rx.recv() => {
                        match recv {
                            Ok(ev) if matches_network_response(&ev, &pattern, status) => {
                                broadcast_hit = Some(ev);
                            }
                            Ok(_) => continue,
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                rx = self.subscribe_network_responses(&key);
                            }
                        }
                    }
                    _ = tokio::time::sleep(wait_step) => {}
                }
                if let Some(found) = broadcast_hit {
                    break found;
                }

                let Ok(tab_guard) = tab_lock.try_lock() else {
                    continue;
                };
                let poll_now = Instant::now();
                if poll_now >= deadline {
                    drop(tab_guard);
                    continue;
                }
                let drain_step = (deadline - poll_now).min(Duration::from_millis(15));
                let cached = {
                    let mut guard = self.sessions.lock().await;
                    guard.remove(&key).map(|entry| entry.session)
                };
                let Some(mut session) = cached else {
                    drop(tab_guard);
                    let recheck = self
                        .with_tab_session(endpoint, target, data_dir, |session| {
                            let pat = pattern.clone();
                            Box::pin(async move {
                                session.enable_default_domains().await?;
                                Ok(session.find_matching_network_response(&pat, status))
                            })
                        })
                        .await?;
                    if let Some(found) = recheck {
                        break found;
                    }
                    continue;
                };

                let drain_res = if session.is_extension_transport() {
                    let _ = session.drain_events(Duration::ZERO).await;
                    Ok(())
                } else {
                    session.drain_events(drain_step).await.map(|_| ())
                };
                let found = session.find_matching_network_response(&pattern, status);
                if !session.is_broken() {
                    self.sessions.lock().await.insert(
                        key.clone(),
                        super::PooledSession {
                            session,
                            last_used: Instant::now(),
                        },
                    );
                }
                drop(tab_guard);

                drain_res?;
                if let Some(ev) = found {
                    break ev;
                }
            }
        };

        let mut res = if include_body && !matched.request_id.is_empty() {
            let matched_clone = matched.clone();
            self.with_tab_session(endpoint, target, data_dir, |session| {
                let m = matched_clone.clone();
                Box::pin(async move {
                    session
                        .finalize_wait_for_response(m, true, start, deadline)
                        .await
                })
            })
            .await?
        } else {
            build_wait_for_response_output(matched, Value::Null, false, false, None, None, start)
        };
        res["tab_id"] = json!(target.id);
        Ok(res)
    }
}

#[cfg(test)]
#[path = "cdp_extra_tests.rs"]
mod tests;
