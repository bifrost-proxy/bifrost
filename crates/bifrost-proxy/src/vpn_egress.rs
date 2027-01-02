//! Adapter from native VPN flows to the existing encrypted client implementations.
pub(crate) mod circuit;
mod datagram;
pub mod ech;
mod obfs;
mod security;
use crate::proxy::encrypted::multiplex;
pub use crate::proxy::encrypted::sniff::tcp_hint;
#[cfg(target_os = "linux")]
pub use crate::proxy::encrypted::tunnels::receive_headroom;
pub use crate::proxy::encrypted::tunnels::wireguard::tcp::{client_flow, client_tuple};
use crate::proxy::encrypted::{ss, trojan, tunnels::quic_client as quic, Downstream, UdpFlow};
pub use datagram::HysteriaOptions;
use rustls::pki_types::{pem::PemObject, CertificateDer, ServerName};
pub(crate) use security::verify_key;
use std::{io, net::SocketAddr, sync::Arc};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpSocket,
    sync::mpsc,
    time::{timeout, Duration},
};
use uuid::Uuid;

#[derive(Clone, Copy)]
pub struct Uplink {
    pub index: u32,
    pub bind: fn(&std::net::UdpSocket, u32) -> io::Result<()>,
    pub tcp: fn(&TcpSocket, u32, bool) -> io::Result<()>,
}
tokio::task_local! { pub(crate) static UPLINK: Uplink; }

pub use bifrost_storage::CongestionControl;

/// Register a `ConfigManager` so native VPN clients inherit `[vpn.quic.upstream_*]` settings.
pub fn register_config_manager(cm: &Arc<bifrost_storage::ConfigManager>) {
    quic::register_config_manager(cm);
}

#[derive(Clone)]
pub enum Transport {
    Hysteria2,
    Tuic {
        uuid: Uuid,
        reliable: bool,
        congestion: Option<CongestionControl>,
    },
    Trojan,
    Shadowsocks {
        method: String,
    },
}
impl Transport {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Hysteria2 => "hysteria2",
            Self::Tuic { .. } => "tuic",
            Self::Trojan => "trojan",
            Self::Shadowsocks { .. } => "shadowsocks",
        }
    }
}
pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<S: AsyncRead + AsyncWrite + Unpin + Send> Stream for S {}
pub type Connection = Box<dyn Stream>;
pub struct Client {
    ech: Option<ech::Config>,
    ss_sessions: Arc<tokio::sync::Semaphore>,
    parent: Option<circuit::Parent>,
    server: SocketAddr,
    password: String,
    transport: Transport,
    uplink: Uplink,
    name: String,
    ca: Option<String>,
    pins: Vec<[u8; 32]>,
    websocket: Option<String>,
    options: quic::Options,
    mux: Option<multiplex::Session>,
    http_obfs: Option<String>,
}
impl Client {
    /// A connected datagram transport for a single QUIC destination.
    /// Dropping the transport cancels its forwarding worker.
    pub fn quic_socket(self: Arc<Self>, remote: SocketAddr) -> Arc<dyn quinn::AsyncUdpSocket> {
        Arc::new(circuit::Pipe::via(self, remote))
    }

    pub fn new(
        server: SocketAddr,
        name: String,
        password: String,
        ca: Option<String>,
        transport: Transport,
        uplink: Uplink,
    ) -> Self {
        Self {
            ech: None,
            ss_sessions: Arc::new(tokio::sync::Semaphore::new(ss::CLIENT_TCP_SLOTS)),
            parent: None,
            pins: vec![],
            websocket: None,
            options: Default::default(),
            mux: None,
            http_obfs: None,
            server,
            name,
            password,
            ca,
            transport,
            uplink,
        }
    }
    pub fn with_ech(mut self, config: Option<ech::Config>) -> Self {
        self.ech = config;
        self
    }
    pub fn with_tls_options(mut self, pins: Vec<[u8; 32]>, websocket: Option<String>) -> Self {
        self.pins = pins;
        self.websocket = websocket;
        self
    }
    pub fn with_quic_options(mut self, hy: Option<HysteriaOptions>, early: bool) -> Self {
        self.options = match self.transport {
            Transport::Hysteria2 => hy
                .map(Arc::new)
                .map(quic::Options::Hysteria)
                .unwrap_or_default(),
            Transport::Tuic { .. } if early => quic::Options::TuicEarly(Default::default()),
            _ => quic::Options::default(),
        };
        self
    }
    pub fn with_stream_options(mut self, mux: bool, http_obfs: Option<String>) -> Self {
        self.mux = mux.then(Default::default);
        self.http_obfs = http_obfs;
        self
    }
    async fn ss_stream(&self) -> io::Result<Connection> {
        let socket = self.dial(true).await?;
        match &self.http_obfs {
            Some(host) => obfs::wrap(socket, host),
            None => Ok(socket),
        }
    }
    pub fn via(mut self, parent: Arc<Self>) -> Self {
        self.parent = Some((Uuid::new_v4(), parent, self.server));
        self
    }
    async fn scoped<T>(&self, f: impl std::future::Future<Output = T>) -> T {
        circuit::PARENT
            .scope(self.parent.clone(), UPLINK.scope(self.uplink, f))
            .await
    }
    fn quic(&self) -> quic::QuicUpstreamSpec {
        let (protocol, uuid, reliable, explicit_cc) = match self.transport {
            Transport::Tuic {
                uuid,
                reliable,
                congestion,
            } => (
                quic::QuicUpstreamProtocol::Tuic,
                Some(uuid),
                reliable,
                congestion,
            ),
            _ => (quic::QuicUpstreamProtocol::Hysteria2, None, false, None),
        };
        let mut tuning = quic::current_upstream_tuning(protocol);
        if let Some(value) = explicit_cc {
            tuning.congestion_control = value;
        }
        // When Hysteria2 port-hopping is configured via sing-box `server_ports` without
        // salamander obfs, promote it to connection-level make-before-break port hopping
        // so it also benefits from Linux GSO, 0-RTT, and <2s UDP blackhole failover.
        let options = match &self.options {
            quic::Options::Hysteria(h) if !h.has_obfs() && h.hopping() => {
                if tuning.port_hopping.is_none() {
                    tuning.port_hopping = h.port_hopping_spec();
                    tuning.hop_interval_secs = h.hop_interval_secs();
                }
                quic::Options::Plain
            }
            other => other.clone(),
        };
        quic::QuicUpstreamSpec {
            protocol,
            host: self.server.ip().to_string(),
            port: self.server.port(),
            server_name: self.name.clone(),
            uuid,
            password: self.password.clone(),
            ca_pem: self.ca.clone(),
            ech: self.ech.clone(),
            pins: self.pins.clone(),
            options,
            udp_relay_mode: if reliable {
                quic::TuicUdpRelayMode::Quic
            } else {
                quic::TuicUdpRelayMode::Native
            },
            tuning,
        }
    }
    async fn dial(&self, nodelay: bool) -> io::Result<Connection> {
        if let Some((_, parent, addr)) = &self.parent {
            return Box::pin(parent.tcp(&addr.ip().to_string(), addr.port())).await;
        }
        let s = if self.server.is_ipv4() {
            TcpSocket::new_v4()?
        } else {
            TcpSocket::new_v6()?
        };
        (self.uplink.tcp)(&s, self.uplink.index, self.server.is_ipv6())?;
        let stream = timeout(Duration::from_secs(10), s.connect(self.server)).await??;
        if nodelay {
            stream.set_nodelay(true)?;
        }
        Ok(Box::new(stream))
    }
    async fn tls(&self, nodelay: bool) -> io::Result<Connection> {
        crate::ensure_crypto_provider();
        let mut roots = rustls::RootCertStore::empty();
        if let Some(pem) = &self.ca {
            for cert in CertificateDer::pem_slice_iter(pem.as_bytes()) {
                roots
                    .add(cert.map_err(io::Error::other)?)
                    .map_err(io::Error::other)?;
            }
        } else {
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned())
        }
        let cfg = if let Some(ech) = &self.ech {
            rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_ech(ech.mode())
            .map_err(io::Error::other)?
        } else {
            bifrost_tls::client_config_builder()
        }
        .with_root_certificates(roots)
        .with_no_client_auth();
        let name = ServerName::try_from(self.name.clone()).map_err(io::Error::other)?;
        let tls = tokio_rustls::TlsConnector::from(Arc::new(cfg));
        let stream = timeout(
            Duration::from_secs(10),
            tls.connect(name, self.dial(nodelay).await?),
        )
        .await??;
        verify_key(&self.pins, stream.get_ref().1.peer_certificates())?;
        if let Some(url) = &self.websocket {
            return timeout(
                Duration::from_secs(10),
                security::websocket(Box::new(stream), url),
            )
            .await?;
        }
        Ok(Box::new(stream))
    }
    pub async fn ready(&self) -> io::Result<()> {
        match &self.transport {
            Transport::Trojan => self.tls(false).await.map(drop),
            Transport::Shadowsocks { method } => {
                ss::config(self.server, method, &self.password)?;
                self.dial(false).await.map(drop)
            }
            _ => self
                .scoped(quic::authenticate(&self.quic()))
                .await
                .map_err(io::Error::other),
        }
    }
    /// On Hysteria 2 and TUIC send the already buffered routing prefix with CONNECT.
    /// Other transports leave it for the metered relay. Errors are terminal.
    pub async fn tcp_with_prefix(
        &self,
        host: &str,
        port: u16,
        prefix: &mut &[u8],
    ) -> io::Result<Connection> {
        if prefix.is_empty()
            || !matches!(
                self.transport,
                Transport::Hysteria2 | Transport::Tuic { .. }
            )
        {
            return self.tcp(host, port).await;
        }
        let stream = self
            .scoped(quic::open_tcp_with_prefix(
                &self.quic(),
                host,
                port,
                None,
                prefix,
            ))
            .await
            .map_err(io::Error::other)?;
        *prefix = &[];
        Ok(Box::new(stream))
    }
    /// Hysteria 2 fast-open TCP connect: writes CONNECT (+ optional prefix) and returns
    /// immediately while validating `TCPResponse` lazily on the first read.
    pub async fn tcp_fast_open(
        &self,
        host: &str,
        port: u16,
        prefix: &mut &[u8],
    ) -> io::Result<Connection> {
        if !matches!(self.transport, Transport::Hysteria2) {
            return self.tcp_with_prefix(host, port, prefix).await;
        }
        let stream = self
            .scoped(quic::open_tcp_fast_open(
                &self.quic(),
                host,
                port,
                None,
                prefix,
            ))
            .await
            .map_err(io::Error::other)?;
        *prefix = &[];
        Ok(Box::new(stream))
    }
    pub async fn tcp(&self, host: &str, port: u16) -> io::Result<Connection> {
        match &self.transport {
            Transport::Trojan => {
                if let Some(mux) = &self.mux {
                    return mux
                        .open(self.tls(true), &self.password, host, port, false)
                        .await;
                }
                let mut s = self.tls(true).await?;
                trojan::handshake(&mut s, &self.password, host, port, false).await?;
                Ok(s)
            }
            Transport::Shadowsocks { method } => {
                // Wait before opening the socket. Never replay an encrypted
                // request after an error. Dropping the stream frees the slot.
                let slot = timeout(
                    Duration::from_secs(10),
                    self.ss_sessions.clone().acquire_owned(),
                )
                .await?
                .map_err(io::Error::other)?;
                let mut stream = ss::client_over(
                    self.ss_stream().await?,
                    self.server,
                    method,
                    &self.password,
                    host,
                    port,
                )
                .await?;
                stream.session = Some(slot);
                Ok(Box::new(stream))
            }
            _ => Ok(Box::new(
                self.scoped(quic::open_tcp(&self.quic(), host, port, None))
                    .await
                    .map_err(io::Error::other)?,
            )),
        }
    }
    async fn associate(&self, ip: &str, port: u16, flow: UdpFlow) -> io::Result<()> {
        match &self.transport {
            Transport::Trojan => {
                if let Some(mux) = &self.mux {
                    let socket = mux
                        .open(self.tls(true), &self.password, ip, port, true)
                        .await?;
                    return multiplex::associate(socket, ip, port, flow).await;
                }
                // Trojan writes the datagram header and payload separately. Don't
                // hold the payload until the peer sends a delayed TCP ACK.
                let stream = self.tls(true).await?;
                trojan::associate(stream, &self.password, ip, port, flow).await
            }
            Transport::Shadowsocks { method } => {
                ss::associate(
                    &self.server.to_string(),
                    method,
                    &self.password,
                    ip,
                    port,
                    flow,
                )
                .await
            }
            _ => quic::associate_udp(&self.quic(), ip, port, flow, None)
                .await
                .map_err(io::Error::other),
        }
    }
    pub async fn udp(
        &self,
        dst: SocketAddr,
        rx: mpsc::Receiver<Vec<u8>>,
        tx: mpsc::Sender<Vec<u8>>,
    ) -> io::Result<()> {
        self.udp_target(dst, None, rx, tx).await
    }
    pub async fn udp_target(
        &self,
        dst: SocketAddr,
        domain: Option<&str>,
        rx: mpsc::Receiver<Vec<u8>>,
        tx: mpsc::Sender<Vec<u8>>,
    ) -> io::Result<()> {
        let (reply, mut responses) = mpsc::channel(32);
        let flow = UdpFlow {
            rx,
            downstream: Downstream::Encrypted(reply, None),
        };
        let ip = domain
            .map(str::to_owned)
            .unwrap_or_else(|| dst.ip().to_string());
        let run = self.scoped(self.associate(&ip, dst.port(), flow));
        tokio::pin!(run);
        loop {
            tokio::select! {
                result=&mut run=>return result,
                item=responses.recv()=>match item {
                    Some((shadowsocks::relay::socks5::Address::SocketAddress(addr),data)) if addr==dst||domain.is_some()&&addr.port()==dst.port()=>{
                        if tx.send(data).await.is_err(){return Ok(())}
                    }
                    Some((shadowsocks::relay::socks5::Address::DomainNameAddress(name,port),data)) if Some(name.as_str())==domain && port==dst.port()=>{
                        if tx.send(data).await.is_err(){return Ok(())}
                    }
                    None=>return Ok(()),
                    _=>continue,
                }
            }
        }
    }
}

pub use bifrost_policy::policy::profile_sync;
pub mod sync_packet;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn shadowsocks_waits_before_dial_and_releases_on_drop_or_failure() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = Client::new(
            listener.local_addr().unwrap(),
            String::new(),
            "fixture".into(),
            None,
            Transport::Shadowsocks {
                method: "aes-128-gcm".into(),
            },
            Uplink {
                index: 0,
                bind: |_, _| Ok(()),
                tcp: |_, _, _| Ok(()),
            },
        );
        let slots = client.ss_sessions.clone();
        let all = slots
            .clone()
            .acquire_many_owned(ss::CLIENT_TCP_SLOTS as u32)
            .await
            .unwrap();
        {
            let opening = client.tcp("192.0.2.1", 443);
            tokio::pin!(opening);
            assert!(futures_util::poll!(&mut opening).is_pending());
            let accept = listener.accept();
            tokio::pin!(accept);
            assert!(futures_util::poll!(&mut accept).is_pending());
            drop(all);
            let stream = opening.await.unwrap();
            let (_peer, _) = accept.await.unwrap();
            assert_eq!(slots.available_permits(), ss::CLIENT_TCP_SLOTS - 1);
            drop(stream);
        }
        assert_eq!(slots.available_permits(), ss::CLIENT_TCP_SLOTS);
        client.uplink.tcp = |_, _, _| Err(io::ErrorKind::PermissionDenied.into());
        assert!(client.tcp("192.0.2.1", 443).await.is_err());
        assert_eq!(slots.available_permits(), ss::CLIENT_TCP_SLOTS);
    }

    #[test]
    fn tuic_controller_reaches_quinn_settings() {
        for congestion in [
            None,
            Some(CongestionControl::Cubic),
            Some(CongestionControl::NewReno),
            Some(CongestionControl::Bbr),
        ] {
            let t = Transport::Tuic {
                uuid: Uuid::nil(),
                reliable: false,
                congestion,
            };
            let client = Client::new(
                "127.0.0.1:1234".parse().unwrap(),
                "test".into(),
                "test".into(),
                None,
                t,
                Uplink {
                    index: 1,
                    bind: |_, _| Ok(()),
                    tcp: |_, _, _| Ok(()),
                },
            );
            assert_eq!(
                client.quic().tuning.congestion_control,
                congestion
                    .unwrap_or_else(|| bifrost_storage::QuicTuning::default().congestion_control)
            );
        }
    }

    #[tokio::test]
    async fn configured_clients_reach_their_transport_adapters() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = listener.local_addr().unwrap();
        let client = |transport| {
            Client::new(
                server,
                "localhost".into(),
                "example".into(),
                None,
                transport,
                Uplink {
                    index: 0,
                    bind: |_, _| Ok(()),
                    tcp: |_, _, _| Ok(()),
                },
            )
        };
        let early = client(Transport::Tuic {
            uuid: Uuid::nil(),
            reliable: true,
            congestion: None,
        })
        .with_quic_options(None, true);
        assert!(matches!(early.quic().options, quic::Options::TuicEarly(_)));
        let hy = client(Transport::Hysteria2).with_quic_options(
            HysteriaOptions::new(
                Some("secret".into()),
                vec![server.port()],
                Duration::from_secs(30),
            ),
            false,
        );
        let defaults = bifrost_storage::QuicTuning::default();
        assert_eq!(
            early.quic().tuning.stream_receive_window_bytes,
            defaults.stream_receive_window_bytes
        );
        let tuning = hy.quic().tuning;
        // A larger stream window can exceed Quinn's gap limit under burst loss.
        assert_eq!(tuning.stream_receive_window_bytes, 4 * 1024 * 1024);
        assert_eq!(tuning.receive_window_bytes, defaults.receive_window_bytes);
        tuning.validate().unwrap();
        let options = hy.quic().options;
        assert!(matches!(options, quic::Options::Hysteria(_)));
        // Non-obfs Hysteria2 port hopping promotes server_ports into QuicTuning.port_hopping.
        let hop_hy = client(Transport::Hysteria2).with_quic_options(
            HysteriaOptions::new(None, vec![20000, 20001, 20002], Duration::from_secs(20)),
            false,
        );
        let hop_spec = hop_hy.quic();
        assert!(matches!(hop_spec.options, quic::Options::Plain));
        assert_eq!(hop_spec.tuning.port_hopping.as_deref(), Some("20000-20002"));
        assert_eq!(hop_spec.tuning.hop_interval_secs, 20);
        let tmp_cm = tempfile::tempdir().unwrap();
        let cm = Arc::new(bifrost_storage::ConfigManager::new(tmp_cm.path().into()).unwrap());
        register_config_manager(&cm);
        drop(cm);
        let endpoint = crate::proxy::encrypted::tunnels::quic::socket::bind_upstream(
            "127.0.0.1:0".parse().unwrap(),
            &Default::default(),
            server,
            &options,
        )
        .unwrap();
        assert_ne!(endpoint.local_addr().unwrap().port(), 0);
        for obfs in [None, Some("localhost".into())] {
            let enabled = obfs.is_some();
            let ss = client(Transport::Shadowsocks {
                method: "aes-256-gcm".into(),
            })
            .with_stream_options(false, obfs);
            let mut stream = ss.ss_stream().await.unwrap();
            let mut peer = listener.accept().await.unwrap().0;
            stream.write_all(b"data").await.unwrap();
            let mut word = [0; 4];
            peer.read_exact(&mut word).await.unwrap();
            assert_eq!(&word, if enabled { b"GET " } else { b"data" });
        }
    }
}
