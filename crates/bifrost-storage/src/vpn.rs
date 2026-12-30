mod quic;
mod tunnel;
pub use quic::{CongestionControl, QuicTuning, VpnQuic};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr};
pub use tunnel::TunnelTuning;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ListenerMode {
    Https,
    Vpn,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VpnEnabled {
    pub https: bool,
    pub ss: bool,
    pub trojan: bool,
    pub hysteria2: bool,
    pub tuic: bool,
    pub wireguard: bool,
}

impl VpnEnabled {
    pub fn all() -> Self {
        Self {
            https: true,
            ss: true,
            trojan: true,
            hysteria2: true,
            tuic: true,
            wireguard: true,
        }
    }

    pub fn https_only() -> Self {
        Self {
            https: true,
            ..Self::default()
        }
    }

    pub fn is_enabled(self, protocol: &str) -> bool {
        match protocol.to_ascii_lowercase().as_str() {
            "https" => self.https,
            "ss" => self.ss,
            "trojan" => self.trojan,
            "hysteria2" => self.hysteria2,
            "tuic" => self.tuic,
            "wireguard" => self.wireguard,
            _ => false,
        }
    }

    pub fn set_enabled(&mut self, protocol: &str, enabled: bool) -> bool {
        match protocol.to_ascii_lowercase().as_str() {
            "https" => self.https = enabled,
            "ss" => self.ss = enabled,
            "trojan" => self.trojan = enabled,
            "hysteria2" => self.hysteria2 = enabled,
            "tuic" => self.tuic = enabled,
            "wireguard" => self.wireguard = enabled,
            _ => return false,
        }
        true
    }

    pub fn any(self) -> bool {
        self.https || self.ss || self.trojan || self.hysteria2 || self.tuic || self.wireguard
    }

    pub fn effective_mode(self) -> Option<ListenerMode> {
        if self.ss || self.trojan || self.hysteria2 || self.tuic || self.wireguard {
            Some(ListenerMode::Vpn)
        } else if self.https {
            Some(ListenerMode::Https)
        } else {
            None
        }
    }

    pub fn merge(self, other: Self) -> Self {
        Self {
            https: self.https || other.https,
            ss: self.ss || other.ss,
            trojan: self.trojan || other.trojan,
            hysteria2: self.hysteria2 || other.hysteria2,
            tuic: self.tuic || other.tuic,
            wireguard: self.wireguard || other.wireguard,
        }
    }
}

/// Public settings only. Presence in config.toml never enables a listener.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VpnConfig {
    pub bind: IpAddr,
    pub server_name: String,
    #[serde(flatten)]
    pub ports: VpnPorts,
    #[serde(default)]
    pub enabled: VpnEnabled,
    pub quic: VpnQuic,
    pub tunnel: TunnelTuning,
}

impl Default for VpnConfig {
    fn default() -> Self {
        Self {
            bind: Ipv4Addr::UNSPECIFIED.into(),
            server_name: "bifrost.local".into(),
            ports: VpnPorts::default(),
            enabled: VpnEnabled::default(),
            quic: VpnQuic::default(),
            tunnel: TunnelTuning::default(),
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

    pub fn get(self, protocol: &str) -> Option<u16> {
        match protocol.to_ascii_lowercase().as_str() {
            "https" => Some(self.https_port),
            "ss" => Some(self.ss_port),
            "trojan" => Some(self.trojan_port),
            "hysteria2" => Some(self.hysteria2_port),
            "tuic" => Some(self.tuic_port),
            "wireguard" => Some(self.wireguard_port),
            _ => None,
        }
    }

    pub fn set(&mut self, protocol: &str, port: u16) -> bool {
        match protocol.to_ascii_lowercase().as_str() {
            "https" => self.https_port = port,
            "ss" => self.ss_port = port,
            "trojan" => self.trojan_port = port,
            "hysteria2" => self.hysteria2_port = port,
            "tuic" => self.tuic_port = port,
            "wireguard" => self.wireguard_port = port,
            _ => return false,
        }
        true
    }

    pub fn validate_selected(
        self,
        enabled: VpnEnabled,
        main_port: Option<u16>,
    ) -> Result<(), &'static str> {
        let mut tcp = Vec::with_capacity(4);
        let mut udp = Vec::with_capacity(5);
        if let Some(main) = main_port.filter(|p| *p != 0) {
            tcp.push(main);
            udp.push(main);
        }
        for (name, port) in self.entries() {
            if !enabled.is_enabled(name) {
                continue;
            }
            if port == 0 {
                return Err("Ports must be nonzero and distinct within each transport (Shadowsocks uses TCP and UDP)");
            }
            let uses_tcp = matches!(name, "HTTPS" | "SS" | "TROJAN");
            let uses_udp = matches!(name, "SS" | "HYSTERIA2" | "TUIC" | "WIREGUARD");
            if (uses_tcp && tcp.contains(&port)) || (uses_udp && udp.contains(&port)) {
                return Err("Ports must be nonzero and distinct within each transport (Shadowsocks uses TCP and UDP)");
            }
            if uses_tcp {
                tcp.push(port);
            }
            if uses_udp {
                udp.push(port);
            }
        }
        Ok(())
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

    #[test]
    fn vpn_enabled_and_selected_validation_cover_all_protocols() {
        let mut enabled = VpnEnabled::default();
        assert!(!enabled.any());
        assert_eq!(enabled.effective_mode(), None);
        assert!(!enabled.set_enabled("unknown", true));
        assert!(!enabled.is_enabled("unknown"));

        assert!(enabled.set_enabled("https", true));
        assert!(enabled.any());
        assert_eq!(enabled.effective_mode(), Some(ListenerMode::Https));
        assert!(enabled.is_enabled("HTTPS"));

        let merged = enabled.merge(VpnEnabled {
            tuic: true,
            ..Default::default()
        });
        assert_eq!(merged.effective_mode(), Some(ListenerMode::Vpn));
        assert_eq!(
            VpnEnabled::https_only().effective_mode(),
            Some(ListenerMode::Https)
        );
        assert_eq!(VpnEnabled::all().effective_mode(), Some(ListenerMode::Vpn));

        let mut ports = VpnPorts::default();
        assert_eq!(ports.get("unknown"), None);
        assert!(!ports.set("unknown", 1234));
        assert!(ports.set("https", 9443));
        assert_eq!(ports.get("HTTPS"), Some(9443));
        assert!(ports.set("tuic", 9443));
        assert!(ports.validate_selected(merged, Some(9900)).is_ok());
        assert!(ports.validate_selected(merged, Some(9443)).is_err());

        let mut zero_ports = ports;
        assert!(zero_ports.set("tuic", 0));
        assert!(zero_ports.validate_selected(merged, Some(9900)).is_err());

        for name in ["ss", "trojan", "hysteria2", "wireguard"] {
            assert!(enabled.set_enabled(name, true));
            assert!(enabled.is_enabled(name));
            assert!(ports.set(name, 10000));
            assert_eq!(ports.get(name), Some(10000));
        }
    }
}
