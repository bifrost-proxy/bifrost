//! Dynamically tunable runtime parameters for encrypted tunnels, UDP relays,
//! WireGuard listeners, and direct outbound dialing.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct TunnelTuning {
    pub udp_relay_socket_buffer_bytes: u32,
    pub udp_relay_idle_timeout_secs: u32,
    pub udp_relay_loopback_idle_timeout_secs: u32,
    pub udp_flow_channel_capacity: u32,
    pub udp_reply_queue_capacity: u32,
    pub udp_max_flows: u32,
    pub upstream_connect_timeout_secs: u32,
    pub wireguard_socket_buffer_bytes: u32,
    pub prefer_ipv4_direct: bool,
}

impl Default for TunnelTuning {
    fn default() -> Self {
        Self {
            udp_relay_socket_buffer_bytes: 2_097_152,
            udp_relay_idle_timeout_secs: 90,
            udp_relay_loopback_idle_timeout_secs: 300,
            udp_flow_channel_capacity: 256,
            udp_reply_queue_capacity: 1024,
            udp_max_flows: 256,
            upstream_connect_timeout_secs: 10,
            wireguard_socket_buffer_bytes: 4_194_304,
            prefer_ipv4_direct: true,
        }
    }
}

impl TunnelTuning {
    pub fn validate(self) -> Result<(), &'static str> {
        if !(65_536..=67_108_864).contains(&self.udp_relay_socket_buffer_bytes) {
            return Err("udp_relay_socket_buffer_bytes must be 65536..67108864");
        }
        if !(15..=3600).contains(&self.udp_relay_idle_timeout_secs) {
            return Err("udp_relay_idle_timeout_secs must be 15..3600");
        }
        if !(30..=3600).contains(&self.udp_relay_loopback_idle_timeout_secs)
            || self.udp_relay_loopback_idle_timeout_secs < self.udp_relay_idle_timeout_secs
        {
            return Err(
                "udp_relay_loopback_idle_timeout_secs must be 30..3600 and >= udp_relay_idle_timeout_secs",
            );
        }
        if !(32..=4096).contains(&self.udp_flow_channel_capacity) {
            return Err("udp_flow_channel_capacity must be 32..4096");
        }
        if !(64..=16_384).contains(&self.udp_reply_queue_capacity) {
            return Err("udp_reply_queue_capacity must be 64..16384");
        }
        if !(16..=2048).contains(&self.udp_max_flows) {
            return Err("udp_max_flows must be 16..2048");
        }
        if !(2..=120).contains(&self.upstream_connect_timeout_secs) {
            return Err("upstream_connect_timeout_secs must be 2..120");
        }
        if !(262_144..=67_108_864).contains(&self.wireguard_socket_buffer_bytes) {
            return Err("wireguard_socket_buffer_bytes must be 262144..67108864");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tunnel_tuning_validates_partial_toml_and_limits() {
        let saved: crate::VpnConfig = toml::from_str(
            "hysteria2_port=8445
[tunnel]
udp_relay_socket_buffer_bytes=4194304
udp_relay_loopback_idle_timeout_secs=600
prefer_ipv4_direct=false",
        )
        .unwrap();
        assert_eq!(saved.tunnel.udp_relay_socket_buffer_bytes, 4_194_304);
        assert_eq!(saved.tunnel.udp_relay_loopback_idle_timeout_secs, 600);
        assert!(!saved.tunnel.prefer_ipv4_direct);
        assert_eq!(
            saved.tunnel.udp_flow_channel_capacity,
            TunnelTuning::default().udp_flow_channel_capacity
        );
        saved.tunnel.validate().unwrap();
        assert_eq!(
            toml::from_str::<crate::VpnConfig>(&toml::to_string(&saved).unwrap()).unwrap(),
            saved
        );

        for field in [
            "udp_relay_socket_buffer_bytes",
            "udp_relay_idle_timeout_secs",
            "udp_relay_loopback_idle_timeout_secs",
            "udp_flow_channel_capacity",
            "udp_reply_queue_capacity",
            "udp_max_flows",
            "upstream_connect_timeout_secs",
            "wireguard_socket_buffer_bytes",
        ] {
            for value in [0u32, u32::MAX] {
                let t: TunnelTuning = toml::from_str(&format!("{field}={value}")).unwrap();
                assert!(t.validate().unwrap_err().contains(field), "{field}={value}");
            }
        }

        let inverted_idle = TunnelTuning {
            udp_relay_idle_timeout_secs: 200,
            udp_relay_loopback_idle_timeout_secs: 100,
            ..Default::default()
        };
        assert!(inverted_idle
            .validate()
            .unwrap_err()
            .contains("udp_relay_loopback_idle_timeout_secs"));

        assert!(toml::from_str::<TunnelTuning>("unknown_field=1").is_err());
    }

    #[tokio::test]
    async fn same_timestamp_and_length_edits_survive_poll_and_save() {
        let tmp = tempfile::tempdir().unwrap();
        let cm = crate::ConfigManager::new(tmp.path().to_owned()).unwrap();
        let initial = cm.vpn_tunnel().await;
        let next = TunnelTuning {
            udp_max_flows: 256,
            ..initial
        };
        assert!(cm.replace_vpn_tunnel(initial, next).await.unwrap());
        let path = tmp.path().join("config.toml");
        let raw = std::fs::read_to_string(&path).unwrap();
        let modified = path.metadata().unwrap().modified().unwrap();
        let edit = |value: &str| {
            let text = raw.replace("udp_max_flows = 256", &format!("udp_max_flows = {value}"));
            assert_ne!(raw, text);
            assert_eq!(raw.len(), text.len());
            std::fs::write(&path, text).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(modified)
                .unwrap();
            assert_eq!(path.metadata().unwrap().modified().unwrap(), modified);
        };
        for value in ["512", "bad"] {
            edit(value);
            // Poll the same bytes again, including the suppressed invalid edit.
            for _ in 0..2 {
                cm.expire_disk_tuning_poll_for_test();
                assert_eq!(cm.vpn_tunnel().await.udp_max_flows, 512);
            }
        }
        edit("768");
        cm.update_config(|c| c.server.timeout_secs = 45)
            .await
            .unwrap();
        assert_eq!(cm.try_vpn_tunnel().udp_max_flows, 768);
        let reopened = crate::ConfigManager::new(tmp.path().to_owned()).unwrap();
        assert_eq!(reopened.vpn_tunnel().await.udp_max_flows, 768);
    }

    #[tokio::test]
    async fn tunnel_tuning_is_atomic_persistent_and_hot_reloads_from_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let open = || crate::ConfigManager::new(tmp.path().to_owned()).unwrap();
        let cm = open();
        let initial = cm.vpn_tunnel().await;
        assert_eq!(cm.try_vpn_tunnel(), initial);

        let mut next = initial;
        next.udp_relay_socket_buffer_bytes = 4_194_304;
        next.udp_flow_channel_capacity = 512;
        next.prefer_ipv4_direct = false;
        assert!(cm.replace_vpn_tunnel(initial, next).await.unwrap());
        assert!(!cm.replace_vpn_tunnel(initial, initial).await.unwrap());
        assert_eq!(cm.vpn_tunnel().await, next);
        assert_eq!(cm.try_vpn_tunnel(), next);
        assert_eq!(open().vpn_tunnel().await, next);

        let mut bad = next;
        bad.upstream_connect_timeout_secs = 0;
        assert!(cm.replace_vpn_tunnel(next, bad).await.is_err());
        assert_eq!(cm.vpn_tunnel().await, next);

        // Simulate direct edit of config.toml on disk and verify hot reload.
        let path = tmp.path().join("config.toml");
        let raw = std::fs::read_to_string(&path).unwrap();
        let updated = raw
            .replace(
                "udp_flow_channel_capacity = 512",
                "udp_flow_channel_capacity = 1024",
            )
            .replace("max_idle_timeout_secs = 90", "max_idle_timeout_secs = 150");
        assert_ne!(raw, updated);
        std::fs::write(&path, updated).unwrap();

        assert!(cm.reload_vpn_tuning_from_disk().await);
        assert_eq!(cm.vpn_tunnel().await.udp_flow_channel_capacity, 1024);
        assert_eq!(cm.try_vpn_tunnel().udp_flow_channel_capacity, 1024);
        assert_eq!(cm.vpn_quic().await.hysteria2.max_idle_timeout_secs, 150);

        // Invalid disk edit must keep previous valid values intact.
        let raw2 = std::fs::read_to_string(&path).unwrap();
        let invalid = raw2.replace(
            "udp_flow_channel_capacity = 1024",
            "udp_flow_channel_capacity = 1",
        );
        std::fs::write(&path, invalid).unwrap();
        assert!(!cm.reload_vpn_tuning_from_disk().await);
        assert_eq!(cm.vpn_tunnel().await.udp_flow_channel_capacity, 1024);

        // Invalid [vpn.quic] edit keeps previous valid values.
        let invalid_quic = raw2.replace("max_idle_timeout_secs = 150", "max_idle_timeout_secs = 1");
        std::fs::write(&path, invalid_quic).unwrap();
        assert!(!cm.reload_vpn_tuning_from_disk().await);
        assert_eq!(cm.vpn_quic().await.hysteria2.max_idle_timeout_secs, 150);

        // Malformed TOML is ignored without clobbering valid runtime config.
        std::fs::write(&path, "[[invalid toml").unwrap();
        assert!(!cm.reload_vpn_tuning_from_disk().await);
        assert_eq!(cm.vpn_tunnel().await.udp_flow_channel_capacity, 1024);

        // Config without [vpn] section is a clean no-op.
        std::fs::write(
            &path,
            "[server]
timeout_secs = 30
",
        )
        .unwrap();
        assert!(!cm.reload_vpn_tuning_from_disk().await);

        // Poll-triggered reload via vpn_tunnel() picks up fresh valid edit.
        let poll_updated = raw2.replace(
            "udp_flow_channel_capacity = 1024",
            "udp_flow_channel_capacity = 768",
        );
        std::fs::write(&path, &poll_updated).unwrap();
        cm.expire_disk_tuning_poll_for_test();
        assert_eq!(cm.vpn_tunnel().await.udp_flow_channel_capacity, 768);

        // Unrelated config save must preserve valid disk-edited VPN tuning instead of overwriting it.
        let disk_edit = poll_updated
            .replace("udp_max_flows = 256", "udp_max_flows = 512")
            .replace(
                "keep_alive_interval_secs = 15",
                "keep_alive_interval_secs = 25",
            );
        std::fs::write(&path, disk_edit).unwrap();
        cm.update_config(|c| c.server.timeout_secs = 45)
            .await
            .unwrap();
        assert_eq!(cm.vpn_tunnel().await.udp_max_flows, 512);
        assert_eq!(cm.try_vpn_tunnel().udp_max_flows, 512);
        assert_eq!(cm.vpn_quic().await.hysteria2.keep_alive_interval_secs, 25);

        // Missing file returns false cleanly.
        std::fs::remove_file(&path).unwrap();
        assert!(!cm.reload_vpn_tuning_from_disk().await);
    }
}
