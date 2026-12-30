use super::*;
use hickory_proto::{
    op::{Message, MessageType, OpCode},
    rr::{
        rdata::{A, AAAA},
        RData, Record, RecordType,
    },
};
use std::{net::Ipv6Addr, sync::Mutex};

#[derive(Clone, Debug, PartialEq)]
pub enum Resolver {
    Empty,
    Refused,
    Hosts(Arc<HashMap<String, Vec<IpAddr>>>),
    Udp(SocketAddr),
    Tcp(SocketAddr),
    Quic(SocketAddr, String, Option<String>),
    Tls(SocketAddr, String, Option<String>),
    Fake,
    System,
    Private,
    Https {
        h3: bool,
        addr: Endpoint,
        ca: Option<String>,
        path: String,
        name: String,
        proxy: bool,
        detour: Option<String>,
    },
}
impl Resolver {
    // Diagnostic output must not serialize hosts tables or PEM bundles.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Empty => "Empty",
            Self::Refused => "Refused",
            Self::Hosts(_) => "Hosts",
            Self::Udp(_) => "Udp",
            Self::Tcp(_) => "Tcp",
            Self::Tls(..) => "Tls",
            Self::Fake => "Fake",
            Self::System => "System",
            Self::Private => "Private",
            Self::Quic(..) => "Quic",
            Self::Https { h3: true, .. } => "H3",
            Self::Https { .. } => "Https",
        }
    }
}
#[derive(Debug, Clone, PartialEq)]
pub enum Endpoint {
    Ip(SocketAddr),
    Bootstrap(String, u16, Arc<std::sync::OnceLock<SocketAddr>>),
}
impl Endpoint {
    pub fn resolved(&self) -> io::Result<SocketAddr> {
        match self {
            Self::Ip(addr) => Ok(*addr),
            Self::Bootstrap(_, _, slot) => slot.get().copied().ok_or_else(bad),
        }
    }
}
fn authority(tls: &Value) -> io::Result<Option<String>> {
    let Some(value) = tls.get("certificate") else {
        return Ok(None);
    };
    let pem = strings(value)?.join("\n");
    if !pem.contains("-----BEGIN CERTIFICATE-----") || pem.contains("PRIVATE KEY") {
        return Err(bad());
    }
    Ok(Some(pem))
}
pub struct Config {
    named: Vec<(String, Resolver)>,
    referenced: HashSet<usize>,
    rules: Vec<(Matcher, Resolver)>,
    fallback: Resolver,
    pub enabled: bool,
}
fn address(s: &Value, default: u16) -> io::Result<SocketAddr> {
    let ip = s["server"]
        .as_str()
        .ok_or_else(bad)?
        .parse::<IpAddr>()
        .map_err(|_| bad())?;
    let port = s
        .get("server_port")
        .map_or(Some(default), |v| {
            v.as_u64().and_then(|n| u16::try_from(n).ok())
        })
        .ok_or_else(bad)?;
    if !profile::valid_gateway(ip) || ip.to_canonical().is_loopback() || synthetic(ip) || port == 0
    {
        return Err(bad());
    }
    Ok(SocketAddr::new(ip, port))
}
fn tls_name(s: &Value, addr: SocketAddr) -> io::Result<String> {
    let name = match s["tls"].get("server_name") {
        Some(v) => v.as_str().ok_or_else(bad)?.to_owned(),
        None => addr.ip().to_string(),
    };
    tokio_rustls::rustls::pki_types::ServerName::try_from(name.as_str()).map_err(|_| bad())?;
    Ok(name)
}

pub fn local(query: &Message, addresses: &[IpAddr], refused: bool) -> io::Result<Vec<u8>> {
    let q = &query.queries[0];
    let mut response = Message::response(query.metadata.id, OpCode::Query);
    response.add_query(q.clone());
    response.metadata.recursion_available = true;
    response.metadata.recursion_desired = query.metadata.recursion_desired;
    if refused {
        response.metadata.response_code = hickory_proto::op::ResponseCode::Refused;
    } else {
        for addr in addresses {
            let rdata = match (addr, q.query_type()) {
                (IpAddr::V4(ip), RecordType::A | RecordType::ANY) => RData::A(A(*ip)),
                (IpAddr::V6(ip), RecordType::AAAA | RecordType::ANY) => RData::AAAA(AAAA(*ip)),
                _ => continue,
            };
            response.add_answer(Record::from_rdata(q.name().clone(), 60, rdata));
        }
    }
    response.to_vec().map_err(io::Error::other)
}
impl Config {
    #[cfg(test)]
    pub fn for_test(fallback: Resolver) -> Self {
        Self {
            fallback,
            rules: vec![],
            named: vec![],
            referenced: HashSet::new(),
            enabled: true,
        }
    }
    pub(super) fn parse(d: &Value, tags: &HashSet<String>) -> io::Result<Self> {
        let mut config = Self {
            rules: vec![],
            named: vec![],
            referenced: HashSet::new(),
            fallback: Resolver::System,
            enabled: !d.is_null(),
        };
        if d.is_null() {
            return Ok(config);
        }
        fields(d, "rules servers strategy final reverse_mapping")?;
        let mut servers = HashMap::new();
        for s in items(&d["servers"]) {
            let tag = s["tag"].as_str().ok_or_else(bad)?;
            let resolver = match s["type"].as_str() {
                Some("local") => Resolver::System,
                Some("udp") if s["server"] == "10.77.0.1" && s["server_port"] == 53 => {
                    Resolver::Private
                }
                Some("hosts") => {
                    fields(s, "type tag predefined")?;
                    let mut records = HashMap::new();
                    for (key, value) in s["predefined"].as_object().ok_or_else(bad)? {
                        let name = key.trim_end_matches('.').to_ascii_lowercase();
                        let addresses = strings(value)?
                            .iter()
                            .map(|s| s.parse::<IpAddr>().map_err(|_| bad()))
                            .collect::<io::Result<Vec<_>>>()?;
                        if name.is_empty()
                            || name.contains('*')
                            || addresses.is_empty()
                            || addresses.len() > 32
                            || addresses.iter().any(|ip| synthetic(*ip))
                            || records.insert(name, addresses).is_some()
                        {
                            return Err(bad());
                        }
                    }
                    Resolver::Hosts(Arc::new(records))
                }
                Some(transport @ ("udp" | "tcp" | "tls" | "quic")) => {
                    fields(
                        s,
                        if matches!(transport, "tls" | "quic") {
                            "type tag server server_port tls"
                        } else {
                            "type tag server server_port"
                        },
                    )?;
                    let addr = address(
                        s,
                        if matches!(transport, "tls" | "quic") {
                            853
                        } else {
                            53
                        },
                    )?;
                    match transport {
                        "tcp" => Resolver::Tcp(addr),
                        "tls" | "quic" => {
                            if let Some(t) = s.get("tls") {
                                fields(t, "enabled server_name certificate")?;
                                if t.get("enabled").is_some_and(|v| v != true) {
                                    return Err(bad());
                                }
                            }
                            let make = if transport == "quic" {
                                Resolver::Quic
                            } else {
                                Resolver::Tls
                            };
                            make(addr, tls_name(s, addr)?, authority(&s["tls"])?)
                        }
                        _ => Resolver::Udp(addr),
                    }
                }
                Some("fakeip")
                    if matches!(
                        s["inet4_range"].as_str(),
                        Some("198.18.0.0/15" | "198.19.0.0/16")
                    ) && s["inet6_range"] == "2001:2::/48" =>
                {
                    Resolver::Fake
                }
                Some(kind @ ("https" | "h3")) => {
                    fields(
                        s,
                        "type tag server server_port tls detour path domain_resolver",
                    )?;
                    if let Some(t) = s.get("tls") {
                        fields(t, "server_name enabled certificate")?;
                    }
                    if s["tls"].get("enabled").is_some_and(|v| v != true) {
                        return Err(bad());
                    }
                    let path = s
                        .get("path")
                        .map_or(Ok("/dns-query"), |v| v.as_str().ok_or_else(bad))?;
                    if !path.starts_with('/')
                        || path.starts_with("//")
                        || path.contains('#')
                        || path.len() > 2048
                        || path.parse::<hyper::http::uri::PathAndQuery>().is_err()
                    {
                        return Err(bad());
                    }
                    let host = s["server"].as_str().ok_or_else(bad)?;
                    let (addr, name) = if host.parse::<IpAddr>().is_ok() {
                        if s.get("domain_resolver").is_some() {
                            return Err(bad());
                        }
                        let ip = address(s, 443)?;
                        (Endpoint::Ip(ip), tls_name(s, ip)?)
                    } else {
                        let tag = s["domain_resolver"].as_str().ok_or_else(bad)?;
                        if !items(&d["servers"])
                            .iter()
                            .any(|v| v["tag"] == tag && v["type"] == "local")
                            || !profile::valid_host(host)
                        {
                            return Err(bad());
                        }
                        let port = match s.get("server_port") {
                            Some(v) => v
                                .as_u64()
                                .and_then(|v| u16::try_from(v).ok())
                                .filter(|v| *v != 0)
                                .ok_or_else(bad)?,
                            None => 443,
                        };
                        let name = match s["tls"].get("server_name") {
                            Some(v) => v.as_str().ok_or_else(bad)?,
                            None => host,
                        };
                        tokio_rustls::rustls::pki_types::ServerName::try_from(name)
                            .map_err(|_| bad())?;
                        (
                            Endpoint::Bootstrap(host.into(), port, Default::default()),
                            name.into(),
                        )
                    };
                    Resolver::Https {
                        h3: kind == "h3",
                        addr,
                        ca: authority(&s["tls"])?,
                        path: path.into(),
                        name,
                        proxy: s.get("detour").is_some(),
                        detour: s["detour"].as_str().map(String::from),
                    }
                }
                _ => return Err(bad()),
            };
            if servers.is_empty() {
                config.fallback = resolver.clone()
            }
            if servers.insert(tag, resolver).is_some() {
                return Err(bad());
            }
        }
        let get = |s: &Value| {
            servers
                .get(s.as_str().ok_or_else(bad)?)
                .cloned()
                .ok_or_else(bad)
        };
        if let Some(tag) = d.get("final") {
            config.fallback = get(tag)?
        }
        if config.fallback == Resolver::Fake {
            return Err(invalid("FakeIP cannot be the default DNS server"));
        }
        for r in items(&d["rules"]) {
            let m = Matcher::compile(r)?;
            m.check(tags)?;
            let answer = match r["action"].as_str().unwrap_or("route") {
                "reject" => Resolver::Refused,
                "predefined" if r["rcode"] == "NOERROR" => Resolver::Empty,
                "route" => get(&r["server"])?,
                _ => return Err(bad()),
            };
            config.rules.push((m, answer))
        }
        config.named = servers
            .into_iter()
            .map(|(tag, v)| (tag.to_owned(), v))
            .collect();
        config.named.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(config)
    }
    pub(super) fn reference(&mut self, tag: &str) -> io::Result<usize> {
        let i = self
            .named
            .iter()
            .position(|(t, _)| t == tag)
            .ok_or_else(bad)?;
        if matches!(self.named[i].1, Resolver::Fake | Resolver::Private) {
            return Err(bad());
        }
        self.referenced.insert(i);
        Ok(i)
    }
    pub fn named(&self, i: usize) -> Resolver {
        self.named[i].1.clone()
    }
    pub fn supports_direct(&self) -> bool {
        std::iter::once(&self.fallback)
            .chain(self.rules.iter().map(|(_, r)| r))
            .all(|r| !matches!(r, Resolver::Private | Resolver::Fake))
    }
    pub async fn prepare(&self) -> io::Result<()> {
        for r in std::iter::once(&self.fallback)
            .chain(self.rules.iter().map(|(_, r)| r))
            .chain(self.referenced.iter().map(|&i| &self.named[i].1))
        {
            if let Resolver::Https {
                addr: Endpoint::Bootstrap(host, port, slot),
                ..
            } = r
            {
                if slot.get().is_none() {
                    let addr = tokio::time::timeout(
                        Duration::from_secs(5),
                        tokio::net::lookup_host((host.as_str(), *port)),
                    )
                    .await??
                    .find(|a| {
                        profile::valid_gateway(a.ip())
                            && !a.ip().to_canonical().is_loopback()
                            && !synthetic(a.ip())
                    })
                    .ok_or_else(bad)?;
                    let _ = slot.set(addr);
                }
            }
        }
        Ok(())
    }
    pub fn select(&self, s: &Snapshot, name: &str, kind: &str) -> Resolver {
        let target = Target {
            name,
            addr: SocketAddr::from(([0; 4], 53)),
            network: "udp",
            query: kind,
            inbound: "",
            process: "",
            source: None,
            protocol: "",
        };
        self.rules
            .iter()
            .find(|(m, server)| {
                m.matches(&target, &s.0)
                    && !matches!(server,Resolver::Hosts(map) if !map.contains_key(name))
            })
            .map(|(_, r)| r)
            .unwrap_or(&self.fallback)
            .clone()
    }
}
#[derive(Default)]
struct Names {
    reverse: HashMap<IpAddr, (String, Instant)>,
    fake: HashMap<(String, bool), IpAddr>,
    next: u32,
}
#[derive(Default)]
pub struct Cache(Mutex<Names>);
impl Cache {
    pub fn lookup(&self, ip: IpAddr) -> Option<String> {
        self.0
            .lock()
            .unwrap()
            .reverse
            .get(&ip)
            .filter(|(_, until)| *until > Instant::now())
            .map(|(s, _)| s.clone())
    }
    pub fn answer(&self, query: &Message, name: &str, fake: bool) -> io::Result<Vec<u8>> {
        let q = &query.queries[0];
        let mut r = Message::response(query.metadata.id, OpCode::Query);
        r.add_query(q.clone());
        r.metadata.recursion_available = true;
        if fake && matches!(q.query_type(), RecordType::A | RecordType::AAAA) {
            let v6 = q.query_type() == RecordType::AAAA;
            let mut names = self.0.lock().unwrap();
            let key = (name.to_string(), v6);
            let ip = if let Some(v) = names.fake.get(&key) {
                *v
            } else {
                if names.next >= 65530 {
                    return Err(bad());
                }
                names.next += 1;
                let ip = if v6 {
                    IpAddr::V6(Ipv6Addr::from(
                        (0x20010002u128 << 96) + u128::from(names.next),
                    ))
                } else {
                    IpAddr::V4(Ipv4Addr::from(0xc6130000 + names.next))
                };
                names.fake.insert(key, ip);
                ip
            };
            names
                .reverse
                .insert(ip, (name.into(), Instant::now() + Duration::from_secs(600)));
            let data = match ip {
                IpAddr::V4(v) => RData::A(A(v)),
                IpAddr::V6(v) => RData::AAAA(AAAA(v)),
            };
            r.add_answer(Record::from_rdata(q.name().clone(), 60, data));
        }
        r.to_vec().map_err(io::Error::other)
    }
    pub fn observe(&self, query: &Message, name: &str, data: &[u8]) -> io::Result<()> {
        let r = Message::from_vec(data).map_err(|_| bad())?;
        if r.metadata.message_type != MessageType::Response
            || r.metadata.id != query.metadata.id
            || r.queries != query.queries
        {
            return Err(bad());
        }
        let mut names = self.0.lock().unwrap();
        if names.reverse.len() >= 32768 {
            names.reverse.retain(|_, (_, e)| *e > Instant::now())
        }
        for a in r.answers {
            let ip = match a.data {
                RData::A(v) => IpAddr::V4(v.0),
                RData::AAAA(v) => IpAddr::V6(v.0),
                _ => continue,
            };
            if names.reverse.len() < 32768 && !synthetic(ip) {
                names.reverse.insert(
                    ip,
                    (
                        name.into(),
                        Instant::now() + Duration::from_secs(a.ttl.min(600).into()),
                    ),
                );
            }
        }
        Ok(())
    }
}
pub fn synthetic(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.octets()[..2] == [198, 19],
        IpAddr::V6(v) => v.segments()[..3] == [0x2001, 2, 0],
    }
}
pub async fn doh(
    stream: bifrost_proxy::vpn_egress::Connection,
    name: &str,
    path: &str,
    body: Vec<u8>,
    ca: Option<&str>,
) -> io::Result<Vec<u8>> {
    Ok(remote::https(stream, name, path, Some(body), ca)
        .await?
        .to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hickory_proto::{op::Query, rr::Name};
    use serde_json::json;
    fn parse(v: Value) -> io::Result<Config> {
        Config::parse(&v, &HashSet::new())
    }
    #[test]
    fn encrypted_udp_defaults_and_validations() {
        for (kind, port) in [("quic", 853), ("h3", 443)] {
            let mut server = json!({"type":kind,"tag":"one","server":"192.0.2.1"});
            let get = |s: &Value| parse(json!({"servers":[s]}));
            let resolver = get(&server).unwrap().fallback;
            assert_eq!(resolver.label().to_ascii_lowercase(), kind);
            match resolver {
                Resolver::Quic(addr, _, _) => assert_eq!(addr.port(), port),
                Resolver::Https { addr, h3, path, .. } => {
                    assert!(h3);
                    assert_eq!(path, "/dns-query");
                    assert_eq!(addr.resolved().unwrap().port(), port);
                }
                _ => panic!("wrong resolver"),
            }
            for tls in [
                json!({"enabled":false}),
                json!({"server_name":"bad name"}),
                json!({"certificate":"non-PEM"}),
            ] {
                server["tls"] = tls;
                assert!(get(&server).is_err());
            }
        }
    }
    #[test]
    fn validate_resolvers_and_bootstrap_references() {
        let snapshot = Snapshot(Default::default(), Value::Null);
        for (kind, expected) in [
            ("tcp", Resolver::Tcp("192.0.2.1:53".parse().unwrap())),
            ("udp", Resolver::Udp("192.0.2.1:53".parse().unwrap())),
            (
                "tls",
                Resolver::Tls("192.0.2.1:853".parse().unwrap(), "192.0.2.1".into(), None),
            ),
        ] {
            let cfg =
                parse(json!({"servers":[{"type":kind,"tag":"one","server":"192.0.2.1"}]})).unwrap();
            assert_eq!(cfg.select(&snapshot, "site.test", "A"), expected);
            assert_eq!(expected.label().to_ascii_lowercase(), kind);
        }
        let https = json!({"type":"https","server":"resolver.test","domain_resolver":"system","tag":"r","path":"/alt","server_port":445,"tls":{"enabled":true,"server_name":"site.test"}});
        let local = json!({"type":"local","tag":"system"});
        let cfg = parse(json!({"servers":[https,local]})).unwrap();
        let Resolver::Https {
            addr, path, name, ..
        } = cfg.select(&snapshot, "site.test", "A")
        else {
            panic!()
        };
        assert_eq!(path, "/alt");
        assert_eq!(name, "site.test");
        assert!(addr.resolved().is_err());
        let Endpoint::Bootstrap(_, port, ref cache) = addr else {
            panic!()
        };
        assert_eq!(port, 445);
        cache.set("192.0.2.2:445".parse().unwrap()).unwrap();
        assert_eq!(addr.resolved().unwrap().port(), 445);
        assert!(parse(json!({"servers":[https]})).is_err());
        for (k, v) in [
            ("path", json!("//invalid")),
            ("server", json!("a b")),
            ("server_port", json!(0)),
            ("domain_resolver", json!("r")),
            ("tls", json!({"enabled":false})),
            ("tls", json!({"certificate":"bad"})),
        ] {
            let mut server = https.clone();
            server[k] = v;
            assert!(parse(json!({"servers":[server,local]})).is_err());
        }
        for srv in [
            json!({"type":"tcp","server":"127.0.0.1"}),
            json!({"type":"udp","server":"::ffff:127.0.0.1"}),
            json!({"type":"tls","server":"192.0.2.2","tls":{"enabled":false}}),
            json!({"type":"tcp","server":"192.0.2.1","server_port":65536}),
            json!({"type":"hosts","predefined":{"bad":"bogus"}}),
            json!({"type":"hosts","predefined":{"a.test":"198.19.0.1"}}),
            json!({"type":"hosts","predefined":{"a.test":[]}}),
        ] {
            let mut server = srv;
            server["tag"] = json!("x");
            assert!(parse(json!({"servers":[server]})).is_err());
        }
    }

    #[test]
    fn static_records_by_family_and_refused() {
        let snapshot = Snapshot(Default::default(), Value::Null);
        let cfg=parse(json!({"servers":[{"type":"hosts","tag":"static","predefined":{"Site.TeSt.":["192.0.2.42","2001:db8::1"]}},{"type":"local","tag":"system"}],"final":"system","rules":[{"server":"static"},{"domain":"blocked.test","action":"reject"}]})).unwrap();
        assert_eq!(
            cfg.select(&snapshot, "blocked.test", "A"),
            Resolver::Refused
        );
        assert_eq!(cfg.select(&snapshot, "missing.test", "A"), Resolver::System);
        let Resolver::Hosts(map) = cfg.select(&snapshot, "site.test", "AAAA") else {
            panic!()
        };
        for kind in [RecordType::A, RecordType::AAAA, RecordType::TXT] {
            let mut q = Message::query();
            q.add_query(Query::query(Name::from_ascii("site.test.").unwrap(), kind));
            let answer = Message::from_vec(&local(&q, &map["site.test"], false).unwrap()).unwrap();
            assert_eq!(answer.answers.len(), usize::from(kind != RecordType::TXT));
            assert!(answer.answers.iter().all(|r| r.data.record_type() == kind));
            let refused = Message::from_vec(&local(&q, &[], true).unwrap()).unwrap();
            assert_eq!(
                refused.metadata.response_code,
                hickory_proto::op::ResponseCode::Refused
            );
            assert!(refused.answers.is_empty());
        }
    }
}
