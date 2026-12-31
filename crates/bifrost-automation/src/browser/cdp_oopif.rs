use std::collections::HashSet;

use serde_json::{json, Value};

use crate::ax::AxElement;
use crate::browser::cdp::{quad_rect, CdpSession, OopifSessionInfo};
use crate::browser::cdp_actions::{
    is_interactive_ax_role, parse_cdp_ax_nodes_with_options, parse_dom_snapshot_bounds,
    MAX_BOUNDS_ELEMENTS,
};
use crate::browser::cdp_ax::collect_frame_parent_map;
use crate::browser::cdp_dom::VIEWPORT_RECT_DEEP_JS;
use crate::browser::cdp_extra::ResolvedElementRef;
use crate::computer::MouseButton;
use crate::config::{AutomationError, Result};

const MAX_FRAME_CHAIN_DEPTH: usize = 16;

type OopifFrontier = (Option<String>, Option<String>, (f64, f64));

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

    /// Ensures an OOPIF target referenced by `target` is attached in `self.oopif_sessions`,
    /// discovering and attaching nested parent OOPIF sessions on demand if the tab session was
    /// reconnected after `browser state`.
    pub(crate) async fn ensure_oopif_context(
        &mut self,
        target: Option<&ResolvedElementRef>,
    ) -> Result<(Option<String>, (f64, f64))> {
        let Some(target_id) = target.and_then(ResolvedElementRef::oopif_target_id) else {
            return Ok((None, (0.0, 0.0)));
        };
        if let Some(info) = self.oopif_sessions.get(target_id) {
            return Ok((
                Some(info.session_id.clone()),
                (info.offset_x, info.offset_y),
            ));
        }
        if !self.supports_oopif_sessions() {
            return Ok((None, (0.0, 0.0)));
        }
        let _ = self.discover_oopif_sessions_recursive().await?;
        Ok(self.oopif_context(target))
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

    /// Resolves the content-box rect `(x, y, width, height)` of the `<iframe>` element inside
    /// `parent_session_id` (or the main session when `None`) that owns `child_frame_id`.
    /// When `include_same_origin_ancestors` is true, accumulates any same-origin ancestor
    /// `frameElement` offsets inside `parent_session_id`.
    pub(crate) async fn resolve_frame_owner_rect_in_session(
        &mut self,
        parent_session_id: Option<&str>,
        child_frame_id: &str,
        scroll_into_view: bool,
        include_same_origin_ancestors: bool,
    ) -> Option<(f64, f64, f64, f64)> {
        let owner = self
            .send_scoped_command(
                parent_session_id,
                "DOM.getFrameOwner",
                json!({ "frameId": child_frame_id }),
            )
            .await
            .ok()?;
        let owner_node_id = owner.get("backendNodeId").and_then(Value::as_i64)?;
        if let Ok(resolved) = self
            .send_scoped_command(
                parent_session_id,
                "DOM.resolveNode",
                json!({ "backendNodeId": owner_node_id }),
            )
            .await
        {
            if let Some(obj_id) = resolved.pointer("/object/objectId").and_then(Value::as_str) {
                let (prelude, scroll_stmt, rect_expr) = match (include_same_origin_ancestors, scroll_into_view) {
                    (true, true) => (VIEWPORT_RECT_DEEP_JS, "scrollElementIntoViewDeep(this);", "getViewportRectDeep(this)"),
                    (true, false) => (VIEWPORT_RECT_DEEP_JS, "", "getViewportRectDeep(this)"),
                    (false, true) => ("", "if (typeof this.scrollIntoView === 'function') this.scrollIntoView({ block: 'center', inline: 'center' });", "this.getBoundingClientRect()"),
                    (false, false) => ("", "", "this.getBoundingClientRect()"),
                };
                let fn_decl = format!(
                    "function() {{ {prelude} {scroll_stmt} const r = {rect_expr}; const fwin = (this.ownerDocument && this.ownerDocument.defaultView) || window; const cs = fwin && typeof fwin.getComputedStyle === 'function' ? fwin.getComputedStyle(this) : null; const bl = cs ? (parseFloat(cs.borderLeftWidth) || 0) : 0; const bt = cs ? (parseFloat(cs.borderTopWidth) || 0) : 0; const pl = cs ? (parseFloat(cs.paddingLeft) || 0) : 0; const pt = cs ? (parseFloat(cs.paddingTop) || 0) : 0; const br = cs ? (parseFloat(cs.borderRightWidth) || 0) : 0; const bb = cs ? (parseFloat(cs.borderBottomWidth) || 0) : 0; const pr = cs ? (parseFloat(cs.paddingRight) || 0) : 0; const pb = cs ? (parseFloat(cs.paddingBottom) || 0) : 0; return {{ oopif_x: r.left + bl + pl, oopif_y: r.top + bt + pt, oopif_w: Math.max(0, r.width - bl - br - pl - pr), oopif_h: Math.max(0, r.height - bt - bb - pt - pb) }}; }}"
                );
                if let Ok(call_res) = self
                    .send_scoped_command(
                        parent_session_id,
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
                            let ow = call_res
                                .pointer("/result/value/oopif_w")
                                .and_then(Value::as_f64)
                                .filter(|v| v.is_finite() && *v >= 0.0)
                                .unwrap_or(0.0);
                            let oh = call_res
                                .pointer("/result/value/oopif_h")
                                .and_then(Value::as_f64)
                                .filter(|v| v.is_finite() && *v >= 0.0)
                                .unwrap_or(0.0);
                            return Some((ox, oy, ow, oh));
                        }
                    }
                }
            }
        }
        let box_res = self
            .send_scoped_command(
                parent_session_id,
                "DOM.getBoxModel",
                json!({ "backendNodeId": owner_node_id }),
            )
            .await
            .ok()?;
        let quad = box_res
            .pointer("/model/content")
            .or_else(|| box_res.pointer("/model/border"))
            .and_then(Value::as_array)?;
        let rect = quad_rect(quad).ok()?;
        (rect.x.is_finite() && rect.y.is_finite()).then_some((
            rect.x,
            rect.y,
            rect.width,
            rect.height,
        ))
    }

    fn oopif_ancestor_chain(&self, target_id: &str) -> Vec<(Option<String>, String)> {
        let mut chain = Vec::new();
        let mut visited = HashSet::new();
        let mut cur = target_id.to_string();
        for _ in 0..MAX_FRAME_CHAIN_DEPTH {
            if !visited.insert(cur.clone()) {
                break;
            }
            let parent = self
                .oopif_sessions
                .get(&cur)
                .and_then(|info| info.parent_target_id.clone());
            chain.push((parent.clone(), cur));
            match parent {
                Some(pid) => cur = pid,
                None => break,
            }
        }
        chain.reverse();
        chain
    }

    fn oopif_depth(&self, target_id: &str) -> usize {
        self.oopif_ancestor_chain(target_id).len()
    }

    /// Refreshes the cumulative top-level viewport offset `(x, y)` of `target_id` across
    /// arbitrary single-layer or multi-layer nested OOPIF ancestors.
    pub(crate) async fn refresh_oopif_offset(
        &mut self,
        target_id: &str,
        scroll_into_view: bool,
    ) -> Result<(f64, f64)> {
        let chain = self.oopif_ancestor_chain(target_id);
        let mut total_x = 0.0;
        let mut total_y = 0.0;
        for (parent_tid, child_tid) in chain {
            let parent_sid = parent_tid
                .as_deref()
                .and_then(|pid| self.oopif_sessions.get(pid).map(|i| i.session_id.clone()));
            let Some((dx, dy, w, h)) = self
                .resolve_frame_owner_rect_in_session(
                    parent_sid.as_deref(),
                    &child_tid,
                    scroll_into_view,
                    true,
                )
                .await
            else {
                return Err(AutomationError::BrowserCdp(format!(
                    "OOPIF '{child_tid}' frame owner offset unavailable on current tab; re-capture browser state"
                )));
            };
            total_x += dx;
            total_y += dy;
            if let Some(info) = self.oopif_sessions.get_mut(&child_tid) {
                info.offset_x = total_x;
                info.offset_y = total_y;
                if w > 0.0 || h > 0.0 {
                    info.width = w;
                    info.height = h;
                }
            }
        }
        Ok((total_x, total_y))
    }

    /// Resolves the cumulative top-level viewport offset `(x, y)` for any child frame
    /// (including single-layer and multi-layer nested cross-origin iframes whose AX tree was
    /// captured via `Page.getFrameTree` + `Accessibility.getFullAXTree({ frameId })`).
    pub(crate) async fn resolve_child_frame_viewport_offset(
        &mut self,
        frame_id: &str,
        scroll_into_view: bool,
    ) -> Result<(f64, f64)> {
        if let Some(oopif_tid) = frame_id.strip_prefix("oopif:") {
            return self.refresh_oopif_offset(oopif_tid, scroll_into_view).await;
        }
        if let Some(info) = self.oopif_sessions.get(frame_id) {
            let _ = info;
            return self.refresh_oopif_offset(frame_id, scroll_into_view).await;
        }

        let (root_id, parent_map) = match self.send_command("Page.getFrameTree", json!({})).await {
            Ok(tree) => collect_frame_parent_map(&tree),
            Err(_) if !self.is_broken() => (None, Default::default()),
            Err(e) => return Err(e),
        };
        if root_id.as_deref() == Some(frame_id) {
            return Ok((0.0, 0.0));
        }

        let mut chain: Vec<(Option<String>, String)> = Vec::new();
        let mut visited = HashSet::new();
        let mut cur = frame_id.to_string();
        for _ in 0..MAX_FRAME_CHAIN_DEPTH {
            if !visited.insert(cur.clone()) {
                break;
            }
            if root_id.as_deref() == Some(cur.as_str()) {
                break;
            }
            let parent = parent_map.get(&cur).cloned();
            chain.push((parent.clone(), cur));
            match parent {
                Some(pid) if root_id.as_deref() != Some(pid.as_str()) => cur = pid,
                _ => break,
            }
        }
        chain.reverse();
        if chain.is_empty() {
            chain.push((None, frame_id.to_string()));
        }

        let mut total_x = 0.0;
        let mut total_y = 0.0;
        let mut all_resolved = true;
        let mut temp_sessions: Vec<String> = Vec::new();
        for (parent_fid, child_fid) in &chain {
            let mut resolved = self
                .resolve_frame_owner_rect_in_session(None, child_fid, scroll_into_view, false)
                .await;
            if resolved.is_none() && !self.is_broken() {
                if let Some(pfid) = parent_fid.as_deref() {
                    if root_id.as_deref() != Some(pfid) && self.supports_oopif_sessions() {
                        let parent_sid = if let Some(info) = self.oopif_sessions.get(pfid) {
                            Some(info.session_id.clone())
                        } else if let Ok(att) = self
                            .send_browser_command(
                                "Target.attachToTarget",
                                json!({ "targetId": pfid, "flatten": true }),
                            )
                            .await
                        {
                            let sid = att
                                .get("sessionId")
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            if let Some(ref s) = sid {
                                temp_sessions.push(s.clone());
                            }
                            sid
                        } else {
                            None
                        };
                        if let Some(psid) = parent_sid.as_deref() {
                            resolved = self
                                .resolve_frame_owner_rect_in_session(
                                    Some(psid),
                                    child_fid,
                                    scroll_into_view,
                                    false,
                                )
                                .await;
                        }
                    }
                }
            }
            if let Some((dx, dy, _, _)) = resolved {
                total_x += dx;
                total_y += dy;
            } else {
                all_resolved = false;
                break;
            }
        }
        for sid in temp_sessions {
            if self.is_broken() {
                break;
            }
            let _ = self
                .send_browser_command("Target.detachFromTarget", json!({ "sessionId": sid }))
                .await;
        }
        if all_resolved {
            return Ok((total_x, total_y));
        }
        if self.is_broken() {
            return Err(AutomationError::BrowserCdp(
                "CDP transport closed while resolving nested iframe viewport offset".to_string(),
            ));
        }

        // Fallback: DOMSnapshot.captureSnapshot computes the exact same BFS frame origins
        // used by `browser state`.
        if let Ok(val) = self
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
            if let Some(snap) = parse_dom_snapshot_bounds(&val) {
                if let Some(&(ox, oy)) = snap.frame_origins_by_id.get(frame_id) {
                    return Ok((ox, oy));
                }
            }
        }

        Err(AutomationError::BrowserCdp(format!(
            "child frame '{frame_id}' viewport offset unavailable on current tab; re-capture browser state"
        )))
    }

    /// Discovers and attaches all tab-owned OOPIF targets recursively (single-layer and
    /// arbitrary multi-layer nested OOPIFs) without capturing AX trees.
    async fn discover_oopif_sessions_recursive(&mut self) -> Result<usize> {
        if !self.supports_oopif_sessions() {
            return Ok(0);
        }
        let targets_res = match self
            .send_browser_command("Target.getTargets", json!({}))
            .await
        {
            Ok(v) => v,
            Err(_) if !self.is_broken() => return Ok(0),
            Err(e) => return Err(e),
        };
        let mut pending: Vec<String> = targets_res
            .get("targetInfos")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|t| t.get("type").and_then(Value::as_str) == Some("iframe"))
            .filter_map(|t| t.get("targetId").and_then(Value::as_str))
            .filter(|id| !id.is_empty() && !self.oopif_sessions.contains_key(*id))
            .map(str::to_string)
            .collect();

        let mut frontiers: Vec<OopifFrontier> = vec![(None, None, (0.0, 0.0))];
        for (tid, info) in &self.oopif_sessions {
            frontiers.push((
                Some(tid.clone()),
                Some(info.session_id.clone()),
                (info.offset_x, info.offset_y),
            ));
        }

        let mut attached_count = 0usize;
        for _ in 0..MAX_FRAME_CHAIN_DEPTH {
            if pending.is_empty() || frontiers.is_empty() {
                break;
            }
            let mut next_frontiers = Vec::new();
            let mut remaining = Vec::new();
            for target_id in pending {
                let mut matched = None;
                for (parent_tid, parent_sid, (px, py)) in &frontiers {
                    if let Some((dx, dy, w, h)) = self
                        .resolve_frame_owner_rect_in_session(
                            parent_sid.as_deref(),
                            &target_id,
                            false,
                            true,
                        )
                        .await
                    {
                        matched = Some((parent_tid.clone(), px + dx, py + dy, w, h));
                        break;
                    }
                    if self.is_broken() {
                        return Err(AutomationError::BrowserCdp(
                            "CDP transport closed while discovering OOPIF sessions".to_string(),
                        ));
                    }
                }
                let Some((parent_tid, offset_x, offset_y, width, height)) = matched else {
                    remaining.push(target_id);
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
                self.oopif_sessions.insert(
                    target_id.clone(),
                    OopifSessionInfo {
                        session_id: sid.clone(),
                        parent_target_id: parent_tid,
                        offset_x,
                        offset_y,
                        width,
                        height,
                    },
                );
                attached_count += 1;
                next_frontiers.push((Some(target_id), Some(sid), (offset_x, offset_y)));
            }
            if next_frontiers.is_empty() {
                break;
            }
            frontiers = next_frontiers;
            pending = remaining;
        }
        Ok(attached_count)
    }

    /// Best-effort DOM click piercing into attached/discoverable OOPIF sessions when a
    /// coordinate click (`x`, `y`) lands on a cross-origin `<iframe>` in a hidden background tab.
    pub(crate) async fn dispatch_dom_click_in_oopif_at_point(
        &mut self,
        x: f64,
        y: f64,
        button: MouseButton,
        click_count: u32,
    ) -> Result<Option<Value>> {
        if !self.supports_oopif_sessions() {
            return Ok(None);
        }
        if self.oopif_sessions.is_empty() {
            let _ = self.discover_oopif_sessions_recursive().await?;
        }
        if self.oopif_sessions.is_empty() {
            return Ok(None);
        }

        // Refresh live offsets so scrolling or layout shifts before click stay exact.
        let known_ids: Vec<String> = self.oopif_sessions.keys().cloned().collect();
        for tid in &known_ids {
            let _ = self.refresh_oopif_offset(tid, false).await;
            if self.is_broken() {
                return Err(AutomationError::BrowserCdp(
                    "CDP transport closed while refreshing OOPIF offset for background click"
                        .to_string(),
                ));
            }
        }

        // Prefer deepest nested OOPIF whose known bounding box contains `(x, y)`.
        let mut candidates: Vec<(usize, bool, f64, String, String, f64, f64)> = self
            .oopif_sessions
            .iter()
            .filter_map(|(tid, info)| {
                let lx = x - info.offset_x;
                let ly = y - info.offset_y;
                if lx < 0.0 || ly < 0.0 {
                    return None;
                }
                let has_dims = info.width > 0.0 && info.height > 0.0;
                if has_dims && (lx > info.width || ly > info.height) {
                    return None;
                }
                let area = if has_dims {
                    info.width * info.height
                } else {
                    f64::INFINITY
                };
                Some((
                    self.oopif_depth(tid),
                    has_dims,
                    area,
                    tid.clone(),
                    info.session_id.clone(),
                    lx,
                    ly,
                ))
            })
            .collect();

        candidates.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.total_cmp(&b.2))
        });

        for (_, _, _, _, sid, lx, ly) in candidates {
            let val = match self
                .probe_and_dom_click_at_point_in_session(Some(&sid), lx, ly, button, click_count)
                .await
            {
                Ok(v) => v,
                Err(_) if !self.is_broken() => continue,
                Err(e) => return Err(e),
            };
            if val.get("found").and_then(Value::as_bool) == Some(true) {
                return Ok(Some(val));
            }
        }
        Ok(None)
    }

    /// Best-effort recursive discovery and AX tree stitching for cross-origin OOPIF
    /// (`type == "iframe"`) targets (single-layer and arbitrary multi-layer nested OOPIFs)
    /// over WebSocket and Bifrost Extension transports using flattened CDP sessions.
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
        interactive_only: bool,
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
        let mut pending_ids: Vec<String> = targets_res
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
        let mut frontiers: Vec<OopifFrontier> = vec![(None, None, (0.0, 0.0))];

        for _ in 0..MAX_FRAME_CHAIN_DEPTH {
            if pending_ids.is_empty() || frontiers.is_empty() || stitched.len() >= remaining {
                break;
            }
            let mut next_frontiers = Vec::new();
            let mut unresolved = Vec::new();

            for target_id in pending_ids {
                if stitched.len() >= remaining {
                    break;
                }
                // Verify tab ownership and resolve cumulative viewport offset BEFORE attaching.
                let mut matched = None;
                for (parent_tid, parent_sid, (px, py)) in &frontiers {
                    if let Some((dx, dy, w, h)) = self
                        .resolve_frame_owner_rect_in_session(
                            parent_sid.as_deref(),
                            &target_id,
                            false,
                            true,
                        )
                        .await
                    {
                        matched = Some((parent_tid.clone(), px + dx, py + dy, w, h));
                        break;
                    }
                    if self.is_broken() {
                        return Err(AutomationError::BrowserCdp(
                            "CDP transport closed while resolving OOPIF frame owner".to_string(),
                        ));
                    }
                }
                let Some((parent_tid, offset_x, offset_y, width, height)) = matched else {
                    unresolved.push(target_id);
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
                                parent_target_id: parent_tid,
                                offset_x,
                                offset_y,
                                width,
                                height,
                            },
                        );
                        next_frontiers.push((
                            Some(target_id.clone()),
                            Some(sid.clone()),
                            (offset_x, offset_y),
                        ));
                        let nodes = res
                            .get("nodes")
                            .and_then(Value::as_array)
                            .map(Vec::as_slice)
                            .unwrap_or(&[]);
                        let frame_tag = format!("oopif:{target_id}");
                        let budget = remaining - stitched.len();
                        let next_idx = start_index + stitched.len();
                        let oopif_snap = if include_bounds {
                            match self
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
                            }
                        } else {
                            None
                        };
                        let empty_pw = HashSet::new();
                        let oopif_pw_ids = oopif_snap
                            .as_ref()
                            .map(|snap| &snap.password_backend_ids)
                            .unwrap_or(&empty_pw);
                        let (mut parsed, _) = parse_cdp_ax_nodes_with_options(
                            nodes,
                            Some(&frame_tag),
                            budget,
                            next_idx,
                            oopif_pw_ids,
                            interactive_only,
                        );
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
            if next_frontiers.is_empty() {
                break;
            }
            frontiers = next_frontiers;
            pending_ids = unresolved;
        }
        Ok(stitched)
    }
}
