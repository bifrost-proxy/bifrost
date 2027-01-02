use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use bifrost_core::{BifrostError, Result};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};

const DEFAULT_TIMEOUT_MS: u64 = 30_000;
const MAX_TIMEOUT_MS: u64 = 120_000;
const MAX_SSE_TIMEOUT_MS: u64 = 15_000;
const MAX_RESPONSE_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_SSE_RESPONSE_BYTES: usize = 1024 * 1024;

const ALLOWED_METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

const SKIPPED_REQUEST_HEADERS: &[&str] = &[
    "host",
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "content-length",
    "accept-encoding",
];

const SKIPPED_RESPONSE_HEADERS: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "content-length",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdminHttpProxyRequest {
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdminHttpProxyResponse {
    pub status: u16,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    pub body_base64: String,
    #[serde(default)]
    pub truncated: bool,
}

pub fn validate_admin_http_method(raw: &str) -> Result<reqwest::Method> {
    let upper = raw.trim().to_ascii_uppercase();
    if !ALLOWED_METHODS.contains(&upper.as_str()) {
        return Err(BifrostError::Config(format!(
            "unsupported admin.http method '{raw}'; expected one of: {}",
            ALLOWED_METHODS.join(", ")
        )));
    }
    reqwest::Method::from_bytes(upper.as_bytes())
        .map_err(|e| BifrostError::Config(format!("invalid admin.http method '{raw}': {e}")))
}

pub fn validate_admin_http_path(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if !trimmed.starts_with("/_bifrost/api/") && trimmed != "/_bifrost/api" {
        return Err(BifrostError::Config(format!(
            "admin.http path must start with '/_bifrost/api/', got '{trimmed}'"
        )));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(BifrostError::Config(
            "admin.http path contains disallowed whitespace or control characters".to_string(),
        ));
    }
    let path_only = trimmed.split('?').next().unwrap_or(trimmed);
    let decoded =
        urlencoding::decode(path_only).map_err(|_| BifrostError::Config("invalid path".into()))?;
    if decoded.contains('%')
        || decoded.split('/').any(|s| s == ".")
        || [
            "/_bifrost/api/plugins",
            "/_bifrost/api/security",
            "/_bifrost/api/auth",
            "/_bifrost/api/im-gateway",
        ]
        .iter()
        .any(|prefix| decoded.starts_with(prefix))
    {
        return Err(BifrostError::Config("local authorization required".into()));
    }
    let has_traversal = path_only.contains('\\')
        || path_only.split('/').any(|seg| {
            if seg == ".." {
                return true;
            }
            urlencoding::decode(seg)
                .map(|decoded| {
                    decoded.contains('\\') || decoded.split('/').any(|part| part == "..")
                })
                .unwrap_or(false)
        });
    if has_traversal {
        return Err(BifrostError::Config(format!(
            "admin.http path contains disallowed traversal segment: '{trimmed}'"
        )));
    }
    Ok(trimmed.to_string())
}

#[inline(never)]
pub fn execute_admin_http_proxy_boxed<'a>(
    http: &'a reqwest::Client,
    admin_host: &'a str,
    admin_port: u16,
    args_json: &'a str,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String>> + Send + 'a>> {
    Box::pin(execute_admin_http_proxy(
        http, admin_host, admin_port, args_json,
    ))
}

pub async fn execute_admin_http_proxy(
    http: &reqwest::Client,
    admin_host: &str,
    admin_port: u16,
    args_json: &str,
) -> Result<String> {
    let req: AdminHttpProxyRequest = serde_json::from_str(args_json)
        .map_err(|e| BifrostError::Config(format!("invalid admin.http arguments JSON: {e}")))?;
    let method = validate_admin_http_method(&req.method)?;
    let path = validate_admin_http_path(&req.path)?;
    let timeout_ms = req
        .timeout_ms
        .unwrap_or(DEFAULT_TIMEOUT_MS)
        .clamp(500, MAX_TIMEOUT_MS);

    let url = format!("http://{admin_host}:{admin_port}{path}");
    let mut builder = http
        .request(method, &url)
        .header("x-bifrost-remote-forward", "1")
        .timeout(Duration::from_millis(timeout_ms));

    for (name, value) in &req.headers {
        let lower = name.trim().to_ascii_lowercase();
        if lower.starts_with("x-bifrost-")
            || lower.starts_with("x-forwarded-")
            || matches!(
                lower.as_str(),
                "authorization" | "cookie" | "forwarded" | "proxy-authorization"
            )
        {
            return Err(BifrostError::Config("credential forwarding denied".into()));
        }
        if lower.is_empty() || SKIPPED_REQUEST_HEADERS.contains(&lower.as_str()) {
            continue;
        }
        builder = builder.header(name.trim(), value.as_str());
    }

    if let Some(body_b64) = &req.body_base64 {
        let bytes = BASE64_STANDARD
            .decode(body_b64.as_bytes())
            .map_err(|e| BifrostError::Config(format!("invalid admin.http body_base64: {e}")))?;
        builder = builder.body(bytes);
    }

    let response = builder
        .send()
        .await
        .map_err(|e| BifrostError::Network(format!("admin.http request failed ({path}): {e}")))?;

    let status = response.status().as_u16();
    let mut resp_headers = Vec::new();
    let mut is_sse = false;
    for (name, value) in response.headers() {
        let lower = name.as_str().to_ascii_lowercase();
        if SKIPPED_RESPONSE_HEADERS.contains(&lower.as_str()) {
            continue;
        }
        if let Ok(val_str) = value.to_str() {
            if lower == "content-type" && val_str.to_ascii_lowercase().contains("text/event-stream")
            {
                is_sse = true;
            }
            resp_headers.push((name.as_str().to_string(), val_str.to_string()));
        }
    }

    let (body_bytes, truncated) = if is_sse {
        read_bounded_stream(
            response,
            MAX_SSE_RESPONSE_BYTES,
            Duration::from_millis(timeout_ms.min(MAX_SSE_TIMEOUT_MS)),
        )
        .await?
    } else {
        read_bounded_stream(
            response,
            MAX_RESPONSE_BODY_BYTES,
            Duration::from_millis(timeout_ms),
        )
        .await?
    };

    let proxy_resp = AdminHttpProxyResponse {
        status,
        headers: resp_headers,
        body_base64: BASE64_STANDARD.encode(&body_bytes),
        truncated,
    };

    serde_json::to_string(&proxy_resp)
        .map_err(|e| BifrostError::Config(format!("serialize admin.http response failed: {e}")))
}

async fn read_bounded_stream(
    response: reqwest::Response,
    max_bytes: usize,
    deadline_dur: Duration,
) -> Result<(Vec<u8>, bool)> {
    let mut stream = response.bytes_stream();
    let mut out = Vec::new();
    let mut truncated = false;
    let deadline = tokio::time::Instant::now() + deadline_dur;

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            truncated = true;
            break;
        }
        match tokio::time::timeout(remaining, stream.next()).await {
            Ok(Some(Ok(chunk))) => {
                if out.len().saturating_add(chunk.len()) > max_bytes {
                    let take = max_bytes.saturating_sub(out.len());
                    out.extend_from_slice(&chunk[..take]);
                    truncated = true;
                    break;
                }
                out.extend_from_slice(&chunk);
            }
            Ok(Some(Err(err))) => {
                if !out.is_empty() {
                    truncated = true;
                    break;
                }
                return Err(BifrostError::Network(format!(
                    "admin.http failed reading response body: {err}"
                )));
            }
            Ok(None) => break,
            Err(_) => {
                truncated = true;
                break;
            }
        }
    }

    Ok((out, truncated))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_mock_admin_server() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 2048];
                    loop {
                        let Ok(n) = stream.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let hdrs = String::from_utf8_lossy(&buf[..pos]);
                            let cl = hdrs
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    k.eq_ignore_ascii_case("content-length")
                                        .then(|| v.trim().parse::<usize>().ok())
                                        .flatten()
                                })
                                .unwrap_or(0);
                            if buf.len() >= pos + 4 + cl {
                                break;
                            }
                        }
                    }
                    let req_str = String::from_utf8_lossy(&buf);
                    let first_line = req_str.lines().next().unwrap_or("");
                    let response = if first_line
                        .starts_with("POST /_bifrost/api/replay/execute/unified?mode=cli ")
                        && req_str.to_ascii_lowercase().contains("x-custom: abc")
                    {
                        let body = r#"{"created":true}"#;
                        format!(
                            "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nX-Resp: ok\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else if first_line.starts_with("GET /_bifrost/api/sse-demo ") {
                        let body = "event: message\ndata: {\"ok\":true}\n\n";
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else if first_line.starts_with("GET /_bifrost/api/breakpoint/settings ") {
                        let body = r#"{"enabled":true}"#;
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else {
                        let body = r#"{"error":"missing"}"#;
                        format!(
                            "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    };
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        port
    }

    #[test]
    fn validates_method_and_path_strictly() {
        for path in [
            "plugins/app",
            "auth/session",
            "security/csrf",
            "im-gateway/manager/security",
            "%69m-gateway/manager/security",
            "x/./foo",
        ] {
            assert!(validate_admin_http_path(&format!("/_bifrost/api/{path}")).is_err());
        }
        assert_eq!(
            validate_admin_http_method("get").unwrap(),
            reqwest::Method::GET
        );
        assert_eq!(
            validate_admin_http_method("PATCH").unwrap(),
            reqwest::Method::PATCH
        );
        assert!(validate_admin_http_method("CONNECT").is_err());

        assert_eq!(
            validate_admin_http_path("/_bifrost/api/rules?enabled=true").unwrap(),
            "/_bifrost/api/rules?enabled=true"
        );
        assert!(validate_admin_http_path("/etc/passwd").is_err());
        assert!(validate_admin_http_path("/_bifrost/api/../secret").is_err());
        assert!(validate_admin_http_path("/_bifrost/api/%2e%2e/secret").is_err());
        assert!(validate_admin_http_path("/_bifrost/api/foo%2F..%2Fsecret").is_err());
        assert_eq!(
            validate_admin_http_path("/_bifrost/api/group-rules/group%2Fwith%2Fslash").unwrap(),
            "/_bifrost/api/group-rules/group%2Fwith%2Fslash"
        );
        assert!(validate_admin_http_path("/_bifrost/api/test\r\nX:1").is_err());
        assert!(validate_admin_http_path("/_bifrost/api/bad path").is_err());
    }

    #[tokio::test]
    async fn forwards_http_requests_headers_bodies_and_non_2xx_statuses() {
        let port = spawn_mock_admin_server().await;
        let client = reqwest::Client::new();

        let req = AdminHttpProxyRequest {
            method: "POST".to_string(),
            path: "/_bifrost/api/replay/execute/unified?mode=cli".to_string(),
            headers: vec![
                ("Host".to_string(), "ignored.example".to_string()),
                ("Content-Type".to_string(), "application/json".to_string()),
                ("X-Custom".to_string(), "abc".to_string()),
            ],
            body_base64: Some(BASE64_STANDARD.encode(br#"{"hello":"world"}"#)),
            timeout_ms: Some(5_000),
        };
        let raw_resp = execute_admin_http_proxy(
            &client,
            "127.0.0.1",
            port,
            &serde_json::to_string(&req).unwrap(),
        )
        .await
        .unwrap();
        let parsed: AdminHttpProxyResponse = serde_json::from_str(&raw_resp).unwrap();
        assert_eq!(parsed.status, 201);
        assert!(!parsed.truncated);
        assert!(parsed
            .headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("x-resp") && v == "ok"));
        let decoded = BASE64_STANDARD
            .decode(parsed.body_base64.as_bytes())
            .unwrap();
        assert_eq!(String::from_utf8(decoded).unwrap(), r#"{"created":true}"#);

        // 404 passthrough
        let req404 = AdminHttpProxyRequest {
            method: "GET".to_string(),
            path: "/_bifrost/api/not-there".to_string(),
            headers: vec![],
            body_base64: None,
            timeout_ms: None,
        };
        let resp404: AdminHttpProxyResponse = serde_json::from_str(
            &execute_admin_http_proxy(
                &client,
                "127.0.0.1",
                port,
                &serde_json::to_string(&req404).unwrap(),
            )
            .await
            .unwrap(),
        )
        .unwrap();
        assert_eq!(resp404.status, 404);

        // SSE response
        let req_sse = AdminHttpProxyRequest {
            method: "GET".to_string(),
            path: "/_bifrost/api/sse-demo".to_string(),
            headers: vec![],
            body_base64: None,
            timeout_ms: Some(2_000),
        };
        let resp_sse: AdminHttpProxyResponse = serde_json::from_str(
            &execute_admin_http_proxy(
                &client,
                "127.0.0.1",
                port,
                &serde_json::to_string(&req_sse).unwrap(),
            )
            .await
            .unwrap(),
        )
        .unwrap();
        assert_eq!(resp_sse.status, 200);
        let sse_body = String::from_utf8(
            BASE64_STANDARD
                .decode(resp_sse.body_base64.as_bytes())
                .unwrap(),
        )
        .unwrap();
        assert!(sse_body.contains("event: message"));

        // Invalid JSON & invalid base64
        assert!(
            execute_admin_http_proxy(&client, "127.0.0.1", port, "not-json")
                .await
                .is_err()
        );
        let bad_b64 = AdminHttpProxyRequest {
            method: "POST".to_string(),
            path: "/_bifrost/api/not-there".to_string(),
            headers: vec![],
            body_base64: Some("!!!not-base64!!!".to_string()),
            timeout_ms: None,
        };
        assert!(execute_admin_http_proxy(
            &client,
            "127.0.0.1",
            port,
            &serde_json::to_string(&bad_b64).unwrap(),
        )
        .await
        .is_err());
    }

    #[tokio::test]
    async fn executor_dispatches_admin_http_command_end_to_end() {
        let port = spawn_mock_admin_server().await;
        let executor = crate::remote_invoke::RemoteInvokeExecutor::new("127.0.0.1", port);
        let req = AdminHttpProxyRequest {
            method: "GET".to_string(),
            path: "/_bifrost/api/breakpoint/settings".to_string(),
            headers: vec![],
            body_base64: None,
            timeout_ms: Some(5_000),
        };
        let cmd: crate::remote_invoke::types::RemoteCommand =
            serde_json::from_value(serde_json::json!({
                "kind": "query.readonly",
                "command": "admin.http",
                "args_json": serde_json::to_string(&req).unwrap(),
            }))
            .unwrap();
        let resp = executor.execute(&cmd).await.unwrap();
        assert_eq!(resp.exit_code, 0);
        let proxy_resp: AdminHttpProxyResponse =
            serde_json::from_str(resp.stdout.as_deref().unwrap()).unwrap();
        assert_eq!(proxy_resp.status, 200);
        let decoded = BASE64_STANDARD
            .decode(proxy_resp.body_base64.as_bytes())
            .unwrap();
        assert_eq!(String::from_utf8(decoded).unwrap(), r#"{"enabled":true}"#);
    }

    #[tokio::test]
    async fn read_bounded_stream_truncates_on_max_bytes_and_deadline() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = stream.read(&mut buf).await;
                    let req = String::from_utf8_lossy(&buf);
                    if req.contains("/big") {
                        let body = "0123456789abcdef";
                        let _ = stream
                            .write_all(
                                format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                    body.len()
                                )
                                .as_bytes(),
                            )
                            .await;
                    } else if req.contains("/slow") {
                        let _ = stream
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n6\r\nfirst\n\r\n")
                            .await;
                        let _ = stream.flush().await;
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        let _ = stream.write_all(b"0\r\n\r\n").await;
                    } else if req.contains("/drop-mid") {
                        let _ = stream
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 100\r\nConnection: close\r\n\r\npartial")
                            .await;
                        let _ = stream.flush().await;
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    } else {
                        let _ = stream
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n")
                            .await;
                        let _ = stream.flush().await;
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        let _ = stream.write_all(b"ZZZZ\r\n").await;
                    }
                    let _ = stream.shutdown().await;
                });
            }
        });

        let client = reqwest::Client::new();

        // Max bytes truncation
        let resp_big = client
            .get(format!("http://127.0.0.1:{port}/big"))
            .send()
            .await
            .unwrap();
        let (bytes, truncated) = read_bounded_stream(resp_big, 6, Duration::from_secs(2))
            .await
            .unwrap();
        assert!(truncated);
        assert_eq!(bytes, b"012345");

        // Zero deadline hits remaining.is_zero()
        let resp_zero = client
            .get(format!("http://127.0.0.1:{port}/slow"))
            .send()
            .await
            .unwrap();
        let (_bytes, truncated_zero) = read_bounded_stream(resp_zero, 1024, Duration::ZERO)
            .await
            .unwrap();
        assert!(truncated_zero);

        // Short deadline times out waiting for next chunk
        let resp_slow = client
            .get(format!("http://127.0.0.1:{port}/slow"))
            .send()
            .await
            .unwrap();
        let (slow_bytes, truncated_slow) =
            read_bounded_stream(resp_slow, 1024, Duration::from_millis(80))
                .await
                .unwrap();
        assert!(truncated_slow);
        assert!(String::from_utf8_lossy(&slow_bytes).contains("first"));

        // Partial body followed by EOF error sets truncated=true without failing
        let resp_drop = client
            .get(format!("http://127.0.0.1:{port}/drop-mid"))
            .send()
            .await
            .unwrap();
        let (drop_bytes, drop_trunc) = read_bounded_stream(resp_drop, 1024, Duration::from_secs(2))
            .await
            .unwrap();
        assert!(drop_trunc);
        assert_eq!(drop_bytes, b"partial");

        // Corrupt chunk with zero prior bytes returns Err
        let resp_bad = client
            .get(format!("http://127.0.0.1:{port}/bad-chunk"))
            .send()
            .await
            .unwrap();
        assert!(read_bounded_stream(resp_bad, 1024, Duration::from_secs(2))
            .await
            .is_err());
    }
}
