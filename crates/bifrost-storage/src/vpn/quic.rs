//! Transport policy for new connections to the two QUIC tunnel endpoints.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CongestionControl {
    Auto,
    Bbr,
    Cubic,
    NewReno,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct QuicTuning {
    pub congestion_control: CongestionControl,
    pub auto_cubic_max_rtt_ms: u32,
    pub bbr_initial_window_bytes: u32,
    pub send_window_bytes: u32,
    pub stream_receive_window_bytes: u32,
    pub receive_window_bytes: u32,
    pub initial_rtt_ms: u32,
    pub initial_mtu: u16,
    pub mtu_upper_bound: u16,
    pub max_udp_payload_size: u16,
    pub udp_socket_buffer_bytes: u32,
    pub packet_threshold: u32,
    pub time_threshold_permille: u32,
    pub persistent_congestion_threshold: u32,
    pub segmentation_offload: bool,
    pub max_idle_timeout_secs: u32,
    pub keep_alive_interval_secs: u32,
    pub hysteria_cc_rx_bps: u64,
    pub zero_rtt_handshake: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port_hopping: Option<String>,
    pub hop_interval_secs: u32,
    pub pool_max_connections: u8,
    pub pool_streams_per_connection: u16,
}

impl Default for QuicTuning {
    fn default() -> Self {
        Self {
            congestion_control: CongestionControl::Auto,
            auto_cubic_max_rtt_ms: 5,
            bbr_initial_window_bytes: 262_144,
            send_window_bytes: 16_777_216,
            stream_receive_window_bytes: 4_194_304,
            receive_window_bytes: 16_777_216,
            initial_rtt_ms: 100,
            initial_mtu: 1350,
            mtu_upper_bound: 1452,
            max_udp_payload_size: 1452,
            udp_socket_buffer_bytes: 4_194_304,
            packet_threshold: 8,
            time_threshold_permille: 1250,
            persistent_congestion_threshold: 3,
            segmentation_offload: cfg!(target_os = "linux"),
            max_idle_timeout_secs: 90,
            keep_alive_interval_secs: 15,
            hysteria_cc_rx_bps: 0,
            zero_rtt_handshake: true,
            port_hopping: None,
            hop_interval_secs: 30,
            pool_max_connections: 4,
            pool_streams_per_connection: 2,
        }
    }
}

/// Parse a Hysteria2-compatible port-hopping specification such as
/// `"20000-50000"`, `"20000:50000"`, or `"8443,20000-20010,30000"`.
/// Returns sorted, merged inclusive `(start, end)` port ranges.
pub fn parse_port_hopping(spec: &str) -> Result<Vec<(u16, u16)>, &'static str> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("port_hopping must not be empty");
    }
    let mut ranges = Vec::new();
    for part in trimmed.split(',') {
        let token = part.trim();
        if token.is_empty() || ranges.len() >= 64 {
            return Err("port_hopping contains an empty or excessive number of segments");
        }
        let (start, end) =
            if let Some((a, b)) = token.split_once('-').or_else(|| token.split_once(':')) {
                let a = a
                    .trim()
                    .parse::<u16>()
                    .map_err(|_| "port_hopping range start must be 1..65535")?;
                let b = b
                    .trim()
                    .parse::<u16>()
                    .map_err(|_| "port_hopping range end must be 1..65535")?;
                (a, b)
            } else {
                let p = token
                    .parse::<u16>()
                    .map_err(|_| "port_hopping port must be 1..65535")?;
                (p, p)
            };
        if start == 0 || end == 0 || start > end {
            return Err("port_hopping range must satisfy 1 <= start <= end <= 65535");
        }
        ranges.push((start, end));
    }
    ranges.sort_unstable();
    let mut merged: Vec<(u16, u16)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        if let Some(last) = merged.last_mut() {
            if start <= last.1.saturating_add(1) {
                last.1 = last.1.max(end);
                continue;
            }
        }
        merged.push((start, end));
    }
    Ok(merged)
}

impl QuicTuning {
    /// Parse a Hysteria2-compatible port-hopping specification such as
    /// `"20000-50000"`, `"20000:50000"`, or `"8443,20000-20010,30000"`.
    pub fn parse_port_hopping(spec: &str) -> Result<Vec<(u16, u16)>, &'static str> {
        parse_port_hopping(spec)
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if !(1..=5000).contains(&self.auto_cubic_max_rtt_ms) {
            return Err("auto_cubic_max_rtt_ms must be 1..5000");
        }
        if !(12_000..=1_048_576).contains(&self.bbr_initial_window_bytes) {
            return Err("bbr_initial_window_bytes must be 12000..1048576");
        }
        if !(16_384..=67_108_864).contains(&self.send_window_bytes) {
            return Err("send_window_bytes must be 16384..67108864");
        }
        if !(65_536..=33_554_432).contains(&self.stream_receive_window_bytes) {
            return Err("stream_receive_window_bytes must be 65536..33554432");
        }
        if !(262_144..=134_217_728).contains(&self.receive_window_bytes)
            || self.receive_window_bytes < self.stream_receive_window_bytes
        {
            return Err(
                "receive_window_bytes must be 262144..134217728 and >= stream_receive_window_bytes",
            );
        }
        if !(1..=5000).contains(&self.initial_rtt_ms) {
            return Err("initial_rtt_ms must be 1..5000");
        }
        if !(1200..=1452).contains(&self.initial_mtu) {
            return Err("initial_mtu must be 1200..1452");
        }
        if !(1200..=1452).contains(&self.mtu_upper_bound) || self.mtu_upper_bound < self.initial_mtu
        {
            return Err("mtu_upper_bound must be 1200..1452 and >= initial_mtu");
        }
        if !(1200..=1472).contains(&self.max_udp_payload_size) {
            return Err("max_udp_payload_size must be 1200..1472");
        }
        if !(65_536..=67_108_864).contains(&self.udp_socket_buffer_bytes) {
            return Err("udp_socket_buffer_bytes must be 65536..67108864");
        }
        if !(3..=64).contains(&self.packet_threshold) {
            return Err("packet_threshold must be 3..64");
        }
        if !(1001..=4000).contains(&self.time_threshold_permille) {
            return Err("time_threshold_permille must be 1001..4000");
        }
        if !(1..=16).contains(&self.persistent_congestion_threshold) {
            return Err("persistent_congestion_threshold must be 1..16");
        }
        if !(10..=600).contains(&self.max_idle_timeout_secs) {
            return Err("max_idle_timeout_secs must be 10..600");
        }
        if self.keep_alive_interval_secs > 300
            || (self.keep_alive_interval_secs > 0
                && self.keep_alive_interval_secs >= self.max_idle_timeout_secs)
        {
            return Err("keep_alive_interval_secs must be 0 or 1..300 and < max_idle_timeout_secs");
        }
        if self.hysteria_cc_rx_bps > 0
            && !(125_000..=1_250_000_000).contains(&self.hysteria_cc_rx_bps)
        {
            return Err("hysteria_cc_rx_bps must be 0 or 125000..1250000000");
        }
        if let Some(spec) = &self.port_hopping {
            parse_port_hopping(spec)?;
        }
        if self.hop_interval_secs > 0 && !(5..=3600).contains(&self.hop_interval_secs) {
            return Err("hop_interval_secs must be 0 or 5..3600");
        }
        if !(1..=8).contains(&self.pool_max_connections) {
            return Err("pool_max_connections must be 1..8");
        }
        if !(1..=128).contains(&self.pool_streams_per_connection) {
            return Err("pool_streams_per_connection must be 1..128");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct VpnQuic {
    pub hysteria2: QuicTuning,
    pub tuic: QuicTuning,
    pub upstream_hysteria2: QuicTuning,
    pub upstream_tuic: QuicTuning,
}

impl VpnQuic {
    pub fn validate(&self) -> Result<(), &'static str> {
        self.hysteria2.validate()?;
        self.tuic.validate()?;
        self.upstream_hysteria2.validate()?;
        self.upstream_tuic.validate()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quic_tuning_startup_defaults_respect_persisted_overrides() {
        let saved: VpnQuic = toml::from_str(
            "[tuic]\nbbr_initial_window_bytes=65536\npacket_threshold=16\ntime_threshold_permille=1500",
        )
        .unwrap();
        saved.validate().unwrap();
        for t in [
            &saved.hysteria2,
            &saved.upstream_tuic,
            &saved.upstream_hysteria2,
        ] {
            assert_eq!(t.bbr_initial_window_bytes, 262_144);
            assert_eq!(t.packet_threshold, 8);
            assert_eq!(t.time_threshold_permille, 1250);
            assert_eq!(t.segmentation_offload, cfg!(target_os = "linux"));
            assert!(t.zero_rtt_handshake);
            assert_eq!(t.port_hopping, None);
            assert_eq!(t.hop_interval_secs, 30);
            assert_eq!(t.pool_max_connections, 4);
            assert_eq!(t.pool_streams_per_connection, 2);
        }
        assert_eq!(saved.tuic.bbr_initial_window_bytes, 65_536);
        assert_eq!(saved.tuic.packet_threshold, 16);
        assert_eq!(saved.tuic.time_threshold_permille, 1500);
    }

    #[test]
    fn port_hopping_and_pool_validation_cover_valid_and_invalid_inputs() {
        assert_eq!(
            parse_port_hopping("20000-50000").unwrap(),
            vec![(20000, 50000)]
        );
        assert_eq!(
            parse_port_hopping("8443, 20000:20010, 20005-20020, 8444").unwrap(),
            vec![(8443, 8444), (20000, 20020)]
        );
        for bad in [
            "",
            "   ",
            "0",
            "0-100",
            "200-100",
            "65536",
            "abc",
            "20000-",
            "20000,,20001",
        ] {
            assert!(parse_port_hopping(bad).is_err(), "should reject {bad:?}");
        }

        let valid = QuicTuning {
            port_hopping: Some("20000-20010".into()),
            hop_interval_secs: 0,
            pool_max_connections: 1,
            pool_streams_per_connection: 1,
            zero_rtt_handshake: false,
            ..Default::default()
        };
        valid.validate().unwrap();
        let encoded = toml::to_string(&valid).unwrap();
        assert_eq!(toml::from_str::<QuicTuning>(&encoded).unwrap(), valid);

        for bad_hop in [1, 4, 3601] {
            let t = QuicTuning {
                hop_interval_secs: bad_hop,
                ..Default::default()
            };
            assert!(t.validate().unwrap_err().contains("hop_interval_secs"));
        }
        for bad_pool in [0, 9] {
            let t = QuicTuning {
                pool_max_connections: bad_pool,
                ..Default::default()
            };
            assert!(t.validate().unwrap_err().contains("pool_max_connections"));
        }
        for bad_spc in [0, 129] {
            let t = QuicTuning {
                pool_streams_per_connection: bad_spc,
                ..Default::default()
            };
            assert!(t
                .validate()
                .unwrap_err()
                .contains("pool_streams_per_connection"));
        }
        let bad_ports = QuicTuning {
            port_hopping: Some("50000-20000".into()),
            ..Default::default()
        };
        assert!(bad_ports.validate().unwrap_err().contains("port_hopping"));
    }

    #[test]
    fn quic_tuning_validates_partial_toml_and_limits() {
        let saved: crate::VpnConfig = toml::from_str(
            "tuic_port=1234
[quic.tuic]
congestion_control='cubic'
packet_threshold=5
max_idle_timeout_secs=120
keep_alive_interval_secs=20
hysteria_cc_rx_bps=12500000",
        )
        .unwrap();
        assert_eq!(saved.ports.tuic_port, 1234);
        assert_eq!(saved.quic.tuic.congestion_control, CongestionControl::Cubic);
        assert_eq!(saved.quic.tuic.packet_threshold, 5);
        assert_eq!(saved.quic.tuic.max_idle_timeout_secs, 120);
        assert_eq!(saved.quic.tuic.keep_alive_interval_secs, 20);
        assert_eq!(saved.quic.tuic.hysteria_cc_rx_bps, 12_500_000);
        assert_eq!(saved.quic.hysteria2, QuicTuning::default());
        assert_eq!(
            toml::from_str::<crate::VpnConfig>(&toml::to_string(&saved).unwrap()).unwrap(),
            saved
        );
        saved.quic.validate().unwrap();
        for field in [
            "auto_cubic_max_rtt_ms",
            "bbr_initial_window_bytes",
            "send_window_bytes",
            "stream_receive_window_bytes",
            "receive_window_bytes",
            "initial_rtt_ms",
            "udp_socket_buffer_bytes",
            "packet_threshold",
            "time_threshold_permille",
            "persistent_congestion_threshold",
            "max_idle_timeout_secs",
        ] {
            for value in [0, u32::MAX] {
                let t: QuicTuning = toml::from_str(&format!("{field}={value}")).unwrap();
                assert!(t.validate().unwrap_err().contains(field));
            }
        }
        for field in ["initial_mtu", "mtu_upper_bound", "max_udp_payload_size"] {
            for value in [500u16, 2000u16] {
                let t: QuicTuning = toml::from_str(&format!("{field}={value}")).unwrap();
                assert!(t.validate().unwrap_err().contains(field));
            }
        }
        let inverted_mtu = QuicTuning {
            initial_mtu: 1400,
            mtu_upper_bound: 1300,
            ..Default::default()
        };
        assert!(inverted_mtu
            .validate()
            .unwrap_err()
            .contains("mtu_upper_bound"));

        // keep_alive_interval_secs == 0 disables keepalive and is valid.
        let disabled_ka = QuicTuning {
            keep_alive_interval_secs: 0,
            ..Default::default()
        };
        disabled_ka.validate().unwrap();

        // keep_alive_interval_secs >= max_idle_timeout_secs is rejected.
        let bad_ka = QuicTuning {
            max_idle_timeout_secs: 30,
            keep_alive_interval_secs: 30,
            ..Default::default()
        };
        assert!(bad_ka
            .validate()
            .unwrap_err()
            .contains("keep_alive_interval_secs"));

        let bad_rx_low = QuicTuning {
            hysteria_cc_rx_bps: 1000,
            ..Default::default()
        };
        assert!(bad_rx_low
            .validate()
            .unwrap_err()
            .contains("hysteria_cc_rx_bps"));

        let bad_rx_high = QuicTuning {
            hysteria_cc_rx_bps: 2_000_000_000,
            ..Default::default()
        };
        assert!(bad_rx_high
            .validate()
            .unwrap_err()
            .contains("hysteria_cc_rx_bps"));

        assert!(toml::from_str::<QuicTuning>("packet_thresh=4").is_err());
        assert!(toml::from_str::<QuicTuning>("congestion_control='unknown'").is_err());
    }

    #[tokio::test]
    async fn quic_tuning_is_atomic_and_persistent() {
        let tmp = tempfile::tempdir().unwrap();
        let open = || crate::ConfigManager::new(tmp.path().to_owned()).unwrap();
        let cm = open();
        let initial = cm.vpn_quic().await;
        let mut next = initial.clone();
        next.tuic.packet_threshold = 7;
        next.hysteria2.max_idle_timeout_secs = 120;
        next.hysteria2.keep_alive_interval_secs = 20;
        next.hysteria2.hysteria_cc_rx_bps = 25_000_000;
        next.upstream_hysteria2.port_hopping = Some("20000-20010".into());
        next.upstream_hysteria2.pool_max_connections = 3;
        assert!(cm
            .replace_vpn_quic(initial.clone(), next.clone())
            .await
            .unwrap());
        assert!(!cm.replace_vpn_quic(initial.clone(), initial).await.unwrap());
        let mut bad = next.clone();
        bad.hysteria2.initial_rtt_ms = 0;
        assert!(cm.replace_vpn_quic(next.clone(), bad).await.is_err());
        assert_eq!(cm.vpn_quic().await, next);
        assert_eq!(open().vpn_quic().await, next);
    }
}
