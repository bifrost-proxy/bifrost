//! Production Hysteria 2 and TUIC v5 upstream QUIC client with pooled connections,
//! TCP stream opening, and UDP relay (native QUIC datagram or TUIC reliable uni-stream).
//!
//! Connection pool entries are isolated by `(protocol, endpoint, server_name,
//! credential_fingerprint, ca_fingerprint, tuning_fingerprint)` so changing credentials,
//! TLS roots, or transport config immediately stops reusing old connections.

mod early;
mod reorder;
mod udp;
use crate::vpn_egress::HysteriaOptions;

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
    sync::{Arc, LazyLock, OnceLock},
    task::{Context, Poll},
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
struct PoolKey {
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
    fn pool_key(&self) -> PoolKey {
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

/// Bidirectional stream over an upstream Hysteria 2 or TUIC v5 QUIC connection.
#[derive(Debug)]
pub(crate) struct QuicClientStream {
    recv: RecvStream,
    send: SendStream,
    reader: reorder::Reader,
}

impl QuicClientStream {
    fn new(send: SendStream, recv: RecvStream, eligible: bool) -> Self {
        Self {
            recv,
            send,
            reader: reorder::Reader::new(eligible),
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

type H3ClientKeepalive = (
    h3::client::Connection<h3_quinn::Connection, Bytes>,
    h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>,
);

struct PooledConnection {
    _adaptive: tokio::task::JoinSet<()>,
    _endpoint: Endpoint,
    connection: Connection,
    _h3: Option<H3ClientKeepalive>,
    last_used: Mutex<Instant>,
    udp: OnceLock<udp::Dispatcher>,
}

impl PooledConnection {
    fn is_usable(&self) -> bool {
        self.connection.close_reason().is_none()
            && self
                .last_used
                .try_lock()
                .map_or(true, |t| t.elapsed() < POOL_IDLE_TIMEOUT)
    }

    async fn touch(&self) {
        *self.last_used.lock().await = Instant::now();
    }
}

#[derive(Default)]
struct PoolEntry {
    conn: Option<Arc<PooledConnection>>,
    connecting: Option<watch::Receiver<()>>,
    failures: u32,
    backoff_until: Option<Instant>,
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
    let mut guard = POOL.lock().await;
    for (_, entry) in guard.drain() {
        if let Some(c) = entry.conn {
            c.connection.close(0u32.into(), b"pool_cleared");
        }
    }
}

fn build_client_config(spec: &QuicUpstreamSpec) -> Result<quinn::ClientConfig> {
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
    tls.enable_early_data = matches!(spec.options, Options::TuicEarly(_));
    tls.alpn_protocols = vec![b"h3".to_vec()];
    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)
        .map_err(|e| BifrostError::Tls(format!("Invalid QUIC TLS config: {e}")))?;
    let mut cfg = quinn::ClientConfig::new(Arc::new(crypto));
    cfg.transport_config(quic_transport(spec.tuning));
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

async fn authenticate_hysteria2(conn: &Connection, password: &str) -> Result<H3ClientKeepalive> {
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

async fn dial_fresh(spec: &QuicUpstreamSpec) -> Result<Arc<PooledConnection>> {
    let addr = resolve_remote(&spec.host, spec.port).await?;
    let cfg = early::config(spec)?;
    let bind_ip = if addr.is_ipv4() {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    } else {
        IpAddr::V6(Ipv6Addr::UNSPECIFIED)
    };
    let endpoint = super::quic::socket::bind_upstream(
        SocketAddr::new(bind_ip, 0),
        spec.tuning,
        addr,
        &spec.options,
    )
    .map_err(|e| BifrostError::Network(format!("Failed to bind QUIC client socket: {e}")))?;
    let connecting = endpoint
        .connect_with(cfg, addr, &spec.server_name)
        .map_err(|e| BifrostError::Tls(format!("QUIC connect config error: {e}")))?;
    let connection = early::handshake(connecting, &spec.options).await?;

    if !spec.pins.is_empty() {
        let certs = connection
            .peer_identity()
            .and_then(|v| v.downcast::<Vec<CertificateDer<'static>>>().ok());
        crate::vpn_egress::verify_key(&spec.pins, certs.as_deref().map(Vec::as_slice))
            .map_err(|e| BifrostError::Tls(e.to_string()))?;
    }
    let h3 = match spec.protocol {
        QuicUpstreamProtocol::Hysteria2 => Some(
            timeout(
                CONNECT_TIMEOUT,
                authenticate_hysteria2(&connection, &spec.password),
            )
            .await
            .map_err(|_| BifrostError::Network("Hysteria 2 upstream auth timed out".into()))??,
        ),
        QuicUpstreamProtocol::Tuic => {
            let uuid = spec
                .uuid
                .ok_or_else(|| BifrostError::Config("TUIC upstream requires UUID".into()))?;
            timeout(
                CONNECT_TIMEOUT,
                authenticate_tuic(&connection, uuid, &spec.password),
            )
            .await
            .map_err(|_| BifrostError::Network("TUIC upstream auth timed out".into()))??;
            None
        }
    };

    Ok(Arc::new(PooledConnection {
        _adaptive: super::quic::adaptive::monitor(
            &connection,
            spec.tuning,
            ("upstream", spec.pool_key()),
            None,
        ),
        _endpoint: endpoint,
        connection,
        _h3: h3,
        last_used: Mutex::new(Instant::now()),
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
    loop {
        let dial = {
            let mut pool = POOL.lock().await;
            // Opportunistic eviction of stale/closed entries across the pool.
            pool.retain(|_, e| {
                e.connecting
                    .as_ref()
                    .is_some_and(|rx| rx.has_changed().is_ok())
                    || e.conn.as_ref().is_some_and(|c| c.is_usable())
                    || e.backoff_until.is_some_and(|t| Instant::now() < t)
            });
            let entry = pool.entry(key.clone()).or_default();
            if let Some(existing) = entry.conn.as_ref().filter(|c| c.is_usable()) {
                let c = Arc::clone(existing);
                drop(pool);
                c.touch().await;
                return Ok(c);
            }
            entry.conn = None;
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
            owner
        };

        let dialed = dial_fresh(spec).await;
        let mut pool = POOL.lock().await;
        // Config reload can clear the pool and start a different dial.
        let Some(entry) = pool.get_mut(&key).filter(|entry| {
            entry
                .connecting
                .as_ref()
                .is_some_and(|rx| rx.same_channel(&dial.subscribe()))
        }) else {
            return dialed;
        };
        entry.connecting = None;
        match dialed {
            Ok(conn) => {
                entry.conn = Some(Arc::clone(&conn));
                entry.failures = 0;
                entry.backoff_until = None;
                return Ok(conn);
            }
            Err(err) => {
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
        if entry.conn.as_ref().is_some_and(|c| Arc::ptr_eq(c, failed)) {
            entry.conn = None;
        }
    }
}

async fn open_tcp_on_conn(
    conn: &Connection,
    prefix: &[u8],
    spec: &QuicUpstreamSpec,
    target_addr: &Address,
) -> Result<QuicClientStream> {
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
    // Include the response header in the stream offset before handing it to TCP.
    let mut stream = QuicClientStream::new(send, recv, eligible);
    if hy {
        timeout(CONNECT_TIMEOUT, packet::tcp_response(&mut stream))
            .await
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
    open_tcp_with_prefix(spec, host, port, feedback, &[]).await
}

pub(crate) async fn open_tcp_with_prefix(
    spec: &QuicUpstreamSpec,
    host: &str,
    port: u16,
    feedback: Option<&dyn UpstreamFeedback>,
    prefix: &[u8],
) -> Result<QuicClientStream> {
    let target_addr = parse_target(host, port)
        .map_err(|e| BifrostError::Parse(format!("Invalid target {host}:{port}: {e}")))?;
    let pooled = acquire_connection(spec, feedback).await?;
    match open_tcp_on_conn(&pooled.connection, prefix, spec, &target_addr).await {
        Ok(stream) => {
            pooled.touch().await;
            Ok(stream)
        }
        Err(first_err) => {
            if pooled.connection.close_reason().is_some() {
                invalidate_connection(spec, &pooled).await;
            }
            if let Some(fb) = feedback {
                fb.failed();
            }
            Err(first_err)
        }
    }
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
                    pooled.touch().await;
                }
            }
            reply = assoc.replies.recv() => {
                let Some((from, data)) = reply else { break Ok(()) };
                flow.reply(&from, &dest, &data).await?;
                pooled.touch().await;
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

        let mut next = initial;
        next.upstream_hysteria2.max_udp_payload_size = 1320;
        next.upstream_hysteria2.udp_socket_buffer_bytes = 2 * 1024 * 1024;
        next.upstream_hysteria2.packet_threshold = 24;
        next.upstream_tuic.max_udp_payload_size = 1340;
        next.upstream_tuic.time_threshold_permille = 2500;
        assert!(cm.replace_vpn_quic(initial, next).await.unwrap());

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
        let wire=base64::engine::general_purpose::STANDARD.decode("AEb+DQBCAAAgACAKBd3IWxN8r8tM7M84drdS0l5+DD2oMWxNFwZzWIGkYAAMAAEAAQABAAIAAQADAAtwdWJsaWMudGVzdAAA").unwrap();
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
