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
    Fake,
    System,
    Private,
    Https {
        addr: SocketAddr,
        name: String,
        proxy: bool,
        detour: Option<String>,
    },
}
pub struct Config {
    rules: Vec<(Matcher, Resolver)>,
    fallback: Resolver,
    pub enabled: bool,
}
impl Config {
    pub(super) fn parse(d: &Value, tags: &HashSet<String>) -> io::Result<Self> {
        let mut config = Self {
            rules: vec![],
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
                Some("fakeip")
                    if s["inet4_range"] == "198.18.0.0/15" && s["inet6_range"] == "2001:2::/48" =>
                {
                    Resolver::Fake
                }
                Some("https") => {
                    fields(s, "type tag server server_port tls detour path")?;
                    fields(&s["tls"], "server_name enabled")?;
                    if s.get("path").is_some() && s["path"] != "/dns-query" {
                        return Err(bad());
                    }
                    let ip = s["server"]
                        .as_str()
                        .ok_or_else(bad)?
                        .parse::<IpAddr>()
                        .map_err(|_| bad())?;
                    let port = u16::try_from(s["server_port"].as_u64().unwrap_or(443))
                        .map_err(|_| bad())?;
                    if !profile::valid_gateway(ip) || ip.is_loopback() || port == 0 {
                        return Err(bad());
                    }
                    Resolver::Https {
                        addr: SocketAddr::new(ip, port),
                        name: s["tls"]["server_name"].as_str().ok_or_else(bad)?.into(),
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
                "predefined" if r["rcode"] == "NOERROR" => Resolver::Empty,
                "route" => get(&r["server"])?,
                _ => return Err(bad()),
            };
            config.rules.push((m, answer))
        }
        Ok(config)
    }
    pub fn select(&self, s: &Snapshot, name: &str, kind: &str) -> Resolver {
        let target = Target {
            name,
            addr: SocketAddr::from(([0; 4], 53)),
            network: "udp",
            query: kind,
        };
        self.rules
            .iter()
            .find(|(m, _)| m.matches(&target, &s.0))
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
    body: Vec<u8>,
) -> io::Result<Vec<u8>> {
    Ok(remote::http(stream, name, "/dns-query", true, Some(body))
        .await?
        .to_vec())
}
