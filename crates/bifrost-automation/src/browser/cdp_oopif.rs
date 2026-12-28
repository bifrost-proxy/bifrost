use std::collections::HashSet;

use serde_json::{json, Value};

use crate::ax::AxElement;
use crate::browser::cdp::{quad_rect, CdpSession, OopifSessionInfo};
use crate::browser::cdp_actions::{
    is_interactive_ax_role, parse_cdp_ax_nodes, parse_dom_snapshot_bounds, MAX_BOUNDS_ELEMENTS,
};
use crate::browser::cdp_extra::ResolvedElementRef;
use crate::config::{AutomationError, Result};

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
        if self.is_broken() || !self.supports_oopif_sessions() {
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

    /// Resolves the viewport offset `(x, y)` of the `<iframe>` element in the current tab
    /// that owns `target_id`. Returns `None` when `DOM.getFrameOwner` fails (meaning the
    /// OOPIF target belongs to a different tab or is detached) or when the owner geometry
    /// cannot be resolved, preventing silent `(0.0, 0.0)` coordinate corruption.
    pub(crate) async fn resolve_oopif_iframe_offset(
        &mut self,
        target_id: &str,
        scroll_into_view: bool,
    ) -> Option<(f64, f64)> {
        let owner = self
            .send_command("DOM.getFrameOwner", json!({ "frameId": target_id }))
            .await
            .ok()?;
        let owner_node_id = owner.get("backendNodeId").and_then(Value::as_i64)?;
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
                            return Some((ox, oy));
                        }
                    }
                }
            }
        }
        let box_res = self
            .send_command("DOM.getBoxModel", json!({ "backendNodeId": owner_node_id }))
            .await
            .ok()?;
        let quad = box_res
            .pointer("/model/content")
            .or_else(|| box_res.pointer("/model/border"))
            .and_then(Value::as_array)?;
        let rect = quad_rect(quad).ok()?;
        (rect.x.is_finite() && rect.y.is_finite()).then_some((rect.x, rect.y))
    }

    pub(crate) async fn refresh_oopif_offset(
        &mut self,
        target_id: &str,
        scroll_into_view: bool,
    ) -> Result<(f64, f64)> {
        let Some(offset) = self
            .resolve_oopif_iframe_offset(target_id, scroll_into_view)
            .await
        else {
            return Err(AutomationError::BrowserCdp(format!(
                "OOPIF '{target_id}' frame owner offset unavailable on current tab; re-capture browser state"
            )));
        };
        if let Some(info) = self.oopif_sessions.get_mut(target_id) {
            info.offset_x = offset.0;
            info.offset_y = offset.1;
        }
        Ok(offset)
    }

    /// Best-effort discovery and AX tree stitching for cross-origin OOPIF (`type == "iframe"`)
    /// targets over WebSocket and Bifrost Extension transports using flattened CDP sessions.
    /// Verifies each candidate iframe belongs to the current tab via `DOM.getFrameOwner` BEFORE
    /// attaching so other tabs' OOPIFs are never stitched in and offsets never silently fall back
    /// to `(0.0, 0.0)`.
    pub(crate) async fn collect_oopif_ax_elements(
        &mut self,
        known_frame_ids: &HashSet<String>,
        depth: usize,
        remaining: usize,
        start_index: usize,
        include_bounds: bool,
    ) -> Result<Vec<AxElement>> {
        self.detach_oopif_sessions().await;
        if !self.supports_oopif_sessions() || remaining == 0 {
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
            // Verify tab ownership and resolve real viewport offset BEFORE attaching.
            let Some((offset_x, offset_y)) =
                self.resolve_oopif_iframe_offset(&target_id, false).await
            else {
                if self.is_broken() {
                    return Err(AutomationError::BrowserCdp(
                        "CDP transport closed while resolving OOPIF frame owner".to_string(),
                    ));
                }
                continue;
            };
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
                        let oopif_snap = match self
                            .send_session_command(
                                &sid,
                                "DOMSnapshot.captureSnapshot",
                                json!({
                                    "computedStyles": [],
                                    "includePaintOrder": false,
                                    "includeDOMRects": false
                                }),
                            )
                            .await
                        {
                            Ok(val) => parse_dom_snapshot_bounds(&val),
                            Err(_) if !self.is_broken() => None,
                            Err(e) => return Err(e),
                        };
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
                            if let Some(ref snap) = oopif_snap {
                                if let Some(mut rect) =
                                    snap.bounds_by_backend_id.get(&node_id).cloned()
                                {
                                    rect.x += offset_x;
                                    rect.y += offset_y;
                                    el.bounds = Some(rect);
                                }
                                continue;
                            }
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
}
