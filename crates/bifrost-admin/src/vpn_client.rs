//! Local-only bridge to the native VPN client. The CLI supplies the client
//! implementation so the admin server does not depend on its proxy transport.
use crate::handlers::{error_response, json_response, method_not_allowed, BoxBody};
use http_body_util::{BodyExt, Limited};
use hyper::{body::Bytes, Method, Request, Response, StatusCode};
use serde_json::Value;
use std::{future::Future, io, net::SocketAddr, pin::Pin, sync::OnceLock};

type Operation = Pin<Box<dyn Future<Output = io::Result<Value>> + Send>>;
type Handler = Box<dyn Fn(Value) -> Operation + Send + Sync>;
static CLIENT: OnceLock<Handler> = OnceLock::new();

pub fn register<F>(client: fn(Value) -> F)
where
    F: Future<Output = io::Result<Value>> + Send + 'static,
{
    CLIENT.get_or_init(|| Box::new(move |request| Box::pin(client(request))));
}

pub(crate) async fn handle<B>(req: Request<B>, peer: Option<SocketAddr>) -> Response<BoxBody>
where
    B: hyper::body::Body<Data = Bytes>,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    if req.method() != Method::POST {
        return method_not_allowed();
    }
    if !crate::router::is_local_admin(&req, peer) || !crate::policy::devices::local_request(&req) {
        return error_response(StatusCode::FORBIDDEN, "Local VPN client only");
    }
    let Some(client) = CLIENT.get() else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "VPN client unavailable");
    };
    // A base64 encoded 1 MiB profile and its JSON envelope.
    let Ok(body) = Limited::new(req.into_body(), 1_400_000).collect().await else {
        return error_response(StatusCode::PAYLOAD_TOO_LARGE, "Invalid VPN request size");
    };
    let Ok(input) = serde_json::from_slice(&body.to_bytes()) else {
        return error_response(StatusCode::BAD_REQUEST, "Invalid VPN request");
    };
    let mut response = match client(input).await {
        Ok(state) => json_response(&state),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            error_response(StatusCode::CONFLICT, "Profile already exists")
        }
        Err(_) => error_response(StatusCode::BAD_REQUEST, "VPN operation rejected"),
    };
    response.headers_mut().insert(
        hyper::header::CACHE_CONTROL,
        hyper::header::HeaderValue::from_static("no-store"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::Full;

    #[tokio::test]
    async fn local_only_with_bounded_json_and_redacted_failures() {
        register(|value| async move {
            match value.as_str() {
                Some("duplicate") => Err(io::ErrorKind::AlreadyExists.into()),
                Some("state") => Ok(serde_json::json!({"profiles":[]})),
                _ => Err(io::Error::other("private payload")),
            }
        });
        let local = Some("127.0.0.1:9900".parse().unwrap());
        let remote = Some("192.0.2.1:9900".parse().unwrap());
        let request = |data: Bytes| {
            Request::post("/_bifrost/api/vpn-client")
                .header("Host", "127.0.0.1:9900")
                .header("Content-Type", "application/json")
                .body(Full::new(data))
                .unwrap()
        };
        for (payload, code) in [
            (Bytes::from_static(br#""state""#), 200),
            (Bytes::from_static(br#""duplicate""#), 409),
            (Bytes::from_static(b"{}"), 400),
            (Bytes::from_static(b"malformed"), 400),
            (Bytes::from(vec![0; 1_400_001]), 413),
        ] {
            let response = handle(request(payload), local).await;
            assert_eq!(response.status(), code);
            if code == 200 {
                assert_eq!(response.headers()["cache-control"], "no-store");
            }
            let body = response.into_body().collect().await.unwrap().to_bytes();
            assert!(!String::from_utf8_lossy(&body).contains("private payload"));
        }
        let make = || request(Bytes::from_static(br#""state""#));
        for peer in [None, remote] {
            assert_eq!(handle(make(), peer).await.status(), 403);
        }
        for (key, value) in [
            ("host", "remote.example"),
            ("origin", "https://external.example"),
            ("content-type", "text/plain"),
        ] {
            let mut req = make();
            req.headers_mut().insert(key, value.parse().unwrap());
            assert_eq!(handle(req, local).await.status(), 403);
        }
        let mut req = make();
        *req.method_mut() = Method::GET;
        assert_eq!(handle(req, local).await.status(), 405);
    }
}
