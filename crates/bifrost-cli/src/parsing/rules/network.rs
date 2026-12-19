//! Per-listener state. A refresh only publishes completely parsed data.
//! Neither downloaded text nor health-check results can add a proxy rule.
use super::*;
use bifrost_core::matcher::{MatchResult, Matcher};
use bifrost_proxy::NetworkFeatures;
use ipnet::IpNet;
use std::{
    collections::HashSet,
    net::IpAddr,
    time::{Duration, Instant},
};
use tokio::task::JoinHandle;

const LIMIT: usize = 4 * 1024 * 1024;

#[derive(Default)]
struct Entries {
    names: HashSet<String>,
    suffixes: HashSet<String>,
    nets: HashSet<IpNet>,
}

impl Entries {
    fn parse(text: &str) -> Option<Self> {
        let mut set = Self::default();
        let mut count = 0;
        for row in text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
        {
            count += 1;
            if count > 100_000 {
                return None;
            }
            if let Ok(net) = row.parse::<IpNet>() {
                set.nets.insert(net.trunc());
            } else if let Ok(ip) = row.parse::<IpAddr>() {
                set.nets.insert(ip.into());
            } else {
                let with_root = row.starts_with('.');
                let raw = row
                    .strip_prefix("*.")
                    .or_else(|| row.strip_prefix('.'))
                    .unwrap_or(row);
                let name = raw.trim_end_matches('.').to_ascii_lowercase();
                if name.len() > 253
                    || !name.contains('.')
                    || name
                        .split('.')
                        .all(|l| l.bytes().all(|c| c.is_ascii_digit()))
                    || !name.split('.').all(|l| {
                        (1..=63).contains(&l.len())
                            && !l.starts_with('-')
                            && !l.ends_with('-')
                            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    })
                {
                    return None;
                }
                if raw == row || with_root {
                    set.names.insert(name.clone());
                }
                if raw != row {
                    set.suffixes.insert(name);
                }
            }
        }
        (count > 0).then_some(set)
    }

    fn contains(&self, host: &str) -> bool {
        let host = if let Some(rest) = host.strip_prefix('[') {
            rest.split(']').next().unwrap_or(rest)
        } else if host.matches(':').count() == 1 {
            host.split(':').next().unwrap_or(host)
        } else {
            host
        };
        if let Ok(ip) = host.parse::<IpAddr>() {
            let mut n = IpNet::from(ip);
            loop {
                if self.nets.contains(&n) {
                    return true;
                }
                let Some(parent) = n.supernet() else {
                    return false;
                };
                n = parent;
            }
        }
        let name = host.trim_end_matches('.').to_ascii_lowercase();
        self.names.contains(&name)
            || name
                .match_indices('.')
                .any(|(i, _)| self.suffixes.contains(&name[i + 1..]))
    }
}

#[derive(Clone, Default)]
struct Set(Arc<RwLock<Option<Arc<Entries>>>>);
impl Matcher for Set {
    fn matches(&self, _: &str, host: &str, _: &str) -> MatchResult {
        if self.0.read().as_ref().is_some_and(|e| e.contains(host)) {
            MatchResult::matched()
        } else {
            MatchResult::not_matched()
        }
    }
    fn is_negated(&self) -> bool {
        false
    }
    // Between the catch-all (*) and explicit domain wildcards.
    fn priority(&self) -> i32 {
        45
    }
}

async fn download(client: &reqwest::Client, url: &str) -> Option<Entries> {
    let mut response = client.get(url).send().await.ok()?;
    if response.status() != reqwest::StatusCode::OK
        || response.content_length().is_some_and(|n| n > LIMIT as u64)
    {
        return None;
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if data.len() + chunk.len() > LIMIT {
            return None;
        }
        data.extend_from_slice(&chunk);
    }
    Entries::parse(std::str::from_utf8(&data).ok()?)
}

async fn refresh(name: String, url: String, every: u64, set: Set, publication: Arc<RwLock<()>>) {
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    else {
        return;
    };
    let mut version = 0u64;
    loop {
        if let Some(entries) = download(&client, &url).await {
            version += 1;
            let domains = entries.names.len();
            let networks = entries.nets.len();
            let suffixes = entries.suffixes.len();
            {
                let _publish = publication.write();
                *set.0.write() = Some(Arc::new(entries));
            }
            tracing::info!(%name,version,domains,networks,suffixes,"route set published");
        } else {
            tracing::warn!(%name,version,"route set refresh failed; retaining last valid version");
        }
        tokio::time::sleep(Duration::from_secs(every)).await;
    }
}

type Choice = Arc<RwLock<Option<String>>>;
async fn probe(endpoint: &str) -> Option<Duration> {
    let url = Url::parse(endpoint).ok()?;
    let host = url.host_str()?.trim_matches(['[', ']']);
    let start = Instant::now();
    let addr = (host, url.port_or_known_default()?);
    tokio::time::timeout(Duration::from_secs(2), tokio::net::TcpStream::connect(addr))
        .await
        .ok()?
        .ok()?;
    Some(start.elapsed())
}

async fn choose(name: String, nodes: Vec<String>, choice: Choice) {
    loop {
        let mut probes = tokio::task::JoinSet::new();
        for (i, endpoint) in nodes.iter().cloned().enumerate() {
            probes.spawn(async move { Some((probe(&endpoint).await?, i)) });
        }
        let mut available = Vec::new();
        while let Some(result) = probes.join_next().await {
            if let Ok(Some(sample)) = result {
                available.push(sample);
            }
        }
        available.sort_unstable();
        let mut best = available.first().copied();
        if let Some((latency, _)) = best {
            // Retain the current choice for small timing variations.
            let current = choice.read();
            if let Some(sample) = available.iter().find(|(d, i)| {
                current.as_ref() == Some(&nodes[*i]) && *d <= latency + Duration::from_millis(10)
            }) {
                best = Some(*sample);
            }
        }
        let next = best.map(|(_, i)| nodes[i].clone());
        if *choice.read() != next {
            tracing::info!(%name,node=?best.map(|(_,i)|i),rtt_ms=?best.map(|(d,_)|d.as_millis()),"upstream selection changed");
            *choice.write() = next;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

pub(super) struct Book {
    core: CoreRulesResolver,
    pub features: NetworkFeatures,
    sources: HashMap<String, (String, Set)>,
    required: Vec<Set>,
    publication: Arc<RwLock<()>>,
    groups: HashMap<String, Choice>,
    jobs: Vec<JoinHandle<()>>,
}
impl std::ops::Deref for Book {
    type Target = CoreRulesResolver;
    fn deref(&self) -> &Self::Target {
        &self.core
    }
}
impl Drop for Book {
    fn drop(&mut self) {
        for job in &self.jobs {
            job.abort();
        }
    }
}

impl Book {
    pub fn new(
        mut rules: Vec<Rule>,
        values: HashMap<String, String>,
        previous: Option<&Self>,
    ) -> Self {
        let mut features = NetworkFeatures::default();
        let mut auto = true;
        let mut subscribe = true;
        let mut configs = HashMap::new();
        let mut nodes: HashMap<String, Vec<String>> = HashMap::new();
        for r in rules.iter().filter(|r| !r.is_disabled()) {
            match r.protocol {
                Protocol::Enable | Protocol::Disable => {
                    let on = r.protocol == Protocol::Enable;
                    for op in r.value.split([',', '|']) {
                        match op {
                            "sniff" => features.sniff = Some(on),
                            "processInfo" => features.process_info = Some(on),
                            "autoSelect" => auto = on,
                            "subscription" => subscribe = on,
                            _ => {}
                        }
                    }
                }
                Protocol::Subscribe => {
                    configs.insert(r.pattern.clone(), r.value.clone());
                }
                Protocol::Node => {
                    nodes
                        .entry(r.pattern.clone())
                        .or_default()
                        .push(r.value.clone());
                }
                _ => {}
            }
        }
        rules.retain(|r| {
            !matches!(
                r.protocol,
                Protocol::Enable | Protocol::Disable | Protocol::Node | Protocol::Subscribe
            )
        });
        let mut jobs = Vec::new();
        let mut sources = HashMap::new();
        let publication = Arc::new(RwLock::new(()));
        for (name, spec) in configs {
            let (url, every) = spec.rsplit_once('|').unwrap_or((&spec, "3600"));
            let snapshot = previous
                .and_then(|p| p.sources.get(&name))
                .filter(|(src, _)| src == url)
                .and_then(|(_, s)| s.0.read().clone());
            let set = Set(Arc::new(RwLock::new(snapshot)));
            if subscribe {
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    jobs.push(rt.spawn(refresh(
                        name.clone(),
                        url.into(),
                        every.parse().unwrap_or(3600),
                        set.clone(),
                        publication.clone(),
                    )));
                }
            }
            sources.insert(name, (url.to_string(), set));
        }
        let mut groups = HashMap::new();
        for (name, nodes) in nodes {
            let choice = Choice::default();
            if !auto {
                *choice.write() = nodes.first().cloned();
            } else if nodes.len() <= 32 {
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    jobs.push(rt.spawn(choose(name.clone(), nodes, choice.clone())));
                }
            }
            groups.insert(name, choice);
        }
        let mut required = Vec::new();
        for r in rules.iter_mut().filter(|r| !r.is_disabled()) {
            if let Some(name) = r.pattern.strip_prefix("set://") {
                let set = sources
                    .get(name)
                    .map(|(_, s)| s.clone())
                    .unwrap_or_default();
                r.matcher = Arc::new(set.clone());
                required.push(set);
            }
        }
        let mut core = CoreRulesResolver::new(rules).with_values(values);
        if !required.is_empty() {
            core = core.disable_cache();
        }
        Self {
            core,
            features,
            sources,
            required,
            groups,
            jobs,
            publication,
        }
    }

    pub fn evaluate(&self, resolve: impl FnOnce() -> ProxyResolvedRules) -> ProxyResolvedRules {
        // Keep all references in a single request on one published version.
        let _reading = (!self.required.is_empty()).then(|| self.publication.read());
        let mut result = resolve();
        result.route_unavailable |= self.required.iter().any(|set| set.0.read().is_none());
        if let Some(group) = result
            .proxy
            .as_deref()
            .and_then(|v| v.strip_prefix("select://"))
        {
            let proxy = self
                .groups
                .get(group)
                .and_then(|choice| choice.read().clone());
            result.route_unavailable |= proxy.is_none();
            result.proxy = proxy;
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bifrost_core::rule::parse_rules;

    #[test]
    fn restricted_data_never_becomes_an_operation() {
        let set = Entries::parse(
            "# v1\nExample.ORG\n*.abc.example\n.root.test\n10.1.0.1/16\n2001:db8::/32\n127.0.0.1",
        )
        .unwrap();
        for name in [
            "example.ORG.",
            "a.abc.example",
            "root.test",
            "a.b.root.test",
            "10.1.2.3",
            "[2001:db8::1]",
            "[2001:db8::3]:80",
            "10.1.2.3:8080",
            "127.0.0.1",
        ] {
            assert!(set.contains(name), "{name}");
        }
        for name in [
            "sub.example.org",
            "abc.example",
            "aroot.test",
            "10.2.0.1",
            "::1",
        ] {
            assert!(!set.contains(name), "{name}");
        }
        for entry in [
            "",
            "# only",
            "*",
            "a.test\nb.test proxy://bad",
            "bad..example",
            "1.2.3.256",
            "1.2.3.4/35",
            "-x.test",
            "x_.test",
        ] {
            assert!(Entries::parse(entry).is_none(), "{entry}");
        }
    }

    #[tokio::test]
    async fn standalone_switches_override_per_feature_in_source_order() {
        // The current-thread runtime won't poll any refresh jobs before Book drops.
        for (first, last, enabled) in [("disable", "enable", true), ("enable", "disable", false)] {
            let declarations = format!(
                "{first}://processInfo,sniff,subscription,autoSelect\n\
                 {last}://processInfo|autoSelect\n\
                 # {first}://processInfo\n\
                 geo subscribe://http://127.0.0.1:8111/list|60\n\
                 west node://http://127.0.0.1:8123"
            );
            let book = Book::new(parse_rules(&declarations).unwrap(), HashMap::new(), None);
            assert!(book.rules().is_empty());
            assert_eq!(book.features.process_info, Some(enabled));
            assert_eq!(book.features.sniff, Some(!enabled));
            assert_eq!(book.groups["west"].read().is_none(), enabled);
            assert_eq!(book.jobs.len(), 1, "only one of subscription or autoSelect");
        }
    }

    #[test]
    fn process_attribution_uses_the_last_global_declaration_then_live_default() {
        use bifrost_storage::{AttributionSettings, AttributionSource, ProcessAttribution};
        let defaults = Arc::new(AttributionSettings::new(ProcessAttribution::PolicyOnly));
        let resolver = DynamicRulesResolver::new(vec![], vec![], HashMap::new())
            .with_attribution(defaults.clone());
        for (text, expected) in [
            ("disable://processInfo\nenable://processInfo", true),
            ("enable://processInfo\ndisable://processInfo", false),
            ("enable://processInfo\n# disable://processInfo", true),
            ("", false),
        ] {
            resolver.update_stored_rules(parse_rules(text).unwrap(), HashMap::new());
            assert_eq!(
                resolver.network_features().process_info,
                Some(expected && AttributionSettings::SUPPORTED)
            );
            if AttributionSettings::SUPPORTED {
                assert_eq!(
                    matches!(defaults.status().1, AttributionSource::Rule),
                    !text.is_empty()
                );
            }
            assert!(resolver.inner.read().rules().is_empty());
        }
    }

    #[test]
    fn switch_reload_and_fixed_selection_are_scoped_to_one_resolver() {
        let resolver = DynamicRulesResolver::new(
            parse_rules("enable://sniff,processInfo").unwrap(),
            vec![],
            HashMap::new(),
        );
        assert_eq!(resolver.network_features().sniff, Some(true));
        resolver.update_stored_rules(parse_rules("disable://processInfo,autoSelect\nwest node://http://127.0.0.1:8123\nwest node://http://127.0.0.1:8124\n*.example select://west\ninvalid.test select://missing").unwrap(),HashMap::new());
        assert_eq!(resolver.network_features().process_info, Some(false));
        assert_eq!(
            resolver
                .resolve("https://a.example/", "CONNECT")
                .proxy
                .as_deref(),
            Some("http://127.0.0.1:8123")
        );
        assert!(
            resolver
                .resolve("http://invalid.test/", "GET")
                .route_unavailable
        );
        assert!(resolver
            .resolve("http://other.test/", "GET")
            .proxy
            .is_none());
        resolver.update_stored_rules(vec![], HashMap::new());
        assert_eq!(resolver.network_features().process_info, Some(true));
        assert!(resolver.resolve("http://a.example/", "GET").proxy.is_none());
    }

    #[tokio::test]
    async fn matching_uses_the_current_set_and_retains_only_the_same_source() {
        let text = "geo subscribe://http://127.0.0.1:1/list|2\nset://geo dns://127.0.0.1:5353";
        let r = DynamicRulesResolver::new(vec![], parse_rules(text).unwrap(), HashMap::new());
        let query = || r.resolve("http://a.example:8080/", "GET");
        assert!(query().route_unavailable);
        let set = r.inner.read().sources["geo"].1.clone();
        *set.0.write() = Entries::parse("a.example").map(Arc::new);
        assert_eq!(query().dns_servers, ["127.0.0.1:5353"]);
        *set.0.write() = Entries::parse("b.example").map(Arc::new);
        assert!(query().dns_servers.is_empty());
        r.update_stored_rules(parse_rules(text).unwrap(), HashMap::new());
        assert!(!query().route_unavailable);
        r.update_stored_rules(
            parse_rules(&text.replace("/list", "/other")).unwrap(),
            HashMap::new(),
        );
        assert!(query().route_unavailable);
    }

    #[tokio::test]
    async fn subscription_and_health_worker_publish_without_overriding_specific_rules() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
            time::{sleep, timeout},
        };
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        let node = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", node.local_addr().unwrap());
        let source = tokio::spawn(async move {
            let (mut client, _) = server.accept().await.unwrap();
            let mut data = [0; 1024];
            let n = client.read(&mut data).await.unwrap();
            assert!(data[..n].starts_with(b"GET /list "));
            client
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n.zone.test",
                )
                .await
                .unwrap();
        });
        let text=format!("enable://subscription,autoSelect\ngeo subscribe://http://{addr}/list|2\ngrp node://{endpoint}\n* proxy://default.test:90\nset://geo select://grp\nfixed.zone.test proxy://fixed.test:91");
        let resolver =
            DynamicRulesResolver::new(vec![], parse_rules(&text).unwrap(), HashMap::new());
        let query = |domain: &str| resolver.resolve(&format!("https://{domain}/"), "GET");
        timeout(Duration::from_secs(4), async {
            source.await.unwrap();
            node.accept().await.unwrap();
            while query("zone.test").route_unavailable {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            query("outside.test").proxy.as_deref(),
            Some("default.test:90")
        );
        assert_eq!(
            query("a.zone.test").proxy.as_deref(),
            Some(endpoint.as_str())
        );
        assert_eq!(
            query("fixed.zone.test").proxy.as_deref(),
            Some("fixed.test:91")
        );
        resolver.update_stored_rules(
            parse_rules(&format!("{text}\ndisable://subscription,autoSelect")).unwrap(),
            HashMap::new(),
        );
        assert!(resolver.inner.read().jobs.is_empty());
        let response = resolver.resolve_with_response_context(
            "https://zone.test/",
            "GET",
            &HashMap::new(),
            &HashMap::new(),
            200,
            &HashMap::new(),
        );
        assert!(!response.route_unavailable);
        assert_eq!(query("zone.test").proxy.as_deref(), Some(endpoint.as_str()));
        drop(node);
        assert!(probe(&endpoint).await.is_none());
        assert!(probe("invalid").await.is_none());
        assert!(download(&reqwest::Client::new(), "not a URL")
            .await
            .is_none());
    }

    #[tokio::test]
    async fn subscription_http_errors_do_not_replace_a_published_version() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        for response in [
            "HTTP/1.1 302 Found\r\nLocation: /elsewhere\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 5000000\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n*",
        ] {
            let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/list", server.local_addr().unwrap());
            let serve = async {
                let (mut sock, _) = server.accept().await.unwrap();
                let mut data = [0; 1024];
                assert!(sock.read(&mut data).await.unwrap() > 0);
                sock.write_all(response.as_bytes()).await.unwrap();
            };
            let (result, _) = tokio::join!(download(&client, &url), serve);
            assert!(result.is_none());
        }
    }
}
