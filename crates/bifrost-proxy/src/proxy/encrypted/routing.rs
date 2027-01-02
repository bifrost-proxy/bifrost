//! Shared rule selection for authenticated encrypted listeners.
use super::{sniff, target as address, Downstream, UdpFlow};
use crate::dns::DnsResolver;
use crate::proxy::http::{
    connect_via_upstream_http_proxy_tunnel, format_connection_endpoint, proxy_transport,
};
use crate::proxy::socks::EncryptedFlows;
use crate::server::{ResolvedRules, RulesResolver};

use shadowsocks::relay::socks5::Address;
use std::{
    io::{self, ErrorKind},
    net::SocketAddr,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWriteExt},
    sync::mpsc,
    time::timeout,
};

/// Reply in the client's address space. A connected UDP socket has already
/// validated the actual upstream peer. For names, keep the resolved IP and
/// restore the original service port.
pub(super) fn reply_source(request: &Address, mut peer: SocketAddr) -> SocketAddr {
    match request {
        Address::SocketAddress(original) => *original,
        Address::DomainNameAddress(_, port) => {
            peer.set_port(*port);
            peer
        }
    }
}

fn connect_timeout() -> Duration {
    let secs = super::tunnels::quic_client::current_tunnel_tuning().upstream_connect_timeout_secs;
    Duration::from_secs(u64::from(secs.max(1)))
}

fn log_connect_timeout(
    protocol: &'static str,
    source: &'static str,
    destination: &str,
    started: Instant,
    dial_timeout: Duration,
) -> io::Error {
    tracing::warn!(
        protocol,
        stage = "connect",
        source,
        destination = %destination,
        elapsed_ms = started.elapsed().as_millis() as u64,
        timeout_secs = dial_timeout.as_secs(),
        "encrypted upstream timed out"
    );
    ErrorKind::TimedOut.into()
}
pub(super) const MAX_UDP_PEERS: usize = 256;

// A local client and encrypted listener can share a rule book. Once a rule
// has reached its own listener, its proxy hop is complete. Do not compare by
// port alone: a remote exit can legitimately use the same port.
struct ListenerRules {
    inner: std::sync::Arc<dyn RulesResolver>,
    scheme: &'static str,
    bound: SocketAddr,
    dual_stack: bool,
    local: Vec<std::net::IpAddr>,
}

impl ListenerRules {
    fn is_self(&self, rule: &str) -> bool {
        if !rule.starts_with(self.scheme) {
            return false;
        }
        let Ok(url) = url::Url::parse(rule) else {
            return false;
        };
        if url.port() != Some(self.bound.port()) {
            return false;
        }
        // The URL parser treats IPv4 literals in non-special schemes as domains.
        let Some(host) = url.host_str() else {
            return false;
        };
        if host.eq_ignore_ascii_case("localhost") {
            return self.bound.ip().is_loopback() || self.bound.ip().is_unspecified();
        }
        host.trim_matches(['[', ']'])
            .parse()
            .is_ok_and(|ip| self.matches(ip))
    }

    fn matches(&self, ip: std::net::IpAddr) -> bool {
        self.bound.ip() == ip
            || (self.bound.ip().is_unspecified()
                && (self.dual_stack || self.bound.is_ipv4() == ip.is_ipv4())
                && (ip.is_loopback() || self.local.contains(&ip)))
    }
}

type Fields = std::collections::HashMap<String, String>;
impl ListenerRules {
    fn after_hop(&self, mut rules: crate::server::ResolvedRules) -> crate::server::ResolvedRules {
        if rules
            .proxy
            .as_deref()
            .is_some_and(|rule| self.is_self(rule))
        {
            tracing::debug!(listener=%self.bound, "encrypted proxy hop already applied");
            rules.proxy = None;
            rules.upstream_feedback = None;
        }
        rules
    }
}
impl RulesResolver for ListenerRules {
    fn private_network_reserved(&self) -> bool {
        self.inner.private_network_reserved()
    }
    fn network_features(&self) -> crate::server::NetworkFeatures {
        self.inner.network_features()
    }
    fn values(&self) -> Fields {
        self.inner.values()
    }
    fn has_response_rules_for_host(&self, host: &str) -> bool {
        self.inner.has_response_rules_for_host(host)
    }
    fn has_breakpoint_rules_for_host(&self, host: &str) -> bool {
        self.inner.has_breakpoint_rules_for_host(host)
    }
    fn has_tls_auto_intercept_route_rules_for_host(&self, host: &str) -> bool {
        self.inner.has_tls_auto_intercept_route_rules_for_host(host)
    }
    fn resolve_with_context(
        &self,
        url: &str,
        method: &str,
        headers: &Fields,
        cookies: &Fields,
    ) -> crate::server::ResolvedRules {
        self.after_hop(
            self.inner
                .resolve_with_context(url, method, headers, cookies),
        )
    }
    fn resolve_with_response_context(
        &self,
        url: &str,
        method: &str,
        headers: &Fields,
        cookies: &Fields,
        status: u16,
        response: &Fields,
    ) -> crate::server::ResolvedRules {
        self.after_hop(
            self.inner
                .resolve_with_response_context(url, method, headers, cookies, status, response),
        )
    }
}

pub(super) fn listener_rules(
    inner: std::sync::Arc<dyn RulesResolver>,
    scheme: &'static str,
    listener: &tokio::net::TcpListener,
) -> io::Result<std::sync::Arc<dyn RulesResolver>> {
    let bound = listener.local_addr()?;
    // IPv6 wildcard binds are not necessarily dual stack. Check the bound
    // socket once rather than inferring the OS default on every request.
    let dual_stack = bound.is_ipv6()
        && bound.ip().is_unspecified()
        && !socket2::SockRef::from(listener).only_v6()?;
    let local = if bound.ip().is_unspecified() {
        local_ip_address::list_afinet_netifas()
            .unwrap_or_default()
            .into_iter()
            .map(|(_, addr)| addr)
            .collect()
    } else {
        vec![]
    };
    Ok(std::sync::Arc::new(ListenerRules {
        inner,
        scheme,
        bound,
        dual_stack,
        local,
    }))
}

pub(super) fn quic_listener_rules(
    inner: std::sync::Arc<dyn RulesResolver>,
    scheme: &'static str,
    bound: SocketAddr,
) -> std::sync::Arc<dyn RulesResolver> {
    let dual_stack = bound.is_ipv6() && bound.ip().is_unspecified();
    let local = if bound.ip().is_unspecified() {
        local_ip_address::list_afinet_netifas()
            .unwrap_or_default()
            .into_iter()
            .map(|(_, addr)| addr)
            .collect()
    } else {
        vec![]
    };
    std::sync::Arc::new(ListenerRules {
        inner,
        scheme,
        bound,
        dual_stack,
        local,
    })
}
fn transport(rule: Option<&str>) -> &'static str {
    match rule {
        None => "direct",
        Some(s) if s.starts_with("trojan://") => "trojan",
        Some(s) if s.starts_with("shadowsocks://") => "shadowsocks",
        Some(s) if s.starts_with("hysteria2://") => "hysteria2",
        Some(s) if s.starts_with("tuic://") => "tuic",
        Some(s) if s.starts_with("https://") => "https",
        Some(s) if s.starts_with("http://") => "http",
        Some(_) => "unknown",
    }
}

fn resolve(rules: &dyn RulesResolver, host: &str, port: u16, udp: bool) -> ResolvedRules {
    let scheme = if port == 443 { "https" } else { "http" };
    let endpoint = format_connection_endpoint(host, port);
    rules.resolve(
        &format!("{scheme}://{endpoint}/"),
        if udp { "GET" } else { "CONNECT" },
    )
}

fn accepts_hint(resolved: &ResolvedRules) -> bool {
    !resolved.route_unavailable
        && !resolved.subscription_unavailable
        && resolved.proxy.is_none()
        && resolved.host.is_none()
        && !resolved.ignored.all
}

type Route = (Option<String>, Vec<String>, crate::SelectionFeedback);

// Match the same scheme and authority as SOCKS, before any local DNS lookup.
// The client address is untrusted and may also become an HTTP CONNECT authority.
pub(super) fn is_private_overlay_host(host: &str) -> bool {
    let normalized = host
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if normalized == "bifrost.internal" || normalized.ends_with(".bifrost.internal") {
        return true;
    }
    match normalized.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.octets()[..3] == [10, 77, 0],
        Ok(std::net::IpAddr::V6(ip)) => ip
            .to_ipv4_mapped()
            .is_some_and(|ip| ip.octets()[..3] == [10, 77, 0]),
        Err(_) => false,
    }
}

fn guard_private_overlay(rules: &dyn RulesResolver, target: &Address) -> io::Result<()> {
    if rules.private_network_reserved() && is_private_overlay_host(&target.host()) {
        return Err(ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

fn select_route(
    rules: &dyn RulesResolver,
    target: &mut Address,
    udp: bool,
    hint: Option<&str>,
) -> io::Result<Route> {
    guard_private_overlay(rules, target)?;
    let host = target.host();
    if matches!(target, Address::DomainNameAddress(..))
        && (host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')))
    {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut resolved = resolve(rules, &host, target.port(), udp);
    if let Some(name) = hint.filter(|_| accepts_hint(&resolved)) {
        resolved = resolve(rules, name, target.port(), udp);
    }
    let result = finish_route(target, resolved)?;
    guard_private_overlay(rules, target)?;
    Ok(result)
}

fn finish_route(target: &mut Address, resolved: ResolvedRules) -> io::Result<Route> {
    let port = target.port();
    resolved.check_route().map_err(io::Error::other)?;
    if resolved.ignored.all {
        return Ok((None, vec![], None));
    }
    if let Some(value) = resolved.host.as_deref().filter(|_| !resolved.ignored.host) {
        let (name, override_port, _) =
            crate::proxy::http::parse_host_rule(value).ok_or(ErrorKind::InvalidInput)?;
        *target = address(
            name.trim_matches(['[', ']']),
            override_port.unwrap_or_else(|| resolved.rewrite_port(port)),
        )?;
    } else if resolved.proxy.is_some() {
        return Ok((resolved.proxy, vec![], resolved.upstream_feedback));
    }
    Ok((None, resolved.dns_servers, None))
}

async fn resolve_without_overlay(
    dns: &DnsResolver,
    host: &str,
    port: u16,
    servers: &[String],
) -> io::Result<Vec<SocketAddr>> {
    let addresses = if servers.is_empty() {
        tokio::net::lookup_host((host, port))
            .await?
            .collect::<Vec<_>>()
    } else {
        dns.resolve_addrs(host, port, servers).await?
    };
    if addresses
        .iter()
        .any(|address| is_private_overlay_host(&address.ip().to_string()))
    {
        return Err(ErrorKind::PermissionDenied.into());
    }
    if addresses.is_empty() {
        return Err(ErrorKind::AddrNotAvailable.into());
    }
    Ok(addresses)
}

pub(super) async fn upstream(
    rules: &dyn RulesResolver,
    dns: &DnsResolver,
    target: &mut Address,
    udp: bool,
    hint: Option<&str>,
) -> io::Result<(Option<String>, crate::SelectionFeedback)> {
    let (proxy, servers, feedback) = select_route(rules, target, udp, hint)?;
    if let Address::DomainNameAddress(name, port) = target {
        if rules.private_network_reserved() && proxy.is_none() {
            let addresses = timeout(
                connect_timeout(),
                resolve_without_overlay(dns, name, *port, &servers),
            )
            .await??;
            *target = Address::SocketAddress(addresses[0]);
        } else if !servers.is_empty() {
            let ip = timeout(connect_timeout(), dns.resolve(name, &servers))
                .await?
                .map_err(io::Error::other)?
                .ok_or(ErrorKind::NotFound)?;
            *target = Address::SocketAddress(SocketAddr::new(ip, *port));
        }
    }
    guard_private_overlay(rules, target)?;
    Ok((proxy, feedback))
}

pub(super) async fn dial(
    rules: &dyn RulesResolver,
    dns: &DnsResolver,
    mut target: Address,
    hint: Option<&str>,
) -> io::Result<(proxy_transport::ProxyStream, crate::SelectionFeedback)> {
    let route = select_route(rules, &mut target, false, hint)?;
    dial_route(dns, target, hint, route, rules.private_network_reserved()).await
}

async fn dial_route(
    dns: &DnsResolver,
    target: Address,
    hint: Option<&str>,
    (rule, servers, feedback): Route,
    private_network_reserved: bool,
) -> io::Result<(proxy_transport::ProxyStream, crate::SelectionFeedback)> {
    let started = Instant::now();
    let host = target.host();
    let selected = transport(rule.as_deref());
    let result = match rule {
        Some(rule) => {
            connect_via_upstream_http_proxy_tunnel(&rule, &host, target.port(), feedback.as_deref())
                .await
                .map_err(io::Error::other)
        }
        None if private_network_reserved && matches!(&target, Address::DomainNameAddress(..)) => {
            let addresses = resolve_without_overlay(dns, &host, target.port(), &servers).await?;
            crate::dns::race_addresses(addresses)
                .await
                .map(tokio_util::either::Either::Left)
        }
        None => crate::dns::connect_direct(&host, target.port(), Some(dns), &servers)
            .await
            .map(tokio_util::either::Either::Left),
    };
    tracing::debug!(
        network = "tcp", stage = "connect", destination = ?target, hint,
        outbound = selected, elapsed_ms = started.elapsed().as_millis() as u64,
        success = result.is_ok(), error_kind = ?result.as_ref().err().map(io::Error::kind),
        "encrypted route"
    );
    result.map(|stream| (stream, feedback))
}

pub(super) enum Next<P = u64> {
    Relay(super::meter::Stream, P),
    Inspect(Box<super::inspect::Http>),
}

impl Next<Vec<u8>> {
    // Hysteria sends its one final status before replaying any early bytes.
    pub(super) async fn start(self) -> io::Result<Next> {
        match self {
            Self::Inspect(http) => Ok(Next::Inspect(http)),
            Self::Relay(mut upstream, prefix) => {
                if !prefix.is_empty() {
                    timeout(connect_timeout(), async {
                        upstream.write_all(&prefix).await?;
                        upstream.flush().await
                    })
                    .await??;
                }
                Ok(Next::Relay(upstream, prefix.len() as u64))
            }
        }
    }
}

pub(super) async fn connect(
    inbound: &mut (impl AsyncRead + Unpin),
    rules: &dyn RulesResolver,
    dns: &DnsResolver,
    target: Address,
    protocol: &'static str,
    peer: Option<&super::inspect::Peer>,
) -> io::Result<Next> {
    prepare(inbound, rules, dns, target, protocol, peer, false)
        .await?
        .start()
        .await
}

pub(super) async fn prepare(
    inbound: &mut (impl AsyncRead + Unpin),
    rules: &dyn RulesResolver,
    dns: &DnsResolver,
    mut target: Address,
    protocol: &'static str,
    peer: Option<&super::inspect::Peer>,
    wait_for_status: bool,
) -> io::Result<Next<Vec<u8>>> {
    guard_private_overlay(rules, &target)?;
    let mut prefix = Vec::new();
    let port = target.port();
    let standard_port = matches!(port, 80 | 443);
    let sniff = rules.network_features().sniff;
    let inspect = match peer {
        Some(p) if sniff != Some(false) && p.enabled().await => Some(p),
        _ => None,
    };
    // A waiting Hysteria client cannot provide Host/SNI before success.
    // Where no inspection or name hint can affect the result, avoid waiting.
    if wait_for_status
        && inspect.is_none()
        && matches!(target, Address::SocketAddress(_))
        && sniff.unwrap_or(standard_port)
    {
        let ip = resolve(rules, &target.host(), target.port(), false);
        if !accepts_hint(&ip) || ip.name_independent_route {
            let host = target.host();
            let route = finish_route(&mut target, ip)?;
            guard_private_overlay(rules, &target)?;
            let dial_timeout = connect_timeout();
            let started = Instant::now();
            let dest_label = format!("{host}:{port}");
            let (upstream, feedback) = timeout(
                dial_timeout,
                dial_route(dns, target, None, route, rules.private_network_reserved()),
            )
            .await
            .map_err(|_| {
                log_connect_timeout(protocol, "ip_fast_path", &dest_label, started, dial_timeout)
            })??;
            return Ok(Next::Relay(
                super::meter::Stream::new(upstream, peer, &host, port).track(feedback),
                prefix,
            ));
        }
    }
    let hint = if inspect.is_some()
        || (matches!(target, Address::SocketAddress(_)) && sniff.unwrap_or(standard_port))
    {
        sniff::tcp_hint(inbound, &mut prefix, standard_port).await?
    } else {
        None
    };
    if hint
        .as_ref()
        .is_some_and(|(name, _)| rules.private_network_reserved() && is_private_overlay_host(name))
    {
        return Err(ErrorKind::PermissionDenied.into());
    }
    if let (Some(p), Some((name, true))) = (inspect, hint.as_ref()) {
        let tls = prefix.first() == Some(&22);
        if let Some(mut http) = p.select(&target, name, tls).await? {
            http.prefix = prefix;
            return Ok(Next::Inspect(Box::new(http)));
        }
    }
    let hint = hint
        .map(|(name, _)| name)
        .filter(|_| matches!(target, Address::SocketAddress(_)));
    let source = match (&target, &hint) {
        (Address::DomainNameAddress(..), _) => "domain",
        (_, None) => "ip",
        _ if prefix.first() == Some(&22) => "tls_sni",
        _ => "http_host",
    };
    let dest_label = format!("{}:{}", hint.as_deref().unwrap_or(&target.host()), port);
    let dial_timeout = connect_timeout();
    let started = Instant::now();
    tracing::debug!(protocol, source, destination = ?target, "encrypted ingress");
    timeout(dial_timeout, async {
        let host = hint.clone().unwrap_or_else(|| target.host());
        let (upstream, feedback) = dial(rules, dns, target, hint.as_deref()).await?;
        Ok(Next::Relay(
            super::meter::Stream::new(upstream, peer, &host, port).track(feedback),
            prefix,
        ))
    })
    .await
    .map_err(|_| log_connect_timeout(protocol, source, &dest_label, started, dial_timeout))?
}

use bifrost_policy::policy::Reservation;
use std::sync::{Arc as Shared, Weak};

#[derive(Debug)]
struct PoolFeedback(
    Shared<Reservation>,
    Option<tokio::sync::watch::Receiver<()>>,
);
impl crate::server::UpstreamFeedback for PoolFeedback {
    fn pool_permit(&self) -> Option<tokio::sync::watch::Receiver<()>> {
        self.1.clone()
    }
    fn failed(&self) {
        self.0.failed()
    }
}

// A router belongs to an authenticated association. Keep a weak reference
// only: the actual forwarding worker owns the slot until teardown.
tokio::task_local! {
    static DATAGRAM: std::cell::RefCell<Option<Shared<Reservation>>>;
}
pub(super) struct DatagramRouter {
    pins: std::collections::HashMap<(SocketAddr, Address), Weak<Reservation>>,
    peer: Option<super::inspect::Peer>,
    flows: EncryptedFlows,
    names: sniff::QuicHints<Address>,
    h3: super::inspect::h3_in::Sessions,
    tx: mpsc::Sender<(Address, Vec<u8>)>,
    pub(super) replies: mpsc::Receiver<(Address, Vec<u8>)>,
    reported_unsupported: bool,
    direct_host: String,
    direct_port: u16,
}

impl DatagramRouter {
    pub(super) fn new() -> Self {
        let (tx, replies) = mpsc::channel(16);
        Self {
            peer: None,
            flows: EncryptedFlows::default(),
            pins: Default::default(),
            names: sniff::QuicHints::default(),
            h3: Default::default(),
            tx,
            replies,
            reported_unsupported: false,
            direct_host: String::new(),
            direct_port: 0,
        }
    }

    pub(super) fn with_peer(mut self, peer: Option<super::inspect::Peer>) -> Self {
        self.peer = peer;
        self
    }
    pub(super) fn direct_meter(&self) -> Option<bifrost_traffic::usage::Meter> {
        self.peer.as_ref().map(|peer| {
            peer.flow(
                &self.direct_host,
                bifrost_traffic::usage::Transport::Udp(self.direct_port),
            )
        })
    }
    // Return only direct packets. Queued, tunneled or rejected packets must
    // never enter the direct DNS/socket path.
    pub(super) async fn direct(
        &mut self,
        rules: &dyn RulesResolver,
        dns: &DnsResolver,
        client: SocketAddr,
        mut target: Address,
        data: &[u8],
    ) -> io::Result<Option<(Address, Vec<Vec<u8>>)>> {
        guard_private_overlay(rules, &target)?;
        if self.h3.forward(&target, data) {
            return Ok(None);
        }
        let sniff = rules.network_features().sniff;
        let ip = matches!(target, Address::SocketAddress(_));
        let initial = data.len() >= 1200 && data[0] & 0xc0 == 0xc0;
        let inspect = match self.peer.as_ref() {
            Some(p) if initial && sniff != Some(false) => p.enabled().await,
            _ => false,
        };
        let (hint, held) = if inspect || (ip && sniff.unwrap_or(target.port() == 443)) {
            let Some((name, held, h3_initial)) = self.names.inspect(target.clone(), data) else {
                return Ok(None);
            };
            if name.is_some_and(|name| {
                rules.private_network_reserved() && is_private_overlay_host(name)
            }) {
                return Err(ErrorKind::PermissionDenied.into());
            }
            if h3_initial && inspect {
                if let (Some(peer), Some(name)) = (&self.peer, name) {
                    if let Some(http) = peer.select(&target, name, true).await? {
                        self.h3.open(target, http, self.tx.clone(), held, data)?;
                        return Ok(None);
                    }
                }
            }
            (name.filter(|_| ip), held)
        } else {
            (None, vec![])
        };
        let original_port = target.port();
        let host = hint.map(str::to_owned).unwrap_or_else(|| target.host());
        let key = (client, target.clone());
        let previous = self.pins.get(&key).and_then(Weak::upgrade);
        let (rule, feedback) = DATAGRAM
            .scope(previous.into(), async {
                let result = upstream(rules, dns, &mut target, true, hint).await?;
                if let Some(slot) = DATAGRAM.with(|cell| cell.take()) {
                    if self.pins.len() >= MAX_UDP_PEERS {
                        self.pins.retain(|_, v| v.strong_count() > 0)
                    }
                    if self.pins.len() < MAX_UDP_PEERS || self.pins.contains_key(&key) {
                        self.pins.insert(key, Shared::downgrade(&slot));
                    }
                }
                Ok::<_, io::Error>(result)
            })
            .await?;
        tracing::trace!(
            network = "udp", stage = "route", destination = ?target, quic_sni = hint,
            outbound = transport(rule.as_deref()), "encrypted route"
        );
        let Some(rule) = rule else {
            self.direct_host = host;
            self.direct_port = original_port;
            return Ok(Some((target, held)));
        };
        if !proxy_transport::is_tunnel(&rule) {
            if !self.reported_unsupported {
                tracing::warn!(
                    network = "udp",
                    outbound = transport(Some(&rule)),
                    stage = "route",
                    "HTTP CONNECT does not support UDP; select a Trojan, Shadowsocks, Hysteria 2, or TUIC upstream"
                );
                self.reported_unsupported = true;
            }
            return Ok(None);
        }
        for packet in held.iter().map(Vec::as_slice).chain(std::iter::once(data)) {
            self.flows.forward(
                client,
                (rule.clone(), feedback.clone()),
                target.host(),
                target.port(),
                packet,
                |rx| UdpFlow {
                    rx,
                    downstream: Downstream::Encrypted(
                        self.tx.clone(),
                        self.peer.as_ref().map(|p| {
                            p.flow(&host, bifrost_traffic::usage::Transport::Udp(original_port))
                        }),
                    ),
                },
            );
        }
        Ok(None)
    }
}

struct Scoped {
    base: std::sync::Arc<dyn RulesResolver>,
    policies: std::sync::Arc<bifrost_policy::policy::Center>,
    protocol: &'static str,
    user: String,
}
pub(super) fn scoped(
    base: std::sync::Arc<dyn RulesResolver>,
    policies: std::sync::Arc<bifrost_policy::policy::Center>,
    protocol: &'static str,
    user: &str,
) -> std::sync::Arc<dyn RulesResolver> {
    std::sync::Arc::new(Scoped {
        base,
        policies,
        protocol,
        user: user.to_owned(),
    })
}
impl RulesResolver for Scoped {
    fn private_network_reserved(&self) -> bool {
        self.policies.devices.private_network_reserved() || self.base.private_network_reserved()
    }
    fn network_features(&self) -> crate::server::NetworkFeatures {
        self.base.network_features()
    }
    fn values(&self) -> Fields {
        self.base.values()
    }
    fn has_response_rules_for_host(&self, host: &str) -> bool {
        self.base.has_response_rules_for_host(host)
    }
    fn has_breakpoint_rules_for_host(&self, host: &str) -> bool {
        self.base.has_breakpoint_rules_for_host(host)
    }
    fn has_tls_auto_intercept_route_rules_for_host(&self, host: &str) -> bool {
        self.base.has_tls_auto_intercept_route_rules_for_host(host)
    }
    fn resolve_with_context(
        &self,
        url: &str,
        method: &str,
        headers: &Fields,
        cookies: &Fields,
    ) -> crate::server::ResolvedRules {
        self.apply(url, || {
            self.base
                .resolve_with_context(url, method, headers, cookies)
        })
    }
    fn resolve_with_response_context(
        &self,
        url: &str,
        method: &str,
        headers: &Fields,
        cookies: &Fields,
        status: u16,
        response: &Fields,
    ) -> crate::server::ResolvedRules {
        self.apply(url, || {
            self.base
                .resolve_with_response_context(url, method, headers, cookies, status, response)
        })
    }
}

impl Scoped {
    fn apply(
        &self,
        url: &str,
        resolve: impl FnOnce() -> crate::server::ResolvedRules,
    ) -> crate::server::ResolvedRules {
        let blocked = || crate::server::ResolvedRules {
            route_unavailable: true,
            ..Default::default()
        };
        if self.private_network_reserved()
            && url::Url::parse(url)
                .ok()
                .and_then(|url| url.host_str().map(is_private_overlay_host))
                .unwrap_or(false)
        {
            return blocked();
        }
        if self.user.is_empty() {
            return resolve();
        }
        let snapshot = self.policies.view();
        if snapshot.broken {
            return blocked();
        }
        // An empty automatic policy cannot select a different exit. Other
        // protocols never need this extra lookup to send a TCP status.
        let managed = self.policies.devices.target(self.protocol, &self.user);
        let by_name = self.protocol == "hysteria2"
            && (!snapshot.document.routes.is_empty() || !snapshot.document.assignments.is_empty())
            && (managed.as_deref() == Some("auto")
                || snapshot.document.bindings.iter().any(|binding| {
                    binding.protocol == self.protocol
                        && binding.user == self.user
                        && binding.target == "auto"
                }));
        if managed.is_some() || !snapshot.document.bindings.is_empty() {
            let Ok(parsed) = url::Url::parse(url) else {
                return blocked();
            };
            let host = parsed
                .host_str()
                .unwrap_or_default()
                .trim_matches(['[', ']']);
            let d = match managed.as_deref() {
                Some(t) => snapshot
                    .document
                    .decide_account(self.protocol, &self.user, t, host),
                None => snapshot.document.decide(self.protocol, &self.user, host),
            };
            let previous = DATAGRAM.try_with(|cell| cell.take()).ok().flatten();
            let (d, slot) = snapshot.dispatch(d, self.protocol, &self.user, previous.as_ref());
            let _ = DATAGRAM.try_with(|cell| cell.replace(slot.clone()));
            self.policies
                .observe(&snapshot, self.protocol, &self.user, &d);
            match d.target {
                "deny" => return blocked(),
                "inherit" => {}
                _ => {
                    // Device policy owns the exit. Keep the application's
                    // header, body, breakpoint and mock rules on that route.
                    let mut rules = resolve();
                    // Only supersede a missing selection from the ordinary rule
                    // book. Required snapshots and independent denials still win.
                    if rules.route_unavailable
                        && !rules.subscription_unavailable
                        && rules
                            .rules
                            .iter()
                            .any(|r| r.protocol == bifrost_core::Protocol::Select)
                    {
                        rules.route_unavailable = false;
                    }
                    rules.host = None;
                    rules.host_protocol = None;
                    if d.proxy.is_some() && rules.ignored.all {
                        return blocked();
                    }
                    rules.proxy = if d.target == "direct" { None } else { d.proxy };
                    rules.upstream_feedback = slot.map(|lease| {
                        let permit = DATAGRAM.try_with(|_| ()).is_err().then(|| {
                            self.policies
                                .pool_permit(snapshot.revision, self.protocol, &self.user)
                        });
                        Shared::new(PoolFeedback(lease, permit))
                            as Shared<dyn crate::server::UpstreamFeedback>
                    });
                    rules.name_independent_route = d.target == "direct" && !by_name;
                    return rules;
                }
            }
        }
        let mut result = resolve();
        result.name_independent_route &= !by_name;
        result
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn translated_datagrams_restore_the_client_destination() {
        let target = "203.0.113.40:44990"
            .parse::<std::net::SocketAddr>()
            .unwrap();
        let peer = "[::1]:8080".parse().unwrap();
        assert_eq!(
            super::reply_source(&super::Address::SocketAddress(target), peer),
            target
        );
        assert_eq!(
            super::reply_source(
                &super::Address::DomainNameAddress("example.test".into(), 53),
                peer
            ),
            "[::1]:53".parse().unwrap()
        );
    }

    use super::*;
    use crate::server::ResolvedRules;
    use std::{collections::HashMap, sync::Arc};
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn pooled_exits_stick_to_associations_and_fail_closed() {
        let env = crate::runtime::test_support::TestProxyRuntime::builder().build();
        std::fs::write(
            env.data_dir().join("policies.json"),
            r#"{"revision":1,"history":[],"document":{
        "nodes":[{"id":"b","endpoint":"trojan://127.0.0.1:9011","credential":"EDGE_B"},
        {"id":"c","endpoint":"trojan://127.0.0.1:9012","credential":"EDGE_C"}],
        "groups":[{"id":"pool","mode":"weighted","options":["b","c"],"default":"b"}],
        "bindings":[{"protocol":"tuic","user":"app","target":"pool"}]}}"#,
        )
        .unwrap();
        let center = Arc::new(bifrost_policy::policy::Center::open(env.data_dir()));
        let rules = scoped(
            Arc::new(crate::server::NoOpRulesResolver),
            center,
            "tuic",
            "app",
        );
        let resolve = || rules.resolve("https://app.test/", "GET");
        let mut router = DatagramRouter::new();
        let client = "127.0.0.1:12000".parse().unwrap();
        let dst = address("app.test", 1234).unwrap();
        let dns = DnsResolver::new(false);
        for _ in 0..12 {
            assert!(router
                .direct(rules.as_ref(), &dns, client, dst.clone(), b"packet")
                .await
                .unwrap()
                .is_none());
            assert_eq!(router.pins.len(), 1);
        }
        let c = resolve();
        assert!(c.proxy.unwrap().ends_with("EDGE_C"));
        c.upstream_feedback.unwrap().failed();
        let b = resolve();
        assert!(b.proxy.unwrap().ends_with("EDGE_B"));
        b.upstream_feedback.unwrap().failed();
        assert!(resolve().check_route().is_err());
    }

    #[test]
    fn private_overlay_namespace_reservation() {
        for host in [
            "10.77.0.1",
            "10.77.0.255",
            "[::ffff:10.77.0.9]",
            "x.BIFROST.internal.",
            "bifrost.internal",
        ] {
            assert!(is_private_overlay_host(host), "{host}");
        }
        for host in [
            "10.77.1.1",
            "10.7.0.1",
            "bifrost.internal.example.org",
            "notbifrost.internal",
            "::1",
        ] {
            assert!(!is_private_overlay_host(host), "{host}");
        }
        let center = Arc::new(bifrost_policy::policy::Center::default());
        let rules = scoped(
            Arc::new(crate::server::NoOpRulesResolver),
            center.clone(),
            "tuic",
            "device",
        );
        let mut target = address("10.77.0.9", 7455).unwrap();
        assert!(select_route(rules.as_ref(), &mut target, false, None).is_ok());
        center.devices.attach(
            "wireguard",
            12345,
            bifrost_policy::policy::devices::Endpoint::Wireguard {
                public_key: "fixture".into(),
                reserved: vec![],
                private_network: true,
            },
            vec![],
        );
        assert_eq!(
            select_route(rules.as_ref(), &mut target, false, None)
                .unwrap_err()
                .kind(),
            ErrorKind::PermissionDenied
        );
        center.devices.detach("wireguard");
        assert!(select_route(rules.as_ref(), &mut target, true, None).is_err());
        let mut normal = address("192.0.2.33", 80).unwrap();
        assert!(select_route(rules.as_ref(), &mut normal, false, None).is_ok());
    }

    #[tokio::test]
    async fn vpn_inspection_rule_wrappers_preserve_features_and_response_filters() {
        struct Filters;
        impl RulesResolver for Filters {
            fn values(&self) -> Fields {
                Fields::from([("test".into(), "yes".into())])
            }
            fn network_features(&self) -> crate::server::NetworkFeatures {
                crate::server::NetworkFeatures {
                    sniff: Some(true),
                    ..Default::default()
                }
            }
            fn has_response_rules_for_host(&self, host: &str) -> bool {
                host == "app.test"
            }
            fn has_breakpoint_rules_for_host(&self, host: &str) -> bool {
                host == "app.test"
            }
            fn has_tls_auto_intercept_route_rules_for_host(&self, host: &str) -> bool {
                host == "app.test"
            }
            fn resolve_with_context(
                &self,
                _: &str,
                _: &str,
                _: &Fields,
                _: &Fields,
            ) -> ResolvedRules {
                ResolvedRules::default()
            }
            fn resolve_with_response_context(
                &self,
                url: &str,
                method: &str,
                headers: &Fields,
                cookies: &Fields,
                status: u16,
                response: &Fields,
            ) -> ResolvedRules {
                assert_eq!(url, "https://app.test/");
                assert_eq!(method, "POST");
                assert_eq!(headers["sent"], "yes");
                assert_eq!(cookies["fixture"], "1");
                assert_eq!(response["received"], "yes");
                ResolvedRules {
                    status_code: Some(status),
                    proxy: Some("trojan://127.0.0.1:8444".into()),
                    ..Default::default()
                }
            }
        }
        let wrapped = Arc::new(ListenerRules {
            inner: Arc::new(Filters),
            scheme: "trojan://",
            bound: "127.0.0.1:8444".parse().unwrap(),
            dual_stack: false,
            local: vec![],
        });
        let rules = scoped(wrapped, Arc::default(), "trojan", "alice");
        assert_eq!(rules.values()["test"], "yes");
        assert_eq!(rules.network_features().sniff, Some(true));
        assert!(rules.has_response_rules_for_host("app.test"));
        assert!(rules.has_breakpoint_rules_for_host("app.test"));
        assert!(!rules.has_breakpoint_rules_for_host("other.test"));
        assert!(rules.has_tls_auto_intercept_route_rules_for_host("app.test"));
        let out = rules.resolve_with_response_context(
            "https://app.test/",
            "POST",
            &Fields::from([("sent".into(), "yes".into())]),
            &Fields::from([("fixture".into(), "1".into())]),
            418,
            &Fields::from([("received".into(), "yes".into())]),
        );
        assert_eq!(out.status_code, Some(418));
        assert!(out.proxy.is_none());
    }

    #[test]
    fn fixed_device_exits_replace_only_superseded_selections() {
        struct Ordinary;
        impl RulesResolver for Ordinary {
            fn resolve_with_context(
                &self,
                url: &str,
                _: &str,
                _: &Fields,
                _: &Fields,
            ) -> ResolvedRules {
                let mut result = ResolvedRules {
                    route_unavailable: true,
                    subscription_unavailable: url.contains("cold.test"),
                    host: Some("127.0.0.1:9010".to_string()),
                    req_headers: vec![("x-app".into(), "yes".into())],
                    ..Default::default()
                };
                if !url.contains("independent.test") {
                    result.rules.push(crate::server::RuleValue {
                        pattern: "*".into(),
                        protocol: bifrost_core::Protocol::Select,
                        value: "missing".into(),
                        options: Default::default(),
                        rule_name: None,
                        raw: None,
                        line: None,
                        auto_tls_intercept: false,
                    });
                }
                result
            }
        }
        let env = crate::runtime::test_support::TestProxyRuntime::builder().build();
        std::fs::write(env.data_dir().join("policies.json"),r#"{"revision":1,"history":[],"document":{
        "nodes":[{"id":"edge","endpoint":"trojan://127.0.0.1:9011","credential":"EDGE"}],
        "bindings":[{"protocol":"hysteria2","user":"a","target":"direct"},{"protocol":"hysteria2","user":"b","target":"edge"},{"protocol":"hysteria2","user":"c","target":"deny"}]}}"#).unwrap();
        let center = Arc::new(bifrost_policy::policy::Center::open(env.data_dir()));
        let pick = |user| scoped(Arc::new(Ordinary), center.clone(), "hysteria2", user);
        for (user, exit) in [("a", None), ("b", Some("trojan://127.0.0.1:9011?env=EDGE"))] {
            let rules = pick(user);
            let route = rules.resolve("https://app.test/", "CONNECT");
            assert_eq!(route.req_headers[0].1, "yes");
            assert!(route.host.is_none());
            let mut target = address("app.test", 443).unwrap();
            assert_eq!(finish_route(&mut target, route).unwrap().0.as_deref(), exit);
            assert_eq!(target, address("app.test", 443).unwrap());
            for url in ["https://cold.test/", "https://independent.test/"] {
                assert!(rules.resolve(url, "CONNECT").check_route().is_err());
            }
        }
        assert!(pick("c")
            .resolve("https://app.test/", "CONNECT")
            .check_route()
            .is_err());
    }

    #[test]
    fn policy_identities_are_isolated() {
        let env = crate::runtime::test_support::TestProxyRuntime::builder().build();
        let path = env.data_dir().join("policies.json");
        std::fs::write(&path,r#"{"revision":1,"history":[],"document":{
           "nodes":[{"id":"edge","endpoint":"trojan://example.org:443","credential":"EDGE"}],
           "sets":[{"id":"names","entries":["route.test"]}],
           "groups":[{"id":"devices","options":["edge"],"default":"edge","mode":"fixed"}],
           "routes":[{"set":"names","group":"devices"}],
           "bindings":[{"protocol":"hysteria2","user":"mobile","target":"auto"},{"protocol":"ss","user":"same","target":"deny"},{"protocol":"trojan","user":"same","target":"edge"},{"protocol":"trojan","user":"other","target":"direct"}]}}"#).unwrap();
        let center = Arc::new(bifrost_policy::policy::Center::open(env.data_dir()));
        let pick = |protocol, user| {
            scoped(
                Arc::new(crate::server::NoOpRulesResolver),
                center.clone(),
                protocol,
                user,
            )
        };
        let url = "https://example.com/";
        assert!(
            !pick("hysteria2", "mobile")
                .resolve(url, "CONNECT")
                .name_independent_route
        );
        assert!(
            pick("hysteria2", "unbound")
                .resolve(url, "CONNECT")
                .name_independent_route
        );
        assert!(
            pick("trojan", "other")
                .resolve(url, "CONNECT")
                .name_independent_route
        );
        assert_eq!(
            pick("hysteria2", "mobile")
                .resolve("https://route.test/", "CONNECT")
                .proxy
                .as_deref(),
            Some("trojan://example.org:443?env=EDGE")
        );
        let active = pick("trojan", "same");
        assert_eq!(
            active.resolve(url, "CONNECT").proxy.as_deref(),
            Some("trojan://example.org:443?env=EDGE")
        );
        assert!(pick("ss", "same").resolve(url, "GET").route_unavailable);
        assert!(pick("trojan", "other").resolve(url, "GET").proxy.is_none());
        assert!(
            !pick("trojan", "unknown")
                .resolve(url, "GET")
                .route_unavailable
        );
        assert!(active.resolve("invalid", "GET").route_unavailable);
        assert!(active.network_features().sniff.is_none());
        std::fs::write(
            &path,
            r#"{"revision":2,"history":[],"document":{
            "bindings":[{"protocol":"hysteria2","user":"mobile","target":"auto"}]}}"#,
        )
        .unwrap();
        let empty = Arc::new(bifrost_policy::policy::Center::open(env.data_dir()));
        let auto = scoped(
            Arc::new(crate::server::NoOpRulesResolver),
            empty,
            "hysteria2",
            "mobile",
        );
        assert!(auto.resolve(url, "CONNECT").name_independent_route);
        std::fs::write(&path, "invalid").unwrap();
        let broken = Arc::new(bifrost_policy::policy::Center::open(env.data_dir()));
        assert!(
            scoped(
                Arc::new(crate::server::NoOpRulesResolver),
                broken,
                "ss",
                "same"
            )
            .resolve(url, "GET")
            .route_unavailable
        );
    }

    struct Routes(SocketAddr);
    impl RulesResolver for Routes {
        fn resolve_with_context(
            &self,
            url: &str,
            _: &str,
            _: &HashMap<String, String>,
            _: &HashMap<String, String>,
        ) -> ResolvedRules {
            match url {
                "https://route.example:443/" | "http://route.example:80/" => ResolvedRules {
                    host: Some(self.0.to_string()),
                    ..Default::default()
                },
                "http://rewrite.test:8080/" => ResolvedRules {
                    host: Some(self.0.to_string()),
                    route_unavailable: true,
                    ..Default::default()
                },
                "https://local.test/" => ResolvedRules {
                    proxy: Some(format!("trojan://127.0.0.1:{}?env=LOCAL", self.0.port())),
                    ..Default::default()
                },
                "https://192.0.2.2:443/" => ResolvedRules {
                    proxy: Some("https://proxy.example".to_string()),
                    ..Default::default()
                },
                _ => ResolvedRules::default(),
            }
        }
    }

    #[test]
    fn encrypted_rewrite_wins_over_an_unused_selection_for_tcp_and_udp() {
        let routes = Routes("127.0.0.1:9000".parse().unwrap());
        for udp in [false, true] {
            let mut target = address("rewrite.test", 8080).unwrap();
            let (proxy, _, _) = select_route(&routes, &mut target, udp, None).unwrap();
            assert!(proxy.is_none());
            assert_eq!(target, address("127.0.0.1", 9000).unwrap());
        }
    }

    #[test]
    fn encrypted_rewrite_uses_protocol_defaults_and_preserves_explicit_ports() {
        use bifrost_core::Protocol;
        struct Rewrite(Protocol, &'static str);
        impl RulesResolver for Rewrite {
            fn resolve_with_context(
                &self,
                _: &str,
                _: &str,
                _: &HashMap<String, String>,
                _: &HashMap<String, String>,
            ) -> ResolvedRules {
                ResolvedRules {
                    host: Some(self.1.into()),
                    host_protocol: Some(self.0),
                    ..Default::default()
                }
            }
        }
        for (proto, name, expected) in [
            (Protocol::Https, "backend.test", 443),
            (Protocol::Ws, "backend.test", 80),
            (Protocol::Host, "backend.test", 8443),
            (Protocol::Https, "backend.test:9443", 9443),
        ] {
            let mut target = address("origin.test", 8443).unwrap();
            select_route(&Rewrite(proto, name), &mut target, false, None).unwrap();
            assert_eq!(target, address("backend.test", expected).unwrap());
        }
    }

    #[tokio::test]
    async fn ip_route_precedence_and_prefix_replay() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dns = DnsResolver::new(false);
        let routes = Routes(listener.local_addr().unwrap());
        let mut fixed = address("192.0.2.2", 443).unwrap();
        assert_eq!(
            upstream(&routes, &dns, &mut fixed, false, Some("route.example"))
                .await
                .unwrap()
                .0
                .as_deref(),
            Some("https://proxy.example")
        );
        let mut router = DatagramRouter::new();
        let peer = listener.local_addr().unwrap();
        assert!(router
            .direct(&routes, &dns, peer, fixed, b"test")
            .await
            .unwrap()
            .is_none());
        assert!(router.reported_unsupported);
        for value in [
            None,
            Some("http://localhost"),
            Some("https://localhost"),
            Some("shadowsocks://localhost"),
            Some("trojan://localhost"),
        ] {
            assert!(!transport(value).contains("://"));
        }
        crate::ensure_crypto_provider();
        let config = bifrost_tls::client_config_builder()
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
        let mut hello = Vec::new();
        rustls::ClientConnection::new(Arc::new(config), "route.example".try_into().unwrap())
            .unwrap()
            .write_tls(&mut hello)
            .unwrap();
        for (port, data) in [
            (443, hello.as_slice()),
            (80, b"GET / HTTP/1.1\r\nHost: route.example\r\n\r\n"),
        ] {
            let mut src = data;
            let target = address("192.0.2.1", port).unwrap();
            let Next::Relay(_stream, sent) = connect(&mut src, &routes, &dns, target, "test", None)
                .await
                .unwrap()
            else {
                panic!()
            };
            assert_eq!(sent, data.len() as u64);
            let mut result = vec![0; data.len()];
            listener
                .accept()
                .await
                .unwrap()
                .0
                .read_exact(&mut result)
                .await
                .unwrap();
            assert_eq!(result, data);
        }
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn wildcard_listener_uses_its_ipv6_only_socket_option() {
        use socket2::{Domain, Socket, Type};
        for only_v6 in [true, false] {
            let socket = Socket::new(Domain::IPV6, Type::STREAM, None).unwrap();
            socket.set_only_v6(only_v6).unwrap();
            socket.set_nonblocking(true).unwrap();
            // Only inspect the bind. Do not accept traffic on a wildcard address.
            socket
                .bind(&"[::]:0".parse::<SocketAddr>().unwrap().into())
                .unwrap();
            let listener = tokio::net::TcpListener::from_std(socket.into()).unwrap();
            let inner = Arc::new(Routes(listener.local_addr().unwrap()));
            let routes = listener_rules(inner, "trojan://", &listener).unwrap();
            let result = routes.resolve("https://local.test/", "CONNECT");
            assert_eq!(result.proxy.is_some(), only_v6);
        }
    }

    #[tokio::test]
    async fn avoids_only_the_local_encrypted_listener() {
        let routes = ListenerRules {
            inner: Arc::new(Routes("127.0.0.1:80".parse().unwrap())),
            scheme: "trojan://",
            bound: "0.0.0.0:8444".parse().unwrap(),
            dual_stack: false,
            local: vec!["192.0.2.1".parse().unwrap()],
        };
        for host in ["localhost", "127.0.0.1", "192.0.2.1"] {
            assert!(routes.is_self(&format!("trojan://{host}:8444?env=LOCAL")));
        }
        for rule in [
            "trojan://192.0.2.2:8444",
            "trojan://127.0.0.1:8445",
            "trojan://exit.example:8444",
            "shadowsocks://127.0.0.1:8444",
            "trojan://[::1]:8444",
            "trojan://%",
        ] {
            assert!(!routes.is_self(rule));
        }
        let mut wildcard = ListenerRules {
            bound: "[::]:8444".parse().unwrap(),
            ..routes
        };
        assert!(!wildcard.is_self("trojan://127.0.0.1:8444?env=LOCAL"));
        wildcard.dual_stack = true;
        for host in ["127.0.0.1", "192.0.2.1", "[::1]"] {
            assert!(wildcard.is_self(&format!("trojan://{host}:8444?env=LOCAL")));
        }
        assert!(!wildcard.is_self("trojan://192.0.2.2:8444?env=REMOTE"));
        assert!(!wildcard.is_self("trojan://127.0.0.1:8445?env=OTHER"));
        assert!(!wildcard.is_self("shadowsocks://127.0.0.1:8444?env=OTHER"));
        let socket = tokio::net::TcpListener::bind("[::1]:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        let wrapped = listener_rules(wildcard.inner, "https://", &socket).unwrap();
        assert!(wrapped
            .resolve("https://192.0.2.2:443/", "CONNECT")
            .proxy
            .is_some());
        let listener = ListenerRules {
            inner: Arc::new(Routes(address)),
            bound: "[::1]:8444".parse().unwrap(),
            dual_stack: false,
            local: vec![],
            scheme: "trojan://",
        };
        assert!(listener.is_self("trojan://[::1]:8444?env=X"));
    }

    struct DnsRoute(String);
    impl RulesResolver for DnsRoute {
        fn resolve_with_context(
            &self,
            _: &str,
            _: &str,
            _: &HashMap<String, String>,
            _: &HashMap<String, String>,
        ) -> ResolvedRules {
            ResolvedRules {
                dns_servers: vec![self.0.clone()],
                ..Default::default()
            }
        }
    }

    #[tokio::test]
    async fn configured_dns_uses_the_selected_server_and_never_leaks_to_system() {
        let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let rules = DnsRoute(socket.local_addr().unwrap().to_string());
        let dns = DnsResolver::new(false).with_timeout(Duration::from_secs(2));
        let responder = tokio::spawn(async move {
            let mut packet = [0; 2048];
            loop {
                let (len, peer) = socket.recv_from(&mut packet).await.unwrap();
                let end = 12 + packet[12..len].iter().position(|b| *b == 0).unwrap() + 5;
                let is_a = packet[end - 4..end - 2] == [0, 1];
                let mut response = packet[..end].to_vec();
                response[2..12].copy_from_slice(&[0x81, 0x80, 0, 1, 0, is_a as u8, 0, 0, 0, 0]);
                if is_a {
                    response.extend_from_slice(&[
                        0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 192, 0, 2, 5,
                    ]);
                }
                socket.send_to(&response, peer).await.unwrap();
            }
        });
        for udp in [true, false] {
            let mut dst = address("probe.example.com", 443).unwrap();
            assert!(upstream(&rules, &dns, &mut dst, udp, None)
                .await
                .unwrap()
                .0
                .is_none());
            assert_eq!(dst, address("192.0.2.5", 443).unwrap());
        }
        responder.abort();
        let mut dst = address("probe.example.com", 443).unwrap();
        assert!(
            upstream(&DnsRoute("bad-dns".into()), &dns, &mut dst, false, None)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn hysteria_fixed_ip_does_not_read_before_status() {
        struct Fixed(SocketAddr);
        impl RulesResolver for Fixed {
            fn resolve_with_context(
                &self,
                url: &str,
                _: &str,
                _: &HashMap<String, String>,
                _: &HashMap<String, String>,
            ) -> ResolvedRules {
                assert_eq!(url, "http://127.0.0.1:80/");
                ResolvedRules {
                    host: Some(self.0.to_string()),
                    ..Default::default()
                }
            }
        }

        let origin = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let rules = Fixed(origin.local_addr().unwrap());
        let payload = b"GET / HTTP/1.1\r\nHost: route.test\r\n\r\n";
        let mut reader = payload.as_slice();
        let Next::Relay(_upstream, prefix) = prepare(
            &mut reader,
            &rules,
            &DnsResolver::new(false),
            address("127.0.0.1", 80).unwrap(),
            "hysteria2",
            None,
            true,
        )
        .await
        .unwrap() else {
            panic!("explicit IP route must relay");
        };
        assert!(prefix.is_empty());
        assert_eq!(reader, payload);
    }

    #[test]
    fn transport_classifies_quic_and_unknown_schemes() {
        assert_eq!(transport(None), "direct");
        assert_eq!(transport(Some("trojan://a:1")), "trojan");
        assert_eq!(transport(Some("shadowsocks://a:1")), "shadowsocks");
        assert_eq!(transport(Some("hysteria2://a:1")), "hysteria2");
        assert_eq!(transport(Some("tuic://a:1")), "tuic");
        assert_eq!(transport(Some("https://a:1")), "https");
        assert_eq!(transport(Some("http://a:1")), "http");
        assert_eq!(transport(Some("custom://a:1")), "unknown");
    }

    #[test]
    fn connect_timeout_and_structured_timeout_error_are_well_formed() {
        assert!(connect_timeout() >= Duration::from_secs(1));
        let err = log_connect_timeout(
            "hysteria2",
            "domain",
            "example.test:443",
            Instant::now(),
            Duration::from_secs(10),
        );
        assert_eq!(err.kind(), ErrorKind::TimedOut);
    }
}
