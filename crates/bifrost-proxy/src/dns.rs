use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bifrost_core::{BifrostError, Result};
use hickory_resolver::config::{ConnectionConfig, NameServerConfig, ResolverConfig, ResolverOpts};
use hickory_resolver::net::runtime::TokioRuntimeProvider;
use hickory_resolver::TokioResolver;
use tokio::sync::RwLock;
use tracing::{debug, info, instrument, warn};

const DEFAULT_CACHE_TTL_SECS: u64 = 300;
const DEFAULT_CACHE_CAPACITY: usize = 1000;

#[derive(Debug, Clone)]
struct DnsCacheEntry {
    ips: Vec<IpAddr>,
    expires_at: Instant,
}

impl DnsCacheEntry {
    fn new(ips: Vec<IpAddr>, ttl: Duration) -> Self {
        Self {
            ips,
            expires_at: Instant::now() + ttl,
        }
    }

    fn is_expired(&self) -> bool {
        Instant::now() >= self.expires_at
    }
}

pub struct DnsCache {
    entries: RwLock<HashMap<String, DnsCacheEntry>>,
    ttl: Duration,
    capacity: usize,
}

impl DnsCache {
    pub fn new(ttl_secs: u64, capacity: usize) -> Self {
        Self {
            entries: RwLock::new(HashMap::new()),
            ttl: Duration::from_secs(ttl_secs),
            capacity,
        }
    }

    fn make_key(host: &str, server: &str) -> String {
        format!("{}@{}", host, server)
    }

    pub async fn get(&self, host: &str, server: &str) -> Option<IpAddr> {
        self.get_all(host, server).await?.first().copied()
    }
    async fn get_all(&self, host: &str, server: &str) -> Option<Vec<IpAddr>> {
        self.entries
            .read()
            .await
            .get(&Self::make_key(host, server))
            .filter(|e| !e.is_expired())
            .map(|e| e.ips.clone())
    }
    pub async fn put(&self, host: &str, server: &str, ip: IpAddr) {
        self.put_all(host, server, vec![ip], self.ttl).await;
    }
    async fn put_all(&self, host: &str, server: &str, ips: Vec<IpAddr>, ttl: Duration) {
        let key = Self::make_key(host, server);
        let mut entries = self.entries.write().await;
        if entries.len() >= self.capacity && !entries.contains_key(&key) {
            self.evict_expired_or_oldest(&mut entries);
        }
        entries.insert(key, DnsCacheEntry::new(ips, ttl.min(self.ttl)));
    }

    fn evict_expired_or_oldest(&self, entries: &mut HashMap<String, DnsCacheEntry>) {
        let expired_keys: Vec<String> = entries
            .iter()
            .filter(|(_, v)| v.is_expired())
            .map(|(k, _)| k.clone())
            .collect();

        if !expired_keys.is_empty() {
            for key in expired_keys {
                entries.remove(&key);
            }
            debug!(
                target: "bifrost_proxy::dns",
                "Evicted expired DNS cache entries"
            );
            return;
        }

        if let Some((oldest_key, _)) = entries
            .iter()
            .min_by_key(|(_, v)| v.expires_at)
            .map(|(k, v)| (k.clone(), v.clone()))
        {
            entries.remove(&oldest_key);
            debug!(
                target: "bifrost_proxy::dns",
                key = %oldest_key,
                "Evicted oldest DNS cache entry"
            );
        }
    }

    pub async fn clear(&self) {
        let mut entries = self.entries.write().await;
        entries.clear();
        debug!(
            target: "bifrost_proxy::dns",
            "DNS cache cleared"
        );
    }

    pub async fn len(&self) -> usize {
        self.entries.read().await.len()
    }

    pub async fn is_empty(&self) -> bool {
        self.entries.read().await.is_empty()
    }

    pub async fn stats(&self) -> DnsCacheStats {
        let entries = self.entries.read().await;
        let total = entries.len();
        let expired = entries.values().filter(|e| e.is_expired()).count();
        DnsCacheStats {
            total_entries: total,
            expired_entries: expired,
            capacity: self.capacity,
            ttl_secs: self.ttl.as_secs(),
        }
    }
}

impl Default for DnsCache {
    fn default() -> Self {
        Self::new(DEFAULT_CACHE_TTL_SECS, DEFAULT_CACHE_CAPACITY)
    }
}

#[derive(Debug, Clone)]
pub struct DnsCacheStats {
    pub total_entries: usize,
    pub expired_entries: usize,
    pub capacity: usize,
    pub ttl_secs: u64,
}

pub use bifrost_core::dns_endpoint::DnsServerType;

fn dns_connection(endpoint: DnsServerType) -> Result<(SocketAddr, ConnectionConfig)> {
    use DnsServerType::*;
    let (addr, mut config) = match endpoint {
        Standard { addr } => (addr, ConnectionConfig::udp()),
        Tcp { addr } => (addr, ConnectionConfig::tcp()),
        DoT { addr, hostname } => (addr, ConnectionConfig::tls(hostname.into())),
        #[cfg(feature = "http3")]
        Quic { addr, hostname } => (addr, ConnectionConfig::quic(hostname.into())),
        #[cfg(not(feature = "http3"))]
        Quic { .. } | H3 { .. } => {
            return Err(BifrostError::Config(
                "DNS over QUIC requires the http3 build feature".into(),
            ))
        }
        DoH { url } => {
            let (name, addr, path) = DnsServerType::https_target(&url)?;
            (
                addr,
                ConnectionConfig::https(name.into(), Some(path.into())),
            )
        }
        #[cfg(feature = "http3")]
        H3 { url } => {
            let (name, addr, path) = DnsServerType::https_target(&url)?;
            (addr, ConnectionConfig::h3(name.into(), Some(path.into())))
        }
    };
    config.port = addr.port();
    Ok((addr, config))
}

// Scope the reservation to the policy authority of this proxy instance.
pub(crate) fn private_reserved(state: Option<&crate::runtime::ProxyRuntime>) -> bool {
    state.is_some_and(|state| state.policies.devices.private_network_reserved())
}

pub(crate) fn is_private_overlay_host(host: &str) -> bool {
    let normalized = host
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if normalized == "bifrost.internal" || normalized.ends_with(".bifrost.internal") {
        return true;
    }
    match normalized.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => ip.octets()[..3] == [10, 77, 0],
        Ok(IpAddr::V6(ip)) => ip
            .to_ipv4_mapped()
            .is_some_and(|ip| ip.octets()[..3] == [10, 77, 0]),
        Err(_) => false,
    }
}

pub(crate) fn guard_host(reserved: bool, host: &str) -> std::io::Result<()> {
    if reserved && is_private_overlay_host(host) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "private overlay requires authenticated ingress",
        ));
    }
    Ok(())
}

pub(crate) fn guard_addresses(reserved: bool, addresses: &[SocketAddr]) -> std::io::Result<()> {
    if !reserved {
        return Ok(());
    }
    for address in addresses {
        guard_host(reserved, &address.ip().to_string())?;
    }
    Ok(())
}

pub(crate) async fn guarded_os_addrs(
    reserved: bool,
    host: &str,
    port: u16,
) -> std::io::Result<Vec<SocketAddr>> {
    guard_host(reserved, host)?;
    let addresses: Vec<_> = tokio::net::lookup_host((host.trim_matches(['[', ']']), port))
        .await?
        .collect();
    guard_addresses(reserved, &addresses)?;
    Ok(addresses)
}

pub(crate) async fn connect_direct(
    host: &str,
    port: u16,
    dns: Option<&DnsResolver>,
    servers: &[String],
) -> std::io::Result<tokio::net::TcpStream> {
    use crate::utils::upstream_stability::connect_tcp;
    let host = host.trim_matches(['[', ']']);
    let reserved = dns.is_some_and(DnsResolver::private_reserved);
    guard_host(reserved, host)?;
    if servers.is_empty() || host.parse::<IpAddr>().is_ok() {
        if reserved {
            return race_addresses(guarded_os_addrs(true, host, port).await?).await;
        }
        return connect_tcp((host, port)).await;
    }
    let dns = dns.ok_or_else(|| std::io::Error::other("missing configured DNS resolver"))?;
    let addresses = dns.resolve_addrs(host, port, servers).await?;
    race_addresses(addresses).await
}

// A non-responsive first family must not stall the other. Only the winning
// TCP socket leaves this function, so no application bytes can be duplicated.
pub(crate) fn order_race_addresses(addresses: &mut [SocketAddr], prefer_ipv4: bool) {
    let Some(first) = addresses.first().copied() else {
        return;
    };
    if prefer_ipv4 && first.is_ipv6() {
        if let Some(i) = addresses.iter().position(SocketAddr::is_ipv4) {
            addresses.swap(0, i);
        }
    }
    let first = addresses[0];
    if let Some(i) = addresses
        .iter()
        .position(|a| a.is_ipv6() != first.is_ipv6())
    {
        addresses.swap(1, i);
    }
}

pub(crate) async fn race_addresses(
    addresses: Vec<SocketAddr>,
) -> std::io::Result<tokio::net::TcpStream> {
    let prefer_ipv4 =
        crate::proxy::encrypted::tunnels::quic_client::current_tunnel_tuning().prefer_ipv4_direct;
    race_addresses_with_preference(addresses, prefer_ipv4).await
}

pub(crate) async fn race_addresses_with_preference(
    mut addresses: Vec<SocketAddr>,
    prefer_ipv4: bool,
) -> std::io::Result<tokio::net::TcpStream> {
    use crate::utils::upstream_stability::connect_tcp;
    use futures_util::stream::{FuturesUnordered, StreamExt};
    if addresses.is_empty() {
        return Err(std::io::ErrorKind::AddrNotAvailable.into());
    }
    order_race_addresses(&mut addresses, prefer_ipv4);
    let mut attempts = FuturesUnordered::new();
    let mut todo = addresses.into_iter();
    attempts.push(connect_tcp(todo.next().unwrap()));
    let mut next = tokio::time::Instant::now() + Duration::from_millis(200);
    loop {
        tokio::select! {
            result = attempts.next() => {
                match result.expect("at least one pending connection") {
                    Ok(stream) => return Ok(stream),
                    Err(e) if todo.len() == 0 && attempts.is_empty() => return Err(e),
                    Err(_) => {}
                }
            }
            _ = tokio::time::sleep_until(next), if todo.len() > 0 && attempts.len() < 2 => {}
        }
        if let Some(addr) = todo.next() {
            attempts.push(connect_tcp(addr));
            next = tokio::time::Instant::now() + Duration::from_millis(200);
        }
    }
}

pub struct DnsResolver {
    system_resolver: TokioResolver,
    custom_resolvers: RwLock<HashMap<String, Arc<TokioResolver>>>,
    cache: DnsCache,
    timeout: Duration,
    verbose_logging: bool,
    private_policies: Option<Arc<bifrost_policy::policy::Center>>,
    private_reserved_snapshot: bool,
}

impl DnsResolver {
    pub fn new(verbose_logging: bool) -> Self {
        let system_resolver =
            Self::build_tokio_resolver(ResolverConfig::default(), ResolverOpts::default())
                .expect("default DNS resolver configuration must be valid");

        Self {
            system_resolver,
            custom_resolvers: RwLock::new(HashMap::new()),
            cache: DnsCache::default(),
            timeout: Duration::from_secs(5),
            verbose_logging,
            private_policies: None,
            private_reserved_snapshot: false,
        }
    }

    pub(crate) fn with_private_policies(
        mut self,
        policies: Arc<bifrost_policy::policy::Center>,
    ) -> Self {
        self.private_policies = Some(policies);
        self
    }

    pub(crate) fn with_private_reservation(mut self, reserved: bool) -> Self {
        self.private_reserved_snapshot = reserved;
        self
    }

    pub(crate) fn private_reserved(&self) -> bool {
        self.private_reserved_snapshot
            || self
                .private_policies
                .as_ref()
                .is_some_and(|p| p.devices.private_network_reserved())
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_cache_config(mut self, ttl_secs: u64, capacity: usize) -> Self {
        self.cache = DnsCache::new(ttl_secs, capacity);
        self
    }

    pub async fn cache_stats(&self) -> DnsCacheStats {
        self.cache.stats().await
    }

    pub async fn clear_cache(&self) {
        self.cache.clear().await;
    }

    pub async fn resolve(&self, host: &str, servers: &[String]) -> Result<Option<IpAddr>> {
        guard_host(self.private_reserved(), host)
            .map_err(|e| BifrostError::Network(e.to_string()))?;
        if let Ok(ip) = host.parse() {
            return Ok(Some(ip));
        }
        if servers.is_empty() {
            return Ok(None);
        }
        Ok(self.resolve_all(host, servers).await?.into_iter().next())
    }

    pub(crate) async fn resolve_addrs(
        &self,
        host: &str,
        port: u16,
        servers: &[String],
    ) -> std::io::Result<Vec<SocketAddr>> {
        self.resolve_all(host, servers)
            .await
            .map(|ips| {
                ips.into_iter()
                    .map(|ip| SocketAddr::new(ip, port))
                    .collect()
            })
            .map_err(std::io::Error::other)
    }

    async fn resolve_all(&self, host: &str, servers: &[String]) -> Result<Vec<IpAddr>> {
        guard_host(self.private_reserved(), host)
            .map_err(|e| BifrostError::Network(e.to_string()))?;
        let key = servers.join(",");
        if self.private_reserved() {
            for server in servers {
                if let Ok(endpoint) = DnsServerType::parse(server) {
                    let (address, _) = dns_connection(endpoint)?;
                    guard_host(true, &address.ip().to_string())
                        .map_err(|e| BifrostError::Network(e.to_string()))?;
                }
            }
        }
        if let Some(ips) = self.cache.get_all(host, &key).await {
            if self.private_reserved() {
                for ip in &ips {
                    guard_host(true, &ip.to_string())
                        .map_err(|e| BifrostError::Network(e.to_string()))?;
                }
            }
            return Ok(ips);
        }
        let mut last_error = None;
        for server in key.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            match self.query(host, server).await {
                Ok((ips, ttl)) => {
                    if self.private_reserved() {
                        for ip in &ips {
                            guard_host(true, &ip.to_string())
                                .map_err(|e| BifrostError::Network(e.to_string()))?;
                        }
                    }
                    if self.verbose_logging {
                        info!(%host,?ips,?ttl,"configured DNS succeeded");
                    }
                    self.cache.put_all(host, &key, ips.clone(), ttl).await;
                    return Ok(ips);
                }
                Err(error) => {
                    warn!(%host,%error,stage="dns","configured resolver failed");
                    last_error = Some(error);
                }
            }
        }
        Err(last_error.unwrap_or_else(|| BifrostError::Config("empty DNS server list".into())))
    }

    async fn query(&self, host: &str, server: &str) -> Result<(Vec<IpAddr>, Duration)> {
        let resolver = self.get_or_create_resolver(server).await?;
        let lookup = tokio::time::timeout(self.timeout, resolver.lookup_ip(host))
            .await
            .map_err(|_| BifrostError::Network(format!("DNS timeout for {host}")))?
            .map_err(|e| BifrostError::Network(format!("DNS lookup for {host} failed: {e}")))?;
        let ips: Vec<_> = lookup.iter().collect();
        if ips.is_empty() {
            return Err(BifrostError::Network(format!("No addresses for {host}")));
        }
        Ok((
            ips,
            lookup
                .valid_until()
                .saturating_duration_since(Instant::now()),
        ))
    }

    async fn get_or_create_resolver(&self, server_key: &str) -> Result<Arc<TokioResolver>> {
        if self.private_reserved() {
            let (address, _) = dns_connection(DnsServerType::parse(server_key)?)?;
            guard_host(true, &address.ip().to_string())
                .map_err(|error| BifrostError::Network(error.to_string()))?;
        }
        if let Some(resolver) = self.custom_resolvers.read().await.get(server_key) {
            return Ok(resolver.clone());
        }
        let endpoint = DnsServerType::parse(server_key)?;
        let secure = !matches!(
            endpoint,
            DnsServerType::Standard { .. } | DnsServerType::Tcp { .. }
        );
        let (addr, connection) = dns_connection(endpoint)?;
        let config = ResolverConfig::from_parts(
            None,
            vec![],
            vec![NameServerConfig::new(addr.ip(), true, vec![connection])],
        );
        let mut builder =
            TokioResolver::builder_with_config(config, TokioRuntimeProvider::default());
        let opts = builder.options_mut();
        opts.timeout = self.timeout;
        opts.attempts = 2;
        opts.use_hosts_file = hickory_resolver::config::ResolveHosts::Never;
        opts.cache_size = 0;
        if secure {
            let mut roots = rustls::RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            roots.add_parsable_certificates(
                bifrost_core::native_certificates_der()
                    .iter()
                    .map(|v| rustls::pki_types::CertificateDer::from(v.as_slice())),
            );
            let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .map_err(|e| BifrostError::Config(e.to_string()))?
            .with_root_certificates(roots)
            .with_no_client_auth();
            builder = builder.with_tls_config(tls);
        }
        let resolver = Arc::new(
            builder
                .build()
                .map_err(|e| BifrostError::Config(e.to_string()))?,
        );
        let mut cache = self.custom_resolvers.write().await;
        if cache.len() >= 64 {
            cache.clear();
        }
        Ok(cache.entry(server_key.into()).or_insert(resolver).clone())
    }

    fn build_tokio_resolver(config: ResolverConfig, opts: ResolverOpts) -> Result<TokioResolver> {
        let mut builder =
            TokioResolver::builder_with_config(config, TokioRuntimeProvider::default());
        *builder.options_mut() = opts;
        builder
            .build()
            .map_err(|e| BifrostError::Config(format!("Failed to create DNS resolver: {}", e)))
    }

    #[instrument(skip(self), fields(host = %host))]
    pub async fn resolve_with_system(&self, host: &str) -> Result<IpAddr> {
        guard_host(self.private_reserved(), host)
            .map_err(|e| BifrostError::Network(e.to_string()))?;
        if let Ok(ip) = IpAddr::from_str(host) {
            return Ok(ip);
        }

        debug!(
            target: "bifrost_proxy::dns",
            host = %host,
            "Resolving with system DNS"
        );

        let lookup = tokio::time::timeout(self.timeout, self.system_resolver.lookup_ip(host))
            .await
            .map_err(|_| BifrostError::Network(format!("System DNS lookup timeout for {}", host)))?
            .map_err(|e| {
                BifrostError::Network(format!("System DNS lookup failed for {}: {}", host, e))
            })?;

        if self.private_reserved() {
            for ip in lookup.iter() {
                guard_host(true, &ip.to_string())
                    .map_err(|e| BifrostError::Network(e.to_string()))?;
            }
        }
        lookup.iter().next().ok_or_else(|| {
            BifrostError::Network(format!(
                "No IP addresses found for {} using system DNS",
                host
            ))
        })
    }
}

impl Default for DnsResolver {
    fn default() -> Self {
        Self::new(false)
    }
}

#[cfg(test)]
mod security_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_standard_dns_server() {
        let server = DnsServerType::parse("8.8.8.8").unwrap();
        match server {
            DnsServerType::Standard { addr } => {
                assert_eq!(addr.ip().to_string(), "8.8.8.8");
                assert_eq!(addr.port(), 53);
            }
            _ => panic!("Expected Standard DNS server"),
        }
    }

    #[test]
    fn test_parse_standard_dns_server_with_port() {
        let server = DnsServerType::parse("8.8.8.8:5353").unwrap();
        match server {
            DnsServerType::Standard { addr } => {
                assert_eq!(addr.ip().to_string(), "8.8.8.8");
                assert_eq!(addr.port(), 5353);
            }
            _ => panic!("Expected Standard DNS server"),
        }
    }

    #[test]
    fn test_parse_doh_server() {
        let server = DnsServerType::parse("https://dns.google/dns-query").unwrap();
        match server {
            DnsServerType::DoH { url } => {
                assert_eq!(url, "https://dns.google/dns-query");
            }
            _ => panic!("Expected DoH DNS server"),
        }
    }

    #[test]
    fn test_parse_dot_server() {
        let server = DnsServerType::parse("tls://8.8.8.8").unwrap();
        match server {
            DnsServerType::DoT { addr, .. } => {
                assert_eq!(addr.ip().to_string(), "8.8.8.8");
                assert_eq!(addr.port(), 853);
            }
            _ => panic!("Expected DoT DNS server"),
        }
    }

    #[test]
    fn test_parse_dot_server_with_port() {
        let server = DnsServerType::parse("tls://8.8.8.8:8853").unwrap();
        match server {
            DnsServerType::DoT { addr, .. } => {
                assert_eq!(addr.ip().to_string(), "8.8.8.8");
                assert_eq!(addr.port(), 8853);
            }
            _ => panic!("Expected DoT DNS server"),
        }
    }

    #[test]
    fn test_parse_invalid_dns_server() {
        let result = DnsServerType::parse("invalid-hostname");
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn coverage_90_cache_empty_clear_and_dot_hostname_validation() {
        let cache = DnsCache::new(60, 4);
        assert!(cache.is_empty().await);
        cache
            .put("coverage.test", "system", "127.0.0.1".parse().unwrap())
            .await;
        assert!(!cache.is_empty().await);
        cache.clear().await;
        assert!(cache.is_empty().await);

        let error = DnsServerType::parse("tls://resolver.example:853").unwrap_err();
        assert!(error.to_string().contains("DoT requires IP address"));
        assert!(matches!(
            DnsServerType::parse("tls://1.1.1.1").unwrap(),
            DnsServerType::DoT { .. }
        ));
        assert!(matches!(
            DnsServerType::parse("1.1.1.1").unwrap(),
            DnsServerType::Standard { .. }
        ));
        let resolver = DnsResolver::new(false);
        assert!(resolver.resolve_with_system("localhost").await.is_ok());
        assert!(resolver
            .resolve_with_system("definitely-not-a-real-host.invalid")
            .await
            .is_err());
    }

    #[tokio::test]
    async fn test_resolver_skip_ip_address() {
        let resolver = DnsResolver::new(false);
        let result = resolver.resolve("192.168.1.1", &[]).await.unwrap();
        assert_eq!(result, Some(IpAddr::from_str("192.168.1.1").unwrap()));
    }

    #[tokio::test]
    async fn test_resolver_empty_servers_returns_none() {
        let resolver = DnsResolver::new(false);
        let result = resolver.resolve("example.com", &[]).await.unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn test_dns_cache_basic() {
        let cache = DnsCache::new(60, 100);
        let ip = IpAddr::from_str("1.2.3.4").unwrap();

        assert!(cache.get("example.com", "8.8.8.8").await.is_none());

        cache.put("example.com", "8.8.8.8", ip).await;

        let cached = cache.get("example.com", "8.8.8.8").await;
        assert_eq!(cached, Some(ip));

        assert!(cache.get("example.com", "1.1.1.1").await.is_none());
        assert!(cache.get("other.com", "8.8.8.8").await.is_none());
    }

    #[tokio::test]
    async fn test_dns_cache_expiry() {
        let cache = DnsCache::new(1, 100);
        let ip = IpAddr::from_str("1.2.3.4").unwrap();

        cache.put("example.com", "8.8.8.8", ip).await;
        assert!(cache.get("example.com", "8.8.8.8").await.is_some());

        tokio::time::sleep(Duration::from_secs(2)).await;

        assert!(cache.get("example.com", "8.8.8.8").await.is_none());
    }

    #[tokio::test]
    async fn test_dns_cache_capacity() {
        let cache = DnsCache::new(60, 3);

        cache
            .put("a.com", "dns", IpAddr::from_str("1.1.1.1").unwrap())
            .await;
        cache
            .put("b.com", "dns", IpAddr::from_str("2.2.2.2").unwrap())
            .await;
        cache
            .put("c.com", "dns", IpAddr::from_str("3.3.3.3").unwrap())
            .await;

        assert_eq!(cache.len().await, 3);

        cache
            .put("d.com", "dns", IpAddr::from_str("4.4.4.4").unwrap())
            .await;

        assert!(cache.len().await <= 3);
    }

    #[tokio::test]
    async fn test_dns_cache_stats() {
        let cache = DnsCache::new(60, 100);

        cache
            .put("a.com", "dns", IpAddr::from_str("1.1.1.1").unwrap())
            .await;
        cache
            .put("b.com", "dns", IpAddr::from_str("2.2.2.2").unwrap())
            .await;

        let stats = cache.stats().await;
        assert_eq!(stats.total_entries, 2);
        assert_eq!(stats.capacity, 100);
        assert_eq!(stats.ttl_secs, 60);
    }

    #[tokio::test]
    async fn test_dns_cache_clear() {
        let cache = DnsCache::new(60, 100);

        cache
            .put("a.com", "dns", IpAddr::from_str("1.1.1.1").unwrap())
            .await;
        cache
            .put("b.com", "dns", IpAddr::from_str("2.2.2.2").unwrap())
            .await;

        assert_eq!(cache.len().await, 2);

        cache.clear().await;

        assert_eq!(cache.len().await, 0);
    }

    #[tokio::test]
    async fn test_resolver_with_cache_config() {
        let resolver = DnsResolver::new(false).with_cache_config(120, 500);

        let stats = resolver.cache_stats().await;
        assert_eq!(stats.ttl_secs, 120);
        assert_eq!(stats.capacity, 500);
    }

    #[tokio::test]
    async fn configured_dns_failures_are_terminal_and_cache_resolvers() {
        let resolver = DnsResolver::new(true).with_timeout(Duration::from_millis(20));
        let servers = vec![
            " , https://127.0.0.1/dns-query".to_string(),
            "tls://127.0.0.1:853".to_string(),
            "127.0.0.1:9".to_string(),
            "invalid-server".to_string(),
        ];
        assert!(resolver
            .resolve("coverage.invalid", &servers)
            .await
            .is_err());

        let first = resolver
            .get_or_create_resolver("127.0.0.1:9")
            .await
            .unwrap();
        let second = resolver
            .get_or_create_resolver("127.0.0.1:9")
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert!(resolver
            .get_or_create_resolver("not-an-address")
            .await
            .is_err());
    }

    #[tokio::test]
    async fn coverage_90_system_resolution_and_expired_capacity_paths() {
        let resolver = DnsResolver::default().with_timeout(Duration::from_secs(2));
        assert_eq!(
            resolver.resolve_with_system("127.0.0.9").await.unwrap(),
            IpAddr::from_str("127.0.0.9").unwrap()
        );
        assert!(resolver.resolve_with_system("localhost").await.is_ok());

        let cache = DnsCache::new(0, 1);
        cache
            .put("expired", "server", IpAddr::from_str("127.0.0.1").unwrap())
            .await;
        cache
            .put(
                "replacement",
                "server",
                IpAddr::from_str("127.0.0.2").unwrap(),
            )
            .await;
        let stats = cache.stats().await;
        assert_eq!(stats.capacity, 1);
        assert!(stats.expired_entries <= stats.total_entries);
    }

    #[tokio::test]
    async fn explicit_dns_uses_both_families_and_reuses_bounded_cache() {
        let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let servers = vec![format!("not-an-ip,udp://{}", sock.local_addr().unwrap())];
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let mut input = [0u8; 1024];
                let (_, peer) = sock.recv_from(&mut input).await.unwrap();
                let end = input[12..].iter().position(|c| *c == 0).unwrap() + 17;
                let qtype = input[end - 3];
                let mut reply = input[..end].to_vec();
                reply[2..12].copy_from_slice(&[129, 128, 0, 1, 0, 1, 0, 0, 0, 0]);
                reply.extend_from_slice(&[192, 12, 0, qtype, 0, 1, 0, 0, 0, 30, 0]);
                if qtype == 1 {
                    reply.extend_from_slice(&[4, 127, 0, 0, 1]);
                } else {
                    assert_eq!(qtype, 28);
                    reply.push(16);
                    reply.extend_from_slice(&std::net::Ipv6Addr::LOCALHOST.octets());
                }
                sock.send_to(&reply, peer).await.unwrap();
            }
        });
        let resolver = DnsResolver::new(true).with_timeout(Duration::from_secs(2));
        let host = "cache.example.test";
        let ips = resolver.resolve_addrs(host, 8080, &servers).await.unwrap();
        assert!(ips.contains(&"127.0.0.1:8080".parse().unwrap()));
        assert!(ips.contains(&"[::1]:8080".parse().unwrap()));
        server.await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stream = connect_direct(host, addr.port(), Some(&resolver), &servers)
            .await
            .unwrap();
        assert_eq!(stream.peer_addr().unwrap(), addr);
        assert_eq!(resolver.cache_stats().await.total_entries, 1);
        assert!(connect_direct(host, 80, None, &servers).await.is_err());
        assert!(race_addresses(vec![]).await.is_err());
        let mut v6 = "[::1]:0".parse::<SocketAddr>().unwrap();
        v6.set_port(addr.port());
        assert!(race_addresses(vec![v6, v6, addr]).await.is_ok());
        drop(listener);
        assert!(race_addresses(vec![addr]).await.is_err());
        assert!(resolver.resolve(host, &[",".into()]).await.is_err());
        assert!(resolver
            .resolve(host, &["https://dns.example.test".into()])
            .await
            .is_err());
    }

    #[tokio::test]
    async fn configured_transport_does_not_need_system_bootstrap() {
        let resolver = DnsResolver::new(false);
        for s in [
            "tcp://[::1]:53",
            "udp://127.0.0.1",
            "tls://127.0.0.1?name=resolver.test",
            "https://resolver.test/custom?ip=::1",
            "h3://resolver.test:8443?ip=127.0.0.1",
            "quic://127.0.0.1?name=resolver.test",
        ] {
            let expected =
                cfg!(feature = "http3") || (!s.starts_with("quic:") && !s.starts_with("h3:"));
            assert_eq!(
                resolver.get_or_create_resolver(s).await.is_ok(),
                expected,
                "{s}"
            );
        }
        for port in 1000..1065 {
            resolver
                .get_or_create_resolver(&format!("127.0.0.1:{port}"))
                .await
                .unwrap();
        }
        assert!(resolver.custom_resolvers.read().await.len() <= 64);
    }
}

#[cfg(test)]
mod private_reservation_tests {
    use super::*;

    #[tokio::test]
    async fn reservation_blocks_literals_names_and_resolved_aliases() {
        for host in [
            "10.77.0.255",
            "[::ffff:10.77.0.1]",
            "Node.BIFROST.INTERNAL.",
            "bifrost.internal",
        ] {
            assert!(guard_host(true, host).is_err(), "{host}");
            assert!(guard_host(false, host).is_ok(), "{host}");
        }
        for host in [
            "127.0.0.1",
            "::1",
            "10.77.1.1",
            "example.org",
            "notbifrost.internal",
        ] {
            assert!(guard_host(true, host).is_ok(), "{host}");
        }
        assert!(guard_addresses(
            true,
            &[
                "127.0.0.1:80".parse().unwrap(),
                "10.77.0.1:80".parse().unwrap()
            ]
        )
        .is_err());
        let dns = DnsResolver::new(false).with_private_reservation(true);
        assert!(dns.resolve("x.bifrost.internal", &[]).await.is_err());
        assert!(dns.resolve_with_system("x.bifrost.internal").await.is_err());
        assert!(connect_direct("10.77.0.1", 80, Some(&dns), &[])
            .await
            .is_err());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        assert!(connect_direct(
            "127.0.0.1",
            listener.local_addr().unwrap().port(),
            Some(&dns),
            &[]
        )
        .await
        .is_ok());
    }

    // A real local DNS exchange verifies that freshly received answers,
    // rather than only pre-populated cache entries, cannot escape reservation.
    #[tokio::test]
    async fn reservation_rejects_fresh_dns_alias_answers_over_udp() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let server = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let servers = vec![server.local_addr().unwrap().to_string()];
        let hits = Arc::new(AtomicUsize::new(0));
        let observed = hits.clone();
        let task = tokio::spawn(async move {
            let mut buffer = [0u8; 4096];
            while let Ok((size, peer)) = server.recv_from(&mut buffer).await {
                let query = &buffer[..size];
                if query.len() < 17 || query[4..6] != [0, 1] {
                    continue;
                }
                // Locate the (uncompressed) question name and type/class.
                let mut end = 12;
                while end < query.len() && query[end] != 0 {
                    end += usize::from(query[end]) + 1;
                }
                end += 1;
                if end + 4 > query.len() {
                    continue;
                }
                let kind = u16::from_be_bytes([query[end], query[end + 1]]);
                let rdata: &[u8] = match kind {
                    1 => &[10, 77, 0, 8],
                    28 => &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 10, 77, 0, 8],
                    _ => continue,
                };
                observed.fetch_add(1, Ordering::SeqCst);
                let mut response = vec![query[0], query[1], 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0];
                response.extend_from_slice(&query[12..end + 4]);
                response.extend_from_slice(&[0xc0, 0x0c]);
                response.extend_from_slice(&kind.to_be_bytes());
                response.extend_from_slice(&[0, 1, 0, 0, 0, 60]);
                response.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
                response.extend_from_slice(rdata);
                server.send_to(&response, peer).await.unwrap();
            }
        });
        let storage = tempfile::tempdir().unwrap();
        let center = Arc::new(bifrost_policy::policy::Center::open(storage.path()));
        let dns = DnsResolver::new(false)
            .with_private_policies(center.clone())
            .with_timeout(Duration::from_secs(2));
        // RFC 6761 forbids forwarding .invalid queries; use absolute
        // synthetic names under example.com with only our loopback resolver.
        let first = dns
            .resolve("first.mesh-fixture.example.com.", &servers)
            .await
            .unwrap()
            .unwrap();
        assert!(is_private_overlay_host(&first.to_string()));
        assert!(hits.load(Ordering::SeqCst) > 0, "fixture was not queried");
        center.reserve_private_network_namespace().unwrap();
        let before = hits.load(Ordering::SeqCst);
        let error = dns
            .resolve("fresh-alias.mesh-fixture.example.com.", &servers)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("private overlay"), "{error}");
        assert!(
            hits.load(Ordering::SeqCst) > before,
            "fixture did not receive a fresh query"
        );
        let before = hits.load(Ordering::SeqCst);
        assert!(dns
            .resolve("reserved.bifrost.internal", &servers)
            .await
            .is_err());
        assert_eq!(
            hits.load(Ordering::SeqCst),
            before,
            "private namespace was queried"
        );
        task.abort();
    }

    #[tokio::test]
    async fn reservation_rechecks_preexisting_cached_dns_and_resolver_after_activation() {
        let storage = tempfile::tempdir().unwrap();
        let center = Arc::new(bifrost_policy::policy::Center::open(storage.path()));
        let dns = DnsResolver::new(false).with_private_policies(center.clone());
        let servers = vec!["127.0.0.1:53".to_owned()];
        dns.cache
            .put("alias.invalid", &servers[0], "10.77.0.8".parse().unwrap())
            .await;
        dns.cache
            .put(
                "mapped.invalid",
                &servers[0],
                "::ffff:10.77.0.9".parse().unwrap(),
            )
            .await;
        dns.cache
            .put(
                "ordinary.invalid",
                &servers[0],
                "127.0.0.1".parse().unwrap(),
            )
            .await;
        let private_server = "10.77.0.3:53";
        assert!(dns.get_or_create_resolver(private_server).await.is_ok());
        assert_eq!(
            dns.resolve("alias.invalid", &servers).await.unwrap(),
            Some("10.77.0.8".parse().unwrap())
        );
        center.reserve_private_network_namespace().unwrap();
        for name in ["alias.invalid", "mapped.invalid"] {
            let error = dns.resolve(name, &servers).await.unwrap_err();
            assert!(error.to_string().contains("private overlay"), "{error}");
            assert!(dns.resolve_addrs(name, 443, &servers).await.is_err());
        }
        let error = match dns.get_or_create_resolver(private_server).await {
            Ok(_) => panic!("cached private DNS resolver escaped reservation"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("private overlay"), "{error}");
        assert_eq!(
            dns.resolve("ordinary.invalid", &servers).await.unwrap(),
            Some("127.0.0.1".parse().unwrap())
        );
    }

    #[test]
    fn order_race_addresses_honors_prefer_ipv4_flag() {
        let v6_a: SocketAddr = "[2001:db8::1]:443".parse().unwrap();
        let v6_b: SocketAddr = "[2001:db8::2]:443".parse().unwrap();
        let v4_a: SocketAddr = "1.1.1.1:443".parse().unwrap();

        let mut prefer = vec![v6_a, v6_b, v4_a];
        order_race_addresses(&mut prefer, true);
        assert_eq!(prefer[0], v4_a);
        assert!(prefer[1].is_ipv6());

        let mut keep_order = vec![v6_a, v6_b, v4_a];
        order_race_addresses(&mut keep_order, false);
        assert_eq!(keep_order[0], v6_a);
        assert_eq!(keep_order[1], v4_a);

        let mut empty: Vec<SocketAddr> = vec![];
        order_race_addresses(&mut empty, true);
        assert!(empty.is_empty());
    }
}
