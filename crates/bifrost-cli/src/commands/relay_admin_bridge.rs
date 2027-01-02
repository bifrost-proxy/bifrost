use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use bifrost_admin::remote_invoke::admin_http_proxy::{
    AdminHttpProxyRequest, AdminHttpProxyResponse,
};
use bifrost_core::{BifrostError, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_REQUEST_BODY_BYTES: usize = 8 * 1024 * 1024;

pub(crate) trait RelayAdminTransport: Send + Sync + 'static {
    fn forward<'a>(
        &'a self,
        req: AdminHttpProxyRequest,
    ) -> Pin<Box<dyn Future<Output = Result<AdminHttpProxyResponse>> + Send + 'a>>;
}

impl RelayAdminTransport for super::remote::RelayAdminSession {
    fn forward<'a>(
        &'a self,
        req: AdminHttpProxyRequest,
    ) -> Pin<Box<dyn Future<Output = Result<AdminHttpProxyResponse>> + Send + 'a>> {
        Box::pin(async move { self.execute_admin_http(&req).await })
    }
}

pub(crate) fn start_relay_admin_bridge(
    relay_url: &str,
    device_selector: &str,
    allow_insecure_http: bool,
) -> Result<String> {
    let relay_url = relay_url.to_string();
    let device_selector = device_selector.to_string();
    let (tx, rx) = std::sync::mpsc::channel::<Result<String>>();

    std::thread::Builder::new()
        .name("bifrost-relay-admin-bridge".to_string())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = tx.send(Err(BifrostError::Config(format!(
                        "failed building relay admin bridge runtime: {e}"
                    ))));
                    return;
                }
            };
            rt.block_on(async move {
                let session = match super::remote::RelayAdminSession::connect(
                    &relay_url,
                    &device_selector,
                    allow_insecure_http,
                )
                .await
                {
                    Ok(s) => Arc::new(s),
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                };
                run_bridge_loop(session, tx).await;
            });
        })
        .map_err(|e| BifrostError::Config(format!("failed spawning relay admin bridge: {e}")))?;

    rx.recv().map_err(|_| {
        BifrostError::Config("relay admin bridge terminated before reporting readiness".to_string())
    })?
}

#[cfg(test)]
pub(crate) fn start_mock_relay_admin_bridge(
    transport: Arc<dyn RelayAdminTransport>,
) -> Result<String> {
    let (tx, rx) = std::sync::mpsc::channel::<Result<String>>();
    std::thread::Builder::new()
        .name("bifrost-relay-admin-bridge-test".to_string())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("build test runtime");
            rt.block_on(run_bridge_loop(transport, tx));
        })
        .map_err(|e| BifrostError::Config(format!("failed spawning mock bridge: {e}")))?;
    rx.recv().map_err(|_| {
        BifrostError::Config("mock relay admin bridge exited prematurely".to_string())
    })?
}

async fn run_bridge_loop(
    transport: Arc<dyn RelayAdminTransport>,
    ready_tx: std::sync::mpsc::Sender<Result<String>>,
) {
    let listener = match TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => l,
        Err(e) => {
            let _ = ready_tx.send(Err(BifrostError::Network(format!(
                "failed binding local relay admin bridge: {e}"
            ))));
            return;
        }
    };
    let port = match listener.local_addr() {
        Ok(addr) => addr.port(),
        Err(e) => {
            let _ = ready_tx.send(Err(BifrostError::Network(format!(
                "failed reading bridge local_addr: {e}"
            ))));
            return;
        }
    };
    let _ = ready_tx.send(Ok(format!("http://127.0.0.1:{port}")));

    loop {
        let Ok((stream, _)) = listener.accept().await else {
            break;
        };
        let transport = Arc::clone(&transport);
        tokio::spawn(async move {
            handle_http_connection(stream, transport).await;
        });
    }
}

struct ParsedHttpRequest {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    is_websocket_upgrade: bool,
}

async fn read_http_request(
    stream: &mut TcpStream,
) -> std::result::Result<ParsedHttpRequest, String> {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let header_end;
    loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos;
            break;
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return Err("request headers exceed limit".to_string());
        }
        let n = stream
            .read(&mut chunk)
            .await
            .map_err(|e| format!("read request headers failed: {e}"))?;
        if n == 0 {
            return Err("unexpected EOF while reading headers".to_string());
        }
        buf.extend_from_slice(&chunk[..n]);
    }

    let head_str = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = head_str.split("\r\n");
    let request_line = lines.next().ok_or_else(|| "empty request".to_string())?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| "missing HTTP method".to_string())?
        .to_string();
    let path = parts
        .next()
        .ok_or_else(|| "missing HTTP path".to_string())?
        .to_string();

    let mut headers = Vec::new();
    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    let mut is_websocket_upgrade = false;

    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_string();
            let val = v.trim().to_string();
            if key.eq_ignore_ascii_case("content-length") {
                content_length = val.parse::<usize>().ok();
            } else if key.eq_ignore_ascii_case("transfer-encoding")
                && val.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            } else if key.eq_ignore_ascii_case("upgrade")
                && val.to_ascii_lowercase().contains("websocket")
            {
                is_websocket_upgrade = true;
            }
            headers.push((key, val));
        }
    }

    let mut rest = buf[header_end + 4..].to_vec();
    let body = if is_chunked {
        decode_chunked_body(stream, rest).await?
    } else if let Some(len) = content_length {
        if len > MAX_REQUEST_BODY_BYTES {
            return Err("request body exceeds 8 MiB limit".to_string());
        }
        while rest.len() < len {
            let n = stream
                .read(&mut chunk)
                .await
                .map_err(|e| format!("read request body failed: {e}"))?;
            if n == 0 {
                break;
            }
            rest.extend_from_slice(&chunk[..n]);
        }
        rest.truncate(len);
        rest
    } else {
        Vec::new()
    };

    Ok(ParsedHttpRequest {
        method,
        path,
        headers,
        body,
        is_websocket_upgrade,
    })
}

async fn decode_chunked_body(
    stream: &mut TcpStream,
    mut buf: Vec<u8>,
) -> std::result::Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut cursor = 0usize;

    loop {
        while buf[cursor..]
            .windows(2)
            .position(|w| w == b"\r\n")
            .is_none()
        {
            let n = stream
                .read(&mut tmp)
                .await
                .map_err(|e| format!("read chunk size failed: {e}"))?;
            if n == 0 {
                return Err("unexpected EOF in chunked body".to_string());
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        let rel = buf[cursor..].windows(2).position(|w| w == b"\r\n").unwrap();
        let size_line = String::from_utf8_lossy(&buf[cursor..cursor + rel]);
        let hex_size = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(hex_size, 16)
            .map_err(|e| format!("invalid chunk size '{hex_size}': {e}"))?;
        cursor += rel + 2;
        if chunk_len == 0 {
            break;
        }
        if out.len().saturating_add(chunk_len) > MAX_REQUEST_BODY_BYTES {
            return Err("chunked body exceeds 8 MiB limit".to_string());
        }
        while buf.len() < cursor + chunk_len + 2 {
            let n = stream
                .read(&mut tmp)
                .await
                .map_err(|e| format!("read chunk payload failed: {e}"))?;
            if n == 0 {
                return Err("unexpected EOF inside chunk payload".to_string());
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        out.extend_from_slice(&buf[cursor..cursor + chunk_len]);
        cursor += chunk_len + 2;
    }

    Ok(out)
}

fn status_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        504 => "Gateway Timeout",
        _ => "OK",
    }
}

async fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    headers: &[(String, String)],
    body: &[u8],
) {
    let reason = status_reason(status);
    let mut raw = format!("HTTP/1.1 {status} {reason}\r\n");
    let mut has_content_type = false;
    for (k, v) in headers {
        let lower = k.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "content-length" | "transfer-encoding" | "connection"
        ) {
            continue;
        }
        if lower == "content-type" {
            has_content_type = true;
        }
        raw.push_str(&format!("{k}: {v}\r\n"));
    }
    if !has_content_type {
        raw.push_str("Content-Type: application/json\r\n");
    }
    raw.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    ));
    let _ = stream.write_all(raw.as_bytes()).await;
    let _ = stream.write_all(body).await;
    let _ = stream.shutdown().await;
}

async fn handle_http_connection(mut stream: TcpStream, transport: Arc<dyn RelayAdminTransport>) {
    let parsed = match read_http_request(&mut stream).await {
        Ok(p) => p,
        Err(msg) => {
            let body = serde_json::json!({ "error": msg }).to_string();
            write_http_response(&mut stream, 400, &[], body.as_bytes()).await;
            return;
        }
    };

    if parsed.is_websocket_upgrade {
        let body = serde_json::json!({
            "error": "WebSocket streaming over Relay is not supported yet; use HTTP polling commands such as `devtools console list`, `devtools network list`, or `devtools wait`"
        })
        .to_string();
        write_http_response(&mut stream, 501, &[], body.as_bytes()).await;
        return;
    }

    let proxy_req = AdminHttpProxyRequest {
        method: parsed.method,
        path: parsed.path,
        headers: parsed.headers,
        body_base64: (!parsed.body.is_empty()).then(|| BASE64_STANDARD.encode(&parsed.body)),
        timeout_ms: None,
    };

    match transport.forward(proxy_req).await {
        Ok(proxy_resp) => {
            let body = BASE64_STANDARD
                .decode(proxy_resp.body_base64.as_bytes())
                .unwrap_or_default();
            write_http_response(&mut stream, proxy_resp.status, &proxy_resp.headers, &body).await;
        }
        Err(err) => {
            let body = serde_json::json!({ "error": err.to_string() }).to_string();
            write_http_response(&mut stream, 502, &[], body.as_bytes()).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    struct MockRelayTransport;

    impl RelayAdminTransport for MockRelayTransport {
        fn forward<'a>(
            &'a self,
            req: AdminHttpProxyRequest,
        ) -> Pin<Box<dyn Future<Output = Result<AdminHttpProxyResponse>> + Send + 'a>> {
            Box::pin(async move {
                if req.path == "/_bifrost/api/fail" {
                    return Err(BifrostError::Network("relay offline".to_string()));
                }
                let decoded_body = req
                    .body_base64
                    .as_deref()
                    .and_then(|b| BASE64_STANDARD.decode(b.as_bytes()).ok())
                    .and_then(|bytes| String::from_utf8(bytes).ok());
                let payload = serde_json::json!({
                    "method": req.method,
                    "path": req.path,
                    "body": decoded_body,
                    "has_custom_header": req.headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("x-test") && v == "42"),
                });
                let status = if req.path == "/_bifrost/api/missing" {
                    404
                } else {
                    200
                };
                Ok(AdminHttpProxyResponse {
                    status,
                    headers: vec![
                        ("Content-Type".to_string(), "application/json".to_string()),
                        ("Content-Length".to_string(), "9999".to_string()),
                        ("Connection".to_string(), "keep-alive".to_string()),
                        ("X-Bridged".to_string(), "yes".to_string()),
                    ],
                    body_base64: BASE64_STANDARD.encode(payload.to_string().as_bytes()),
                    truncated: false,
                })
            })
        }
    }

    #[test]
    fn loopback_bridge_proxies_get_post_chunked_errors_and_rejects_websocket() {
        let base_url = start_mock_relay_admin_bridge(Arc::new(MockRelayTransport)).unwrap();
        let agent = bifrost_core::direct_ureq_agent();

        // GET with query string & custom header
        let resp = agent
            .get(&format!("{base_url}/_bifrost/api/workers?kind=im"))
            .set("X-Test", "42")
            .call()
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.header("X-Bridged"), Some("yes"));
        let val: serde_json::Value = resp.into_json().unwrap();
        assert_eq!(val["method"], "GET");
        assert_eq!(val["path"], "/_bifrost/api/workers?kind=im");
        assert_eq!(val["has_custom_header"], true);

        // POST with JSON body
        let resp_post = agent
            .post(&format!("{base_url}/_bifrost/api/rules"))
            .send_json(serde_json::json!({"name": "r1"}))
            .unwrap();
        assert_eq!(resp_post.status(), 200);
        let val_post: serde_json::Value = resp_post.into_json().unwrap();
        assert_eq!(val_post["method"], "POST");
        assert!(val_post["body"].as_str().unwrap().contains("\"r1\""));

        // Non-2xx status passthrough (404)
        match agent
            .get(&format!("{base_url}/_bifrost/api/missing"))
            .call()
        {
            Err(bifrost_core::admin_http::Error::Status(404, _)) => {}
            other => panic!("expected 404 status, got {other:?}"),
        }

        // Relay transport failure -> 502
        match agent.get(&format!("{base_url}/_bifrost/api/fail")).call() {
            Err(bifrost_core::admin_http::Error::Status(502, _)) => {}
            other => panic!("expected 502 status, got {other:?}"),
        }

        // Raw TCP test for chunked body & WebSocket 501
        let addr = base_url.strip_prefix("http://").unwrap();
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        s.write_all(
            b"POST /_bifrost/api/chunked HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
        )
        .unwrap();
        let mut raw = String::new();
        s.read_to_string(&mut raw).unwrap();
        assert!(raw.starts_with("HTTP/1.1 200 OK"));
        assert!(raw.contains("\"body\":\"hello\""));

        let mut ws_sock = std::net::TcpStream::connect(addr).unwrap();
        ws_sock
            .write_all(
                b"GET /_bifrost/api/devtools/sessions/1/ws HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n",
            )
            .unwrap();
        let mut ws_raw = String::new();
        ws_sock.read_to_string(&mut ws_raw).unwrap();
        assert!(ws_raw.starts_with("HTTP/1.1 501 Not Implemented"));
        assert!(ws_raw.contains("WebSocket streaming over Relay"));
    }

    #[test]
    fn loopback_bridge_handles_edge_cases_errors_and_missing_relay_session() {
        for (code, expected) in [
            (200, "OK"),
            (201, "Created"),
            (204, "No Content"),
            (400, "Bad Request"),
            (401, "Unauthorized"),
            (403, "Forbidden"),
            (404, "Not Found"),
            (409, "Conflict"),
            (500, "Internal Server Error"),
            (501, "Not Implemented"),
            (502, "Bad Gateway"),
            (504, "Gateway Timeout"),
            (418, "OK"),
        ] {
            assert_eq!(status_reason(code), expected);
        }

        // start_relay_admin_bridge fails cleanly when paired device does not exist
        let err = start_relay_admin_bridge(
            "https://relay.invalid",
            "definitely-missing-relay-device-xyz",
            false,
        )
        .unwrap_err();
        assert!(!err.to_string().is_empty());

        let base_url = start_mock_relay_admin_bridge(Arc::new(MockRelayTransport)).unwrap();
        let addr = base_url.strip_prefix("http://").unwrap();

        // Immediate EOF -> 400
        {
            let s = std::net::TcpStream::connect(addr).unwrap();
            s.shutdown(std::net::Shutdown::Write).unwrap();
            let mut reader = s;
            let mut raw = String::new();
            let _ = reader.read_to_string(&mut raw);
            assert!(raw.starts_with("HTTP/1.1 400 Bad Request"));
        }

        // Oversized Content-Length -> 400
        {
            let mut s = std::net::TcpStream::connect(addr).unwrap();
            s.write_all(b"POST /_bifrost/api/big HTTP/1.1\r\nHost: localhost\r\nContent-Length: 99999999\r\n\r\n")
                .unwrap();
            let mut raw = String::new();
            s.read_to_string(&mut raw).unwrap();
            assert!(raw.starts_with("HTTP/1.1 400 Bad Request"));
        }

        // Split Content-Length body across writes
        {
            let mut s = std::net::TcpStream::connect(addr).unwrap();
            s.write_all(b"POST /_bifrost/api/split HTTP/1.1\r\nHost: localhost\r\nContent-Length: 5\r\n\r\nhe")
                .unwrap();
            s.flush().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
            s.write_all(b"llo").unwrap();
            let mut raw = String::new();
            s.read_to_string(&mut raw).unwrap();
            assert!(raw.starts_with("HTTP/1.1 200 OK"));
            assert!(raw.contains("\"body\":\"hello\""));
        }

        // Split chunked body across multiple TCP writes
        {
            let mut s = std::net::TcpStream::connect(addr).unwrap();
            s.write_all(b"POST /_bifrost/api/chunk-split HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n")
                .unwrap();
            s.flush().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
            s.write_all(b"5\r\nwo").unwrap();
            s.flush().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
            s.write_all(b"rld\r\n0\r\n\r\n").unwrap();
            let mut raw = String::new();
            s.read_to_string(&mut raw).unwrap();
            assert!(raw.starts_with("HTTP/1.1 200 OK"));
            assert!(raw.contains("\"body\":\"world\""));
        }

        // Invalid chunk size -> 400
        {
            let mut s = std::net::TcpStream::connect(addr).unwrap();
            s.write_all(b"POST /_bifrost/api/bad-chunk HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\nZZ\r\n")
                .unwrap();
            let mut raw = String::new();
            s.read_to_string(&mut raw).unwrap();
            assert!(raw.starts_with("HTTP/1.1 400 Bad Request"));
        }

        // EOF inside chunked size line -> 400
        {
            let mut s = std::net::TcpStream::connect(addr).unwrap();
            s.write_all(b"POST /_bifrost/api/eof-chunk HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n")
                .unwrap();
            s.shutdown(std::net::Shutdown::Write).unwrap();
            let mut raw = String::new();
            s.read_to_string(&mut raw).unwrap();
            assert!(raw.starts_with("HTTP/1.1 400 Bad Request"));
        }

        // EOF inside chunk payload -> 400
        {
            let mut s = std::net::TcpStream::connect(addr).unwrap();
            s.write_all(b"POST /_bifrost/api/eof-payload HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\na\r\nabc")
                .unwrap();
            s.shutdown(std::net::Shutdown::Write).unwrap();
            let mut raw = String::new();
            s.read_to_string(&mut raw).unwrap();
            assert!(raw.starts_with("HTTP/1.1 400 Bad Request"));
        }

        // Oversized chunk size -> 400
        {
            let mut s = std::net::TcpStream::connect(addr).unwrap();
            s.write_all(b"POST /_bifrost/api/huge-chunk HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n1000000\r\n")
                .unwrap();
            let mut raw = String::new();
            s.read_to_string(&mut raw).unwrap();
            assert!(raw.starts_with("HTTP/1.1 400 Bad Request"));
        }
    }
}
