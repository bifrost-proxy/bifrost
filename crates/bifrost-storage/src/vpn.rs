mod quic;
pub use quic::{CongestionControl, QuicTuning, VpnQuic};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ListenerMode {
    Https,
    Vpn,
}

/// Public settings only. Presence in config.toml never enables a listener.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VpnConfig {
    pub bind: IpAddr,
    pub server_name: String,
    #[serde(flatten)]
    pub ports: VpnPorts,
    pub quic: VpnQuic,
}

impl Default for VpnConfig {
    fn default() -> Self {
        Self {
            bind: Ipv4Addr::UNSPECIFIED.into(),
            server_name: "bifrost.local".into(),
            ports: VpnPorts::default(),
            quic: VpnQuic::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VpnPorts {
    pub https_port: u16,
    pub ss_port: u16,
    pub trojan_port: u16,
    pub hysteria2_port: u16,
    pub tuic_port: u16,
    pub wireguard_port: u16,
}

impl Default for VpnPorts {
    fn default() -> Self {
        Self {
            https_port: 8443,
            ss_port: 8388,
            trojan_port: 8444,
            hysteria2_port: 8445,
            tuic_port: 8446,
            wireguard_port: 51820,
        }
    }
}

impl VpnPorts {
    pub fn entries(self) -> [(&'static str, u16); 6] {
        [
            ("HTTPS", self.https_port),
            ("SS", self.ss_port),
            ("TROJAN", self.trojan_port),
            ("HYSTERIA2", self.hysteria2_port),
            ("TUIC", self.tuic_port),
            ("WIREGUARD", self.wireguard_port),
        ]
    }

    pub fn validate(self) -> Result<(), &'static str> {
        // SS uses both transports. Other TCP and UDP ports may share a number.
        let tcp = [self.https_port, self.ss_port, self.trojan_port];
        let udp = [
            self.ss_port,
            self.hysteria2_port,
            self.tuic_port,
            self.wireguard_port,
        ];
        for ports in [tcp.as_slice(), udp.as_slice()] {
            if ports
                .iter()
                .enumerate()
                .any(|(i, p)| *p == 0 || ports[..i].contains(p))
            {
                return Err("Ports must be nonzero and distinct within each transport (Shadowsocks uses TCP and UDP)");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vpn_settings_roundtrip_and_validate_transports() {
        let mut config: VpnConfig = toml::from_str("https_port = 9443").unwrap();
        assert_eq!(config.ports.https_port, 9443);
        assert_eq!(config.ports.entries()[1], ("SS", 8388));
        assert_eq!(
            config,
            toml::from_str(&toml::to_string(&config).unwrap()).unwrap()
        );
        config.ports.tuic_port = 9443;
        config.ports.validate().unwrap();
        config.ports.ss_port = 9443;
        assert!(config.ports.validate().is_err());
        assert!(VpnPorts {
            tuic_port: 51820,
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(VpnPorts {
            https_port: 0,
            ..Default::default()
        }
        .validate()
        .is_err());
    }
}
