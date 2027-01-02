//! Authenticated UDP transports. Only decoded TCP streams and UDP messages
//! enter the same rule resolver used by the other encrypted listeners.
pub(crate) mod packet;
pub(crate) mod quic;
pub(crate) mod quic_client;
pub(crate) mod wireguard;

// Linux silently clamps SO_RCVBUF at rmem_max. A shared gateway can
// lose a quiet peer's SYN before the per-peer scheduler ever sees it.
// Only use an already privileged process's per-socket allowance. Never
// change sysctls or request more than the configured/default burst budget.
#[cfg(target_os = "linux")]
pub fn receive_headroom(socket: &impl std::os::fd::AsFd, requested: usize) {
    use nix::sys::socket::{setsockopt, sockopt::RcvBufForce};
    let bytes = requested.min(4 * 1024 * 1024);
    if socket2::SockRef::from(socket)
        .recv_buffer_size()
        .is_ok_and(|size| size < bytes * 2)
    {
        if let Err(error) = setsockopt(socket, RcvBufForce, &bytes) {
            tracing::debug!(%error, "VPN UDP receive buffer remains OS limited");
        }
    }
}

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
const MAX_FLOWS: usize = 128;
fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

#[derive(Clone)]
pub(crate) struct Routes {
    pub(crate) inspection: Option<Arc<super::inspect::Inspector>>,
    pub(crate) rules: Arc<dyn RulesResolver>,
    pub(crate) dns: Arc<DnsResolver>,
    pub(crate) policies: Arc<bifrost_policy::policy::Center>,
    pub(crate) private_network: wireguard::private_network::NetworkSlot,
}
#[derive(Clone)]
struct Session {
    feed: bifrost_policy::policy::TuicRuleFeed,
    peer: Option<super::inspect::Peer>,
    protocol: &'static str,
    rules: Arc<dyn RulesResolver>,
    dns: Arc<DnsResolver>,
    client: SocketAddr,
    private_network: wireguard::private_network::NetworkSlot,
    private_identity: Option<(
        Arc<bifrost_policy::policy::Center>,
        bifrost_policy::policy::devices::PrivateIdentity,
    )>,
}
impl Routes {
    fn session(&self, protocol: &'static str, user: &str, client: SocketAddr) -> Session {
        let rules = routing::scoped(self.rules.clone(), self.policies.clone(), protocol, user);
        Session {
            feed: bifrost_policy::policy::TuicRuleFeed::for_protocol(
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
        metrics: Option<bifrost_vpn_control::quic_metrics::QuicConnectionHandle>,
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
    handle: bifrost_vpn_control::quic_metrics::QuicConnectionHandle,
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
mod flows;
use flows::Flows;
type ReplyQueue<K> = mpsc::Sender<(tokio::task::Id, K, FlowReply)>;

fn bind_relay_udp(peer: SocketAddr, buffer_bytes: u32) -> io::Result<UdpSocket> {
    let bind: SocketAddr = if peer.is_ipv4() {
        "0.0.0.0:0".parse().expect("valid IPv4 bind")
    } else {
        "[::]:0".parse().expect("valid IPv6 bind")
    };
    let std_sock = quic::socket::bind_tuned_udp(bind, buffer_bytes)?;
    std_sock.set_nonblocking(true)?;
    UdpSocket::from_std(std_sock)
}

fn relay_idle_timeout(peer: Option<SocketAddr>, tuning: bifrost_storage::TunnelTuning) -> Duration {
    let secs = if peer.is_some_and(|p| p.ip().is_loopback()) {
        tuning.udp_relay_loopback_idle_timeout_secs
    } else {
        tuning.udp_relay_idle_timeout_secs
    };
    Duration::from_secs(secs.into())
}

async fn relay<K: Copy>(
    s: Session,
    key: K,
    addr: Address,
    mut input: mpsc::Receiver<Vec<u8>>,
    tx: ReplyQueue<K>,
    tuning: bifrost_storage::TunnelTuning,
) -> io::Result<()> {
    if s.rules.private_network_reserved() && routing::is_private_overlay_host(&addr.host()) {
        let mut bridge = s
            .private_bridge()
            .ok_or(io::ErrorKind::PermissionDenied)?
            .open_udp(&addr)?;
        let meter = s.peer.as_ref().map(|peer| {
            peer.flow(
                &addr.host(),
                bifrost_traffic::usage::Transport::Udp(addr.port()),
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
                        result = tx.send((tokio::task::id(), key, (addr.clone(), data, Some(permit.clone())))) => result.is_err(),
                        _ = permit.revoked() => true,
                    } { return Ok(()); }
                    if let Some(meter) = &meter { meter.add(0, size); }
                }
                _ = tokio::time::sleep(Duration::from_secs(tuning.udp_relay_idle_timeout_secs.into())) => return Ok(()),
            }
        }
    }
    let mut router = DatagramRouter::new().with_peer(s.peer.clone());
    let mut direct: Option<(
        Address,
        UdpSocket,
        Option<bifrost_traffic::usage::Meter>,
        SocketAddr,
    )> = None;
    let mut buf = vec![0; 65535];
    loop {
        let idle = relay_idle_timeout(direct.as_ref().map(|(_, _, _, peer)| *peer), tuning);
        let receive = async {
            match &direct {
                Some((_, sock, meter, _)) => {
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
                    let socket = bind_relay_udp(peer, tuning.udp_relay_socket_buffer_bytes)?;
                    socket.connect(peer).await?;
                    direct = Some((dst, socket, router.direct_meter(), peer));
                }
                let (_, sock, meter, _) = direct.as_ref().ok_or_else(invalid)?;
                for packet in held.iter().chain(std::iter::once(&data)) {
                    let n = sock.send(packet).await?;
                    if let Some(m) = meter {
                        m.add(n as u64, 0);
                    }
                }
                continue;
            }
            result = receive => buf[..result?].to_vec(),
            Some((_, data)) = router.replies.recv() => {
                // Keep the bounded QUIC sender backpressured all the way
                // through the outer transport queue during large downloads.
                if tx.send((tokio::task::id(), key, (addr.clone(), data, None))).await.is_err() {
                    return Ok(());
                }
                continue;
            }
            _ = tokio::time::sleep(idle) => return Ok(()),
        };
        tokio::select! {
            result = tx.send((tokio::task::id(), key, (addr.clone(), data, None))) => {
                if result.is_err() {
                    return Ok(());
                }
            }
            _ = tokio::time::sleep(idle) => return Ok(()),
        }
    }
}

#[cfg(test)]
mod relay_tuning_tests {
    use super::*;

    #[test]
    fn relay_idle_timeout_distinguishes_loopback_and_public_peers() {
        let tuning = bifrost_storage::TunnelTuning {
            udp_relay_idle_timeout_secs: 60,
            udp_relay_loopback_idle_timeout_secs: 360,
            ..Default::default()
        };
        assert_eq!(
            relay_idle_timeout(Some("127.0.0.1:51820".parse().unwrap()), tuning),
            Duration::from_secs(360)
        );
        assert_eq!(
            relay_idle_timeout(Some("[::1]:51820".parse().unwrap()), tuning),
            Duration::from_secs(360)
        );
        assert_eq!(
            relay_idle_timeout(Some("1.1.1.1:443".parse().unwrap()), tuning),
            Duration::from_secs(60)
        );
        assert_eq!(relay_idle_timeout(None, tuning), Duration::from_secs(60));
    }

    #[tokio::test]
    async fn bind_relay_udp_applies_enlarged_socket_buffers() {
        let peer: SocketAddr = "127.0.0.1:51820".parse().unwrap();
        let sock = bind_relay_udp(peer, 2 * 1024 * 1024).unwrap();
        let sock_ref = socket2::SockRef::from(&sock);
        let rcv = sock_ref.recv_buffer_size().unwrap();
        let snd = sock_ref.send_buffer_size().unwrap();
        assert!(rcv >= 65_536, "unexpected small relay SO_RCVBUF: {rcv}");
        assert!(snd >= 65_536, "unexpected small relay SO_SNDBUF: {snd}");
    }
}
