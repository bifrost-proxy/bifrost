use std::collections::{HashSet, VecDeque};

use serde_json::{json, Value};

use crate::browser::cdp::CdpSession;
use crate::browser::cdp_content::EXTRACT_CONTENT_BODY_JS;
use crate::browser::cdp_dom::{ACTIONABILITY_FN_JS, DOM_CLICK_ELEMENT_JS, VIEWPORT_RECT_DEEP_JS};
use crate::config::{AutomationError, Result};

const MAX_SHADOW_WALK_NODES: usize = 50_000;
const MAX_SHADOW_WALK_DEPTH: usize = 64;
const MAX_CLOSED_SHADOW_ROOTS: usize = 256;

const ELEMENT_VISIBLE_FN_JS: &str = r#"function() {
  const el = (this && this.nodeType === 3) ? this.parentElement : this;
  if (!el || el.isConnected === false) return { found: false, visible: false };
  const view = (el.ownerDocument && el.ownerDocument.defaultView) || window;
  const style = view && typeof view.getComputedStyle === 'function' ? view.getComputedStyle(el) : null;
  const rect = el.getBoundingClientRect ? el.getBoundingClientRect() : { width: 1, height: 1 };
  const visible = (!style || (style.display !== 'none' && style.visibility !== 'hidden' && parseFloat(style.opacity || '1') > 0)) && (rect.width > 0 || rect.height > 0);
  return { found: true, visible: visible };
}"#;

/// Collects CDP `nodeId`s of Closed Shadow Roots (and any non-user-agent shadow roots or
/// same-origin `contentDocument`s nested beneath a Closed Shadow Root) from a
/// `DOM.getDocument({ depth: -1, pierce: true })` root node.
///
/// User-agent shadow roots (such as internal `<input>`/`<video>` browser widgets) are skipped so
/// generic CSS selectors cannot accidentally bind to internal UA nodes.
pub(crate) fn collect_closed_shadow_query_roots(doc_root: &Value) -> Vec<i64> {
    let mut roots = Vec::new();
    let mut seen_roots = HashSet::new();
    let mut queue: VecDeque<(&Value, usize, bool)> = VecDeque::new();
    queue.push_back((doc_root, 0, false));
    let mut visited = 0usize;

    while let Some((node, depth, inside_closed)) = queue.pop_front() {
        if visited >= MAX_SHADOW_WALK_NODES || roots.len() >= MAX_CLOSED_SHADOW_ROOTS {
            break;
        }
        visited += 1;

        if depth >= MAX_SHADOW_WALK_DEPTH {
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
                            if roots.len() >= MAX_CLOSED_SHADOW_ROOTS {
                                break;
                            }
                        }
                    }
                }
                queue.push_back((sr, depth + 1, next_inside_closed));
            }
        }

        if roots.len() >= MAX_CLOSED_SHADOW_ROOTS {
            break;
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

    roots
}

fn is_invalid_selector_cdp_error(err: &AutomationError) -> bool {
    let lower = err.to_string().to_ascii_lowercase();
    lower.contains("not a valid selector")
        || lower.contains("invalid selector")
        || lower.contains("syntaxerror")
}

impl CdpSession {
    /// Fallback CSS selector resolution across Closed Shadow DOM trees using CDP
    /// `DOM.getDocument({ depth: -1, pierce: true })`, `DOM.querySelector`, and `DOM.resolveNode`.
    ///
    /// Callers must run the fast JS `querySelectorDeep` path first and invoke this method only
    /// when the JS path returned no match (and did not throw a selector `SyntaxError`).
    pub(crate) async fn resolve_closed_shadow_selector_object_id(
        &mut self,
        selector: &str,
    ) -> Result<Option<String>> {
        let trimmed = selector.trim();
        if trimmed.is_empty() || self.pending_dialog().is_some() {
            return Ok(None);
        }
        self.enable_default_domains().await?;
        let doc = match self
            .send_command("DOM.getDocument", json!({ "depth": -1, "pierce": true }))
            .await
        {
            Ok(v) => v,
            Err(err) if self.is_broken() => return Err(err),
            Err(_) => return Ok(None),
        };
        let Some(root) = doc.get("root") else {
            return Ok(None);
        };
        let root_ids = collect_closed_shadow_query_roots(root);
        if root_ids.is_empty() {
            return Ok(None);
        }

        for root_id in root_ids {
            if self.pending_dialog().is_some() {
                break;
            }
            let query_res = match self
                .send_command(
                    "DOM.querySelector",
                    json!({ "nodeId": root_id, "selector": trimmed }),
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
                Err(_) => continue,
            };
            let matched_id = query_res.get("nodeId").and_then(Value::as_i64).unwrap_or(0);
            if matched_id <= 0 {
                continue;
            }
            match self
                .send_command("DOM.resolveNode", json!({ "nodeId": matched_id }))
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
                Err(_) => continue,
            }
        }
        Ok(None)
    }

    pub(crate) async fn probe_object_actionability(&mut self, object_id: &str) -> Result<Value> {
        let res = self
            .send_command(
                "Runtime.callFunctionOn",
                json!({
                    "objectId": object_id,
                    "functionDeclaration": ACTIONABILITY_FN_JS,
                    "returnByValue": true
                }),
            )
            .await?;
        if let Some(exc) = res.get("exceptionDetails") {
            return Err(AutomationError::BrowserCdp(format!(
                "actionability check failed: {exc}"
            )));
        }
        Ok(res.pointer("/result/value").cloned().unwrap_or(Value::Null))
    }

    pub(crate) async fn resolve_object_viewport_center(
        &mut self,
        object_id: &str,
    ) -> Result<Option<(f64, f64)>> {
        let fn_decl = format!(
            "function() {{ {VIEWPORT_RECT_DEEP_JS} const el = (this && this.nodeType === 3) ? this.parentElement : this; if (!el) return null; scrollElementIntoViewDeep(el); const r = getViewportRectDeep(el); return {{ x: r.left + r.width / 2, y: r.top + r.height / 2, width: r.width, height: r.height }}; }}"
        );
        let res = self
            .send_command(
                "Runtime.callFunctionOn",
                json!({
                    "objectId": object_id,
                    "functionDeclaration": fn_decl,
                    "returnByValue": true
                }),
            )
            .await?;
        if let Some(exc) = res.get("exceptionDetails") {
            return Err(AutomationError::BrowserCdp(format!(
                "failed to compute bounding rect center: {exc}"
            )));
        }
        let val = res.pointer("/result/value").cloned().unwrap_or(Value::Null);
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
        let res = self
            .send_command(
                "Runtime.callFunctionOn",
                json!({
                    "objectId": object_id,
                    "functionDeclaration": ELEMENT_VISIBLE_FN_JS,
                    "returnByValue": true
                }),
            )
            .await?;
        if let Some(exc) = res.get("exceptionDetails") {
            return Err(AutomationError::BrowserCdp(format!(
                "wait_for visibility probe failed: {exc}"
            )));
        }
        let val = res.pointer("/result/value").cloned().unwrap_or(Value::Null);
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
        let res = self
            .send_command(
                "Runtime.callFunctionOn",
                json!({
                    "objectId": object_id,
                    "functionDeclaration": DOM_CLICK_ELEMENT_JS,
                    "arguments": [
                        { "value": x },
                        { "value": y },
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
        let res = self
            .send_command(
                "Runtime.callFunctionOn",
                json!({
                    "objectId": object_id,
                    "functionDeclaration": fn_decl,
                    "arguments": [{ "value": max_chars }],
                    "returnByValue": true
                }),
            )
            .await?;
        if let Some(exc) = res.get("exceptionDetails") {
            return Err(crate::browser::cdp_observability::format_cdp_js_exception(
                "extract_content failed",
                exc,
            ));
        }
        Ok(res.pointer("/result/value").cloned().unwrap_or(Value::Null))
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

        let roots = collect_closed_shadow_query_roots(&doc);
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
        assert!(collect_closed_shadow_query_roots(&doc).is_empty());
        assert!(collect_closed_shadow_query_roots(&json!({})).is_empty());
    }

    #[test]
    fn enforces_depth_and_root_count_bounds_and_classifies_selector_errors() {
        // Deeply nested chain beyond MAX_SHADOW_WALK_DEPTH terminates safely without panicking
        let mut node = json!({ "nodeId": 999, "shadowRoots": [{ "nodeId": 1000, "shadowRootType": "closed" }] });
        for i in (1..=MAX_SHADOW_WALK_DEPTH + 4).rev() {
            node = json!({ "nodeId": i, "children": [node] });
        }
        assert!(collect_closed_shadow_query_roots(&node).is_empty());

        // Cap at MAX_CLOSED_SHADOW_ROOTS
        let many: Vec<Value> = (1..=(MAX_CLOSED_SHADOW_ROOTS + 10) as i64)
            .map(|id| json!({ "nodeId": id, "shadowRootType": "closed" }))
            .collect();
        let wide = json!({ "nodeId": 9999, "shadowRoots": many });
        assert_eq!(
            collect_closed_shadow_query_roots(&wide).len(),
            MAX_CLOSED_SHADOW_ROOTS
        );

        assert!(is_invalid_selector_cdp_error(&AutomationError::BrowserCdp(
            "DOMException: not a valid selector".into()
        )));
        assert!(!is_invalid_selector_cdp_error(
            &AutomationError::BrowserCdp("Could not find node with given id".into())
        ));
    }
}
