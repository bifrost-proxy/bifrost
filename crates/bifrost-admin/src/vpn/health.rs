use super::*;
use std::time::Duration;
use tokio::time::timeout;

pub use bifrost_vpn_control::health::*;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    protocol: String,
}

pub(crate) async fn handle(req: Request<Incoming>, state: SharedAdminState) -> Response<BoxBody> {
    if req.method() != Method::POST {
        return method_not_allowed();
    }
    let invalid = || error_response(StatusCode::BAD_REQUEST, "Expected only a QUIC protocol");
    if req.uri().query().is_some() {
        return invalid();
    }
    let Ok(Ok(body)) = timeout(
        Duration::from_secs(2),
        Limited::new(req.into_body(), 256).collect(),
    )
    .await
    else {
        return invalid();
    };
    let Ok(Input { protocol }) = serde_json::from_slice(&body.to_bytes()) else {
        return invalid();
    };
    if !matches!(protocol.as_str(), "tuic" | "hysteria2") {
        return invalid();
    }
    match state.vpn_listeners.diagnose(&protocol).await {
        Ok((addr, report)) => json_response(&serde_json::json!({
            "protocol": protocol, "address": addr.ip(), "port": addr.port(),
            "scope": "loopback", "listening": true, "layers": report
        })),
        Err(StatusCode::TOO_MANY_REQUESTS) => error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "Wait before running another check",
        ),
        Err(status) => error_response(status, "Listener changed or check unavailable"),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use futures_util::future::BoxFuture;
    use serde_json::json;
    use std::sync::Arc;
    struct Local;
    impl Probe for Local {
        fn run(&self) -> BoxFuture<'_, Report> {
            Box::pin(async {
                tokio::time::sleep(Duration::from_millis(20)).await;
                Report {
                    client: Layer::Passed { elapsed_ms: 2 },
                    ..Default::default()
                }
            })
        }
    }
    pub(crate) fn check_api(
        url: &str,
        client: &bifrost_core::admin_http::Agent,
        state: SharedAdminState,
    ) {
        let url = format!("{url}/diagnose");
        let post = |body: serde_json::Value| client.post(&url).send_string(&body.to_string());
        assert!(matches!(
            client.get(&url).call(),
            Err(bifrost_core::admin_http::Error::Status(405, _))
        ));
        for bad in [
            json!({}),
            json!({"protocol":"other"}),
            json!({"protocol":"tuic","host":"127.0.0.1"}),
            json!({"protocol":"tuic","secret":"private"}),
            json!({"protocol":"x".repeat(256)}),
        ] {
            assert!(matches!(
                post(bad),
                Err(bifrost_core::admin_http::Error::Status(400, _))
            ));
        }
        assert!(matches!(
            client.post(&format!("{url}?port=42")).send_string("{}"),
            Err(bifrost_core::admin_http::Error::Status(400, _))
        ));
        let valid = json!({"protocol":"tuic"});
        assert!(matches!(
            post(valid.clone()),
            Err(bifrost_core::admin_http::Error::Status(409, _))
        ));
        let _live = state.vpn_listeners.register_with_probe(
            "tuic",
            "[::]:8446".parse().unwrap(),
            Some(Arc::new(Local)),
        );
        let response: serde_json::Value = post(valid.clone()).unwrap().into_json().unwrap();
        assert_eq!(
            response,
            json!({"protocol":"tuic","port":8446,"address":"::","scope":"loopback","listening":true,
            "layers":{"client":{"status":"passed","elapsed_ms":2},"auth":{"status":"unknown"},"quic_tls":{"status":"unknown"},"tcp":{"status":"unknown"},"udp":{"status":"unknown"}}})
        );
        assert!(matches!(
            post(valid),
            Err(bifrost_core::admin_http::Error::Status(429, _))
        ));
    }
}
