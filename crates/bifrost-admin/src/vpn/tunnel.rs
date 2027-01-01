//! Dynamic configuration API for `[vpn.tunnel]` parameters.
//! Clients echo `expected` and supply only `changes` for optimistic concurrency.
use super::*;
use bifrost_storage::{ConfigManager, TunnelTuning};
use serde_json::{Map, Value};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    expected: Value,
    changes: Map<String, Value>,
}

pub(crate) async fn handle(req: Request<Incoming>, state: SharedAdminState) -> Response<BoxBody> {
    let Some(cm) = &state.config_manager else {
        return error_response(StatusCode::CONFLICT, "Missing configuration manager");
    };
    match *req.method() {
        Method::GET => json_response(&cm.vpn_tunnel().await),
        Method::PUT => match Limited::new(req.into_body(), 4096).collect().await {
            Ok(body) => apply(cm, &body.to_bytes()).await,
            Err(_) => error_response(StatusCode::BAD_REQUEST, "Invalid tunnel update"),
        },
        _ => method_not_allowed(),
    }
}

async fn apply(cm: &ConfigManager, body: &[u8]) -> Response<BoxBody> {
    let invalid = || error_response(StatusCode::BAD_REQUEST, "Invalid tunnel update");
    let conflict = || {
        error_response(
            StatusCode::CONFLICT,
            "Tunnel settings changed. Reload settings",
        )
    };
    let Ok(Change { expected, changes }) = serde_json::from_slice(body) else {
        return invalid();
    };
    let current = cm.vpn_tunnel().await;
    let mut merged = serde_json::json!(current);
    if expected != merged {
        return conflict();
    }
    if changes.is_empty() {
        return invalid();
    }
    merged
        .as_object_mut()
        .expect("Tunnel configuration object")
        .extend(changes);
    let Ok(tuning) = serde_json::from_value::<TunnelTuning>(merged) else {
        return invalid();
    };
    if let Err(message) = tuning.validate() {
        return error_response(StatusCode::BAD_REQUEST, message);
    }
    match cm.replace_vpn_tunnel(current, tuning).await {
        Ok(true) => json_response(&tuning),
        Ok(false) => conflict(),
        Err(_) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save tunnel settings",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn tunnel_tuning_updates_atomically_and_rejects_invalid_or_stale_writes() {
        let tmp = tempfile::tempdir().unwrap();
        let cm = ConfigManager::new(tmp.path().into()).unwrap();
        let old = cm.vpn_tunnel().await;
        let request = |expected: TunnelTuning, changes: Value| {
            serde_json::to_vec(&json!({
                "expected": expected,
                "changes": changes,
            }))
            .unwrap()
        };

        for data in [
            vec![],
            request(old, json!({})),
            request(old, json!({"unknown_key": 1})),
            request(old, json!({"udp_relay_idle_timeout_secs": 1})),
            request(
                old,
                json!({
                    "udp_relay_idle_timeout_secs": 200,
                    "udp_relay_loopback_idle_timeout_secs": 100
                }),
            ),
        ] {
            assert_eq!(apply(&cm, &data).await.status(), 400);
        }

        let update = request(
            old,
            json!({
                "udp_relay_socket_buffer_bytes": 4_194_304,
                "udp_flow_channel_capacity": 512,
                "udp_reply_queue_capacity": 2048,
                "prefer_ipv4_direct": false
            }),
        );
        assert_eq!(apply(&cm, &update).await.status(), 200);
        let after = cm.vpn_tunnel().await;
        assert_eq!(after.udp_relay_socket_buffer_bytes, 4_194_304);
        assert_eq!(after.udp_flow_channel_capacity, 512);
        assert_eq!(after.udp_reply_queue_capacity, 2048);
        assert!(!after.prefer_ipv4_direct);
        assert_eq!(cm.try_vpn_tunnel(), after);

        // Stale expected value must return 409 Conflict.
        assert_eq!(apply(&cm, &update).await.status(), 409);
    }

    #[tokio::test]
    async fn tunnel_handler_returns_conflict_without_config_manager() {
        let state = Arc::new(crate::state::AdminState::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let io = hyper_util::rt::TokioIo::new(stream);
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(
                    io,
                    hyper::service::service_fn(move |req| {
                        let st = Arc::clone(&state);
                        async move { Ok::<_, std::convert::Infallible>(handle(req, st).await) }
                    }),
                )
                .await;
        });
        let resp = tokio::task::spawn_blocking(move || {
            bifrost_core::direct_ureq_agent()
                .get(&format!("http://{addr}/_bifrost/api/config/vpn/tunnel"))
                .call()
        })
        .await
        .unwrap();
        assert!(matches!(
            resp,
            Err(bifrost_core::admin_http::Error::Status(409, _))
        ));
        // ureq 3 retains the connection until the response body is released.
        drop(resp);
        tokio::time::timeout(std::time::Duration::from_secs(5), server)
            .await
            .expect("tunnel test connection should close")
            .expect("tunnel test server");
    }
}
