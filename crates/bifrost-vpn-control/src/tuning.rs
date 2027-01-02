use bifrost_storage::{ConfigManager, QuicTuning, TunnelTuning, VpnQuic};
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TuningUpdateError {
    BadRequest(String),
    Conflict(String),
    Internal(String),
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum QuicProtocolTarget {
    Hysteria2,
    Tuic,
    UpstreamHysteria2,
    UpstreamTuic,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct QuicChange {
    protocol: QuicProtocolTarget,
    expected: Value,
    changes: Map<String, Value>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TunnelChange {
    expected: Value,
    changes: Map<String, Value>,
}

pub async fn apply_quic_update(
    cm: &ConfigManager,
    body: &[u8],
) -> Result<VpnQuic, TuningUpdateError> {
    let invalid = || TuningUpdateError::BadRequest("Invalid QUIC update".to_string());
    let conflict =
        || TuningUpdateError::Conflict("QUIC settings changed. Reload settings".to_string());
    let Ok(QuicChange {
        protocol,
        expected,
        changes,
    }) = serde_json::from_slice(body)
    else {
        return Err(invalid());
    };
    let current = cm.vpn_quic().await;
    let mut next = current.clone();
    let selected = match protocol {
        QuicProtocolTarget::Hysteria2 => &mut next.hysteria2,
        QuicProtocolTarget::Tuic => &mut next.tuic,
        QuicProtocolTarget::UpstreamHysteria2 => &mut next.upstream_hysteria2,
        QuicProtocolTarget::UpstreamTuic => &mut next.upstream_tuic,
    };
    let mut merged = serde_json::json!(&*selected);
    if expected != merged {
        return Err(conflict());
    }
    if changes.is_empty() {
        return Err(invalid());
    }
    merged
        .as_object_mut()
        .expect("QUIC configuration object")
        .extend(changes);
    let Ok(tuning) = serde_json::from_value::<QuicTuning>(merged) else {
        return Err(invalid());
    };
    if let Err(message) = tuning.validate() {
        return Err(TuningUpdateError::BadRequest(message.to_string()));
    }
    *selected = tuning;
    match cm.replace_vpn_quic(current, next.clone()).await {
        Ok(true) => Ok(next),
        Ok(false) => Err(conflict()),
        Err(_) => Err(TuningUpdateError::Internal(
            "Could not save QUIC settings".to_string(),
        )),
    }
}

pub async fn apply_tunnel_update(
    cm: &ConfigManager,
    body: &[u8],
) -> Result<TunnelTuning, TuningUpdateError> {
    let invalid = || TuningUpdateError::BadRequest("Invalid tunnel update".to_string());
    let conflict =
        || TuningUpdateError::Conflict("Tunnel settings changed. Reload settings".to_string());
    let Ok(TunnelChange { expected, changes }) = serde_json::from_slice(body) else {
        return Err(invalid());
    };
    let current = cm.vpn_tunnel().await;
    let mut merged = serde_json::json!(current);
    if expected != merged {
        return Err(conflict());
    }
    if changes.is_empty() {
        return Err(invalid());
    }
    merged
        .as_object_mut()
        .expect("Tunnel configuration object")
        .extend(changes);
    let Ok(tuning) = serde_json::from_value::<TunnelTuning>(merged) else {
        return Err(invalid());
    };
    if let Err(message) = tuning.validate() {
        return Err(TuningUpdateError::BadRequest(message.to_string()));
    }
    match cm.replace_vpn_tunnel(current, tuning).await {
        Ok(true) => Ok(tuning),
        Ok(false) => Err(conflict()),
        Err(_) => Err(TuningUpdateError::Internal(
            "Could not save tunnel settings".to_string(),
        )),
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
                "protocol": proto, "expected": old.tuic, "changes": changes
            }))
            .unwrap()
        };
        for data in [
            vec![],
            request("trojan", json!({"packet_threshold": 4})),
            request("tuic", json!({})),
            request("tuic", json!({"typo": 1})),
            request("tuic", json!({"initial_rtt_ms": 0})),
        ] {
            assert!(matches!(
                apply_quic_update(&cm, &data).await,
                Err(TuningUpdateError::BadRequest(_))
            ));
        }
        let update = request("tuic", json!({"packet_threshold": 7}));
        assert!(apply_quic_update(&cm, &update).await.is_ok());
        assert!(matches!(
            apply_quic_update(&cm, &update).await,
            Err(TuningUpdateError::Conflict(_))
        ));
        let after = cm.vpn_quic().await;
        assert_eq!(after.hysteria2, old.hysteria2);
        assert_eq!(after.tuic.packet_threshold, 7);

        for (proto, expected) in [
            ("hysteria2", &after.hysteria2),
            ("upstream_hysteria2", &after.upstream_hysteria2),
            ("upstream_tuic", &after.upstream_tuic),
        ] {
            let payload = serde_json::to_vec(&json!({
                "protocol": proto,
                "expected": expected,
                "changes": {"packet_threshold": 5}
            }))
            .unwrap();
            assert!(apply_quic_update(&cm, &payload).await.is_ok());
        }
        let updated = cm.vpn_quic().await;
        assert_eq!(updated.hysteria2.packet_threshold, 5);
        assert_eq!(updated.upstream_hysteria2.packet_threshold, 5);
        assert_eq!(updated.upstream_tuic.packet_threshold, 5);
    }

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
        ] {
            assert!(matches!(
                apply_tunnel_update(&cm, &data).await,
                Err(TuningUpdateError::BadRequest(_))
            ));
        }
        let update = request(
            old,
            json!({
                "udp_relay_socket_buffer_bytes": 4_194_304,
                "prefer_ipv4_direct": false
            }),
        );
        let after = apply_tunnel_update(&cm, &update).await.unwrap();
        assert_eq!(after.udp_relay_socket_buffer_bytes, 4_194_304);
        assert!(!after.prefer_ipv4_direct);
        assert!(matches!(
            apply_tunnel_update(&cm, &update).await,
            Err(TuningUpdateError::Conflict(_))
        ));
    }
}
