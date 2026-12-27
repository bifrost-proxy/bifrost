//! Authenticated UDP transports. Only decoded TCP streams and UDP messages
//! enter the same rule resolver used by the other encrypted listeners.
pub(crate) mod packet;
pub(crate) mod quic;
pub(crate) mod quic_client;
pub(crate) mod wireguard;

use super::routing::{self, DatagramRouter};
use crate::{dns::DnsResolver, server::RulesResolver};
use shadowsocks::relay::socks5::Address;
use std::{collections::HashMap, hash::Hash, io, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{
    io::{copy_bidirectional_with_sizes, AsyncRead, AsyncWrite},
    net::UdpSocket,
    sync::mpsc,
    task::JoinSet,
    time::timeout,
};

const HANDSHAKE: Duration = Duration::from_secs(10);
const IDLE: Duration = Duration::from_secs(90);
const MAX_FLOWS: usize = 128;
fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

#[derive(Clone)]
pub(crate) struct Routes {
    pub(crate) inspection: Option<Arc<super::inspect::Inspector>>,
    pub(crate) rules: Arc<dyn RulesResolver>,
    pub(crate) dns: Arc<DnsResolver>,
    pub(crate) policies: Arc<bifrost_admin::policy::Center>,
    pub(crate) private_network: wireguard::private_network::NetworkSlot,
}
#[derive(Clone)]
struct Session {
    feed: bifrost_admin::policy::TuicRuleFeed,
    peer: Option<super::inspect::Peer>,
    protocol: &'static str,
    rules: Arc<dyn RulesResolver>,
    dns: Arc<DnsResolver>,
    client: SocketAddr,
    private_network: wireguard::private_network::NetworkSlot,
    private_identity: Option<(
        Arc<bifrost_admin::policy::Center>,
        bifrost_admin::policy::devices::PrivateIdentity,
    )>,
}
impl Routes {
    fn session(&self, protocol: &'static str, user: &str, client: SocketAddr) -> Session {
        let rules = routing::scoped(self.rules.clone(), self.policies.clone(), protocol, user);
        Session {
            feed: bifrost_admin::policy::TuicRuleFeed::for_protocol(
                self.policies.clone(),
                protocol,
                user,
            ),
            peer: super::inspect::peer(&self.inspection, &rules, protocol, user, client),
            protocol,
            rules,
            dns: self.dns.clone(),
            client,
            private_network: self.private_network.clone(),
            private_identity: None,
        }
    }
}
impl Session {
    fn private_bridge(&self) -> Option<wireguard::bridge::BridgeContext> {
        let (policies, identity) = self.private_identity.as_ref()?;
        wireguard::bridge::BridgeContext::from_identity(
            self.private_network.current(),
            policies,
            identity,
        )
    }

    fn set_source(&mut self, addr: SocketAddr) {
        self.client = addr;
        if let Some(peer) = &mut self.peer {
            peer.client = addr
        }
    }
    async fn tcp(
        &self,
        mut stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
        dest: Address,
        hy2: bool,
    ) -> io::Result<()> {
        if super::device::feed(&dest) {
            if hy2 {
                use tokio::io::AsyncWriteExt;
                stream.write_all(&[0, 0, 0]).await?;
                stream.flush().await?;
            }
            return timeout(HANDSHAKE, self.feed.clone().serve(stream)).await?;
        }
        if self.rules.private_network_reserved() && routing::is_private_overlay_host(&dest.host()) {
            let result = match self.private_bridge() {
                Some(bridge) => bridge.connect_tcp(&dest).await,
                None => Err(io::ErrorKind::PermissionDenied.into()),
            };
            let upstream = match result {
                Ok(upstream) => upstream,
                Err(err) => {
                    if hy2 {
                        use tokio::io::AsyncWriteExt;
                        timeout(HANDSHAKE, async {
                            stream.write_all(&[1, 0, 0]).await?;
                            stream.shutdown().await
                        })
                        .await??;
                    }
                    return Err(err);
                }
            };
            let permit = upstream.permit_token();
            let mut stream = super::private_reply_io::GuardedIo::new(stream, permit.clone());
            if hy2 {
                use tokio::io::AsyncWriteExt;
                tokio::select! { biased;
                    _ = permit.revoked() => return Err(io::ErrorKind::PermissionDenied.into()),
                    result = timeout(HANDSHAKE, async {
                        stream.write_all(&[0, 0, 0]).await?;
                        stream.flush().await
                    }) => result??,
                }
            }
            let mut upstream =
                super::meter::Stream::new(upstream, self.peer.as_ref(), &dest.host(), dest.port());
            tokio::select! {
                biased;
                _ = permit.revoked() => return Err(io::ErrorKind::PermissionDenied.into()),
                result = copy_bidirectional_with_sizes(&mut stream, &mut upstream, 64 * 1024, 64 * 1024) => { result?; }
            }
            return Ok(());
        }
        let result = routing::prepare(
            &mut stream,
            self.rules.as_ref(),
            &self.dns,
            dest,
            self.protocol,
            self.peer.as_ref(),
            hy2,
        )
        .await;
        if hy2 {
            use tokio::io::AsyncWriteExt;
            timeout(HANDSHAKE, async {
                stream.write_all(&[u8::from(result.is_err()), 0, 0]).await?;
                if result.is_err() {
                    stream.shutdown().await
                } else {
                    stream.flush().await
                }
            })
            .await??;
        }
        let (mut upstream, prefix) = match result?.start().await? {
            routing::Next::Relay(up, n) => (up, n),
            routing::Next::Inspect(http) => return http.tcp(stream).await,
        };
        // Use 128 KiB directional buffers so high-BDP QUIC streams (e.g. TUIC/HY2 uploads
        // and downloads on 50-100ms WAN paths) drain Quinn receive windows promptly
        // and emit timely MAX_STREAM_DATA updates with fewer syscall wakeups.
        let (up, down) =
            copy_bidirectional_with_sizes(&mut stream, &mut upstream, 131_072, 131_072).await?;
        tracing::debug!(
            protocol = self.protocol,
            uploaded = up + prefix,
            downloaded = down,
            "UDP tunnel TCP stream closed"
        );
        Ok(())
    }
    async fn tcp_metered(
        &self,
        stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
        dest: Address,
        hy2: bool,
        metrics: Option<bifrost_admin::vpn::quic_metrics::QuicConnectionHandle>,
    ) -> io::Result<()> {
        let Some(handle) = metrics else {
            return self.tcp(stream, dest, hy2).await;
        };
        let _stream_guard = handle.enter_stream();
        let metered = QuicMeteredStream {
            inner: stream,
            handle,
        };
        self.tcp(metered, dest, hy2).await
    }
}

struct QuicMeteredStream<S> {
    inner: S,
    handle: bifrost_admin::vpn::quic_metrics::QuicConnectionHandle,
}

impl<S: AsyncRead + Unpin> AsyncRead for QuicMeteredStream<S> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        let before = buf.filled().len();
        let res = std::pin::Pin::new(&mut self.inner).poll_read(cx, buf);
        let read = buf.filled().len().saturating_sub(before);
        if read > 0 {
            self.handle.add_payload_bytes(read as u64, 0);
        }
        res
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for QuicMeteredStream<S> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        let res = std::pin::Pin::new(&mut self.inner).poll_write(cx, buf);
        if let std::task::Poll::Ready(Ok(n)) = &res {
            if *n > 0 {
                self.handle.add_payload_bytes(0, *n as u64);
            }
        }
        res
    }
    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

type Message = (Address, Vec<u8>);
type FlowReply = (Address, Vec<u8>, Option<wireguard::bridge::BridgePermit>);
type Sender = mpsc::Sender<Vec<u8>>;
// Key by association *and* original destination. A rewrite must not change
// the address used for the reverse path (notably the WireGuard IP tuple).
struct Flows<K> {
    map: HashMap<(K, Address), Sender>,
    tasks: JoinSet<io::Result<()>>,
    tx: mpsc::Sender<(K, FlowReply)>,
    rx: mpsc::Receiver<(K, FlowReply)>,
}
impl<K: Copy + Eq + Hash + Send + 'static> Flows<K> {
    fn new() -> Self {
        let (tx, rx) = mpsc::channel(256);
        Self {
            map: HashMap::new(),
            tasks: JoinSet::new(),
            tx,
            rx,
        }
    }
    fn remove(&mut self, key: K) {
        self.map.retain(|(id, _), _| *id != key);
    }
    fn active_len(&self) -> u32 {
        self.tasks.len().min(u32::MAX as usize) as u32
    }
    /// Returns `true` if the datagram was accepted, `false` if dropped due to queue overflow or flow cap.
    fn forward(&mut self, s: &Session, key: K, addr: Address, data: Vec<u8>) -> bool {
        while let Some(result) = self.tasks.try_join_next() {
            if !matches!(result, Ok(Ok(()))) {
                tracing::debug!(protocol = s.protocol, "UDP flow stopped");
            }
        }
        let tuple = (key, addr.clone());
        if let Some(tx) = self.map.get(&tuple).filter(|tx| !tx.is_closed()) {
            return tx.try_send(data).is_ok();
        }
        self.map.retain(|_, tx| !tx.is_closed());
        if self.tasks.len() >= MAX_FLOWS {
            return false;
        }
        let (tx, rx) = mpsc::channel(64);
        let accepted = tx.try_send(data).is_ok();
        self.map.insert(tuple, tx);
        self.tasks
            .spawn(relay(s.clone(), key, addr, rx, self.tx.clone()));
        accepted
    }
}

async fn relay<K: Copy>(
    s: Session,
    key: K,
    addr: Address,
    mut input: mpsc::Receiver<Vec<u8>>,
    tx: mpsc::Sender<(K, FlowReply)>,
) -> io::Result<()> {
    if s.rules.private_network_reserved() && routing::is_private_overlay_host(&addr.host()) {
        let mut bridge = s
            .private_bridge()
            .ok_or(io::ErrorKind::PermissionDenied)?
            .open_udp(&addr)?;
        let meter = s.peer.as_ref().map(|peer| {
            peer.flow(
                &addr.host(),
                bifrost_admin::usage::Transport::Udp(addr.port()),
            )
        });
        loop {
            tokio::select! {
                data = input.recv() => {
                    let Some(data) = data else { return Ok(()); };
                    let size = data.len() as u64;
                    if bridge.send(data) {
                        if let Some(meter) = &meter { meter.add(size, 0); }
                    }
                }
                data = bridge.recv() => {
                    let Some(data) = data else { return Ok(()); };
                    let permit = bridge.permit_token();
                    if !permit.permitted() { return Ok(()); }
                    let size = data.len() as u64;
                    if tokio::select! {
                        result = tx.send((key, (addr.clone(), data, Some(permit.clone())))) => result.is_err(),
                        _ = permit.revoked() => true,
                    } { return Ok(()); }
                    if let Some(meter) = &meter { meter.add(0, size); }
                }
                _ = tokio::time::sleep(IDLE) => return Ok(()),
            }
        }
    }
    let mut router = DatagramRouter::new().with_peer(s.peer.clone());
    let mut direct: Option<(Address, UdpSocket, Option<bifrost_admin::usage::Meter>)> = None;
    let mut buf = vec![0; 65535];
    loop {
        let receive = async {
            match &direct {
                Some((_, sock, meter)) => {
                    let n = sock.recv(&mut buf).await?;
                    if let Some(m) = meter {
                        m.add(0, n as u64);
                    }
                    Ok::<_, io::Error>(n)
                }
                None => std::future::pending().await,
            }
        };
        let data = tokio::select! {
            data = input.recv() => {
                let Some(data) = data else { return Ok(()) };
                let route = router.direct(s.rules.as_ref(), &s.dns, s.client, addr.clone(), &data);
                let Some((dst, held)) = timeout(HANDSHAKE, route).await?? else { continue };
                if direct.as_ref().is_none_or(|(old, ..)| old != &dst) {
                    let peer = timeout(HANDSHAKE, super::trojan::resolve(dst.clone())).await??;
                    let bind = if peer.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
                    let socket = UdpSocket::bind(bind).await?;
                    socket.connect(peer).await?;
                    direct = Some((dst, socket,router.direct_meter()));
                }
                let (_,sock,meter) = direct.as_ref().ok_or_else(invalid)?;
                for packet in held.iter().chain(std::iter::once(&data)) {
                    let n=sock.send(packet).await?;
                    if let Some(m)=meter{m.add(n as u64,0);}
                }
                continue;
            }
            result = receive => buf[..result?].to_vec(),
            Some((_, data)) = router.replies.recv() => {
                // Keep the bounded QUIC sender backpressured all the way
                // through the outer transport queue during large downloads.
                if tx.send((key, (addr.clone(), data, None))).await.is_err() {
                    return Ok(());
                }
                continue;
            }
            _ = tokio::time::sleep(IDLE) => return Ok(()),
        };
        let _ = tx.try_send((key, (addr.clone(), data, None)));
    }
}
