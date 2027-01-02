//! Shadowsocks transport. The protocol library owns framing, key derivation and AEAD.
use std::{
    collections::{HashMap, HashSet},
    io,
    net::SocketAddr,
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, LazyLock,
    },
    task::{Context as TaskContext, Poll},
    time::Duration,
};

use bytes::{BufMut, BytesMut};
use rand::RngExt;
use shadowsocks::{
    config::{method_support_eih, ReplayAttackPolicy, ServerType, ServerUser, ServerUserManager},
    context::{Context, SharedContext},
    relay::{
        socks5::Address,
        tcprelay::{
            crypto_io::{CryptoRead, CryptoStream, CryptoWrite, StreamType},
            proxy_stream::ProxyServerStream,
            utils::copy_encrypted_bidirectional,
        },
        udprelay::{
            crypto_io::{
                decrypt_client_payload, decrypt_server_payload, encrypt_client_payload,
                encrypt_server_payload,
            },
            options::UdpSocketControlData,
            MAXIMUM_UDP_PAYLOAD_SIZE,
        },
    },
    ServerAddr, ServerConfig,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{lookup_host, TcpListener, TcpStream, UdpSocket},
    sync::mpsc,
    task::JoinSet,
    time::{sleep, timeout},
};

use super::{
    routing::{self, DatagramRouter},
    tunnels::wireguard::{bridge::BridgeContext, private_network::NetworkSlot},
};

// The encrypted writer retains an unfinished frame after Poll::Pending.
// Hyper can append more bytes before retrying. Accept exactly the original
// slice into a bounded buffer on backpressure, and finish it before accepting
// a new frame. The common ready case never allocates or copies.
struct FramedIo<T> {
    io: T,
    pending: Vec<u8>,
    offset: usize,
}
impl<T: AsyncWrite + Unpin> FramedIo<T> {
    fn new(io: T) -> Self {
        Self {
            io,
            pending: Vec::new(),
            offset: 0,
        }
    }
    fn drain(&mut self, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        while self.offset < self.pending.len() {
            let n = std::task::ready!(
                Pin::new(&mut self.io).poll_write(cx, &self.pending[self.offset..])
            )?;
            if n == 0 {
                return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
            }
            self.offset += n;
        }
        self.pending.clear();
        self.offset = 0;
        Poll::Ready(Ok(()))
    }
}
impl<T: AsyncRead + Unpin> AsyncRead for FramedIo<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}
impl<T: AsyncWrite + Unpin> AsyncWrite for FramedIo<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        std::task::ready!(self.drain(cx))?;
        let chunk = &buf[..buf.len().min(0x3fff)];
        match Pin::new(&mut self.io).poll_write(cx, chunk) {
            Poll::Ready(result) => Poll::Ready(result),
            Poll::Pending => {
                self.pending.extend_from_slice(chunk);
                Poll::Ready(Ok(chunk.len()))
            }
        }
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        std::task::ready!(self.drain(cx))?;
        Pin::new(&mut self.io).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        std::task::ready!(self.drain(cx))?;
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}
use super::target;
use crate::server::RulesResolver;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_SESSIONS: usize = 512;
const MAX_UDP_FLOWS: usize = 256;
// The listener stops accepting when its shared task budget is exhausted.
// Reserve the full UDP allowance before dialing from a native client.
pub(crate) const CLIENT_TCP_SLOTS: usize = MAX_SESSIONS - MAX_UDP_FLOWS;
const UDP_IDLE: Duration = Duration::from_secs(60);

fn context(role: ServerType) -> SharedContext {
    let mut context = Context::new(role);
    context.set_replay_attack_policy(ReplayAttackPolicy::Reject);
    Arc::new(context)
}

static CLIENT: LazyLock<SharedContext> = LazyLock::new(|| context(ServerType::Local));

pub(crate) fn config(
    addr: impl Into<ServerAddr>,
    method: &str,
    password: &str,
) -> io::Result<ServerConfig> {
    if password.is_empty()
        || !matches!(
            method,
            "aes-128-gcm"
                | "aes-256-gcm"
                | "chacha20-ietf-poly1305"
                | "xchacha20-ietf-poly1305"
                | "2022-blake3-aes-128-gcm"
                | "2022-blake3-aes-256-gcm"
                | "2022-blake3-chacha20-poly1305"
        )
    {
        return Err(io::Error::other(
            "Missing password or unsupported Shadowsocks cipher",
        ));
    }
    let cipher = method
        .parse()
        .map_err(|_| io::Error::other("Unsupported Shadowsocks cipher"))?;
    let cfg = ServerConfig::new(addr, password, cipher)
        .map_err(|_| io::Error::other("Invalid Shadowsocks key"))?;
    // Only one server identity and a distinct user key are supported.
    if !cfg.identity_keys().is_empty()
        && !matches!(cfg.identity_keys(), [identity] if identity.as_ref() != cfg.key())
    {
        return Err(io::Error::other("Invalid Shadowsocks identity keys"));
    }
    Ok(cfg)
}

#[derive(Debug)]
pub(crate) struct ClientStream<T = TcpStream> {
    pub(crate) session: Option<tokio::sync::OwnedSemaphorePermit>,
    inner: CryptoStream<T>,
    check_request_salt: bool,
    write_limit: usize,
}

impl ClientStream {
    pub(crate) fn get_ref(&self) -> &TcpStream {
        self.inner.get_ref()
    }
}

impl<T: AsyncRead + AsyncWrite + Unpin> AsyncRead for ClientStream<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        std::task::ready!(Pin::new(&mut self.inner).poll_read_decrypted(cx, &CLIENT, buf))?;
        // Bind the first 2022 response to this request before exposing its payload.
        if self.check_request_salt && buf.filled().len() > before {
            if self.inner.received_request_nonce() != Some(self.inner.sent_nonce()) {
                buf.set_filled(before);
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Shadowsocks response salt does not match the request",
                )));
            }
            self.check_request_salt = false;
        }
        Poll::Ready(Ok(()))
    }
}

impl<T: AsyncRead + AsyncWrite + Unpin> AsyncWrite for ClientStream<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        // The cipher remembers a pending frame. A caller such as Hyper may
        // append more data before retrying, but only that frame was encrypted.
        self.write_limit = self.write_limit.min(buf.len());
        let frame = &buf[..self.write_limit];
        let written = std::task::ready!(Pin::new(&mut self.inner).poll_write_encrypted(cx, frame))?;
        self.write_limit = usize::MAX;
        Poll::Ready(Ok(written))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        self.inner.poll_flush(cx).map_err(Into::into)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        self.inner.poll_shutdown(cx).map_err(Into::into)
    }
}

pub(crate) async fn client(
    stream: TcpStream,
    method: &str,
    password: &str,
    host: &str,
    port: u16,
) -> io::Result<ClientStream> {
    let server = stream.peer_addr()?;
    client_over(stream, server, method, password, host, port).await
}
pub(crate) async fn client_over<T: AsyncRead + AsyncWrite + Unpin>(
    stream: T,
    server: SocketAddr,
    method: &str,
    password: &str,
    host: &str,
    port: u16,
) -> io::Result<ClientStream<T>> {
    let config = config(server, method, password)?;
    let addr = target(host, port)?;
    let is_2022 = config.method().is_aead_2022();
    let mut request = BytesMut::with_capacity(addr.serialized_len() + 2);
    addr.write_to_buf(&mut request);
    if is_2022 {
        // A header-only 2022 request requires nonempty padding. The library's
        // empty first write can select zero, which peers must reject.
        let mut rng = rand::rng();
        let padding = rng.random_range(1..=900u16);
        request.put_u16(padding);
        let start = request.len();
        request.resize(start + usize::from(padding), 0);
        rng.fill(&mut request[start..]);
    }
    let mut proxy = ClientStream {
        session: None,
        inner: CryptoStream::from_stream_with_identity(
            &CLIENT,
            stream,
            StreamType::Client,
            config.method(),
            config.key(),
            config.identity_keys(),
            None,
        ),
        check_request_salt: is_2022,
        write_limit: usize::MAX,
    };
    timeout(CONNECT_TIMEOUT, proxy.write_all(&request)).await??;
    Ok(proxy)
}

async fn connected_udp(endpoint: impl tokio::net::ToSocketAddrs) -> io::Result<UdpSocket> {
    let address = timeout(CONNECT_TIMEOUT, lookup_host(endpoint))
        .await??
        .next()
        .ok_or_else(|| io::Error::other("No UDP target address"))?;
    let socket = UdpSocket::bind(if address.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    })
    .await?;
    let socket = if let Ok(uplink) = crate::vpn_egress::UPLINK.try_with(|u| *u) {
        let raw = socket.into_std()?;
        (uplink.bind)(&raw, uplink.index)?;
        UdpSocket::from_std(raw)?
    } else {
        socket
    };
    socket.connect(address).await?;
    Ok(socket)
}

pub(crate) async fn associate(
    server: &str,
    method: &str,
    password: &str,
    host: &str,
    port: u16,
    mut flow: super::UdpFlow,
) -> io::Result<()> {
    let endpoint = server
        .parse::<ServerAddr>()
        .map_err(|_| io::Error::other("Invalid Shadowsocks server"))?;
    let cfg = config(endpoint, method, password)?;
    let dest = target(host, port)?;
    let pipe = crate::vpn_egress::circuit::Pipe::current();
    let socket = if pipe.is_none() {
        Some(connected_udp(server).await?)
    } else {
        None
    };
    let mut control = UdpSocketControlData::default();
    control.client_session_id = rand::random();
    if !cfg.identity_keys().is_empty() {
        control.user = Some(Arc::new(ServerUser::new("", cfg.key().to_vec())));
    }
    let mut buf = vec![0; MAXIMUM_UDP_PAYLOAD_SIZE];
    let mut packet = BytesMut::new();
    loop {
        tokio::select! {
            input = flow.rx.recv() => {
                let Some(payload) = input else { return Ok(()) };
                packet.clear();
                encrypt_client_payload(&CLIENT, cfg.method(), cfg.key(), &dest, &control, cfg.identity_keys(), &payload, &mut packet);
                if let Some(pipe)=&pipe {pipe.send(&packet).await?}else{socket.as_ref().unwrap().send(&packet).await?;}
                flow.sent(payload.len());
                control.packet_id += 1;
            }
            n = async {match &pipe {Some(p)=>p.receive(&mut buf).await,None=>socket.as_ref().unwrap().recv(&mut buf).await}} => {
                let Some((len, src, _)) = decode(&CLIENT, &cfg, &mut buf[..n?], Some(&control)) else {
                    continue;
                };
                flow.reply(&src, &dest, &buf[..len]).await?;
            }
            _ = sleep(UDP_IDLE) => return Ok(()),
        }
    }
}

// The protocol library verifies AEAD and 2022 timestamps. Record only
// authenticated salts or (user, sender session ID, packet ID) tuples.
fn decode(
    context: &Context,
    cfg: &ServerConfig,
    packet: &mut [u8],
    expected_client: Option<&UdpSocketControlData>,
) -> Option<(usize, Address, UdpSocketControlData)> {
    let method = cfg.method();
    let mut nonce = packet.get(..method.salt_len())?.to_vec();
    let (n, dst, control) = if expected_client.is_some() {
        decrypt_server_payload(context, method, cfg.key(), packet).ok()?
    } else {
        decrypt_client_payload(context, method, cfg.key(), packet, cfg.user_manager()).ok()?
    };
    if cfg.user_manager().is_some() && control.as_ref()?.user.is_none() {
        return None;
    }
    if let Some(ctrl) = &control {
        let sender = if let Some(client) = expected_client {
            if ctrl.client_session_id != client.client_session_id {
                return None;
            }
            ctrl.server_session_id
        } else {
            ctrl.client_session_id
        };
        // Keep UDP packet IDs separate from TCP salts in the shared replay cache.
        nonce.clear();
        nonce.push(b'U');
        if let Some(user) = &expected_client.unwrap_or(ctrl).user {
            nonce.extend_from_slice(user.identity_hash());
        }
        nonce.extend_from_slice(&sender.to_be_bytes());
        nonce.extend_from_slice(&ctrl.packet_id.to_be_bytes());
    }
    context.check_nonce_replay(method, &nonce).ok()?;
    Some((n, dst, control.unwrap_or_default()))
}

pub(crate) struct Listener {
    inspection: Option<Arc<super::inspect::Inspector>>,
    policies: Arc<bifrost_policy::policy::Center>,
    private_network: NetworkSlot,
    tcp: TcpListener,
    udp: UdpSocket,
    context: SharedContext,
    config: ServerConfig,
    rules: Arc<dyn RulesResolver>,
    dns: Arc<crate::dns::DnsResolver>,
}

// TCP and UDP allocate ephemeral ports independently. Keep the TCP
// reservation until both sockets are bound. Never move a configured port.
async fn pair_udp(addr: SocketAddr, mut tcp: TcpListener) -> io::Result<(TcpListener, UdpSocket)> {
    let mut retries = if addr.port() == 0 { 15 } else { 0 };
    loop {
        match UdpSocket::bind(tcp.local_addr()?).await {
            Ok(udp) => return Ok((tcp, udp)),
            Err(e) if e.kind() == io::ErrorKind::AddrInUse && retries > 0 => {
                retries -= 1;
                tcp = TcpListener::bind(addr).await?;
            }
            Err(e) => return Err(e),
        }
    }
}

pub(crate) async fn bind(
    addr: SocketAddr,
    method: &str,
    password: &str,
    users: &[(String, String)],
) -> io::Result<Listener> {
    let mut config = config(addr, method, password)?;
    if !config.identity_keys().is_empty() {
        return Err(io::Error::other("Expected a single Shadowsocks server key"));
    }
    if !users.is_empty() {
        if !method_support_eih(config.method()) {
            return Err(io::Error::other(
                "Shadowsocks users require an AEAD 2022 AES cipher",
            ));
        }
        let mut manager = ServerUserManager::new();
        let mut names = HashSet::new();
        for (name, secret) in users {
            let user = ServerUser::with_encoded_key(name, secret)
                .map_err(|_| io::Error::other("Invalid Shadowsocks user key"))?;
            if name.trim().is_empty()
                || !names.insert(name.trim())
                || user.key().len() != config.key().len()
                || user.key() == config.key()
                || manager.get_user_by_hash(user.identity_hash()).is_some()
            {
                return Err(io::Error::other(
                    "Invalid or duplicate Shadowsocks user or key",
                ));
            }
            manager.add_user(user);
        }
        config.set_user_manager(manager);
    }
    let tcp = TcpListener::bind(addr).await?;
    let (tcp, udp) = pair_udp(addr, tcp).await?;
    Ok(Listener {
        inspection: None,
        policies: Default::default(),
        private_network: NetworkSlot::default(),
        tcp,
        udp,
        context: context(ServerType::Server),
        rules: Arc::new(crate::server::NoOpRulesResolver),
        dns: Arc::new(crate::dns::DnsResolver::new(false)),
        config,
    })
}

// SS2022 clients track server sessions across destinations. All workers for
// one authenticated client session must share both the ID and nonce sequence.
struct UdpReplies {
    session_id: u64,
    next_packet: AtomicU64,
}

impl Default for UdpReplies {
    fn default() -> Self {
        Self {
            session_id: rand::random(),
            next_packet: AtomicU64::new(0),
        }
    }
}

struct Snapshot {
    config: ServerConfig,
    accounts: Vec<bifrost_policy::policy::devices::Account>,
}
impl Snapshot {
    fn account(&self, name: &str) -> io::Result<&bifrost_policy::policy::devices::Account> {
        self.accounts
            .iter()
            .find(|a| a.id == name)
            .ok_or(io::ErrorKind::PermissionDenied.into())
    }
}
impl Listener {
    pub(crate) fn local_addr(&self) -> io::Result<std::net::SocketAddr> {
        self.tcp.local_addr()
    }
    pub(crate) fn port(&self) -> io::Result<u16> {
        Ok(self.local_addr()?.port())
    }

    pub(crate) fn with_rules(
        mut self,
        rules: Arc<dyn RulesResolver>,
        dns: Arc<crate::dns::DnsResolver>,
        policies: Arc<bifrost_policy::policy::Center>,
        inspection: Option<Arc<super::inspect::Inspector>>,
        private_network: NetworkSlot,
    ) -> Self {
        self.inspection = inspection;
        self.private_network = private_network;
        self.policies = policies;
        self.dns = dns;
        self.rules = rules;
        self
    }

    fn attach(&self) -> io::Result<()> {
        use base64::{engine::general_purpose::STANDARD, Engine};
        use bifrost_policy::policy::devices::Endpoint;
        let (ep, users) = if let Some(m) = self.config.user_manager() {
            (
                Endpoint::Shadowsocks {
                    method: self.config.method().to_string(),
                    identity: STANDARD.encode(self.config.key()),
                },
                m.users_iter()
                    .map(|u| (u.name().into(), STANDARD.encode(u.key())))
                    .collect(),
            )
        } else {
            (Endpoint::ReadOnly, vec![(String::new(), String::new())])
        };
        self.policies.devices.attach("ss", self.port()?, ep, users);
        Ok(())
    }

    fn snapshot(&self) -> io::Result<Arc<Snapshot>> {
        let mut config = self.config.clone();
        let accounts = self.policies.devices.accounts("ss");
        if config.user_manager().is_some() {
            let mut manager = ServerUserManager::new();
            for a in &accounts {
                manager.add_user(
                    ServerUser::with_encoded_key(&a.id, &a.secret)
                        .map_err(|_| io::ErrorKind::InvalidData)?,
                );
            }
            config.set_user_manager(manager);
        }
        Ok(Arc::new(Snapshot { config, accounts }))
    }

    pub(crate) async fn serve(mut self) -> io::Result<()> {
        self.rules = routing::listener_rules(self.rules, "shadowsocks://", &self.tcp)?;
        self.attach()?;
        let mut changes = self.policies.devices.subscribe();
        let mut active = self.snapshot()?;
        let server = Arc::new(self);
        let mut tasks = JoinSet::new();
        let mut flows = HashMap::<_, mpsc::Sender<Vec<u8>>>::new();
        let mut backoff = super::accept::Backoff::default();
        let mut replies = HashMap::<_, Arc<UdpReplies>>::new();
        let mut packet = vec![0; MAXIMUM_UDP_PAYLOAD_SIZE];
        loop {
            tokio::select! {
                Ok(())=changes.changed()=>{active=server.snapshot()?;},
                accepted = backoff.accept(|| server.tcp.accept()), if tasks.len() < MAX_SESSIONS => {
                    let (stream, _) = accepted?;
                    let _ = stream.set_nodelay(true);
                    tasks.spawn(server.clone().relay_tcp(stream,active.clone()));
                }
                received = server.udp.recv_from(&mut packet) => {
                    let (len, peer) = received?;
                    let Some((n, dst, control)) = decode(&server.context, &active.config, &mut packet[..len], None) else {
                        continue;
                    };
                    let user = control.user.as_deref().map(ServerUser::clone_identity_hash);
                    let session = (user, control.client_session_id);
                    let key = (peer, session.clone(), dst.clone());
                    if let Some(tx) = flows.get(&key).filter(|tx| !tx.is_closed()) {
                        let _ = tx.try_send(packet[..n].to_vec());
                        continue;
                    }
                    flows.retain(|_, tx| !tx.is_closed());
                    if flows.len() < MAX_UDP_FLOWS && tasks.len() < MAX_SESSIONS {
                        let (tx, rx) = mpsc::channel(8);
                        let _ = tx.try_send(packet[..n].to_vec());
                        flows.insert(key, tx);
                        // Only live destination workers retain the sequence after UDP_IDLE.
                        replies.retain(|_, state| Arc::strong_count(state) > 1);
                        let state = replies.entry(session).or_default().clone();
                        let Some(account)=active.account(control.user.as_deref().map_or("",ServerUser::name)).ok().cloned() else{continue};
                        // Capture the canonical identity only from the authenticated
                        // AEAD account generation for this new UDP association.
                        let private_network = server.private_network.current();
                        let bridge = BridgeContext::capture(private_network.as_ref(), &server.policies, "ss", &account);
                        let worker=server.clone();
                        tasks.spawn(async move{super::device::run(&account,worker.relay_udp(peer,dst,control,state,rx,account.connect(peer),bridge)).await});
                    }
                }
                Some(result) = tasks.join_next(), if !tasks.is_empty() => {
                    match result {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => tracing::debug!(kind=?error.kind(), "Shadowsocks session closed"),
                        Err(error) => tracing::warn!("Shadowsocks relay task failed: {error}"),
                    }
                }
            }
        }
    }

    async fn relay_tcp(
        self: Arc<Self>,
        stream: TcpStream,
        active: Arc<Snapshot>,
    ) -> io::Result<()> {
        let client = stream.peer_addr()?;
        let mut inbound = ProxyServerStream::from_stream_with_user_manager(
            self.context.clone(),
            stream,
            self.config.method(),
            self.config.key(),
            active.config.clone_user_manager(),
        );
        let dst = timeout(CONNECT_TIMEOUT, inbound.handshake())
            .await?
            .map_err(|_| io::Error::other("Shadowsocks handshake rejected"))?;
        let name = if let Some(manager) = active.config.user_manager() {
            use subtle::ConstantTimeEq;
            let key = inbound.user_key().ok_or(io::ErrorKind::PermissionDenied)?;
            manager
                .users_iter()
                .find(|u| bool::from(u.key().ct_eq(key)))
                .ok_or(io::ErrorKind::PermissionDenied)?
                .name()
        } else {
            ""
        };
        let account = active.account(name)?;
        // The user key came from the successfully authenticated SS handshake.
        // Never infer a canonical private identity from the destination or name.
        let bridge = BridgeContext::capture(
            self.private_network.current().as_ref(),
            &self.policies,
            "ss",
            account,
        );
        super::device::run(account, async {
            let mut inbound = super::device::Meter(inbound, account.connect(client));
            if super::device::feed(&dst) {
                return timeout(
                    CONNECT_TIMEOUT,
                    bifrost_policy::policy::TuicRuleFeed::for_protocol(
                        self.policies.clone(),
                        "ss",
                        name,
                    )
                    .authenticated(account)
                    .serve(FramedIo::new(inbound)),
                )
                .await?;
            }
            let rules = routing::scoped(self.rules.clone(), self.policies.clone(), "ss", name);
            let peer = super::inspect::peer(&self.inspection, &rules, "ss", name, client);
            if rules.private_network_reserved() && routing::is_private_overlay_host(&dst.host()) {
                let bridge = bridge.as_ref().ok_or(io::ErrorKind::PermissionDenied)?;
                let outbound = bridge.connect_tcp(&dst).await.map_err(|_| io::ErrorKind::PermissionDenied)?;
                let permit = outbound.permit_token();
                let mut inbound = super::private_reply_io::GuardedIo::new(inbound, permit.clone());
                let mut outbound = super::meter::Stream::new(outbound, peer.as_ref(), &dst.host(), dst.port());
                let (sent, received) = tokio::select! { biased;
                    _ = permit.revoked() => return Err(io::ErrorKind::PermissionDenied.into()),
                    result = copy_encrypted_bidirectional(self.config.method(), &mut inbound, &mut outbound) => result?,
                };
                tracing::debug!(protocol = "shadowsocks", uploaded = sent, downloaded = received, "private encrypted relay finished");
                return Ok(());
            }
            let (mut outbound, prefix) = match routing::connect(
                &mut inbound,
                rules.as_ref(),
                &self.dns,
                dst,
                "shadowsocks",
                peer.as_ref(),
            )
            .await?
            {
                routing::Next::Relay(up, n) => (up, n),
                routing::Next::Inspect(http) => return http.tcp(FramedIo::new(inbound)).await,
            };
            // The cipher buffers a frame across pending writes. Use the Shadowsocks
            // copier so that a retry cannot include extra bytes from a later read.
            // Size both directions to one protocol payload rather than splitting
            // each full frame into multiple 8 KiB writes.
            let (sent, received) =
                copy_encrypted_bidirectional(self.config.method(), &mut inbound, &mut outbound)
                    .await?;
            tracing::debug!(
                protocol = "shadowsocks",
                uploaded = sent + prefix,
                downloaded = received,
                "encrypted relay finished"
            );
            Ok(())
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn relay_udp(
        self: Arc<Self>,
        peer: SocketAddr,
        dst: Address,
        mut control: UdpSocketControlData,
        replies: Arc<UdpReplies>,
        mut rx: mpsc::Receiver<Vec<u8>>,
        meter: bifrost_policy::policy::devices::Connection,
        bridge: Option<BridgeContext>,
    ) -> io::Result<()> {
        let mut direct: Option<(Address, UdpSocket, Option<bifrost_traffic::usage::Meter>)> = None;

        // EIH uses the server key for identity lookup only. The authenticated
        // user's key protects the response.
        let key = control
            .user
            .as_deref()
            .map_or(self.config.key(), ServerUser::key);
        let rules = routing::scoped(
            self.rules.clone(),
            self.policies.clone(),
            "ss",
            control.user.as_deref().map_or("", ServerUser::name),
        );
        let who = control.user.as_deref().map_or("", ServerUser::name);
        let inspect = super::inspect::peer(&self.inspection, &rules, "ss", who, peer);
        let mut private =
            if rules.private_network_reserved() && routing::is_private_overlay_host(&dst.host()) {
                let bridge = bridge.as_ref().ok_or(io::ErrorKind::PermissionDenied)?;
                let association = bridge
                    .open_udp(&dst)
                    .map_err(|_| io::ErrorKind::PermissionDenied)?;
                let usage = inspect.as_ref().map(|p| {
                    p.flow(
                        &dst.host(),
                        bifrost_traffic::usage::Transport::Udp(dst.port()),
                    )
                });
                Some((association, usage))
            } else {
                None
            };
        let mut router = DatagramRouter::new().with_peer(inspect);
        control.server_session_id = replies.session_id;
        let mut buf = vec![0; MAXIMUM_UDP_PAYLOAD_SIZE];
        let mut reply = BytesMut::new();
        loop {
            let (address, data) = tokio::select! {
                payload = rx.recv() => {
                    let Some(payload) = payload else { return Ok(()) };
                    meter.record(payload.len() as u64,0);
                    if let Some((association, usage)) = &private {
                        if !association.permitted() { return Err(io::ErrorKind::PermissionDenied.into()); }
                        let n = payload.len();
                        if association.send(payload) {
                            if let Some(m) = usage { m.add(n as u64, 0); }
                        }
                        continue;
                    }
                    // If reservation became active after this ordinary association
                    // was created, do not convert it or fall back to OS sockets.
                    if rules.private_network_reserved() && routing::is_private_overlay_host(&dst.host()) {
                        return Err(io::ErrorKind::PermissionDenied.into());
                    }
                    let Some((target, held)) = router.direct(rules.as_ref(), &self.dns, peer, dst.clone(), &payload).await? else { continue; };
                    if direct.as_ref().is_none_or(|(previous, ..)| *previous != target) {
                        let socket = connected_udp((target.host(), target.port())).await?;
                        direct = Some((target, socket,router.direct_meter()));
                    }
                    if let Some((_, socket,meter)) = &direct {
                        for packet in held.iter().chain(std::iter::once(&payload)) {
                            let n=socket.send(packet).await?;
                            if let Some(m)=meter {m.add(n as u64,0);}
                        }
                    }
                    continue;
                }
                Some(packet) = router.replies.recv() => packet,
                packet = async {
                    match private.as_mut() {
                        Some((association, usage)) => {
                            let data = association.recv().await.ok_or(io::ErrorKind::PermissionDenied)?;
                            if let Some(m) = usage { m.add(0, data.len() as u64); }
                            Ok::<_, io::Error>((dst.clone(), data))
                        }
                        None => std::future::pending().await,
                    }
                } => packet?,
                packet = async {
                    match &direct {
                        Some((_, socket,meter)) => {
                            let n = socket.recv(&mut buf).await?;
                            if let Some(m)=meter{m.add(0,n as u64);}
                            Ok::<_, io::Error>((Address::SocketAddress(routing::reply_source(&dst, socket.peer_addr()?)), buf[..n].to_vec()))
                        }
                        None => std::future::pending().await,
                    }
                } => packet?,
                _ = sleep(UDP_IDLE) => return Ok(()),
            };
            // The association permit includes the destination generation. A
            // revoked payload must not leave this encrypted ingress boundary.
            let private_permit = private
                .as_ref()
                .map(|(association, _)| association.permit_token());
            if private_permit
                .as_ref()
                .is_some_and(|permit| !permit.permitted())
            {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            reply.clear();
            control.packet_id = replies.next_packet.fetch_add(1, Ordering::Relaxed);
            encrypt_server_payload(
                &self.context,
                self.config.method(),
                key,
                &address,
                &control,
                &data,
                &mut reply,
            );
            if let Some(permit) = private_permit {
                match permit.with_delivery(|| self.udp.try_send_to(&reply, peer)) {
                    None => return Err(io::ErrorKind::PermissionDenied.into()),
                    Some(Ok(_)) => {}
                    Some(Err(err)) if err.kind() == io::ErrorKind::WouldBlock => continue,
                    Some(Err(err)) => return Err(err),
                }
            } else {
                // Reservation can be latched by a WireGuard listener between
                // adjacent datagrams; reject a stale ordinary private path.
                if rules.private_network_reserved()
                    && (routing::is_private_overlay_host(&dst.host())
                        || routing::is_private_overlay_host(&address.host()))
                {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                self.udp.send_to(&reply, peer).await?;
            }
            meter.record(0, data.len() as u64);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use shadowsocks::{ProxyClientStream, ProxySocket};
    use tokio::io::AsyncReadExt;

    const KEY_128: &str = "AAECAwQFBgcICQoLDA0ODw==";
    const KEY_256: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
    const LOCAL: &str = "127.0.0.1:0";

    #[tokio::test]
    async fn ephemeral_pair_retries_udp_collision_but_fixed_port_fails() -> io::Result<()> {
        let ephemeral: SocketAddr = LOCAL.parse().unwrap();
        let (tcp, occupied) = pair_udp(ephemeral, TcpListener::bind(ephemeral).await?).await?;
        let first = occupied.local_addr()?;
        assert_eq!(tcp.local_addr()?, first);
        let (new_tcp, new_udp) = pair_udp(ephemeral, tcp).await?;
        assert_ne!(new_tcp.local_addr()?, first);
        assert_eq!(new_tcp.local_addr()?, new_udp.local_addr()?);
        let retry = TcpListener::bind(first).await?;
        let error = pair_udp(first, retry).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AddrInUse);
        // No TCP listener may survive the failed pair.
        let _released = TcpListener::bind(first).await?;
        Ok(())
    }

    #[tokio::test]
    async fn unbound_private_tcp_and_udp_are_denied_before_ordinary_routing() -> io::Result<()> {
        let policies = Arc::new(bifrost_policy::policy::Center::default());
        policies.devices.attach(
            "wireguard",
            12345,
            bifrost_policy::policy::devices::Endpoint::Wireguard {
                public_key: "fixture".into(),
                reserved: vec![],
                private_network: true,
            },
            vec![],
        );
        let server = Arc::new(
            bind(LOCAL.parse().unwrap(), "aes-128-gcm", "test", &[])
                .await?
                .with_rules(
                    Arc::new(crate::server::NoOpRulesResolver),
                    Arc::new(crate::dns::DnsResolver::new(false)),
                    policies,
                    None,
                    NetworkSlot::default(),
                ),
        );
        server.attach()?;
        let snapshot = server.snapshot()?;
        // Even a successfully authenticated legacy single-key Shadowsocks
        // client has no managed private identity. Literal and private names
        // must produce generic rejection rather than an ordinary dial.
        for host in ["10.77.0.2", "private-peer.bifrost.internal"] {
            let outbound = TcpStream::connect(server.tcp.local_addr()?).await?;
            let (inbound, peer) = server.tcp.accept().await?;
            let mut proxy = client(outbound, "aes-128-gcm", "test", host, 7455).await?;
            proxy.write_all(b"cannot route").await?;
            assert_eq!(
                timeout(
                    CONNECT_TIMEOUT,
                    server.clone().relay_tcp(inbound, snapshot.clone())
                )
                .await?
                .unwrap_err()
                .kind(),
                io::ErrorKind::PermissionDenied
            );
            let (tx, rx) = mpsc::channel(1);
            tx.send(b"cannot route".to_vec()).await.unwrap();
            let account = snapshot.account("")?;
            let result = server
                .clone()
                .relay_udp(
                    peer,
                    target(host, 7455)?,
                    UdpSocketControlData::default(),
                    Arc::new(UdpReplies::default()),
                    rx,
                    account.connect(peer),
                    None,
                )
                .await;
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        }
        Ok(())
    }

    #[tokio::test]
    async fn response_must_echo_the_request_salt() -> io::Result<()> {
        let listener = TcpListener::bind(LOCAL).await?;
        let addr = listener.local_addr()?;
        let method = "2022-blake3-aes-128-gcm";
        let cfg = config(addr, method, KEY_128)?;
        let mut proxy = client(
            TcpStream::connect(addr).await?,
            method,
            KEY_128,
            "localhost",
            80,
        )
        .await?;
        let (peer, _) = listener.accept().await?;
        let mut server = CryptoStream::from_stream(
            &context(ServerType::Server),
            peer,
            StreamType::Server,
            cfg.method(),
            cfg.key(),
        );
        let mut unrelated = proxy.inner.sent_nonce().to_vec();
        unrelated[0] ^= 1;
        server.set_request_nonce(&unrelated);
        std::future::poll_fn(|cx| Pin::new(&mut server).poll_write_encrypted(cx, b"welcome"))
            .await?;
        let mut reply = vec![42];
        let error = timeout(CONNECT_TIMEOUT, proxy.read_buf(&mut reply))
            .await?
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(reply, [42]);
        Ok(())
    }

    #[tokio::test]
    async fn large_first_write_arrives_intact_after_the_address_header() -> io::Result<()> {
        let listener = bind(
            LOCAL.parse().unwrap(),
            "2022-blake3-aes-256-gcm",
            KEY_256,
            &[],
        )
        .await?;
        let addr = listener.tcp.local_addr()?;
        let server = tokio::spawn(listener.serve());
        let origin = TcpListener::bind(LOCAL).await?;
        let stream = TcpStream::connect(addr).await?;
        let mut proxy = client(
            stream,
            "2022-blake3-aes-256-gcm",
            KEY_256,
            "127.0.0.1",
            origin.local_addr()?.port(),
        )
        .await?;
        let body: Vec<u8> = (0..1_048_613).map(|i| (i % 251) as u8).collect();
        let send = async {
            proxy.write_all(&body).await?;
            proxy.shutdown().await?;
            let mut reply = Vec::new();
            proxy.read_to_end(&mut reply).await?;
            assert_eq!(reply.len(), body.len());
            assert!(reply.iter().eq(body.iter().rev()));
            io::Result::Ok(())
        };
        let receive = async {
            let (mut peer, _) = origin.accept().await?;
            let mut received = Vec::new();
            peer.read_to_end(&mut received).await?;
            assert_eq!(received.len(), body.len());
            assert!(received == body);
            received.reverse();
            peer.write_all(&received).await?;
            peer.shutdown().await?;
            io::Result::Ok(())
        };
        timeout(CONNECT_TIMEOUT, async { tokio::try_join!(send, receive) }).await??;
        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn vpn_inspection_preserves_partial_frames_and_flushes_before_shutdown() -> io::Result<()>
    {
        for (method, password) in [
            ("aes-256-gcm", "test"),
            ("2022-blake3-aes-128-gcm", KEY_128),
        ] {
            let cfg = config(LOCAL.parse::<SocketAddr>().unwrap(), method, password)?;
            let (client, server) = tokio::io::duplex(256);
            let mut client = ProxyClientStream::from_stream(
                CLIENT.clone(),
                client,
                &cfg,
                target("127.0.0.1", 80)?,
            );
            let mut server = ProxyServerStream::from_stream(
                context(ServerType::Server),
                server,
                cfg.method(),
                cfg.key(),
            );
            tokio::try_join!(client.write_all(b"x"), server.handshake())?;
            let mut server = FramedIo::new(server);
            assert_eq!(server.read_u8().await?, b'x');
            let mut received = vec![];
            let first = vec![1; 1024];
            server.write_all(&first).await?;
            assert_eq!(server.pending.len(), first.len());
            let write = async {
                server.write_all(b"tail").await?;
                server.flush().await?;
                server.write_all(&vec![2; 65536]).await?;
                server.shutdown().await
            };
            timeout(CONNECT_TIMEOUT, async {
                tokio::try_join!(write, client.read_to_end(&mut received))
            })
            .await??;
            assert_eq!(received, [first, b"tail".to_vec(), vec![2; 65536]].concat());
        }
        Ok(())
    }

    #[tokio::test]
    async fn pending_encrypted_write_preserves_the_next_response_chunk() -> io::Result<()> {
        let cfg = config(
            LOCAL.parse::<SocketAddr>().unwrap(),
            "2022-blake3-aes-128-gcm",
            KEY_128,
        )?;
        let (client, server) = tokio::io::duplex(256);
        let mut client =
            ProxyClientStream::from_stream(CLIENT.clone(), client, &cfg, target("127.0.0.1", 80)?);
        let mut server = ProxyServerStream::from_stream(
            context(ServerType::Server),
            server,
            cfg.method(),
            cfg.key(),
        );
        tokio::try_join!(client.write_all(b"x"), server.handshake())?;
        assert_eq!(server.read_u8().await?, b'x');
        client.shutdown().await?;

        let (mut plain, mut origin) = tokio::io::duplex(2048);
        let relay = copy_encrypted_bidirectional(cfg.method(), &mut server, &mut plain);
        tokio::pin!(relay);
        // The first frame fills the encrypted socket. A second chunk arrives
        // before the client drains it and the first write can complete.
        origin.write_all(&[1; 1024]).await?;
        assert!(futures_util::poll!(&mut relay).is_pending());
        origin.write_all(b"tail").await?;
        origin.shutdown().await?;
        assert!(futures_util::poll!(&mut relay).is_pending());
        let mut received = Vec::new();
        timeout(CONNECT_TIMEOUT, async {
            tokio::try_join!(relay, client.read_to_end(&mut received))
        })
        .await??;
        assert_eq!(received.len(), 1028);
        assert_eq!(&received[..1024], &[1; 1024]);
        assert_eq!(&received[1024..], b"tail");
        Ok(())
    }

    #[tokio::test]
    async fn tcp_udp_and_replay_for_supported_methods() {
        for (method, pass) in [
            ("aes-128-gcm", "test"),
            ("aes-256-gcm", "test"),
            ("chacha20-ietf-poly1305", "test"),
            ("xchacha20-ietf-poly1305", "test"),
            ("2022-blake3-aes-128-gcm", KEY_128),
            ("2022-blake3-aes-256-gcm", KEY_256),
            ("2022-blake3-chacha20-poly1305", KEY_256),
        ] {
            timeout(CONNECT_TIMEOUT, round_trip(method, pass))
                .await
                .unwrap_or_else(|_| panic!("timeout for {method}"))
                .unwrap();
        }
    }

    async fn round_trip(method: &str, pass: &str) -> io::Result<()> {
        let listener = bind(LOCAL.parse().unwrap(), method, pass, &[]).await?;
        let addr = listener.tcp.local_addr()?;
        let cfg = &listener.config;
        let mut packet = BytesMut::new();
        encrypt_client_payload(
            &CLIENT,
            cfg.method(),
            cfg.key(),
            &addr.into(),
            &UdpSocketControlData::default(),
            &[],
            b"test",
            &mut packet,
        );
        let mut tampered = packet.to_vec();
        *tampered.last_mut().unwrap() ^= 1;
        assert!(decode(&listener.context, cfg, &mut tampered, None).is_none());
        assert!(decode(&listener.context, cfg, &mut packet.to_vec(), None).is_some());
        assert!(decode(&listener.context, cfg, &mut packet, None).is_none());

        let server = tokio::spawn(listener.serve());
        let result = exercise_client(addr, method, pass).await;
        server.abort();
        result
    }

    async fn exercise_client(addr: SocketAddr, method: &str, pass: &str) -> io::Result<()> {
        let (origin, udp) =
            pair_udp(LOCAL.parse().unwrap(), TcpListener::bind(LOCAL).await?).await?;
        let dst = origin.local_addr()?;
        let stream = TcpStream::connect(addr).await?;
        let mut io = client(stream, method, pass, "127.0.0.1", dst.port()).await?;
        let (mut peer, _) = timeout(CONNECT_TIMEOUT, origin.accept()).await??;
        peer.write_all(b"welcome").await?;
        let mut buf = [0; 7];
        io.read_exact(&mut buf).await?;
        assert_eq!(&buf, b"welcome");
        io.write_all(b"message").await?;
        peer.read_exact(&mut buf).await?;
        assert_eq!(&buf, b"message");
        peer.write_all(b"respond").await?;
        io.read_exact(&mut buf).await?;
        assert_eq!(&buf, b"respond");
        let endpoint = addr.to_string();
        let (flow, tx, replies) = super::super::test_flow().await;
        let request = associate(&endpoint, method, pass, "127.0.0.1", dst.port(), flow);
        let respond = async {
            tx.send(b"example".to_vec()).await.unwrap();
            let (n, from) = udp.recv_from(&mut buf).await.unwrap();
            assert_eq!(&buf[..n], b"example");
            let mut frame = [0; 32];
            for reply in [b"first", b"again"] {
                udp.send_to(reply, from).await.unwrap();
                let (n, _) = replies.recv_from(&mut frame).await.unwrap();
                assert_eq!(&frame[10..n], reply);
                assert_eq!(&frame[8..10], &dst.port().to_be_bytes());
            }
            drop(tx);
        };
        let (result, ()) = tokio::join!(request, respond);
        result
    }

    #[tokio::test]
    async fn concurrent_eih_users_relay_tcp_and_udp() -> io::Result<()> {
        for (method, identity, length) in [
            ("2022-blake3-aes-128-gcm", KEY_128, 16),
            ("2022-blake3-aes-256-gcm", KEY_256, 32),
        ] {
            let users = [
                ("first".into(), STANDARD.encode(vec![1; length])),
                ("second".into(), STANDARD.encode(vec![2; length])),
            ];
            let listener = bind(LOCAL.parse().unwrap(), method, identity, &users).await?;
            let addr = listener.tcp.local_addr()?;
            let server = tokio::spawn(listener.serve());
            let [first, second] = users.map(|(_, key)| format!("{identity}:{key}"));
            timeout(CONNECT_TIMEOUT, async {
                tokio::try_join!(
                    exercise_client(addr, method, &first),
                    exercise_client(addr, method, &second)
                )
            })
            .await??;
            server.abort();
        }
        Ok(())
    }

    #[tokio::test]
    async fn udp_eih_scopes_flows_and_replay_to_the_user() -> io::Result<()> {
        let method = "2022-blake3-aes-128-gcm";
        let users = [
            ("first".into(), STANDARD.encode([1; 16])),
            ("second".into(), STANDARD.encode([2; 16])),
        ];
        let listener = bind(LOCAL.parse().unwrap(), method, KEY_128, &users).await?;
        let addr = listener.udp.local_addr()?;
        let origin = UdpSocket::bind(LOCAL).await?;
        let dst = origin.local_addr()?;
        let client = connected_udp(addr).await?;
        let mut ctrl = UdpSocketControlData::default();
        ctrl.client_session_id = rand::random();
        ctrl.packet_id = 31;
        let server = tokio::spawn(listener.serve());
        let mut buf = [0; 1024];
        let mut peers = HashSet::new();

        // Both users share a UDP socket, destination, session ID and packet ID.
        // Keep both configs alive. The library caches ciphers by key address.
        let clients = users.map(|(name, key)| {
            (
                name,
                config(addr, method, &format!("{KEY_128}:{key}")).unwrap(),
            )
        });
        for (name, cfg) in &clients {
            let mut packet = BytesMut::new();
            encrypt_client_payload(
                &CLIENT,
                cfg.method(),
                cfg.key(),
                &dst.into(),
                &ctrl,
                cfg.identity_keys(),
                name.as_bytes(),
                &mut packet,
            );
            client.send(&packet).await?;
            client.send(&packet).await?;
            let (n, from) = timeout(CONNECT_TIMEOUT, origin.recv_from(&mut buf)).await??;
            assert_eq!(&buf[..n], name.as_bytes());
            assert!(peers.insert(from));
            origin.send_to(b"reply", from).await?;
            let n = timeout(CONNECT_TIMEOUT, client.recv(&mut buf)).await??;
            let (n, _, response) = decode(&CLIENT, cfg, &mut buf[..n], Some(&ctrl)).unwrap();
            assert_eq!(&buf[..n], b"reply");
            assert_eq!(response.packet_id, 0);
        }
        server.abort();
        Ok(())
    }

    #[test]
    fn udp_response_requires_matching_client_session_and_fresh_packet_id() {
        let peer: SocketAddr = LOCAL.parse().unwrap();
        let cfg = config(peer, "2022-blake3-aes-256-gcm", KEY_256).unwrap();
        let mut reply = BytesMut::new();
        let mut control = UdpSocketControlData::default();
        control.client_session_id = 2;
        control.server_session_id = rand::random();
        encrypt_server_payload(
            &CLIENT,
            cfg.method(),
            cfg.key(),
            &peer.into(),
            &control,
            b"response",
            &mut reply,
        );
        control.client_session_id = 1;
        assert!(decode(&CLIENT, &cfg, &mut reply.to_vec(), Some(&control)).is_none());
        control.client_session_id = 2;
        assert!(decode(&CLIENT, &cfg, &mut reply.to_vec(), Some(&control)).is_some());
        assert!(decode(&CLIENT, &cfg, &mut reply, Some(&control)).is_none());
    }

    #[tokio::test]
    async fn udp_replies_share_one_session_and_packet_counter_across_targets() -> io::Result<()> {
        let method = "2022-blake3-aes-128-gcm";
        let listener = bind(LOCAL.parse().unwrap(), method, KEY_128, &[]).await?;
        let addr = listener.udp.local_addr()?;
        let origins = [
            UdpSocket::bind(LOCAL).await?,
            UdpSocket::bind(LOCAL).await?,
            UdpSocket::bind(LOCAL).await?,
        ];
        let cfg = config(addr, method, KEY_128)?;
        let peer = ProxySocket::connect(CLIENT.clone(), &cfg).await?;
        let mut ctrl = UdpSocketControlData::default();
        let server = tokio::spawn(listener.serve());
        let mut data = [0; 512];
        let mut sessions = HashSet::new();
        for _ in 0..2 {
            ctrl.client_session_id = rand::random();
            let mut sources = HashMap::new();
            let mut session = None;
            for (id, origin) in origins.iter().cycle().take(6).enumerate() {
                let dst = origin.local_addr()?;
                if id == 1 {
                    peer.send_with_ctrl(&dst.into(), &ctrl, b"replay").await?;
                }
                ctrl.packet_id = id as u64;
                peer.send_with_ctrl(&dst.into(), &ctrl, b"ping").await?;
                let (n, src) = timeout(CONNECT_TIMEOUT, origin.recv_from(&mut data)).await??;
                assert_eq!(&data[..n], b"ping");
                assert_eq!(*sources.entry(dst).or_insert(src), src);
                origin.send_to(b"pong", src).await?;
                let (n, _, _, reply) =
                    timeout(CONNECT_TIMEOUT, peer.recv_with_ctrl(&mut data)).await??;
                let reply = reply.unwrap();
                assert_eq!(&data[..n], b"pong");
                assert_eq!(reply.client_session_id, ctrl.client_session_id);
                assert_eq!(
                    *session.get_or_insert(reply.server_session_id),
                    reply.server_session_id
                );
                assert_eq!(reply.packet_id, id as u64);
            }
            assert!(sessions.insert(session.unwrap()));
        }
        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn eih_rejects_unsupported_ciphers_and_invalid_keys() -> io::Result<()> {
        let addr = LOCAL.parse().unwrap();
        let method = "2022-blake3-aes-128-gcm";
        let valid = ("user".into(), STANDARD.encode([1; 16]));
        let entry = std::slice::from_ref(&valid);
        for (cipher, pass) in [
            ("aes-128-gcm", "legacy"),
            ("2022-blake3-chacha20-poly1305", KEY_256),
            (method, &format!("{KEY_128}:{}", valid.1)),
        ] {
            assert!(bind(addr, cipher, pass, entry).await.is_err());
        }
        for (name, secret) in [
            ("", STANDARD.encode([2; 16])),
            ("user", STANDARD.encode([2; 16])),
            ("other", valid.1.trim_end_matches('=').to_owned()),
            ("other", KEY_128.into()),
            ("other", KEY_256.into()),
            ("other", "invalid!".into()),
        ] {
            let users = [valid.clone(), (name.into(), secret.clone())];
            let error = bind(addr, method, KEY_128, &users).await.err().unwrap();
            assert!(!error.to_string().contains(&secret));
        }
        for combo in [
            format!("{KEY_128}:{KEY_128}"),
            format!("{KEY_128}:{KEY_256}"),
            format!("{KEY_128}:{}:{}", valid.1, STANDARD.encode([2; 16])),
        ] {
            assert!(config(addr, method, &combo).is_err());
        }
        let chacha = format!("{KEY_256}:{}", STANDARD.encode([2; 32]));
        assert!(config(addr, "2022-blake3-chacha20-poly1305", &chacha).is_err());
        let server = Arc::new(bind(addr, method, KEY_128, entry).await?);
        for pass in [
            KEY_128.to_owned(),
            format!("{KEY_128}:{}", STANDARD.encode([2; 16])),
            format!("{}:{}", STANDARD.encode([3; 16]), valid.1),
        ] {
            assert_rejected(server.clone(), method, &pass).await?;
            let cfg = config(addr, method, &pass)?;
            let mut packet = BytesMut::new();
            encrypt_client_payload(
                &CLIENT,
                cfg.method(),
                cfg.key(),
                &addr.into(),
                &UdpSocketControlData::default(),
                cfg.identity_keys(),
                b"drop",
                &mut packet,
            );
            assert!(decode(&server.context, &server.config, &mut packet, None).is_none());
        }
        Ok(())
    }

    #[tokio::test]
    async fn invalid_credentials_are_rejected_before_forwarding() -> io::Result<()> {
        let addr: SocketAddr = LOCAL.parse().unwrap();
        for (method, key) in [
            ("none", "unsafe"),
            ("aes-256-gcm", ""),
            ("2022-blake3-aes-128-gcm", KEY_256),
        ] {
            assert!(bind(addr, method, key, &[]).await.is_err());
        }
        let chained_keys = format!("{KEY_128}:{KEY_128}");
        assert!(bind(addr, "2022-blake3-aes-128-gcm", &chained_keys, &[])
            .await
            .is_err());
        assert!(target(&"x".repeat(256), 8080).is_err());
        assert!(matches!(
            target("test.invalid", 443)?,
            Address::DomainNameAddress(..)
        ));
        let server = Arc::new(bind(addr, "aes-128-gcm", "correct", &[]).await?);
        assert_rejected(server, "aes-128-gcm", "incorrect").await
    }

    async fn assert_rejected(server: Arc<Listener>, method: &str, pass: &str) -> io::Result<()> {
        let stream = TcpStream::connect(server.tcp.local_addr()?).await?;
        let (inbound, _) = server.tcp.accept().await?;
        let origin = TcpListener::bind(LOCAL).await?;
        let mut proxy = client(
            stream,
            method,
            pass,
            "127.0.0.1",
            origin.local_addr()?.port(),
        )
        .await?;
        proxy.write_all(b"payload").await?;
        proxy.shutdown().await?;
        server.attach()?;
        let snapshot = server.snapshot()?;
        assert!(
            timeout(CONNECT_TIMEOUT, server.relay_tcp(inbound, snapshot))
                .await?
                .is_err()
        );
        Ok(())
    }
}
