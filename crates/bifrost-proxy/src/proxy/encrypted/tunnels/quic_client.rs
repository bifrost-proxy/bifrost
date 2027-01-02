//! Production Hysteria 2 and TUIC v5 upstream QUIC client with health-aware elastic
//! multi-connection pooling, make-before-break port hopping, UDP blackhole fast
//! circuit breaking, TCP stream opening, and UDP relay.
//!
//! Connection pool entries are isolated by `(protocol, endpoint, server_name,
//! credential_fingerprint, ca_fingerprint, tuning_fingerprint)` so changing credentials,
//! TLS roots, or transport config immediately stops reusing old connections.

mod early;
mod pool;
mod port_hop;
pub(super) mod reorder;
mod udp;

use crate::vpn_egress::HysteriaOptions;
use pool::{
    ConnHealth, ConnSnapshot, HealthAction, HealthEvaluator, HEALTH_TICK, HOP_PROBE_TIMEOUT,
    POOL_SCALE_DOWN_IDLE,
};
use port_hop::PortHopState;

#[derive(Clone, Debug, Default)]
pub(crate) enum Options {
    #[default]
    Plain,
    Hysteria(Arc<HysteriaOptions>),
    TuicEarly(Arc<OnceLock<quinn::ClientConfig>>),
}

use super::{packet, quic::transport as quic_transport, HANDSHAKE};
use crate::proxy::encrypted::{target as parse_target, UdpFlow};
use crate::UpstreamFeedback;
use bifrost_core::{BifrostError, Result};
use bytes::Bytes;
use quinn::{Connection, Endpoint, RecvStream, SendStream};
use rustls::pki_types::{pem::PemObject, CertificateDer};
use sha2::{Digest, Sha256};
use shadowsocks::relay::socks5::Address;
use std::{
    collections::HashMap,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    pin::Pin,
    sync::{
        atomic::{AtomicU64, AtomicU8, AtomicUsize, Ordering},
        Arc, LazyLock, OnceLock,
    },
    task::{ready, Context, Poll},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::{watch, Mutex},
    time::timeout,
};
use uuid::Uuid;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const BACKOFF_BASE: Duration = Duration::from_millis(250);
const BACKOFF_MAX: Duration = Duration::from_secs(8);
const MAX_TUIC_FRAME: usize = 10 + 259 + u16::MAX as usize;
const MAX_UDP_PENDING_BYTES: usize = 65507;

static NEXT_CONN_ID: AtomicU64 = AtomicU64::new(1);
static POOL_GENERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum QuicUpstreamProtocol {
    Hysteria2,
    Tuic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum TuicUdpRelayMode {
    Native,
    Quic,
}

#[derive(Clone, Debug)]
pub(crate) struct QuicUpstreamSpec {
    pub protocol: QuicUpstreamProtocol,
    pub host: String,
    pub port: u16,
    pub server_name: String,
    pub uuid: Option<Uuid>,
    pub password: String,
    pub ech: Option<crate::vpn_egress::ech::Config>,
    pub ca_pem: Option<String>,
    pub pins: Vec<[u8; 32]>,
    pub options: Options,
    pub udp_relay_mode: TuicUdpRelayMode,
    pub tuning: bifrost_storage::QuicTuning,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct PoolKey {
    parent: Option<Uuid>,
    uplink: Option<u32>,
    protocol: QuicUpstreamProtocol,
    host: String,
    port: u16,
    server_name: String,
    cred_hash: [u8; 32],
    ca_hash: [u8; 32],
    pins: Vec<[u8; 32]>,
    tuning_hash: [u8; 32],
}

impl QuicUpstreamSpec {
    pub(super) fn pool_key(&self) -> PoolKey {
        let mut ch = Sha256::new();
        if let Some(u) = self.uuid {
            ch.update(u.as_bytes());
        }
        ch.update(b":");
        ch.update(self.password.as_bytes());

        let mut cah = Sha256::new();
        if let Some(pem) = &self.ca_pem {
            cah.update(pem.as_bytes());
        }

        let mut th = Sha256::new();
        if let Some(ech) = &self.ech {
            th.update(b"ech");
            th.update(ech.wire());
        }
        if let Ok(bytes) = serde_json::to_vec(&self.tuning) {
            th.update(&bytes);
        }

        match &self.options {
            Options::Plain => {}
            Options::TuicEarly(_) => th.update(b"tuic-early"),
            Options::Hysteria(h) => th.update(h.fingerprint()),
        }
        PoolKey {
            parent: crate::vpn_egress::circuit::PARENT
                .try_with(|p| p.as_ref().map(|v| v.0))
                .ok()
                .flatten(),
            uplink: crate::vpn_egress::UPLINK.try_with(|v| v.index).ok(),
            protocol: self.protocol,
            host: self.host.clone(),
            port: self.port,
            server_name: self.server_name.clone(),
            cred_hash: ch.finalize().into(),
            ca_hash: cah.finalize().into(),
            pins: self.pins.clone(),
            tuning_hash: th.finalize().into(),
        }
    }
}

/// Non-blocking Hysteria 2 TCPResponse header parser used on fast-open streams.
/// Consumes `[status: u8][varint(msg_len)][msg][varint(pad_len)][pad]` through
/// `reorder::Reader` so the QUIC stream offset stays exact from byte 0.
#[derive(Debug)]
enum Hy2ResponseParser {
    Status,
    VarintFirst { field: u8 },
    VarintRest { field: u8, acc: u64, remaining: u8 },
    Skip { field: u8, remaining: usize },
}

impl Hy2ResponseParser {
    fn poll_consume(
        &mut self,
        reader: &mut reorder::Reader,
        recv: &mut RecvStream,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            match *self {
                Self::Status => {
                    let mut b = [0u8; 1];
                    let mut rb = ReadBuf::new(&mut b);
                    ready!(reader.poll_read(recv, cx, &mut rb))?;
                    if rb.filled().is_empty() {
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "Hysteria 2 TCPResponse EOF before status",
                        )));
                    }
                    let status = b[0];
                    if status != 0 {
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::ConnectionRefused,
                            format!("upstream rejected TCP target (status={status})"),
                        )));
                    }
                    *self = Self::VarintFirst { field: 0 };
                }
                Self::VarintFirst { field } => {
                    let mut b = [0u8; 1];
                    let mut rb = ReadBuf::new(&mut b);
                    ready!(reader.poll_read(recv, cx, &mut rb))?;
                    if rb.filled().is_empty() {
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "Hysteria 2 TCPResponse EOF before field length",
                        )));
                    }
                    let first = b[0];
                    let total_bytes = 1u8 << (first >> 6);
                    let acc = u64::from(first & 63);
                    if total_bytes == 1 {
                        *self = Self::Skip {
                            field,
                            remaining: acc as usize,
                        };
                    } else {
                        *self = Self::VarintRest {
                            field,
                            acc,
                            remaining: total_bytes - 1,
                        };
                    }
                }
                Self::VarintRest {
                    field,
                    mut acc,
                    mut remaining,
                } => {
                    let mut b = [0u8; 1];
                    let mut rb = ReadBuf::new(&mut b);
                    ready!(reader.poll_read(recv, cx, &mut rb))?;
                    if rb.filled().is_empty() {
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "Hysteria 2 TCPResponse EOF inside varint",
                        )));
                    }
                    acc = (acc << 8) | u64::from(b[0]);
                    remaining -= 1;
                    if remaining == 0 {
                        if acc > 4096 {
                            return Poll::Ready(Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "Hysteria 2 TCPResponse field too large",
                            )));
                        }
                        *self = Self::Skip {
                            field,
                            remaining: acc as usize,
                        };
                    } else {
                        *self = Self::VarintRest {
                            field,
                            acc,
                            remaining,
                        };
                    }
                }
                Self::Skip { field, remaining } => {
                    if remaining == 0 {
                        if field == 0 {
                            *self = Self::VarintFirst { field: 1 };
                            continue;
                        }
                        return Poll::Ready(Ok(()));
                    }
                    let mut discard = [0u8; 256];
                    let to_read = remaining.min(discard.len());
                    let mut rb = ReadBuf::new(&mut discard[..to_read]);
                    ready!(reader.poll_read(recv, cx, &mut rb))?;
                    let got = rb.filled().len();
                    if got == 0 {
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "Hysteria 2 TCPResponse EOF inside field payload",
                        )));
                    }
                    *self = Self::Skip {
                        field,
                        remaining: remaining - got,
                    };
                }
            }
        }
    }
}

/// RAII guard keeping a pooled connection (including its H3 driver and endpoint)
/// alive while a stream is active, and maintaining exact live stream count for
/// elastic multi-connection scheduling and zero-interruption make-before-break drain.
struct PoolStreamGuard {
    conn: Arc<PooledConnection>,
    is_tcp: bool,
}

impl std::fmt::Debug for PoolStreamGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PoolStreamGuard")
            .field("conn_id", &self.conn.id)
            .field("port", &self.conn.port)
            .field("is_tcp", &self.is_tcp)
            .finish()
    }
}

impl PoolStreamGuard {
    fn new_tcp(conn: Arc<PooledConnection>) -> Self {
        conn.active_streams.fetch_add(1, Ordering::Relaxed);
        Self { conn, is_tcp: true }
    }

    fn new_udp(conn: Arc<PooledConnection>) -> Self {
        conn.active_udp.fetch_add(1, Ordering::Relaxed);
        Self {
            conn,
            is_tcp: false,
        }
    }
}

impl Drop for PoolStreamGuard {
    fn drop(&mut self) {
        if self.is_tcp {
            self.conn.active_streams.fetch_sub(1, Ordering::Relaxed);
        } else {
            self.conn.active_udp.fetch_sub(1, Ordering::Relaxed);
        }
        self.conn.touch();
    }
}

/// Bidirectional stream over an upstream Hysteria 2 or TUIC v5 QUIC connection.
#[derive(Debug)]
pub(crate) struct QuicClientStream {
    recv: RecvStream,
    send: SendStream,
    reader: reorder::Reader,
    hy2_resp: Option<Hy2ResponseParser>,
    _guard: Option<PoolStreamGuard>,
}

impl QuicClientStream {
    fn new(
        send: SendStream,
        recv: RecvStream,
        eligible: bool,
        lazy_hy2_resp: bool,
        guard: Option<PoolStreamGuard>,
    ) -> Self {
        Self {
            recv,
            send,
            reader: reorder::Reader::new(eligible),
            hy2_resp: lazy_hy2_resp.then_some(Hy2ResponseParser::Status),
            _guard: guard,
        }
    }
}

impl AsyncRead for QuicClientStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if let Some(parser) = this.hy2_resp.as_mut() {
            ready!(parser.poll_consume(&mut this.reader, &mut this.recv, cx))?;
            this.hy2_resp = None;
        }
        this.reader.poll_read(&mut this.recv, cx, buf)
    }
}

impl AsyncWrite for QuicClientStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.send)
            .poll_write(cx, buf)
            .map_err(io::Error::from)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.send).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.send).poll_shutdown(cx)
    }
}

pub(super) type H3ClientKeepalive = (
    h3::client::Connection<h3_quinn::Connection, Bytes>,
    h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>,
);

struct PooledConnection {
    id: u64,
    port: u16,
    _adaptive: tokio::task::JoinSet<()>,
    _health_task: tokio::task::JoinSet<()>,
    _endpoint: Endpoint,
    connection: Connection,
    _h3: Option<H3ClientKeepalive>,
    last_used: parking_lot::Mutex<Instant>,
    active_streams: Arc<AtomicUsize>,
    active_udp: Arc<AtomicUsize>,
    health: Arc<AtomicU8>,
    health_rx: watch::Receiver<u8>,
    udp: OnceLock<udp::Dispatcher>,
}

impl PooledConnection {
    fn health_state(&self) -> ConnHealth {
        ConnHealth::from_u8(self.health.load(Ordering::Relaxed))
    }

    fn mark_draining(&self) {
        self.health
            .store(ConnHealth::Draining as u8, Ordering::Relaxed);
    }

    fn is_usable(&self) -> bool {
        if self.connection.close_reason().is_some() || !self.health_state().is_schedulable() {
            return false;
        }
        if self.active_streams.load(Ordering::Relaxed) > 0
            || self.active_udp.load(Ordering::Relaxed) > 0
        {
            return true;
        }
        self.last_used.lock().elapsed() < POOL_IDLE_TIMEOUT
    }

    fn touch(&self) {
        *self.last_used.lock() = Instant::now();
    }

    fn snapshot(&self) -> ConnSnapshot {
        ConnSnapshot {
            health: self.health_state(),
            active_streams: self.active_streams.load(Ordering::Relaxed),
            rtt_us: self.connection.rtt().as_micros().min(u128::from(u64::MAX)) as u64,
            last_used: *self.last_used.lock(),
        }
    }
}

struct PoolEntry {
    generation: u64,
    conns: Vec<Arc<PooledConnection>>,
    connecting: Option<watch::Receiver<()>>,
    pending_scale_dials: usize,
    scale_notify: Arc<tokio::sync::Notify>,
    hop: PortHopState,
    failures: u32,
    backoff_until: Option<Instant>,
}

impl PoolEntry {
    fn new(spec: &QuicUpstreamSpec, generation: u64) -> Self {
        Self {
            generation,
            conns: Vec::new(),
            connecting: None,
            pending_scale_dials: 0,
            scale_notify: Arc::new(tokio::sync::Notify::new()),
            hop: PortHopState::new(spec.port, spec.tuning.port_hopping.as_deref()),
            failures: 0,
            backoff_until: None,
        }
    }

    fn retain_live(&mut self, now: Instant) {
        self.conns.retain(|c| c.is_usable());
        if self.conns.len() > 1 {
            let snaps: Vec<ConnSnapshot> = self.conns.iter().map(|c| c.snapshot()).collect();
            let to_drop = pool::idle_secondary_indices(&snaps, now, POOL_SCALE_DOWN_IDLE);
            if !to_drop.is_empty() {
                for &idx in to_drop.iter().rev() {
                    if self.conns[idx].active_udp.load(Ordering::Relaxed) > 0 {
                        continue;
                    }
                    let removed = self.conns.remove(idx);
                    removed.mark_draining();
                    removed.connection.close(0u32.into(), b"pool_idle_shrink");
                }
            }
        }
    }

    fn has_live_state(&self) -> bool {
        self.connecting
            .as_ref()
            .is_some_and(|rx| rx.has_changed().is_ok())
            || self.pending_scale_dials > 0
            || self.conns.iter().any(|c| c.is_usable())
            || self.backoff_until.is_some_and(|t| Instant::now() < t)
    }
}

static POOL: LazyLock<Mutex<HashMap<PoolKey, PoolEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static UPSTREAM_CONFIG: LazyLock<
    std::sync::RwLock<Option<std::sync::Weak<bifrost_storage::ConfigManager>>>,
> = LazyLock::new(|| std::sync::RwLock::new(None));

/// Register the active `ConfigManager` so upstream Hysteria 2 / TUIC dials
/// dynamically pick up `[vpn.quic.upstream_hysteria2]` and `[vpn.quic.upstream_tuic]`.
/// Uses a `Weak` reference so dropped test/server instances automatically revert
/// to `QuicTuning::default()`.
pub(crate) fn register_config_manager(cm: &Arc<bifrost_storage::ConfigManager>) {
    *UPSTREAM_CONFIG.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::downgrade(cm));
}

/// Resolve the live upstream `QuicTuning` for `protocol` from a specific `ConfigManager`.
pub(crate) fn upstream_tuning_from(
    cm: &bifrost_storage::ConfigManager,
    protocol: QuicUpstreamProtocol,
) -> bifrost_storage::QuicTuning {
    let Some(cfg) = cm.try_config() else {
        return bifrost_storage::QuicTuning::default();
    };
    let vpn_quic = cfg.vpn.map(|v| v.quic).unwrap_or_default();
    match protocol {
        QuicUpstreamProtocol::Hysteria2 => vpn_quic.upstream_hysteria2,
        QuicUpstreamProtocol::Tuic => vpn_quic.upstream_tuic,
    }
}

/// Resolve the live upstream `QuicTuning` for `protocol` from the registered
/// `ConfigManager`, falling back to `QuicTuning::default()` when unavailable.
pub(crate) fn current_upstream_tuning(
    protocol: QuicUpstreamProtocol,
) -> bifrost_storage::QuicTuning {
    let cm = UPSTREAM_CONFIG
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(std::sync::Weak::upgrade);
    match cm {
        Some(cm) => upstream_tuning_from(&cm, protocol),
        None => bifrost_storage::QuicTuning::default(),
    }
}

/// Resolve the live `TunnelTuning` from the registered `ConfigManager`,
/// falling back to `TunnelTuning::default()` when unavailable.
pub(crate) fn current_tunnel_tuning() -> bifrost_storage::TunnelTuning {
    let cm = UPSTREAM_CONFIG
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(std::sync::Weak::upgrade);
    match cm {
        Some(cm) => cm.try_vpn_tunnel(),
        None => bifrost_storage::TunnelTuning::default(),
    }
}

/// Drop all pooled upstream QUIC connections (e.g. on config reload or rollback).
#[allow(dead_code)]
pub(crate) async fn clear_pool() {
    POOL_GENERATION.fetch_add(1, Ordering::Relaxed);
    early::clear_hysteria_tickets();
    let mut guard = POOL.lock().await;
    for (_, entry) in guard.drain() {
        for c in entry.conns {
            c.mark_draining();
            c.connection.close(0u32.into(), b"pool_cleared");
        }
    }
}

pub(super) fn build_client_config(spec: &QuicUpstreamSpec) -> Result<quinn::ClientConfig> {
    crate::ensure_crypto_provider();
    let mut roots = rustls::RootCertStore::empty();
    if let Some(pem) = &spec.ca_pem {
        let mut loaded = 0usize;
        for cert in CertificateDer::pem_slice_iter(pem.as_bytes()) {
            let der =
                cert.map_err(|e| BifrostError::Tls(format!("Invalid upstream CA PEM: {e}")))?;
            roots
                .add(der)
                .map_err(|e| BifrostError::Tls(format!("Failed to add upstream CA cert: {e}")))?;
            loaded += 1;
        }
        if loaded == 0 {
            return Err(BifrostError::Tls(
                "Upstream CA PEM contained no valid certificates".into(),
            ));
        }
    } else {
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    }

    let mut tls = if let Some(ech) = &spec.ech {
        rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_ech(ech.mode())
        .map_err(|e| BifrostError::Tls(e.to_string()))?
    } else {
        rustls::ClientConfig::builder_with_provider(bifrost_tls::crypto_provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("TLS 1.3 supported")
    }
    .with_root_certificates(roots)
    .with_no_client_auth();
    tls.enable_early_data = matches!(spec.options, Options::TuicEarly(_))
        || (matches!(spec.protocol, QuicUpstreamProtocol::Hysteria2)
            && spec.tuning.zero_rtt_handshake);
    tls.alpn_protocols = vec![b"h3".to_vec()];
    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)
        .map_err(|e| BifrostError::Tls(format!("Invalid QUIC TLS config: {e}")))?;
    let mut cfg = quinn::ClientConfig::new(Arc::new(crypto));
    cfg.transport_config(quic_transport(&spec.tuning));
    Ok(cfg)
}

async fn resolve_remote(host: &str, port: u16) -> Result<SocketAddr> {
    let trimmed = host.trim_matches(['[', ']']);
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, port));
    }
    let mut addrs = timeout(CONNECT_TIMEOUT, tokio::net::lookup_host((trimmed, port)))
        .await
        .map_err(|_| BifrostError::Network(format!("Timed out resolving {trimmed}:{port}")))?
        .map_err(|e| BifrostError::Network(format!("Failed to resolve {trimmed}:{port}: {e}")))?;
    addrs
        .next()
        .ok_or_else(|| BifrostError::Network(format!("No IP resolved for {trimmed}:{port}")))
}

pub(super) async fn authenticate_hysteria2(
    conn: &Connection,
    password: &str,
) -> Result<H3ClientKeepalive> {
    let (driver, mut sender) = h3::client::new(h3_quinn::Connection::new(conn.clone()))
        .await
        .map_err(|e| BifrostError::Network(format!("Hysteria 2 H3 init failed: {e}")))?;
    let mut secret = hyper::header::HeaderValue::from_str(password)
        .map_err(|_| BifrostError::Config("Invalid Hysteria 2 password header".into()))?;
    secret.set_sensitive(true);
    let request = hyper::Request::post("https://hysteria/auth")
        .header("hysteria-auth", secret)
        .body(())
        .map_err(|_| BifrostError::Config("Failed to build Hysteria 2 auth request".into()))?;
    let mut stream = sender
        .send_request(request)
        .await
        .map_err(|e| BifrostError::Network(format!("Hysteria 2 auth send failed: {e}")))?;
    stream
        .finish()
        .await
        .map_err(|e| BifrostError::Network(format!("Hysteria 2 auth finish failed: {e}")))?;
    let resp = stream
        .recv_response()
        .await
        .map_err(|e| BifrostError::Network(format!("Hysteria 2 auth response failed: {e}")))?;
    if resp.status() != 233 {
        return Err(BifrostError::Config(format!(
            "Hysteria 2 upstream authentication rejected (status {})",
            resp.status().as_u16()
        )));
    }
    Ok((driver, sender))
}

async fn authenticate_tuic(conn: &Connection, uuid: Uuid, password: &str) -> Result<()> {
    let mut frame = [0u8; 50];
    frame[..2].copy_from_slice(&[5, 0]);
    frame[2..18].copy_from_slice(uuid.as_bytes());
    conn.export_keying_material(&mut frame[18..], uuid.as_bytes(), password.as_bytes())
        .map_err(|_| BifrostError::Tls("TUIC TLS keying material export failed".into()))?;
    let mut stream = conn
        .open_uni()
        .await
        .map_err(|e| BifrostError::Network(format!("TUIC auth uni-stream open failed: {e}")))?;
    stream
        .write_all(&frame)
        .await
        .map_err(|e| BifrostError::Network(format!("TUIC auth write failed: {e}")))?;
    stream
        .finish()
        .map_err(|e| BifrostError::Network(format!("TUIC auth finish failed: {e}")))?;
    Ok(())
}

struct HealthMonitorArgs {
    conn: Connection,
    conn_id: u64,
    port: u16,
    created_at: Instant,
    key: PoolKey,
    spec: QuicUpstreamSpec,
    health: Arc<AtomicU8>,
    health_tx: watch::Sender<u8>,
}

fn spawn_health_monitor(args: HealthMonitorArgs) -> tokio::task::JoinSet<()> {
    let HealthMonitorArgs {
        conn,
        conn_id,
        port,
        created_at,
        key,
        spec,
        health,
        health_tx,
    } = args;
    let mut tasks = tokio::task::JoinSet::new();
    let hop_interval = Duration::from_secs(u64::from(spec.tuning.hop_interval_secs));
    let has_hop_ports =
        PortHopState::new(spec.port, spec.tuning.port_hopping.as_deref()).has_alternatives();
    tasks.spawn(async move {
        let mut eval = HealthEvaluator::default();
        let mut prev = conn.stats();
        let mut hop_triggered = false;
        loop {
            tokio::select! {
                _ = conn.closed() => break,
                _ = tokio::time::sleep(HEALTH_TICK) => {}
            }
            let cur_state = ConnHealth::from_u8(health.load(Ordering::Relaxed));
            if cur_state == ConnHealth::Draining || cur_state == ConnHealth::Blackholed {
                continue;
            }
            let now = Instant::now();
            let cur = conn.stats();
            match eval.evaluate(&prev, &cur, now) {
                HealthAction::Blackholed => {
                    health.store(ConnHealth::Blackholed as u8, Ordering::Relaxed);
                    let _ = health_tx.send(ConnHealth::Blackholed as u8);
                    tracing::warn!(
                        conn_id,
                        port,
                        host = %spec.host,
                        "QUIC upstream UDP blackhole detected; circuit-breaking port and triggering failover"
                    );
                    conn.close(0u32.into(), b"udp_blackhole");
                    on_connection_blackholed(key.clone(), spec.clone(), conn_id, port).await;
                    break;
                }
                HealthAction::Changed(next) => {
                    health.store(next as u8, Ordering::Relaxed);
                    let _ = health_tx.send(next as u8);
                    tracing::debug!(
                        conn_id,
                        port,
                        ?next,
                        "QUIC upstream connection health state updated"
                    );
                }
                HealthAction::None => {}
            }
            prev = cur;

            // Periodic make-before-break seamless port hopping when configured.
            if has_hop_ports
                && !hop_triggered
                && !hop_interval.is_zero()
                && created_at.elapsed() >= hop_interval
            {
                hop_triggered = true;
                spawn_background_dial(key.clone(), spec.clone(), Some(conn_id), Some(port));
            }
        }
    });
    tasks
}

async fn on_connection_blackholed(key: PoolKey, spec: QuicUpstreamSpec, conn_id: u64, port: u16) {
    let should_prewarm = {
        let mut pool = POOL.lock().await;
        let Some(entry) = pool.get_mut(&key) else {
            return;
        };
        entry.hop.mark_blackholed(port, Instant::now());
        entry.conns.retain(|c| c.id != conn_id);
        // Clear failure backoff so blackhole failover dials a fresh port immediately.
        entry.backoff_until = None;
        entry.hop.has_alternatives() && entry.pending_scale_dials == 0 && entry.conns.is_empty()
    };
    if should_prewarm {
        spawn_background_dial(key, spec, None, Some(port));
    }
}

/// Spawn a bounded background dial for elastic scale-up, blackhole pre-warm, or
/// make-before-break seamless port hopping (`replace_conn_id = Some(old_id)`).
fn spawn_background_dial(
    key: PoolKey,
    spec: QuicUpstreamSpec,
    replace_conn_id: Option<u64>,
    exclude_port: Option<u16>,
) {
    tokio::spawn(async move {
        let (generation, target_port, has_alts) = {
            let mut pool = POOL.lock().await;
            let Some(entry) = pool.get_mut(&key) else {
                return;
            };
            let max_conns = usize::from(spec.tuning.pool_max_connections.max(1));
            if replace_conn_id.is_none()
                && entry.conns.len().saturating_add(entry.pending_scale_dials) >= max_conns
            {
                return;
            }
            if entry.pending_scale_dials >= max_conns {
                return;
            }
            entry.pending_scale_dials += 1;
            let port = entry.hop.pick_port(exclude_port, Instant::now());
            (entry.generation, port, entry.hop.has_alternatives())
        };

        let dial_timeout = if has_alts {
            HOP_PROBE_TIMEOUT
        } else {
            CONNECT_TIMEOUT
        };
        let dialed = dial_fresh(&spec, target_port, dial_timeout).await;

        let mut pool = POOL.lock().await;
        let Some(entry) = pool.get_mut(&key) else {
            if let Ok(conn) = dialed {
                conn.connection.close(0u32.into(), b"pool_cleared");
            }
            return;
        };
        entry.pending_scale_dials = entry.pending_scale_dials.saturating_sub(1);
        if entry.generation != generation {
            if let Ok(conn) = dialed {
                conn.connection.close(0u32.into(), b"pool_stale_gen");
            }
            return;
        }
        let notify = Arc::clone(&entry.scale_notify);
        match dialed {
            Ok(conn) => {
                entry.hop.mark_healthy(target_port);
                if let Some(old_id) = replace_conn_id {
                    // Make-before-break: promote new port connection and gracefully drain old.
                    if let Some(pos) = entry.conns.iter().position(|c| c.id == old_id) {
                        let old = entry.conns.remove(pos);
                        old.mark_draining();
                    }
                }
                let max_conns = usize::from(spec.tuning.pool_max_connections.max(1));
                if entry.conns.len() < max_conns {
                    entry.conns.push(conn);
                } else {
                    conn.connection.close(0u32.into(), b"pool_full");
                }
                notify.notify_waiters();
            }
            Err(err) => {
                if has_alts {
                    entry.hop.mark_blackholed(target_port, Instant::now());
                }
                notify.notify_waiters();
                tracing::debug!(
                    port = target_port,
                    error = %err,
                    "QUIC background scale/hop dial failed"
                );
            }
        }
    });
}

async fn dial_fresh(
    spec: &QuicUpstreamSpec,
    target_port: u16,
    dial_timeout: Duration,
) -> Result<Arc<PooledConnection>> {
    let key = spec.pool_key();
    let addr = resolve_remote(&spec.host, target_port).await?;
    let (cfg, was_cached) = early::config(spec, &key)?;
    let cfg_for_cache = cfg.clone();
    let bind_ip = if addr.is_ipv4() {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    } else {
        IpAddr::V6(Ipv6Addr::UNSPECIFIED)
    };
    let endpoint = super::quic::socket::bind_upstream(
        SocketAddr::new(bind_ip, 0),
        &spec.tuning,
        addr,
        &spec.options,
    )
    .map_err(|e| BifrostError::Network(format!("Failed to bind QUIC client socket: {e}")))?;
    let connecting = endpoint
        .connect_with(cfg, addr, &spec.server_name)
        .map_err(|e| BifrostError::Tls(format!("QUIC connect config error: {e}")))?;

    let (connection, h3) = match spec.protocol {
        QuicUpstreamProtocol::Hysteria2 => {
            let (conn, h3) = early::hysteria_handshake_and_auth(
                connecting,
                &spec.password,
                &spec.pins,
                spec.tuning.zero_rtt_handshake,
                dial_timeout,
            )
            .await?;
            if spec.tuning.zero_rtt_handshake && !was_cached {
                early::cache_hysteria_config(key.clone(), cfg_for_cache);
            }
            (conn, Some(h3))
        }
        QuicUpstreamProtocol::Tuic => {
            let connection = early::handshake(connecting, &spec.options, dial_timeout).await?;
            if !spec.pins.is_empty() {
                let certs = connection
                    .peer_identity()
                    .and_then(|v| v.downcast::<Vec<CertificateDer<'static>>>().ok());
                crate::vpn_egress::verify_key(&spec.pins, certs.as_deref().map(Vec::as_slice))
                    .map_err(|e| BifrostError::Tls(e.to_string()))?;
            }
            let uuid = spec
                .uuid
                .ok_or_else(|| BifrostError::Config("TUIC upstream requires UUID".into()))?;
            timeout(
                dial_timeout,
                authenticate_tuic(&connection, uuid, &spec.password),
            )
            .await
            .map_err(|_| BifrostError::Network("TUIC upstream auth timed out".into()))??;
            (connection, None)
        }
    };

    let conn_id = NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed);
    let created_at = Instant::now();
    let health = Arc::new(AtomicU8::new(ConnHealth::Healthy as u8));
    let (health_tx, health_rx) = watch::channel(ConnHealth::Healthy as u8);
    let health_task = spawn_health_monitor(HealthMonitorArgs {
        conn: connection.clone(),
        conn_id,
        port: target_port,
        created_at,
        key: key.clone(),
        spec: spec.clone(),
        health: Arc::clone(&health),
        health_tx,
    });

    Ok(Arc::new(PooledConnection {
        id: conn_id,
        port: target_port,
        _adaptive: super::quic::adaptive::monitor(
            &connection,
            &spec.tuning,
            ("upstream", key),
            None,
        ),
        _health_task: health_task,
        _endpoint: endpoint,
        connection,
        _h3: h3,
        last_used: parking_lot::Mutex::new(created_at),
        active_streams: Arc::new(AtomicUsize::new(0)),
        active_udp: Arc::new(AtomicUsize::new(0)),
        health,
        health_rx,
        udp: OnceLock::new(),
    }))
}

pub(crate) async fn authenticate(spec: &QuicUpstreamSpec) -> Result<()> {
    acquire_connection(spec, None).await.map(|_| ())
}

async fn acquire_connection(
    spec: &QuicUpstreamSpec,
    feedback: Option<&dyn UpstreamFeedback>,
) -> Result<Arc<PooledConnection>> {
    let key = spec.pool_key();
    let max_conns = usize::from(spec.tuning.pool_max_connections.max(1));
    let streams_per_conn = usize::from(spec.tuning.pool_streams_per_connection.max(1));
    let mut waited_for_scale = false;

    loop {
        let (dial_owner, initial_port, has_alts) = {
            let now = Instant::now();
            let mut pool = POOL.lock().await;
            pool.retain(|_, e| e.has_live_state());
            let gen = POOL_GENERATION.load(Ordering::Relaxed);
            let entry = pool
                .entry(key.clone())
                .or_insert_with(|| PoolEntry::new(spec, gen));
            entry.retain_live(now);

            if !entry.conns.is_empty() {
                let snaps: Vec<ConnSnapshot> = entry.conns.iter().map(|c| c.snapshot()).collect();
                if let Some(best_idx) = pool::select_best_index(&snaps) {
                    let chosen = Arc::clone(&entry.conns[best_idx]);
                    let best_active = snaps[best_idx].active_streams;
                    let scale_up = pool::should_scale_up(
                        &snaps,
                        entry.pending_scale_dials,
                        max_conns,
                        streams_per_conn,
                    );
                    let exclude = (entry.hop.has_alternatives()).then_some(chosen.port);
                    // During a sudden multi-stream burst (e.g. 8-16 concurrent streams),
                    // briefly wait up to 120 ms for an already-in-flight scale-up connection
                    // so streams fan out symmetrically across the pool (Jain >= 0.98) instead
                    // of piling onto connection #1.
                    let wait_for_scale = !waited_for_scale
                        && best_active >= streams_per_conn.saturating_mul(2)
                        && (scale_up || entry.pending_scale_dials > 0)
                        && entry.conns.len() < max_conns;
                    let scale_notify = Arc::clone(&entry.scale_notify);
                    drop(pool);
                    if scale_up {
                        spawn_background_dial(key.clone(), spec.clone(), None, exclude);
                    }
                    if wait_for_scale {
                        waited_for_scale = true;
                        let _ = timeout(Duration::from_millis(120), scale_notify.notified()).await;
                        continue;
                    }
                    chosen.touch();
                    return Ok(chosen);
                }
            }

            if let Some(pending) = &entry.connecting {
                let mut waiter = pending.clone();
                drop(pool);
                // The dial owns the only sender. Completion, timeout and
                // cancellation all wake waiters even if no result was stored.
                let _ = waiter.changed().await;
                continue;
            }
            if entry
                .backoff_until
                .is_some_and(|until| Instant::now() < until)
            {
                return Err(BifrostError::Network(
                    "QUIC upstream in failure backoff; refusing rapid retry".into(),
                ));
            }
            let (owner, pending) = watch::channel(());
            entry.connecting = Some(pending);
            let port = entry.hop.pick_port(None, now);
            let has_alts = entry.hop.has_alternatives();
            (owner, port, has_alts)
        };

        // When port hopping is enabled, rapidly failover across up to 3 candidate ports
        // using HOP_PROBE_TIMEOUT so a blackholed port never stalls connect for 10s.
        let mut tried_port = initial_port;
        let max_attempts = if has_alts { 3 } else { 1 };
        let mut dialed = Err(BifrostError::Network("QUIC dial unattempted".into()));
        for attempt in 0..max_attempts {
            let attempt_timeout = if has_alts && attempt + 1 < max_attempts {
                HOP_PROBE_TIMEOUT
            } else {
                CONNECT_TIMEOUT
            };
            match dial_fresh(spec, tried_port, attempt_timeout).await {
                Ok(conn) => {
                    dialed = Ok(conn);
                    break;
                }
                Err(err) => {
                    dialed = Err(err);
                    if attempt + 1 < max_attempts {
                        let mut pool = POOL.lock().await;
                        if let Some(entry) = pool.get_mut(&key) {
                            entry.hop.mark_blackholed(tried_port, Instant::now());
                            tried_port = entry.hop.pick_port(Some(tried_port), Instant::now());
                        }
                    }
                }
            }
        }

        let mut pool = POOL.lock().await;
        // Config reload can clear the pool and start a different dial.
        let Some(entry) = pool.get_mut(&key).filter(|entry| {
            entry
                .connecting
                .as_ref()
                .is_some_and(|rx| rx.same_channel(&dial_owner.subscribe()))
        }) else {
            return dialed;
        };
        entry.connecting = None;
        match dialed {
            Ok(conn) => {
                entry.hop.mark_healthy(conn.port);
                entry.conns.push(Arc::clone(&conn));
                entry.failures = 0;
                entry.backoff_until = None;
                return Ok(conn);
            }
            Err(err) => {
                if has_alts {
                    entry.hop.mark_blackholed(tried_port, Instant::now());
                }
                entry.failures = entry.failures.saturating_add(1);
                let shift = entry.failures.saturating_sub(1).min(5);
                let delay = BACKOFF_BASE
                    .checked_mul(1u32 << shift)
                    .unwrap_or(BACKOFF_MAX)
                    .min(BACKOFF_MAX);
                entry.backoff_until = Some(Instant::now() + delay);
                if let Some(fb) = feedback {
                    fb.failed();
                }
                return Err(err);
            }
        }
    }
}

async fn invalidate_connection(spec: &QuicUpstreamSpec, failed: &Arc<PooledConnection>) {
    let key = spec.pool_key();
    let mut pool = POOL.lock().await;
    if let Some(entry) = pool.get_mut(&key) {
        entry.conns.retain(|c| !Arc::ptr_eq(c, failed));
    }
}

async fn open_tcp_on_conn(
    pooled: &Arc<PooledConnection>,
    prefix: &[u8],
    spec: &QuicUpstreamSpec,
    target_addr: &Address,
    fast_open: bool,
) -> Result<QuicClientStream> {
    let conn = &pooled.connection;
    let hy = matches!(spec.protocol, QuicUpstreamProtocol::Hysteria2);
    let (mut send, recv) = timeout(CONNECT_TIMEOUT, conn.open_bi())
        .await
        .map_err(|_| BifrostError::Network("Timed out opening QUIC bidi stream".into()))?
        .map_err(|e| BifrostError::Network(format!("Failed to open QUIC bidi stream: {e}")))?;

    let mut frame = if hy { vec![0x44, 0x01] } else { vec![5, 1] };
    frame.extend(packet::encode_addr(hy, target_addr));
    if hy {
        // Zero padding length.
        frame.push(0);
    }
    // The gateway may need the ClientHello or initial request to choose a route
    // before replying. Keep the target unchanged and never retry this write.
    frame.extend_from_slice(prefix);
    timeout(CONNECT_TIMEOUT, send.write_all(&frame))
        .await
        .map_err(|_| BifrostError::Network("Timed out writing QUIC TCP connect header".into()))?
        .map_err(|e| BifrostError::Network(format!("Failed writing QUIC TCP header: {e}")))?;

    let eligible = spec.tuning.congestion_control == bifrost_storage::CongestionControl::Auto
        && spec.tuning.stream_receive_window_bytes == 4 * 1024 * 1024
        && conn.rtt() >= Duration::from_millis(15);
    let guard = PoolStreamGuard::new_tcp(Arc::clone(pooled));
    let lazy_hy2 = hy && fast_open;
    // Include the response header in the stream offset before handing it to TCP.
    let mut stream = QuicClientStream::new(send, recv, eligible, lazy_hy2, Some(guard));
    if hy && !lazy_hy2 {
        let mut health_rx = pooled.health_rx.clone();
        let resp_res = tokio::select! {
            res = timeout(CONNECT_TIMEOUT, packet::tcp_response(&mut stream)) => res,
            _ = async {
                loop {
                    if ConnHealth::from_u8(*health_rx.borrow()) == ConnHealth::Blackholed {
                        break;
                    }
                    if health_rx.changed().await.is_err() {
                        std::future::pending::<()>().await;
                    }
                }
            } => {
                return Err(BifrostError::Network(
                    "Hysteria 2 TCPResponse aborted: UDP blackhole detected".into(),
                ));
            }
        };
        resp_res
            .map_err(|_| BifrostError::Network("Hysteria 2 TCPResponse timed out".into()))?
            .map_err(|e| BifrostError::Network(format!("Hysteria 2 TCPResponse failed: {e}")))?;
    }

    Ok(stream)
}

/// Open a TCP stream through an upstream Hysteria 2 or TUIC v5 server.
/// Domain targets are preserved as `DomainNameAddress` so DNS resolution runs at the exit.
pub(crate) async fn open_tcp(
    spec: &QuicUpstreamSpec,
    host: &str,
    port: u16,
    feedback: Option<&dyn UpstreamFeedback>,
) -> Result<QuicClientStream> {
    open_tcp_inner(spec, host, port, feedback, &[], false).await
}

pub(crate) async fn open_tcp_with_prefix(
    spec: &QuicUpstreamSpec,
    host: &str,
    port: u16,
    feedback: Option<&dyn UpstreamFeedback>,
    prefix: &[u8],
) -> Result<QuicClientStream> {
    open_tcp_inner(spec, host, port, feedback, prefix, false).await
}

/// Open a TCP stream in Hysteria 2 fast-open mode (returns immediately after writing
/// the coalesced CONNECT + prefix frame; `TCPResponse` is validated lazily on first read).
pub(crate) async fn open_tcp_fast_open(
    spec: &QuicUpstreamSpec,
    host: &str,
    port: u16,
    feedback: Option<&dyn UpstreamFeedback>,
    prefix: &[u8],
) -> Result<QuicClientStream> {
    open_tcp_inner(spec, host, port, feedback, prefix, true).await
}

async fn open_tcp_inner(
    spec: &QuicUpstreamSpec,
    host: &str,
    port: u16,
    feedback: Option<&dyn UpstreamFeedback>,
    prefix: &[u8],
    fast_open: bool,
) -> Result<QuicClientStream> {
    let target_addr = parse_target(host, port)
        .map_err(|e| BifrostError::Parse(format!("Invalid target {host}:{port}: {e}")))?;
    for attempt in 0..2 {
        let pooled = acquire_connection(spec, feedback).await?;
        match open_tcp_on_conn(&pooled, prefix, spec, &target_addr, fast_open).await {
            Ok(stream) => {
                pooled.touch();
                return Ok(stream);
            }
            Err(first_err) => {
                let conn_dead = pooled.connection.close_reason().is_some()
                    || pooled.health_state() == ConnHealth::Blackholed;
                if conn_dead {
                    invalidate_connection(spec, &pooled).await;
                }
                // Safe single retry when no application prefix bytes were sent and the
                // pooled connection died/blackholed (e.g. seamless failover to a new port).
                if attempt == 0 && conn_dead && prefix.is_empty() {
                    continue;
                }
                if let Some(fb) = feedback {
                    fb.failed();
                }
                return Err(first_err);
            }
        }
    }
    unreachable!()
}

/// Relay a UDP association over an upstream Hysteria 2 or TUIC v5 server.
/// Preserves native QUIC DATAGRAM mode by default; TUIC only uses reliable
/// uni-streams when explicitly configured with `TuicUdpRelayMode::Quic`.
pub(crate) async fn associate_udp(
    spec: &QuicUpstreamSpec,
    host: &str,
    port: u16,
    mut flow: UdpFlow,
    feedback: Option<&dyn UpstreamFeedback>,
) -> Result<()> {
    let dest = parse_target(host, port)
        .map_err(|e| BifrostError::Parse(format!("Invalid UDP target {host}:{port}: {e}")))?;
    let hy = matches!(spec.protocol, QuicUpstreamProtocol::Hysteria2);
    let reliable = !hy && matches!(spec.udp_relay_mode, TuicUdpRelayMode::Quic);
    let (pooled, mut assoc) = loop {
        let pooled = acquire_connection(spec, feedback).await?;
        let dispatcher = pooled
            .udp
            .get_or_init(|| udp::Dispatcher::new(pooled.connection.clone(), hy));
        if reliable {
            // TCP and native associations can create this pool entry first.
            // Raise reply credit only on demand, keeping H3 defaults intact.
            pooled
                .connection
                .set_max_concurrent_uni_streams(super::quic::TUIC_RELAY_CREDIT.into());
        }
        if let Some(assoc) = dispatcher.register(reliable) {
            break (pooled, assoc);
        }
        // Wire IDs are exhausted. Existing flows retain their Arc and reader.
        invalidate_connection(spec, &pooled).await;
    };
    let _guard = PoolStreamGuard::new_udp(Arc::clone(&pooled));
    let conn = &pooled.connection;
    let assoc_id = assoc.id;
    let mut seq = 0u16;

    loop {
        tokio::select! {
            error = conn.closed() => {
                invalidate_connection(spec, &pooled).await;
                match error {
                    quinn::ConnectionError::LocallyClosed => break Ok(()),
                    quinn::ConnectionError::ApplicationClosed(ref close) if close.error_code == 0u32.into() => break Ok(()),
                    _ => {
                        if let Some(fb) = feedback {
                            fb.failed();
                        }
                        break Err(BifrostError::Network(format!("QUIC UDP connection closed: {error}")));
                    }
                }
            }
            maybe_pkt = flow.rx.recv() => {
                let Some(payload) = maybe_pkt else {
                    if !hy {
                        // Send TUIC Dissociate command (0x0503 + u16 assoc_id)
                        let frame = [
                            0x05,
                            0x03,
                            ((assoc_id >> 8) & 0xff) as u8,
                            (assoc_id & 0xff) as u8,
                        ];
                        if let Ok(mut out) = conn.open_uni().await {
                            let _ = out.write_all(&frame).await;
                            let _ = out.finish();
                        }
                    }
                    break Ok(());
                };
                if payload.len() > MAX_UDP_PENDING_BYTES {
                    continue;
                }
                seq = seq.wrapping_add(1);
                let max_size = if reliable {
                    MAX_TUIC_FRAME
                } else {
                    conn.max_datagram_size().unwrap_or(1200)
                };
                let Ok(packets) = packet::encode(hy, assoc_id, seq, &dest, &payload, max_size) else {
                    continue;
                };
                let mut sent_ok = false;
                for pkt in packets {
                    if reliable {
                        let c = conn.clone();
                        let res = timeout(HANDSHAKE, async move {
                            let mut out = c.open_uni().await?;
                            out.write_all(&pkt).await?;
                            out.finish().map_err(io::Error::other)
                        })
                        .await;
                        if matches!(res, Ok(Ok(()))) {
                            sent_ok = true;
                        }
                    } else if conn.send_datagram(pkt.into()).is_ok() {
                        sent_ok = true;
                    }
                }
                if sent_ok {
                    flow.sent(payload.len());
                    pooled.touch();
                }
            }
            reply = assoc.replies.recv() => {
                let Some((from, data)) = reply else { break Ok(()) };
                flow.reply(&from, &dest, &data).await?;
                pooled.touch();
            }
            _ = tokio::time::sleep(POOL_IDLE_TIMEOUT) => {
                break Ok(());
            }
        }
    }
}

#[cfg(test)]
pub(crate) static UPSTREAM_CONFIG_TEST_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancelled_quic_dial_releases_waiters_without_poisoning_pool() {
        let sink = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let spec = QuicUpstreamSpec {
            protocol: QuicUpstreamProtocol::Hysteria2,
            host: "127.0.0.1".into(),
            port: sink.local_addr().unwrap().port(),
            server_name: "localhost".into(),
            uuid: None,
            password: "cancel-test".into(),
            ech: None,
            ca_pem: None,
            pins: vec![],
            options: Default::default(),
            udp_relay_mode: TuicUdpRelayMode::Native,
            tuning: Default::default(),
        };
        let mut first = Box::pin(authenticate(&spec));
        let mut waiter = Box::pin(authenticate(&spec));
        let mut packet = [0u8; 1500];
        let first_peer = tokio::select! {
            result = &mut first => panic!("unexpected handshake result {result:?}"),
            result = timeout(Duration::from_secs(3), sink.recv_from(&mut packet)) => result.unwrap().unwrap().1,
        };
        assert!(futures_util::poll!(&mut waiter).is_pending());
        drop(first);
        // Ignore any remaining packets from the cancelled endpoint.
        tokio::select! {
            result = &mut waiter => panic!("unexpected handshake result {result:?}"),
            result = timeout(Duration::from_secs(3), async {
                while sink.recv_from(&mut packet).await.unwrap().1 == first_peer {}
            }) => result.expect("stale pooled dial blocked retry"),
        }
        drop(waiter);
        POOL.lock().await.remove(&spec.pool_key());
    }

    #[tokio::test]
    async fn port_hopping_fails_over_from_blackholed_port_to_healthy_port_under_two_seconds() {
        crate::ensure_crypto_provider();
        let leaf = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let mut tls = bifrost_tls::server_config_builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.cert.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(leaf.signing_key.serialize_der())
                    .into(),
            )
            .unwrap();
        tls.alpn_protocols = vec![b"h3".to_vec()];
        let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls).unwrap();

        // Port 1 is a blackhole UDP sink (drops 100% of packets); Port 2 is a live HY2 server.
        let blackhole = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let dead_port = blackhole.local_addr().unwrap().port();
        let server = Endpoint::server(
            quinn::ServerConfig::with_crypto(Arc::new(crypto)),
            "127.0.0.1:0".parse().unwrap(),
        )
        .unwrap();
        let live_port = server.local_addr().unwrap().port();

        let spec = QuicUpstreamSpec {
            protocol: QuicUpstreamProtocol::Hysteria2,
            host: "127.0.0.1".into(),
            port: dead_port,
            server_name: "localhost".into(),
            uuid: None,
            password: "hop-failover".into(),
            ech: None,
            ca_pem: Some(leaf.cert.pem()),
            pins: vec![],
            options: Options::Plain,
            udp_relay_mode: TuicUdpRelayMode::Native,
            tuning: bifrost_storage::QuicTuning {
                port_hopping: Some(format!("{dead_port},{live_port}")),
                hop_interval_secs: 30,
                pool_max_connections: 2,
                ..Default::default()
            },
        };

        let server_task = tokio::spawn(async move {
            let conn = server.accept().await.unwrap().await.unwrap();
            let mut h3 =
                h3::server::Connection::<_, Bytes>::new(h3_quinn::Connection::new(conn.clone()))
                    .await
                    .unwrap();
            let (_, mut auth) = h3
                .accept()
                .await
                .unwrap()
                .unwrap()
                .resolve_request()
                .await
                .unwrap();
            auth.send_response(hyper::Response::builder().status(233).body(()).unwrap())
                .await
                .unwrap();
            auth.finish().await.unwrap();
            let (mut send, mut recv) = conn.accept_bi().await.unwrap();
            let mut req = [0u8; 32];
            let n = recv.read(&mut req).await.unwrap().unwrap();
            assert!(n >= 2 && &req[..2] == b"\x44\x01");
            // Reply with valid TCPResponse ([0, 0, 0]) + payload "ok".
            send.write_all(b"\x00\x00\x00ok").await.unwrap();
            send.finish().unwrap();
            let _ = conn.closed().await;
        });

        let start = Instant::now();
        let mut stream = open_tcp_fast_open(&spec, "127.0.0.1", 443, None, b"hi")
            .await
            .unwrap();
        let mut reply = [0u8; 2];
        tokio::io::AsyncReadExt::read_exact(&mut stream, &mut reply)
            .await
            .unwrap();
        assert_eq!(&reply, b"ok");
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "port-hop failover took {:?}",
            start.elapsed()
        );
        drop(stream);
        POOL.lock().await.remove(&spec.pool_key());
        server_task.abort();
    }

    #[tokio::test]
    async fn hy2_fast_open_lazy_response_handles_padding_varint_and_rejection() {
        crate::ensure_crypto_provider();
        let leaf = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let mut tls = bifrost_tls::server_config_builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.cert.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(leaf.signing_key.serialize_der())
                    .into(),
            )
            .unwrap();
        tls.alpn_protocols = vec![b"h3".to_vec()];
        let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls).unwrap();
        let server = Endpoint::server(
            quinn::ServerConfig::with_crypto(Arc::new(crypto)),
            "127.0.0.1:0".parse().unwrap(),
        )
        .unwrap();
        let port = server.local_addr().unwrap().port();
        let spec = QuicUpstreamSpec {
            protocol: QuicUpstreamProtocol::Hysteria2,
            host: "127.0.0.1".into(),
            port,
            server_name: "localhost".into(),
            uuid: None,
            password: "lazy-resp".into(),
            ech: None,
            ca_pem: Some(leaf.cert.pem()),
            pins: vec![],
            options: Options::Plain,
            udp_relay_mode: TuicUdpRelayMode::Native,
            tuning: bifrost_storage::QuicTuning {
                zero_rtt_handshake: false,
                pool_max_connections: 2,
                pool_streams_per_connection: 1,
                ..Default::default()
            },
        };

        let server_task = tokio::spawn(async move {
            let mut accepted_conns = 0usize;
            while let Some(inc) = server.accept().await {
                accepted_conns += 1;
                let conn = inc.await.unwrap();
                let mut h3 = h3::server::Connection::<_, Bytes>::new(h3_quinn::Connection::new(
                    conn.clone(),
                ))
                .await
                .unwrap();
                let (_, mut auth) = h3
                    .accept()
                    .await
                    .unwrap()
                    .unwrap()
                    .resolve_request()
                    .await
                    .unwrap();
                auth.send_response(hyper::Response::builder().status(233).body(()).unwrap())
                    .await
                    .unwrap();
                auth.finish().await.unwrap();
                tokio::spawn(async move {
                    let _keep = h3;
                    let mut stream_idx = 0usize;
                    while let Ok((mut send, mut recv)) = conn.accept_bi().await {
                        stream_idx += 1;
                        let mut req = [0u8; 64];
                        let _ = recv.read(&mut req).await;
                        if stream_idx == 1 {
                            // 2-byte QUIC varint (64 bytes msg) + 3 bytes padding + payload "hello".
                            let mut resp = vec![0x00, 0x40, 0x40];
                            resp.extend([b'm'; 64]);
                            resp.push(3);
                            resp.extend([b'p'; 3]);
                            resp.extend_from_slice(b"hello");
                            send.write_all(&resp).await.unwrap();
                            send.finish().unwrap();
                        } else {
                            // Reject with status=1.
                            send.write_all(&[1, 0, 0]).await.unwrap();
                            send.finish().unwrap();
                        }
                    }
                });
                if accepted_conns >= 2 {
                    break;
                }
            }
        });

        // Stream 1: 2-byte varint msg + padding stripped cleanly, payload delivered intact.
        let mut s1 = open_tcp_fast_open(&spec, "127.0.0.1", 443, None, b"req1")
            .await
            .unwrap();
        // Stream 2 opened while stream 1 is still active (threshold=1 -> triggers elastic scale-up!).
        let mut s2 = open_tcp_fast_open(&spec, "127.0.0.1", 443, None, b"req2")
            .await
            .unwrap();
        let mut buf = [0u8; 5];
        tokio::io::AsyncReadExt::read_exact(&mut s1, &mut buf)
            .await
            .unwrap();
        assert_eq!(&buf, b"hello");

        let mut rej = [0u8; 5];
        let err = tokio::io::AsyncReadExt::read(&mut s2, &mut rej)
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionRefused);

        drop(s1);
        drop(s2);
        tokio::time::sleep(Duration::from_millis(50)).await;
        POOL.lock().await.remove(&spec.pool_key());
        server_task.abort();
    }

    #[tokio::test]
    async fn hy2_fast_open_parser_rejects_malformed_truncated_and_oversized_responses() {
        crate::ensure_crypto_provider();
        let leaf = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let mut tls = bifrost_tls::server_config_builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.cert.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(leaf.signing_key.serialize_der())
                    .into(),
            )
            .unwrap();
        tls.alpn_protocols = vec![b"h3".to_vec()];
        let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls).unwrap();
        let server = Endpoint::server(
            quinn::ServerConfig::with_crypto(Arc::new(crypto)),
            "127.0.0.1:0".parse().unwrap(),
        )
        .unwrap();
        let port = server.local_addr().unwrap().port();
        let spec = QuicUpstreamSpec {
            protocol: QuicUpstreamProtocol::Hysteria2,
            host: "127.0.0.1".into(),
            port,
            server_name: "localhost".into(),
            uuid: None,
            password: "parser-errs".into(),
            ech: None,
            ca_pem: Some(leaf.cert.pem()),
            pins: vec![],
            options: Options::Plain,
            udp_relay_mode: TuicUdpRelayMode::Native,
            tuning: bifrost_storage::QuicTuning {
                zero_rtt_handshake: false,
                pool_max_connections: 1,
                ..Default::default()
            },
        };

        // 5 distinct malformed HY2 TCPResponse payloads covering every parser error branch:
        // 1. Empty EOF before status
        // 2. Status=0 then EOF before varint
        // 3. Status=0 + 2-byte varint prefix (0x40) then EOF inside varint
        // 4. Status=0 + 2-byte varint > 4096 (0x50, 0x01 = 4097)
        // 5. Status=0 + len=5 then truncated 2-byte payload
        let cases: Vec<(&[u8], io::ErrorKind)> = vec![
            (b"", io::ErrorKind::UnexpectedEof),
            (b"\x00", io::ErrorKind::UnexpectedEof),
            (b"\x00\x40", io::ErrorKind::UnexpectedEof),
            (b"\x00\x50\x01", io::ErrorKind::InvalidData),
            (b"\x00\x05ab", io::ErrorKind::UnexpectedEof),
        ];

        let payloads: Vec<Vec<u8>> = cases.iter().map(|(b, _)| b.to_vec()).collect();
        let server_task = tokio::spawn(async move {
            for round in 0..2 {
                let conn = server.accept().await.unwrap().await.unwrap();
                let mut h3 = h3::server::Connection::<_, Bytes>::new(h3_quinn::Connection::new(
                    conn.clone(),
                ))
                .await
                .unwrap();
                let (_, mut auth) = h3
                    .accept()
                    .await
                    .unwrap()
                    .unwrap()
                    .resolve_request()
                    .await
                    .unwrap();
                auth.send_response(hyper::Response::builder().status(233).body(()).unwrap())
                    .await
                    .unwrap();
                auth.finish().await.unwrap();
                if round == 0 {
                    let payloads = payloads.clone();
                    tokio::spawn(async move {
                        let _keep = h3;
                        for payload in payloads {
                            let (mut send, mut recv) = conn.accept_bi().await.unwrap();
                            let mut req = [0u8; 64];
                            let _ = recv.read(&mut req).await;
                            if !payload.is_empty() {
                                send.write_all(&payload).await.unwrap();
                            }
                            send.finish().unwrap();
                        }
                        let _ = conn.closed().await;
                    });
                } else {
                    let _ = conn.closed().await;
                }
            }
        });

        for (_, expected_kind) in &cases {
            let mut stream = open_tcp_fast_open(&spec, "127.0.0.1", 443, None, b"x")
                .await
                .unwrap();
            let mut out = [0u8; 8];
            let err = tokio::io::AsyncReadExt::read(&mut stream, &mut out)
                .await
                .unwrap_err();
            assert_eq!(err.kind(), *expected_kind);
        }

        // Also exercise PoolEntry idle shrink, blackhole eviction, and make-before-break replacement.
        let key = spec.pool_key();
        let c2 = dial_fresh(&spec, port, CONNECT_TIMEOUT).await.unwrap();
        let c2_id = c2.id;
        {
            let mut pool = POOL.lock().await;
            let entry = pool.get_mut(&key).unwrap();
            entry.conns.push(Arc::clone(&c2));
            let guard_debug = format!("{:?}", PoolStreamGuard::new_udp(Arc::clone(&c2)));
            assert!(guard_debug.contains("PoolStreamGuard"));
            *c2.last_used.lock() = Instant::now() - Duration::from_secs(30);
            entry.retain_live(Instant::now());
            assert_eq!(entry.conns.len(), 1);
        }
        on_connection_blackholed(key.clone(), spec.clone(), c2_id, port).await;
        POOL.lock().await.remove(&key);
        server_task.abort();
    }

    #[tokio::test]
    async fn background_dial_supports_make_before_break_replacement_and_error_handling() {
        crate::ensure_crypto_provider();
        let leaf = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let mut tls = bifrost_tls::server_config_builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.cert.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(leaf.signing_key.serialize_der())
                    .into(),
            )
            .unwrap();
        tls.alpn_protocols = vec![b"h3".to_vec()];
        let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls).unwrap();
        let server = Endpoint::server(
            quinn::ServerConfig::with_crypto(Arc::new(crypto)),
            "127.0.0.1:0".parse().unwrap(),
        )
        .unwrap();
        let live_port = server.local_addr().unwrap().port();
        let sink = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let dead_port = sink.local_addr().unwrap().port();

        let server_task = tokio::spawn(async move {
            for _ in 0..3 {
                let Some(inc) = server.accept().await else {
                    break;
                };
                let conn = inc.await.unwrap();
                let mut h3 = h3::server::Connection::<_, Bytes>::new(h3_quinn::Connection::new(
                    conn.clone(),
                ))
                .await
                .unwrap();
                let (_, mut auth) = h3
                    .accept()
                    .await
                    .unwrap()
                    .unwrap()
                    .resolve_request()
                    .await
                    .unwrap();
                auth.send_response(hyper::Response::builder().status(233).body(()).unwrap())
                    .await
                    .unwrap();
                auth.finish().await.unwrap();
                tokio::spawn(async move {
                    let _keep = h3;
                    let _ = conn.closed().await;
                });
            }
        });

        let spec = QuicUpstreamSpec {
            protocol: QuicUpstreamProtocol::Hysteria2,
            host: "127.0.0.1".into(),
            port: live_port,
            server_name: "localhost".into(),
            uuid: None,
            password: "mbb-test".into(),
            ech: None,
            ca_pem: Some(leaf.cert.pem()),
            pins: vec![],
            options: Options::Plain,
            udp_relay_mode: TuicUdpRelayMode::Native,
            tuning: bifrost_storage::QuicTuning {
                zero_rtt_handshake: false,
                pool_max_connections: 2,
                ..Default::default()
            },
        };
        let key = spec.pool_key();
        // Dial initial connection into pool.
        let c1 = acquire_connection(&spec, None).await.unwrap();
        let c1_id = c1.id;

        // Make-before-break replacement promotes fresh conn and marks c1 Draining.
        spawn_background_dial(key.clone(), spec.clone(), Some(c1_id), None);
        timeout(Duration::from_secs(3), async {
            loop {
                if c1.health_state() == ConnHealth::Draining {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();

        // Scale up to fill pool_max_connections == 2, then verify extra scale dial is a no-op.
        spawn_background_dial(key.clone(), spec.clone(), None, None);
        timeout(Duration::from_secs(3), async {
            loop {
                if POOL.lock().await.get(&key).map(|e| e.conns.len()) == Some(2) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        spawn_background_dial(key.clone(), spec.clone(), None, None);
        tokio::time::sleep(Duration::from_millis(30)).await;

        // Failed background dial against blackholed port quarantines it cleanly without panicking.
        let dead_spec = QuicUpstreamSpec {
            port: dead_port,
            tuning: bifrost_storage::QuicTuning {
                port_hopping: Some(format!("{dead_port},{dead_port}")),
                pool_max_connections: 2,
                ..spec.tuning.clone()
            },
            ..spec.clone()
        };
        let dead_key = dead_spec.pool_key();
        {
            let mut pool = POOL.lock().await;
            pool.insert(
                dead_key.clone(),
                PoolEntry::new(&dead_spec, POOL_GENERATION.load(Ordering::Relaxed)),
            );
        }
        spawn_background_dial(dead_key.clone(), dead_spec, None, None);
        tokio::time::sleep(Duration::from_millis(50)).await;

        POOL.lock().await.remove(&key);
        POOL.lock().await.remove(&dead_key);
        server_task.abort();
    }

    #[tokio::test]
    async fn upstream_tuning_reads_registered_config_manager_and_isolates_pool_key() {
        let _guard = UPSTREAM_CONFIG_TEST_LOCK.lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let cm = Arc::new(bifrost_storage::ConfigManager::new(tmp.path().into()).unwrap());
        register_config_manager(&cm);

        let initial = cm.vpn_quic().await;
        assert_eq!(
            upstream_tuning_from(&cm, QuicUpstreamProtocol::Hysteria2),
            initial.upstream_hysteria2
        );
        assert_eq!(
            upstream_tuning_from(&cm, QuicUpstreamProtocol::Tuic),
            initial.upstream_tuic
        );

        let mut next = initial.clone();
        next.upstream_hysteria2.max_udp_payload_size = 1320;
        next.upstream_hysteria2.udp_socket_buffer_bytes = 2 * 1024 * 1024;
        next.upstream_hysteria2.packet_threshold = 24;
        next.upstream_tuic.max_udp_payload_size = 1340;
        next.upstream_tuic.time_threshold_permille = 2500;
        assert!(cm
            .replace_vpn_quic(initial.clone(), next.clone())
            .await
            .unwrap());

        let hy_tuning = upstream_tuning_from(&cm, QuicUpstreamProtocol::Hysteria2);
        let tuic_tuning = upstream_tuning_from(&cm, QuicUpstreamProtocol::Tuic);
        assert_eq!(hy_tuning.max_udp_payload_size, 1320);
        assert_eq!(hy_tuning.udp_socket_buffer_bytes, 2 * 1024 * 1024);
        assert_eq!(hy_tuning.packet_threshold, 24);
        assert_eq!(tuic_tuning.max_udp_payload_size, 1340);
        assert_eq!(tuic_tuning.time_threshold_permille, 2500);

        register_config_manager(&cm);
        assert_eq!(
            current_upstream_tuning(QuicUpstreamProtocol::Hysteria2),
            hy_tuning
        );
        assert_eq!(
            current_upstream_tuning(QuicUpstreamProtocol::Tuic),
            tuic_tuning
        );

        let spec_before = QuicUpstreamSpec {
            protocol: QuicUpstreamProtocol::Hysteria2,
            host: "127.0.0.1".into(),
            port: 8445,
            server_name: "localhost".into(),
            uuid: None,
            password: "secret".into(),
            ech: None,
            ca_pem: None,
            pins: vec![],
            options: Default::default(),
            udp_relay_mode: TuicUdpRelayMode::Native,
            tuning: initial.upstream_hysteria2,
        };
        let spec_after = QuicUpstreamSpec {
            tuning: hy_tuning,
            ..spec_before.clone()
        };
        assert_ne!(spec_before.pool_key(), spec_after.pool_key());
        let mut encrypted = spec_before.clone();
        use base64::Engine;
        let wire = base64::engine::general_purpose::STANDARD.decode("AEb+DQBCAAAgACAKBd3IWxN8r8tM7M84drdS0l5+DD2oMWxNFwZzWIGkYAAMAAEAAQABAAIAAQADAAtwdWJsaWMudGVzdAAA").unwrap();
        encrypted.ech = Some(crate::vpn_egress::ech::Config::parse(&wire).unwrap());
        assert_ne!(spec_before.pool_key(), encrypted.pool_key());
        build_client_config(&encrypted).unwrap();
        let mut pinned = spec_before.clone();
        pinned.pins.push([1; 32]);
        assert_ne!(spec_before.pool_key(), pinned.pool_key());

        // Dropping the registered ConfigManager reverts the Weak slot to defaults.
        *UPSTREAM_CONFIG.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::downgrade(&cm));
        drop(cm);
        assert_eq!(
            current_upstream_tuning(QuicUpstreamProtocol::Hysteria2),
            bifrost_storage::QuicTuning::default()
        );
        assert_eq!(
            current_upstream_tuning(QuicUpstreamProtocol::Tuic),
            bifrost_storage::QuicTuning::default()
        );
    }

    #[tokio::test]
    async fn current_tunnel_tuning_tracks_registered_config_manager() {
        let _guard = UPSTREAM_CONFIG_TEST_LOCK.lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let cm = Arc::new(bifrost_storage::ConfigManager::new(tmp.path().into()).unwrap());
        register_config_manager(&cm);
        let old = cm.vpn_tunnel().await;
        assert_eq!(current_tunnel_tuning(), old);
        let mut next = old;
        next.udp_relay_socket_buffer_bytes = 4_194_304;
        next.upstream_connect_timeout_secs = 15;
        next.prefer_ipv4_direct = false;
        assert!(cm.replace_vpn_tunnel(old, next).await.unwrap());
        assert_eq!(current_tunnel_tuning(), next);
        drop(cm);
        assert_eq!(
            current_tunnel_tuning(),
            bifrost_storage::TunnelTuning::default()
        );
    }
}
