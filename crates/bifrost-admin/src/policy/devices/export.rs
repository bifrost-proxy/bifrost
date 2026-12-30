//! Apple sing-box local profile and systematic QRS frames. No external URL or QR service.
use super::*;
use flate2::{write::GzEncoder, Compression, Crc};

fn field(bytes: &mut Vec<u8>, s: &str) {
    let mut n = s.len();
    while n >= 128 {
        bytes.push(n as u8 | 128);
        n >>= 7;
    }
    bytes.push(n as u8);
    bytes.extend_from_slice(s.as_bytes());
}

fn encode(name: &str, config: &Value) -> Result<Vec<u8>, String> {
    let mut bytes = vec![];
    field(&mut bytes, name);
    bytes.extend([0; 4]);
    field(&mut bytes, &config.to_string());
    let mut writer = GzEncoder::new(vec![3, 1], Compression::best());
    writer
        .write_all(&bytes)
        .and_then(|_| writer.finish())
        .map_err(|_| "Profile compression failed".into())
}

fn frames(bytes: &[u8]) -> Vec<String> {
    const CHUNK: usize = 240;
    let mut data = Vec::new();
    for part in [
        br#"{"filename":"device.bpf","contentType":"application/octet-stream"}"#.as_slice(),
        bytes,
    ] {
        data.extend((part.len() as u32).to_be_bytes());
        data.extend(part);
    }
    let mut crc = Crc::new();
    crc.update(&data);
    let k = data.len().div_ceil(CHUNK) as u32;
    data.chunks(CHUNK)
        .enumerate()
        .map(|(index, chunk)| {
            let mut block = Vec::new();
            for n in [1, index as u32, k, data.len() as u32, crc.sum() ^ k] {
                block.extend(n.to_le_bytes());
            }
            block.extend(chunk);
            block.resize(20 + CHUNK, 0);
            STANDARD.encode(block)
        })
        .collect()
}

pub(super) fn is_unresolvable_sing_box_host(host: &str) -> bool {
    let normalized = host.trim().trim_end_matches('.').to_ascii_lowercase();
    normalized == "local"
        || normalized.ends_with(".local")
        || normalized == "invalid"
        || normalized.ends_with(".invalid")
        || normalized == "localhost"
        || normalized.ends_with(".localhost")
}

pub(super) fn private_routes(config: &mut Value, endpoint: &str) {
    config["dns"]["servers"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "type":"udp","tag":"private-dns","server":"10.77.0.1","server_port":53,"detour":endpoint
        }));
    config["dns"]["rules"].as_array_mut().unwrap().insert(0, json!({
        "domain_suffix":["bifrost.internal"],"action":"route","server":"private-dns","disable_cache":true
    }));
    let rules = config["route"]["rules"].as_array_mut().unwrap();
    rules.insert(
        0,
        json!({"domain_suffix":["bifrost.internal"],"action":"reject"}),
    );
    rules.insert(
        0,
        json!({"ip_cidr":["10.77.0.0/24"],"action":"route","outbound":endpoint}),
    );
    rules.insert(
        0,
        json!({"domain_suffix":["bifrost.internal"],"action":"resolve","server":"private-dns"}),
    );
}

pub(super) fn profile(
    id: &str,
    r: &Record,
    l: &Listener,
    host: &str,
    tuic: Option<&Listener>,
) -> Result<Value, String> {
    profile_inner(id, r, l, host, tuic, None, false)
}

/// A proxy-only profile uses the authenticated gateway for private
/// destinations. The server enforces the explicit canonical identity
/// binding and ACL; it does not grant the client an L3 receiving address.
pub(super) fn profile_bound_private(
    id: &str,
    r: &Record,
    l: &Listener,
    host: &str,
) -> Result<Value, String> {
    profile_inner(id, r, l, host, None, None, true)
}

/// A single sing-box TUN with independent internet and private-plane credentials.
/// The private endpoint has no default route and never replaces the rule feed.
type PrivateEndpoint<'a> = (
    &'a str,
    &'a Record,
    &'a Listener,
    Option<&'a managed::Network>,
);
pub(super) fn profile_with_private(
    id: &str,
    r: &Record,
    l: &Listener,
    host: &str,
    tuic: Option<&Listener>,
    private: Option<PrivateEndpoint<'_>>,
) -> Result<Value, String> {
    profile_inner(id, r, l, host, tuic, private, false)
}

fn profile_inner(
    id: &str,
    r: &Record,
    l: &Listener,
    host: &str,
    tuic: Option<&Listener>,
    private: Option<PrivateEndpoint<'_>>,
    proxy_private: bool,
) -> Result<Value, String> {
    if r.private_only || private.is_some_and(|(_, d, ..)| d.private_only) {
        return Err("Private-only scope cannot use general profile".into());
    }
    let host = host.trim();
    if !host_valid(host) && host.parse::<IpAddr>().is_err()
        || host
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_unspecified() || ip.is_multicast())
    {
        return Err("Invalid server host".into());
    }
    if is_unresolvable_sing_box_host(host) {
        return Err(
            "Server address cannot use .local, .invalid, or localhost; enter a reachable LAN/public IP or DNS hostname"
                .into(),
        );
    }
    let mut config: Value = serde_json::from_str(include_str!("sing-box.json")).unwrap();
    config["experimental"]["cache_file"]["cache_id"] =
        json!(format!("bifrost-{}-{id}", r.protocol));
    let mut out = json!({"tag":"gateway","server":host,"server_port":l.port,"password":r.secret,"type":r.protocol,"connect_timeout":"10s"});

    match &l.endpoint {
        Endpoint::Tls { name, ca } => {
            out["tls"] = json!({"enabled":true,"server_name":name,"certificate":ca});
            if r.protocol != "trojan" {
                out["tls"]["alpn"] = json!(["h3"]);
            }
            if r.protocol == "tuic" {
                out["uuid"] = json!(id);
                out["udp_relay_mode"] = json!("quic");
            }
        }
        Endpoint::Shadowsocks { method, identity } => {
            out["type"] = json!("shadowsocks");
            out["method"] = json!(method);
            out["password"] = json!(format!("{identity}:{}", r.secret));
        }
        Endpoint::Wireguard {
            public_key,
            private_network,
            ..
        } => {
            // The client loads remote sets before its WireGuard endpoint starts.
            let tuic = tuic.ok_or("TUIC listener unavailable")?;
            let Endpoint::Tls { name, ca } = &tuic.endpoint else {
                return Err("Missing TUIC identity".into());
            };
            config["http_clients"][0]["detour"] = json!("rules-only");
            out = json!({"type":"tuic","tag":"rules-only","server":host,"server_port":tuic.port,"uuid":id,
                "password":r.feed_secret.as_ref().ok_or("Missing TUIC credentials")?,
                "tls":{"enabled":true,"server_name":name,"certificate":ca,"alpn":["h3"]}});

            config["endpoints"] = json!([{"type":"wireguard","tag":"gateway","mtu":1280,"address":[format!("{}/32",r.address.ok_or("Missing address")?)],"private_key":r.secret,
                "peers":[{"address":host,"port":l.port,"public_key":public_key,"allowed_ips":["0.0.0.0/0"],"persistent_keepalive_interval":25}]}]);
            config["inbounds"][0]["mtu"] = json!(1280);
            config["dns"]["strategy"] = json!("ipv4_only");
            if *private_network {
                // A local-private rule would otherwise bypass the virtual network.
                private_routes(&mut config, "gateway");
            }
        }
        Endpoint::ReadOnly => return Err("Unsupported listener".into()),
    }
    if let Some((private_id, device, listener, network)) = private {
        if r.protocol == "wireguard" || device.protocol != "wireguard" || !device.enabled {
            return Err(
                "A mixed profile needs a proxy account and an enabled WireGuard account".into(),
            );
        }
        let Endpoint::Wireguard {
            public_key,
            private_network: true,
            ..
        } = &listener.endpoint
        else {
            return Err("Private network is not enabled".into());
        };
        let address = device.address.ok_or("Missing private address")?;
        config["experimental"]["cache_file"]["cache_id"] =
            json!(format!("bifrost-{}-{id}-private-{private_id}", r.protocol));
        config["endpoints"] = json!([{
            "type":"wireguard","tag":"private-network","system":false,"mtu":1280,
            "address":[format!("{address}/32")],"private_key":device.secret,
            "peers":[{"address":host,"port":listener.port,"public_key":public_key,
                "allowed_ips":["10.77.0.0/24"],"persistent_keepalive_interval":25}]
        }]);
        private_routes(&mut config, "private-network");
        if let Some(network) = network {
            network.routes(&mut config);
        }
    }
    if proxy_private {
        if !matches!(r.protocol.as_str(), "tuic" | "hysteria2" | "trojan" | "ss") {
            return Err("Unsupported private proxy account".into());
        }
        private_routes(&mut config, "gateway");
    }
    insert_server_direct_bypass(&mut config, host);
    config["outbounds"].as_array_mut().unwrap().push(out);
    attach_feeds(&mut config);
    let bytes = encode(&r.name, &config)?;
    Ok(json!({"config":config,"bpf":STANDARD.encode(&bytes),"frames":frames(&bytes)}))
}
pub(super) fn attach_feeds(config: &mut Value) {
    config["route"]["rule_set"]=json!(["gateway","local","tcp","fakeip","ipv4"].map(|rule|json!({
        "type":"remote","tag":format!("policy-{rule}"),"format":"source","http_client":"rules-gateway","update_interval":"15m",
        "url":format!("http://rules.bifrost.invalid/v1/rules?client=sing-box&format=source&rule={rule}")
    })));
    config["route"]["rule_set"].as_array_mut().unwrap().extend(super::super::account::ROLES.map(|role|json!({
        "type":"remote","tag":format!("account-{role}"),"format":"source","http_client":"rules-gateway","update_interval":"15m",
        "url":format!("http://rules.bifrost.invalid/v1/rules?client=sing-box&format=source&policy={role}")
    })));
}

/// Scope-limited local static export; never derived from a general profile.
pub(super) fn private_only_profile(r: &Record, l: &Listener, host: &str) -> Result<Value, String> {
    let key = r
        .private_only_key()
        .ok_or("Private-only credential unavailable")?;
    let host: IpAddr = host
        .trim()
        .parse()
        .map_err(|_| "Numeric server address required")?;
    // This static profile is for an owner-managed local LAN or loopback
    // listener only. Do not broaden it to public/CGNAT/link-local addresses
    // or resolve hostnames whose address or ownership can change later.
    let local = match host {
        IpAddr::V4(ip) => (ip.is_private() || ip.is_loopback()) && ip.octets()[..3] != [10, 77, 0],
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_loopback(),
    };
    if !local {
        return Err("Private server must use a local LAN or loopback address".into());
    }
    let Endpoint::Wireguard {
        public_key,
        private_network: true,
        ..
    } = &l.endpoint
    else {
        return Err("Private listener unavailable".into());
    };
    let decoded = STANDARD
        .decode(public_key)
        .map_err(|_| "Invalid gateway identity")?;
    if decoded.len() != 32 || decoded == [0; 32] || STANDARD.encode(decoded) != *public_key {
        return Err("Invalid gateway identity".into());
    }
    let address = r.address.ok_or("Missing address")?;
    let config = json!({
        "log":{"level":"warn"},
        "dns":{"servers":[{"type":"udp","tag":"private-dns","server":"10.77.0.1","server_port":53,"detour":"private-network"}],"final":"private-dns","strategy":"ipv4_only"},
        "inbounds":[{"type":"tun","tag":"private-tun","address":["172.19.0.1/30"],"mtu":1280,"auto_route":true,"route_address":["10.77.0.0/24"]}],
        "endpoints":[{"type":"wireguard","tag":"private-network","system":false,"mtu":1280,"address":[format!("{address}/32")],"private_key":key,
            "peers":[{"address":host.to_string(),"port":l.port,"public_key":public_key,"allowed_ips":["10.77.0.0/24"],"persistent_keepalive_interval":25}]}],
        "route":{"rules":[{"protocol":"dns","action":"hijack-dns"},{"domain_suffix":["bifrost.internal"],"action":"resolve","server":"private-dns"},{"ip_cidr":["10.77.0.0/24"],"action":"route","outbound":"private-network"},{"action":"reject"}],"final":"private-network"}
    });
    let bytes = encode(&r.name, &config)?;
    Ok(json!({"config":config,"bpf":STANDARD.encode(&bytes),"frames":frames(&bytes)}))
}

fn is_public_server_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            !v4.is_private()
                && !v4.is_loopback()
                && !v4.is_link_local()
                && !v4.is_unspecified()
                && !v4.is_multicast()
                && !v4.is_broadcast()
        }
        IpAddr::V6(v6) => {
            !v6.is_loopback()
                && !v6.is_unspecified()
                && !v6.is_multicast()
                && !v6.is_unique_local()
                && !v6.is_unicast_link_local()
        }
    }
}

/// Ensure traffic targeting the proxy server's own public IP always goes DIRECT
/// instead of hairpinning back through the outer proxy tunnel (e.g. from nested VMs).
fn insert_server_direct_bypass(config: &mut Value, host: &str) {
    let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() else {
        return;
    };
    if !is_public_server_ip(ip) {
        return;
    }
    let cidr = match ip {
        IpAddr::V4(v4) => format!("{v4}/32"),
        IpAddr::V6(v6) => format!("{v6}/128"),
    };
    let Some(rules) = config["route"]["rules"].as_array_mut() else {
        return;
    };
    let pos = rules
        .iter()
        .position(|rule| rule.get("ip_is_private") == Some(&json!(true)))
        .map(|i| i + 1)
        .unwrap_or(rules.len());
    rules.insert(
        pos,
        json!({"ip_cidr":[cidr],"action":"route","outbound":"DIRECT"}),
    );
}
