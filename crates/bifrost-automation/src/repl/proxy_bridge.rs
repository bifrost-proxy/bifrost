use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};

use crate::config::{AutomationError, Result};

const ADMIN_API_PREFIX: &str = "/_bifrost/api";

pub(crate) fn resolve_local_admin_base_url(data_dir: &Path, args: &Value) -> String {
    if let Some(explicit) = args
        .get("admin_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return explicit.trim_end_matches('/').to_string();
    }
    if let Ok(env_url) = std::env::var("BIFROST_ADMIN_URL") {
        let trimmed = env_url.trim();
        if !trimmed.is_empty() {
            return trimmed.trim_end_matches('/').to_string();
        }
    }
    let runtime_path = data_dir.join("runtime.json");
    if let Ok(raw) = std::fs::read_to_string(&runtime_path) {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            if let Some(port) = val.get("port").and_then(Value::as_u64) {
                let host = val
                    .get("host")
                    .and_then(Value::as_str)
                    .filter(|h| !h.trim().is_empty() && *h != "0.0.0.0" && *h != "::")
                    .unwrap_or("127.0.0.1");
                return format!("http://{host}:{port}");
            }
        }
    }
    "http://127.0.0.1:9900".to_string()
}

fn require_page_id<'a>(args: &'a Value, op: &str) -> Result<&'a str> {
    args.get("page_id")
        .or_else(|| args.get("page"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AutomationError::InvalidArgument(format!("devtools.{op} requires non-empty 'page_id'"))
        })
}

async fn send_admin_request(
    base_url: &str,
    method: reqwest::Method,
    path_and_query: &str,
    body: Option<Value>,
    timeout_ms: u64,
) -> Result<Value> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(timeout_ms.clamp(500, 60_000)))
        .build()
        .map_err(|e| AutomationError::BrowserCdp(format!("build admin HTTP client failed: {e}")))?;

    let url = format!("{base_url}{ADMIN_API_PREFIX}{path_and_query}");
    let mut req = client.request(method, &url);
    if let Ok(token) = std::env::var("BIFROST_ADMIN_TOKEN") {
        let t = token.trim();
        if !t.is_empty() {
            req = req.bearer_auth(t);
        }
    }
    if let Some(payload) = body {
        let encoded = serde_json::to_string(&payload)
            .map_err(|e| AutomationError::InvalidArgument(format!("encode admin payload: {e}")))?;
        req = req.header("content-type", "application/json").body(encoded);
    }

    let resp = req.send().await.map_err(|e| {
        if e.is_connect() {
            AutomationError::coded(
                "PROXY_NOT_RUNNING",
                "proxy_admin",
                format!("Bifrost Admin API is not reachable at {base_url}"),
                "Start the local proxy with `bifrost start` (or pass `admin_url`) before calling devtools.* or traffic.*.",
                true,
                Some(json!({ "admin_url": base_url })),
            )
        } else {
            AutomationError::BrowserCdp(format!("Bifrost Admin request failed ({url}): {e}"))
        }
    })?;

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    let parsed: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }));
    if !status.is_success() {
        let msg = parsed
            .get("error")
            .or_else(|| parsed.get("message"))
            .and_then(Value::as_str)
            .unwrap_or(if text.is_empty() {
                "Admin API error"
            } else {
                &text
            });
        return Err(AutomationError::coded(
            "ADMIN_API_ERROR",
            "proxy_admin",
            format!("HTTP {} from {}: {}", status.as_u16(), path_and_query, msg),
            "Inspect the error message or run `bifrost devtools status` to verify proxy and page state.",
            status.is_server_error(),
            Some(parsed),
        ));
    }
    Ok(parsed)
}

pub(crate) async fn execute_proxy_api(
    surface: &str,
    op: &str,
    args: &Value,
    data_dir: &Path,
) -> Result<Value> {
    let base_url = resolve_local_admin_base_url(data_dir, args);
    let timeout_ms = args
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(10_000);

    match (surface, op) {
        ("devtools", "status") => {
            send_admin_request(
                &base_url,
                reqwest::Method::GET,
                "/devtools/status",
                None,
                timeout_ms,
            )
            .await
        }
        ("devtools", "pages") => {
            let online = args.get("online").and_then(Value::as_bool).unwrap_or(true);
            let include_summary = args
                .get("include_summary")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let path = format!("/devtools/pages?online={online}&include_summary={include_summary}");
            send_admin_request(&base_url, reqwest::Method::GET, &path, None, timeout_ms).await
        }
        ("devtools", "page") => {
            let page_id = require_page_id(args, "page")?;
            let path = format!("/devtools/pages/{}", urlencoding_segment(page_id));
            send_admin_request(&base_url, reqwest::Method::GET, &path, None, timeout_ms).await
        }
        ("devtools", "snapshot") => {
            let page_id = require_page_id(args, "snapshot")?;
            let scope = args.get("scope").and_then(Value::as_str).unwrap_or("full");
            let fresh = args.get("fresh").and_then(Value::as_bool).unwrap_or(false);
            let path = format!(
                "/devtools/pages/{}/snapshot?scope={}&fresh={fresh}&timeout_ms={timeout_ms}",
                urlencoding_segment(page_id),
                urlencoding_segment(scope)
            );
            send_admin_request(&base_url, reqwest::Method::GET, &path, None, timeout_ms).await
        }
        ("devtools", "diagnose") => {
            let page_id = require_page_id(args, "diagnose")?;
            let fresh = args.get("fresh").and_then(Value::as_bool).unwrap_or(false);
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|v| (v as usize).clamp(1, 50))
                .unwrap_or(10);
            let path = format!(
                "/devtools/pages/{}/snapshot?scope=full&fresh={fresh}&timeout_ms={timeout_ms}",
                urlencoding_segment(page_id)
            );
            let snap = send_admin_request(&base_url, reqwest::Method::GET, &path, None, timeout_ms)
                .await?;
            let console = snap
                .get("console")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let network = snap
                .get("network")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let console_errors: Vec<Value> = console
                .iter()
                .rev()
                .filter(|m| {
                    m.get("level")
                        .and_then(Value::as_str)
                        .map(|l| l.eq_ignore_ascii_case("error"))
                        .unwrap_or(false)
                })
                .take(limit)
                .cloned()
                .collect();
            let net_failures: Vec<Value> = network
                .iter()
                .rev()
                .filter(|e| {
                    e.get("error_text").and_then(Value::as_str).is_some()
                        || e.get("status")
                            .and_then(Value::as_u64)
                            .map(|s| s == 0 || s >= 400)
                            .unwrap_or(false)
                })
                .take(limit)
                .cloned()
                .collect();
            Ok(json!({
                "page": snap.get("page"),
                "capture_window": snap.get("capture_window"),
                "console_summary": {
                    "total": console.len(),
                    "error_count": console.iter().filter(|m| m.get("level").and_then(Value::as_str) == Some("error")).count(),
                    "top_errors": console_errors,
                },
                "network_summary": {
                    "total": network.len(),
                    "failure_count": network.iter().filter(|e| e.get("error_text").is_some() || e.get("status").and_then(Value::as_u64).map(|s| s == 0 || s >= 400).unwrap_or(false)).count(),
                    "top_failures": net_failures,
                },
            }))
        }
        ("devtools", "console") => {
            let page_id = require_page_id(args, "console")?;
            let fresh = args.get("fresh").and_then(Value::as_bool).unwrap_or(false);
            let level = args
                .get("level")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|v| (v as usize).clamp(1, 200))
                .unwrap_or(50);
            let path = format!(
                "/devtools/pages/{}/snapshot?scope=console&fresh={fresh}&timeout_ms={timeout_ms}",
                urlencoding_segment(page_id)
            );
            let snap = send_admin_request(&base_url, reqwest::Method::GET, &path, None, timeout_ms)
                .await?;
            let all = snap
                .get("console")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let filtered: Vec<Value> = all
                .into_iter()
                .filter(|m| {
                    level
                        .as_deref()
                        .map(|lv| {
                            m.get("level")
                                .and_then(Value::as_str)
                                .map(|v| v.eq_ignore_ascii_case(lv))
                                .unwrap_or(false)
                        })
                        .unwrap_or(true)
                })
                .filter(|m| {
                    query
                        .as_deref()
                        .map(|q| {
                            m.get("text")
                                .and_then(Value::as_str)
                                .map(|t| t.to_ascii_lowercase().contains(q))
                                .unwrap_or(false)
                        })
                        .unwrap_or(true)
                })
                .collect();
            let total_matched = filtered.len();
            let items: Vec<Value> = filtered.into_iter().rev().take(limit).collect();
            Ok(json!({
                "page_id": page_id,
                "total_matched": total_matched,
                "returned": items.len(),
                "truncated": total_matched > items.len(),
                "messages": items,
                "capture_window": snap.get("capture_window"),
            }))
        }
        ("devtools", "network") => {
            let page_id = require_page_id(args, "network")?;
            let fresh = args.get("fresh").and_then(Value::as_bool).unwrap_or(false);
            let failed_only = args
                .get("failed_only")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let query = args
                .get("query")
                .or_else(|| args.get("url_pattern"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|v| (v as usize).clamp(1, 200))
                .unwrap_or(50);
            let path = format!(
                "/devtools/pages/{}/snapshot?scope=network&fresh={fresh}&timeout_ms={timeout_ms}",
                urlencoding_segment(page_id)
            );
            let snap = send_admin_request(&base_url, reqwest::Method::GET, &path, None, timeout_ms)
                .await?;
            let all = snap
                .get("network")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let filtered: Vec<Value> = all
                .into_iter()
                .filter(|e| {
                    if failed_only {
                        let is_fail = e.get("error_text").and_then(Value::as_str).is_some()
                            || e.get("status")
                                .and_then(Value::as_u64)
                                .map(|s| s == 0 || s >= 400)
                                .unwrap_or(false);
                        if !is_fail {
                            return false;
                        }
                    }
                    if let Some(ref q) = query {
                        let url_ok = e
                            .get("url")
                            .and_then(Value::as_str)
                            .map(|u| u.to_ascii_lowercase().contains(q))
                            .unwrap_or(false);
                        if !url_ok {
                            return false;
                        }
                    }
                    true
                })
                .collect();
            let total_matched = filtered.len();
            let items: Vec<Value> = filtered.into_iter().rev().take(limit).collect();
            Ok(json!({
                "page_id": page_id,
                "total_matched": total_matched,
                "returned": items.len(),
                "truncated": total_matched > items.len(),
                "items": items,
                "capture_window": snap.get("capture_window"),
            }))
        }
        ("devtools", "dom_query") | ("devtools", "dom_get") | ("devtools", "inspect_style") => {
            let page_id = require_page_id(args, op)?;
            let cmd = match op {
                "dom_query" => "dom.query",
                "dom_get" => "dom.get",
                _ => "dom.styles",
            };
            let path = format!("/devtools/pages/{}/commands", urlencoding_segment(page_id));
            send_admin_request(
                &base_url,
                reqwest::Method::POST,
                &path,
                Some(json!({ "command": cmd, "params": args })),
                timeout_ms,
            )
            .await
        }
        ("devtools", "eval") => {
            let page_id = require_page_id(args, "eval")?;
            let expression = args
                .get("expression")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    AutomationError::InvalidArgument(
                        "devtools.eval requires 'expression'".to_string(),
                    )
                })?;
            let path = format!("/devtools/pages/{}/commands", urlencoding_segment(page_id));
            let mut params = json!({ "expression": expression, "timeout_ms": timeout_ms });
            if let Some(max_chars) = args.get("max_result_chars").and_then(Value::as_u64) {
                params["max_result_chars"] = json!(max_chars);
            }
            send_admin_request(
                &base_url,
                reqwest::Method::POST,
                &path,
                Some(json!({ "command": "runtime.evaluate", "params": params })),
                timeout_ms + 2_000,
            )
            .await
        }
        ("traffic", "list") => {
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|v| v.clamp(1, 200))
                .unwrap_or(30);
            let mut query_parts = vec![format!("limit={limit}")];
            for (arg_key, qs_key) in [
                ("host", "host"),
                ("method", "method"),
                ("status", "status"),
                ("url", "url"),
            ] {
                if let Some(val) = args
                    .get(arg_key)
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    query_parts.push(format!("{qs_key}={}", urlencoding_segment(val)));
                }
            }
            let path = format!("/traffic?{}", query_parts.join("&"));
            send_admin_request(&base_url, reqwest::Method::GET, &path, None, timeout_ms).await
        }
        ("traffic", "get") => {
            let id = args
                .get("id")
                .or_else(|| args.get("traffic_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AutomationError::InvalidArgument("traffic.get requires 'id'".to_string())
                })?;
            let path = format!("/traffic/{}", urlencoding_segment(id));
            send_admin_request(&base_url, reqwest::Method::GET, &path, None, timeout_ms).await
        }
        ("traffic", "match_candidates") => {
            let url = args
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AutomationError::InvalidArgument(
                        "traffic.matchCandidates requires 'url'".to_string(),
                    )
                })?;
            let method = args.get("method").and_then(Value::as_str).unwrap_or("GET");
            let mut qs = format!(
                "url={}&method={}",
                urlencoding_segment(url),
                urlencoding_segment(method)
            );
            if let Some(at_ms) = args.get("at_ms").and_then(Value::as_u64) {
                qs.push_str(&format!("&at_ms={at_ms}"));
            }
            if let Some(window_ms) = args.get("window_ms").and_then(Value::as_u64) {
                qs.push_str(&format!("&window_ms={window_ms}"));
            }
            if let Some(limit) = args.get("limit").and_then(Value::as_u64) {
                qs.push_str(&format!("&limit={limit}"));
            }
            let path = format!("/devtools/network/traffic-candidates?{qs}");
            send_admin_request(&base_url, reqwest::Method::GET, &path, None, timeout_ms).await
        }
        ("traffic", "by_client_req_id") => {
            let client_req_id = args
                .get("client_req_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AutomationError::InvalidArgument(
                        "traffic.byClientReqId requires 'client_req_id'".to_string(),
                    )
                })?;
            let path = format!(
                "/devtools/network/traffic/{}",
                urlencoding_segment(client_req_id)
            );
            send_admin_request(&base_url, reqwest::Method::GET, &path, None, timeout_ms).await
        }
        _ => Err(AutomationError::InvalidArgument(format!(
            "unsupported proxy API operation '{surface}.{op}'"
        ))),
    }
}

fn urlencoding_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_local_admin_base_url_prefers_explicit_then_runtime_json() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("runtime.json"),
            r#"{"host":"0.0.0.0","port":19900}"#,
        )
        .unwrap();
        assert_eq!(
            resolve_local_admin_base_url(
                dir.path(),
                &json!({"admin_url": "http://127.0.0.1:8888/"})
            ),
            "http://127.0.0.1:8888"
        );
        // When BIFROST_ADMIN_URL is not set, runtime.json port is used with 127.0.0.1 for 0.0.0.0
        if std::env::var("BIFROST_ADMIN_URL").is_err() {
            assert_eq!(
                resolve_local_admin_base_url(dir.path(), &json!({})),
                "http://127.0.0.1:19900"
            );
        }
    }

    #[test]
    fn urlencoding_segment_encodes_query_and_slashes() {
        assert_eq!(
            urlencoding_segment("https://a.test/x?y=1"),
            "https%3A%2F%2Fa.test%2Fx%3Fy%3D1"
        );
    }

    #[tokio::test]
    async fn execute_proxy_api_validates_required_args_and_unknown_ops() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            execute_proxy_api("devtools", "page", &json!({}), dir.path())
                .await
                .is_err()
        );
        assert!(execute_proxy_api("traffic", "get", &json!({}), dir.path())
            .await
            .is_err());
        assert!(
            execute_proxy_api("devtools", "unknown_op", &json!({}), dir.path())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn execute_proxy_api_covers_devtools_and_traffic_endpoints() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..14 {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req_line = String::from_utf8_lossy(&buf[..n])
                        .lines()
                        .next()
                        .unwrap_or("")
                        .to_string();
                    let (status, body) = if req_line.contains("/devtools/status") {
                        ("200 OK", r#"{"online_pages":1}"#.to_string())
                    } else if req_line.contains("/devtools/pages?") {
                        ("200 OK", r#"{"pages":[{"page_id":"pg_1"}]}"#.to_string())
                    } else if req_line.contains("/devtools/pages/pg_1/snapshot") {
                        (
                            "200 OK",
                            r#"{"page":{"page_id":"pg_1"},"capture_window":{"dom_version":2},"console":[{"level":"error","text":"boom","at_ms":10}],"network":[{"url":"https://a.test/fail","method":"GET","status":500,"at_ms":20}]}"#.to_string(),
                        )
                    } else if req_line.contains("/devtools/pages/pg_1/commands") {
                        (
                            "200 OK",
                            r#"{"ok":true,"result":{"tag":"div"}}"#.to_string(),
                        )
                    } else if req_line.contains("/devtools/pages/pg_1") {
                        ("200 OK", r#"{"page":{"page_id":"pg_1"}}"#.to_string())
                    } else if req_line.contains("/devtools/network/traffic-candidates") {
                        (
                            "200 OK",
                            r#"{"ok":true,"match_confidence":"candidate","candidate_count":1,"candidates":[{"traffic_id":"t1"}]}"#.to_string(),
                        )
                    } else if req_line.contains("/devtools/network/traffic/cr_1") {
                        (
                            "200 OK",
                            r#"{"ok":true,"traffic_id":"t1","match_confidence":"exact"}"#
                                .to_string(),
                        )
                    } else if req_line.contains("/traffic/t1") {
                        ("200 OK", r#"{"id":"t1","status":200}"#.to_string())
                    } else if req_line.contains("/traffic?") {
                        ("200 OK", r#"{"records":[{"id":"t1"}]}"#.to_string())
                    } else {
                        ("404 Not Found", r#"{"error":"not found"}"#.to_string())
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let base = format!("http://{addr}");
        let st = execute_proxy_api(
            "devtools",
            "status",
            &json!({"admin_url": base}),
            dir.path(),
        )
        .await
        .unwrap();
        assert_eq!(st["online_pages"], json!(1));
        let pages = execute_proxy_api("devtools", "pages", &json!({"admin_url": base}), dir.path())
            .await
            .unwrap();
        assert_eq!(pages["pages"][0]["page_id"], json!("pg_1"));
        let page = execute_proxy_api(
            "devtools",
            "page",
            &json!({"admin_url": base, "page_id": "pg_1"}),
            dir.path(),
        )
        .await
        .unwrap();
        assert_eq!(page["page"]["page_id"], json!("pg_1"));
        let snap = execute_proxy_api(
            "devtools",
            "snapshot",
            &json!({"admin_url": base, "page_id": "pg_1"}),
            dir.path(),
        )
        .await
        .unwrap();
        assert_eq!(snap["capture_window"]["dom_version"], json!(2));
        let diag = execute_proxy_api(
            "devtools",
            "diagnose",
            &json!({"admin_url": base, "page_id": "pg_1"}),
            dir.path(),
        )
        .await
        .unwrap();
        assert_eq!(diag["console_summary"]["error_count"], json!(1));
        assert_eq!(diag["network_summary"]["failure_count"], json!(1));
        let con = execute_proxy_api(
            "devtools",
            "console",
            &json!({"admin_url": base, "page_id": "pg_1", "level": "error", "query": "boom"}),
            dir.path(),
        )
        .await
        .unwrap();
        assert_eq!(con["returned"], json!(1));
        let net = execute_proxy_api(
            "devtools",
            "network",
            &json!({"admin_url": base, "page_id": "pg_1", "failed_only": true, "query": "fail"}),
            dir.path(),
        )
        .await
        .unwrap();
        assert_eq!(net["returned"], json!(1));
        let style = execute_proxy_api(
            "devtools",
            "inspect_style",
            &json!({"admin_url": base, "page_id": "pg_1", "selector": "#app"}),
            dir.path(),
        )
        .await
        .unwrap();
        assert_eq!(style["ok"], json!(true));
        let ev = execute_proxy_api(
            "devtools",
            "eval",
            &json!({"admin_url": base, "page_id": "pg_1", "expression": "1+1"}),
            dir.path(),
        )
        .await
        .unwrap();
        assert_eq!(ev["ok"], json!(true));
        let tl = execute_proxy_api(
            "traffic",
            "list",
            &json!({"admin_url": base, "host": "a.test"}),
            dir.path(),
        )
        .await
        .unwrap();
        assert_eq!(tl["records"][0]["id"], json!("t1"));
        let tg = execute_proxy_api(
            "traffic",
            "get",
            &json!({"admin_url": base, "id": "t1"}),
            dir.path(),
        )
        .await
        .unwrap();
        assert_eq!(tg["status"], json!(200));
        let tb = execute_proxy_api(
            "traffic",
            "by_client_req_id",
            &json!({"admin_url": base, "client_req_id": "cr_1"}),
            dir.path(),
        )
        .await
        .unwrap();
        assert_eq!(tb["match_confidence"], json!("exact"));
        let tc = execute_proxy_api(
            "traffic",
            "match_candidates",
            &json!({"admin_url": base, "url": "https://a.test/fail", "method": "GET", "at_ms": 20}),
            dir.path(),
        )
        .await
        .unwrap();
        assert_eq!(tc["match_confidence"], json!("candidate"));

        // Non-2xx returns ADMIN_API_ERROR
        let err = execute_proxy_api(
            "traffic",
            "get",
            &json!({"admin_url": base, "id": "missing"}),
            dir.path(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.error_code(), "ADMIN_API_ERROR");

        // Unreachable port returns PROXY_NOT_RUNNING
        let down = execute_proxy_api(
            "devtools",
            "status",
            &json!({"admin_url": "http://127.0.0.1:1"}),
            dir.path(),
        )
        .await
        .unwrap_err();
        assert_eq!(down.error_code(), "PROXY_NOT_RUNNING");

        server.abort();
    }
}
