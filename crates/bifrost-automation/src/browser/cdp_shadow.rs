use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::browser::cdp::CdpSession;
use crate::browser::cdp_content::EXTRACT_CONTENT_BODY_JS;
use crate::browser::cdp_dom::{
    ACTIONABILITY_FN_JS, DOM_CLICK_ELEMENT_JS, ELEMENT_VISIBLE_FN_JS, VIEWPORT_RECT_DEEP_JS,
};
use crate::config::{AutomationError, Result};

const MAX_SHADOW_WALK_NODES: usize = 50_000;
const MAX_SHADOW_WALK_DEPTH: usize = 64;
const FINAL_PROBE: Duration = Duration::from_millis(100);

// Scope discovery to one wait, so selectors in later commands never see stale nodes.
// Re-query known roots for dynamic descendants. Discover new hosts on a slower
// cadence than the JS poll, with one final refresh before the wait expires.
#[derive(Default)]
pub(crate) struct ShadowSearch {
    roots: Vec<i64>,
    refreshed: Option<Instant>,
    generation: u64,
    truncated: bool,
    final_refresh: bool,
    waiting: bool,
}

/// Collects CDP `nodeId`s of Closed Shadow Roots (and any non-user-agent shadow roots or
/// same-origin `contentDocument`s nested beneath a Closed Shadow Root) from a
/// `DOM.getDocument({ depth: -1, pierce: true })` root node.
///
/// User-agent shadow roots (such as internal `<input>`/`<video>` browser widgets) are skipped so
/// generic CSS selectors cannot accidentally bind to internal UA nodes.
fn collect_closed_shadow_query_roots(doc_root: &Value) -> (Vec<i64>, bool) {
    let mut truncated = false;
    let mut roots = Vec::new();
    let mut seen_roots = HashSet::new();
    let mut queue: VecDeque<(&Value, usize, bool)> = VecDeque::new();
    queue.push_back((doc_root, 0, false));
    let mut visited = 0usize;

    while let Some((node, depth, inside_closed)) = queue.pop_front() {
        if visited >= MAX_SHADOW_WALK_NODES {
            truncated = true;
            break;
        }
        visited += 1;

        if depth >= MAX_SHADOW_WALK_DEPTH {
            truncated = true;
            continue;
        }

        if let Some(shadow_roots) = node.get("shadowRoots").and_then(Value::as_array) {
            for sr in shadow_roots {
                let sr_type = sr
                    .get("shadowRootType")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if sr_type.eq_ignore_ascii_case("user-agent") {
                    continue;
                }
                let is_closed = sr_type.eq_ignore_ascii_case("closed");
                let next_inside_closed = inside_closed || is_closed;
                if next_inside_closed {
                    if let Some(nid) = sr
                        .get("nodeId")
                        .and_then(Value::as_i64)
                        .filter(|&id| id > 0)
                    {
                        if seen_roots.insert(nid) {
                            roots.push(nid);
                        }
                    }
                }
                queue.push_back((sr, depth + 1, next_inside_closed));
            }
        }

        if let Some(content_doc) = node.get("contentDocument").filter(|v| v.is_object()) {
            if inside_closed {
                if let Some(nid) = content_doc
                    .get("nodeId")
                    .and_then(Value::as_i64)
                    .filter(|&id| id > 0)
                {
                    if seen_roots.insert(nid) {
                        roots.push(nid);
                    }
                }
            }
            queue.push_back((content_doc, depth + 1, inside_closed));
        }

        if let Some(children) = node.get("children").and_then(Value::as_array) {
            for child in children {
                if child.is_object() {
                    queue.push_back((child, depth + 1, inside_closed));
                }
            }
        }
    }

    (roots, truncated)
}

fn is_invalid_selector_cdp_error(err: &AutomationError) -> bool {
    let lower = err.to_string().to_ascii_lowercase();
    lower.contains("not a valid selector")
        || lower.contains("invalid selector")
        || lower.contains("syntaxerror")
}

impl ShadowSearch {
    pub(crate) fn waiting() -> Self {
        Self {
            waiting: true,
            ..Default::default()
        }
    }
}

impl CdpSession {
    /// Coordinate-only gestures can run in one evaluation. For selectors,
    /// pass the resolved elements directly, even when JS cannot see their root.
    pub(crate) async fn run_pointer_fallback(
        &mut self,
        from: Option<&str>,
        to: Option<&str>,
        body: &str,
    ) -> Result<Value> {
        if from.is_none() && to.is_none() {
            return self
                .eval_js(&format!("((src,dst)=>{{ {body} }})(null,null)"))
                .await;
        }
        let mut args = Vec::new();
        for selector in [from, to] {
            args.push(match selector {
                Some(sel) => match self.resolve_selector_object_id(sel).await {
                    Ok(id) => json!({"objectId":id}),
                    Err(err) => {
                        if let Some(id) = args
                            .first()
                            .and_then(|arg: &Value| arg["objectId"].as_str())
                        {
                            self.release_element(id).await;
                        }
                        return Err(err);
                    }
                },
                None => json!({"value":null}),
            });
        }
        let receiver = args[0].get("objectId").unwrap_or(&args[1]["objectId"]);
        let res = self
            .send_command(
                "Runtime.callFunctionOn",
                json!({
                    "objectId": receiver,
                    "functionDeclaration": format!("function(src,dst){{ {body} }}"),
                    "arguments": args,
                    "returnByValue": true
                }),
            )
            .await;
        for arg in args {
            if let Some(id) = arg["objectId"].as_str() {
                self.release_element(id).await;
            }
        }
        Self::element_result(res?, "pointer fallback failed")
    }

    async fn release_element(&mut self, object_id: &str) {
        if self.pending_dialog().is_none() && !self.is_broken() {
            let _ = self
                .send_command("Runtime.releaseObject", json!({"objectId":object_id}))
                .await;
        }
    }

    fn element_result(mut response: Value, context: &str) -> Result<Value> {
        if let Some(exc) = response.get("exceptionDetails") {
            return Err(super::cdp_observability::format_cdp_js_exception(
                context, exc,
            ));
        }
        Ok(response
            .pointer_mut("/result/value")
            .map(Value::take)
            .unwrap_or_default())
    }

    // A transient handle is owned by one probe. Long waits must not pin detached nodes.
    async fn call_element(
        &mut self,
        object_id: &str,
        function: &str,
        arguments: Value,
        context: &str,
    ) -> Result<Value> {
        let res = self
            .send_command(
                "Runtime.callFunctionOn",
                json!({
                    "objectId":object_id, "functionDeclaration":function,
                    "arguments":arguments, "returnByValue":true
                }),
            )
            .await;
        self.release_element(object_id).await;
        Self::element_result(res?, context)
    }

    /// Fallback CSS selector resolution across Closed Shadow DOM trees using CDP
    /// `DOM.getDocument({ depth: -1, pierce: true })`, `DOM.querySelector`, and `DOM.resolveNode`.
    ///
    /// Callers must run the fast JS `querySelectorDeep` path first and invoke this method only
    /// when the JS path returned no match (and did not throw a selector `SyntaxError`).
    pub(crate) async fn resolve_closed_shadow_selector_object_id(
        &mut self,
        selector: &str,
    ) -> Result<Option<String>> {
        self.poll_shadow_selector(
            selector,
            &mut ShadowSearch::default(),
            Instant::now() + Duration::from_millis(super::cdp_content::DEFAULT_ACTION_TIMEOUT_MS),
        )
        .await
    }

    pub(crate) async fn poll_shadow_selector(
        &mut self,
        selector: &str,
        search: &mut ShadowSearch,
        deadline: Instant,
    ) -> Result<Option<String>> {
        let trimmed = selector.trim();
        if trimmed.is_empty() || self.pending_dialog().is_some() {
            return Ok(None);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        // Allow the final probe (including zero-timeout one-shot actions)
        // to inspect nested roots, without starting an unbounded new wait.
        let deadline = deadline.max(Instant::now() + FINAL_PROBE);
        let final_probe = !search.waiting || remaining <= FINAL_PROBE;
        if search.generation != self.events.page_load_seq
            || search
                .refreshed
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(1))
            || (final_probe && !search.final_refresh)
        {
            search.final_refresh = final_probe;
            self.enable_default_domains().await?;
            let doc = match self
                .send_command_with_timeout(
                    "DOM.getDocument",
                    json!({"depth":-1,"pierce":true}),
                    remaining.max(FINAL_PROBE),
                )
                .await
            {
                Ok(v) => v,
                Err(err) if self.is_broken() => return Err(err),
                // An expensive fallback must not cancel a normal DOM wait.
                Err(err) if err.to_string().contains("invalid CDP JSON") && final_probe => {
                    return Err(err)
                }
                Err(_) => Value::Null,
            };
            (search.roots, search.truncated) = collect_closed_shadow_query_roots(&doc["root"]);
            search.generation = self.events.page_load_seq;
            search.refreshed = Some(Instant::now());
        }

        // Bound round trips by elapsed time, not by a component's ordinal.
        for (index, &root_id) in search.roots.iter().enumerate() {
            if index > 0 && Instant::now() >= deadline {
                return Err(AutomationError::BrowserCdp(format!(
                    "closed shadow search timed out after {index} of {} roots",
                    search.roots.len()
                )));
            }
            if self.pending_dialog().is_some() {
                break;
            }
            let query_res = match self
                .send_command_with_timeout(
                    "DOM.querySelector",
                    json!({ "nodeId": root_id, "selector": trimmed }),
                    deadline
                        .saturating_duration_since(Instant::now())
                        .max(Duration::from_millis(25)),
                )
                .await
            {
                Ok(v) => v,
                Err(err) if self.is_broken() => return Err(err),
                Err(err) if is_invalid_selector_cdp_error(&err) => {
                    return Err(AutomationError::BrowserCdp(format!(
                        "invalid selector '{trimmed}': {err}"
                    )));
                }
                Err(_) => {
                    search.refreshed = None;
                    continue;
                }
            };
            let matched_id = query_res.get("nodeId").and_then(Value::as_i64).unwrap_or(0);
            if matched_id <= 0 {
                continue;
            }
            match self
                .send_command_with_timeout(
                    "DOM.resolveNode",
                    json!({ "nodeId": matched_id }),
                    deadline
                        .saturating_duration_since(Instant::now())
                        .max(Duration::from_millis(25)),
                )
                .await
            {
                Ok(resolved) => {
                    if let Some(oid) = resolved
                        .pointer("/object/objectId")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        return Ok(Some(oid.to_string()));
                    }
                }
                Err(err) if self.is_broken() => return Err(err),
                Err(_) => {
                    search.refreshed = None;
                    continue;
                }
            }
        }
        if search.truncated && final_probe {
            return Err(AutomationError::BrowserCdp(
                "closed shadow search incomplete: DOM traversal limit reached".into(),
            ));
        }
        Ok(None)
    }

    pub(crate) async fn probe_object_actionability(&mut self, object_id: &str) -> Result<Value> {
        self.call_element(
            object_id,
            ACTIONABILITY_FN_JS,
            json!([]),
            "actionability check failed",
        )
        .await
    }

    pub(crate) async fn resolve_object_viewport_center(
        &mut self,
        object_id: &str,
    ) -> Result<Option<(f64, f64)>> {
        let fn_decl = format!(
            "function() {{ {VIEWPORT_RECT_DEEP_JS} const el = (this && this.nodeType === 3) ? this.parentElement : this; if (!el) return null; scrollElementIntoViewDeep(el); const r = getViewportRectDeep(el); return {{ x: r.left + r.width / 2, y: r.top + r.height / 2, width: r.width, height: r.height }}; }}"
        );
        let val = self
            .call_element(
                object_id,
                &fn_decl,
                json!([]),
                "failed to compute bounding rect center",
            )
            .await?;
        match (
            val.get("x").and_then(Value::as_f64),
            val.get("y").and_then(Value::as_f64),
        ) {
            (Some(x), Some(y)) if x.is_finite() && y.is_finite() => Ok(Some((x, y))),
            _ => Ok(None),
        }
    }

    pub(crate) async fn probe_object_visibility(
        &mut self,
        object_id: &str,
    ) -> Result<(bool, bool)> {
        let val = self
            .call_element(
                object_id,
                ELEMENT_VISIBLE_FN_JS,
                json!([]),
                "wait_for visibility probe failed",
            )
            .await?;
        let found = val.get("found").and_then(Value::as_bool).unwrap_or(false);
        let visible = val.get("visible").and_then(Value::as_bool).unwrap_or(false);
        Ok((found, visible))
    }

    pub(crate) async fn click_object_dom(
        &mut self,
        object_id: &str,
        x: f64,
        y: f64,
        btn_code: u8,
        count: u32,
    ) -> Result<Option<String>> {
        let val = self
            .call_element(
                object_id,
                DOM_CLICK_ELEMENT_JS,
                json!([{"value":x},{"value":y},{"value":btn_code},{"value":count}]),
                "DOM click fallback threw exception",
            )
            .await?;
        if val["found"] == true {
            return Ok(None);
        }
        let reason = val
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("element could not be clicked")
            .to_string();
        Ok(Some(reason))
    }

    pub(crate) async fn extract_content_from_object(
        &mut self,
        object_id: &str,
        max_chars: usize,
    ) -> Result<Value> {
        let fn_decl = format!(
            "function(maxChars) {{ const __bifrostRootOverride = this; const rootSelector = null; const mainOnly = false; {EXTRACT_CONTENT_BODY_JS} }}"
        );
        self.call_element(
            object_id,
            &fn_decl,
            json!([{"value":max_chars}]),
            "extract_content failed",
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_closed_shadow_roots_and_nested_subtrees_skipping_ua_and_top_level_open() {
        let doc = json!({
            "nodeId": 1,
            "children": [
                {
                    "nodeId": 2,
                    "shadowRoots": [
                        { "nodeId": 10, "shadowRootType": "open", "children": [
                            {
                                "nodeId": 11,
                                "shadowRoots": [
                                    { "nodeId": 20, "shadowRootType": "closed", "children": [
                                        {
                                            "nodeId": 21,
                                            "shadowRoots": [
                                                { "nodeId": 22, "shadowRootType": "open", "children": [] },
                                                { "nodeId": 23, "shadowRootType": "user-agent", "children": [] }
                                            ]
                                        },
                                        {
                                            "nodeId": 24,
                                            "contentDocument": { "nodeId": 25, "children": [] }
                                        }
                                    ]}
                                ]
                            }
                        ]},
                        { "nodeId": 12, "shadowRootType": "user-agent", "children": [] }
                    ]
                },
                {
                    "nodeId": 3,
                    "contentDocument": {
                        "nodeId": 30,
                        "children": [
                            {
                                "nodeId": 31,
                                "shadowRoots": [
                                    { "nodeId": 32, "shadowRootType": "closed", "children": [] }
                                ]
                            }
                        ]
                    }
                }
            ]
        });

        let (roots, truncated) = collect_closed_shadow_query_roots(&doc);
        assert!(!truncated);
        assert_eq!(roots, vec![20, 32, 22, 25]);
    }

    #[test]
    fn empty_or_open_only_document_returns_no_closed_roots() {
        let doc = json!({
            "nodeId": 1,
            "children": [
                { "nodeId": 2, "shadowRoots": [{ "nodeId": 3, "shadowRootType": "open" }] },
                { "nodeId": 4, "shadowRoots": [{ "nodeId": 5, "shadowRootType": "user-agent" }] }
            ]
        });
        assert!(collect_closed_shadow_query_roots(&doc).0.is_empty());
        assert!(collect_closed_shadow_query_roots(&json!({})).0.is_empty());
    }

    #[test]
    fn enforces_depth_and_node_bounds_and_classifies_selector_errors() {
        // Deeply nested chain beyond MAX_SHADOW_WALK_DEPTH terminates safely without panicking
        let mut node = json!({ "nodeId": 999, "shadowRoots": [{ "nodeId": 1000, "shadowRootType": "closed" }] });
        for i in (1..=MAX_SHADOW_WALK_DEPTH + 4).rev() {
            node = json!({ "nodeId": i, "children": [node] });
        }
        assert_eq!(collect_closed_shadow_query_roots(&node), (vec![], true));

        // A component past the old cut-off is still queryable.
        let many: Vec<Value> = (1..=266)
            .map(|id| json!({ "nodeId": id, "shadowRootType": "closed" }))
            .collect();
        let wide = json!({ "nodeId": 9999, "shadowRoots": many });
        let (roots, truncated) = collect_closed_shadow_query_roots(&wide);
        assert_eq!(roots.len(), 266);
        assert!(!truncated);
        let overflow = json!({"children":vec![json!({});MAX_SHADOW_WALK_NODES]});
        assert!(collect_closed_shadow_query_roots(&overflow).1);

        assert!(is_invalid_selector_cdp_error(&AutomationError::BrowserCdp(
            "DOMException: not a valid selector".into()
        )));
        assert!(!is_invalid_selector_cdp_error(
            &AutomationError::BrowserCdp("Could not find node with given id".into())
        ));
    }
}
