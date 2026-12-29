//! Compile the portable subset once. The packet path never interprets an
//! imported command, file path, URI or script.
use super::*;
use bifrost_proxy::vpn_egress::Client;
use ipnet::IpNet;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, SocketAddr},
    sync::Arc,
};
pub mod dns;
pub(crate) mod remote;
mod srs;

fn bad() -> io::Error {
    invalid("Unsupported VPN policy, DNS rule or rule-set format")
}
fn fields(value: &Value, allowed: &str) -> io::Result<()> {
    if value
        .as_object()
        .is_some_and(|v| v.keys().all(|k| allowed.split_whitespace().any(|a| a == k)))
    {
        Ok(())
    } else {
        Err(bad())
    }
}
fn items(v: &Value) -> &[Value] {
    match v {
        Value::Null => &[],
        Value::Array(a) => a,
        _ => std::slice::from_ref(v),
    }
}
fn strings(v: &Value) -> io::Result<Vec<String>> {
    items(v)
        .iter()
        .map(|v| v.as_str().map(str::to_string).ok_or_else(bad))
        .collect()
}
fn nets(v: &Value) -> io::Result<Vec<IpNet>> {
    strings(v)?
        .iter()
        .map(|s| {
            s.parse()
                .or_else(|_| s.parse::<IpAddr>().map(IpNet::from))
                .map_err(|_| bad())
        })
        .collect()
}
fn contains(v: &[String], s: &str) -> bool {
    v.is_empty() || v.iter().any(|x| x == s)
}
pub struct Target<'a> {
    pub name: &'a str,
    pub addr: SocketAddr,
    pub network: &'a str,
    pub query: &'a str,
}
#[derive(Default)]
struct Matcher {
    terms: Vec<Self>,
    or: bool,
    invert: bool,
    domains: Vec<String>,
    suffixes: Vec<String>,
    nets: Vec<IpNet>,
    sets: Vec<String>,
    ports: Vec<u16>,
    networks: Vec<String>,
    queries: Vec<String>,
    private: bool,
}
impl Matcher {
    fn compile(r: &Value) -> io::Result<Self> {
        fields(r,"type mode rules invert domain domain_suffix ip_cidr rule_set port network query_type ip_is_private action outbound server rcode disable_cache")?;
        let logical = r["type"] == "logical";
        if logical
            && (!matches!(r["mode"].as_str(), Some("and" | "or")) || items(&r["rules"]).is_empty())
            || !logical && r.get("rules").is_some()
        {
            return Err(bad());
        }
        Ok(Self {
            terms: items(&r["rules"])
                .iter()
                .map(Self::compile)
                .collect::<io::Result<_>>()?,
            or: r["mode"] == "or",
            invert: r["invert"] == true,
            private: r["ip_is_private"] == true,
            domains: strings(&r["domain"])?,
            suffixes: strings(&r["domain_suffix"])?,
            nets: nets(&r["ip_cidr"])?,
            sets: strings(&r["rule_set"])?,
            networks: strings(&r["network"])?,
            queries: strings(&r["query_type"])?,
            ports: items(&r["port"])
                .iter()
                .map(|v| {
                    v.as_u64()
                        .and_then(|n| u16::try_from(n).ok())
                        .ok_or_else(bad)
                })
                .collect::<io::Result<_>>()?,
        })
    }
    fn matches(&self, t: &Target, sets: &Sets) -> bool {
        let ip = t.addr.ip();
        let domain = t.name;
        let matched = if !self.terms.is_empty() {
            if self.or {
                self.terms.iter().any(|r| r.matches(t, sets))
            } else {
                self.terms.iter().all(|r| r.matches(t, sets))
            }
        } else {
            contains(&self.networks, t.network)
                && contains(&self.queries, t.query)
                && (self.ports.is_empty() || self.ports.contains(&t.addr.port()))
                && (!self.private
                    || match ip {
                        IpAddr::V4(a) => a.is_private() || a.is_link_local(),
                        IpAddr::V6(a) => a.is_unique_local() || a.is_unicast_link_local(),
                    })
                && ((self.domains.is_empty() && self.suffixes.is_empty() && self.nets.is_empty())
                    || self.domains.iter().any(|s| s.eq_ignore_ascii_case(domain))
                    || self.suffixes.iter().any(|s| {
                        domain == s
                            || domain
                                .strip_suffix(s)
                                .is_some_and(|p| s.starts_with('.') || p.ends_with('.'))
                    })
                    || self.nets.iter().any(|n| n.contains(&ip)))
                && (self.sets.is_empty()
                    || self
                        .sets
                        .iter()
                        .any(|name| sets.get(name).is_some_and(|s| s.matches(t))))
        };
        matched != self.invert
    }
    fn check(&self, tags: &HashSet<String>) -> io::Result<()> {
        if !self.sets.iter().all(|s| tags.contains(s)) {
            return Err(bad());
        }
        self.terms.iter().try_for_each(|t| t.check(tags))
    }
}
type Sets = HashMap<String, Set>;
enum Set {
    Source(Vec<Matcher>),
    Geo(srs::Geo),
}
impl Set {
    fn source(rules: &Value) -> io::Result<Self> {
        let mut list = vec![];
        for r in rules.as_array().ok_or_else(bad)? {
            let m = Matcher::compile(r)?;
            m.check(&HashSet::new())?;
            list.push(m)
        }
        Ok(Self::Source(list))
    }
    fn matches(&self, t: &Target) -> bool {
        match self {
            Self::Source(rules) => rules.iter().any(|r| r.matches(t, &HashMap::new())),
            Self::Geo(g) => g.matches(t.name, t.addr.ip()),
        }
    }
}
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Decision {
    Direct,
    Gateway,
    Via(usize),
    Reject,
}
pub struct Plan {
    pub updates: crate::refresh::Updates,
    pub paths: crate::paths::Graph,
    paused: std::sync::RwLock<HashSet<usize>>,
    sources: Vec<Value>,
    feeds: HashMap<String, usize>,
    routes: Vec<(Matcher, Decision)>,
    pub dns: dns::Config,
    pub exclude: Vec<IpNet>,
    final_route: Option<Decision>,
    pub inbound: Vec<(Vec<IpNet>, String, Vec<u16>)>,
    pub restricted: bool,
}
impl Plan {
    pub fn parse(v: &Value) -> io::Result<Self> {
        fields(
            v,
            "log dns http_clients inbounds outbounds route experimental endpoints",
        )?;
        if let Some(e) = v.get("experimental") {
            fields(e, "cache_file")?
        }
        let mut exclude = vec![];
        for x in items(&v["inbounds"]) {
            fields(
                x,
                "type tag mtu address auto_route route_address route_exclude_address",
            )?;
            if x["type"] != "tun" || x["auto_route"] != true {
                return Err(bad());
            }
            exclude.extend(nets(&x["route_exclude_address"])?)
        }
        let route = &v["route"];
        if !route.is_null() {
            fields(
                route,
                "rules rule_set final default_domain_resolver auto_detect_interface",
            )?
        }
        let sources = items(&route["rule_set"]).to_vec();
        let mut feeds = HashMap::new();
        for http in items(&v["http_clients"]) {
            fields(http, "tag detour version")?;
            // Explicit HTTP/2 uses the same negotiation as the default client.
            if http.get("version").is_some_and(|v| v != 2) {
                return Err(invalid(
                    "Only HTTP client version 2 with fallback is supported",
                ));
            }
            let id = http["tag"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(bad)?;
            let tag = http["detour"].as_str().ok_or_else(bad)?;
            let index = items(&v["outbounds"])
                .iter()
                .position(|o| o["tag"] == tag && o["type"] != "direct")
                .ok_or_else(bad)?;
            if feeds.insert(id.to_owned(), index).is_some() {
                return Err(bad());
            }
        }
        let mut tags = HashSet::new();
        for set in &sources {
            if let Some(reference) = set.get("http_client") {
                if !feeds.contains_key(reference.as_str().ok_or_else(bad)?) {
                    return Err(bad());
                }
            }
            if !tags.insert(set["tag"].as_str().ok_or_else(bad)?.into()) {
                return Err(bad());
            }
            remote::validate(set)?;
        }
        let dns = dns::Config::parse(&v["dns"], &tags)?;
        for server in items(&v["dns"]["servers"]) {
            if let Some(o) = server.get("detour") {
                let refs = if server["type"] == "udp" {
                    items(&v["endpoints"])
                } else {
                    items(&v["outbounds"])
                };
                if !o.is_string() || !refs.iter().any(|v| v["tag"] == *o) {
                    return Err(bad());
                }
            }
        }
        for out in items(&v["outbounds"])
            .iter()
            .filter(|o| o["type"] == "direct")
        {
            fields(out, "type tag domain_resolver")?;
            // Direct sockets dial the original TUN IP. Validate resolver references
            // without issuing a redundant lookup for already resolved destinations.
            if let Some(reference) = out.get("domain_resolver") {
                let name = reference.as_str().ok_or_else(bad)?;
                if !items(&v["dns"]["servers"]).iter().any(|s| s["tag"] == name) {
                    return Err(invalid("Unknown direct outbound DNS resolver"));
                }
            }
        }
        let outs = items(&v["outbounds"]);
        let multi = outs.iter().filter(|x| x["type"] != "direct").count() > 1;
        let decision = |tag: &str| {
            if let Some(o) = items(&v["outbounds"]).iter().find(|o| o["tag"] == tag) {
                return Ok(if o["type"] == "direct" {
                    Decision::Direct
                } else if multi {
                    Decision::Via(outs.iter().position(|o| o["tag"] == tag).ok_or_else(bad)?)
                } else {
                    Decision::Gateway
                });
            }
            if items(&v["endpoints"]).iter().any(|e| e["tag"] == tag) {
                return Ok(Decision::Reject);
            }
            Err(bad())
        };
        let mut plan = Self {
            updates: Default::default(),
            paths: Default::default(),
            paused: Default::default(),
            sources,
            feeds,
            routes: vec![],
            dns,
            exclude,
            final_route: route["final"].as_str().map(decision).transpose()?,
            inbound: vec![],
            restricted: false,
        };
        for r in items(&route["rules"]) {
            if r.get("inbound").is_some() {
                fields(
                    r,
                    "inbound source_ip_cidr ip_cidr network port action outbound",
                )?;
                if !items(&v["endpoints"])
                    .iter()
                    .any(|ep| items(&r["inbound"]) == [ep["tag"].clone()])
                {
                    return Err(bad());
                }
                plan.restricted = true;
                if r["action"] == "reject" {
                    continue;
                }
                if r["action"] != "route"
                    || strings(&r["ip_cidr"])? != ["127.0.0.1/32"]
                    || decision(r["outbound"].as_str().ok_or_else(bad)?)? != Decision::Direct
                {
                    return Err(bad());
                }
                let ports = items(&r["port"])
                    .iter()
                    .map(|n| {
                        n.as_u64()
                            .and_then(|n| u16::try_from(n).ok())
                            .ok_or_else(bad)
                    })
                    .collect::<io::Result<_>>()?;
                plan.inbound.push((
                    nets(&r["source_ip_cidr"])?,
                    r["network"].as_str().ok_or_else(bad)?.into(),
                    ports,
                ));
                continue;
            }
            let action = match r["action"].as_str().unwrap_or("route") {
                "sniff" | "hijack-dns" => continue,
                "resolve" if r["server"] == "private-dns" => continue,
                "reject" => Decision::Reject,
                "route" => decision(r["outbound"].as_str().ok_or_else(bad)?)?,
                _ => return Err(bad()),
            };
            let m = Matcher::compile(r)?;
            m.check(&tags)?;
            plan.routes.push((m, action));
        }
        Ok(plan)
    }
    pub async fn load(&self, client: &Client) -> io::Result<Snapshot> {
        let mut sets = HashMap::new();
        let mut cache = Vec::new();
        for set in &self.sources {
            let tag = set["tag"].as_str().ok_or_else(bad)?;
            let (compiled, source) = if let Some(id) = set["http_client"].as_str() {
                // A feed can use its own service account. A failed path must
                // never fall back to another account or a direct connection.
                let path = self.paths.route(self.feeds[id])?;
                let source = self.paths.client(&path).await?;
                remote::fetch(&source, set).await?
            } else {
                remote::fetch(client, set).await?
            };
            sets.insert(tag.to_owned(), compiled);
            cache.push(source);
        }
        Ok(Snapshot(sets, Value::Array(cache)))
    }
    pub fn default_index(&self) -> usize {
        if let Some(Decision::Via(i)) = self.final_route {
            i
        } else {
            self.paths.default_index()
        }
    }
    pub fn decide(&self, s: &Snapshot, t: &Target) -> Option<Decision> {
        self.matched(s, t).or(self.final_route)
    }
    pub fn matched(&self, s: &Snapshot, t: &Target) -> Option<Decision> {
        let off = self.paused.read().unwrap();
        self.routes
            .iter()
            .enumerate()
            .find(|(i, (rule, _))| !off.contains(i) && rule.matches(t, &s.0))
            .map(|(_, (_, d))| *d)
    }
    pub fn change(&self, path: &str) -> io::Result<()> {
        let args = path.trim_start_matches('/').split('/').collect::<Vec<_>>();
        let index = |s: &str| s.parse::<usize>().map_err(|_| bad());
        match args.as_slice() {
            ["rules", "refresh"] => self.updates.request("manual"),
            ["rules", "test"] => self.paths.test.notify_one(),
            ["rules", "rule", i, on] => {
                let i = index(i)?;
                let (_, d) = self.routes.get(i).ok_or_else(bad)?;
                if *d == Decision::Reject {
                    return Err(bad());
                }
                let mut off = self.paused.write().unwrap();
                let changed = match *on {
                    "true" => off.remove(&i),
                    "false" => off.insert(i),
                    _ => return Err(bad()),
                };
                drop(off);
                if changed {
                    self.updates.request("rule")
                }
            }
            ["rules", "node", i, on] => {
                if self
                    .paths
                    .enable(index(i)?, on.parse().map_err(|_| bad())?)?
                {
                    self.updates.request("protocol")
                }
            }
            ["rules", "select", g, m] => {
                if self.paths.select(index(g)?, index(m)?)? {
                    self.updates.request("selection")
                }
            }
            _ => return Err(bad()),
        }
        Ok(())
    }
    pub fn report(&self) -> Value {
        let off = self.paused.read().unwrap();
        let rules=self.routes.iter().enumerate().map(|(i,(_,d))|serde_json::json!({"index":i,"action":format!("{d:?}"),"enabled":!off.contains(&i),"locked":*d==Decision::Reject})).collect::<Vec<_>>();
        drop(off);
        let feeds=self.sources.iter().filter(|s|s["type"]=="remote").map(|s|serde_json::json!({"tag":s["tag"],"update_interval":s["update_interval"],"http_client":s["http_client"]})).collect::<Vec<_>>();
        serde_json::json!({"feeds":feeds,"rules":rules,"outbounds":self.paths.report(),"refresh":self.updates.status(),"sets":self.sources.len(),"interval_seconds":900})
    }
}
pub struct Snapshot(Sets, pub Value);

impl Snapshot {
    pub fn len(&self) -> usize {
        self.0.len()
    }
}
impl Plan {
    pub fn allows(&self, flow: &packets::Flow) -> bool {
        !self.restricted
            || self.inbound.iter().any(|(sources, network, ports)| {
                matches!((flow.protocol, network.as_str()), (6, "tcp") | (17, "udp"))
                    && ports.contains(&flow.local)
                    && sources.iter().any(|n| n.contains(&IpAddr::V4(flow.peer)))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hickory_proto::{
        op::{Message, Query},
        rr::{Name, RecordType},
    };
    use serde_json::json;
    use std::io::Write;
    #[test]
    fn binary_sets_are_bounded_and_match_reference() {
        fn compressed(raw: &[u8]) -> Vec<u8> {
            let mut z = flate2::write::ZlibEncoder::new(
                b"SRS\x01".to_vec(),
                flate2::Compression::default(),
            );
            z.write_all(raw).unwrap();
            z.finish().unwrap()
        }
        let ip = "1.0.1.1".parse().unwrap();
        let mut raw = vec![1, 0, 2, 0, 1];
        raw.extend(2u64.to_be_bytes());
        raw.push(1);
        raw.extend(6u64.to_be_bytes());
        raw.extend([1, b'x', 4, 1, 3, b'^', b'y', b'$', 6, 1]);
        raw.extend(2u64.to_be_bytes());
        raw.extend([4, 1, 0, 1, 0, 4, 1, 0, 1, 255]);
        raw.push(16);
        raw.extend([0u8; 16]);
        raw.push(16);
        raw.extend([1u8; 16]);
        raw.extend([255, 0]);
        let g = srs::Geo::parse(&compressed(&raw)).unwrap();
        assert!(g.matches("", ip));
        for host in ["x", "y", "z"] {
            assert_eq!(g.matches(host, "8.8.8.8".parse().unwrap()), host != "z")
        }
        let set = Set::Geo(g);
        assert!(set.matches(&Target {
            name: "test",
            addr: "1.0.1.1:80".parse().unwrap(),
            network: "tcp",
            query: ""
        }));
        for bad in [
            vec![2, 0],
            vec![1, 0, 2, 1],
            vec![1, 0, 4, 0x81, 0x04],
            vec![1, 0, 6, 1, 0, 0, 0, 0, 0, 0, 0, 1, 1, 0],
            vec![
                1, 0, 6, 1, 0, 0, 0, 0, 0, 0, 0, 1, 4, 10, 0, 0, 2, 4, 10, 0, 0, 1,
            ],
            vec![1, 0, 6, 1, 0, 0, 0, 0, 0, 3, 0, 0],
            vec![1, 0, 8],
            vec![1, 0, 2, 0, 255],
            vec![1, 0, 4, 255, 255, 255, 255],
            vec![1, 0, 6, 3],
        ] {
            assert!(srs::Geo::parse(&compressed(&bad)).is_err())
        }
    }
    #[test]
    fn compare_external_srs() {
        let Some(root) = std::env::var_os("BIFROST_TEST_SRS") else {
            return;
        };
        for (file, host, ip) in [
            ("geosite-geolocation-cn", "www.alipay.com", "8.8.8.8"),
            ("geosite-geolocation-!cn", "www.google.com", "8.8.8.8"),
            ("geoip-cn", "", "223.5.5.5"),
        ] {
            let input = std::fs::read(Path::new(&root).join(format!("vpm-{file}.srs"))).unwrap();
            let g = srs::Geo::parse(&input).unwrap();
            assert!(g.matches(host, ip.parse().unwrap()), "{file}");
            assert!(!g.matches("not-real.example", "192.0.2.1".parse().unwrap()))
        }
    }
    #[test]
    fn exported_http_client_and_dns_defaults() {
        let mut value = json!({
            "outbounds":[{"type":"hysteria2","tag":"gateway"}],
            "http_clients":[{"tag":"rules","version":2,"detour":"gateway"}],
            "route":{"rule_set":[{"tag":"geo","type":"remote","http_client":"rules",
                "url":"https://raw.githubusercontent.com/SagerNet/sing-geoip/rule-set/geoip-cn.srs",
                "update_interval":"24h0m0s"}]}
        });
        assert!(Plan::parse(&value).is_ok());
        for version in [json!(3), json!("2"), json!(1), json!(null)] {
            value["http_clients"][0]["version"] = version;
            assert!(Plan::parse(&value).is_err());
        }
        value["http_clients"][0] = json!({"tag":"rules","detour":"gateway"});
        assert!(Plan::parse(&value).is_ok());
        value["dns"] = json!({"servers":[{"type":"fakeip","tag":"fake","inet4_range":"198.18.0.0/15","inet6_range":"2001:2::/48"},{"type":"local","tag":"real"}]});
        assert!(Plan::parse(&value).is_err());
        value["dns"]["final"] = json!("fake");
        assert!(Plan::parse(&value).is_err());
        value["dns"]["final"] = json!("real");
        assert!(Plan::parse(&value).is_ok());
    }
    #[test]
    fn profile_rules_and_dns() {
        let cfg = json!({
            "outbounds":[{"type":"direct","tag":"local"},{"type":"hysteria2","tag":"proxy"}],
            "route":{"final":"proxy","rule_set":[{"tag":"cn","type":"inline","rules":[{"domain_suffix":["example.cn"]},{"ip_cidr":["192.0.2.0/24"]}]},{"tag":"quic","type":"inline","rules":[{"domain":["q.example.cn"]}]}],
            "rules":[{"type":"logical","mode":"and","action":"reject","rules":[{"network":"udp","port":443,"rule_set":"cn"},{"rule_set":"quic","invert":true}]},{"rule_set":"cn","outbound":"local"}]},
            "dns":{"servers":[{"tag":"local","type":"local"},{"type":"fakeip","tag":"fake","inet4_range":"198.18.0.0/15","inet6_range":"2001:2::/48"},{"type":"https","tag":"global","server":"1.1.1.1","tls":{"server_name":"cloudflare-dns.com"},"detour":"proxy"}],"final":"global","rules":[{"query_type":"AAAA","action":"predefined","rcode":"NOERROR"},{"rule_set":"cn","server":"fake"}]}
        });
        let p = Plan::parse(&cfg).unwrap();
        let snap = Snapshot(
            p.sources
                .iter()
                .map(|s| {
                    (
                        s["tag"].as_str().unwrap().into(),
                        Set::source(&s["rules"]).unwrap(),
                    )
                })
                .collect(),
            Value::Null,
        );
        assert_eq!(snap.len(), 2);
        let unmatched = Target {
            name: "outside.test",
            network: "tcp",
            addr: "203.0.113.1:443".parse().unwrap(),
            query: "",
        };
        assert_eq!(p.matched(&snap, &unmatched), None);
        assert_eq!(p.decide(&snap, &unmatched), Some(Decision::Gateway));
        for (name, net, route) in [
            ("a.example.cn", "udp", Decision::Reject),
            ("a.example.cn", "tcp", Decision::Direct),
            ("q.example.cn", "udp", Decision::Direct),
            ("notexample.cn", "udp", Decision::Gateway),
        ] {
            assert_eq!(
                p.decide(
                    &snap,
                    &Target {
                        name,
                        network: net,
                        addr: "203.0.113.1:443".parse().unwrap(),
                        query: ""
                    }
                ),
                Some(route)
            )
        }
        assert_eq!(
            p.dns.select(&snap, "a.example.cn", "AAAA"),
            dns::Resolver::Empty
        );
        assert_eq!(
            p.dns.select(&snap, "a.example.cn", "A"),
            dns::Resolver::Fake
        );
        assert!(matches!(
            p.dns.select(&snap, "other", "A"),
            dns::Resolver::Https { proxy: true, .. }
        ));
        let cache = dns::Cache::default();
        for ty in [RecordType::A, RecordType::AAAA] {
            let mut q = Message::query();
            q.add_query(Query::query(Name::from_ascii("a.example.cn.").unwrap(), ty));
            for fake in [false, true, true] {
                let wire = cache.answer(&q, "a.example.cn", fake).unwrap();
                let reply = Message::from_vec(&wire).unwrap();
                assert_eq!(reply.answers.len(), usize::from(fake));
                cache.observe(&q, "a.example.cn", &wire).unwrap();
                if fake {
                    let ip = reply.answers[0].data.to_string().parse().unwrap();
                    assert!(dns::synthetic(ip));
                    assert_eq!(cache.lookup(ip).unwrap(), "a.example.cn")
                }
            }
        }
        for v in [
            json!({"script":"bad"}),
            json!({"experimental":{"clash_api":{}}}),
            json!({"dns":{"servers":[{"type":"foo","tag":"no"}]}}),
            json!({"route":{"rules":[{"rule_set":"missing","action":"reject"}]}}),
            json!({"route":{"rule_set":[{"tag":"x","type":"remote","url":"http://localhost/"}]}}),
        ] {
            assert!(Plan::parse(&v).is_err())
        }
    }
}
