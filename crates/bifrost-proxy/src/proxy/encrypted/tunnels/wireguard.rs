//! A multi-peer userspace WireGuard endpoint. No kernel interface or
//! process-wide route changes. Each approved inner address belongs to one key.
use super::{invalid, Flows, Routes, Session, MAX_FLOWS};
use base64::{engine::general_purpose::STANDARD, Engine};
use boringtun::{
    noise::{errors::WireGuardError, Tunn, TunnResult},
    x25519::{PublicKey, StaticSecret},
};
use futures_util::{SinkExt, StreamExt};
use netstack_smoltcp::StackBuilder;
pub(crate) mod bridge;
mod bridge_transport;
pub(crate) mod private_network;
pub(crate) mod tcp;
use shadowsocks::relay::socks5::Address;
use std::{
    io,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use std::{
    pin::Pin,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::UdpSocket,
    sync::mpsc,
    task::JoinSet,
};

// netstack 0.2 marks SHUT_WR synchronously, drains its own send queue,
// then keeps poll_shutdown pending through FIN and TIME_WAIT. Once the
// close is queued the stack owns delivery. Do not tie up a relay permit
// for the lifetime of a closed TCP tuple.
pub struct InnerTcp<T>(T);
impl<T: AsyncRead + Unpin> AsyncRead for InnerTcp<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}
impl<T: AsyncWrite + Unpin> AsyncWrite for InnerTcp<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match Pin::new(&mut self.0).poll_shutdown(cx) {
            Poll::Pending => Poll::Ready(Ok(())),
            ready => ready,
        }
    }
}

pub(crate) struct Listener {
    socket: std::sync::Arc<UdpSocket>,
    private: StaticSecret,
    peer: PublicKey,
    psk: Option<[u8; 32]>,
    allowed: Vec<IpAddr>,
    user: String,
    private_network: Option<Arc<private_network::Network>>,
    ha_export: Option<std::path::PathBuf>,
    ha_ready: Option<tokio::net::TcpListener>,
}

struct Peer {
    recycle: mpsc::Sender<Vec<u8>>,
    socket: std::sync::Arc<UdpSocket>,
    tunnel: Box<Tunn>,
    account: bifrost_policy::policy::devices::Account,
    ingress: tokio::sync::watch::Sender<Option<SocketAddr>>,
    connected: Option<(SocketAddr, bifrost_policy::policy::devices::Connection)>,
    presence: bifrost_policy::policy::devices::WireguardPresence,
    allowed: Vec<IpAddr>,
    user: String,
    private_network: Option<Arc<private_network::Network>>,
    ha_member: Option<private_network::MemberStamp>,
}

fn key(value: &str) -> io::Result<[u8; 32]> {
    let mut key = [0u8; 32];
    if STANDARD
        .decode_slice(value, &mut key)
        .map_err(|_| invalid())?
        != 32
        || key == [0; 32]
    {
        return Err(invalid());
    }
    Ok(key)
}
struct PrivatePolicyRuntime(Arc<bifrost_policy::policy::Center>);
impl Drop for PrivatePolicyRuntime {
    fn drop(&mut self) {
        self.0.devices.set_private_policy_runtime(false);
    }
}
impl Listener {
    pub(crate) fn private_network_requires_startup_reservation(&self) -> bool {
        self.private_network
            .as_ref()
            .is_some_and(|network| network.startup_seed_present())
    }
    pub(crate) fn private_network(&self) -> Option<Arc<private_network::Network>> {
        self.private_network.clone()
    }

    pub(crate) fn local_addr(&self) -> io::Result<std::net::SocketAddr> {
        self.socket.local_addr()
    }
    pub(crate) fn port(&self) -> io::Result<u16> {
        Ok(self.local_addr()?.port())
    }

    pub(crate) async fn bind(
        addr: SocketAddr,
        read: &impl Fn(&str) -> Option<String>,
    ) -> io::Result<Self> {
        let get = |k| read(k).ok_or_else(invalid);
        let private = StaticSecret::from(key(&get("BIFROST_WIREGUARD_PRIVATE_KEY")?)?);
        let peer = PublicKey::from(key(&get("BIFROST_WIREGUARD_PEER_PUBLIC_KEY")?)?);
        if !private.diffie_hellman(&peer).was_contributory() || peer == PublicKey::from(&private) {
            return Err(invalid());
        }
        let psk = read("BIFROST_WIREGUARD_PRESHARED_KEY")
            .as_deref()
            .map(key)
            .transpose()?;
        let allowed = get("BIFROST_WIREGUARD_PEER_IPS")?
            .split(',')
            .map(|s| s.trim().parse::<IpAddr>().map_err(|_| invalid()))
            .collect::<io::Result<Vec<_>>>()?;
        if allowed
            .iter()
            .any(|ip| ip.is_unspecified() || ip.is_multicast() || ip.is_loopback())
        {
            return Err(invalid());
        }
        let user = read("BIFROST_WIREGUARD_USER").unwrap_or_else(|| "peer".into());
        if user.is_empty() || user.trim() != user {
            return Err(invalid());
        }

        let acl = read("BIFROST_WIREGUARD_PRIVATE_NETWORK_ACL");
        let ha = read("BIFROST_PRIVATE_NETWORK_HA_CONFIG");
        let export = read("BIFROST_PRIVATE_NETWORK_HA_SNAPSHOT_EXPORT");
        let ready = read("BIFROST_PRIVATE_NETWORK_HA_READY_LISTEN");
        if ha.is_some() && acl.is_none() || ha.is_none() && (export.is_some() || ready.is_some()) {
            return Err(invalid());
        }
        // Always prepare a private network registry for this listener;
        // without an enabled stored policy it carries no private traffic.
        let private_network = Some(private_network::Network::production(
            acl.as_deref(),
            ha.as_deref(),
        )?);
        let ha_export = export.map(std::path::PathBuf::from);
        if ha_export
            .as_ref()
            .is_some_and(|p| !p.is_absolute() || p.file_name().is_none())
        {
            return Err(invalid());
        }
        let ha_ready = if let Some(value) = ready {
            let address: SocketAddr = value.parse().map_err(|_| invalid())?;
            if !address.ip().is_loopback() {
                return Err(invalid());
            }
            Some(tokio::net::TcpListener::bind(address).await?)
        } else {
            None
        };
        let socket = UdpSocket::bind(addr).await?;
        // Size both RX and TX buffers so multi-peer data bursts do not crowd out handshakes or drop replies.
        let wg_buf =
            super::quic_client::current_tunnel_tuning().wireguard_socket_buffer_bytes as usize;
        let sock_ref = socket2::SockRef::from(&socket);
        let _ = sock_ref.set_recv_buffer_size(wg_buf);
        #[cfg(target_os = "linux")]
        super::receive_headroom(&socket, wg_buf);
        let _ = sock_ref.set_send_buffer_size(wg_buf);
        Ok(Self {
            socket: std::sync::Arc::new(socket),
            private,
            peer,
            psk,
            allowed,
            user,
            private_network,
            ha_export,
            ha_ready,
        })
    }
    pub(crate) async fn serve(self, routes: Routes) -> io::Result<()> {
        use bifrost_policy::policy::devices::Endpoint;
        use boringtun::noise::{
            handshake::parse_handshake_anon, rate_limiter::RateLimiter, Packet,
        };
        use std::collections::HashMap;
        let public = PublicKey::from(&self.private);
        if routes
            .policies
            .devices
            .private_only_wireguard_identity_exists(self.peer.as_bytes())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "WireGuard bootstrap identity conflicts with private-only scope",
            ));
        }
        if let Some(network) = &self.private_network {
            // Idempotent when serve_bound already seeded before every ingress;
            // direct listener tests/startup use the same durable entry point.
            network.initialize(&routes.policies)?;
        }
        // The runtime marker is cleared on every exit, including cancellation.
        let _private_runtime = PrivatePolicyRuntime(routes.policies.clone());
        if self
            .private_network
            .as_ref()
            .is_some_and(|n| n.ha_enabled())
        {
            routes.policies.devices.enable_private_ha_mode();
        }
        routes.policies.devices.attach(
            "wireguard",
            self.port()?,
            Endpoint::Wireguard {
                public_key: STANDARD.encode(public.as_bytes()),
                reserved: self.allowed.clone(),
                private_network: self.private_network.is_some(),
            },
            vec![(self.user.clone(), String::new())],
        );
        if self.private_network.is_some() {
            tracing::info!(
                "WireGuard private network runtime ready; admission follows stored policy"
            );
        }
        #[cfg(target_os = "linux")]
        let _ha_supervisor = if let Some(network) = &self.private_network {
            network.start_ha(routes.policies.clone(), self.ha_export.as_deref())?
        } else {
            None
        };
        #[cfg(not(target_os = "linux"))]
        let _ = &self.ha_export;
        let mut readiness_workers = JoinSet::new();
        let limiter = RateLimiter::new(&public, 100);
        let mut reset = tokio::time::interval(Duration::from_secs(1));
        let mut workers = JoinSet::new();
        let mut peers = HashMap::<PublicKey, u32>::new();
        let (recycle, mut pool) = mpsc::channel(128);
        let mut senders = HashMap::<
            u32,
            (
                mpsc::Sender<PacketBytes>,
                Arc<bifrost_policy::policy::devices::WireguardPlane>,
            ),
        >::new();
        let mut buf = vec![0; 65536];
        let mut challenge = [0; 128];
        let mut index = 0;
        loop {
            let (len, addr) = tokio::select! {
                r=self.socket.recv_from(&mut buf)=>r?,
                Some(_)=readiness_workers.join_next()=>{continue;}
                accepted=async{match &self.ha_ready{Some(l)=>l.accept().await.map(Some),None=>std::future::pending().await}}=>{
                    if let Ok(Some((socket,_)))=accepted {
                       if readiness_workers.len()<32 {
                         if let Some(network)=self.private_network.clone(){readiness_workers.spawn(serve_readiness(socket,network));}
                       }
                    }
                    continue;
                }
                _=reset.tick()=>{limiter.reset_count();continue}
                Some(_)=workers.join_next()=>{
                    senders.retain(|_,(tx,_)|!tx.is_closed());
                    peers.retain(|_,id|senders.contains_key(id));
                    continue
                }
            };
            if self.private_network.as_ref().is_some_and(|n| !n.wg_ready()) {
                continue;
            }
            let packet = match limiter.verify_packet(Some(addr.ip()), &buf[..len], &mut challenge) {
                Ok(p) => p,
                Err(TunnResult::WriteToNetwork(bytes)) => {
                    let _ = self.socket.send_to(bytes, addr).await;
                    continue;
                }
                _ => continue,
            };
            let id = match packet {
                Packet::HandshakeResponse(p) => p.receiver_idx >> 8,
                Packet::PacketCookieReply(p) => p.receiver_idx >> 8,
                Packet::PacketData(p) => p.receiver_idx >> 8,
                Packet::HandshakeInit(p) => {
                    let Ok(init) = parse_handshake_anon(&self.private, &public, &p) else {
                        continue;
                    };
                    let peer = PublicKey::from(init.peer_static_public);
                    if peer == self.peer
                        && routes
                            .policies
                            .devices
                            .private_only_wireguard_identity_exists(peer.as_bytes())
                    {
                        continue;
                    }
                    if let Some(id) = peers
                        .get(&peer)
                        .filter(|id| senders.get(*id).is_some_and(|(tx, _)| !tx.is_closed()))
                    {
                        *id
                    } else {
                        let accounts = routes.policies.devices.accounts("wireguard");
                        let Some(account) = accounts.into_iter().find(|a| match a.address {
                            None => peer == self.peer,
                            Some(_) => key(&a.secret)
                                .is_ok_and(|k| PublicKey::from(&StaticSecret::from(k)) == peer),
                        }) else {
                            continue;
                        };
                        let ha_member = match &self.private_network {
                            Some(network) => match network.member_stamp(&account) {
                                Some(stamp) => stamp,
                                None => continue,
                            },
                            None => None,
                        };
                        let (allowed, psk) = match account.address {
                            None => (self.allowed.clone(), self.psk),
                            Some(ip) => (vec![ip], None),
                        };
                        // Reserve the low byte for BoringTun's rotating session index.
                        loop {
                            index = index % 0x00ff_ffff + 1;
                            if !senders.contains_key(&index) {
                                break;
                            }
                        }
                        let tunnel = Box::new(Tunn::new(
                            self.private.clone(),
                            peer,
                            psk,
                            None,
                            index,
                            None,
                        ));
                        let worker = Peer {
                            recycle: recycle.clone(),
                            socket: self.socket.clone(),
                            tunnel,
                            allowed,
                            user: account.id.clone(),
                            private_network: self.private_network.clone(),
                            account: account.clone(),
                            ha_member,
                            connected: None,
                            presence: account.wireguard_session(),
                            ingress: tokio::sync::watch::channel(None).0,
                        };
                        let private_peer =
                            self.private_network.is_some() && account.address.is_some();
                        let (tx, rx) = mpsc::channel(ingress_capacity(private_peer));
                        let routes = routes.clone();
                        let plane = account.wireguard_plane().clone();
                        workers.spawn(async move {
                            super::super::device::run(&account, worker.serve(routes, rx)).await
                        });
                        senders.insert(index, (tx, plane));
                        peers.insert(peer, index);
                        index
                    }
                }
            };
            if let Some((tx, plane)) = senders.get(&id) {
                if !queue_packet(tx, &buf[..len], addr, &mut pool) {
                    plane
                        .ingress_full
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            }
        }
    }
}
async fn serve_readiness(
    mut stream: tokio::net::TcpStream,
    network: Arc<private_network::Network>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let _=tokio::time::timeout(Duration::from_secs(1),async{
        let mut buf=[0u8;1024];let n=stream.read(&mut buf).await?;
        let first=buf[..n].split(|b|*b==b'\n').next().unwrap_or_default();
        let valid=first==b"GET /ready HTTP/1.0\r"||first==b"GET /ready HTTP/1.1\r";
        let status=if !valid{"400 Bad Request"}else if network.ha_enabled()&&network.wg_ready(){"200 OK"}else{"503 Service Unavailable"};
        stream.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n").as_bytes()).await
    }).await;
}
type PacketBytes = (Vec<u8>, SocketAddr);

const INGRESS_PACKETS: usize = 512;
// Only allow MTU-sized datagrams into the extra burst slots. The receiver
// index is known before authentication, so arbitrary 64 KiB datagrams must
// not multiply the per-peer memory bound.
const BURST_DATAGRAM_BYTES: usize = 1500;

fn ingress_capacity(private_peer: bool) -> usize {
    if private_peer {
        private_network::QUEUE
    } else {
        INGRESS_PACKETS
    }
}

fn queue_packet(
    tx: &mpsc::Sender<PacketBytes>,
    packet: &[u8],
    addr: SocketAddr,
    pool: &mut mpsc::Receiver<Vec<u8>>,
) -> bool {
    if packet.len() > BURST_DATAGRAM_BYTES && tx.max_capacity() - tx.capacity() >= INGRESS_PACKETS {
        return false;
    }
    // The shared UDP reader must never wait on one slow peer.
    if let Ok(slot) = tx.try_reserve() {
        // Pool only ciphertext and only MTU-sized buffers. One shared pool
        // per listener avoids retaining a burst per idle peer.
        let data = if packet.len() <= BURST_DATAGRAM_BYTES {
            let mut data = pool.try_recv().unwrap_or_default();
            data.clear();
            data.extend_from_slice(packet);
            data
        } else {
            packet.to_vec()
        };
        slot.send((data, addr));
        true
    } else {
        false
    }
}

impl Peer {
    fn received(&mut self, addr: SocketAddr, len: usize) {
        if self.connected.as_ref().is_none_or(|(old, _)| *old != addr) {
            // Publish only authenticated peer changes, before admitting inner packets.
            self.ingress.send_replace(Some(addr));
            self.connected = Some((addr, self.account.connect(addr)));
        }
        if let Some((_, stats)) = &self.connected {
            stats.record(len as u64, 0);
        }
    }
    async fn serve(self, routes: Routes, input: mpsc::Receiver<PacketBytes>) -> io::Result<()> {
        let (_registration, private_input) = self
            .private_network
            .as_ref()
            .and_then(|network| network.register(&self.account))
            .map_or((None, None), |(registration, rx)| {
                (Some(registration), Some(rx))
            });
        let (stack, _, udp, _) = StackBuilder::default().enable_udp(true).mtu(1280).build()?;
        let mut session = routes.session("wireguard", &self.user, self.socket.local_addr()?);
        if let Some(peer) = &mut session.peer {
            peer.ingress = Some(self.ingress.subscribe());
        }
        let (mut writer, reader) = stack.split();
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(512);
        let (output, mut out) = mpsc::channel(256);
        let frames = futures_util::stream::select(
            reader,
            futures_util::stream::poll_fn(move |cx| out.poll_recv(cx).map(|item| item.map(Ok))),
        );
        let streams = session.clone();
        let feed = async move {
            let mut tcp = tcp::Pool::default();
            while let Some(packet) = rx.recv().await {
                if let Some(header) = tcp::header(&packet) {
                    tcp.forward(header, packet, &streams, &output);
                    continue;
                }
                if let Err(error) = writer.send(packet).await {
                    if error.kind() != io::ErrorKind::InvalidInput {
                        return Err(error);
                    }
                    tracing::debug!("Dropped invalid inner WireGuard packet");
                }
            }
            Ok::<_, io::Error>(())
        };
        let tunnel_tuning = routes
            .inspection
            .as_ref()
            .and_then(|i| i.state.config_manager.as_ref())
            .map(|cm| cm.try_vpn_tunnel())
            .unwrap_or_else(super::quic_client::current_tunnel_tuning);
        tokio::select! {
            r = self.transport(frames, tx, input, private_input, routes.policies.clone()) => r,
            r = feed => r,
            r = datagrams(udp.ok_or_else(invalid)?, session.clone(), tunnel_tuning) => r,
        }
    }

    fn member_valid(&self) -> bool {
        self.private_network.as_ref().is_none_or(|network| {
            network
                .with_member(&self.ha_member, &self.account, || ())
                .is_some()
        })
    }
    async fn receive(
        &mut self,
        mut input: &[u8],
        addr: SocketAddr,
        out: &mut [u8],
        tx: &mpsc::Sender<Vec<u8>>,
        peer: &mut Option<SocketAddr>,
        policies: &bifrost_policy::policy::Center,
    ) -> io::Result<()> {
        if input.is_empty() {
            return Ok(());
        }
        if !self.member_valid() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let reply_capacity = out.len();
        loop {
            match self.tunnel.decapsulate(Some(addr.ip()), input, out) {
                TunnResult::WriteToNetwork(bytes) => {
                    // An authenticated handshake response can change the destination.
                    // A stateless cookie challenge must never move the current peer.
                    if input.first() == Some(&1) && bytes.first() == Some(&2) {
                        self.presence.handshake(None);
                        self.received(addr, input.len());
                        *peer = Some(addr);
                    } else if input.first() == Some(&2) && bytes.first() == Some(&4) {
                        // Authenticated response to a locally initiated handshake.
                        // Only this direction yields a measured BoringTun RTT.
                        self.presence.authenticated(addr);
                        self.presence.handshake(self.tunnel.stats().4);
                        self.received(addr, input.len());
                        *peer = Some(addr);
                    }
                    if let Some(network) = self.private_network.as_ref().filter(|n| n.ha_enabled())
                    {
                        if network
                            .with_member(&self.ha_member, &self.account, || {
                                self.socket.try_send_to(bytes, addr)
                            })
                            .is_none()
                        {
                            return Err(io::ErrorKind::PermissionDenied.into());
                        }
                    } else {
                        self.socket.send_to(bytes, addr).await?;
                    }
                    input = &[];
                }
                TunnResult::Done if input.len() == 32 && input.starts_with(&[4, 0, 0, 0]) => {
                    // BoringTun returns Done for encrypted empty data only after
                    // successful AEAD decryption and replay validation. A cookie
                    // reply or the empty-input queue drain can also return Done;
                    // neither is peer-liveness evidence.
                    self.presence.authenticated(addr);
                    self.received(addr, input.len());
                    *peer = Some(addr);
                    break;
                }
                TunnResult::WriteToTunnelV4(pkt, src)
                    if self.allowed.contains(&IpAddr::V4(src)) =>
                {
                    *peer = Some(addr);
                    self.presence.authenticated(addr);
                    self.received(addr, pkt.len());
                    if !self.member_valid() {
                        return Err(io::ErrorKind::PermissionDenied.into());
                    }
                    use crate::vpn_egress::sync_packet;
                    if sync_packet::is_request(pkt, src) {
                        if let Some(network) = self.private_network.as_ref() {
                            let rev = network.snapshot(policies).revision;
                            if let Some(reply) = sync_packet::reply(pkt, src, |q| {
                                policies.sync_response("wireguard", &self.account, q)
                            }) {
                                network.with_dns_reply(
                                    policies,
                                    rev,
                                    &self.ha_member,
                                    &self.account,
                                    || {
                                        let mut buf = vec![0; reply_capacity];
                                        if let TunnResult::WriteToNetwork(bytes) =
                                            self.tunnel.encapsulate(&reply, &mut buf)
                                        {
                                            let _ = self.socket.try_send_to(bytes, addr);
                                        }
                                    },
                                );
                            }
                        }
                        break;
                    }
                    // WriteToTunnelV4 has just selected an authenticated
                    // BoringTun session; send immediately under the guard,
                    // not through a separate queue.
                    if self.private_network.as_ref().is_some_and(|network| {
                        network.service_dns_reply(&self.account, pkt, policies, |reply| {
                            if self.tunnel.time_since_last_handshake().is_some() {
                                // The decrypted packet borrows out until lookup returns.
                                // Allocate only for an actual directory reply.
                                let mut reply_buf = vec![0; reply_capacity];
                                if let TunnResult::WriteToNetwork(bytes) =
                                    self.tunnel.encapsulate(reply, &mut reply_buf)
                                {
                                    let _ = self.socket.try_send_to(bytes, addr);
                                }
                            }
                        })
                    }) {
                        break;
                    }
                    if let Some((revision, reply)) = self
                        .private_network
                        .as_ref()
                        .and_then(|network| network.dns_reply(&self.account, pkt, policies))
                    {
                        let network = self.private_network.as_ref().unwrap();
                        network.with_dns_reply(
                            policies,
                            revision,
                            &self.ha_member,
                            &self.account,
                            || {
                                if self.tunnel.time_since_last_handshake().is_some() {
                                    if let TunnResult::WriteToNetwork(bytes) =
                                        self.tunnel.encapsulate(&reply, out)
                                    {
                                        let _ = self.socket.try_send_to(bytes, addr);
                                    }
                                }
                            },
                        );
                        break;
                    }
                    let outcome = self.private_network.as_ref().map_or(
                        private_network::ConsumeOutcome::NotPrivate,
                        |network| {
                            network.consume_member(&self.account, pkt, policies, &self.ha_member)
                        },
                    );
                    if !outcome.is_consumed() && !self.account.private_only() {
                        if let Some(network) =
                            self.private_network.as_ref().filter(|n| n.ha_enabled())
                        {
                            network.with_member(&self.ha_member, &self.account, || {
                                tx.try_send(pkt.to_vec())
                            });
                        } else {
                            let _ = tx.try_send(pkt.to_vec());
                        }
                    } else if let private_network::ConsumeOutcome::RejectedTcp(rst) = outcome {
                        self.send_private_reply(&rst, addr, out);
                    }
                    break;
                }
                TunnResult::WriteToTunnelV6(pkt, src)
                    if self.allowed.contains(&IpAddr::V6(src)) =>
                {
                    *peer = Some(addr);
                    self.presence.authenticated(addr);
                    self.received(addr, pkt.len());
                    if !self.account.private_only()
                        && !self.private_network.as_ref().is_some_and(|network| {
                            network
                                .consume_member(&self.account, pkt, policies, &self.ha_member)
                                .is_consumed()
                        })
                    {
                        if let Some(network) =
                            self.private_network.as_ref().filter(|n| n.ha_enabled())
                        {
                            network.with_member(&self.ha_member, &self.account, || {
                                tx.try_send(pkt.to_vec())
                            });
                        } else {
                            let _ = tx.try_send(pkt.to_vec());
                        }
                    }
                    break;
                }
                _ => break,
            }
        }
        Ok(())
    }

    fn handle_connection_expired(&self, peer: &mut Option<SocketAddr>) {
        let Some(expired) = peer.take() else { return };
        tracing::warn!(
            user = %self.user,
            peer = %expired,
            "WireGuard peer connection expired; clearing stale endpoint"
        );
        self.presence.disconnected();
    }

    fn send_private_reply(&mut self, reply: &[u8], addr: SocketAddr, out: &mut [u8]) {
        let mut emit = || {
            if self.tunnel.time_since_last_handshake().is_some() {
                if let TunnResult::WriteToNetwork(bytes) = self.tunnel.encapsulate(reply, out) {
                    let _ = self.socket.try_send_to(bytes, addr);
                }
            }
        };
        if let Some(network) = self.private_network.clone().filter(|n| n.ha_enabled()) {
            let _ = network.with_member(&self.ha_member, &self.account, emit);
        } else {
            emit();
        }
    }

    async fn transport(
        mut self,
        mut stack: impl futures_util::Stream<Item = io::Result<Vec<u8>>> + Unpin,
        tx: mpsc::Sender<Vec<u8>>,
        mut input: mpsc::Receiver<PacketBytes>,
        mut private_input: Option<private_network::scheduler::Receiver>,
        policies: Arc<bifrost_policy::policy::Center>,
    ) -> io::Result<()> {
        let mut peer = None;
        let mut out = vec![0; 65536 + 64];
        let mut batch = Vec::with_capacity(8);
        let mut tick = tokio::time::interval(Duration::from_millis(250));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            if !self.member_valid() {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            tokio::select! {
                n=input.recv_many(&mut batch,8)=>{
                    if n==0{return Ok(())}
                    for (data,addr) in batch.drain(..){
                        if !self.member_valid(){return Err(io::ErrorKind::PermissionDenied.into())}
                        if let Err(err) = self.receive(&data, addr, &mut out, &tx, &mut peer, &policies).await {
                            tracing::debug!(%err, "WireGuard reply failed");
                        }
                        if data.capacity()<=BURST_DATAGRAM_BYTES*2 {let _=self.recycle.try_send(data);}
                    }
                }
                Some(frame) = stack.next() => {
                    let frame = frame?;
                    if self.account.private_only(){continue;}
                    if let Some(addr) = peer {
                        if let Some((_,stats))=&self.connected{stats.record(0,frame.len() as u64);}
                        if let Some(network)=self.private_network.as_ref().filter(|n|n.ha_enabled()){
                            network.with_member(&self.ha_member,&self.account,||{
                                if self.tunnel.time_since_last_handshake().is_some(){
                                    if let TunnResult::WriteToNetwork(bytes)=self.tunnel.encapsulate(&frame,&mut out){let _=self.socket.try_send_to(bytes,addr);}
                                }
                            });
                        }else if let TunnResult::WriteToNetwork(bytes) = self.tunnel.encapsulate(&frame, &mut out) {
                            if let Err(err) = self.socket.send_to(bytes, addr).await {
                                tracing::debug!(%err, "WireGuard data send failed");
                            }
                        }
                    }
                }
                forwarded = async {
                    match private_input.as_mut() {
                        Some(rx) => {
                            // Leave packets in the bounded, fair scheduler under
                            // socket backpressure. Never hold an ACL guard across
                            // the wait, or cancel a dequeue after consuming a packet.
                            self.socket.writable().await?;
                            Ok::<_, io::Error>(rx.recv().await)
                        },
                        None => std::future::pending().await,
                    }
                } => {
                    let Some(forwarded) = forwarded? else {
                        private_input = None;
                        continue;
                    };
                    if let Some(addr) = peer {
                        // BoringTun queues plaintext if no current session exists.
                        // Drop instead: a later handshake must never deliver queued
                        // data from an account that has since been revoked.
                        if self.tunnel.time_since_last_handshake().is_some(){
                            if let Some(network)=&self.private_network{
                                network.with_forwarded_send(&self.account,&forwarded,&policies,&self.ha_member,||{
                                    if let TunnResult::WriteToNetwork(bytes)=self.tunnel.encapsulate(&forwarded.bytes,&mut out){
                                        if self.socket.try_send_to(bytes,addr).is_ok(){
                                            if let Some((_,stats))=&self.connected{stats.record(0,forwarded.bytes.len() as u64);}
                                        }else{self.account.wireguard_plane().socket_errors.fetch_add(1,std::sync::atomic::Ordering::Relaxed);}
                                    }
                                });
                            }
                        }
                    }
                }
                _ = tick.tick() => {
                    match self.tunnel.update_timers(&mut out) {
                        TunnResult::WriteToNetwork(bytes) => {
                            if let Some(addr) = peer {
                                if let Some(network)=self.private_network.as_ref().filter(|n|n.ha_enabled()){
                                    network.with_member(&self.ha_member,&self.account,||self.socket.try_send_to(bytes,addr));
                                }else{let _=self.socket.send_to(bytes,addr).await;}
                            }
                        }
                        TunnResult::Err(WireGuardError::ConnectionExpired) => {
                            self.handle_connection_expired(&mut peer);
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

async fn datagrams(
    udp: netstack_smoltcp::UdpSocket,
    mut s: Session,
    tuning: bifrost_storage::TunnelTuning,
) -> io::Result<()> {
    let (mut reader, mut writer) = udp.split();
    let mut flows = Flows::new_with_tuning(false, tuning);
    loop {
        tokio::select! {
            Some((data, src, dst)) = reader.next() => {
                s.set_source(src);
                flows.forward(&s, src, Address::SocketAddress(dst), data);
            }
            Some((src, (Address::SocketAddress(dst), data, permit))) = flows.receive() => {
                if permit.as_ref().is_some_and(|permit| !permit.permitted()) { continue; }
                writer.send((data, dst, src)).await?;
            }
        }
    }
}

#[cfg(test)]
mod udp_tunnel_tests {
    use super::*;
    use crate::server::NoOpRulesResolver;
    use etherparse::PacketBuilder;
    use std::sync::Arc;
    use tokio::time::timeout;
    const SRC: [u8; 4] = [10, 31, 0, 2];
    #[test]
    fn private_ingress_absorbs_mtu_bursts_but_bounds_large_datagrams() {
        let addr = "127.0.0.1:51820".parse().unwrap();
        assert_eq!(ingress_capacity(false), 512);
        let (tx, mut rx) = mpsc::channel(ingress_capacity(true));
        let (recycle, mut pool) = mpsc::channel(1);
        recycle.try_send(vec![255; BURST_DATAGRAM_BYTES]).unwrap();
        let large = [0; BURST_DATAGRAM_BYTES + 1];
        for _ in 0..=512 {
            queue_packet(&tx, &large, addr, &mut pool);
        }
        assert_eq!(rx.len(), 512);

        for seq in 512u32..=2048 {
            let mut packet = [0; BURST_DATAGRAM_BYTES];
            packet[..4].copy_from_slice(&seq.to_be_bytes());
            queue_packet(&tx, &packet, addr, &mut pool);
        }
        assert_eq!(rx.len(), 2048);
        for _ in 0..512 {
            assert_eq!(rx.try_recv().unwrap().0.len(), large.len());
        }
        for seq in 512u32..2048 {
            let (packet, from) = rx.try_recv().unwrap();
            assert_eq!(from, addr);
            assert_eq!(&packet[..4], &seq.to_be_bytes());
        }
        assert!(rx.is_empty());
        queue_packet(&tx, &large, addr, &mut pool);
        assert_eq!(rx.try_recv().unwrap().0, large);
    }

    fn creds(name: &str) -> Option<String> {
        let client = StaticSecret::from([22; 32]);
        match name {
            "BIFROST_WIREGUARD_PRIVATE_KEY" => Some(STANDARD.encode([11; 32])),
            "BIFROST_WIREGUARD_PEER_PUBLIC_KEY" => {
                Some(STANDARD.encode(PublicKey::from(&client).as_bytes()))
            }
            "BIFROST_WIREGUARD_PRESHARED_KEY" => Some(STANDARD.encode([33; 32])),
            "BIFROST_WIREGUARD_PEER_IPS" => Some("10.31.0.2,fd30::2".into()),
            _ => None,
        }
    }
    #[tokio::test]
    async fn vpn_wireguard_inner_tcp_half_close_preserves_both_directions() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (a, mut b) = tokio::io::duplex(32);
        let mut a = InnerTcp(a);
        a.write_all(b"response").await.unwrap();
        a.flush().await.unwrap();
        a.shutdown().await.unwrap();
        let mut bytes = Vec::new();
        b.read_to_end(&mut bytes).await.unwrap();
        assert_eq!(bytes, b"response");
        b.write_all(b"end").await.unwrap();
        let mut tail = [0; 3];
        a.read_exact(&mut tail).await.unwrap();
        assert_eq!(&tail, b"end");
    }

    #[tokio::test]
    async fn enforce_peer_config() {
        assert!(key("invalid").is_err());
        assert!(key(&STANDARD.encode([0; 32])).is_err());
        for (setting, value) in [
            ("PEER_IPS", "0.0.0.0"),
            ("PEER_IPS", "10.31.0.2/32"),
            ("USER", " "),
            (
                "PEER_PUBLIC_KEY",
                &STANDARD.encode(PublicKey::from(&StaticSecret::from([11; 32])).as_bytes()),
            ),
        ] {
            let read = |k: &str| {
                if k.ends_with(setting) {
                    Some(value.to_string())
                } else {
                    creds(k)
                }
            };
            assert!(Listener::bind("127.0.0.1:0".parse().unwrap(), &read)
                .await
                .is_err());
        }
    }
    fn network(result: TunnResult<'_>) -> Vec<u8> {
        match result {
            TunnResult::WriteToNetwork(bytes) => bytes.to_vec(),
            _ => panic!("expected network packet"),
        }
    }
    const MESH_A: &str = "00000000-0000-0000-0000-000000000001";
    const MESH_B: &str = "00000000-0000-0000-0000-000000000002";
    const MESH_C: &str = "00000000-0000-0000-0000-000000000003";
    const A: [u8; 4] = [10, 77, 0, 11];
    const B: [u8; 4] = [10, 77, 0, 12];
    const C: [u8; 4] = [10, 77, 0, 13];

    struct Client {
        socket: UdpSocket,
        tunnel: Tunn,
    }
    impl Client {
        async fn pair(server: SocketAddr, key: [u8; 32], index: u32) -> Self {
            let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            socket.connect(server).await.unwrap();
            let mut tunnel = Tunn::new(
                StaticSecret::from(key),
                PublicKey::from(&StaticSecret::from([11; 32])),
                None,
                None,
                index,
                None,
            );
            let mut out = vec![0; 65536];
            let mut incoming = vec![0; 65536];
            socket
                .send(&network(
                    tunnel.format_handshake_initiation(&mut out, false),
                ))
                .await
                .unwrap();
            let n = socket.recv(&mut incoming).await.unwrap();
            let confirm = network(tunnel.decapsulate(None, &incoming[..n], &mut out));
            socket.send(&confirm).await.unwrap();
            Self { socket, tunnel }
        }
        async fn send(&mut self, packet: &[u8]) {
            let mut out = vec![0; 65536];
            self.socket
                .send(&network(self.tunnel.encapsulate(packet, &mut out)))
                .await
                .unwrap();
        }
        async fn recv(&mut self) -> Vec<u8> {
            let mut input = vec![0; 65536];
            let mut out = vec![0; 65536];
            loop {
                let n = self.socket.recv(&mut input).await.unwrap();
                match self.tunnel.decapsulate(None, &input[..n], &mut out) {
                    TunnResult::WriteToTunnelV4(packet, _) => return packet.to_vec(),
                    TunnResult::WriteToNetwork(bytes) => {
                        self.socket.send(bytes).await.unwrap();
                    }
                    _ => {}
                }
            }
        }
    }
    fn udp_packet(src: [u8; 4], dst: [u8; 4], sport: u16, dport: u16, body: &[u8]) -> Vec<u8> {
        let mut packet = Vec::new();
        PacketBuilder::ipv4(src, dst, 64)
            .udp(sport, dport)
            .write(&mut packet, body)
            .unwrap();
        packet
    }
    #[tokio::test]
    async fn private_network_real_peers_acl_and_proxy_isolation() {
        timeout(Duration::from_secs(12), async {
            let dir = tempfile::tempdir().unwrap();
            let proxy_id = "00000000-0000-0000-0000-000000000004";
            let mut rows = [(MESH_A, A, [41;32]), (MESH_B, B, [42;32]), (MESH_C, C, [43;32])]
                .into_iter().map(|(id, ip, key)| {
                    (id.to_owned(), serde_json::json!({"protocol":"wireguard","name":id,"target":"auto",
                        "enabled":true,"secret":STANDARD.encode(key),"feed_secret":null,
                        "address":std::net::Ipv4Addr::from(ip).to_string()}))
                }).collect::<serde_json::Map<_,_>>();
            rows.insert(proxy_id.into(), serde_json::json!({"protocol":"hysteria2","name":"bridge-source","target":"auto","enabled":true,"secret":"fixture-only","feed_secret":null,"address":null}));
            std::fs::write(dir.path().join("devices.json"), serde_json::to_vec(&serde_json::json!({"revision":1,"rows":rows,"private_bindings":{(proxy_id):MESH_A}})).unwrap()).unwrap();
            let policies = Arc::new(bifrost_policy::policy::Center::open(dir.path()));
            policies.devices.attach("hysteria2", 45678, bifrost_policy::policy::devices::Endpoint::Tls { name:"fixture".into(), ca:"fixture".into() }, vec![]);
            let config = serde_json::json!({"rules":[{"from":MESH_A,"to":MESH_B,"tcp":[7455],"udp":[7455]}]}).to_string();
            let read = |key: &str| {
                if key == "BIFROST_WIREGUARD_PRIVATE_NETWORK_ACL" { Some(config.clone()) } else { creds(key) }
            };
            let server = Listener::bind("127.0.0.1:0".parse().unwrap(), &read).await.unwrap();
            let private_network = server.private_network().unwrap();
            let addr = server.local_addr().unwrap();
            let routes = Routes { inspection:None, rules:Arc::new(NoOpRulesResolver), dns:Arc::default(), policies:policies.clone(), private_network:private_network::NetworkSlot::default() };
            let task = tokio::spawn(server.serve(routes));
            let mut a = Client::pair(addr, [41;32], 3).await;
            let account = policies.devices.accounts("wireguard").into_iter().find(|account| account.id == MESH_A).unwrap();
            // Pair sends authenticated empty session confirmation; no app data required.
            timeout(Duration::from_secs(1), async {
                while !account.wireguard_status().online {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.unwrap();
            assert_eq!(account.wireguard_status().handshake_rtt_ms, None);
            // NAT roaming is accepted only after authenticated data from the new socket.
            let moved = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            moved.connect(addr).await.unwrap();
            let mut out = vec![0; 65536];
            let keepalive = network(a.tunnel.encapsulate(&[], &mut out));
            moved.send(&keepalive).await.unwrap();
            timeout(Duration::from_secs(1), async {
                while account.wireguard_status().endpoint_changes != 1 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.unwrap();
            // Replay from old endpoint cannot move the authenticated endpoint.
            a.socket.send(&keepalive).await.unwrap();
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert_eq!(account.wireguard_status().endpoint_changes, 1);
            a.socket = moved;
            let mut b = Client::pair(addr, [42;32], 4).await;
            let mut c = Client::pair(addr, [43;32], 5).await;
            // A wrong port, ungranted initiator, forged source, and an
            // unsolicited reverse datagram must all be dropped.
            a.send(&udp_packet(A, B, 32000, 7456, b"wrong-port")).await;
            c.send(&udp_packet(C, B, 32000, 7455, b"ungranted")).await;
            c.send(&udp_packet(A, B, 32000, 7455, b"spoof")).await;
            b.send(&udp_packet(B, A, 7455, 32000, b"reverse-without-flow")).await;
            assert!(timeout(Duration::from_millis(250), b.recv()).await.is_err());
            assert!(timeout(Duration::from_millis(250), a.recv()).await.is_err());
            a.send(&udp_packet(A, B, 32000, 7455, b"allowed")).await;
            let p = b.recv().await;
            assert_eq!(&p[12..16], &A);
            assert_eq!(&p[16..20], &B);
            assert_eq!(p[8], 63);
            assert!(p.ends_with(b"allowed"));
            b.send(&udp_packet(B, A, 7455, 32000, b"reply")).await;
            assert!(a.recv().await.ends_with(b"reply"));
            let mut syn = Vec::new();
            PacketBuilder::ipv4(A, B, 64).tcp(3333, 7455, 5, 8192).syn().write(&mut syn, &[]).unwrap();
            a.send(&syn).await;
            let p = b.recv().await;
            assert_eq!(&p[20..24], &syn[20..24]);
            assert_eq!(p[33] & 2, 2);
            let mut synack = Vec::new();
            PacketBuilder::ipv4(B, A, 64).tcp(7455, 3333, 8, 8192).syn().ack(6).write(&mut synack, &[]).unwrap();
            b.send(&synack).await;
            assert_eq!(a.recv().await[33] & 0x12, 0x12);
            // A denied TCP SYN must return an immediate RST|ACK to the sender so
            // client TCP stacks do not keep retransmitting SYNs across policy flips.
            let mut denied_syn = Vec::new();
            PacketBuilder::ipv4(A, B, 64).tcp(3334, 7456, 42, 8192).syn().write(&mut denied_syn, &[]).unwrap();
            a.send(&denied_syn).await;
            let rst = a.recv().await;
            assert_eq!(&rst[12..16], &B);
            assert_eq!(&rst[16..20], &A);
            assert_eq!(u16::from_be_bytes([rst[20], rst[21]]), 7456);
            assert_eq!(u16::from_be_bytes([rst[22], rst[23]]), 3334);
            assert_eq!(rst[33] & 0x14, 0x14);
            assert_eq!(u32::from_be_bytes([rst[28], rst[29], rst[30], rst[31]]), 43);
            assert!(timeout(Duration::from_millis(100), b.recv()).await.is_err());

            // Dynamic private DNS answers only authorized peers, without recursion.
            use hickory_resolver::proto::{op::{Message, OpCode, Query, ResponseCode}, rr::{Name, RecordType}};
            let mut query = Message::query();
            query.metadata.id = 42;
            query.metadata.op_code = OpCode::Query;
            query.add_query(Query::query(Name::from_ascii(format!("device-{MESH_B}.bifrost.internal.")).unwrap(), RecordType::A));
            let bytes = query.to_vec().unwrap();
            a.send(&udp_packet(A, [10,77,0,1], 33000, 53, &bytes)).await;
            let reply = a.recv().await;
            let response = Message::from_vec(&reply[28..]).unwrap();
            assert_eq!(response.metadata.id, 42);
            assert_eq!(response.metadata.response_code, ResponseCode::NoError);
            assert_eq!(response.answers.len(), 1);
            assert!(!response.metadata.recursion_available);
            c.send(&udp_packet(C, [10,77,0,1], 33000, 53, &bytes)).await;
            let reply = c.recv().await;
            let response = Message::from_vec(&reply[28..]).unwrap();
            assert_eq!(response.metadata.response_code, ResponseCode::NXDomain);
            assert!(response.answers.is_empty());
            query.queries[0].set_query_type(RecordType::AAAA);
            a.send(&udp_packet(A, [10,77,0,1], 33000, 53, &query.to_vec().unwrap())).await;
            let reply = a.recv().await;
            let response = Message::from_vec(&reply[28..]).unwrap();
            assert_eq!(response.metadata.response_code, ResponseCode::NoError);
            assert!(response.answers.is_empty());
            query.queries[0].set_query_class(hickory_resolver::proto::rr::DNSClass::CH);
            a.send(&udp_packet(A, [10,77,0,1], 33000, 53, &query.to_vec().unwrap())).await;
            let response = Message::from_vec(&a.recv().await[28..]).unwrap();
            assert_eq!(response.metadata.response_code, ResponseCode::Refused);
            a.send(&udp_packet(A, [10,77,0,1], 33000, 53, b"invalid-dns")).await;
            assert!(timeout(Duration::from_millis(120), a.recv()).await.is_err());
            c.send(&udp_packet(A, [10,77,0,1], 33000, 53, &bytes)).await;
            assert!(timeout(Duration::from_millis(120), c.recv()).await.is_err());
            // Authorized service directory SRV query over real WireGuard peers.
            policies
                .approve_private_service(
                    MESH_B.into(),
                    "sill".into(),
                    bifrost_policy::policy::devices::PrivateServiceTransport::Tcp,
                    7455,
                    60,
                )
                .unwrap();
            let mut srv_query = Message::query();
            srv_query.metadata.id = 43;
            srv_query.metadata.op_code = OpCode::Query;
            srv_query.add_query(Query::query(
                Name::from_ascii("_sill._tcp.services.bifrost.internal.").unwrap(),
                RecordType::SRV,
            ));
            let srv_bytes = srv_query.to_vec().unwrap();
            a.send(&udp_packet(A, [10, 77, 0, 1], 33001, 53, &srv_bytes))
                .await;
            let srv_reply = Message::from_vec(&a.recv().await[28..]).unwrap();
            assert_eq!(srv_reply.metadata.id, 43);
            assert_eq!(srv_reply.metadata.response_code, ResponseCode::NoError);
            assert_eq!(srv_reply.answers.len(), 1);
            assert!(matches!(
                &srv_reply.answers[0].data,
                hickory_resolver::proto::rr::RData::SRV(srv)
                    if srv.port == 7455
                        && srv.target.to_ascii() == format!("device-{MESH_B}.bifrost.internal.")
            ));
            c.send(&udp_packet(C, [10, 77, 0, 1], 33001, 53, &srv_bytes))
                .await;
            let unauth_srv = Message::from_vec(&c.recv().await[28..]).unwrap();
            assert_eq!(unauth_srv.metadata.response_code, ResponseCode::NXDomain);
            assert!(unauth_srv.answers.is_empty());

            srv_query.queries[0].set_query_type(RecordType::PTR);
            let browse = srv_query.to_vec().unwrap();
            a.send(&udp_packet(A,[10,77,0,1],33001,53,&browse)).await;
            let answer=Message::from_vec(&a.recv().await[28..]).unwrap();
            assert!(matches!(&answer.answers[0].data,
                hickory_resolver::proto::rr::RData::PTR(instance) if instance.0.to_ascii()==format!("device-{MESH_B}._sill._tcp.services.bifrost.internal.")));
            c.send(&udp_packet(C,[10,77,0,1],33001,53,&browse)).await;
            let denied=Message::from_vec(&c.recv().await[28..]).unwrap();
            assert_eq!(denied.metadata.response_code,ResponseCode::NXDomain);
            assert!(denied.answers.is_empty());

            // The private bridge uses a canonical authenticated proxy identity
            // and the live real WireGuard target, never a host OS socket.
            let proxy = policies.devices.accounts("hysteria2").into_iter().find(|account| account.id == proxy_id).unwrap();
            let bridge = super::bridge::BridgeContext::capture(Some(&private_network), &policies, "hysteria2", &proxy).unwrap();
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let addr = Address::SocketAddress(SocketAddr::from((B, 7455)));
            let denied = Address::SocketAddress(SocketAddr::from((B, 7456)));
            assert!(bridge.open_udp(&denied).is_err());
            let mut udp = bridge.open_udp(&addr).unwrap();
            assert!(udp.send(b"bridge request".to_vec()));
            let packet = b.recv().await;
            assert_eq!(&packet[12..16], &[10,77,0,1]);
            assert_eq!(&packet[16..20], &B);
            let port = u16::from_be_bytes([packet[20], packet[21]]);
            assert!(port >= 49152);
            assert!(packet.ends_with(b"bridge request"));
            b.send(&udp_packet(B, [10,77,0,1], 7455, port, b"bridge response")).await;
            assert_eq!(udp.recv().await.unwrap(), b"bridge response");
            drop(udp);

            // Establish one real smoltcp TCP client through the same gateway.
            // The BoringTun target's fixture answers SYN and echoes payload.
            let connect = bridge.connect_tcp(&addr);
            tokio::pin!(connect);
            let syn = tokio::select! {
                result = &mut connect => panic!("unexpected pre-SYN connection state: {}", result.is_ok()),
                packet = b.recv() => packet,
            };
            assert_eq!(syn[9], 6);
            assert_eq!(&syn[12..16], &[10,77,0,1]);
            let sport = u16::from_be_bytes([syn[20], syn[21]]);
            let sequence = u32::from_be_bytes(syn[24..28].try_into().unwrap());
            let peer_sequence = 915000u32;
            let mut synack = Vec::new();
            PacketBuilder::ipv4(B, [10,77,0,1], 64)
                .tcp(7455, sport, peer_sequence, 32768).syn().ack(sequence.wrapping_add(1))
                .write(&mut synack, &[]).unwrap();
            b.send(&synack).await;
            let mut app = connect.await.unwrap();
            app.write_all(b"private-tcp").await.unwrap();
            let payload = loop {
                let packet = b.recv().await;
                let offset = 20 + (packet[32] >> 4) as usize * 4;
                if packet.len() > offset { break packet; }
            };
            let offset = 20 + (payload[32] >> 4) as usize * 4;
            assert_eq!(&payload[offset..], b"private-tcp");
            let seq = u32::from_be_bytes(payload[24..28].try_into().unwrap());
            let mut reply = Vec::new();
            PacketBuilder::ipv4(B, [10,77,0,1], 64)
                .tcp(7455, sport, peer_sequence.wrapping_add(1), 32768).ack(seq.wrapping_add(11))
                .write(&mut reply, b"private-reply").unwrap();
            b.send(&reply).await;
            let mut answer = [0;13];
            app.read_exact(&mut answer).await.unwrap();
            assert_eq!(&answer, b"private-reply");
            drop(app);

            // Ordinary internet destinations are still handled by the proxy.
            let echo = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            a.send(&udp_packet(A, [127, 0, 0, 1], 31000, echo.local_addr().unwrap().port(), b"normal")).await;
            let mut data = [0; 32];
            let (n, sender) = echo.recv_from(&mut data).await.unwrap();
            assert_eq!(&data[..n], b"normal");
            echo.send_to(b"normal-reply", sender).await.unwrap();
            assert!(a.recv().await.ends_with(b"normal-reply"));
            task.abort();
        }).await.unwrap();
    }

    #[tokio::test]
    async fn private_only_authenticated_wireguard_never_enters_ordinary_stack() {
        timeout(Duration::from_secs(10),async {
            let dir=tempfile::tempdir().unwrap();
            let rows=serde_json::json!({
                (MESH_A):{"protocol":"wireguard","name":"scoped","target":"auto","enabled":true,"secret":format!("private-only:{}",STANDARD.encode([41;32])),"feed_secret":null,"address":"10.77.0.11","private_only":true},
                (MESH_B):{"protocol":"wireguard","name":"ordinary","target":"auto","enabled":true,"secret":STANDARD.encode([42;32]),"feed_secret":null,"address":"10.77.0.12"}
            });
            std::fs::write(dir.path().join("devices.json"),serde_json::to_vec(&serde_json::json!({"revision":1,"private_namespace_reserved":true,"rows":rows})).unwrap()).unwrap();
            let policies=Arc::new(bifrost_policy::policy::Center::open(dir.path()));
            let acl=serde_json::json!({"rules":[{"from":MESH_A,"to":MESH_B,"tcp":[7455],"udp":[7455]}]}).to_string();
            let read=|k:&str|if k=="BIFROST_WIREGUARD_PRIVATE_NETWORK_ACL"{Some(acl.clone())}else{creds(k)};
            let server=Listener::bind("127.0.0.1:0".parse().unwrap(),&read).await.unwrap();
            let addr=server.local_addr().unwrap();
            let routes=Routes{inspection:None,rules:Arc::new(NoOpRulesResolver),dns:Arc::default(),policies:policies.clone(),private_network:private_network::NetworkSlot::default()};
            let task=tokio::spawn(server.serve(routes));
            let mut a=Client::pair(addr,[41;32],3).await;
            let mut b=Client::pair(addr,[42;32],4).await;
            let account=policies.devices.accounts("wireguard").into_iter().find(|x|x.id==MESH_A).unwrap();
            assert!(account.private_only());
            use crate::vpn_egress::{profile_sync::{Manifest,Mode,Request},sync_packet};
            a.send(&sync_packet::request(A.into(),19,0,&Request::Manifest).unwrap()).await;
            let response=a.recv().await;
            let (size,raw)=sync_packet::chunk(&response,A.into(),19,0).unwrap();
            assert_eq!(size,raw.len());
            let manifest:Manifest=serde_json::from_slice(raw).unwrap();
            assert_eq!(manifest.mode,Mode::RulesOnly);
            assert_eq!(manifest.instance,format!("wireguard/{MESH_A}"));
            let tcp=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let udp=UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let mut syn=Vec::new();
            PacketBuilder::ipv4(A,[127,0,0,1],64).tcp(32000,tcp.local_addr().unwrap().port(),7,8192).syn().write(&mut syn,&[]).unwrap();
            a.send(&syn).await;
            a.send(&udp_packet(A,[127,0,0,1],32001,udp.local_addr().unwrap().port(),b"denied")).await;
            assert!(timeout(Duration::from_millis(250),tcp.accept()).await.is_err());
            assert!(timeout(Duration::from_millis(250),a.recv()).await.is_err());
            let mut data=[0;64];
            assert!(timeout(Duration::from_millis(250),udp.recv_from(&mut data)).await.is_err());
            b.send(&udp_packet(B,[127,0,0,1],32002,udp.local_addr().unwrap().port(),b"ordinary-control")).await;
            let (n,sender)=udp.recv_from(&mut data).await.unwrap();
            assert_eq!(&data[..n],b"ordinary-control");
            udp.send_to(b"ordinary-reply",sender).await.unwrap();
            assert!(b.recv().await.ends_with(b"ordinary-reply"));
            a.send(&udp_packet(A,B,32100,7455,b"private")).await;
            assert!(b.recv().await.ends_with(b"private"));
            b.send(&udp_packet(B,A,7455,32100,b"private-reply")).await;
            assert!(a.recv().await.ends_with(b"private-reply"));
            a.send(&udp_packet(A,B,32101,7456,b"wrong-port")).await;
            assert!(timeout(Duration::from_millis(250),b.recv()).await.is_err());
            let mut syn=Vec::new();
            PacketBuilder::ipv4(B,[127,0,0,1],64).tcp(32003,tcp.local_addr().unwrap().port(),17,8192).syn().write(&mut syn,&[]).unwrap();
            b.send(&syn).await;
            let synack=b.recv().await;
            assert!(synack.len()>=40);
            assert_eq!(synack[33]&0x12,0x12);
            assert!(!task.is_finished());
            task.abort();
        }).await.unwrap();
    }

    #[tokio::test]
    async fn private_only_bootstrap_identity_conflict_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let rows = serde_json::json!({
            (MESH_A): {
                "protocol": "wireguard",
                "name": "scoped-conflict",
                "target": "auto",
                "enabled": true,
                "secret": format!("private-only:{}", STANDARD.encode([22; 32])),
                "feed_secret": null,
                "address": "10.77.0.11",
                "private_only": true
            }
        });
        std::fs::write(
            dir.path().join("devices.json"),
            serde_json::to_vec(
                &serde_json::json!({"revision": 1, "private_namespace_reserved": true, "rows": rows}),
            )
            .unwrap(),
        )
        .unwrap();
        let policies = Arc::new(bifrost_policy::policy::Center::open(dir.path()));
        let server = Listener::bind("127.0.0.1:0".parse().unwrap(), &creds)
            .await
            .unwrap();
        let routes = Routes {
            inspection: None,
            rules: Arc::new(NoOpRulesResolver),
            dns: Arc::default(),
            policies,
            private_network: private_network::NetworkSlot::default(),
        };
        let err = server.serve(routes).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[tokio::test]
    async fn authenticated_wireguard_routes_only_allowed_sources() {
        timeout(Duration::from_secs(8), async {
            let server = Listener::bind("127.0.0.1:0".parse().unwrap(), &creds)
                .await
                .unwrap();
            let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            socket
                .connect(server.socket.local_addr().unwrap())
                .await
                .unwrap();
            let routes = Routes {
                inspection: None,
                rules: Arc::new(NoOpRulesResolver),
                dns: Arc::default(),
                policies: Arc::default(),
                private_network: private_network::NetworkSlot::default(),
            };
            let task = tokio::spawn(server.serve(routes));
            let mut client = Tunn::new(
                StaticSecret::from([22; 32]),
                PublicKey::from(&StaticSecret::from([11; 32])),
                Some([33; 32]),
                None,
                2,
                None,
            );
            let mut incoming = vec![0; 65536];
            let mut out = vec![0; 65536];
            socket.send(b"noise").await.unwrap();
            socket
                .send(&network(
                    client.format_handshake_initiation(&mut out, false),
                ))
                .await
                .unwrap();
            let n = socket.recv(&mut incoming).await.unwrap();
            let confirm = network(client.decapsulate(None, &incoming[..n], &mut out));
            socket.send(&confirm).await.unwrap();
            let target = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            for src in [[10, 31, 0, 9], SRC] {
                let mut packet = Vec::new();
                PacketBuilder::ipv4(src, [127, 0, 0, 1], 64)
                    .udp(32320, target.local_addr().unwrap().port())
                    .write(&mut packet, &src)
                    .unwrap();
                socket
                    .send(&network(client.encapsulate(&packet, &mut out)))
                    .await
                    .unwrap();
            }
            let (len, peer) = target.recv_from(&mut incoming).await.unwrap();
            assert_eq!(&incoming[..len], &SRC);
            target.send_to(b"authenticated", peer).await.unwrap();
            let n = socket.recv(&mut incoming).await.unwrap();
            let TunnResult::WriteToTunnelV4(reply, _) =
                client.decapsulate(None, &incoming[..n], &mut out)
            else {
                panic!()
            };
            assert!(reply.ends_with(b"authenticated"));
            let mut v6 = Vec::new();
            PacketBuilder::ipv6(
                "fd30::2".parse::<std::net::Ipv6Addr>().unwrap().octets(),
                std::net::Ipv6Addr::LOCALHOST.octets(),
                64,
            )
            .udp(32321, 10002)
            .write(&mut v6, b"ipv6")
            .unwrap();
            socket
                .send(&network(client.encapsulate(&v6, &mut out)))
                .await
                .unwrap();
            let mut syn = Vec::new();
            PacketBuilder::ipv4(SRC, [192, 0, 2, 33], 64)
                .tcp(31000, 8080, 55, 8192)
                .syn()
                .write(&mut syn, &[])
                .unwrap();
            socket
                .send(&network(client.encapsulate(&syn, &mut out)))
                .await
                .unwrap();
            let n = socket.recv(&mut incoming).await.unwrap();
            assert!(matches!(
                client.decapsulate(None, &incoming[..n], &mut out),
                TunnResult::WriteToTunnelV4(..)
            ));
            assert!(!task.is_finished());
            task.abort();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn wireguard_connection_expired_clears_stale_peer_and_marks_disconnected() {
        let dir = tempfile::tempdir().unwrap();
        let policies = Arc::new(bifrost_policy::policy::Center::open(dir.path()));
        let key_bytes = [7u8; 32];
        let priv_key = StaticSecret::from(key_bytes);
        let peer_pub = PublicKey::from(&StaticSecret::from([8u8; 32]));
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        policies.devices.attach(
            "wireguard",
            51820,
            bifrost_policy::policy::devices::Endpoint::Wireguard {
                public_key: STANDARD.encode(PublicKey::from(&priv_key).as_bytes()),
                reserved: vec![[10, 77, 0, 9].into()],
                private_network: false,
            },
            vec![("wg-exp".into(), String::new())],
        );
        let account = policies.devices.accounts("wireguard").pop().unwrap();
        let presence = account.wireguard_session();
        let endpoint: SocketAddr = "127.0.0.1:45678".parse().unwrap();
        presence.authenticated(endpoint);
        assert!(account.wireguard_status().online);
        let p = Peer {
            recycle: mpsc::channel(1).0,
            socket,
            tunnel: Box::new(Tunn::new(priv_key, peer_pub, None, None, 1, None)),
            allowed: vec![IpAddr::V4([10, 77, 0, 9].into())],
            user: "wg-exp".into(),
            private_network: None,
            account: account.clone(),
            ha_member: None,
            connected: None,
            presence,
            ingress: tokio::sync::watch::channel(None).0,
        };
        let mut active_peer = Some(endpoint);
        p.handle_connection_expired(&mut active_peer);
        assert!(active_peer.is_none());
        // A stale timer must not publish another disconnect.
        p.presence.authenticated(endpoint);
        p.handle_connection_expired(&mut active_peer);
        assert!(account.wireguard_status().online);
        active_peer = Some(endpoint);
        p.handle_connection_expired(&mut active_peer);
        assert!(!account.wireguard_status().online);
        let _ = policies;
    }
}
