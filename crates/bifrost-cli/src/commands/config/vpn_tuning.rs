use bifrost_core::{BifrostError, Result};
use bifrost_storage::{CongestionControl, QuicTuning, TunnelTuning, VpnQuic};
use serde_json::{json, Map, Value};

use super::client::ConfigApiClient;
use super::keys::{parse_bool, parse_size};

const QUIC_PROTOCOLS: [&str; 4] = ["hysteria2", "tuic", "upstream_hysteria2", "upstream_tuic"];

const TUNNEL_FIELDS: [&str; 9] = [
    "udp_relay_socket_buffer_bytes",
    "udp_relay_idle_timeout_secs",
    "udp_relay_loopback_idle_timeout_secs",
    "udp_flow_channel_capacity",
    "udp_reply_queue_capacity",
    "udp_max_flows",
    "upstream_connect_timeout_secs",
    "wireguard_socket_buffer_bytes",
    "prefer_ipv4_direct",
];

const QUIC_FIELDS: [&str; 23] = [
    "congestion_control",
    "auto_cubic_max_rtt_ms",
    "bbr_initial_window_bytes",
    "send_window_bytes",
    "stream_receive_window_bytes",
    "receive_window_bytes",
    "initial_rtt_ms",
    "initial_mtu",
    "mtu_upper_bound",
    "max_udp_payload_size",
    "udp_socket_buffer_bytes",
    "packet_threshold",
    "time_threshold_permille",
    "persistent_congestion_threshold",
    "segmentation_offload",
    "max_idle_timeout_secs",
    "keep_alive_interval_secs",
    "hysteria_cc_rx_bps",
    "zero_rtt_handshake",
    "port_hopping",
    "hop_interval_secs",
    "pool_max_connections",
    "pool_streams_per_connection",
];

pub fn is_vpn_key(key: &str) -> bool {
    let normalized = key.trim().to_ascii_lowercase();
    normalized == "vpn" || normalized.starts_with("vpn.")
}

fn normalize_segment(segment: &str) -> String {
    segment.trim().to_ascii_lowercase().replace('-', "_")
}

fn parse_quic_protocol(segment: &str) -> Result<&'static str> {
    let normalized = normalize_segment(segment);
    QUIC_PROTOCOLS
        .iter()
        .copied()
        .find(|candidate| *candidate == normalized)
        .ok_or_else(|| {
            BifrostError::Config(format!(
                "Unknown VPN QUIC protocol: '{}'. Available protocols: {}",
                segment,
                QUIC_PROTOCOLS.join(", ")
            ))
        })
}

fn parse_tunnel_field(segment: &str) -> Result<&'static str> {
    let normalized = normalize_segment(segment);
    TUNNEL_FIELDS
        .iter()
        .copied()
        .find(|candidate| *candidate == normalized)
        .ok_or_else(|| {
            BifrostError::Config(format!(
                "Unknown VPN tunnel field: '{}'. Available fields: {}",
                segment,
                TUNNEL_FIELDS.join(", ")
            ))
        })
}

fn parse_quic_field(segment: &str) -> Result<&'static str> {
    let normalized = normalize_segment(segment);
    QUIC_FIELDS
        .iter()
        .copied()
        .find(|candidate| *candidate == normalized)
        .ok_or_else(|| {
            BifrostError::Config(format!(
                "Unknown VPN QUIC field: '{}'. Available fields: {}",
                segment,
                QUIC_FIELDS.join(", ")
            ))
        })
}

fn parse_u32_size(raw: &str, field: &str) -> Result<u32> {
    let bytes = parse_size(raw).map_err(|e| BifrostError::Config(format!("{field}: {e}")))?;
    u32::try_from(bytes)
        .map_err(|_| BifrostError::Config(format!("{field}: value exceeds u32 range")))
}

fn parse_tunnel_value(field: &str, raw: &str) -> Result<Value> {
    match field {
        "prefer_ipv4_direct" => Ok(Value::Bool(parse_bool(raw).map_err(BifrostError::Config)?)),
        "udp_relay_socket_buffer_bytes" | "wireguard_socket_buffer_bytes" => {
            Ok(Value::Number(parse_u32_size(raw, field)?.into()))
        }
        _ => {
            let parsed = raw
                .trim()
                .parse::<u32>()
                .map_err(|e| BifrostError::Config(format!("{field}: {e}")))?;
            Ok(Value::Number(parsed.into()))
        }
    }
}

fn parse_quic_value(field: &str, raw: &str) -> Result<Value> {
    match field {
        "congestion_control" => {
            let normalized = raw.trim().to_ascii_lowercase();
            let cc = match normalized.as_str() {
                "auto" => CongestionControl::Auto,
                "bbr" => CongestionControl::Bbr,
                "cubic" => CongestionControl::Cubic,
                "newreno" => CongestionControl::NewReno,
                _ => {
                    return Err(BifrostError::Config(format!(
                        "Invalid congestion_control: '{}'. Use auto, bbr, cubic, or newreno",
                        raw
                    )));
                }
            };
            serde_json::to_value(cc).map_err(|e| BifrostError::Config(e.to_string()))
        }
        "segmentation_offload" | "zero_rtt_handshake" => {
            Ok(Value::Bool(parse_bool(raw).map_err(BifrostError::Config)?))
        }
        "port_hopping" => {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("none")
                || trimmed.eq_ignore_ascii_case("null")
                || trimmed.eq_ignore_ascii_case("off")
            {
                Ok(Value::Null)
            } else {
                bifrost_storage::QuicTuning::parse_port_hopping(trimmed)
                    .map_err(|e| BifrostError::Config(format!("{field}: {e}")))?;
                Ok(Value::String(trimmed.to_string()))
            }
        }
        "pool_max_connections" => {
            let parsed = raw
                .trim()
                .parse::<u8>()
                .map_err(|e| BifrostError::Config(format!("{field}: {e}")))?;
            Ok(Value::Number(parsed.into()))
        }
        "pool_streams_per_connection" => {
            let parsed = raw
                .trim()
                .parse::<u16>()
                .map_err(|e| BifrostError::Config(format!("{field}: {e}")))?;
            Ok(Value::Number(parsed.into()))
        }
        "bbr_initial_window_bytes"
        | "send_window_bytes"
        | "stream_receive_window_bytes"
        | "receive_window_bytes"
        | "udp_socket_buffer_bytes" => Ok(Value::Number(parse_u32_size(raw, field)?.into())),
        "initial_mtu" | "mtu_upper_bound" | "max_udp_payload_size" => {
            let parsed = raw
                .trim()
                .parse::<u16>()
                .map_err(|e| BifrostError::Config(format!("{field}: {e}")))?;
            Ok(Value::Number(parsed.into()))
        }
        "hysteria_cc_rx_bps" => {
            let parsed = raw
                .trim()
                .parse::<u64>()
                .map_err(|e| BifrostError::Config(format!("{field}: {e}")))?;
            Ok(Value::Number(parsed.into()))
        }
        _ => {
            let parsed = raw
                .trim()
                .parse::<u32>()
                .map_err(|e| BifrostError::Config(format!("{field}: {e}")))?;
            Ok(Value::Number(parsed.into()))
        }
    }
}

fn select_quic_protocol(quic: &VpnQuic, protocol: &str) -> QuicTuning {
    match protocol {
        "hysteria2" => quic.hysteria2.clone(),
        "tuic" => quic.tuic.clone(),
        "upstream_hysteria2" => quic.upstream_hysteria2.clone(),
        "upstream_tuic" => quic.upstream_tuic.clone(),
        _ => unreachable!(),
    }
}

fn print_json(value: &Value) -> Result<()> {
    println!(
        "{}",
        serde_json::to_string_pretty(value).map_err(|e| BifrostError::Config(e.to_string()))?
    );
    Ok(())
}

fn print_tunnel_config(tunnel: &TunnelTuning) {
    println!("[vpn.tunnel]");
    println!(
        "  udp_relay_socket_buffer_bytes        = {}",
        tunnel.udp_relay_socket_buffer_bytes
    );
    println!(
        "  udp_relay_idle_timeout_secs          = {}",
        tunnel.udp_relay_idle_timeout_secs
    );
    println!(
        "  udp_relay_loopback_idle_timeout_secs = {}",
        tunnel.udp_relay_loopback_idle_timeout_secs
    );
    println!(
        "  udp_flow_channel_capacity            = {}",
        tunnel.udp_flow_channel_capacity
    );
    println!(
        "  udp_reply_queue_capacity             = {}",
        tunnel.udp_reply_queue_capacity
    );
    println!(
        "  udp_max_flows                        = {}",
        tunnel.udp_max_flows
    );
    println!(
        "  upstream_connect_timeout_secs        = {}",
        tunnel.upstream_connect_timeout_secs
    );
    println!(
        "  wireguard_socket_buffer_bytes        = {}",
        tunnel.wireguard_socket_buffer_bytes
    );
    println!(
        "  prefer_ipv4_direct                   = {}",
        tunnel.prefer_ipv4_direct
    );
}

fn print_quic_tuning(protocol: &str, tuning: &QuicTuning) {
    println!("[vpn.quic.{protocol}]");
    let obj = serde_json::to_value(tuning).unwrap_or(Value::Null);
    if let Some(map) = obj.as_object() {
        for field in QUIC_FIELDS {
            if let Some(v) = map.get(field) {
                println!("  {field:<32} = {v}");
            }
        }
    }
}

pub fn show_vpn_config(client: &ConfigApiClient, json_output: bool) -> Result<()> {
    let tunnel = client
        .get_vpn_tunnel_config()
        .map_err(BifrostError::Config)?;
    let quic = client.get_vpn_quic_config().map_err(BifrostError::Config)?;
    if json_output {
        return print_json(&json!({
            "tunnel": tunnel,
            "quic": quic,
        }));
    }
    print_tunnel_config(&tunnel);
    println!();
    for protocol in QUIC_PROTOCOLS {
        print_quic_tuning(protocol, &select_quic_protocol(&quic, protocol));
        println!();
    }
    Ok(())
}

pub fn get_vpn_config(client: &ConfigApiClient, key: &str, json_output: bool) -> Result<()> {
    let parts: Vec<&str> = key.trim().split('.').collect();
    match parts.as_slice() {
        [root] if root.eq_ignore_ascii_case("vpn") => show_vpn_config(client, json_output),
        [root, section] if root.eq_ignore_ascii_case("vpn") => {
            match normalize_segment(section).as_str() {
                "tunnel" => {
                    let tunnel = client
                        .get_vpn_tunnel_config()
                        .map_err(BifrostError::Config)?;
                    if json_output {
                        print_json(&json!(tunnel))
                    } else {
                        print_tunnel_config(&tunnel);
                        Ok(())
                    }
                }
                "quic" => {
                    let quic = client.get_vpn_quic_config().map_err(BifrostError::Config)?;
                    if json_output {
                        print_json(&json!(quic))
                    } else {
                        for protocol in QUIC_PROTOCOLS {
                            print_quic_tuning(protocol, &select_quic_protocol(&quic, protocol));
                            println!();
                        }
                        Ok(())
                    }
                }
                _ => Err(BifrostError::Config(format!(
                    "Unknown VPN config key: '{}'. Use vpn.tunnel.<field> or vpn.quic.<protocol>.<field>",
                    key
                ))),
            }
        }
        [root, section, sub] if root.eq_ignore_ascii_case("vpn") => {
            match normalize_segment(section).as_str() {
                "tunnel" => {
                    let field = parse_tunnel_field(sub)?;
                    let tunnel = client
                        .get_vpn_tunnel_config()
                        .map_err(BifrostError::Config)?;
                    let val = serde_json::to_value(tunnel)
                        .map_err(|e| BifrostError::Config(e.to_string()))?
                        .get(field)
                        .cloned()
                        .unwrap_or(Value::Null);
                    if json_output {
                        print_json(&json!({ "key": format!("vpn.tunnel.{field}"), "value": val }))
                    } else {
                        println!("vpn.tunnel.{field} = {val}");
                        Ok(())
                    }
                }
                "quic" => {
                    let protocol = parse_quic_protocol(sub)?;
                    let quic = client.get_vpn_quic_config().map_err(BifrostError::Config)?;
                    let tuning = select_quic_protocol(&quic, protocol);
                    if json_output {
                        print_json(&json!(tuning))
                    } else {
                        print_quic_tuning(protocol, &tuning);
                        Ok(())
                    }
                }
                _ => Err(BifrostError::Config(format!(
                    "Unknown VPN config key: '{}'. Use vpn.tunnel.<field> or vpn.quic.<protocol>.<field>",
                    key
                ))),
            }
        }
        [root, section, proto, field_seg]
            if root.eq_ignore_ascii_case("vpn") && normalize_segment(section) == "quic" =>
        {
            let protocol = parse_quic_protocol(proto)?;
            let field = parse_quic_field(field_seg)?;
            let quic = client.get_vpn_quic_config().map_err(BifrostError::Config)?;
            let tuning = select_quic_protocol(&quic, protocol);
            let val = serde_json::to_value(tuning)
                .map_err(|e| BifrostError::Config(e.to_string()))?
                .get(field)
                .cloned()
                .unwrap_or(Value::Null);
            if json_output {
                print_json(&json!({
                    "key": format!("vpn.quic.{protocol}.{field}"),
                    "value": val,
                }))
            } else {
                println!("vpn.quic.{protocol}.{field} = {val}");
                Ok(())
            }
        }
        _ => Err(BifrostError::Config(format!(
            "Unknown VPN config key: '{}'. Use vpn.tunnel.<field> or vpn.quic.<protocol>.<field>",
            key
        ))),
    }
}

pub fn set_vpn_config(client: &ConfigApiClient, key: &str, value: &str) -> Result<()> {
    let parts: Vec<&str> = key.trim().split('.').collect();
    match parts.as_slice() {
        [root, section, field_seg]
            if root.eq_ignore_ascii_case("vpn") && normalize_segment(section) == "tunnel" =>
        {
            let field = parse_tunnel_field(field_seg)?;
            let parsed_val = parse_tunnel_value(field, value)?;
            let current = client
                .get_vpn_tunnel_config()
                .map_err(BifrostError::Config)?;
            let expected = serde_json::to_value(current)
                .map_err(|e| BifrostError::Config(e.to_string()))?;
            let mut candidate = expected.clone();
            candidate
                .as_object_mut()
                .expect("tunnel config object")
                .insert(field.to_string(), parsed_val.clone());
            let next: TunnelTuning = serde_json::from_value(candidate)
                .map_err(|e| BifrostError::Config(e.to_string()))?;
            next.validate()
                .map_err(|msg| BifrostError::Config(msg.to_string()))?;
            let mut changes = Map::new();
            changes.insert(field.to_string(), parsed_val.clone());
            client
                .update_vpn_tunnel_config(&json!({
                    "expected": expected,
                    "changes": changes,
                }))
                .map_err(BifrostError::Config)?;
            if field == "wireguard_socket_buffer_bytes" {
                println!(
                    "✓ vpn.tunnel.{field} set to {parsed_val} (applies on WireGuard listener restart or rebind)"
                );
            } else {
                println!("✓ vpn.tunnel.{field} set to {parsed_val}");
            }
            Ok(())
        }
        [root, section, proto, field_seg]
            if root.eq_ignore_ascii_case("vpn") && normalize_segment(section) == "quic" =>
        {
            let protocol = parse_quic_protocol(proto)?;
            let field = parse_quic_field(field_seg)?;
            let parsed_val = parse_quic_value(field, value)?;
            let current = client.get_vpn_quic_config().map_err(BifrostError::Config)?;
            let selected = select_quic_protocol(&current, protocol);
            let expected = serde_json::to_value(selected)
                .map_err(|e| BifrostError::Config(e.to_string()))?;
            let mut candidate = expected.clone();
            candidate
                .as_object_mut()
                .expect("quic config object")
                .insert(field.to_string(), parsed_val.clone());
            let next: QuicTuning = serde_json::from_value(candidate)
                .map_err(|e| BifrostError::Config(e.to_string()))?;
            next.validate()
                .map_err(|msg| BifrostError::Config(msg.to_string()))?;
            let mut changes = Map::new();
            changes.insert(field.to_string(), parsed_val.clone());
            client
                .update_vpn_quic_config(&json!({
                    "protocol": protocol,
                    "expected": expected,
                    "changes": changes,
                }))
                .map_err(BifrostError::Config)?;
            if matches!(protocol, "hysteria2" | "tuic")
                && matches!(field, "max_udp_payload_size" | "udp_socket_buffer_bytes")
            {
                println!(
                    "✓ vpn.quic.{protocol}.{field} set to {parsed_val} (applies on inbound listener restart or rebind)"
                );
            } else {
                println!("✓ vpn.quic.{protocol}.{field} set to {parsed_val}");
            }
            Ok(())
        }
        _ => Err(BifrostError::Config(format!(
            "Invalid VPN config key for set: '{}'. Use vpn.tunnel.<field> or vpn.quic.<protocol>.<field>",
            key
        ))),
    }
}

pub fn reset_vpn_config(client: &ConfigApiClient, key: &str) -> Result<()> {
    let parts: Vec<&str> = key.trim().split('.').collect();
    match parts.as_slice() {
        [root, section]
            if root.eq_ignore_ascii_case("vpn") && normalize_segment(section) == "tunnel" =>
        {
            let current = client
                .get_vpn_tunnel_config()
                .map_err(BifrostError::Config)?;
            let expected = serde_json::to_value(current)
                .map_err(|e| BifrostError::Config(e.to_string()))?;
            let defaults = serde_json::to_value(TunnelTuning::default())
                .map_err(|e| BifrostError::Config(e.to_string()))?;
            client
                .update_vpn_tunnel_config(&json!({
                    "expected": expected,
                    "changes": defaults,
                }))
                .map_err(BifrostError::Config)?;
            println!("✓ vpn.tunnel reset to default values");
            Ok(())
        }
        [root, section, field_seg]
            if root.eq_ignore_ascii_case("vpn") && normalize_segment(section) == "tunnel" =>
        {
            let field = parse_tunnel_field(field_seg)?;
            let default_val = serde_json::to_value(TunnelTuning::default())
                .map_err(|e| BifrostError::Config(e.to_string()))?
                .get(field)
                .cloned()
                .unwrap_or(Value::Null);
            let current = client
                .get_vpn_tunnel_config()
                .map_err(BifrostError::Config)?;
            let expected = serde_json::to_value(current)
                .map_err(|e| BifrostError::Config(e.to_string()))?;
            let mut changes = Map::new();
            changes.insert(field.to_string(), default_val.clone());
            client
                .update_vpn_tunnel_config(&json!({
                    "expected": expected,
                    "changes": changes,
                }))
                .map_err(BifrostError::Config)?;
            println!("✓ vpn.tunnel.{field} reset to default ({default_val})");
            Ok(())
        }
        [root, section, proto]
            if root.eq_ignore_ascii_case("vpn") && normalize_segment(section) == "quic" =>
        {
            let protocol = parse_quic_protocol(proto)?;
            let current = client.get_vpn_quic_config().map_err(BifrostError::Config)?;
            let expected = serde_json::to_value(select_quic_protocol(&current, protocol))
                .map_err(|e| BifrostError::Config(e.to_string()))?;
            let defaults = serde_json::to_value(QuicTuning::default())
                .map_err(|e| BifrostError::Config(e.to_string()))?;
            client
                .update_vpn_quic_config(&json!({
                    "protocol": protocol,
                    "expected": expected,
                    "changes": defaults,
                }))
                .map_err(BifrostError::Config)?;
            println!("✓ vpn.quic.{protocol} reset to default values");
            Ok(())
        }
        [root, section, proto, field_seg]
            if root.eq_ignore_ascii_case("vpn") && normalize_segment(section) == "quic" =>
        {
            let protocol = parse_quic_protocol(proto)?;
            let field = parse_quic_field(field_seg)?;
            let default_val = serde_json::to_value(QuicTuning::default())
                .map_err(|e| BifrostError::Config(e.to_string()))?
                .get(field)
                .cloned()
                .unwrap_or(Value::Null);
            let current = client.get_vpn_quic_config().map_err(BifrostError::Config)?;
            let expected = serde_json::to_value(select_quic_protocol(&current, protocol))
                .map_err(|e| BifrostError::Config(e.to_string()))?;
            let mut changes = Map::new();
            changes.insert(field.to_string(), default_val.clone());
            client
                .update_vpn_quic_config(&json!({
                    "protocol": protocol,
                    "expected": expected,
                    "changes": changes,
                }))
                .map_err(BifrostError::Config)?;
            println!("✓ vpn.quic.{protocol}.{field} reset to default ({default_val})");
            Ok(())
        }
        _ => Err(BifrostError::Config(format!(
            "Invalid VPN config key for reset: '{}'. Use vpn.tunnel[.<field>] or vpn.quic.<protocol>[.<field>]",
            key
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    struct MockState {
        tunnel: TunnelTuning,
        quic: VpnQuic,
    }

    fn spawn_mock_vpn_config_server() -> (String, u16, Arc<Mutex<MockState>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(MockState {
            tunnel: TunnelTuning::default(),
            quic: VpnQuic::default(),
        }));
        let server_state = Arc::clone(&state);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut buf = vec![0u8; 16384];
                let Ok(n) = stream.read(&mut buf) else {
                    continue;
                };
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("");
                let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
                let mut st = server_state.lock().unwrap();
                let (status, payload) = match (method, path) {
                    ("GET", "/_bifrost/api/config/vpn/tunnel") => (200, json!(st.tunnel)),
                    ("GET", "/_bifrost/api/config/vpn/quic") => (200, json!(st.quic)),
                    ("PUT", "/_bifrost/api/config/vpn/tunnel") => {
                        let parsed: Value = serde_json::from_str(body).unwrap();
                        let mut merged = json!(st.tunnel);
                        merged
                            .as_object_mut()
                            .unwrap()
                            .extend(parsed["changes"].as_object().unwrap().clone());
                        st.tunnel = serde_json::from_value(merged).unwrap();
                        (200, json!(st.tunnel))
                    }
                    ("PUT", "/_bifrost/api/config/vpn/quic") => {
                        let parsed: Value = serde_json::from_str(body).unwrap();
                        let proto = parsed["protocol"].as_str().unwrap();
                        let target = match proto {
                            "hysteria2" => &mut st.quic.hysteria2,
                            "tuic" => &mut st.quic.tuic,
                            "upstream_hysteria2" => &mut st.quic.upstream_hysteria2,
                            "upstream_tuic" => &mut st.quic.upstream_tuic,
                            _ => unreachable!(),
                        };
                        let mut merged = json!(*target);
                        merged
                            .as_object_mut()
                            .unwrap()
                            .extend(parsed["changes"].as_object().unwrap().clone());
                        *target = serde_json::from_value(merged).unwrap();
                        (200, json!(st.quic))
                    }
                    _ => (404, json!({"error": "not found"})),
                };
                let body_str = payload.to_string();
                let resp = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_str}",
                    body_str.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        (addr.ip().to_string(), addr.port(), state)
    }

    #[test]
    fn vpn_key_and_value_parsers_handle_kebab_snake_and_errors() {
        assert!(is_vpn_key("vpn"));
        assert!(is_vpn_key("vpn.tunnel.udp-max-flows"));
        assert!(is_vpn_key("VPN.QUIC.hysteria2.max_idle_timeout_secs"));
        assert!(!is_vpn_key("tls.enabled"));

        assert_eq!(
            parse_quic_protocol("upstream-hysteria2").unwrap(),
            "upstream_hysteria2"
        );
        assert!(parse_quic_protocol("wireguard").is_err());

        assert_eq!(
            parse_tunnel_field("udp-relay-socket-buffer-bytes").unwrap(),
            "udp_relay_socket_buffer_bytes"
        );
        assert!(parse_tunnel_field("nope").is_err());

        assert_eq!(
            parse_quic_field("hysteria-cc-rx-bps").unwrap(),
            "hysteria_cc_rx_bps"
        );
        assert!(parse_quic_field("nope").is_err());

        assert_eq!(
            parse_tunnel_value("prefer_ipv4_direct", "false").unwrap(),
            json!(false)
        );
        assert_eq!(
            parse_tunnel_value("udp_relay_socket_buffer_bytes", "4MB").unwrap(),
            json!(4 * 1024 * 1024)
        );
        assert_eq!(
            parse_tunnel_value("udp_max_flows", "512").unwrap(),
            json!(512)
        );
        assert!(parse_tunnel_value("udp_max_flows", "abc").is_err());

        assert_eq!(
            parse_quic_value("congestion_control", "bbr").unwrap(),
            json!("bbr")
        );
        assert_eq!(
            parse_quic_value("congestion_control", "cubic").unwrap(),
            json!("cubic")
        );
        assert_eq!(
            parse_quic_value("congestion_control", "newreno").unwrap(),
            json!("newreno")
        );
        assert_eq!(
            parse_quic_value("congestion_control", "auto").unwrap(),
            json!("auto")
        );
        assert!(parse_quic_value("congestion_control", "reno").is_err());
        assert_eq!(
            parse_quic_value("segmentation_offload", "on").unwrap(),
            json!(true)
        );
        assert_eq!(
            parse_quic_value("zero_rtt_handshake", "false").unwrap(),
            json!(false)
        );
        assert_eq!(
            parse_quic_value("port_hopping", "20000-50000").unwrap(),
            json!("20000-50000")
        );
        assert_eq!(
            parse_quic_value("port_hopping", "none").unwrap(),
            Value::Null
        );
        assert!(parse_quic_value("port_hopping", "50000-20000").is_err());
        assert_eq!(
            parse_quic_value("hop_interval_secs", "45").unwrap(),
            json!(45)
        );
        assert_eq!(
            parse_quic_value("pool_max_connections", "4").unwrap(),
            json!(4)
        );
        assert_eq!(
            parse_quic_value("pool_streams_per_connection", "2").unwrap(),
            json!(2)
        );
        assert_eq!(
            parse_quic_value("bbr_initial_window_bytes", "128KB").unwrap(),
            json!(128 * 1024)
        );
        assert_eq!(
            parse_quic_value("initial_mtu", "1300").unwrap(),
            json!(1300)
        );
        assert_eq!(
            parse_quic_value("hysteria_cc_rx_bps", "12500000").unwrap(),
            json!(12_500_000)
        );
        assert_eq!(
            parse_quic_value("max_idle_timeout_secs", "120").unwrap(),
            json!(120)
        );
        assert!(parse_quic_value("initial_mtu", "not-a-num").is_err());
        assert!(parse_quic_value("hysteria_cc_rx_bps", "bad").is_err());
        assert!(parse_quic_value("max_idle_timeout_secs", "bad").is_err());
    }

    #[test]
    fn vpn_cli_show_get_set_reset_roundtrip_against_mock_server() {
        let (host, port, state) = spawn_mock_vpn_config_server();
        let client = ConfigApiClient::new(&host, port);

        show_vpn_config(&client, false).unwrap();
        show_vpn_config(&client, true).unwrap();

        get_vpn_config(&client, "vpn", false).unwrap();
        get_vpn_config(&client, "vpn.tunnel", false).unwrap();
        get_vpn_config(&client, "vpn.tunnel", true).unwrap();
        get_vpn_config(&client, "vpn.quic", false).unwrap();
        get_vpn_config(&client, "vpn.quic", true).unwrap();
        get_vpn_config(&client, "vpn.tunnel.udp-max-flows", false).unwrap();
        get_vpn_config(&client, "vpn.tunnel.udp_max_flows", true).unwrap();
        get_vpn_config(&client, "vpn.quic.hysteria2", false).unwrap();
        get_vpn_config(&client, "vpn.quic.hysteria2", true).unwrap();
        get_vpn_config(&client, "vpn.quic.tuic.max-idle-timeout-secs", false).unwrap();
        get_vpn_config(&client, "vpn.quic.upstream_tuic.packet_threshold", true).unwrap();

        assert!(get_vpn_config(&client, "vpn.unknown", false).is_err());
        assert!(get_vpn_config(&client, "vpn.unknown.x", false).is_err());
        assert!(get_vpn_config(&client, "vpn.a.b.c.d", false).is_err());

        set_vpn_config(&client, "vpn.tunnel.udp-relay-socket-buffer-bytes", "4MB").unwrap();
        set_vpn_config(&client, "vpn.tunnel.wireguard_socket_buffer_bytes", "8MB").unwrap();
        set_vpn_config(&client, "vpn.tunnel.prefer_ipv4_direct", "false").unwrap();
        {
            let st = state.lock().unwrap();
            assert_eq!(st.tunnel.udp_relay_socket_buffer_bytes, 4 * 1024 * 1024);
            assert_eq!(st.tunnel.wireguard_socket_buffer_bytes, 8 * 1024 * 1024);
            assert!(!st.tunnel.prefer_ipv4_direct);
        }

        // Validation rejects out-of-range values before sending PUT.
        assert!(set_vpn_config(&client, "vpn.tunnel.upstream_connect_timeout_secs", "1").is_err());
        assert!(set_vpn_config(&client, "vpn.tunnel", "1").is_err());

        set_vpn_config(&client, "vpn.quic.hysteria2.max-idle-timeout-secs", "120").unwrap();
        set_vpn_config(&client, "vpn.quic.hysteria2.udp_socket_buffer_bytes", "8MB").unwrap();
        set_vpn_config(
            &client,
            "vpn.quic.upstream-hysteria2.hysteria_cc_rx_bps",
            "12500000",
        )
        .unwrap();
        {
            let st = state.lock().unwrap();
            assert_eq!(st.quic.hysteria2.max_idle_timeout_secs, 120);
            assert_eq!(st.quic.hysteria2.udp_socket_buffer_bytes, 8 * 1024 * 1024);
            assert_eq!(st.quic.upstream_hysteria2.hysteria_cc_rx_bps, 12_500_000);
        }
        assert!(set_vpn_config(&client, "vpn.quic.hysteria2.max_idle_timeout_secs", "5").is_err());

        reset_vpn_config(&client, "vpn.tunnel.prefer_ipv4_direct").unwrap();
        assert!(state.lock().unwrap().tunnel.prefer_ipv4_direct);
        reset_vpn_config(&client, "vpn.tunnel").unwrap();
        assert_eq!(state.lock().unwrap().tunnel, TunnelTuning::default());

        reset_vpn_config(&client, "vpn.quic.hysteria2.max_idle_timeout_secs").unwrap();
        assert_eq!(
            state.lock().unwrap().quic.hysteria2.max_idle_timeout_secs,
            QuicTuning::default().max_idle_timeout_secs
        );
        reset_vpn_config(&client, "vpn.quic.hysteria2").unwrap();
        assert_eq!(state.lock().unwrap().quic.hysteria2, QuicTuning::default());

        assert!(reset_vpn_config(&client, "vpn.bad").is_err());
        // Exercise top-level handle_config_command dispatch paths for VPN keys and section.
        use crate::cli::ConfigCommands;
        use crate::commands::config::handle_config_command;
        handle_config_command(
            Some(ConfigCommands::Show {
                json: true,
                section: Some("vpn".to_string()),
            }),
            &host,
            port,
        )
        .unwrap();
        handle_config_command(
            Some(ConfigCommands::Get {
                key: "vpn.tunnel.udp_max_flows".to_string(),
                json: false,
            }),
            &host,
            port,
        )
        .unwrap();
        handle_config_command(
            Some(ConfigCommands::Set {
                key: "vpn.tunnel.udp_max_flows".to_string(),
                value: "384".to_string(),
            }),
            &host,
            port,
        )
        .unwrap();
        assert_eq!(state.lock().unwrap().tunnel.udp_max_flows, 384);
        handle_config_command(
            Some(ConfigCommands::Reset {
                key: "vpn.tunnel.udp_max_flows".to_string(),
                yes: true,
            }),
            &host,
            port,
        )
        .unwrap();
        assert_eq!(
            state.lock().unwrap().tunnel.udp_max_flows,
            TunnelTuning::default().udp_max_flows
        );
    }
}
