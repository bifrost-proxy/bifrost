use super::*;
mod datagram;
mod ech;
mod framing;
use bifrost_proxy::vpn_egress::HysteriaOptions;
use bifrost_proxy::vpn_egress::{CongestionControl, Transport};
#[derive(Clone)]
pub struct Gateway {
    pub protocol: Transport,
    pub host: String,
    pub tag: String,
    pub(super) port: u16,
    pub(super) name: String,
    pub(super) password: String,
    pub(super) ca: Option<String>,
    pub(super) ech: ech::Source,
    pub(super) pins: Vec<[u8; 32]>,
    pub(super) websocket: Option<String>,
    pub(super) hy: Option<HysteriaOptions>,
    pub(super) early: bool,
    pub(super) mux: bool,
    pub(super) http_obfs: Option<String>,
}
impl Gateway {
    pub fn extract(out: &[serde_json::Value]) -> Option<Self> {
        let mut gateways = out.iter().filter(|v| v["type"] != "direct");
        let g = gateways.next()?;
        let tls = &g["tls"];
        if !g.as_object()?.keys().all(|k| {
            "type tag server server_port connect_timeout transport tls password method uuid udp_relay_mode congestion_control obfs server_ports hop_interval zero_rtt_handshake plugin plugin_opts multiplex"
                .split_whitespace()
                .any(|v| v == k)
        }) {
            return None;
        }
        if !tls.is_null()
            && !tls.as_object()?.keys().all(|k| {
                "enabled insecure server_name ech alpn certificate certificate_public_key_sha256"
                    .split_whitespace()
                    .any(|v| v == k)
            })
        {
            return None;
        }
        let host = g["server"].as_str()?;
        let tag = g["tag"].as_str().unwrap_or("gateway");
        if (g.get("congestion_control").is_some() && g["type"] != "tuic")
            || gateways.next().is_some()
            || !profile::valid_host(host)
            || tag.is_empty()
            || (g["type"] != "tuic" && g.get("zero_rtt_handshake").is_some())
            || [
                "certificate_path",
                "reality",
                "client_certificate",
                "client_key",
            ]
            .iter()
            .any(|key| tls.get(*key).is_some())
            || (g["type"] != "shadowsocks" && tls["enabled"] != true)
            || tls.get("insecure").is_some_and(|v| v != false)
            || (g["type"] == "shadowsocks" && !tls.is_null())
            || (g["type"] != "trojan" && g.get("transport").is_some())
        {
            return None;
        }
        let protocol = match g["type"].as_str()? {
            "hysteria2" => Transport::Hysteria2,
            "tuic" => Transport::Tuic {
                congestion: match g.get("congestion_control") {
                    None => None,
                    Some(v) => Some(match v.as_str()? {
                        "bbr" => CongestionControl::Bbr,
                        "cubic" => CongestionControl::Cubic,
                        "new_reno" => CongestionControl::NewReno,
                        _ => return None,
                    }),
                },
                uuid: g["uuid"].as_str()?.parse().ok()?,
                reliable: match g["udp_relay_mode"].as_str() {
                    Some("quic") => true,
                    None | Some("native") => false,
                    _ => return None,
                },
            },
            "trojan" => Transport::Trojan,
            "shadowsocks" => Transport::Shadowsocks {
                method: g["method"].as_str()?.into(),
            },
            _ => return None,
        };
        let name = tls["server_name"].as_str().unwrap_or(host);
        let password = g["password"].as_str()?;
        let (port, hy) = datagram::parse(g)?;
        let early = match g.get("zero_rtt_handshake") {
            None => false,
            Some(v) => v.as_bool()?,
        };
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
        let pins = match tls.get("certificate_public_key_sha256") {
            None => vec![],
            Some(value) => {
                use base64::{engine::general_purpose::STANDARD, Engine};
                let pins = if let Some(items) = value.as_array() {
                    items.as_slice()
                } else {
                    std::slice::from_ref(value)
                };
                if pins.is_empty() || pins.len() > 32 {
                    return None;
                }
                pins.iter()
                    .map(|v| STANDARD.decode(v.as_str()?).ok()?.try_into().ok())
                    .collect::<Option<Vec<_>>>()?
            }
        };
        let websocket = if let Some(ws) = g.get("transport") {
            if ws["type"] != "ws"
                || !ws
                    .as_object()?
                    .keys()
                    .all(|k| matches!(k.as_str(), "type" | "path" | "headers"))
            {
                return None;
            }
            let path = match ws.get("path") {
                None => "/",
                Some(v) => v.as_str()?,
            };
            let authority = if let Some(headers) = ws.get("headers") {
                let map = headers.as_object()?;
                let (k, v) = map.iter().next()?;
                if map.len() != 1 || !k.eq_ignore_ascii_case("host") {
                    return None;
                }
                v.as_str()?.to_string()
            } else if name.contains(':') {
                format!("[{name}]")
            } else {
                name.to_owned()
            };
            let host = authority.parse::<hyper::http::uri::Authority>().ok()?;
            if authority.contains('@')
                || !profile::valid_host(host.host().trim_matches(['[', ']']))
                || (host.as_str() != host.host() && host.port_u16().is_none())
                || path.len() > 2048
                || !path.starts_with('/')
                || path.contains('#')
                || path.parse::<hyper::http::uri::PathAndQuery>().is_err()
            {
                return None;
            }
            Some(format!("wss://{authority}{path}"))
        } else {
            None
        };
        Some(Self {
            ech: ech::Source::parse(tls, name)?,
            pins,
            websocket,
            mux: framing::multiplex(g)?,
            http_obfs: framing::obfs(g, host, port)?,
            hy,
            early,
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn accept_only_supported_tuic_congestion_controllers() {
        let mut cfg = json!({"type":"tuic","uuid":"00000000-0000-4000-8000-000000000001","server":"192.0.2.1","server_port":443,"password":"fixture","tls":{"enabled":true}});
        let parse = |value| Gateway::extract(&[value]);
        assert!(parse(cfg.clone()).is_some());
        for (name, expected) in [
            ("bbr", CongestionControl::Bbr),
            ("cubic", CongestionControl::Cubic),
            ("new_reno", CongestionControl::NewReno),
        ] {
            cfg["congestion_control"] = json!(name);
            assert!(
                matches!(parse(cfg.clone()).unwrap().protocol,Transport::Tuic{congestion:Some(cc),..} if cc==expected)
            );
        }
        for v in [json!("bad"), json!(false), json!(null)] {
            cfg["congestion_control"] = v;
            assert!(parse(cfg.clone()).is_none());
        }
        cfg["type"] = json!("hysteria2");
        cfg["congestion_control"] = json!("bbr");
        assert!(parse(cfg).is_none());
    }
}

#[cfg(test)]
#[test]
fn tls_pin_and_websocket_profile_boundaries() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use serde_json::json;
    let key = STANDARD.encode([1; 32]);
    let mut g = json!({"type":"trojan","server":"example.org","server_port":443,"password":"test","tls":{"enabled":true,"certificate_public_key_sha256":key},"transport":{"type":"ws","headers":{"Host":"proxy.test:444"},"path":"/abc?q=1"}});
    let parse = |v| Gateway::extract(&[v]);
    let client = parse(g.clone()).unwrap();
    assert_eq!(client.pins, vec![[1u8; 32]]);
    assert_eq!(client.websocket.unwrap(), "wss://proxy.test:444/abc?q=1");
    for bad in [
        json!([]),
        json!("invalid"),
        json!("YQ=="),
        json!([key, 123]),
    ] {
        let mut v = g.clone();
        v["tls"]["certificate_public_key_sha256"] = bad;
        assert!(parse(v).is_none());
    }
    g["tls"]["certificate_public_key_sha256"] = json!([key, key]);
    for bad in [
        json!({"type":"http"}),
        json!({"type":"ws","max_early_data":1}),
        json!({"type":"ws","headers":{"host":"me@test"}}),
        json!({"type":"ws","headers":{"X":"a"}}),
        json!({"type":"ws","path":"relative"}),
        json!({"type":"ws","path":"/a#fragment"}),
    ] {
        g["transport"] = bad;
        assert!(parse(g.clone()).is_none());
    }
    g["transport"] = json!({"type":"ws"});
    assert_eq!(
        parse(g.clone()).unwrap().websocket.unwrap(),
        "wss://example.org/"
    );
    g["type"] = json!("hysteria2");
    assert!(parse(g.clone()).is_none());
    g.as_object_mut().unwrap().remove("transport");
    assert_eq!(parse(g).unwrap().pins.len(), 2);
}
