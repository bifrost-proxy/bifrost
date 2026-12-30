//! Compile address and route intent before opening any system interface.
use super::*;
use ipnet::{Ipv4Net, Ipv4Subnets, Ipv6Net, Ipv6Subnets};

#[derive(Debug, Clone)]
pub(crate) struct Adapter {
    pub name: Option<String>,
    pub mtu: u16,
    pub v4: Ipv4Net,
    pub v6: Option<Ipv6Net>,
    pub strict: bool,
    pub system_peer: Option<Ipv4Addr>,
    pub routes: Vec<IpNet>,
}

fn prefixes(include: &[IpNet], exclude: &[IpNet]) -> io::Result<Vec<IpNet>> {
    // Both lists are normalized to disjoint intervals. Skip whole excluded
    // ranges without enumerating addresses, including the last IPv6 address.
    let mut blocked = IpNet::aggregate(&exclude.to_vec());
    blocked.sort_by_key(IpNet::network);
    let mut result = Vec::new();
    for n in IpNet::aggregate(&include.to_vec()) {
        let (start, end) = (n.network(), n.broadcast());
        let mut next = Some(start);
        let mut emit = |first, last| match (first, last) {
            (IpAddr::V4(a), IpAddr::V4(b)) => {
                result.extend(Ipv4Subnets::new(a, b, 1).map(IpNet::from))
            }
            (IpAddr::V6(a), IpAddr::V6(b)) => {
                result.extend(Ipv6Subnets::new(a, b, 1).map(IpNet::from))
            }
            _ => unreachable!(),
        };
        let index = blocked.partition_point(|x| x.broadcast() < start);
        for hole in blocked[index..].iter().take_while(|x| x.network() <= end) {
            let Some(cursor) = next else { break };
            if cursor < hole.network() {
                emit(
                    cursor,
                    match hole.network() {
                        IpAddr::V4(ip) => IpAddr::V4((u32::from(ip) - 1).into()),
                        IpAddr::V6(ip) => IpAddr::V6((u128::from(ip) - 1).into()),
                    },
                );
            }
            next = (hole.broadcast() < end).then(|| match hole.broadcast() {
                IpAddr::V4(ip) => IpAddr::V4((u32::from(ip) + 1).into()),
                IpAddr::V6(ip) => IpAddr::V6((u128::from(ip) + 1).into()),
            });
        }
        if let Some(a) = next {
            emit(a, end);
        }
        if result.len() > 65536 {
            return Err(invalid("Too many system routes"));
        }
    }
    Ok(result)
}

pub(crate) fn compile(value: &Value) -> io::Result<Vec<Adapter>> {
    let list = items(value);
    if list.len() > 16 {
        return Err(invalid("At most 16 TUN interfaces"));
    }
    let mut plans = Vec::new();
    let mut names = HashSet::new();
    let mut tags = HashSet::new();
    let mut claimed = HashSet::new();
    let count = list.len();
    for x in list {
        fields(x,"type tag mtu address auto_route route_address route_exclude_address interface_name strict_route stack")?;
        if x["type"] != "tun" {
            return Err(bad());
        }
        if let Some(tag) = x.get("tag") {
            if !tags.insert(tag.as_str().ok_or_else(bad)?) {
                return Err(invalid("Duplicate TUN tag"));
            }
        }
        let strict = x
            .get("strict_route")
            .map(|v| v.as_bool().ok_or_else(bad))
            .transpose()?
            .unwrap_or(false);
        if strict && (x["auto_route"] != true || count != 1) {
            return Err(invalid("strict_route requires one auto-routed TUN"));
        }
        let name = x
            .get("interface_name")
            .map(|s| {
                s.as_str()
                    .filter(|n| {
                        !n.is_empty()
                            && n.len() <= 63
                            && n.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                            && names.insert(*n)
                    })
                    .map(str::to_string)
                    .ok_or_else(|| invalid("Invalid or duplicate interface name"))
            })
            .transpose()?;
        let mtu = x
            .get("mtu")
            .map(|n| {
                n.as_u64()
                    .filter(|n| (1280..=65535).contains(n))
                    .map(|n| n as u16)
                    .ok_or_else(|| invalid("TUN MTU must be 1280..65535"))
            })
            .transpose()?
            .unwrap_or(MTU);
        let mut v4 = None;
        let mut v6 = None;
        for address in nets(&x["address"])? {
            let ip = address.addr();
            if ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                || address.prefix_len() == 0
            {
                return Err(invalid("Invalid TUN address"));
            }
            match address {
                IpNet::V4(net) if v4.is_none() && !in_net(net.addr()) => v4 = Some(net),
                IpNet::V6(net) if v6.is_none() => v6 = Some(net),
                _ => {
                    return Err(invalid(
                        "Duplicate address family or reserved private address",
                    ))
                }
            }
        }
        let v4 = v4.ok_or_else(|| invalid("A TUN IPv4 address is required"))?;
        if plans.iter().any(|p: &Adapter| {
            p.v4.contains(&v4)
                || v4.contains(&p.v4)
                || p.v6
                    .zip(v6)
                    .is_some_and(|(a, b)| a.contains(&b) || b.contains(&a))
        }) {
            return Err(invalid("Overlapping TUN interface addresses"));
        }
        let auto = x
            .get("auto_route")
            .map(|v| v.as_bool().ok_or_else(bad))
            .transpose()?
            .unwrap_or(false);
        let mut include = nets(&x["route_address"])?;
        let exclude = nets(&x["route_exclude_address"])?;
        if include.is_empty() {
            include.push(Ipv4Net::default().into());
            if v6.is_some() {
                include.push(Ipv6Net::default().into())
            }
        }
        if v6.is_none() && include.iter().any(|n| matches!(n, IpNet::V6(_))) {
            return Err(invalid("IPv6 routes require an IPv6 address"));
        }
        let mut routes = if auto {
            prefixes(&include, &exclude)?
        } else {
            vec![]
        };
        // Capture the missing family on this ephemeral device. Drop it in
        // the packet pump before any resolver or relay can see it.
        if strict && v6.is_none() {
            routes.extend(prefixes(&[Ipv6Net::default().into()], &[])?);
        }
        // Stable precedence for identical prefixes. More-specific prefixes
        // on other adapters still win via OS longest-prefix matching.
        routes.retain(|n| claimed.insert(*n));
        let system_peer =
            match x.get("stack") {
                None => None,
                Some(v)
                    if v == "system"
                        && v6.is_none()
                        && v4.prefix_len() <= 30
                        && v4.addr() != v4.network()
                        && v4.addr() != v4.broadcast() =>
                {
                    let first = Ipv4Addr::from(u32::from(v4.network()) + 1);
                    Some(if first == v4.addr() {
                        Ipv4Addr::from(u32::from(first) + 1)
                    } else {
                        first
                    })
                }
                _ => return Err(invalid(
                    "Explicit stack requires system and an IPv4 subnet with two usable addresses",
                )),
            };
        plans.push(Adapter {
            system_peer,
            strict,
            name,
            mtu,
            v4,
            v6,
            routes,
        });
    }
    Ok(plans)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn dual_stack_holes_and_boundaries() {
        let r = prefixes(
            &nets(&json!(["0.0.0.0/0", "::/0"])).unwrap(),
            &nets(&json!([
                "0.0.0.0/8",
                "10.0.0.0/8",
                "10.1.0.0/16",
                "255.255.255.255/32",
                "::/1",
                "ffff::/16"
            ]))
            .unwrap(),
        )
        .unwrap();
        for ip in ["0.0.0.0", "10.2.1.4", "255.255.255.255", "::1", "ffff::"] {
            assert!(!r.iter().any(|n| n.contains(&ip.parse::<IpAddr>().unwrap())))
        }
        for ip in [
            "1.0.0.0",
            "9.255.255.255",
            "11.0.0.0",
            "255.255.255.254",
            "8000::1",
            "fffe::",
        ] {
            assert!(r.iter().any(|n| n.contains(&ip.parse::<IpAddr>().unwrap())))
        }
        assert!(r.iter().all(|n| n.prefix_len() > 0));
    }
    #[test]
    fn plan_addresses_mtu_validation_and_ownership() {
        let mut a = json!({"type":"tun","tag":"a","address":["172.19.0.1/30","fd10::1/126"],"mtu":1380,"auto_route":true,"interface_name":"tun99"});
        let b = json!({"type":"tun","address":"172.20.0.1/30","auto_route":true});
        let plans = compile(&json!([a, b])).unwrap();
        assert_eq!(plans[0].mtu, 1380);
        assert_eq!(plans[0].routes.len(), 4);
        assert!(plans[1].routes.is_empty());
        assert!(compile(&json!([a, a])).is_err());
        assert!(compile(&json!([b, b])).is_err());
        a["auto_route"] = json!(false);
        assert!(compile(&a).unwrap()[0].routes.is_empty());
        for (field, value) in [
            ("address", json!("10.77.0.2/24")),
            ("address", json!("::1/128")),
            ("mtu", json!(70000)),
            ("interface_name", json!("foo/bar")),
            ("strict_route", json!(true)),
            ("auto_route", json!(0)),
        ] {
            let mut v = a.clone();
            v[field] = value;
            assert!(compile(&v).is_err());
        }
    }
}
