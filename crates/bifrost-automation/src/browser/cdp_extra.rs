use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{json, Value};

use crate::ax::AxElement;
use crate::browser::cdp::{quad_center, quad_rect, CdpSession, OopifSessionInfo};
use crate::browser::cdp_actions::{
    is_interactive_ax_role, parse_cdp_ax_nodes, MAX_BOUNDS_ELEMENTS,
};
use crate::browser::discovery::{parse_history_scope, query_browser_history};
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
                res["scope"] = json!("all");
                res["browser_history"] = json!(query_browser_history(query, limit));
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

    async fn resolve_oopif_iframe_offset(&mut self, target_id: &str) -> (f64, f64) {
        let Ok(owner) = self
            .send_command("DOM.getFrameOwner", json!({ "frameId": target_id }))
            .await
        else {
            return (0.0, 0.0);
        };
        let Some(owner_node_id) = owner.get("backendNodeId").and_then(Value::as_i64) else {
            return (0.0, 0.0);
        };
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
                    let (offset_x, offset_y) = self.resolve_oopif_iframe_offset(&target_id).await;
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
        offset: (f64, f64),
    ) -> Result<(f64, f64)> {
        self.enable_default_domains().await?;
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
        Ok((cx + offset.0, cy + offset.1))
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
        let clamped_timeout = if timeout_ms == 0 {
            10_000
        } else {
            timeout_ms.clamp(50, 60_000)
        };
        let start = Instant::now();
        let deadline = start + Duration::from_millis(clamped_timeout);

        let matched = loop {
            if let Some(found) = self
                .network_responses()
                .iter()
                .rev()
                .find(|r| r.url.contains(pattern) && status.map(|s| r.status == s).unwrap_or(true))
                .cloned()
            {
                break found;
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(AutomationError::BrowserCdp(format!(
                    "wait_for_response timed out after {clamped_timeout}ms (url_pattern='{pattern}', status={status:?})"
                )));
            }
            let step = (deadline - now).min(Duration::from_millis(50));
            if self.is_extension_transport() {
                tokio::time::sleep(step).await;
                let _ = self.drain_events(Duration::ZERO).await;
            } else {
                self.drain_events(step).await?;
            }
        };

        let mut body: Value = Value::Null;
        let mut base64_encoded = false;
        let mut body_error: Option<String> = None;
        if include_body && !matched.request_id.is_empty() {
            let (fetched_body, fetched_b64, fetched_err) =
                Box::pin(self.fetch_response_body_until(&matched.request_id, deadline)).await?;
            body = fetched_body;
            base64_encoded = fetched_b64;
            body_error = fetched_err;
        }

        let mut out = json!({
            "matched": true,
            "response": matched,
            "body": body,
            "base64_encoded": base64_encoded,
            "elapsed_ms": start.elapsed().as_millis() as u64,
        });
        if let Some(err) = body_error {
            out["body_error"] = json!(err);
        }
        Ok(out)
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

        Ok(json!({
            "reset": reset,
            "width": width,
            "height": height,
            "device_scale_factor": device_scale_factor,
            "mobile": mobile,
            "color_scheme": color_scheme,
        }))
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
        let entries = if raw_entries.len() > clamped_limit {
            let start = raw_entries.len() - clamped_limit;
            current_index = (current_index - start as i64).max(0);
            raw_entries[start..].to_vec()
        } else {
            raw_entries
        };
        Ok(json!({
            "current_index": current_index,
            "entries": entries,
        }))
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
        let total = steps.len();
        let mut results = Vec::with_capacity(total);
        let mut all_ok = true;
        for (idx, (cmd, step_args)) in steps.into_iter().enumerate() {
            match Box::pin(
                self.execute_command(&cmd, &step_args, scope, config, data_dir, proxy_port),
            )
            .await
            {
                Ok(res) => results.push(json!({
                    "index": idx,
                    "command": cmd,
                    "ok": true,
                    "result": res,
                })),
                Err(err) => {
                    all_ok = false;
                    results.push(json!({
                        "index": idx,
                        "command": cmd,
                        "ok": false,
                        "error": err.to_string(),
                    }));
                    if stop_on_error {
                        break;
                    }
                }
            }
        }
        Ok(json!({
            "ok": all_ok,
            "completed": results.len(),
            "total": total,
            "stop_on_error": stop_on_error,
            "results": results,
        }))
    }

    pub(crate) async fn exec_finalize_tabs(
        &self,
        endpoint: &str,
        data_dir: &Path,
    ) -> Result<Value> {
        let mut claimed: Vec<String> = self.claimed_tabs.write().drain().collect();
        claimed.sort();
        for tid in &claimed {
            self.tab_snapshots.write().remove(tid);
            self.remove_tab_sessions(endpoint, tid).await;
        }
        if claimed.is_empty() {
            return Ok(json!({ "closed": [], "errors": [], "count": 0 }));
        }
        if endpoint.starts_with(EXTENSION_ENDPOINT_PREFIX) {
            let client = ExtensionBridgeClient::load_from(data_dir).ok_or_else(|| {
                AutomationError::BrowserCdp("extension bridge is not running".to_string())
            })?;
            let numeric_ids: Vec<i64> = claimed.iter().filter_map(|s| s.parse().ok()).collect();
            let call_params = if client.mode == BridgeProtocolMode::CodexCompat {
                let claimed_set: HashSet<i64> = numeric_ids.iter().copied().collect();
                let keep: Vec<Value> = match client.call("listSessionTabs", json!({})).await {
                    Ok(val) => normalize_extension_tabs(&val)
                        .into_iter()
                        .filter_map(|t| t.id.parse::<i64>().ok())
                        .filter(|id| !claimed_set.contains(id))
                        .map(|id| json!({ "tabId": id, "status": "handoff" }))
                        .collect(),
                    Err(_) => Vec::new(),
                };
                json!({ "tabIds": numeric_ids, "keep": keep })
            } else {
                json!({ "tabIds": numeric_ids })
            };
            if let Ok(res) = client.call("finalizeTabs", call_params).await {
                let closed = res.get("closed").cloned().unwrap_or_else(|| json!(claimed));
                let count = closed.as_array().map(|a| a.len()).unwrap_or(claimed.len());
                return Ok(json!({ "closed": closed, "errors": [], "count": count }));
            }
        }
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
            "closed": closed,
            "errors": errors,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::AbortSwitch;
    use futures_util::{SinkExt, StreamExt};
    use parking_lot::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tempfile::tempdir;
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message;

    #[tokio::test]
    async fn oopif_interactive_loop_actionability_network_viewport_pdf_history_tabs_and_batch() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ws_endpoint = format!("ws://127.0.0.1:{}/devtools/browser/extra", addr.port());

        let recorded = Arc::new(Mutex::new(Vec::<(Option<String>, String, Value)>::new()));
        let detached = Arc::new(Mutex::new(Vec::<String>::new()));
        let closed_targets = Arc::new(Mutex::new(Vec::<String>::new()));
        let created_seq = Arc::new(AtomicUsize::new(10));
        let anim_polls = Arc::new(AtomicUsize::new(0));
        let perpetual_polls = Arc::new(AtomicUsize::new(0));
        let pdf_missing = Arc::new(AtomicUsize::new(0));
        let body_fail = Arc::new(AtomicUsize::new(0));

        let rec_srv = Arc::clone(&recorded);
        let det_srv = Arc::clone(&detached);
        let closed_srv = Arc::clone(&closed_targets);
        let created_srv = Arc::clone(&created_seq);
        let anim_srv = Arc::clone(&anim_polls);
        let perp_srv = Arc::clone(&perpetual_polls);
        let pdf_miss_srv = Arc::clone(&pdf_missing);
        let body_fail_srv = Arc::clone(&body_fail);

        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let rec = Arc::clone(&rec_srv);
                let det = Arc::clone(&det_srv);
                let closed = Arc::clone(&closed_srv);
                let created = Arc::clone(&created_srv);
                let anim = Arc::clone(&anim_srv);
                let perp = Arc::clone(&perp_srv);
                let pdf_miss = Arc::clone(&pdf_miss_srv);
                let body_err = Arc::clone(&body_fail_srv);
                tokio::spawn(async move {
                    let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                    let mut pushed_delayed = false;
                    while let Some(Ok(Message::Text(txt))) = ws.next().await {
                        let req: Value = serde_json::from_str(&txt).unwrap();
                        let id = req["id"].as_u64().unwrap();
                        let method = req["method"].as_str().unwrap().to_string();
                        let sid = req
                            .get("sessionId")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                        rec.lock()
                            .push((sid.clone(), method.clone(), params.clone()));

                        let reply = match method.as_str() {
                            "Browser.getVersion" => {
                                json!({ "id": id, "result": { "product": "Chrome/132.0" } })
                            }
                            "Target.getTargets" => json!({
                                "id": id,
                                "result": {
                                    "targetInfos": [
                                        { "targetId": "tab-1", "type": "page", "title": "Main", "url": "https://example.com/app" },
                                        { "targetId": "tab-11", "type": "page", "title": "Opened 1", "url": "https://example.com/a" },
                                        { "targetId": "tab-12", "type": "page", "title": "Opened 2", "url": "https://example.com/b" },
                                        { "targetId": "oopif-42", "type": "iframe", "title": "Pay", "url": "https://pay.vendor.test/card" },
                                        { "targetId": "oopif-bad", "type": "iframe", "title": "Bad", "url": "https://bad.vendor.test" }
                                    ]
                                }
                            }),
                            "Target.attachToTarget" => {
                                let tid = params["targetId"].as_str().unwrap_or("");
                                let out_sid = match tid {
                                    "oopif-42" => "sid-oopif-42",
                                    "oopif-bad" => "sid-oopif-bad",
                                    _ => "sid-main",
                                };
                                json!({ "id": id, "result": { "sessionId": out_sid } })
                            }
                            "Target.detachFromTarget" => {
                                if let Some(s) = params.get("sessionId").and_then(Value::as_str) {
                                    det.lock().push(s.to_string());
                                }
                                json!({ "id": id, "result": {} })
                            }
                            "Target.createTarget" => {
                                let n = created.fetch_add(1, Ordering::SeqCst) + 1;
                                json!({ "id": id, "result": { "targetId": format!("tab-{n}") } })
                            }
                            "Target.closeTarget" => {
                                if let Some(tid) = params.get("targetId").and_then(Value::as_str) {
                                    closed.lock().push(tid.to_string());
                                }
                                json!({ "id": id, "result": { "success": true } })
                            }
                            "Page.getFrameTree" => json!({
                                "id": id,
                                "result": { "frameTree": { "frame": { "id": "main-f" }, "childFrames": [] } }
                            }),
                            "Accessibility.getFullAXTree" => {
                                if sid.as_deref() == Some("sid-oopif-bad") {
                                    json!({ "id": id, "error": { "code": -1, "message": "ax err" } })
                                } else if sid.as_deref() == Some("sid-oopif-42") {
                                    json!({
                                        "id": id,
                                        "result": {
                                            "nodes": [
                                                { "nodeId": "o1", "backendDOMNodeId": 901, "role": { "value": "button" }, "name": { "value": "Pay Now" } },
                                                { "nodeId": "o2", "backendDOMNodeId": 902, "role": { "value": "textbox" }, "name": { "value": "Card Number" } },
                                                { "nodeId": "o3", "backendDOMNodeId": 903, "role": { "value": "combobox" }, "name": { "value": "Currency" } },
                                                { "nodeId": "o4", "backendDOMNodeId": 904, "role": { "value": "input" }, "name": { "value": "Receipt" } }
                                            ]
                                        }
                                    })
                                } else {
                                    json!({
                                        "id": id,
                                        "result": {
                                            "nodes": [
                                                { "nodeId": "m1", "backendDOMNodeId": 10, "role": { "value": "button" }, "name": { "value": "Host Btn" } }
                                            ]
                                        }
                                    })
                                }
                            }
                            "DOM.getFrameOwner" => {
                                json!({ "id": id, "result": { "backendNodeId": 500 } })
                            }
                            "DOM.getBoxModel" => {
                                let node_id = params
                                    .get("backendNodeId")
                                    .and_then(Value::as_i64)
                                    .unwrap_or(0);
                                if sid.as_deref() == Some("sid-oopif-42") {
                                    // Local rect x=10, y=20, w=80, h=40 -> center (50, 40)
                                    json!({ "id": id, "result": { "model": {
                                        "content": [10.0, 20.0, 90.0, 20.0, 90.0, 60.0, 10.0, 60.0],
                                        "border": [10.0, 20.0, 90.0, 20.0, 90.0, 60.0, 10.0, 60.0]
                                    }}})
                                } else if node_id == 500 {
                                    // Parent iframe located at viewport (100, 200)
                                    json!({ "id": id, "result": { "model": {
                                        "content": [100.0, 200.0, 500.0, 200.0, 500.0, 450.0, 100.0, 450.0]
                                    }}})
                                } else {
                                    json!({ "id": id, "result": { "model": {
                                        "content": [5.0, 5.0, 45.0, 5.0, 45.0, 25.0, 5.0, 25.0]
                                    }}})
                                }
                            }
                            "DOM.resolveNode" => {
                                let obj_id = if sid.as_deref() == Some("sid-oopif-42") {
                                    "obj-oopif"
                                } else {
                                    "obj-main"
                                };
                                json!({ "id": id, "result": { "object": { "objectId": obj_id } } })
                            }
                            "Runtime.callFunctionOn" => {
                                let fn_decl = params["functionDeclaration"].as_str().unwrap_or("");
                                if fn_decl.contains("elementFromPoint") {
                                    json!({ "id": id, "result": { "result": { "value": {
                                        "ok": true, "ready": true, "found": true, "occluded": false,
                                        "x": 10.0, "y": 20.0, "cx": 50.0, "cy": 40.0, "width": 80.0, "height": 40.0
                                    }}}})
                                } else if fn_decl.contains("selected_value") {
                                    json!({ "id": id, "result": { "result": { "value": {
                                        "selected_value": "USD", "selected_label": "US Dollar", "selected_index": 0
                                    }}}})
                                } else {
                                    json!({ "id": id, "result": { "result": { "value": { "kind": "input", "value": "4242" } } } })
                                }
                            }
                            "Runtime.evaluate" => {
                                let expr = params["expression"].as_str().unwrap_or("");
                                let by_val = params
                                    .get("returnByValue")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(true);
                                if !by_val {
                                    json!({ "id": id, "result": { "result": { "type": "object", "objectId": "obj-sel" } } })
                                } else if expr.contains("const rootSelector =") {
                                    let is_main = expr.contains("const mainOnly = true;");
                                    json!({ "id": id, "result": { "result": { "value": {
                                        "found": true,
                                        "title": "Doc",
                                        "url": "https://example.com/app",
                                        "markdown": if is_main { "| A | B |\n| --- | --- |\n| 1 | 2 |" } else { "NAV | A | B |" },
                                        "text": "A\tB\n1\t2",
                                        "headings": ["Doc"],
                                        "links": [],
                                        "truncated": false
                                    }}}})
                                } else if expr.contains("elementFromPoint") {
                                    if expr.contains("#occluded") {
                                        json!({ "id": id, "result": { "result": { "value": {
                                            "ok": false, "ready": false, "found": true, "occluded": true,
                                            "reason": "element is occluded by another element",
                                            "x": 10.0, "y": 20.0, "width": 50.0, "height": 20.0
                                        }}}})
                                    } else if expr.contains("#animating") {
                                        let n = anim.fetch_add(1, Ordering::SeqCst);
                                        let (x, y) = match n {
                                            0 => (10.0, 20.0),
                                            1 => (35.0, 20.0),
                                            _ => (35.4, 20.2),
                                        };
                                        json!({ "id": id, "result": { "result": { "value": {
                                            "ok": true, "ready": true, "found": true, "occluded": false,
                                            "x": x, "y": y, "width": 50.0, "height": 20.0
                                        }}}})
                                    } else if expr.contains("#perpetual") {
                                        let n = perp.fetch_add(1, Ordering::SeqCst) as f64;
                                        json!({ "id": id, "result": { "result": { "value": {
                                            "ok": true, "ready": true, "found": true, "occluded": false,
                                            "x": n * 25.0, "y": 20.0, "width": 50.0, "height": 20.0
                                        }}}})
                                    } else {
                                        json!({ "id": id, "result": { "result": { "value": {
                                            "ok": true, "ready": true, "found": true, "occluded": false,
                                            "x": 10.0, "y": 20.0, "width": 50.0, "height": 20.0
                                        }}}})
                                    }
                                } else if expr.contains("getBoundingClientRect")
                                    && expr.contains("scrollIntoView")
                                {
                                    json!({ "id": id, "result": { "result": { "value": { "x": 35.0, "y": 30.0, "width": 50.0, "height": 20.0 } } } })
                                } else if expr == "document.readyState" {
                                    json!({ "id": id, "result": { "result": { "value": "complete" } } })
                                } else {
                                    json!({ "id": id, "result": { "result": { "value": true } } })
                                }
                            }
                            "Page.navigate" => {
                                let _ = ws.send(Message::Text(json!({
                                    "method": "Network.responseReceived",
                                    "sessionId": "sid-main",
                                    "params": {
                                        "requestId": "req-nav",
                                        "timestamp": 1700000010.0,
                                        "response": { "url": "https://example.com/api/orders", "status": 200, "mimeType": "application/json" }
                                    }
                                }).to_string().into())).await;
                                let _ = ws
                                    .send(Message::Text(
                                        json!({
                                            "method": "Page.loadEventFired",
                                            "sessionId": "sid-main",
                                            "params": {}
                                        })
                                        .to_string()
                                        .into(),
                                    ))
                                    .await;
                                json!({ "id": id, "result": { "frameId": "main-f", "loaderId": "l2" } })
                            }
                            "Network.getResponseBody" => {
                                if body_err.load(Ordering::SeqCst) > 0 {
                                    json!({ "id": id, "error": { "code": -32000, "message": "evicted" } })
                                } else {
                                    json!({ "id": id, "result": { "body": "{\"ok\":true}", "base64Encoded": false } })
                                }
                            }
                            "Page.printToPDF" => {
                                if pdf_miss.load(Ordering::SeqCst) > 0 {
                                    json!({ "id": id, "result": {} })
                                } else {
                                    let b64 = base64::engine::general_purpose::STANDARD
                                        .encode(b"%PDF-1.4\n");
                                    json!({ "id": id, "result": { "data": b64 } })
                                }
                            }
                            "Page.getNavigationHistory" => json!({
                                "id": id,
                                "result": {
                                    "currentIndex": 3,
                                    "entries": [
                                        { "id": 1, "url": "https://example.com/0", "title": "P0" },
                                        { "id": 2, "url": "https://example.com/1", "title": "P1" },
                                        { "id": 3, "url": "https://example.com/2", "title": "P2" },
                                        { "id": 4, "url": "https://example.com/3", "title": "P3" }
                                    ]
                                }
                            }),
                            _ => json!({ "id": id, "result": {} }),
                        };
                        let _ = ws.send(Message::Text(reply.to_string().into())).await;

                        // Emit a delayed network response after first Page.printToPDF for live wait_for_response test.
                        if method == "Page.printToPDF" && !pushed_delayed {
                            pushed_delayed = true;
                            let _ = ws.send(Message::Text(json!({
                                "method": "Network.responseReceived",
                                "sessionId": "sid-main",
                                "params": {
                                    "requestId": "req-delayed",
                                    "timestamp": 1700000020.0,
                                    "response": { "url": "https://example.com/api/created", "status": 201, "mimeType": "application/json" }
                                }
                            }).to_string().into())).await;
                        }
                    }
                });
            }
        });

        let dir = tempdir().unwrap();
        let mut cfg = AutomationConfig::default();
        cfg.browser_use.cdp_endpoint = Some(ws_endpoint);
        let svc = BrowserService::new(AbortSwitch::new());
        let obs = |op: &'static str, args: Value| {
            let (s, c, p) = (&svc, &cfg, dir.path());
            Box::pin(async move {
                s.execute_command(op, &args, AutomationScope::Observe, c, p, None)
                    .await
            })
        };
        let ctl = |op: &'static str, args: Value| {
            let (s, c, p) = (&svc, &cfg, dir.path());
            Box::pin(async move {
                s.execute_command(op, &args, AutomationScope::Control, c, p, None)
                    .await
            })
        };

        // 1. OOPIF full interactive loop: state -> shifted bounds -> click / hover / type_text / set_value / select_option / upload_file -> navigate detaches OOPIF!
        let st = obs("state", json!({})).await.unwrap();
        let els = st["snapshot"]["elements"].as_array().unwrap();
        assert_eq!(els.len(), 5);
        assert_eq!(els[1]["frame_id"], "oopif:oopif-42");
        // Local (10,20) + iframe offset (100,200) = (110, 220)!
        assert_eq!(els[1]["bounds"]["x"], 110.0);
        assert_eq!(els[1]["bounds"]["y"], 220.0);
        assert_eq!(els[1]["bounds"]["width"], 80.0);
        assert!(detached.lock().contains(&"sid-oopif-bad".to_string()));
        assert!(!detached.lock().contains(&"sid-oopif-42".to_string()));

        // Click OOPIF button (index 2): center (50,40) + offset (100,200) = (150, 240)
        let oo_click = ctl("click", json!({"element_index": 2})).await.unwrap();
        assert_eq!(oo_click["clicked"]["x"], 150.0);
        assert_eq!(oo_click["clicked"]["y"], 240.0);
        let oo_hover = ctl("hover", json!({"element_index": 2})).await.unwrap();
        assert_eq!(oo_hover["hovered"]["x"], 150.0);
        ctl("type_text", json!({"element_index": 3, "text": "4242"}))
            .await
            .unwrap();
        ctl("press_key", json!({"element_index": 3, "key": "Enter"}))
            .await
            .unwrap();
        let oo_sv = ctl("set_value", json!({"element_index": 3, "value": "4242"}))
            .await
            .unwrap();
        assert_eq!(oo_sv["detail"]["value"], "4242");
        let oo_sel = ctl("select_option", json!({"element_index": 4, "value": "USD"}))
            .await
            .unwrap();
        assert_eq!(oo_sel["selected_value"], "USD");
        let oo_up = ctl(
            "upload_file",
            json!({"element_index": 5, "files": ["/tmp/r.pdf"]}),
        )
        .await
        .unwrap();
        assert_eq!(oo_up["uploaded_count"], 1);

        {
            let log = recorded.lock();
            assert!(log
                .iter()
                .any(|(s, m, _)| s.as_deref() == Some("sid-oopif-42") && m == "DOM.focus"));
            assert!(log
                .iter()
                .any(|(s, m, _)| s.as_deref() == Some("sid-oopif-42") && m == "DOM.resolveNode"));
            assert!(log
                .iter()
                .any(|(s, m, _)| s.as_deref() == Some("sid-oopif-42")
                    && m == "DOM.setFileInputFiles"));
        }

        // Navigate cleanly detaches stale OOPIF session AND triggers Network.responseReceived!
        ctl("navigate", json!({"url": "https://example.com/next"}))
            .await
            .unwrap();
        assert!(detached.lock().contains(&"sid-oopif-42".to_string()));

        // 2. Actionability: occlusion, force: true, animation settle, and perpetual animation timeout!
        let occ_err = ctl(
            "click",
            json!({"selector": "#occluded", "action_timeout_ms": 80}),
        )
        .await
        .unwrap_err();
        assert!(occ_err.to_string().contains("occluded"));
        assert!(
            ctl("click", json!({"selector": "#occluded", "force": true}))
                .await
                .is_ok()
        );
        assert!(
            ctl("hover", json!({"selector": "#occluded", "force": true}))
                .await
                .is_ok()
        );
        assert!(ctl(
            "set_value",
            json!({"selector": "#occluded", "value": "x", "force": true})
        )
        .await
        .is_ok());
        assert!(ctl(
            "select_option",
            json!({"selector": "#occluded", "value": "USD", "force": true})
        )
        .await
        .is_ok());
        assert!(ctl(
            "click",
            json!({"selector": "#animating", "action_timeout_ms": 500})
        )
        .await
        .is_ok());
        assert!(anim_polls.load(Ordering::SeqCst) >= 3);
        let perp_err = ctl(
            "click",
            json!({"selector": "#perpetual", "action_timeout_ms": 80}),
        )
        .await
        .unwrap_err();
        assert!(perp_err.to_string().contains("animating"));

        // 3. extract_content mainOnly vs full_page
        let md_main = obs("extract_content", json!({})).await.unwrap();
        assert!(md_main["markdown"].as_str().unwrap().contains("| A | B |"));
        let md_full = obs("extract_content", json!({"full_page": true}))
            .await
            .unwrap();
        assert!(md_full["markdown"].as_str().unwrap().contains("NAV"));

        // 4. wait_for_response (buffered + include_body + body error fallback + timeout + invalid)
        let wr = obs(
            "wait_for_response",
            json!({"url_pattern": "/api/orders", "status": 200, "include_body": true, "timeout_ms": 500}),
        )
        .await
        .unwrap();
        assert_eq!(wr["matched"], true);
        assert_eq!(wr["response"]["status"], 200);
        assert_eq!(wr["body"], "{\"ok\":true}");

        body_fail.store(1, Ordering::SeqCst);
        let wr_nobody = obs(
            "wait_for_response",
            json!({"url_pattern": "/api/orders", "include_body": true, "timeout_ms": 500}),
        )
        .await
        .unwrap();
        assert!(wr_nobody["body"].is_null());
        body_fail.store(0, Ordering::SeqCst);

        assert!(obs(
            "wait_for_response",
            json!({"url_pattern": "/never", "timeout_ms": 60})
        )
        .await
        .is_err());
        assert!(obs("wait_for_response", json!({})).await.is_err());

        // 5. set_viewport (metrics + color_scheme + reset + errors)
        let vp = ctl(
            "set_viewport",
            json!({"width": 1280, "height": 720, "device_scale_factor": 2.0, "mobile": false, "color_scheme": "dark"}),
        )
        .await
        .unwrap();
        assert_eq!(vp["width"], 1280);
        assert_eq!(vp["color_scheme"], "dark");
        let vp_scheme = ctl("set_viewport", json!({"color_scheme": "light"}))
            .await
            .unwrap();
        assert_eq!(vp_scheme["color_scheme"], "light");
        let vp_reset = ctl("set_viewport", json!({"reset": true})).await.unwrap();
        assert_eq!(vp_reset["reset"], true);
        for bad in [
            json!({}),
            json!({"width": 800}),
            json!({"width": 0, "height": 600}),
            json!({"color_scheme": "sepia"}),
        ] {
            assert!(ctl("set_viewport", bad).await.is_err());
        }

        // 6. print_pdf (Observe scope!) + delayed wait_for_response + missing data error
        let pdf = obs(
            "print_pdf",
            json!({"landscape": true, "print_background": false, "paper_width": 8.5, "paper_height": 11.0}),
        )
        .await
        .unwrap();
        assert_eq!(pdf["mime_type"], "application/pdf");
        assert_eq!(pdf["byte_length"], 9);

        let wr2 = obs(
            "wait_for_response",
            json!({"url_pattern": "/api/created", "status": 201, "timeout_ms": 500}),
        )
        .await
        .unwrap();
        assert_eq!(wr2["response"]["request_id"], "req-delayed");

        pdf_missing.store(1, Ordering::SeqCst);
        assert!(obs("print_pdf", json!({})).await.is_err());
        pdf_missing.store(0, Ordering::SeqCst);

        // 7. history (Observe scope!) with tab, all, browser (no CDP required), and invalid scope
        let hist_tab = obs("history", json!({})).await.unwrap();
        assert_eq!(hist_tab["current_index"], 3);
        assert_eq!(hist_tab["entries"].as_array().unwrap().len(), 4);
        let hist_lim = obs("history", json!({"limit": 2})).await.unwrap();
        assert_eq!(hist_lim["entries"].as_array().unwrap().len(), 2);
        assert_eq!(hist_lim["current_index"], 1);
        let hist_all = obs(
            "history",
            json!({"scope": "all", "query": "__bifrost_no_match__", "limit": 5}),
        )
        .await
        .unwrap();
        assert_eq!(hist_all["scope"], "all");
        assert_eq!(hist_all["entries"].as_array().unwrap().len(), 4);
        assert!(hist_all["browser_history"].is_array());
        assert!(obs("history", json!({"scope": "invalid"})).await.is_err());

        // scope="browser" succeeds without any live CDP connection!
        let mut offline_cfg = AutomationConfig::default();
        offline_cfg.browser_use.cdp_endpoint = Some("http://127.0.0.1:1".to_string());
        let hist_browser = svc
            .execute_command(
                "history",
                &json!({"scope": "browser", "query": "__bifrost_no_match__", "limit": 5}),
                AutomationScope::Observe,
                &offline_cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(hist_browser["scope"], "browser");
        assert!(hist_browser["browser_history"].is_array());

        // 8. profiles (Observe scope!)
        let profs = obs("profiles", json!({})).await.unwrap();
        assert!(profs["profiles"].is_array());

        // 9. Tab claiming: open_tab (claim default true vs false), tabs annotation & claimed_only, claim_tab, release_tab, finalize_tabs
        let t1 = ctl("open_tab", json!({"url": "https://example.com/a"}))
            .await
            .unwrap();
        assert_eq!(t1["id"], "tab-11");
        assert_eq!(t1["claimed"], true);
        let t2 = ctl(
            "open_tab",
            json!({"url": "https://example.com/b", "claim": false}),
        )
        .await
        .unwrap();
        assert_eq!(t2["id"], "tab-12");
        assert_eq!(t2["claimed"], false);

        let claimed_list = obs("tabs", json!({"claimed_only": true})).await.unwrap();
        let claimed_arr = claimed_list["tabs"].as_array().unwrap();
        assert_eq!(claimed_arr.len(), 1);
        assert_eq!(claimed_arr[0]["id"], "tab-11");
        assert_eq!(claimed_arr[0]["claimed"], true);

        let claimed_manual = ctl("claim_tab", json!({"tab_id": "tab-12"})).await.unwrap();
        assert_eq!(claimed_manual["claimed"], true);
        let released = ctl("release_tab", json!({"tab_id": "tab-12"}))
            .await
            .unwrap();
        assert_eq!(released["was_claimed"], true);
        assert!(ctl("claim_tab", json!({})).await.is_err());
        assert!(ctl("release_tab", json!({})).await.is_err());

        let fin = ctl("finalize_tabs", json!({})).await.unwrap();
        assert_eq!(fin["count"], 1);
        assert_eq!(fin["closed"][0], "tab-11");
        assert!(closed_targets.lock().contains(&"tab-11".to_string()));
        let fin_empty = ctl("finalize_tabs", json!({})).await.unwrap();
        assert_eq!(fin_empty["count"], 0);

        // 10. batch multi-step execution (success, stop_on_error true vs false, invalid/nested)
        let batch_ok = ctl(
            "batch",
            json!({
                "steps": [
                    { "command": "history", "args": { "limit": 2 } },
                    { "command": "set_viewport", "args": { "width": 1024, "height": 768 } },
                    { "command": "print_pdf", "args": {} }
                ]
            }),
        )
        .await
        .unwrap();
        assert_eq!(batch_ok["ok"], true);
        assert_eq!(batch_ok["completed"], 3);
        assert_eq!(
            batch_ok["results"][2]["result"]["mime_type"],
            "application/pdf"
        );

        let batch_stop = ctl(
            "batch",
            json!({
                "stop_on_error": true,
                "steps": [
                    { "command": "set_viewport", "args": {} },
                    { "command": "history", "args": {} }
                ]
            }),
        )
        .await
        .unwrap();
        assert_eq!(batch_stop["ok"], false);
        assert_eq!(batch_stop["completed"], 1);

        let batch_cont = ctl(
            "batch",
            json!({
                "stop_on_error": false,
                "steps": [
                    { "command": "set_viewport", "args": {} },
                    { "command": "history", "args": {} }
                ]
            }),
        )
        .await
        .unwrap();
        assert_eq!(batch_cont["ok"], false);
        assert_eq!(batch_cont["completed"], 2);
        assert_eq!(batch_cont["results"][0]["ok"], false);
        assert_eq!(batch_cont["results"][1]["ok"], true);

        assert!(ctl("batch", json!({"steps": [{"command": "batch"}]}))
            .await
            .is_err());
        assert!(obs("batch", json!({"steps": [{"command": "tabs"}]}))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn wait_for_response_waits_for_loading_finished_and_handles_loading_failed() {
        use futures_util::{SinkExt, StreamExt};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Arc;
        use tempfile::tempdir;
        use tokio::net::TcpListener;
        use tokio_tungstenite::tungstenite::Message;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ws_endpoint = format!("ws://{addr}/devtools/browser/body-wait");

        let finished_sent = Arc::new(AtomicBool::new(false));
        let finished_srv = finished_sent.clone();
        let body_attempts = Arc::new(AtomicUsize::new(0));
        let body_attempts_srv = body_attempts.clone();

        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let finished_flag = finished_srv.clone();
                let attempts = body_attempts_srv.clone();
                tokio::spawn(async move {
                    let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                        return;
                    };
                    while let Some(Ok(Message::Text(raw))) = ws.next().await {
                        let Ok(req) = serde_json::from_str::<Value>(&raw) else {
                            continue;
                        };
                        let id = req["id"].as_u64().unwrap_or(0);
                        let method = req["method"].as_str().unwrap_or("");
                        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

                        let reply = match method {
                            "Target.getTargets" => json!({
                                "id": id,
                                "result": {
                                    "targetInfos": [{
                                        "targetId": "tab-1",
                                        "type": "page",
                                        "title": "Body Wait Test",
                                        "url": "https://example.com/"
                                    }]
                                }
                            }),
                            "Target.attachToTarget" => {
                                json!({ "id": id, "result": { "sessionId": "sid-1" } })
                            }
                            "Network.enable" => {
                                // Emit responseReceived BEFORE loadingFinished (exact Chromium sequence)
                                // plus a second request that fails loading and a third whose body stays unavailable after finishing.
                                for ev in [
                                    json!({
                                        "method": "Network.responseReceived",
                                        "sessionId": "sid-1",
                                        "params": {
                                            "requestId": "req-stream",
                                            "timestamp": 1700000001.0,
                                            "response": {
                                                "url": "https://example.com/api/stream",
                                                "status": 200,
                                                "mimeType": "application/json"
                                            }
                                        }
                                    }),
                                    json!({
                                        "method": "Network.responseReceived",
                                        "sessionId": "sid-1",
                                        "params": {
                                            "requestId": "req-fail",
                                            "timestamp": 1700000002.0,
                                            "response": {
                                                "url": "https://example.com/api/fail",
                                                "status": 500,
                                                "mimeType": "application/json"
                                            }
                                        }
                                    }),
                                    json!({
                                        "method": "Network.loadingFailed",
                                        "sessionId": "sid-1",
                                        "params": {
                                            "requestId": "req-fail",
                                            "errorText": "net::ERR_CONNECTION_RESET"
                                        }
                                    }),
                                    json!({
                                        "method": "Network.responseReceived",
                                        "sessionId": "sid-1",
                                        "params": {
                                            "requestId": "req-empty-finished",
                                            "timestamp": 1700000003.0,
                                            "response": {
                                                "url": "https://example.com/api/empty",
                                                "status": 204,
                                                "mimeType": "text/plain"
                                            }
                                        }
                                    }),
                                    json!({
                                        "method": "Network.loadingFinished",
                                        "sessionId": "sid-1",
                                        "params": { "requestId": "req-empty-finished" }
                                    }),
                                ] {
                                    let _ = ws.send(Message::Text(ev.to_string().into())).await;
                                }
                                json!({ "id": id, "result": {} })
                            }
                            "Network.getResponseBody" => {
                                let req_id = params["requestId"].as_str().unwrap_or("");
                                if req_id == "req-stream" {
                                    let n = attempts.fetch_add(1, Ordering::SeqCst);
                                    if !finished_flag.load(Ordering::SeqCst) {
                                        // Simulate Chromium rejecting body read before loadingFinished,
                                        // then delivering loadingFinished shortly after.
                                        if n >= 1 {
                                            finished_flag.store(true, Ordering::SeqCst);
                                            let _ = ws
                                                .send(Message::Text(
                                                    json!({
                                                        "method": "Network.loadingFinished",
                                                        "sessionId": "sid-1",
                                                        "params": { "requestId": "req-stream" }
                                                    })
                                                    .to_string()
                                                    .into(),
                                                ))
                                                .await;
                                        }
                                        json!({
                                            "id": id,
                                            "error": {
                                                "code": -32000,
                                                "message": "No data found for resource with given identifier"
                                            }
                                        })
                                    } else {
                                        json!({
                                            "id": id,
                                            "result": {
                                                "body": "{\"items\":[1,2,3]}",
                                                "base64Encoded": false
                                            }
                                        })
                                    }
                                } else {
                                    json!({
                                        "id": id,
                                        "error": {
                                            "code": -32000,
                                            "message": "No data found for resource with given identifier"
                                        }
                                    })
                                }
                            }
                            _ => json!({ "id": id, "result": {} }),
                        };
                        let _ = ws.send(Message::Text(reply.to_string().into())).await;
                    }
                });
            }
        });

        let dir = tempdir().unwrap();
        let mut cfg = AutomationConfig::default();
        cfg.browser_use.cdp_endpoint = Some(ws_endpoint);
        let svc = BrowserService::new(AbortSwitch::new());

        // 1. responseReceived -> getResponseBody not ready -> loadingFinished -> getResponseBody returns JSON body!
        let ok_res = svc
            .execute_command(
                "wait_for_response",
                &json!({
                    "url_pattern": "/api/stream",
                    "status": 200,
                    "include_body": true,
                    "timeout_ms": 2000
                }),
                AutomationScope::Observe,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(ok_res["matched"], true);
        assert_eq!(ok_res["body"], "{\"items\":[1,2,3]}");
        assert_eq!(ok_res["base64_encoded"], false);
        assert!(ok_res.get("body_error").is_none());
        assert!(body_attempts.load(Ordering::SeqCst) >= 3);

        // 2. loadingFailed surfaces clear diagnostic body_error instead of silent null.
        let fail_res = svc
            .execute_command(
                "wait_for_response",
                &json!({
                    "url_pattern": "/api/fail",
                    "include_body": true,
                    "timeout_ms": 500
                }),
                AutomationScope::Observe,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap();
        assert!(fail_res["body"].is_null());
        assert!(fail_res["body_error"]
            .as_str()
            .unwrap_or_default()
            .contains("ERR_CONNECTION_RESET"));

        // 3. loadingFinished already seen but body genuinely unavailable stops after bounded retries and sets body_error.
        let empty_res = svc
            .execute_command(
                "wait_for_response",
                &json!({
                    "url_pattern": "/api/empty",
                    "include_body": true,
                    "timeout_ms": 2000
                }),
                AutomationScope::Observe,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap();
        assert!(empty_res["body"].is_null());
        assert!(empty_res["body_error"]
            .as_str()
            .unwrap_or_default()
            .contains("No data found for resource"));
    }

    #[tokio::test]
    async fn click_handles_background_tab_activation_and_hidden_tab_dom_fallback() {
        use futures_util::{SinkExt, StreamExt};
        use std::sync::atomic::{AtomicU8, Ordering};
        use std::sync::Arc;
        use tempfile::tempdir;
        use tokio::net::TcpListener;
        use tokio_tungstenite::tungstenite::Message;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ws_endpoint = format!("ws://{addr}/devtools/browser/hidden-click");

        // Mode 0: hidden -> becomes visible on Page.bringToFront (normal background tab)
        // Mode 1: permanently hidden even after Page.bringToFront (locked screen / minimized window)
        // Mode 2: permanently hidden + no DOM element at coordinates
        let mode = Arc::new(AtomicU8::new(0));
        let mode_srv = mode.clone();
        let visibility_visible = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let vis_srv = visibility_visible.clone();
        let methods = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
        let methods_srv = methods.clone();

        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let m = mode_srv.clone();
                let vis = vis_srv.clone();
                let rec = methods_srv.clone();
                tokio::spawn(async move {
                    let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                        return;
                    };
                    while let Some(Ok(Message::Text(raw))) = ws.next().await {
                        let Ok(req) = serde_json::from_str::<Value>(&raw) else {
                            continue;
                        };
                        let id = req["id"].as_u64().unwrap_or(0);
                        let method = req["method"].as_str().unwrap_or("");
                        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                        rec.lock().push(method.to_string());

                        let reply = match method {
                            "Target.getTargets" => json!({
                                "id": id,
                                "result": {
                                    "targetInfos": [{
                                        "targetId": "tab-bg",
                                        "type": "page",
                                        "title": "Hidden Tab",
                                        "url": "https://example.com/"
                                    }]
                                }
                            }),
                            "Target.attachToTarget" => {
                                json!({ "id": id, "result": { "sessionId": "sid-bg" } })
                            }
                            "Page.bringToFront" => {
                                if m.load(Ordering::SeqCst) == 0 {
                                    vis.store(true, Ordering::SeqCst);
                                }
                                json!({ "id": id, "result": {} })
                            }
                            "Accessibility.getFullAXTree" => json!({
                                "id": id,
                                "result": {
                                    "nodes": [{
                                        "nodeId": "n1",
                                        "role": { "value": "button" },
                                        "name": { "value": "Submit" },
                                        "backendDOMNodeId": 77,
                                        "childIds": []
                                    }]
                                }
                            }),
                            "Page.getFrameTree" => json!({
                                "id": id,
                                "result": { "frameTree": { "frame": { "id": "root" }, "childFrames": [] } }
                            }),
                            "DOM.resolveNode" => json!({
                                "id": id,
                                "result": { "object": { "objectId": "obj-77" } }
                            }),
                            "DOM.getBoxModel" => json!({
                                "id": id,
                                "result": {
                                    "model": {
                                        "content": [10.0, 20.0, 90.0, 20.0, 90.0, 60.0, 10.0, 60.0]
                                    }
                                }
                            }),
                            "Runtime.callFunctionOn" => {
                                let decl = params["functionDeclaration"].as_str().unwrap_or("");
                                if decl.contains("el.click") {
                                    if m.load(Ordering::SeqCst) == 3 {
                                        json!({
                                            "id": id,
                                            "result": { "exceptionDetails": { "text": "click exploded" } }
                                        })
                                    } else if m.load(Ordering::SeqCst) == 4 {
                                        json!({
                                            "id": id,
                                            "result": { "result": { "value": { "found": false, "reason": "detached" } } }
                                        })
                                    } else {
                                        json!({
                                            "id": id,
                                            "result": { "result": { "value": { "found": true, "tag": "button" } } }
                                        })
                                    }
                                } else {
                                    json!({
                                        "id": id,
                                        "result": {
                                            "result": {
                                                "value": {
                                                    "ok": true, "ready": true, "found": true, "occluded": false,
                                                    "cx": 50.0, "cy": 40.0, "x": 10.0, "y": 20.0, "width": 80.0, "height": 40.0
                                                }
                                            }
                                        }
                                    })
                                }
                            }
                            "Runtime.evaluate" => {
                                let expr = params["expression"].as_str().unwrap_or("");
                                if expr == "document.visibilityState" {
                                    let state = if vis.load(Ordering::SeqCst) {
                                        "visible"
                                    } else {
                                        "hidden"
                                    };
                                    json!({ "id": id, "result": { "result": { "value": state } } })
                                } else if expr.contains("deepElementFromPoint") {
                                    if m.load(Ordering::SeqCst) == 2 {
                                        json!({
                                            "id": id,
                                            "result": { "result": { "value": { "found": false, "reason": "no DOM element at coordinates" } } }
                                        })
                                    } else {
                                        json!({
                                            "id": id,
                                            "result": { "result": { "value": { "found": true, "tag": "button" } } }
                                        })
                                    }
                                } else if expr.contains("el.click") {
                                    if m.load(Ordering::SeqCst) == 2 {
                                        json!({
                                            "id": id,
                                            "result": { "result": { "value": { "found": false, "reason": "selector not found" } } }
                                        })
                                    } else {
                                        json!({
                                            "id": id,
                                            "result": { "result": { "value": { "found": true, "tag": "button" } } }
                                        })
                                    }
                                } else if expr.contains("getBoundingClientRect")
                                    && expr.contains("ok:")
                                {
                                    json!({
                                        "id": id,
                                        "result": {
                                            "result": {
                                                "value": {
                                                    "ok": true, "ready": true, "found": true, "occluded": false,
                                                    "cx": 50.0, "cy": 40.0, "x": 10.0, "y": 20.0, "width": 80.0, "height": 40.0
                                                }
                                            }
                                        }
                                    })
                                } else if expr.contains("getBoundingClientRect") {
                                    json!({
                                        "id": id,
                                        "result": { "result": { "value": { "found": true, "x": 50.0, "y": 40.0 } } }
                                    })
                                } else {
                                    json!({ "id": id, "result": { "result": { "value": true } } })
                                }
                            }
                            _ => json!({ "id": id, "result": {} }),
                        };
                        let _ = ws.send(Message::Text(reply.to_string().into())).await;
                    }
                });
            }
        });

        let dir = tempdir().unwrap();
        let mut cfg = AutomationConfig::default();
        cfg.browser_use.cdp_endpoint = Some(ws_endpoint);
        let svc = BrowserService::new(AbortSwitch::new());

        // Capture AX state so element_index 1 resolves to backend_node_id 77.
        svc.execute_command(
            "state",
            &json!({}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();

        // 1. Background tab awakens via Page.bringToFront -> dispatches trusted cdp_input click!
        methods.lock().clear();
        let bg_res = svc
            .execute_command(
                "click",
                &json!({ "x": 50.0, "y": 40.0 }),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(bg_res["clicked"]["method"], "cdp_input");
        {
            let recorded = methods.lock();
            assert!(recorded.iter().any(|m| m == "Page.bringToFront"));
            assert!(recorded.iter().any(|m| m == "Input.dispatchMouseEvent"));
        }

        // 2. Permanently hidden tab (screen locked / minimized): element_index, selector, point click, and hover
        //    use DOM fallback without stalling on Input.dispatchMouseEvent!
        mode.store(1, Ordering::SeqCst);
        visibility_visible.store(false, Ordering::SeqCst);
        methods.lock().clear();

        let by_idx = svc
            .execute_command(
                "click",
                &json!({ "element_index": 1 }),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(by_idx["clicked"]["method"], "dom_fallback");
        assert_eq!(by_idx["clicked"]["visibility_state"], "hidden");

        let by_sel = svc
            .execute_command(
                "click",
                &json!({ "selector": "#submit", "button": "right" }),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(by_sel["clicked"]["method"], "dom_fallback");

        let by_pt = svc
            .execute_command(
                "click",
                &json!({ "x": 50.0, "y": 40.0, "button": "middle", "click_count": 2 }),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(by_pt["clicked"]["method"], "dom_fallback");

        svc.execute_command(
            "hover",
            &json!({ "x": 50.0, "y": 40.0 }),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();

        {
            let recorded = methods.lock();
            assert!(
                !recorded.iter().any(|m| m == "Input.dispatchMouseEvent"),
                "permanently hidden tab must not stall on Input.dispatchMouseEvent"
            );
        }

        // 3. Permanently hidden tab error paths: missing element at (x, y), selector missing,
        //    callFunctionOn exception, callFunctionOn found=false, plus direct CdpSession::click_point fallback.
        mode.store(2, Ordering::SeqCst);
        let err = svc
            .execute_command(
                "click",
                &json!({ "x": 5.0, "y": 5.0 }),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("visibilityState='hidden'"));

        let sel_err = svc
            .execute_command(
                "click",
                &json!({ "selector": "#missing", "auto_wait": false }),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap_err();
        assert!(sel_err.to_string().contains("selector not found"));

        mode.store(3, Ordering::SeqCst);
        let exc_err = svc
            .execute_command(
                "click",
                &json!({ "element_index": 1, "auto_wait": false }),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap_err();
        assert!(exc_err
            .to_string()
            .contains("DOM click fallback threw exception"));

        mode.store(4, Ordering::SeqCst);
        let nf_err = svc
            .execute_command(
                "click",
                &json!({ "element_index": 1, "auto_wait": false }),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap_err();
        assert!(nf_err.to_string().contains("detached"));

        mode.store(1, Ordering::SeqCst);
        let mut direct_session =
            CdpSession::connect(cfg.browser_use.cdp_endpoint.as_deref().unwrap())
                .await
                .unwrap();
        direct_session.attach_to_target("tab-bg").await.unwrap();
        direct_session
            .click_point(50.0, 40.0, crate::computer::MouseButton::Left, 1)
            .await
            .unwrap();
    }
}
