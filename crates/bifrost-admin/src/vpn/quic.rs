//! The client echoes the current settings for one protocol and supplies only
//! the fields to change. This also works for environment-configured listeners.
use super::*;
use bifrost_storage::{ConfigManager, QuicTuning};
use serde_json::{Map, Value};

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Protocol {
    Hysteria2,
    Tuic,
    UpstreamHysteria2,
    UpstreamTuic,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    protocol: Protocol,
    expected: Value,
    changes: Map<String, Value>,
}

pub(crate) async fn handle(req: Request<Incoming>, state: SharedAdminState) -> Response<BoxBody> {
    let Some(cm) = &state.config_manager else {
        return error_response(StatusCode::CONFLICT, "Missing configuration manager");
    };
    match *req.method() {
        Method::GET => json_response(&cm.vpn_quic().await),
        Method::PUT => match Limited::new(req.into_body(), 4096).collect().await {
            Ok(body) => {
                let response = apply(cm, &body.to_bytes()).await;
                if response.status().is_success() {
                    state.quic_metrics.bump_config_version();
                }
                response
            }
            Err(_) => error_response(StatusCode::BAD_REQUEST, "Invalid QUIC update"),
        },
        _ => method_not_allowed(),
    }
}

async fn apply(cm: &ConfigManager, body: &[u8]) -> Response<BoxBody> {
    let invalid = || error_response(StatusCode::BAD_REQUEST, "Invalid QUIC update");
    let conflict = || {
        error_response(
            StatusCode::CONFLICT,
            "QUIC settings changed. Reload settings",
        )
    };
    let Ok(Change {
        protocol,
        expected,
        changes,
    }) = serde_json::from_slice(body)
    else {
        return invalid();
    };
    let current = cm.vpn_quic().await;
    let mut next = current.clone();
    let selected = match protocol {
        Protocol::Hysteria2 => &mut next.hysteria2,
        Protocol::Tuic => &mut next.tuic,
        Protocol::UpstreamHysteria2 => &mut next.upstream_hysteria2,
        Protocol::UpstreamTuic => &mut next.upstream_tuic,
    };
    let mut merged = serde_json::json!(&*selected);
    if expected != merged {
        return conflict();
    }
    if changes.is_empty() {
        return invalid();
    }
    merged
        .as_object_mut()
        .expect("QUIC configuration object")
        .extend(changes);
    let Ok(tuning) = serde_json::from_value::<QuicTuning>(merged) else {
        return invalid();
    };
    if let Err(message) = tuning.validate() {
        return error_response(StatusCode::BAD_REQUEST, message);
    }
    *selected = tuning;
    match cm.replace_vpn_quic(current, next.clone()).await {
        Ok(true) => json_response(&next),
        Ok(false) => conflict(),
        Err(_) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save QUIC settings",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn quic_tuning_updates_only_the_selected_protocol() {
        let tmp = tempfile::tempdir().unwrap();
        let cm = ConfigManager::new(tmp.path().into()).unwrap();
        let old = cm.vpn_quic().await;
        let request = |proto: &str, changes: Value| {
            serde_json::to_vec(&json!({
                "protocol":proto,"expected":old.tuic,"changes":changes
            }))
            .unwrap()
        };
        for data in [
            vec![],
            request("trojan", json!({"packet_threshold":4})),
            request("tuic", json!({})),
            request("tuic", json!({"typo": 1})),
            request("tuic", json!({"initial_rtt_ms":0})),
        ] {
            assert_eq!(apply(&cm, &data).await.status(), 400);
        }
        let update = request("tuic", json!({"packet_threshold":7}));
        assert_eq!(apply(&cm, &update).await.status(), 200);
        assert_eq!(apply(&cm, &update).await.status(), 409);
        let after = cm.vpn_quic().await;
        assert_eq!(after.hysteria2, old.hysteria2);
        assert_eq!(after.tuic.packet_threshold, 7);
        let other = request("hysteria2", json!({"segmentation_offload":true}));
        assert_eq!(apply(&cm, &other).await.status(), 200);
        assert!(cm.vpn_quic().await.hysteria2.segmentation_offload);
        let up_hy = request(
            "upstream_hysteria2",
            json!({
                "packet_threshold": 6,
                "max_udp_payload_size": 1360,
                "udp_socket_buffer_bytes": 2097152
            }),
        );
        assert_eq!(apply(&cm, &up_hy).await.status(), 200);
        let up_hy_after = cm.vpn_quic().await.upstream_hysteria2;
        assert_eq!(up_hy_after.packet_threshold, 6);
        assert_eq!(up_hy_after.max_udp_payload_size, 1360);
        assert_eq!(up_hy_after.udp_socket_buffer_bytes, 2_097_152);
        let up_tuic = request("upstream_tuic", json!({"packet_threshold": 9}));
        assert_eq!(apply(&cm, &up_tuic).await.status(), 200);
        assert_eq!(cm.vpn_quic().await.upstream_tuic.packet_threshold, 9);
        let hy_current = cm.vpn_quic().await.hysteria2;
        assert_eq!(
            apply(
                &cm,
                &serde_json::to_vec(&json!({
                    "protocol": "hysteria2",
                    "expected": hy_current,
                    "changes": {"max_udp_payload_size": 500}
                }))
                .unwrap()
            )
            .await
            .status(),
            400
        );
        assert_eq!(
            apply(
                &cm,
                &serde_json::to_vec(&json!({
                    "protocol": "hysteria2",
                    "expected": hy_current,
                    "changes": {"udp_socket_buffer_bytes": 1024}
                }))
                .unwrap()
            )
            .await
            .status(),
            400
        );
    }
}
