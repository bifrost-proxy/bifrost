use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::runtime::ProxyRuntime as AdminState;
use bifrost_core::{AccessDecision, BifrostError, ClientAccessControl, Result};
use bifrost_traffic::{TrafficRecord, TrafficType};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, RwLock};
use tracing::{debug, error, info};

use crate::dns::DnsResolver;
use crate::protocol::QuicPacketDetector;
use crate::proxy::{
    encrypted::{
        inspect::{self, h3_in, Inspector},
        sniff, UdpFlow,
    },
    http::proxy_transport,
};
use crate::server::{ProxyConfig, RulesResolver};

use super::tcp::SocksAddress;
use shadowsocks::relay::socks5::Address;

enum UdpRoute {
    Reject,
    Direct(SocksAddress, u16, Vec<String>),
    Encrypted {
        rule: String,
        feedback: crate::SelectionFeedback,
        host: String,
        port: u16,
    },
}

// Keep an association per downstream client, destination and selected upstream.
// Dropping the relay aborts its workers and closes their upstream sockets.
#[derive(Default)]
pub(crate) struct EncryptedFlows {
    senders: HashMap<(SocketAddr, String, u16, String), mpsc::Sender<Vec<u8>>>,
    workers: tokio::task::JoinSet<()>,
}

impl EncryptedFlows {
    pub(crate) fn forward(
        &mut self,
        client: SocketAddr,
        route: (String, crate::SelectionFeedback),
        host: String,
        port: u16,
        payload: &[u8],
        create: impl FnOnce(mpsc::Receiver<Vec<u8>>) -> UdpFlow,
    ) {
        let (rule, feedback) = route;
        let key = (client, host, port, rule);
        if let Some(tx) = self.senders.get(&key).filter(|tx| !tx.is_closed()) {
            let _ = tx.try_send(payload.to_vec());
            return;
        }
        self.senders.retain(|_, tx| !tx.is_closed());
        while self.workers.try_join_next().is_some() {}
        if self.workers.len() >= 256 {
            return;
        }
        let (tx, rx) = mpsc::channel(8);
        let _ = tx.try_send(payload.to_vec());
        let flow = create(rx);
        self.senders.insert(key.clone(), tx);
        let (_, host, port, rule) = key;
        self.workers.spawn(async move {
            if let Err(err) = proxy_transport::associate(&rule, &host, port, flow, feedback.as_deref()).await {
                let category = match err {
                    BifrostError::Config(_) | BifrostError::Parse(_) => "configuration",
                    BifrostError::Tls(_) => "tls",
                    BifrostError::Io(_) => "io",
                    _ => "upstream",
                };
                debug!(stage="udp_associate", destination=?host, port, category, "Encrypted UDP association closed");
            }
        });
    }
}

const UDP_BUFFER_SIZE: usize = 65535;
const SESSION_TIMEOUT: Duration = Duration::from_secs(300);
const CLEANUP_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub struct UdpSession {
    pub client_addr: SocketAddr,
    pub relay_socket: Arc<UdpSocket>,
    pub last_activity: Instant,
    pub bytes_sent: Arc<AtomicU64>,
    pub bytes_received: Arc<AtomicU64>,
    pub packet_count: Arc<AtomicU64>,
    pub req_id: String,
}

impl UdpSession {
    pub(crate) fn new(client_addr: SocketAddr, relay_socket: Arc<UdpSocket>) -> Self {
        Self {
            client_addr,
            relay_socket,
            last_activity: Instant::now(),
            bytes_sent: Arc::default(),
            bytes_received: Arc::default(),
            packet_count: Arc::default(),
            req_id: generate_udp_session_id(),
        }
    }

    fn record(
        &self,
        state: &AdminState,
        dest_addr: &SocksAddress,
        dest_port: u16,
        rules: &Option<Arc<dyn RulesResolver>>,
        is_quic: bool,
        listener_port: u16,
    ) {
        state
            .metrics_collector
            .increment_connections_by_type(TrafficType::Socks5);

        let host_str = match dest_addr {
            SocksAddress::IPv4(ip) => ip.to_string(),
            SocksAddress::IPv6(ip) => ip.to_string(),
            SocksAddress::DomainName(domain) => domain.clone(),
        };

        let mut record = TrafficRecord::new(
            self.req_id.clone(),
            "UDP".to_string(),
            format!("udp://{}:{}", host_str, dest_port),
        );
        record.status = 200;
        record.protocol = "socks5-udp".to_string();
        record.host = host_str.clone();
        record.is_tunnel = true;
        record.client_ip = self.client_addr.ip().to_string();
        record.listener_port = listener_port;

        if let Some(rules) = rules {
            let scheme = if is_quic || dest_port == 443 {
                "https"
            } else {
                "http"
            };
            let endpoint = crate::proxy::http::format_connection_endpoint(&host_str, dest_port);
            let url = format!("{scheme}://{endpoint}/");
            let resolved_rules = rules.resolve(&url, "GET");
            record.has_rule_hit = !resolved_rules.rules.is_empty()
                || resolved_rules.host.is_some()
                || resolved_rules.proxy.is_some();
            record.matched_rules = crate::utils::build_matched_rules(&resolved_rules);
        }

        state.record_traffic(record);

        info!(
            "[{}] SOCKS5 UDP session created for {} -> {}:{}",
            self.req_id, self.client_addr, host_str, dest_port
        );
    }

    pub(crate) fn sent(&self, admin_state: Option<&AdminState>, len: usize) {
        self.packet_count.fetch_add(1, Ordering::Relaxed);
        let payload_len = len as u64;
        self.bytes_sent.fetch_add(payload_len, Ordering::Relaxed);

        if let Some(state) = admin_state {
            state
                .metrics_collector
                .add_bytes_sent_by_type(TrafficType::Socks5, payload_len);
            state
                .metrics_collector
                .increment_requests_by_type(TrafficType::Socks5);

            let total_sent = self.bytes_sent.load(Ordering::Relaxed);
            state.update_traffic_by_id(&self.req_id, move |record| {
                record.request_size = total_sent as usize;
                record.upload_bytes = total_sent as usize;
            });
        }
    }
}

static UDP_SESSION_COUNTER: AtomicU64 = AtomicU64::new(1);

fn generate_udp_session_id() -> String {
    let id = UDP_SESSION_COUNTER.fetch_add(1, Ordering::SeqCst);
    format!("UDP-{:06}", id)
}

// A single SOCKS5 association can alternate between IPv4 and IPv6 destinations.
type DirectSessions = Arc<RwLock<HashMap<(SocketAddr, bool), UdpSession>>>;

struct SocksClientH3 {
    names: sniff::QuicHints<Address>,
    h3: h3_in::Sessions,
    replies_tx: mpsc::Sender<(Address, Vec<u8>)>,
    last_active: Instant,
}

const MAX_H3_CLIENTS: usize = 256;

#[derive(Default)]
struct SocksH3Router {
    clients: HashMap<SocketAddr, SocksClientH3>,
    forwarders: tokio::task::JoinSet<()>,
}

impl SocksH3Router {
    fn prune(&mut self) {
        while self.forwarders.try_join_next().is_some() {}
        let now = Instant::now();
        self.clients
            .retain(|_, state| now.duration_since(state.last_active) < SESSION_TIMEOUT);
    }

    async fn try_intercept(
        &mut self,
        relay_socket: &Arc<UdpSocket>,
        src_addr: SocketAddr,
        dest: (&SocksAddress, u16),
        payload: &[u8],
        rules: &Option<Arc<dyn RulesResolver>>,
        inspector: &Option<Arc<Inspector>>,
    ) -> std::io::Result<bool> {
        let (dest_addr, dest_port) = dest;
        let (Some(rules), Some(inspector_ref)) = (rules, inspector) else {
            return Ok(false);
        };
        if rules.network_features().sniff == Some(false) {
            return Ok(false);
        }
        let target = match dest_addr {
            SocksAddress::IPv4(ip) => {
                Address::SocketAddress(SocketAddr::new((*ip).into(), dest_port))
            }
            SocksAddress::IPv6(ip) => {
                Address::SocketAddress(SocketAddr::new((*ip).into(), dest_port))
            }
            SocksAddress::DomainName(domain) => {
                Address::DomainNameAddress(domain.clone(), dest_port)
            }
        };
        if let Some(client) = self.clients.get_mut(&src_addr) {
            client.last_active = Instant::now();
            if client.h3.forward(&target, payload) {
                return Ok(true);
            }
        }
        let initial = payload.len() >= 1200 && payload[0] & 0xc0 == 0xc0;
        if !initial {
            return Ok(false);
        }
        let Some(peer) = inspect::peer(
            &Some(Arc::clone(inspector_ref)),
            rules,
            "socks5",
            "",
            src_addr,
        ) else {
            return Ok(false);
        };
        if !peer.enabled().await {
            return Ok(false);
        }
        self.prune();
        if !self.clients.contains_key(&src_addr) && self.clients.len() >= MAX_H3_CLIENTS {
            return Ok(false);
        }
        let client = self.clients.entry(src_addr).or_insert_with(|| {
            let (tx, mut rx) = mpsc::channel::<(Address, Vec<u8>)>(64);
            let socket = Arc::clone(relay_socket);
            self.forwarders.spawn(async move {
                while let Some((from, data)) = rx.recv().await {
                    let packet = UdpRelay::build_udp_response(&from, &data);
                    if let Err(err) = socket.send_to(&packet, src_addr).await {
                        debug!("SOCKS5 UDP H3 reply failed for {}: {}", src_addr, err);
                        break;
                    }
                }
            });
            SocksClientH3 {
                names: sniff::QuicHints::default(),
                h3: h3_in::Sessions::default(),
                replies_tx: tx,
                last_active: Instant::now(),
            }
        });
        let Some((name, held, h3_initial)) = client.names.inspect(target.clone(), payload) else {
            return Ok(true);
        };
        if h3_initial {
            if let Some(name) = name {
                if let Some(http) = peer.select(&target, name, true).await? {
                    client
                        .h3
                        .open(target, http, client.replies_tx.clone(), held, payload)?;
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

pub struct UdpRelay {
    bind_addr: SocketAddr,
    sessions: DirectSessions,
    shutdown_tx: Option<mpsc::Sender<()>>,
    rules: Option<Arc<dyn RulesResolver>>,
    proxy_config: Option<ProxyConfig>,
    admin_state: Option<Arc<AdminState>>,
    dns_resolver: Option<Arc<DnsResolver>>,
    access_control: Option<Arc<RwLock<ClientAccessControl>>>,
    inspector: Option<Arc<Inspector>>,
}

impl UdpRelay {
    pub fn new(bind_addr: SocketAddr) -> Self {
        Self {
            bind_addr,
            sessions: Arc::new(RwLock::new(HashMap::new())),
            shutdown_tx: None,
            rules: None,
            proxy_config: None,
            admin_state: None,
            dns_resolver: None,
            access_control: None,
            inspector: None,
        }
    }

    pub(crate) fn with_inspector(mut self, inspector: Option<Arc<Inspector>>) -> Self {
        self.inspector = inspector;
        self
    }

    pub fn with_access_control(mut self, access_control: Arc<RwLock<ClientAccessControl>>) -> Self {
        self.access_control = Some(access_control);
        self
    }

    pub fn with_rules(mut self, rules: Arc<dyn RulesResolver>) -> Self {
        self.rules = Some(rules);
        self
    }

    pub fn with_proxy_config(mut self, proxy_config: ProxyConfig) -> Self {
        self.proxy_config = Some(proxy_config);
        self
    }

    #[allow(dead_code)]
    pub fn with_admin_state(mut self, admin_state: Option<Arc<AdminState>>) -> Self {
        self.admin_state = admin_state;
        self
    }

    pub fn with_dns_resolver(mut self, dns_resolver: Arc<DnsResolver>) -> Self {
        self.dns_resolver = Some(dns_resolver);
        self
    }

    pub async fn start(&mut self) -> Result<SocketAddr> {
        let socket = UdpSocket::bind(self.bind_addr).await.map_err(|e| {
            BifrostError::Network(format!(
                "Failed to bind UDP relay on {}: {}",
                self.bind_addr, e
            ))
        })?;

        let local_addr = socket.local_addr().map_err(|e| {
            BifrostError::Network(format!("Failed to get UDP relay local address: {}", e))
        })?;

        info!("SOCKS5 UDP relay listening on {}", local_addr);
        let listener_port = local_addr.port();

        let socket = Arc::new(socket);
        let sessions = Arc::clone(&self.sessions);

        let (shutdown_tx, mut shutdown_rx) = mpsc::channel::<()>(1);
        self.shutdown_tx = Some(shutdown_tx);

        let relay_socket = Arc::clone(&socket);
        let relay_sessions = Arc::clone(&sessions);
        let rules = self.rules.clone();
        let dns_resolver = self.dns_resolver.clone();
        let admin_state = self.admin_state.clone();
        let access_control = self.access_control.clone();
        let inspector = self.inspector.clone();
        let verbose = self
            .proxy_config
            .as_ref()
            .map(|c| c.verbose_logging)
            .unwrap_or(false);

        tokio::spawn(async move {
            let mut encrypted = EncryptedFlows::default();
            let mut h3_router = SocksH3Router::default();
            let mut buf = vec![0u8; UDP_BUFFER_SIZE];

            loop {
                tokio::select! {
                    result = relay_socket.recv_from(&mut buf) => {
                        match result {
                            Ok((len, src_addr)) => {
                                if let Err(e) = Self::handle_packet_with_h3(
                                    &mut encrypted,
                                    &mut h3_router,
                                    &relay_socket,
                                    &relay_sessions,
                                    &buf[..len],
                                    src_addr,
                                    &rules,
                                    &dns_resolver,
                                    &admin_state,
                                    &access_control,
                                    &inspector,
                                    verbose,
                                    listener_port,
                                ).await {
                                    debug!("UDP relay packet error from {}: {}", src_addr, e);
                                }
                            }
                            Err(e) => {
                                error!("UDP relay recv error: {}", e);
                            }
                        }
                    }
                    _ = shutdown_rx.recv() => {
                        info!("UDP relay shutting down");
                        break;
                    }
                }
            }
        });

        let cleanup_sessions = Arc::clone(&sessions);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(CLEANUP_INTERVAL).await;
                Self::cleanup_sessions(&cleanup_sessions).await;
            }
        });

        Ok(local_addr)
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    async fn handle_packet(
        encrypted: &mut EncryptedFlows,
        relay_socket: &Arc<UdpSocket>,
        sessions: &DirectSessions,
        data: &[u8],
        src_addr: SocketAddr,
        rules: &Option<Arc<dyn RulesResolver>>,
        dns_resolver: &Option<Arc<DnsResolver>>,
        admin_state: &Option<Arc<AdminState>>,
        access_control: &Option<Arc<RwLock<ClientAccessControl>>>,
        verbose: bool,
        listener_port: u16,
    ) -> Result<()> {
        let mut h3_router = SocksH3Router::default();
        Self::handle_packet_with_h3(
            encrypted,
            &mut h3_router,
            relay_socket,
            sessions,
            data,
            src_addr,
            rules,
            dns_resolver,
            admin_state,
            access_control,
            &None,
            verbose,
            listener_port,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_packet_with_h3(
        encrypted: &mut EncryptedFlows,
        h3_router: &mut SocksH3Router,
        relay_socket: &Arc<UdpSocket>,
        sessions: &DirectSessions,
        data: &[u8],
        src_addr: SocketAddr,
        rules: &Option<Arc<dyn RulesResolver>>,
        dns_resolver: &Option<Arc<DnsResolver>>,
        admin_state: &Option<Arc<AdminState>>,
        access_control: &Option<Arc<RwLock<ClientAccessControl>>>,
        inspector: &Option<Arc<Inspector>>,
        verbose: bool,
        listener_port: u16,
    ) -> Result<()> {
        if let Some(ref ac) = access_control {
            let decision = {
                let access_control = ac.read().await;
                access_control.check_access(&src_addr.ip())
            };

            match decision {
                AccessDecision::Allow => {}
                AccessDecision::Deny => {
                    debug!(
                        "SOCKS5 UDP: Access denied for client {} (not in whitelist)",
                        src_addr.ip()
                    );
                    return Ok(());
                }
                AccessDecision::Prompt(ip) => {
                    {
                        let ac = access_control.as_ref().unwrap().read().await;
                        ac.add_pending_authorization(ip);
                    }
                    debug!(
                        "SOCKS5 UDP: Access pending approval for client {}",
                        src_addr.ip()
                    );
                    return Ok(());
                }
            }
        }

        if data.len() < 10 {
            return Err(BifrostError::Parse("UDP packet too short".to_string()));
        }

        let rsv = u16::from_be_bytes([data[0], data[1]]);
        let frag = data[2];
        let atyp = data[3];

        if rsv != 0 {
            return Err(BifrostError::Parse("Invalid RSV field".to_string()));
        }

        if frag != 0 {
            debug!("UDP fragmentation not supported, dropping packet");
            return Ok(());
        }

        let (dest_addr, dest_port, payload_offset) = Self::parse_address(atyp, &data[4..])?;

        let private_reserved = crate::dns::private_reserved(admin_state.as_deref())
            || rules.as_ref().is_some_and(|r| r.private_network_reserved());
        let host = match &dest_addr {
            SocksAddress::IPv4(ip) => ip.to_string(),
            SocksAddress::IPv6(ip) => ip.to_string(),
            SocksAddress::DomainName(name) => name.clone(),
        };
        crate::dns::guard_host(private_reserved, &host)
            .map_err(|e| BifrostError::Network(e.to_string()))?;
        let payload = &data[4 + payload_offset..];

        let is_quic = Self::is_quic_packet(payload);

        debug!(
            "UDP relay: {} -> {:?}:{} ({} bytes, quic={})",
            src_addr,
            dest_addr,
            dest_port,
            payload.len(),
            is_quic
        );

        if h3_router
            .try_intercept(
                relay_socket,
                src_addr,
                (&dest_addr, dest_port),
                payload,
                rules,
                inspector,
            )
            .await
            .map_err(|e| BifrostError::Network(e.to_string()))?
        {
            return Ok(());
        }

        let (final_host, final_port, dns_servers) =
            match Self::apply_rules(&dest_addr, dest_port, rules, is_quic, verbose) {
                UdpRoute::Encrypted {
                    rule,
                    host,
                    port,
                    feedback,
                } => {
                    // The worker owns its session and uses the downstream socket
                    // for replies. Never create a direct socket or resolve the target locally.
                    encrypted.forward(src_addr, (rule, feedback), host, port, payload, |rx| {
                        let session = UdpSession::new(src_addr, relay_socket.clone());
                        if let Some(state) = admin_state {
                            session.record(
                                state,
                                &dest_addr,
                                dest_port,
                                rules,
                                is_quic,
                                listener_port,
                            );
                        }
                        UdpFlow::socks(rx, session, admin_state.clone())
                    });
                    return Ok(());
                }
                UdpRoute::Reject => {
                    tracing::warn!(
                        network = "udp",
                        stage = "route",
                        "UDP blocked by unsupported upstream or invalid rewrite"
                    );
                    return Ok(());
                }
                UdpRoute::Direct(addr, port, dns) => (addr, port, dns),
            };

        let target_addr = match &final_host {
            SocksAddress::IPv4(ip) => SocketAddr::new((*ip).into(), final_port),
            SocksAddress::IPv6(ip) => SocketAddr::new((*ip).into(), final_port),
            SocksAddress::DomainName(domain) => {
                crate::dns::guard_host(private_reserved, domain)
                    .map_err(|e| BifrostError::Network(e.to_string()))?;
                if dns_servers.is_empty() {
                    crate::dns::guarded_os_addrs(private_reserved, domain, final_port)
                        .await?
                        .into_iter()
                        .next()
                        .ok_or_else(|| BifrostError::Network("No address resolved".into()))?
                } else {
                    let resolver = dns_resolver
                        .as_ref()
                        .ok_or_else(|| BifrostError::Config("missing UDP resolver".into()))?;
                    let ip = resolver
                        .resolve(domain, &dns_servers)
                        .await?
                        .ok_or_else(|| BifrostError::Network("No configured DNS answer".into()))?;
                    SocketAddr::new(ip, final_port)
                }
            }
        };

        crate::dns::guard_addresses(private_reserved, &[target_addr])
            .map_err(|e| BifrostError::Network(e.to_string()))?;
        let ipv6 = target_addr.is_ipv6();
        let key = (src_addr, ipv6);
        let existing = sessions.read().await.get(&key).cloned();
        let session = if let Some(mut session) = existing {
            session.last_activity = Instant::now();
            sessions.write().await.insert(key, session.clone());
            session
        } else {
            let new_socket = UdpSocket::bind(if ipv6 { "[::]:0" } else { "0.0.0.0:0" })
                .await
                .map_err(|e| {
                    BifrostError::Network(format!("Failed to create relay socket: {}", e))
                })?;
            let session = UdpSession::new(src_addr, Arc::new(new_socket));
            sessions.write().await.insert(key, session.clone());
            if let Some(state) = admin_state {
                session.record(state, &dest_addr, dest_port, rules, is_quic, listener_port);
            }

            let response_socket = Arc::clone(&session.relay_socket);
            let main_relay = Arc::clone(relay_socket);
            let client = src_addr;
            let session_bytes_received_clone = Arc::clone(&session.bytes_received);
            let admin_state_clone = admin_state.clone();
            let req_id_clone = session.req_id.clone();

            tokio::spawn(async move {
                let mut buf = vec![0u8; UDP_BUFFER_SIZE];
                loop {
                    match tokio::time::timeout(SESSION_TIMEOUT, response_socket.recv_from(&mut buf))
                        .await
                    {
                        Ok(Ok((len, remote_addr))) => {
                            session_bytes_received_clone.fetch_add(len as u64, Ordering::Relaxed);

                            let response =
                                Self::build_udp_response(&remote_addr.into(), &buf[..len]);

                            if let Err(e) = main_relay.send_to(&response, client).await {
                                debug!("Failed to send UDP response to client: {}", e);
                                break;
                            }

                            if let Some(ref state) = admin_state_clone {
                                state.usage.progress(&req_id_clone, 0, len as u64);
                                state
                                    .metrics_collector
                                    .add_bytes_received_by_type(TrafficType::Socks5, len as u64);
                            }
                        }
                        Ok(Err(e)) => {
                            debug!("UDP session recv error: {}", e);
                            break;
                        }
                        Err(_) => {
                            debug!("UDP session timeout for client {}", client);
                            break;
                        }
                    }
                }

                if let Some(ref state) = admin_state_clone {
                    state
                        .metrics_collector
                        .decrement_connections_by_type(TrafficType::Socks5);

                    let total_received = session_bytes_received_clone.load(Ordering::Relaxed);
                    state.update_traffic_by_id(&req_id_clone, move |record| {
                        record.response_size = total_received as usize;
                        record.download_bytes = total_received as usize;
                    });

                    debug!(
                        "[{}] SOCKS5 UDP session closed, received={} bytes",
                        req_id_clone, total_received
                    );
                }
            });

            session
        };

        session.sent(admin_state.as_deref(), payload.len());
        session
            .relay_socket
            .send_to(payload, target_addr)
            .await
            .map_err(|e| BifrostError::Network(format!("Failed to send UDP packet: {}", e)))?;

        Ok(())
    }

    fn parse_address(atyp: u8, data: &[u8]) -> Result<(SocksAddress, u16, usize)> {
        SocksAddress::parse_from_bytes(atyp, data)
    }

    fn is_quic_packet(data: &[u8]) -> bool {
        QuicPacketDetector::is_quic_packet(data)
    }

    fn apply_rules(
        dest_addr: &SocksAddress,
        dest_port: u16,
        rules: &Option<Arc<dyn RulesResolver>>,
        is_quic: bool,
        verbose: bool,
    ) -> UdpRoute {
        let Some(rules) = rules else {
            return UdpRoute::Direct(dest_addr.clone(), dest_port, vec![]);
        };

        let host_str = match dest_addr {
            SocksAddress::IPv4(ip) => ip.to_string(),
            SocksAddress::IPv6(ip) => ip.to_string(),
            SocksAddress::DomainName(domain) => domain.clone(),
        };

        let scheme = if is_quic || dest_port == 443 {
            "https"
        } else {
            "http"
        };
        let endpoint = crate::proxy::http::format_connection_endpoint(&host_str, dest_port);
        let url = format!("{scheme}://{endpoint}/");

        let resolved = rules.resolve(&url, "GET");

        if resolved.effective_route_unavailable() {
            return UdpRoute::Reject;
        }
        if resolved.ignored.all {
            return UdpRoute::Direct(dest_addr.clone(), dest_port, vec![]);
        }
        if let Some(rule) = resolved
            .proxy
            .filter(|_| resolved.ignored.host || resolved.host.is_none())
        {
            if !proxy_transport::is_tunnel(&rule) {
                return UdpRoute::Reject;
            }
            return UdpRoute::Encrypted {
                rule,
                feedback: resolved.upstream_feedback,
                host: host_str,
                port: dest_port,
            };
        }
        let dns_servers = resolved.dns_servers;
        if let Some(host_rule) = resolved.host.filter(|_| !resolved.ignored.host) {
            let Some((new_host, port, _)) = crate::proxy::http::parse_host_rule(&host_rule) else {
                return UdpRoute::Reject;
            };
            let new_host = new_host.trim_matches(['[', ']']).to_string();
            let new_port = port.unwrap_or(dest_port);
            if verbose {
                info!(
                    "UDP relay: host rule applied - {}:{} -> {}:{}",
                    host_str, dest_port, new_host, new_port
                );
            }

            if let Ok(ipv4) = new_host.parse::<std::net::Ipv4Addr>() {
                return UdpRoute::Direct(SocksAddress::IPv4(ipv4), new_port, dns_servers);
            }
            if let Ok(ipv6) = new_host.parse::<std::net::Ipv6Addr>() {
                return UdpRoute::Direct(SocksAddress::IPv6(ipv6), new_port, dns_servers);
            }
            return UdpRoute::Direct(SocksAddress::DomainName(new_host), new_port, dns_servers);
        }

        UdpRoute::Direct(dest_addr.clone(), dest_port, dns_servers)
    }

    pub(crate) fn build_udp_response(remote_addr: &Address, payload: &[u8]) -> Vec<u8> {
        let mut response = Vec::with_capacity(3 + remote_addr.serialized_len() + payload.len());
        response.extend_from_slice(&[0; 3]);
        remote_addr.write_to_buf(&mut response);
        response.extend_from_slice(payload);
        response
    }

    async fn cleanup_sessions(sessions: &DirectSessions) {
        let now = Instant::now();
        let mut sessions_write = sessions.write().await;
        let before = sessions_write.len();

        sessions_write
            .retain(|_, session| now.duration_since(session.last_activity) < SESSION_TIMEOUT);

        let after = sessions_write.len();
        if before != after {
            debug!("UDP relay: cleaned up {} expired sessions", before - after);
        }
    }

    #[allow(dead_code)]
    pub async fn shutdown(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(()).await;
        }
    }
}

impl Drop for UdpRelay {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.try_send(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tcp::AddressType;
    use super::*;
    use crate::server::ResolvedRules;
    use tokio::time::timeout;

    #[derive(Clone)]
    struct StaticRules(ResolvedRules);

    impl RulesResolver for StaticRules {
        fn resolve_with_context(
            &self,
            _url: &str,
            _method: &str,
            _req_headers: &HashMap<String, String>,
            _req_cookies: &HashMap<String, String>,
        ) -> ResolvedRules {
            self.0.clone()
        }
    }

    #[test]
    fn udp_rewrite_wins_over_an_unused_selection() {
        let rules = ResolvedRules {
            host: Some("127.0.0.1:8053".into()),
            route_unavailable: true,
            ..Default::default()
        };
        let resolver: Option<Arc<dyn RulesResolver>> = Some(Arc::new(StaticRules(rules)));
        let route = UdpRelay::apply_rules(
            &SocksAddress::DomainName("target.test".into()),
            53,
            &resolver,
            false,
            false,
        );
        assert!(
            matches!(route, UdpRoute::Direct(SocksAddress::IPv4(ip), 8053, _) if ip.is_loopback())
        );
    }

    #[test]
    fn unsupported_udp_does_not_fall_back_to_an_unintended_exit() {
        let route = |rules: ResolvedRules| {
            let resolver: Option<Arc<dyn RulesResolver>> = Some(Arc::new(StaticRules(rules)));
            UdpRelay::apply_rules(
                &SocksAddress::DomainName("target.test".into()),
                53,
                &resolver,
                false,
                false,
            )
        };
        assert!(matches!(
            route(ResolvedRules {
                route_unavailable: true,
                ..Default::default()
            }),
            UdpRoute::Reject
        ));
        assert!(matches!(
            route(ResolvedRules {
                proxy: Some("http://localhost:8080".into()),
                ..Default::default()
            }),
            UdpRoute::Reject
        ));
        assert!(matches!(
            route(ResolvedRules {
                host: Some("127.0.0.1:8053".into()),
                proxy: Some("http://localhost:8080".into()),
                ..Default::default()
            }),
            UdpRoute::Direct(SocksAddress::IPv4(ip), 8053, _) if ip.is_loopback()
        ));
        assert!(matches!(
            route(ResolvedRules {
                host: Some("".into()),
                ..Default::default()
            }),
            UdpRoute::Reject
        ));
        assert!(matches!(
            route(ResolvedRules {
                proxy: Some("trojan://127.0.0.1:443?env=TEST".into()),
                ..Default::default()
            }),
            UdpRoute::Encrypted { port: 53, .. }
        ));
        assert!(
            matches!(route(ResolvedRules{host:Some("[::1]:8053".into()),dns_servers:vec!["::1".into()],..Default::default()}),UdpRoute::Direct(SocksAddress::IPv6(ip),8053,dns) if ip.is_loopback() && dns==["::1"])
        );
        let mut ignored = ResolvedRules::default();
        ignored.ignored.all = true;
        assert!(matches!(route(ignored), UdpRoute::Direct(_, 53, _)));
    }

    #[tokio::test]
    async fn udp_route_changes_do_not_reuse_a_direct_session_after_rejection() {
        let origin = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = origin.local_addr().unwrap();
        let relay = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let source = client.local_addr().unwrap();
        let sessions = DirectSessions::default();
        let mut flows = EncryptedFlows::default();
        let resolver = Arc::new(DnsResolver::new(false));
        let admin = crate::runtime::test_support::TestProxyRuntime::builder()
            .port(19512)
            .build();
        let state = admin.state();

        // A domain-form IP literal is legal in SOCKS5. Use a reachable
        // destination throughout so an accidental direct fallback is visible.
        let configured = ResolvedRules {
            dns_servers: vec!["127.0.0.1:9".into()],
            ..Default::default()
        };
        let http = ResolvedRules {
            proxy: Some("http://127.0.0.1:8080".into()),
            ..Default::default()
        };
        let unavailable = ResolvedRules {
            route_unavailable: true,
            ..Default::default()
        };
        let encrypted = ResolvedRules {
            proxy: Some("trojan://127.0.0.1:443?env=UNCONFIGURED_UDP_FIXTURE".into()),
            ..Default::default()
        };
        let mut packet = vec![0, 0, 0, AddressType::DomainName as u8, 9];
        packet.extend_from_slice(b"127.0.0.1");
        packet.extend_from_slice(&addr.port().to_be_bytes());
        packet.push(0);
        for (index, rules) in [configured.clone(), configured, http, unavailable, encrypted]
            .into_iter()
            .enumerate()
        {
            *packet.last_mut().unwrap() = index as u8;
            let result = UdpRelay::handle_packet(
                &mut flows,
                &relay,
                &sessions,
                &packet,
                source,
                &Some(Arc::new(StaticRules(rules)) as Arc<dyn RulesResolver>),
                &(index != 0).then(|| resolver.clone()),
                &Some(state.clone()),
                &None,
                false,
                19512,
            )
            .await;
            if index == 0 {
                assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains("missing UDP resolver"));
                assert!(sessions.read().await.is_empty());
            } else {
                result.unwrap();
            }
        }
        let mut buf = [0; 32];
        let n = timeout(Duration::from_secs(3), origin.recv(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&buf[..n], &[1]);
        assert_eq!(flows.workers.len(), 1);
        timeout(Duration::from_secs(3), flows.workers.join_next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let sessions = sessions.read().await;
        let session = sessions.get(&(source, false)).unwrap();
        assert_eq!(session.bytes_sent.load(Ordering::Relaxed), 1);
        assert_eq!(
            origin.try_recv(&mut buf).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[tokio::test]
    async fn encrypted_session_closes_on_worker_drop_without_counting_queued_data() {
        let harness = crate::runtime::test_support::TestProxyRuntime::builder()
            .port(19511)
            .build();
        let state = harness.state();
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let client = socket.local_addr().unwrap();
        let session = UdpSession::new(client, socket);
        let rules: Option<Arc<dyn RulesResolver>> = Some(Arc::new(StaticRules(ResolvedRules {
            proxy: Some("trojan://proxy.example.com:8443?env=TR".into()),
            ..Default::default()
        })));
        session.record(
            &state,
            &SocksAddress::DomainName("origin.test".into()),
            443,
            &rules,
            false,
            19511,
        );
        let id = session.req_id.clone();
        let (tx, rx) = mpsc::channel(1);
        let flow = UdpFlow::socks(rx, session, Some(state.clone()));
        tx.try_send(vec![1, 2, 3]).unwrap();
        drop(flow);
        let record = harness.traffic_db.get_by_id(&id).unwrap();
        assert!(record.has_rule_hit);
        assert_eq!(record.url, "udp://origin.test:443");
        assert_eq!((record.upload_bytes, record.download_bytes), (0, 0));
        let metrics = state.metrics_collector.get_current().socks5;
        assert_eq!(metrics.active_connections, 0);
        assert_eq!(metrics.requests, 0);
        assert_eq!(metrics.bytes_sent, 0);
    }

    #[test]
    fn test_parse_ipv4_address() {
        let data = [192, 168, 1, 1, 0x1F, 0x90, 0x00];
        let (addr, port, offset) = UdpRelay::parse_address(0x01, &data).unwrap();
        assert!(matches!(addr, SocksAddress::IPv4(_)));
        assert_eq!(port, 8080);
        assert_eq!(offset, 6);
    }

    #[test]
    fn test_parse_domain_address() {
        let mut data = vec![11u8];
        data.extend_from_slice(b"example.com");
        data.extend_from_slice(&[0x01, 0xBB]);

        let (addr, port, offset) = UdpRelay::parse_address(0x03, &data).unwrap();
        assert!(matches!(addr, SocksAddress::DomainName(ref d) if d == "example.com"));
        assert_eq!(port, 443);
        assert_eq!(offset, 14);
    }

    #[test]
    fn test_parse_ipv6_address() {
        let mut data = vec![0u8; 16];
        data.extend_from_slice(&[0x1F, 0x90]); // 8080
        let (addr, port, offset) = UdpRelay::parse_address(0x04, &data).unwrap();
        assert!(matches!(addr, SocksAddress::IPv6(_)));
        assert_eq!(port, 8080);
        assert_eq!(offset, 18);
    }

    #[test]
    fn test_parse_address_error_paths() {
        let err = UdpRelay::parse_address(0x01, &[192, 168, 1])
            .expect_err("expected IPv4 too short error");
        assert!(matches!(err, BifrostError::Parse(msg) if msg.contains("IPv4 address too short")));

        let err =
            UdpRelay::parse_address(0x03, &[]).expect_err("expected domain length missing error");
        assert!(
            matches!(err, BifrostError::Parse(msg) if msg.contains("Domain name length missing"))
        );

        let err = UdpRelay::parse_address(0x03, &[5, b'a', b'b'])
            .expect_err("expected domain too short error");
        assert!(matches!(err, BifrostError::Parse(msg) if msg.contains("Domain name too short")));

        let err =
            UdpRelay::parse_address(0x04, &[0; 10]).expect_err("expected IPv6 too short error");
        assert!(matches!(err, BifrostError::Parse(msg) if msg.contains("IPv6 address too short")));

        let err = UdpRelay::parse_address(0xFF, &[0; 4]).expect_err("expected invalid type error");
        assert!(matches!(err, BifrostError::Parse(msg) if msg.contains("Invalid address type")));
    }

    #[test]
    fn test_build_udp_response_ipv4() {
        let addr: SocketAddr = "192.168.1.1:8080".parse().unwrap();
        let payload = b"test";
        let response = UdpRelay::build_udp_response(&addr.into(), payload);

        assert_eq!(response[0], 0);
        assert_eq!(response[1], 0);
        assert_eq!(response[2], 0);
        assert_eq!(response[3], 0x01);
        assert_eq!(&response[4..8], &[192, 168, 1, 1]);
        assert_eq!(&response[8..10], &[0x1F, 0x90]);
        assert_eq!(&response[10..], b"test");
    }

    #[test]
    fn test_build_udp_response_ipv6() {
        let addr: SocketAddr = "[2001:db8::1]:8080".parse().unwrap();
        let payload = b"quic";
        let response = UdpRelay::build_udp_response(&addr.into(), payload);

        assert_eq!(response[0], 0);
        assert_eq!(response[1], 0);
        assert_eq!(response[2], 0);
        assert_eq!(response[3], AddressType::IPv6 as u8);
        let expected_ip = match addr.ip() {
            std::net::IpAddr::V6(ip) => ip.octets(),
            _ => panic!("expected IPv6 address"),
        };
        assert_eq!(&response[4..20], &expected_ip);
        assert_eq!(&response[20..22], &addr.port().to_be_bytes());
        assert_eq!(&response[22..], b"quic");
    }

    #[tokio::test]
    async fn udp_relay_forwards_roundtrip_reuses_session_and_shuts_down() {
        let echo = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let echo_addr = echo.local_addr().unwrap();
        let echo_task = tokio::spawn(async move {
            let mut buf = [0_u8; 64];
            for _ in 0..2 {
                let (n, peer) = echo.recv_from(&mut buf).await.unwrap();
                echo.send_to(&buf[..n], peer).await.unwrap();
            }
        });

        let mut relay = UdpRelay::new("127.0.0.1:0".parse().unwrap())
            .with_proxy_config(ProxyConfig {
                verbose_logging: true,
                ..Default::default()
            })
            .with_admin_state(None)
            .with_dns_resolver(Arc::new(DnsResolver::new(false)));
        let relay_addr = relay.start().await.unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();

        for payload in [b"one".as_slice(), b"two".as_slice()] {
            let mut packet = vec![0, 0, 0, AddressType::IPv4 as u8];
            packet.extend_from_slice(&[127, 0, 0, 1]);
            packet.extend_from_slice(&echo_addr.port().to_be_bytes());
            packet.extend_from_slice(payload);
            client.send_to(&packet, relay_addr).await.unwrap();
            let mut response = [0_u8; 64];
            let (n, source) = timeout(Duration::from_secs(2), client.recv_from(&mut response))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(source, relay_addr);
            assert_eq!(&response[10..n], payload);
        }

        let sessions = relay.sessions.read().await;
        let session = sessions.values().next().unwrap();
        assert_eq!(session.packet_count.load(Ordering::Relaxed), 2);
        assert_eq!(session.bytes_sent.load(Ordering::Relaxed), 6);
        drop(sessions);
        relay.shutdown().await;
        echo_task.await.unwrap();
    }

    #[tokio::test]
    async fn one_client_reuses_a_relay_per_destination_family() {
        let v4 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let v6 = UdpSocket::bind("[::1]:0").await.unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut relay = UdpRelay::new("127.0.0.1:0".parse().unwrap());
        let relay_addr = relay.start().await.unwrap();
        let mut peers = HashMap::new();
        timeout(Duration::from_secs(5), async {
            for (n, target) in [&v4, &v6, &v4, &v6].into_iter().enumerate() {
                let addr = target.local_addr().unwrap();
                let packet = UdpRelay::build_udp_response(&addr.into(), &[n as u8]);
                client.send_to(&packet, relay_addr).await.unwrap();
                let mut buf = [0; 64];
                let (len, peer) = target.recv_from(&mut buf).await.unwrap();
                assert_eq!(&buf[..len], &[n as u8]);
                assert_eq!(peer.is_ipv6(), addr.is_ipv6());
                assert_eq!(*peers.entry(addr).or_insert(peer), peer);
                target.send_to(&buf[..len], peer).await.unwrap();
                let (len, from) = client.recv_from(&mut buf).await.unwrap();
                assert_eq!(from, relay_addr);
                assert_eq!(&buf[..len], packet);
            }
        })
        .await
        .unwrap();
        assert_eq!(relay.sessions.read().await.len(), 2);
        relay.shutdown().await;
    }

    #[tokio::test]
    async fn udp_relay_handles_invalid_packets_and_cleans_expired_sessions() {
        let relay_socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let sessions = Arc::new(RwLock::new(HashMap::new()));
        let source: SocketAddr = "127.0.0.1:30001".parse().unwrap();

        let error = UdpRelay::handle_packet(
            &mut EncryptedFlows::default(),
            &relay_socket,
            &sessions,
            &[0, 0, 0],
            source,
            &None,
            &None,
            &None,
            &None,
            false,
            0,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("too short"));

        let mut bad_rsv = vec![0, 1, 0, AddressType::IPv4 as u8];
        bad_rsv.extend_from_slice(&[127, 0, 0, 1, 0, 80]);
        assert!(UdpRelay::handle_packet(
            &mut EncryptedFlows::default(),
            &relay_socket,
            &sessions,
            &bad_rsv,
            source,
            &None,
            &None,
            &None,
            &None,
            false,
            0,
        )
        .await
        .is_err());
        let mut fragmented = bad_rsv;
        fragmented[0] = 0;
        fragmented[1] = 0;
        fragmented[2] = 1;
        UdpRelay::handle_packet(
            &mut EncryptedFlows::default(),
            &relay_socket,
            &sessions,
            &fragmented,
            source,
            &None,
            &None,
            &None,
            &None,
            false,
            0,
        )
        .await
        .unwrap();

        let session_socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        sessions.write().await.insert(
            (source, false),
            UdpSession {
                client_addr: source,
                relay_socket: session_socket,
                last_activity: Instant::now() - SESSION_TIMEOUT - Duration::from_secs(1),
                bytes_sent: Arc::new(AtomicU64::new(0)),
                bytes_received: Arc::new(AtomicU64::new(0)),
                packet_count: Arc::new(AtomicU64::new(0)),
                req_id: generate_udp_session_id(),
            },
        );
        UdpRelay::cleanup_sessions(&sessions).await;
        assert!(sessions.read().await.is_empty());
    }

    #[tokio::test]
    async fn coverage_90_domain_roundtrip_records_admin_traffic_and_applies_rules() {
        let echo = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let echo_addr = echo.local_addr().unwrap();
        let echo_task = tokio::spawn(async move {
            let mut buf = [0_u8; 64];
            for _ in 0..3 {
                let (n, peer) = echo.recv_from(&mut buf).await.unwrap();
                echo.send_to(&buf[..n], peer).await.unwrap();
            }
        });

        let main_relay = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let source = client.local_addr().unwrap();
        let sessions = Arc::new(RwLock::new(HashMap::new()));
        let harness = crate::runtime::test_support::TestProxyRuntime::builder()
            .port(19510)
            .build();
        let state = harness.state();
        let rules: Option<Arc<dyn RulesResolver>> = Some(Arc::new(StaticRules(ResolvedRules {
            host: Some(format!("127.0.0.1:{}", echo_addr.port())),
            dns_servers: vec!["1.1.1.1".to_string()],
            ..Default::default()
        })));

        let domain = b"localhost";
        let mut packet = vec![0, 0, 0, AddressType::DomainName as u8, domain.len() as u8];
        packet.extend_from_slice(domain);
        packet.extend_from_slice(&443_u16.to_be_bytes());
        packet.extend_from_slice(b"domain-payload");
        UdpRelay::handle_packet(
            &mut EncryptedFlows::default(),
            &main_relay,
            &sessions,
            &packet,
            source,
            &rules,
            &Some(Arc::new(DnsResolver::new(false))),
            &Some(state.clone()),
            &None,
            true,
            19510,
        )
        .await
        .unwrap();

        let mut response = [0_u8; 128];
        let (n, _) = timeout(Duration::from_secs(2), client.recv_from(&mut response))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&response[10..n], b"domain-payload");
        let session = sessions.read().await.values().next().unwrap().clone();
        assert_eq!(session.bytes_sent.load(Ordering::Relaxed), 14);
        let record = harness
            .traffic_db
            .get_by_id(&session.req_id)
            .expect("UDP traffic record");
        assert_eq!(record.protocol, "socks5-udp");
        assert_eq!(record.listener_port, 19510);

        for resolver in [Some(Arc::new(DnsResolver::new(false))), None] {
            let direct_domain = b"127.0.0.1";
            let mut direct = vec![
                0,
                0,
                0,
                AddressType::DomainName as u8,
                direct_domain.len() as u8,
            ];
            direct.extend_from_slice(direct_domain);
            direct.extend_from_slice(&echo_addr.port().to_be_bytes());
            direct.extend_from_slice(b"domain-payload");
            UdpRelay::handle_packet(
                &mut EncryptedFlows::default(),
                &main_relay,
                &sessions,
                &direct,
                source,
                &None,
                &resolver,
                &Some(state.clone()),
                &None,
                true,
                19510,
            )
            .await
            .unwrap();
            let (n, _) = timeout(Duration::from_secs(2), client.recv_from(&mut response))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(&response[10..n], b"domain-payload");
        }
        echo_task.await.unwrap();

        // Closing the shared response worker must account for all three replies
        // exactly once, even when the route changes between datagrams.
        let active = || {
            state
                .metrics_collector
                .get_current()
                .socks5
                .active_connections
        };
        assert_eq!(active(), 1);
        tokio::time::pause();
        tokio::time::advance(SESSION_TIMEOUT + Duration::from_secs(1)).await;
        timeout(Duration::from_secs(1), async {
            while active() != 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the idle UDP session should close");
        let record = harness.traffic_db.get_by_id(&session.req_id).unwrap();
        assert_eq!((record.upload_bytes, record.download_bytes), (42, 42));
        assert_eq!((record.request_size, record.response_size), (42, 42));

        let domain_rule: Option<Arc<dyn RulesResolver>> =
            Some(Arc::new(StaticRules(ResolvedRules {
                host: Some("replacement.test:8443".to_string()),
                ..Default::default()
            })));
        let UdpRoute::Direct(host, port, _) = UdpRelay::apply_rules(
            &SocksAddress::DomainName("source.test".to_string()),
            80,
            &domain_rule,
            false,
            true,
        ) else {
            panic!("expected a direct route")
        };
        assert!(matches!(host, SocksAddress::DomainName(ref value) if value == "replacement.test"));
        assert_eq!(port, 8443);
    }
}

#[cfg(test)]
mod parity_tests;
