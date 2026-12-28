use super::*;
use bifrost_proxy::vpn_egress::Transport;
#[derive(Clone)]
pub struct Gateway {
    pub protocol: Transport,
    pub host: String,
    pub tag: String,
    pub(super) port: u16,
    pub(super) name: String,
    pub(super) password: String,
    pub(super) ca: Option<String>,
}
impl Gateway {
    pub fn extract(out: &[serde_json::Value]) -> Option<Self> {
        let mut gateways = out.iter().filter(|v| v["type"] != "direct");
        let g = gateways.next()?;
        let tls = &g["tls"];
        if !g.as_object()?.keys().all(|k| {
            "type tag server server_port connect_timeout tls password method uuid udp_relay_mode"
                .split_whitespace()
                .any(|v| v == k)
        }) {
            return None;
        }
        if !tls.is_null()
            && !tls.as_object()?.keys().all(|k| {
                "enabled insecure server_name alpn certificate"
                    .split_whitespace()
                    .any(|v| v == k)
            })
        {
            return None;
        }
        let host = g["server"].as_str()?;
        let tag = g["tag"].as_str().unwrap_or("gateway");
        if gateways.next().is_some()
            || !profile::valid_host(host)
            || tag.is_empty()
            || ["obfs", "server_ports", "detour", "hop_interval"]
                .iter()
                .any(|key| g.get(*key).is_some())
            || [
                "certificate_path",
                "certificate_public_key_sha256",
                "ech",
                "reality",
                "client_certificate",
                "client_key",
            ]
            .iter()
            .any(|key| tls.get(*key).is_some())
            || (g["type"] != "shadowsocks" && tls["enabled"] != true)
            || tls["insecure"] == true
        {
            return None;
        }
        let protocol = match g["type"].as_str()? {
            "hysteria2" => Transport::Hysteria2,
            "tuic" => Transport::Tuic {
                uuid: g["uuid"].as_str()?.parse().ok()?,
                reliable: match g["udp_relay_mode"].as_str() {
                    Some("quic") => true,
                    None | Some("native") => false,
                    _ => return None,
                },
            },
            "trojan" if g.get("transport").is_none() => Transport::Trojan,
            "shadowsocks" if g.get("plugin").is_none() => Transport::Shadowsocks {
                method: g["method"].as_str()?.into(),
            },
            _ => return None,
        };
        let name = tls["server_name"].as_str().unwrap_or(host);
        let password = g["password"].as_str()?;
        let port = u16::try_from(g["server_port"].as_u64()?).ok()?;
        let ca = match &tls["certificate"] {
            serde_json::Value::Null => None,
            serde_json::Value::String(s) => Some(s.clone()),
            serde_json::Value::Array(a) => Some(
                a.iter()
                    .map(|v| v.as_str())
                    .collect::<Option<Vec<_>>>()?
                    .join("\n"),
            ),
            _ => return None,
        };
        if port == 0 || name.is_empty() || password.is_empty() {
            return None;
        }
        Some(Self {
            protocol,
            host: host.to_owned(),
            tag: tag.to_owned(),
            port,
            name: name.into(),
            password: password.into(),
            ca,
        })
    }
}
