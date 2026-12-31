use std::time::Duration;

use serde_json::{json, Value};

use crate::browser::cdp::CdpSession;
use crate::browser::cdp_dom::DEEP_QUERY_SELECTOR_JS;
use crate::browser::cdp_events::NetworkRequestRecord;
use crate::config::{AutomationError, Result};

const DEFAULT_INSPECT_STYLE_PROPS: &[&str] = &[
    "display",
    "position",
    "visibility",
    "opacity",
    "z-index",
    "box-sizing",
    "width",
    "height",
    "min-width",
    "min-height",
    "max-width",
    "max-height",
    "margin",
    "padding",
    "border",
    "overflow",
    "overflow-x",
    "overflow-y",
    "color",
    "background-color",
    "font-family",
    "font-size",
    "font-weight",
    "line-height",
    "flex-direction",
    "justify-content",
    "align-items",
    "pointer-events",
];

fn matches_status_filter(rec: &NetworkRequestRecord, filter: &str) -> bool {
    let f = filter.trim().to_ascii_lowercase();
    if f.is_empty() {
        return true;
    }
    match f.as_str() {
        "failed" | "error" => rec.failed || rec.status.map(|s| s == 0 || s >= 400).unwrap_or(false),
        "2xx" => rec.status.map(|s| (200..300).contains(&s)).unwrap_or(false),
        "3xx" => rec.status.map(|s| (300..400).contains(&s)).unwrap_or(false),
        "4xx" => rec.status.map(|s| (400..500).contains(&s)).unwrap_or(false),
        "5xx" => rec.status.map(|s| (500..600).contains(&s)).unwrap_or(false),
        other => other
            .parse::<u16>()
            .ok()
            .map(|code| rec.status == Some(code))
            .unwrap_or(false),
    }
}

pub(crate) fn status_filter_from_args(args: &Value) -> Option<String> {
    args.get("status").and_then(|v| {
        if let Some(s) = v.as_str() {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        } else {
            v.as_u64().map(|n| n.to_string())
        }
    })
}

impl CdpSession {
    pub async fn list_network_requests(&mut self, tab_id: &str, args: &Value) -> Result<Value> {
        let _ = self.drain_events(Duration::from_millis(30)).await;
        let failed_only = args
            .get("failed_only")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let status_filter = status_filter_from_args(args);
        let url_pattern = args
            .get("url_pattern")
            .or_else(|| args.get("query"))
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let resource_type = args
            .get("resource_type")
            .or_else(|| args.get("type"))
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let method_filter = args
            .get("method")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_uppercase())
            .filter(|s| !s.is_empty());
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map(|v| (v as usize).clamp(1, 200))
            .unwrap_or(50);
        let cursor = args
            .get("cursor")
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            })
            .unwrap_or(0) as usize;
        let clear = args.get("clear").and_then(Value::as_bool).unwrap_or(false);

        let filtered: Vec<&NetworkRequestRecord> = self
            .network_requests()
            .iter()
            .filter(|rec| {
                if failed_only
                    && !rec.failed
                    && !rec.status.map(|s| s == 0 || s >= 400).unwrap_or(false)
                {
                    return false;
                }
                if let Some(ref sf) = status_filter {
                    if !matches_status_filter(rec, sf) {
                        return false;
                    }
                }
                if let Some(ref pat) = url_pattern {
                    if !rec.url.to_ascii_lowercase().contains(pat) {
                        return false;
                    }
                }
                if let Some(ref rt) = resource_type {
                    if !rec.resource_type.to_ascii_lowercase().contains(rt) {
                        return false;
                    }
                }
                if let Some(ref mf) = method_filter {
                    if !rec.method.eq_ignore_ascii_case(mf) {
                        return false;
                    }
                }
                true
            })
            .collect();

        let total_matched = filtered.len();
        let page: Vec<Value> = filtered
            .into_iter()
            .skip(cursor)
            .take(limit)
            .map(|rec| {
                json!({
                    "request_id": rec.request_id,
                    "method": rec.method,
                    "url": rec.url,
                    "resource_type": rec.resource_type,
                    "status": rec.status,
                    "status_text": rec.status_text,
                    "mime_type": rec.mime_type,
                    "started_at_ms": rec.started_at_ms,
                    "duration_ms": rec.duration_ms,
                    "encoded_data_length": rec.encoded_data_length,
                    "from_cache": rec.from_cache,
                    "failed": rec.failed,
                    "failure_reason": rec.failure_reason,
                    "has_post_data": rec.has_post_data,
                })
            })
            .collect();
        let returned = page.len();
        let next_cursor = (cursor + returned < total_matched).then_some(cursor + returned);
        let capture_window = self.capture_window_json();

        if clear {
            self.clear_network_requests();
        }

        Ok(json!({
            "tab_id": tab_id,
            "total_matched": total_matched,
            "returned": returned,
            "truncated": next_cursor.is_some(),
            "next_cursor": next_cursor,
            "items": page,
            "capture_window": capture_window,
        }))
    }

    pub async fn get_network_request_detail(
        &mut self,
        tab_id: &str,
        args: &Value,
    ) -> Result<Value> {
        let request_id = args
            .get("request_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AutomationError::InvalidArgument(
                    "network_detail requires non-empty 'request_id'".to_string(),
                )
            })?
            .to_string();
        let include_body = args
            .get("include_body")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let max_bytes = args
            .get("max_bytes")
            .and_then(Value::as_u64)
            .map(|v| (v as usize).clamp(256, 262_144))
            .unwrap_or(32_768);

        let _ = self.drain_events(Duration::from_millis(30)).await;
        let rec = self
            .network_requests()
            .iter()
            .rev()
            .find(|r| r.request_id == request_id)
            .cloned()
            .ok_or_else(|| {
                AutomationError::coded(
                    "REQUEST_NOT_FOUND",
                    "browser_cdp",
                    format!("network request '{request_id}' not found in current tab capture buffer"),
                    "Call browser.network() to list captured request_id values, or reload the tab if the request happened before session attach.",
                    false,
                    None,
                )
            })?;

        let mut out = json!({
            "tab_id": tab_id,
            "request": rec,
            "capture_window": self.capture_window_json(),
        });

        if include_body {
            if rec.failed {
                out["response_body"] = json!({
                    "body_available": false,
                    "body_unavailable_reason": "failed_before_response",
                    "failure_reason": rec.failure_reason,
                });
            } else {
                match self
                    .send_command(
                        "Network.getResponseBody",
                        json!({ "requestId": request_id }),
                    )
                    .await
                {
                    Ok(resp) => {
                        let body = resp.get("body").and_then(Value::as_str).unwrap_or("");
                        let base64_encoded = resp
                            .get("base64Encoded")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let byte_length = body.len();
                        let truncated = byte_length > max_bytes;
                        let returned_body = if truncated {
                            let mut end = max_bytes;
                            while end > 0 && !body.is_char_boundary(end) {
                                end -= 1;
                            }
                            &body[..end]
                        } else {
                            body
                        };
                        out["response_body"] = json!({
                            "body_available": true,
                            "base64_encoded": base64_encoded,
                            "byte_length": byte_length,
                            "returned_bytes": returned_body.len(),
                            "truncated": truncated,
                            "body": returned_body,
                        });
                    }
                    Err(err) => {
                        let reason = classify_body_unavailable_reason(&err.to_string());
                        out["response_body"] = json!({
                            "body_available": false,
                            "body_unavailable_reason": reason,
                            "detail": err.to_string(),
                        });
                    }
                }
            }

            if rec.has_post_data {
                match self
                    .send_command(
                        "Network.getRequestPostData",
                        json!({ "requestId": request_id }),
                    )
                    .await
                {
                    Ok(resp) => {
                        let post_data = resp.get("postData").and_then(Value::as_str).unwrap_or("");
                        let byte_length = post_data.len();
                        let truncated = byte_length > max_bytes;
                        let slice = if truncated {
                            let mut end = max_bytes;
                            while end > 0 && !post_data.is_char_boundary(end) {
                                end -= 1;
                            }
                            &post_data[..end]
                        } else {
                            post_data
                        };
                        out["request_body"] = json!({
                            "body_available": true,
                            "byte_length": byte_length,
                            "returned_bytes": slice.len(),
                            "truncated": truncated,
                            "body": slice,
                        });
                    }
                    Err(err) => {
                        out["request_body"] = json!({
                            "body_available": false,
                            "body_unavailable_reason": classify_body_unavailable_reason(&err.to_string()),
                            "detail": err.to_string(),
                        });
                    }
                }
            }
        }

        Ok(out)
    }

    pub async fn inspect_style(
        &mut self,
        tab_id: &str,
        args: &Value,
        resolved_ref: Option<&crate::browser::cdp_extra::ResolvedElementRef>,
    ) -> Result<Value> {
        let backend_node_id = resolved_ref.map(|r| r.backend_node_id);
        let oopif_session: Option<String> = resolved_ref
            .and_then(|r| r.oopif_target_id())
            .and_then(|tid| self.oopif_sessions.get(tid).map(|s| s.session_id.clone()));
        let selector = args
            .get("selector")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if selector.is_none() && backend_node_id.is_none() {
            return Err(AutomationError::InvalidArgument(
                "inspect_style requires 'selector' or 'element_index'".to_string(),
            ));
        }

        let props: Vec<String> = args
            .get("properties")
            .or_else(|| args.get("props"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                    .filter(|s| !s.is_empty())
                    .take(100)
                    .collect()
            })
            .filter(|v: &Vec<String>| !v.is_empty())
            .unwrap_or_else(|| {
                DEFAULT_INSPECT_STYLE_PROPS
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect()
            });
        let props_json = serde_json::to_string(&props).unwrap_or_else(|_| "[]".to_string());

        let inspect_fn = format!(
            r#"function() {{
  const el = this;
  if (!el || el.nodeType !== 1) return {{ found: false }};
  const cs = window.getComputedStyle(el);
  const rect = el.getBoundingClientRect();
  const props = {props_json};
  const computed = {{}};
  for (let i = 0; i < props.length; i++) {{
    computed[props[i]] = cs.getPropertyValue(props[i]);
  }}
  const box = function(prefix) {{
    return {{
      top: cs.getPropertyValue(prefix + '-top') || '0px',
      right: cs.getPropertyValue(prefix + '-right') || '0px',
      bottom: cs.getPropertyValue(prefix + '-bottom') || '0px',
      left: cs.getPropertyValue(prefix + '-left') || '0px',
    }};
  }};
  const cx = Math.round(rect.left + rect.width / 2);
  const cy = Math.round(rect.top + rect.height / 2);
  let occluded = false;
  let occludedBy = null;
  try {{
    if (rect.width > 0 && rect.height > 0 && typeof document.elementsFromPoint === 'function') {{
      const stack = document.elementsFromPoint(cx, cy);
      if (stack && stack.length > 0 && stack[0] !== el && !el.contains(stack[0])) {{
        occluded = true;
        const top = stack[0];
        occludedBy = String(top.tagName || '').toLowerCase()
          + (top.id ? ('#' + top.id) : '')
          + (top.classList && top.classList.length ? ('.' + Array.from(top.classList).slice(0, 3).join('.')) : '');
      }}
    }}
  }} catch (_) {{}}
  const textPreview = String(el.textContent || '').replace(/\s+/g, ' ').trim().slice(0, 120);
  return {{
    found: true,
    matched_element: {{
      tag: String(el.tagName || '').toLowerCase(),
      id: el.id || null,
      class_name: typeof el.className === 'string' && el.className.trim() ? el.className.trim() : null,
      text_preview: textPreview,
      visible: rect.width > 0 && rect.height > 0 && cs.visibility !== 'hidden' && cs.display !== 'none' && Number(cs.opacity) !== 0,
    }},
    box_model: {{
      rect: {{
        x: Math.round(rect.left),
        y: Math.round(rect.top),
        width: Math.round(rect.width),
        height: Math.round(rect.height),
      }},
      margin: box('margin'),
      padding: box('padding'),
      border_width: {{
        top: cs.borderTopWidth || '0px',
        right: cs.borderRightWidth || '0px',
        bottom: cs.borderBottomWidth || '0px',
        left: cs.borderLeftWidth || '0px',
      }},
      client_width: el.clientWidth || 0,
      client_height: el.clientHeight || 0,
      scroll_width: el.scrollWidth || 0,
      scroll_height: el.scrollHeight || 0,
      overflow_x: (el.scrollWidth || 0) > (el.clientWidth || 0),
      overflow_y: (el.scrollHeight || 0) > (el.clientHeight || 0),
    }},
    occlusion: {{
      occluded: occluded,
      occluded_by: occludedBy,
      point: {{ x: cx, y: cy }},
    }},
    computed: computed,
  }};
}}"#
        );

        let result_val = if let Some(bnid) = backend_node_id {
            let object_id = self
                .resolve_backend_node_object_id_in_session(bnid, oopif_session.as_deref())
                .await?;
            let call_res = self
                .send_scoped_command(
                    oopif_session.as_deref(),
                    "Runtime.callFunctionOn",
                    json!({
                        "objectId": object_id,
                        "functionDeclaration": inspect_fn,
                        "returnByValue": true,
                    }),
                )
                .await?;
            if let Some(exc) = call_res.get("exceptionDetails") {
                return Err(crate::browser::cdp_observability::format_cdp_js_exception(
                    "inspect_style failed",
                    exc,
                ));
            }
            call_res
                .pointer("/result/value")
                .cloned()
                .unwrap_or(Value::Null)
        } else {
            let sel = selector.expect("selector checked");
            let sel_json = serde_json::to_string(sel).unwrap_or_else(|_| "\"\"".to_string());
            let expr = format!(
                r#"(() => {{
  {DEEP_QUERY_SELECTOR_JS}
  const el = querySelectorDeep(document, {sel_json});
  if (!el) return {{ found: false }};
  return ({inspect_fn}).call(el);
}})()"#
            );
            self.eval_js(&expr).await?
        };

        if result_val.get("found").and_then(Value::as_bool) != Some(true) {
            return Err(AutomationError::coded(
                "ELEMENT_NOT_FOUND",
                "browser_cdp",
                format!(
                    "inspect_style target not found ({})",
                    selector.unwrap_or("element_index")
                ),
                "Verify the CSS selector or re-capture browser.state() for fresh element_index values.",
                false,
                None,
            ));
        }

        let mut out = result_val;
        if let Some(obj) = out.as_object_mut() {
            obj.remove("found");
            obj.insert("tab_id".to_string(), json!(tab_id));
        }
        Ok(out)
    }

    pub async fn diagnose(&mut self, tab_id: &str, args: &Value) -> Result<Value> {
        let top_n = args
            .get("limit")
            .and_then(Value::as_u64)
            .map(|v| (v as usize).clamp(1, 50))
            .unwrap_or(10);
        let _ = self.drain_events(Duration::from_millis(30)).await;

        let nav_summary = self.read_page_nav_summary().await;
        let viewport = self
            .read_viewport_metrics()
            .await
            .map(|(w, h, dpr)| json!({ "width": w, "height": h, "dpr": dpr }));
        let nav_timing = self
            .eval_js(
                r#"(() => {
  try {
    const n = performance.getEntriesByType('navigation')[0];
    if (!n) return null;
    return {
      ttfb_ms: n.responseStart > 0 ? Math.round(n.responseStart - n.requestStart) : null,
      dom_content_loaded_ms: n.domContentLoadedEventEnd > 0 ? Math.round(n.domContentLoadedEventEnd) : null,
      load_event_ms: n.loadEventEnd > 0 ? Math.round(n.loadEventEnd) : null,
    };
  } catch (_) { return null; }
})()"#,
            )
            .await
            .ok()
            .filter(|v| !v.is_null());

        let console_msgs = self.console_messages();
        let error_msgs: Vec<_> = console_msgs.iter().filter(|m| m.level == "error").collect();
        let warn_count = console_msgs.iter().filter(|m| m.level == "warn").count();
        let top_errors: Vec<_> = error_msgs
            .iter()
            .rev()
            .take(top_n)
            .cloned()
            .cloned()
            .collect();

        let net_reqs = self.network_requests();
        let failed_reqs: Vec<_> = net_reqs
            .iter()
            .filter(|r| r.failed || r.status == Some(0))
            .collect();
        let http_err_reqs: Vec<_> = net_reqs
            .iter()
            .filter(|r| r.status.map(|s| s >= 400).unwrap_or(false))
            .collect();
        let top_net_failures: Vec<Value> = net_reqs
            .iter()
            .rev()
            .filter(|r| r.failed || r.status.map(|s| s == 0 || s >= 400).unwrap_or(false))
            .take(top_n)
            .map(|r| {
                json!({
                    "request_id": r.request_id,
                    "method": r.method,
                    "url": r.url,
                    "resource_type": r.resource_type,
                    "status": r.status,
                    "failed": r.failed,
                    "failure_reason": r.failure_reason,
                    "duration_ms": r.duration_ms,
                })
            })
            .collect();

        Ok(json!({
            "tab_id": tab_id,
            "url": nav_summary.as_ref().map(|(u, _, _)| u.as_str()),
            "title": nav_summary.as_ref().map(|(_, t, _)| t.as_str()),
            "ready_state": nav_summary.as_ref().map(|(_, _, r)| r.as_str()),
            "viewport": viewport,
            "pending_dialog": self.pending_dialog(),
            "target_crashed": self.events.target_crashed,
            "target_crash_reason": self.events.target_crash_reason,
            "active_emulation": self.active_emulation,
            "console_summary": {
                "total": console_msgs.len(),
                "error_count": error_msgs.len(),
                "warn_count": warn_count,
                "top_errors": top_errors,
            },
            "network_summary": {
                "total": net_reqs.len(),
                "failed_count": failed_reqs.len(),
                "http_error_count": http_err_reqs.len(),
                "in_flight_count": self.events.in_flight_request_count(),
                "top_failures": top_net_failures,
            },
            "navigation_timing": nav_timing,
            "capture_window": self.capture_window_json(),
        }))
    }

    pub async fn perf_metrics(&mut self, tab_id: &str, args: &Value) -> Result<Value> {
        let top_n = args
            .get("top_n")
            .and_then(Value::as_u64)
            .map(|v| (v as usize).clamp(1, 30))
            .unwrap_or(10);

        let js = format!(
            r#"(() => {{
  const nav = performance.getEntriesByType('navigation')[0] || null;
  const navigation = nav ? {{
    type: nav.type || null,
    ttfb_ms: nav.responseStart > 0 ? Math.round(nav.responseStart - nav.requestStart) : null,
    dom_interactive_ms: nav.domInteractive > 0 ? Math.round(nav.domInteractive) : null,
    dom_content_loaded_ms: nav.domContentLoadedEventEnd > 0 ? Math.round(nav.domContentLoadedEventEnd) : null,
    load_event_ms: nav.loadEventEnd > 0 ? Math.round(nav.loadEventEnd) : null,
    transfer_size_bytes: typeof nav.transferSize === 'number' ? nav.transferSize : null,
  }} : null;

  let fcpMs = null;
  try {{
    const fcp = performance.getEntriesByName('first-contentful-paint')[0];
    if (fcp && typeof fcp.startTime === 'number') fcpMs = Math.round(fcp.startTime);
  }} catch (_) {{}}

  let lcpMs = null;
  try {{
    const lcpEntries = performance.getEntriesByType('largest-contentful-paint');
    if (lcpEntries && lcpEntries.length > 0) {{
      lcpMs = Math.round(lcpEntries[lcpEntries.length - 1].startTime);
    }}
  }} catch (_) {{}}

  let clsValue = null;
  try {{
    const lsEntries = performance.getEntriesByType('layout-shift');
    if (lsEntries && lsEntries.length > 0) {{
      let sum = 0;
      let counted = false;
      for (const e of lsEntries) {{
        if (!e.hadRecentInput && typeof e.value === 'number') {{
          sum += e.value;
          counted = true;
        }}
      }}
      if (counted) clsValue = Math.round(sum * 10000) / 10000;
    }}
  }} catch (_) {{}}

  const resources = performance.getEntriesByType('resource').map((r) => ({{
    url: r.name,
    initiator_type: r.initiatorType || 'other',
    duration_ms: Math.round(r.duration || 0),
    transfer_size_bytes: typeof r.transferSize === 'number' ? r.transferSize : null,
    encoded_body_size_bytes: typeof r.encodedBodySize === 'number' ? r.encodedBodySize : null,
  }}));

  const slowest = resources.slice().sort((a, b) => b.duration_ms - a.duration_ms).slice(0, {top_n});
  const largest = resources.slice().sort((a, b) => (b.transfer_size_bytes || b.encoded_body_size_bytes || 0) - (a.transfer_size_bytes || a.encoded_body_size_bytes || 0)).slice(0, {top_n});

  return {{
    navigation: navigation,
    web_vitals: {{
      fcp_ms: fcpMs,
      fcp_observed: fcpMs !== null,
      lcp_ms: lcpMs,
      lcp_observed: lcpMs !== null,
      cls: clsValue,
      cls_observed: clsValue !== null,
      note: 'Unobserved metrics are returned as null rather than zero.',
    }},
    resource_count: resources.length,
    slowest_resources: slowest,
    largest_resources: largest,
    dom_node_count: document.querySelectorAll('*').length,
  }};
}})()"#
        );

        let mut perf = self.eval_js(&js).await?;
        let heap = self
            .send_command("Runtime.getHeapUsage", json!({}))
            .await
            .ok()
            .map(|h| {
                json!({
                    "used_bytes": h.get("usedSize").and_then(Value::as_u64),
                    "total_bytes": h.get("totalSize").and_then(Value::as_u64),
                })
            });
        if let Some(obj) = perf.as_object_mut() {
            obj.insert("tab_id".to_string(), json!(tab_id));
            obj.insert("js_heap".to_string(), heap.unwrap_or(Value::Null));
            obj.insert(
                "active_emulation".to_string(),
                self.active_emulation.clone(),
            );
        }
        Ok(perf)
    }

    pub async fn emulate(&mut self, tab_id: &str, args: &Value) -> Result<Value> {
        let reset = args.get("reset").and_then(Value::as_bool).unwrap_or(false);
        if reset {
            let _ = self
                .send_command(
                    "Network.emulateNetworkConditions",
                    json!({
                        "offline": false,
                        "latency": 0,
                        "downloadThroughput": -1,
                        "uploadThroughput": -1,
                    }),
                )
                .await;
            let _ = self
                .send_command("Emulation.setCPUThrottlingRate", json!({ "rate": 1 }))
                .await;
            let _ = self
                .send_command("Emulation.setUserAgentOverride", json!({ "userAgent": "" }))
                .await;
            let _ = self
                .send_command("Network.setExtraHTTPHeaders", json!({ "headers": {} }))
                .await;
            let _ = self
                .send_command(
                    "Emulation.setEmulatedMedia",
                    json!({ "media": "", "features": [] }),
                )
                .await;
            self.active_emulation = json!({});
            return Ok(json!({
                "tab_id": tab_id,
                "reset": true,
                "active_emulation": self.active_emulation,
            }));
        }

        let mut applied_any = false;
        let mut active = self
            .active_emulation
            .as_object()
            .cloned()
            .unwrap_or_default();

        if let Some(preset) = args
            .get("network")
            .or_else(|| args.get("network_preset"))
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
        {
            let (offline, latency, down, up) = match preset.as_str() {
                "online" | "none" => (false, 0.0, -1.0, -1.0),
                "offline" => (true, 0.0, 0.0, 0.0),
                "slow_3g" | "slow-3g" => (false, 400.0, 50_000.0, 50_000.0),
                "fast_3g" | "fast-3g" => (false, 150.0, 187_500.0, 86_250.0),
                "4g" => (false, 40.0, 1_500_000.0, 750_000.0),
                other => {
                    return Err(AutomationError::InvalidArgument(format!(
                        "unsupported network preset '{other}'; expected one of: online, offline, slow_3g, fast_3g, 4g"
                    )));
                }
            };
            self.send_command(
                "Network.emulateNetworkConditions",
                json!({
                    "offline": offline,
                    "latency": latency,
                    "downloadThroughput": down,
                    "uploadThroughput": up,
                }),
            )
            .await?;
            if preset == "online" || preset == "none" {
                active.remove("network");
            } else {
                active.insert("network".to_string(), json!(preset));
            }
            applied_any = true;
        }

        if let Some(rate) = args.get("cpu_throttle").and_then(Value::as_f64) {
            if !rate.is_finite() || !(1.0..=20.0).contains(&rate) {
                return Err(AutomationError::InvalidArgument(
                    "cpu_throttle must be a finite number between 1 and 20".to_string(),
                ));
            }
            self.send_command("Emulation.setCPUThrottlingRate", json!({ "rate": rate }))
                .await?;
            if (rate - 1.0).abs() < f64::EPSILON {
                active.remove("cpu_throttle");
            } else {
                active.insert("cpu_throttle".to_string(), json!(rate));
            }
            applied_any = true;
        }

        if let Some(ua) = args.get("user_agent").and_then(Value::as_str) {
            self.send_command("Emulation.setUserAgentOverride", json!({ "userAgent": ua }))
                .await?;
            if ua.is_empty() {
                active.remove("user_agent");
            } else {
                active.insert("user_agent".to_string(), json!(ua));
            }
            applied_any = true;
        }

        if let Some(headers) = args.get("extra_headers").and_then(Value::as_object) {
            self.send_command("Network.setExtraHTTPHeaders", json!({ "headers": headers }))
                .await?;
            if headers.is_empty() {
                active.remove("extra_headers");
            } else {
                active.insert("extra_headers".to_string(), Value::Object(headers.clone()));
            }
            applied_any = true;
        }

        let media = args.get("media").and_then(Value::as_str).map(str::trim);
        let reduced_motion = args
            .get("reduced_motion")
            .and_then(Value::as_str)
            .map(str::trim);
        if media.is_some() || reduced_motion.is_some() {
            let mut params = serde_json::Map::new();
            if let Some(m) = media {
                if !matches!(m, "" | "screen" | "print") {
                    return Err(AutomationError::InvalidArgument(format!(
                        "unsupported media '{m}'; expected screen, print, or empty string"
                    )));
                }
                params.insert("media".to_string(), json!(m));
                if m.is_empty() {
                    active.remove("media");
                } else {
                    active.insert("media".to_string(), json!(m));
                }
            }
            if let Some(rm) = reduced_motion {
                if !matches!(rm, "" | "reduce" | "no-preference") {
                    return Err(AutomationError::InvalidArgument(format!(
                        "unsupported reduced_motion '{rm}'; expected reduce, no-preference, or empty string"
                    )));
                }
                let features = if rm.is_empty() {
                    json!([])
                } else {
                    json!([{ "name": "prefers-reduced-motion", "value": rm }])
                };
                params.insert("features".to_string(), features);
                if rm.is_empty() {
                    active.remove("reduced_motion");
                } else {
                    active.insert("reduced_motion".to_string(), json!(rm));
                }
            }
            self.send_command("Emulation.setEmulatedMedia", Value::Object(params))
                .await?;
            applied_any = true;
        }

        if !applied_any {
            return Err(AutomationError::InvalidArgument(
                "emulate requires at least one of: network, cpu_throttle, user_agent, extra_headers, media, reduced_motion, or reset=true"
                    .to_string(),
            ));
        }

        self.active_emulation = Value::Object(active);
        Ok(json!({
            "tab_id": tab_id,
            "active_emulation": self.active_emulation,
        }))
    }
}

fn classify_body_unavailable_reason(err_text: &str) -> &'static str {
    let lower = err_text.to_ascii_lowercase();
    if lower.contains("no resource with given identifier") || lower.contains("evicted") {
        "evicted_from_browser_cache"
    } else if lower.contains("no data found") || lower.contains("no post data") {
        "no_body_recorded"
    } else if lower.contains("preflight") || lower.contains("cors") || lower.contains("opaque") {
        "opaque_or_preflight_response"
    } else {
        "cdp_body_unavailable"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;
    use tokio_tungstenite::tungstenite::Message;

    async fn spawn_mock_cdp_devtools_server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let mut ws = accept_async(stream).await.unwrap();
            // Immediately push a few realistic CDP events before first command
            let push_events = [
                json!({
                    "method": "Page.frameNavigated",
                    "params": { "frame": { "id": "main", "url": "https://app.test/home" } }
                }),
                json!({
                    "method": "Runtime.exceptionThrown",
                    "params": {
                        "timestamp": 1700000001000.0,
                        "exceptionDetails": {
                            "text": "Uncaught TypeError: cannot read x",
                            "lineNumber": 9,
                            "columnNumber": 3,
                            "url": "https://app.test/bundle.js",
                            "stackTrace": {
                                "callFrames": [
                                    { "functionName": "renderCard", "url": "https://app.test/bundle.js", "lineNumber": 9, "columnNumber": 3 }
                                ]
                            }
                        }
                    }
                }),
                json!({
                    "method": "Network.requestWillBeSent",
                    "params": {
                        "requestId": "req-ok",
                        "type": "Fetch",
                        "wallTime": 1700000001.1,
                        "request": { "url": "https://app.test/api/items", "method": "GET", "headers": { "Accept": "application/json" } }
                    }
                }),
                json!({
                    "method": "Network.responseReceived",
                    "params": {
                        "requestId": "req-ok",
                        "type": "Fetch",
                        "timestamp": 1700000001200.0,
                        "response": { "url": "https://app.test/api/items", "status": 200, "statusText": "OK", "mimeType": "application/json", "headers": { "content-type": "application/json" }, "encodedDataLength": 128 }
                    }
                }),
                json!({
                    "method": "Network.loadingFinished",
                    "params": { "requestId": "req-ok", "encodedDataLength": 128 }
                }),
                json!({
                    "method": "Network.requestWillBeSent",
                    "params": {
                        "requestId": "req-fail",
                        "type": "Fetch",
                        "wallTime": 1700000001.3,
                        "request": { "url": "https://api.other.test/submit", "method": "POST", "hasPostData": true, "headers": {} }
                    }
                }),
                json!({
                    "method": "Network.loadingFailed",
                    "params": { "requestId": "req-fail", "errorText": "net::ERR_FAILED" }
                }),
                json!({
                    "method": "Network.requestWillBeSent",
                    "params": {
                        "requestId": "req-500",
                        "type": "XHR",
                        "wallTime": 1700000001.4,
                        "request": { "url": "https://app.test/api/fail", "method": "POST", "hasPostData": true, "headers": {} }
                    }
                }),
                json!({
                    "method": "Network.responseReceived",
                    "params": {
                        "requestId": "req-500",
                        "type": "XHR",
                        "timestamp": 1700000001500.0,
                        "response": { "url": "https://app.test/api/fail", "status": 500, "statusText": "Internal Server Error", "mimeType": "application/json", "headers": {} }
                    }
                }),
                json!({
                    "method": "Network.loadingFinished",
                    "params": { "requestId": "req-500", "encodedDataLength": 32 }
                }),
            ];
            for ev in push_events {
                let _ = ws.send(Message::Text(ev.to_string().into())).await;
            }

            while let Some(Ok(msg)) = ws.next().await {
                let Message::Text(text) = msg else { continue };
                let req: Value = serde_json::from_str(&text).unwrap();
                let id = req["id"].as_u64().unwrap();
                let method = req["method"].as_str().unwrap_or("");
                let params = &req["params"];

                let resp = match method {
                    "DOM.resolveNode" => {
                        json!({ "id": id, "result": { "object": { "objectId": "obj-42" } } })
                    }
                    "Runtime.callFunctionOn" => {
                        json!({ "id": id, "result": { "result": { "type": "object", "value": {
                            "found": true,
                            "matched_element": { "tag": "div", "id": "card", "class_name": "box", "text_preview": "Hi", "visible": true },
                            "box_model": { "rect": { "x": 0, "y": 0, "width": 50, "height": 50 }, "margin": {}, "padding": {}, "border_width": {}, "client_width": 50, "client_height": 50, "scroll_width": 50, "scroll_height": 50, "overflow_x": false, "overflow_y": false },
                            "occlusion": { "occluded": false, "occluded_by": null, "point": { "x": 25, "y": 25 } },
                            "computed": { "display": "block", "color": "rgb(0, 0, 0)" }
                        } } } })
                    }
                    "Network.getResponseBody" => {
                        let rid = params["requestId"].as_str().unwrap_or("");
                        if rid == "req-ok" {
                            let long_body = format!("{{\"items\":\"{}\"}}", "a".repeat(400));
                            json!({ "id": id, "result": { "body": long_body, "base64Encoded": false } })
                        } else {
                            json!({ "id": id, "error": { "code": -32000, "message": "No resource with given identifier found" } })
                        }
                    }
                    "Network.getRequestPostData" => {
                        let rid = params["requestId"].as_str().unwrap_or("");
                        if rid == "req-500" {
                            json!({ "id": id, "error": { "code": -32000, "message": "No post data available" } })
                        } else {
                            let long_post = format!("{{\"payload\":\"{}\"}}", "b".repeat(400));
                            json!({ "id": id, "result": { "postData": long_post } })
                        }
                    }
                    "Runtime.getHeapUsage" => {
                        json!({ "id": id, "result": { "usedSize": 4096000, "totalSize": 8192000 } })
                    }
                    "Runtime.evaluate" => {
                        let expr = params["expression"].as_str().unwrap_or("");
                        if expr.contains("querySelectorDeep") {
                            if expr.contains("#missing") {
                                json!({ "id": id, "result": { "result": { "type": "object", "value": { "found": false } } } })
                            } else {
                                json!({ "id": id, "result": { "result": { "type": "object", "value": {
                                    "found": true,
                                    "matched_element": { "tag": "button", "id": "submit", "class_name": "btn", "text_preview": "Save", "visible": true },
                                    "box_model": { "rect": { "x": 10, "y": 20, "width": 100, "height": 40 }, "margin": {}, "padding": {}, "border_width": {}, "client_width": 100, "client_height": 40, "scroll_width": 100, "scroll_height": 40, "overflow_x": false, "overflow_y": false },
                                    "occlusion": { "occluded": true, "occluded_by": "div.modal-backdrop", "point": { "x": 60, "y": 40 } },
                                    "computed": { "display": "inline-flex", "color": "rgb(255, 255, 255)" }
                                } } } })
                            }
                        } else if expr.contains("first-contentful-paint") {
                            json!({ "id": id, "result": { "result": { "type": "object", "value": {
                                "navigation": { "type": "navigate", "ttfb_ms": 25, "dom_interactive_ms": 110, "dom_content_loaded_ms": 140, "load_event_ms": 220, "transfer_size_bytes": 12000 },
                                "web_vitals": { "fcp_ms": 95, "fcp_observed": true, "lcp_ms": null, "lcp_observed": false, "cls": null, "cls_observed": false, "note": "Unobserved metrics are returned as null rather than zero." },
                                "resource_count": 2,
                                "slowest_resources": [],
                                "largest_resources": [],
                                "dom_node_count": 88
                            } } } })
                        } else if expr.contains("domContentLoadedEventEnd") {
                            json!({ "id": id, "result": { "result": { "type": "object", "value": { "ttfb_ms": 25, "dom_content_loaded_ms": 140, "load_event_ms": 220 } } } })
                        } else if expr.contains("readyState") {
                            json!({ "id": id, "result": { "result": { "type": "object", "value": { "url": "https://app.test/home", "title": "Home", "ready": "complete" } } } })
                        } else {
                            json!({ "id": id, "result": { "result": { "type": "object", "value": { "w": 1280, "h": 800, "dpr": 2, "sx": 0, "sy": 0, "docW": 1280, "docH": 1600 } } } })
                        }
                    }
                    _ => json!({ "id": id, "result": {} }),
                };
                if ws
                    .send(Message::Text(resp.to_string().into()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
        format!("ws://{addr}")
    }

    #[tokio::test]
    async fn browser_devtools_network_detail_inspect_diagnose_perf_and_emulate_anti_hallucination()
    {
        let ws_url = spawn_mock_cdp_devtools_server().await;
        let mut session = CdpSession::connect(&ws_url).await.unwrap();
        let _ = session.drain_events(Duration::from_millis(80)).await;

        // 1. browser.network with failed_only filter & capture_window
        let net_all = session
            .list_network_requests("tab-1", &json!({}))
            .await
            .unwrap();
        assert_eq!(net_all["total_matched"], json!(3));
        assert_eq!(net_all["capture_window"]["navigation_seen"], json!(true));
        assert_eq!(
            net_all["capture_window"]["page_loaded_before_attach"],
            json!(false)
        );

        let net_fail = session
            .list_network_requests("tab-1", &json!({ "failed_only": true }))
            .await
            .unwrap();
        assert_eq!(net_fail["total_matched"], json!(2));

        let net_5xx = session
            .list_network_requests("tab-1", &json!({ "status": "5xx", "method": "POST" }))
            .await
            .unwrap();
        assert_eq!(net_5xx["total_matched"], json!(1));
        assert_eq!(net_5xx["items"][0]["request_id"], json!("req-500"));

        // 2. browser.networkDetail: real body vs failed_before_response vs evicted_from_browser_cache
        let ok_detail = session
            .get_network_request_detail(
                "tab-1",
                &json!({ "request_id": "req-ok", "include_body": true }),
            )
            .await
            .unwrap();
        assert_eq!(ok_detail["response_body"]["body_available"], json!(true));
        assert!(ok_detail["response_body"]["body"]
            .as_str()
            .unwrap()
            .contains("items"));

        let fail_detail = session
            .get_network_request_detail(
                "tab-1",
                &json!({ "request_id": "req-fail", "include_body": true }),
            )
            .await
            .unwrap();
        assert_eq!(fail_detail["response_body"]["body_available"], json!(false));
        assert_eq!(
            fail_detail["response_body"]["body_unavailable_reason"],
            json!("failed_before_response")
        );
        assert_eq!(fail_detail["request_body"]["body_available"], json!(true));

        let evicted_detail = session
            .get_network_request_detail(
                "tab-1",
                &json!({ "request_id": "req-500", "include_body": true }),
            )
            .await
            .unwrap();
        assert_eq!(
            evicted_detail["response_body"]["body_available"],
            json!(false)
        );
        assert_eq!(
            evicted_detail["response_body"]["body_unavailable_reason"],
            json!("evicted_from_browser_cache")
        );

        // 3. browser.inspectStyle: factual box_model, occlusion, and explicit ELEMENT_NOT_FOUND
        let style = session
            .inspect_style("tab-1", &json!({ "selector": "#submit" }), None)
            .await
            .unwrap();
        assert_eq!(style["matched_element"]["tag"], json!("button"));
        assert_eq!(style["occlusion"]["occluded"], json!(true));
        assert_eq!(
            style["occlusion"]["occluded_by"],
            json!("div.modal-backdrop")
        );

        let missing = session
            .inspect_style("tab-1", &json!({ "selector": "#missing" }), None)
            .await
            .unwrap_err();
        assert_eq!(missing.error_code(), "ELEMENT_NOT_FOUND");

        // 4. browser.emulate: applies deterministic overrides and echoes active_emulation
        let emu = session
            .emulate(
                "tab-1",
                &json!({
                    "network": "slow_3g",
                    "cpu_throttle": 4,
                    "media": "print",
                    "reduced_motion": "reduce",
                    "user_agent": "MobileTest/1.0",
                    "extra_headers": { "X-Debug": "1" }
                }),
            )
            .await
            .unwrap();
        assert_eq!(emu["active_emulation"]["network"], json!("slow_3g"));
        assert_eq!(emu["active_emulation"]["cpu_throttle"], json!(4.0));
        assert_eq!(emu["active_emulation"]["media"], json!("print"));

        // Invalid preset rejected clearly
        assert!(session
            .emulate("tab-1", &json!({ "network": "9g" }))
            .await
            .is_err());

        // 5. browser.diagnose aggregates console stacks, network failures, and active_emulation
        let diag = session.diagnose("tab-1", &json!({})).await.unwrap();
        assert_eq!(diag["url"], json!("https://app.test/home"));
        assert_eq!(diag["console_summary"]["error_count"], json!(1));
        assert_eq!(
            diag["console_summary"]["top_errors"][0]["source"],
            json!("exception")
        );
        assert_eq!(
            diag["console_summary"]["top_errors"][0]["stack_frames"][0]["function_name"],
            json!("renderCard")
        );
        assert_eq!(diag["network_summary"]["failed_count"], json!(1));
        assert_eq!(diag["network_summary"]["http_error_count"], json!(1));
        assert_eq!(diag["active_emulation"]["network"], json!("slow_3g"));

        // 6. browser.perf returns factual null for unobserved vitals + heap usage
        let perf = session.perf_metrics("tab-1", &json!({})).await.unwrap();
        assert_eq!(perf["web_vitals"]["fcp_ms"], json!(95));
        assert_eq!(perf["web_vitals"]["lcp_observed"], json!(false));
        assert!(perf["web_vitals"]["lcp_ms"].is_null());
        assert_eq!(perf["js_heap"]["used_bytes"], json!(4096000));

        // Reset emulation clears active_emulation
        let reset = session
            .emulate("tab-1", &json!({ "reset": true }))
            .await
            .unwrap();
        assert_eq!(reset["active_emulation"], json!({}));
    }

    #[tokio::test]
    async fn browser_devtools_edge_filters_truncation_element_index_and_emulate_branches() {
        let ws_url = spawn_mock_cdp_devtools_server().await;
        let mut session = CdpSession::connect(&ws_url).await.unwrap();
        let _ = session.drain_events(Duration::from_millis(80)).await;

        // Status filter branches: 2xx, 3xx, 4xx, exact code, url_pattern, resource_type, clear
        let r2 = session
            .list_network_requests(
                "t",
                &json!({ "status": "2xx", "url_pattern": "items", "resource_type": "fetch" }),
            )
            .await
            .unwrap();
        assert_eq!(r2["total_matched"], json!(1));
        assert_eq!(
            session
                .list_network_requests("t", &json!({ "status": "3xx" }))
                .await
                .unwrap()["total_matched"],
            json!(0)
        );
        assert_eq!(
            session
                .list_network_requests("t", &json!({ "status": "4xx" }))
                .await
                .unwrap()["total_matched"],
            json!(0)
        );
        assert_eq!(
            session
                .list_network_requests("t", &json!({ "status": 200 }))
                .await
                .unwrap()["total_matched"],
            json!(1)
        );
        assert_eq!(
            session
                .list_network_requests("t", &json!({ "status": "bad" }))
                .await
                .unwrap()["total_matched"],
            json!(0)
        );

        // network_detail validation & truncation & REQUEST_NOT_FOUND
        let trunc_ok = session
            .get_network_request_detail(
                "t",
                &json!({ "request_id": "req-ok", "include_body": true, "max_bytes": 256 }),
            )
            .await
            .unwrap();
        assert_eq!(trunc_ok["response_body"]["truncated"], json!(true));
        let trunc_post = session
            .get_network_request_detail(
                "t",
                &json!({ "request_id": "req-fail", "include_body": true, "max_bytes": 256 }),
            )
            .await
            .unwrap();
        assert_eq!(trunc_post["request_body"]["truncated"], json!(true));
        let err_post = session
            .get_network_request_detail(
                "t",
                &json!({ "request_id": "req-500", "include_body": true }),
            )
            .await
            .unwrap();
        assert_eq!(err_post["request_body"]["body_available"], json!(false));
        assert!(session
            .get_network_request_detail("t", &json!({}))
            .await
            .is_err());
        let nf = session
            .get_network_request_detail("t", &json!({ "request_id": "nope" }))
            .await
            .unwrap_err();
        assert_eq!(nf.error_code(), "REQUEST_NOT_FOUND");
        // Clear network requests
        let cleared = session
            .list_network_requests("t", &json!({ "clear": true }))
            .await
            .unwrap();
        assert_eq!(cleared["total_matched"], json!(3));
        assert_eq!(session.network_requests().len(), 0);

        // inspect_style validation & ResolvedElementRef path
        assert!(session.inspect_style("t", &json!({}), None).await.is_err());
        let _ = session
            .inspect_style(
                "t",
                &json!({ "properties": ["display", "color"] }),
                Some(&crate::browser::cdp_extra::ResolvedElementRef::from_id(42)),
            )
            .await;

        // emulate remaining presets & validation errors
        for preset in ["offline", "fast_3g", "4g", "online"] {
            let res = session
                .emulate("t", &json!({ "network": preset }))
                .await
                .unwrap();
            assert_eq!(res["tab_id"], json!("t"));
        }
        assert!(session.emulate("t", &json!({})).await.is_err());
        assert!(session
            .emulate("t", &json!({ "cpu_throttle": 0.5 }))
            .await
            .is_err());
        assert!(session
            .emulate("t", &json!({ "media": "braille" }))
            .await
            .is_err());
        assert!(session
            .emulate("t", &json!({ "reduced_motion": "fast" }))
            .await
            .is_err());
        let clear_fields = session
            .emulate(
                "t",
                &json!({
                    "cpu_throttle": 1.0,
                    "user_agent": "",
                    "extra_headers": {},
                    "media": "",
                    "reduced_motion": ""
                }),
            )
            .await
            .unwrap();
        assert_eq!(clear_fields["active_emulation"], json!({}));

        // Body classifier helper branches
        assert_eq!(
            classify_body_unavailable_reason("No data found for resource"),
            "no_body_recorded"
        );
        assert_eq!(
            classify_body_unavailable_reason("CORS preflight opaque"),
            "opaque_or_preflight_response"
        );
        assert_eq!(
            classify_body_unavailable_reason("other error"),
            "cdp_body_unavailable"
        );

        // Event store capture_window when event_stream_supported is false & network eviction
        let mut store = crate::browser::cdp_events::CdpEventStore::default();
        let w = store.capture_window_json(false);
        assert_eq!(w["event_stream_supported"], json!(false));
        assert!(w["note"].as_str().unwrap().contains("does not push"));
        for i in 0..(crate::browser::cdp_events::MAX_NETWORK_REQUEST_BUFFER + 2) {
            store.record(
                "Network.requestWillBeSent",
                &json!({
                    "requestId": format!("r-{i}"),
                    "type": "Fetch",
                    "request": { "url": format!("https://a.test/{i}"), "method": "GET", "headers": { "X-Num": i } }
                }),
            );
        }
        // Update existing requestId path
        store.record(
            "Network.requestWillBeSent",
            &json!({
                "requestId": "r-501",
                "type": "Fetch",
                "request": { "url": "https://a.test/501", "method": "POST", "hasPostData": true, "headers": { "A": "B" } }
            }),
        );
        // Response without prior requestWillBeSent path
        store.record(
            "Network.responseReceived",
            &json!({
                "requestId": "r-orphan",
                "type": "Fetch",
                "response": { "url": "https://a.test/orphan", "status": 200, "mimeType": "text/plain", "headers": {} }
            }),
        );
        assert!(store.network_evicted_count >= 2);
    }
}
