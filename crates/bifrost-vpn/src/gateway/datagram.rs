use super::HysteriaOptions;
use serde_json::Value;
use std::time::Duration;

pub(super) fn parse(g: &Value) -> Option<(u16, Option<HysteriaOptions>)> {
    let single = || u16::try_from(g["server_port"].as_u64()?).ok();
    if ["obfs", "server_ports", "hop_interval"]
        .iter()
        .all(|k| g.get(k).is_none())
    {
        return Some((single()?, None));
    }
    if g["type"] != "hysteria2" {
        return None;
    }
    let secret = match g.get("obfs") {
        Some(o) if o["type"] == "salamander" && o.as_object()?.len() == 2 => {
            Some(o["password"].as_str()?.to_owned())
        }
        Some(_) => return None,
        None => None,
    };
    let mut ports = vec![];
    if let Some(ranges) = g.get("server_ports") {
        if g.get("server_port").is_some() {
            return None;
        }
        let ranges = ranges
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_else(|| std::slice::from_ref(ranges));
        for r in ranges {
            let (a, b) = r.as_str()?.split_once(':')?;
            let a = if a.is_empty() {
                1
            } else {
                a.parse::<u16>().ok()?
            };
            let b = if b.is_empty() {
                u16::MAX
            } else {
                b.parse::<u16>().ok()?
            };
            if a == 0 || a > b || ports.len() + usize::from(b - a) + 1 > 65535 {
                return None;
            }
            ports.extend(a..=b);
        }
        ports.sort_unstable();
        ports.dedup();
        ports.first()?;
    } else if g.get("hop_interval").is_some() {
        return None;
    }
    let interval = match g.get("hop_interval") {
        None => Duration::from_secs(30),
        Some(v) => crate::paths::duration(v.as_str()?).ok()?,
    };
    let port = ports.first().copied().or_else(single)?;
    Some((port, Some(HysteriaOptions::new(secret, ports, interval)?)))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    #[test]
    fn datagram_profiles_reject_inactive_and_invalid_options() {
        let hy = json!({"type":"hysteria2","server":"127.0.0.1","server_ports":["443:450","451:451"],"hop_interval":"30s","password":"secret","tls":{"enabled":true},"obfs":{"type":"salamander","password":"second"}});
        let parse = |v| super::super::Gateway::extract(&[v]);
        let g = parse(hy.clone()).unwrap();
        assert_eq!(g.port, 443);
        assert!(g.hy.unwrap().hopping());
        for patch in [
            json!({"type":"trojan"}),
            json!({"server_port":443}),
            json!({"server_ports":["1:0"]}),
            json!({"server_ports":[]}),
            json!({"server_ports":["1:65535","2:2"]}),
            json!({"server_ports":["0:1"]}),
            json!({"server_ports":"123"}),
            json!({"server_ports":"65536:65537"}),
            json!({"obfs":{"type":"gecko","password":"test"}}),
            json!({"obfs":{"type":"salamander","password":""}}),
            json!({"obfs":{"type":"salamander","password":"p","x":0}}),
            json!({"hop_interval":"4.9s"}),
            json!({"hop_interval":"10"}),
            json!({"zero_rtt_handshake":false}),
        ] {
            let mut cfg = hy.clone();
            cfg.as_object_mut()
                .unwrap()
                .extend(patch.as_object().unwrap().clone());
            assert!(parse(cfg).is_none(), "{patch}");
        }
        for ports in ["65535:", ":1", "123:123"] {
            let mut cfg = hy.clone();
            cfg["server_ports"] = json!(ports);
            assert!(!parse(cfg).unwrap().hy.unwrap().hopping());
        }
        let mut cfg = hy.clone();
        cfg.as_object_mut().unwrap().remove("server_ports");
        cfg["server_port"] = json!(443);
        assert!(parse(cfg.clone()).is_none());
        cfg.as_object_mut().unwrap().remove("hop_interval");
        assert!(parse(cfg.clone()).unwrap().hy.is_some());
        cfg.as_object_mut().unwrap().remove("obfs");
        cfg["type"] = json!("tuic");
        cfg["uuid"] = json!("00000000-0000-4000-8000-000000000001");
        cfg["zero_rtt_handshake"] = json!(true);
        assert!(parse(cfg.clone()).unwrap().early);
        cfg["zero_rtt_handshake"] = json!(1);
        assert!(parse(cfg).is_none());
        let mut hop = hy;
        hop["tag"] = json!("second");
        hop["detour"] = json!("first");
        assert!(
            crate::paths::Graph::parse(&[json!({"type":"direct","tag":"first"}), hop]).is_err()
        );
    }
}
