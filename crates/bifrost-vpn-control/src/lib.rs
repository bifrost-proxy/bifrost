//! Server-side VPN listener control, loopback diagnostics, tuning validation, and QUIC telemetry.
//!
//! Separated from `bifrost-vpn` (the native WireGuard client crate, which depends on
//! `bifrost-proxy`) to keep the workspace dependency graph strictly acyclic:
//! `bifrost-vpn -> bifrost-proxy -> bifrost-vpn-control <- bifrost-admin`.

pub mod health;
pub mod quic_metrics;
pub mod tuning;

use bifrost_storage::{ListenerMode, VpnEnabled, VpnPorts};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};

pub use health::{Listeners, Listening};

pub const MANAGED_PROTOCOLS: [&str; 6] =
    ["https", "tuic", "hysteria2", "wireguard", "trojan", "ss"];

pub fn env_override_for(protocol: &str) -> bool {
    let upper = protocol.to_ascii_uppercase();
    std::env::var_os(format!("BIFROST_{upper}_LISTEN")).is_some()
}

pub fn deserialize_complete_vpn_ports<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<VpnPorts, D::Error> {
    use serde::{de::Error, Deserialize};
    let fields = std::collections::BTreeMap::<String, u16>::deserialize(input)?;
    if fields.len() != 6
        || VpnPorts::default()
            .entries()
            .iter()
            .any(|(name, _)| !fields.contains_key(&format!("{}_port", name.to_ascii_lowercase())))
    {
        return Err(Error::custom("Incomplete listener ports"));
    }
    VpnPorts::deserialize(serde::de::value::MapDeserializer::new(fields.into_iter()))
}

pub struct Control {
    mode: Arc<std::sync::RwLock<Option<ListenerMode>>>,
    enabled: Arc<std::sync::RwLock<VpnEnabled>>,
    pub tx: mpsc::Sender<ControlRequest>,
}

impl Control {
    pub fn new(enabled: VpnEnabled, tx: mpsc::Sender<ControlRequest>) -> (Self, ControlState) {
        let mode = Arc::new(std::sync::RwLock::new(enabled.effective_mode()));
        let enabled_lock = Arc::new(std::sync::RwLock::new(enabled));
        (
            Self {
                mode: Arc::clone(&mode),
                enabled: Arc::clone(&enabled_lock),
                tx,
            },
            ControlState {
                mode,
                enabled: enabled_lock,
            },
        )
    }

    pub fn current_mode(&self) -> Option<ListenerMode> {
        *self.mode.read().expect("vpn mode lock")
    }

    pub fn current_enabled(&self) -> VpnEnabled {
        *self.enabled.read().expect("vpn enabled lock")
    }
}

#[derive(Clone)]
pub struct ControlState {
    mode: Arc<std::sync::RwLock<Option<ListenerMode>>>,
    enabled: Arc<std::sync::RwLock<VpnEnabled>>,
}

impl ControlState {
    pub fn set_enabled(&self, enabled: VpnEnabled) {
        *self.enabled.write().expect("vpn enabled lock") = enabled;
        *self.mode.write().expect("vpn mode lock") = enabled.effective_mode();
    }
}

pub enum ControlRequest {
    RebindAll {
        expected: VpnPorts,
        ports: VpnPorts,
        reply: oneshot::Sender<Result<(), String>>,
    },
    UpdateSingle {
        protocol: String,
        enabled: Option<bool>,
        port: Option<u16>,
        reply: oneshot::Sender<Result<(), String>>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct PortsEnvelope {
        #[serde(deserialize_with = "deserialize_complete_vpn_ports")]
        ports: VpnPorts,
    }

    #[test]
    fn control_tracks_enabled_and_mode_and_validates_complete_ports() {
        let (tx, _rx) = mpsc::channel(1);
        let (control, state) = Control::new(VpnEnabled::default(), tx);
        assert_eq!(control.current_enabled(), VpnEnabled::default());
        assert_eq!(
            control.current_mode(),
            VpnEnabled::default().effective_mode()
        );

        state.set_enabled(VpnEnabled::all());
        assert_eq!(control.current_enabled(), VpnEnabled::all());
        assert_eq!(control.current_mode(), VpnEnabled::all().effective_mode());

        let valid = serde_json::json!({ "ports": VpnPorts::default() });
        let parsed: PortsEnvelope = serde_json::from_value(valid).unwrap();
        assert_eq!(parsed.ports, VpnPorts::default());

        let incomplete = serde_json::json!({ "ports": { "https_port": 8443 } });
        assert!(serde_json::from_value::<PortsEnvelope>(incomplete).is_err());

        assert!(!env_override_for("nonexistent_protocol_test_override"));
    }
}
