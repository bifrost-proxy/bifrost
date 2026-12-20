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

mod snapshot;
use snapshot::Snapshot;

async fn download(client: &reqwest::Client, url: &str) -> Option<(Entries, Vec<u8>)> {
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
    let entries = Entries::parse(std::str::from_utf8(&data).ok()?)?;
    Some((entries, data))
}

// Don't leave a brand-new instance blocked for the full refresh interval
// after a transient startup outage. Respect shorter loopback intervals.
fn refresh_delay(every: u64, missing: bool, failures: u32) -> Duration {
    Duration::from_secs(if missing {
        every.min((5u64 << failures.min(4)).min(60))
    } else {
        every
    })
}

async fn refresh(
    name: String,
    url: String,
    every: u64,
    set: Set,
    publication: Arc<RwLock<()>>,
    cache: Option<Arc<Snapshot>>,
) {
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    else {
        return;
    };
    let mut version = 0u64;
    let mut failures = 0u32;
    let mut saved: Option<Vec<u8>> = None;
    loop {
        if let Some((entries, data)) = download(&client, &url).await {
            if let Some(cache) = cache.clone() {
                let fingerprint = ring::digest::digest(&ring::digest::SHA256, &data);
                if saved.as_deref() != Some(fingerprint.as_ref()) {
                    match tokio::task::spawn_blocking(move || cache.save(&data)).await {
                        Ok(Ok(())) => saved = Some(fingerprint.as_ref().to_vec()),
                        _ => tracing::warn!(%name, "route set snapshot write failed"),
                    }
                }
            }
            failures = 0;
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
            let delay = refresh_delay(every, set.0.read().is_none(), failures);
            failures = failures.saturating_add(1);
            tracing::warn!(%name, version, retry_secs=delay.as_secs(), "route set refresh failed; retaining last valid version");
            tokio::time::sleep(delay).await;
            continue;
        }
        tokio::time::sleep(Duration::from_secs(every)).await;
    }
}

mod selection;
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

pub(super) struct Book {
    name_independent_route: bool,
    core: CoreRulesResolver,
    pub features: NetworkFeatures,
    sources: HashMap<String, (String, Set)>,
    required: Vec<Set>,
    publication: Arc<RwLock<()>>,
    groups: HashMap<String, Arc<selection::Pool>>,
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
        data_dir: Option<&std::path::Path>,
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
            let cache = data_dir.map(|dir| Arc::new(Snapshot::new(dir, &name, url)));
            let snapshot = previous
                .and_then(|p| p.sources.get(&name))
                .filter(|(src, _)| src == url)
                .and_then(|(_, s)| s.0.read().clone())
                .or_else(|| {
                    let restored = cache.as_ref()?.load()?;
                    tracing::info!(%name, "route set restored from disk");
                    Some(Arc::new(restored))
                });
            let set = Set(Arc::new(RwLock::new(snapshot)));
            if subscribe {
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    jobs.push(rt.spawn(refresh(
                        name.clone(),
                        url.into(),
                        every.parse().unwrap_or(3600),
                        set.clone(),
                        publication.clone(),
                        cache,
                    )));
                }
            }
            sources.insert(name, (url.to_string(), set));
        }
        let mut groups = HashMap::new();
        for (name, nodes) in nodes {
            let bounded = nodes.len() <= 32;
            let choice = selection::Pool::new(name.clone(), nodes, auto);
            if auto && bounded {
                if let Some(previous) = previous.and_then(|p| p.groups.get(&name)) {
                    choice.inherit(previous);
                }
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    jobs.push(rt.spawn(choice.clone().run()));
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
        // Compute this once per publication, under the same snapshot used by
        // CONNECT resolution. An unmatched IP alone proves nothing about a name.
        let name_independent_route = !rules.iter().any(|r| {
            !r.is_disabled()
                && matches!(
                    r.protocol,
                    Protocol::Host
                        | Protocol::XHost
                        | Protocol::Http
                        | Protocol::Https
                        | Protocol::Ws
                        | Protocol::Wss
                        | Protocol::Tunnel
                        | Protocol::Proxy
                        | Protocol::Select
                        | Protocol::Pac
                )
        });
        let mut core = CoreRulesResolver::new(rules).with_values(values);
        if !required.is_empty() {
            core = core.disable_cache();
        }
        Self {
            name_independent_route,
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
        result.name_independent_route = self.name_independent_route;
        result.subscription_unavailable |= self.required.iter().any(|set| set.0.read().is_none());
        result.route_unavailable |= result.subscription_unavailable;
        if let Some(group) = result
            .proxy
            .as_deref()
            .and_then(|v| v.strip_prefix("select://"))
        {
            let choice = self.groups.get(group).and_then(|pool| pool.read());
            result.route_unavailable |= choice.is_none();
            let (proxy, feedback) = choice.unzip();
            result.proxy = proxy;
            result.upstream_feedback = feedback.flatten();
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bifrost_core::rule::parse_rules;

    #[test]
    fn only_cold_subscription_failures_retry_early() {
        assert_eq!(refresh_delay(3600, false, 0).as_secs(), 3600);
        assert_eq!(refresh_delay(2, true, 0).as_secs(), 2);
        for (i, seconds) in [5, 10, 20, 40, 60, 60].into_iter().enumerate() {
            assert_eq!(refresh_delay(3600, true, i as u32).as_secs(), seconds);
        }
    }

    #[tokio::test]
    async fn persistent_listener_publishes_and_reopens_a_verified_list_offline() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let temp = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let text =
            format!("world subscribe://http://{addr}/set|2\nset://world proxy://exit.test:88");
        let open = |rules: &str| {
            DynamicRulesResolver::with_data_dir(
                vec![],
                parse_rules(rules).unwrap(),
                HashMap::new(),
                Some(temp.path().into()),
            )
        };
        let live = open(&text);
        let (mut stream, _) = listener.accept().await.unwrap();
        drop(listener);
        let mut buf = [0; 1024];
        assert!(stream.read(&mut buf).await.unwrap() > 0);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\none.test")
            .await
            .unwrap();
        let query = |resolver: &DynamicRulesResolver| resolver.resolve("http://one.test/", "GET");
        tokio::time::timeout(Duration::from_secs(4), async {
            while query(&live).route_unavailable {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        drop(live);
        let offline = open(&format!("disable://subscription\n{text}"));
        assert_eq!(query(&offline).proxy.as_deref(), Some("exit.test:88"));
        assert!(
            !offline
                .resolve("http://other.test/", "GET")
                .route_unavailable
        );
        assert!(query(&open(&text.replace("/set|", "/other|"))).route_unavailable);
    }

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
            let book = Book::new(
                parse_rules(&declarations).unwrap(),
                HashMap::new(),
                None,
                None,
            );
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
    fn temporary_listener_inherits_defaults_without_publishing_its_rule() {
        use bifrost_storage::{AttributionSettings, AttributionSource, ProcessAttribution};
        let settings = Arc::new(AttributionSettings::new(ProcessAttribution::PolicyOnly));
        let _main = DynamicRulesResolver::new(
            vec![],
            parse_rules("enable://processInfo").unwrap(),
            HashMap::new(),
        )
        .with_attribution(settings.clone());
        let temp = DynamicRulesResolver::new(vec![], vec![], HashMap::new())
            .with_attribution_defaults(settings.clone());
        assert_eq!(temp.network_features().process_info, Some(false));
        settings.initialize(Some(ProcessAttribution::Full), Some("policy-only"));
        assert_eq!(
            temp.network_features().process_info,
            Some(AttributionSettings::SUPPORTED)
        );
        temp.update_stored_rules(
            parse_rules("disable://processInfo").unwrap(),
            HashMap::new(),
        );
        assert_eq!(temp.network_features().process_info, Some(false));
        if AttributionSettings::SUPPORTED {
            assert!(matches!(
                settings.status(),
                (ProcessAttribution::Full, AttributionSource::Rule)
            ));
        }
        temp.update_stored_rules(vec![], HashMap::new());
        assert_eq!(
            temp.network_features().process_info,
            Some(AttributionSettings::SUPPORTED)
        );
    }

    #[test]
    fn connect_name_dependency_follows_the_published_book() {
        let resolver = DynamicRulesResolver::new(vec![], vec![], HashMap::new());
        let independent = || {
            resolver
                .resolve("https://127.0.0.1:443/", "CONNECT")
                .name_independent_route
        };
        assert!(independent());
        for rule in [
            "route.test host://127.0.0.1:8888",
            "route.test proxy://127.0.0.1:9999",
            "route.test select://local",
        ] {
            resolver.update_stored_rules(parse_rules(rule).unwrap(), HashMap::new());
            assert!(!independent());
            resolver.update_stored_rules(vec![], HashMap::new());
            assert!(independent());
        }
        resolver.update_stored_rules(parse_rules("enable://sniff").unwrap(), HashMap::new());
        assert!(independent());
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
        assert!(query().subscription_unavailable);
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
            parse_rules(&format!("{text}\ndisable://processInfo")).unwrap(),
            HashMap::new(),
        );
        // No yield to the freshly started worker: the old choice must already be live.
        assert_eq!(query("zone.test").proxy.as_deref(), Some(endpoint.as_str()));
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
