//! Transport engine for an authenticated private-overlay proxy bridge.
//!
//! This module has no OS sockets, route selection, DNS, peer discovery or
//! authority of its own. The caller must allocate one unique gateway tuple,
//! resolve its authenticated device identity and ACL, and fence the packet
//! registry before passing packets here. TCP peer state belongs to smoltcp,
//! not the ingress proxy. Do not reconnect or replay an application stream.
use netstack_smoltcp::smoltcp::{
    iface::{Config, Interface, SocketSet},
    phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken},
    socket::tcp,
    time::{Duration as StackDuration, Instant as StackInstant},
    wire::{HardwareAddress, IpAddress, IpCidr, IpProtocol, Ipv4Packet, TcpPacket, UdpPacket},
};
use std::{
    collections::VecDeque,
    future::poll_fn,
    io::{self, ErrorKind},
    net::{Ipv4Addr, SocketAddrV4},
    task::Poll,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::{mpsc, oneshot, watch},
    time::{self, Instant},
};

const GATEWAY: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 1);
pub(super) const FIRST_BRIDGE_PORT: u16 = 49152;
const MTU: usize = 1280;
const MAX_DATAGRAM: usize = MTU - 20 - 8;
const TX_QUEUE: usize = 32;
const TCP_BUFFER: usize = 64 * 1024;
const APP_CHUNK: usize = 16 * 1024;
const MIN_POLL: Duration = Duration::from_millis(1);
const MAX_POLL: Duration = Duration::from_secs(1);

/// The caller allocates a dedicated NAT source port in the gateway namespace.
/// A source port must not collide with another flow; quarantine it after
/// closure to prevent old packets from being delivered to a later session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct BridgeTuple {
    source: SocketAddrV4,
    target: SocketAddrV4,
}
impl BridgeTuple {
    pub(super) fn new(source_port: u16, target: SocketAddrV4) -> io::Result<Self> {
        let ip = target.ip().octets();
        if source_port < FIRST_BRIDGE_PORT
            || target.port() == 0
            || ip[..3] != [10, 77, 0]
            || !(2..=254).contains(&ip[3])
        {
            return Err(ErrorKind::InvalidInput.into());
        }
        Ok(Self {
            source: SocketAddrV4::new(GATEWAY, source_port),
            target,
        })
    }

    #[cfg(test)]
    pub(super) fn source(self) -> SocketAddrV4 {
        self.source
    }
    #[cfg(test)]
    pub(super) fn target(self) -> SocketAddrV4 {
        self.target
    }

    /// Packet registry must also verify the authenticated peer generation.
    /// This is only the transport-side strict IPv4/transport tuple gate.
    pub(super) fn accepts(self, bytes: &[u8], protocol: IpProtocol) -> bool {
        self.checked_packet(bytes, protocol, true).is_some()
    }

    fn checked_packet(
        self,
        bytes: &[u8],
        protocol: IpProtocol,
        inbound: bool,
    ) -> Option<Ipv4Packet<&[u8]>> {
        if bytes.len() < 20 || bytes.len() > MTU || bytes[0] != 0x45 {
            return None;
        }
        let ip = Ipv4Packet::new_checked(bytes).ok()?;
        let (src, dst) = if inbound {
            (self.target, self.source)
        } else {
            (self.source, self.target)
        };
        if ip.total_len() as usize != bytes.len()
            || bytes[6] & 0xbf != 0
            || bytes[7] != 0
            || ip.hop_limit() == 0
            || ip.next_header() != protocol
            || ip.src_addr() != *src.ip()
            || ip.dst_addr() != *dst.ip()
            || !ip.verify_checksum()
        {
            return None;
        }
        let src_ip = IpAddress::Ipv4(*src.ip());
        let dst_ip = IpAddress::Ipv4(*dst.ip());
        let valid = match protocol {
            IpProtocol::Tcp => {
                let tcp = TcpPacket::new_checked(ip.payload()).ok()?;
                tcp.src_port() == src.port()
                    && tcp.dst_port() == dst.port()
                    && tcp.verify_checksum(&src_ip, &dst_ip)
            }
            IpProtocol::Udp => {
                let udp = UdpPacket::new_checked(ip.payload()).ok()?;
                // A zero checksum is valid for IPv4 UDP; smoltcp's generic
                // verify_checksum is strict, so treat the absent checksum
                // explicitly. Never allow a nonzero invalid checksum.
                udp.src_port() == src.port()
                    && udp.dst_port() == dst.port()
                    && udp.len() as usize == ip.payload().len()
                    && (udp.checksum() == 0 || udp.verify_checksum(&src_ip, &dst_ip))
            }
            _ => false,
        };
        valid.then_some(ip)
    }

    pub(super) fn udp_packet(self, payload: &[u8]) -> io::Result<Vec<u8>> {
        if payload.len() > MAX_DATAGRAM {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut packet = Vec::with_capacity(28 + payload.len());
        etherparse::PacketBuilder::ipv4(self.source.ip().octets(), self.target.ip().octets(), 64)
            .udp(self.source.port(), self.target.port())
            .write(&mut packet, payload)
            .map_err(|_| io::Error::from(ErrorKind::InvalidData))?;
        Ok(packet)
    }

    pub(super) fn udp_payload(self, packet: &[u8]) -> Option<&[u8]> {
        let ip = self.checked_packet(packet, IpProtocol::Udp, true)?;
        Some(&ip.into_inner()[28..])
    }
}

/// No process/network side effects. Input is already demultiplexed to the
/// authenticated peer generation; output must pass the authoritative registry
/// fence again immediately before encryption and send.
pub(super) struct PacketIo {
    pub(super) incoming: mpsc::Receiver<Vec<u8>>,
    pub(super) outgoing: mpsc::Sender<Vec<u8>>,
}

#[derive(Clone, Copy)]
pub(super) struct TcpLimits {
    pub(super) connect_timeout: Duration,
    pub(super) idle_timeout: Duration,
    pub(super) close_timeout: Duration,
}
impl Default for TcpLimits {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(7200),
            close_timeout: Duration::from_secs(30),
        }
    }
}
impl TcpLimits {
    fn valid(self) -> bool {
        !self.connect_timeout.is_zero()
            && self.connect_timeout <= Duration::from_secs(60)
            && !self.idle_timeout.is_zero()
            && self.idle_timeout <= Duration::from_secs(86400)
            && !self.close_timeout.is_zero()
            && self.close_timeout <= Duration::from_secs(120)
    }
}

#[derive(Default)]
struct PacketDevice {
    incoming: Option<Vec<u8>>,
    outgoing: VecDeque<Vec<u8>>,
}
struct ReadPacket(Vec<u8>);
impl RxToken for ReadPacket {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}
struct WritePacket<'a>(&'a mut VecDeque<Vec<u8>>);
impl TxToken for WritePacket<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        // MTU is advertised to smoltcp. It decides segmentation, retransmit,
        // and congestion control. Do not emit a malformed oversized frame.
        let mut packet = vec![0; len];
        let result = f(&mut packet);
        if len <= MTU {
            self.0.push_back(packet);
        }
        result
    }
}
impl Device for PacketDevice {
    type RxToken<'a> = ReadPacket;
    type TxToken<'a> = WritePacket<'a>;
    fn receive(&mut self, _: StackInstant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        // Preserve input until there is space for its immediate TCP ACK.
        if self.outgoing.len() >= TX_QUEUE {
            return None;
        }
        Some((
            ReadPacket(self.incoming.take()?),
            WritePacket(&mut self.outgoing),
        ))
    }
    fn transmit(&mut self, _: StackInstant) -> Option<Self::TxToken<'_>> {
        (self.outgoing.len() < TX_QUEUE).then_some(WritePacket(&mut self.outgoing))
    }
    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = MTU;
        caps
    }
}

fn interface(device: &mut PacketDevice, ip: Ipv4Addr, seed: u64) -> Interface {
    let mut config = Config::new(HardwareAddress::Ip);
    config.random_seed = seed;
    let mut iface = Interface::new(config, device, StackInstant::now());
    // Exactly the private subnet; no default route is added.
    iface.update_ip_addrs(|addresses| {
        addresses
            .push(IpCidr::new(IpAddress::Ipv4(ip), 24))
            .expect("one IPv4 interface address");
    });
    iface
}
fn tcp_socket() -> tcp::Socket<'static> {
    let mut socket = tcp::Socket::new(
        tcp::SocketBuffer::new(vec![0; TCP_BUFFER]),
        tcp::SocketBuffer::new(vec![0; TCP_BUFFER]),
    );
    // Interactive Sill/control channels should not wait on Nagle. The
    // reliable transport still carries ACKs and retransmits in smoltcp.
    socket.set_nagle_enabled(false);
    socket
}

fn authorized(stop: &watch::Receiver<bool>, permit: &impl Fn() -> bool) -> io::Result<()> {
    if *stop.borrow() || stop.has_changed().is_err() || !permit() {
        return Err(ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

/// Drive one new TCP connection. `ready` is signaled only once smoltcp reaches
/// ESTABLISHED (or CLOSE-WAIT), not just after sending a SYN. No application
/// bytes are read before the handshake. The caller should await this signal
/// before reporting success through HY2/TUIC/etc. Dropping the signal receiver
/// before the handshake cancels the driver. A closed authority watch cancels
/// the driver; no pending packets are replayed or retried across flows.
///
/// The caller provides CSPRNG `seed` per connection and a generation-aware
/// `permit` callback. This callback is an early check, NOT the final packet
/// authorization: the caller still must validate identity at the registry
/// boundary when receiving/queueing/transmitting. `stream` is usually an
/// internal bounded duplex stream, returned to the existing ingress relay.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_tcp<S, F>(
    tuple: BridgeTuple,
    packets: PacketIo,
    stream: S,
    ready: oneshot::Sender<io::Result<()>>,
    stop: watch::Receiver<bool>,
    permit: F,
    seed: u64,
    limits: TcpLimits,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: Fn() -> bool,
{
    let mut ready = Some(ready);
    let result = drive_tcp(
        tuple, packets, stream, &mut ready, stop, permit, seed, limits,
    )
    .await;
    if let Some(sender) = ready {
        let status = match &result {
            Ok(()) => Err(ErrorKind::ConnectionAborted.into()),
            Err(e) => Err(io::Error::new(e.kind(), e.to_string())),
        };
        let _ = sender.send(status);
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn drive_tcp<S, F>(
    tuple: BridgeTuple,
    mut packets: PacketIo,
    stream: S,
    ready: &mut Option<oneshot::Sender<io::Result<()>>>,
    mut stop: watch::Receiver<bool>,
    permit: F,
    seed: u64,
    limits: TcpLimits,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: Fn() -> bool,
{
    if !limits.valid() {
        return Err(ErrorKind::InvalidInput.into());
    }
    authorized(&stop, &permit)?;
    let mut device = PacketDevice::default();
    let mut iface = interface(&mut device, GATEWAY, seed);
    let mut sockets = SocketSet::new(vec![]);
    let handle = sockets.add(tcp_socket());
    sockets
        .get_mut::<tcp::Socket>(handle)
        .connect(
            iface.context(),
            (IpAddress::Ipv4(*tuple.target.ip()), tuple.target.port()),
            tuple.source.port(),
        )
        .map_err(|_| io::Error::from(ErrorKind::InvalidInput))?;
    let (mut app_read, mut app_write) = tokio::io::split(stream);
    let mut upload = vec![0; APP_CHUNK];
    let mut upload_offset = 0;
    let mut upload_len = 0;
    let mut download = vec![0; APP_CHUNK];
    let mut download_offset = 0;
    let mut download_len = 0;
    let mut local_eof = false;
    let mut local_fin = false;
    let mut remote_eof = false;
    let mut app_shutdown = false;
    let mut clean_closed = false;
    let mut close_deadline = None;
    let start = Instant::now();
    let mut last_progress = start;

    loop {
        authorized(&stop, &permit)?;
        let current = Instant::now();
        if ready.is_some() && current.duration_since(start) >= limits.connect_timeout {
            return Err(ErrorKind::TimedOut.into());
        }
        if ready.is_none() && current.duration_since(last_progress) >= limits.idle_timeout {
            return Err(ErrorKind::TimedOut.into());
        }
        let timestamp = StackInstant::now();
        let previous_state = sockets.get::<tcp::Socket>(handle).state();
        let input_reset = device.incoming.as_ref().is_some_and(|bytes| {
            tuple
                .checked_packet(bytes, IpProtocol::Tcp, true)
                .and_then(|ip| TcpPacket::new_checked(&ip.into_inner()[20..]).ok())
                .is_some_and(|tcp| tcp.rst())
        });
        iface.poll(timestamp, &mut device, &mut sockets);
        let socket = sockets.get_mut::<tcp::Socket>(handle);
        if let Some(sender) = ready.as_ref() {
            if sender.is_closed() {
                return Err(ErrorKind::ConnectionAborted.into());
            }
            if socket.may_send() {
                authorized(&stop, &permit)?;
                if ready.take().expect("present").send(Ok(())).is_err() {
                    return Err(ErrorKind::ConnectionAborted.into());
                }
                last_progress = current;
            } else if socket.state() == tcp::State::Closed {
                return Err(ErrorKind::ConnectionRefused.into());
            }
        }
        let connected = ready.is_none();
        if connected {
            // A reset is not a clean half-close. Don't silently discard a
            // pending request or claim that it was delivered.
            clean_closed |= socket.state() == tcp::State::TimeWait
                || (socket.state() == tcp::State::Closed
                    && previous_state == tcp::State::LastAck
                    && !input_reset);
            if socket.state() == tcp::State::Closed && !clean_closed {
                return Err(ErrorKind::ConnectionReset.into());
            }
            if upload_offset < upload_len && socket.can_send() {
                let n = socket
                    .send_slice(&upload[upload_offset..upload_len])
                    .map_err(|_| io::Error::from(ErrorKind::ConnectionReset))?;
                upload_offset += n;
                if n > 0 {
                    last_progress = current;
                }
            }
            if local_eof && upload_offset == upload_len && !local_fin && socket.may_send() {
                socket.close();
                local_fin = true;
            }
            if download_offset == download_len && socket.can_recv() {
                download_len = socket
                    .recv_slice(&mut download)
                    .map_err(|_| io::Error::from(ErrorKind::ConnectionReset))?;
                download_offset = 0;
                if download_len > 0 {
                    last_progress = current;
                }
            }
            remote_eof |= !socket.may_recv();
            // Both halves can close independently. Set a bounded final drain
            // deadline only once both application and peer have finished.
            if local_fin && remote_eof {
                close_deadline.get_or_insert(current + limits.close_timeout);
            }
            if close_deadline.is_some_and(|end| current >= end) {
                return Err(ErrorKind::TimedOut.into());
            }
        }
        let can_read = connected
            && !local_eof
            && !local_fin
            && upload_offset == upload_len
            && socket.can_send();
        let can_write = download_offset < download_len;
        let shutdown_needed = connected && remote_eof && !can_write && !app_shutdown;
        // Any queued FIN/ACK is sent before the driver can finish. The caller
        // must maintain TIME-WAIT quarantine before reusing the NAT tuple.
        if clean_closed && local_fin && remote_eof && app_shutdown && device.outgoing.is_empty() {
            return Ok(());
        }
        let delay = iface
            .poll_delay(StackInstant::now(), &sockets)
            .map_or(MAX_POLL, |duration: StackDuration| {
                Duration::from_millis(duration.total_millis())
            })
            .clamp(MIN_POLL, MAX_POLL);
        let idle_deadline = if connected {
            last_progress + limits.idle_timeout
        } else {
            start + limits.connect_timeout
        };
        let next = (current + delay)
            .min(idle_deadline)
            .min(close_deadline.unwrap_or(idle_deadline));
        let timer = time::sleep_until(next);
        tokio::pin!(timer);
        // No biased I/O order: an authenticated but noisy peer must not
        // starve local writes/read progress. Every branch validates its
        // authority, and app I/O validates it again on EACH poll.
        let check_stop = stop.clone();
        tokio::select! {
            changed = stop.changed() => {
                changed.map_err(|_| io::Error::from(ErrorKind::PermissionDenied))?;
                authorized(&stop, &permit)?;
            }
            permit_out = packets.outgoing.reserve(), if !device.outgoing.is_empty() => {
                authorized(&stop, &permit)?;
                let permit_out = permit_out.map_err(|_| io::Error::from(ErrorKind::BrokenPipe))?;
                let frame = device.outgoing.pop_front().expect("guarded");
                if tuple.checked_packet(&frame, IpProtocol::Tcp, false).is_none() {
                    return Err(ErrorKind::InvalidData.into());
                }
                permit_out.send(frame);
            }
            packet = packets.incoming.recv(), if device.incoming.is_none() => {
                authorized(&stop, &permit)?;
                let packet = packet.ok_or(ErrorKind::BrokenPipe)?;
                if tuple.accepts(&packet, IpProtocol::Tcp) {
                    device.incoming = Some(packet);
                }
            }
            result = poll_fn(|cx| {
                if let Err(error) = authorized(&check_stop, &permit) { return Poll::Ready(Err(error)); }
                if can_write {
                    std::pin::Pin::new(&mut app_write).poll_write(cx, &download[download_offset..download_len]).map(|r| r.map(Some))
                } else {
                    std::pin::Pin::new(&mut app_write).poll_shutdown(cx).map(|r| r.map(|_| None))
                }
            }), if can_write || shutdown_needed => {
                authorized(&stop, &permit)?;
                if let Some(n) = result? {
                    if n == 0 { return Err(ErrorKind::WriteZero.into()); }
                    download_offset += n;
                    last_progress = Instant::now();
                } else {
                    app_shutdown = true;
                }
            }
            read = poll_fn(|cx| {
                if let Err(error) = authorized(&check_stop, &permit) { return Poll::Ready(Err(error)); }
                let mut buffer = ReadBuf::new(&mut upload);
                std::pin::Pin::new(&mut app_read).poll_read(cx, &mut buffer).map(|r| r.map(|_| buffer.filled().len()))
            }), if can_read => {
                authorized(&stop, &permit)?;
                upload_len = read?;
                upload_offset = 0;
                if upload_len == 0 { local_eof = true; }
                else { last_progress = Instant::now(); }
            }
            _ = &mut timer => {}
        }
    }
}

/// One bounded UDP association; zero-length datagrams are preserved, each
/// payload goes into exactly one IPv4 packet. The authority registry owns
/// flow lifetime, source-port allocation, and generation fences. This helper
/// never accepts an arbitrary source address or changes the target.
pub(super) async fn run_udp<F: Fn() -> bool>(
    tuple: BridgeTuple,
    mut packets: PacketIo,
    mut app_input: mpsc::Receiver<Vec<u8>>,
    app_output: mpsc::Sender<Vec<u8>>,
    mut stop: watch::Receiver<bool>,
    permit: F,
    idle_timeout: Duration,
) -> io::Result<()> {
    if idle_timeout.is_zero() || idle_timeout > Duration::from_secs(86400) {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut upload = None;
    let mut download = None;
    let mut deadline = Instant::now() + idle_timeout;
    loop {
        authorized(&stop, &permit)?;
        if Instant::now() >= deadline {
            return Err(ErrorKind::TimedOut.into());
        }
        tokio::select! {
            changed = stop.changed() => {
                changed.map_err(|_| io::Error::from(ErrorKind::PermissionDenied))?;
                authorized(&stop, &permit)?;
            }
            slot = packets.outgoing.reserve(), if upload.is_some() => {
                authorized(&stop, &permit)?;
                slot.map_err(|_| io::Error::from(ErrorKind::BrokenPipe))?.send(upload.take().expect("guarded"));
                deadline = Instant::now() + idle_timeout;
            }
            slot = app_output.reserve(), if download.is_some() => {
                authorized(&stop, &permit)?;
                slot.map_err(|_| io::Error::from(ErrorKind::BrokenPipe))?.send(download.take().expect("guarded"));
                deadline = Instant::now() + idle_timeout;
            }
            payload = app_input.recv(), if upload.is_none() => {
                let Some(payload) = payload else { return Ok(()) };
                authorized(&stop, &permit)?;
                // A too-large UDP datagram cannot fit the private MTU. Drop
                // it like any other UDP loss; never fragment or truncate.
                if payload.len() <= MAX_DATAGRAM {
                    upload = Some(tuple.udp_packet(&payload)?);
                }
            }
            packet = packets.incoming.recv(), if download.is_none() => {
                authorized(&stop, &permit)?;
                let packet = packet.ok_or(ErrorKind::BrokenPipe)?;
                if let Some(payload) = tuple.udp_payload(&packet) {
                    download = Some(payload.to_vec());
                }
            }
            _ = time::sleep_until(deadline) => return Err(ErrorKind::TimedOut.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn tuple() -> BridgeTuple {
        BridgeTuple::new(FIRST_BRIDGE_PORT + 9, "10.77.0.2:7455".parse().unwrap()).unwrap()
    }
    fn udp_reply(src: SocketAddrV4, dst: SocketAddrV4, payload: &[u8]) -> Vec<u8> {
        let mut packet = vec![];
        etherparse::PacketBuilder::ipv4(src.ip().octets(), dst.ip().octets(), 64)
            .udp(src.port(), dst.port())
            .write(&mut packet, payload)
            .unwrap();
        packet
    }
    fn packet_pair() -> (PacketIo, PacketIo) {
        let (left_tx, right_rx) = mpsc::channel(128);
        let (right_tx, left_rx) = mpsc::channel(128);
        (
            PacketIo {
                incoming: left_rx,
                outgoing: left_tx,
            },
            PacketIo {
                incoming: right_rx,
                outgoing: right_tx,
            },
        )
    }

    #[test]
    fn strict_udp_tuple_and_mtu() {
        for target in [
            "127.0.0.1:1",
            "10.77.0.1:53",
            "10.77.0.255:8",
            "10.77.1.2:3",
            "10.77.0.2:0",
        ] {
            assert!(
                BridgeTuple::new(49152, target.parse().unwrap()).is_err(),
                "{target}"
            );
        }
        assert!(BridgeTuple::new(53, "10.77.0.2:1".parse().unwrap()).is_err());
        let t = tuple();
        let response = udp_reply(t.target(), t.source(), b"reply");
        assert_eq!(t.udp_payload(&response), Some(b"reply".as_slice()));
        assert!(!t.accepts(&response, IpProtocol::Tcp));
        let spoof = udp_reply("10.77.0.3:7455".parse().unwrap(), t.source(), b"forged");
        assert!(t.udp_payload(&spoof).is_none());
        let wrong_port = udp_reply("10.77.0.2:7456".parse().unwrap(), t.source(), b"forged");
        assert!(t.udp_payload(&wrong_port).is_none());
        let mut bad_checksum = response.clone();
        *bad_checksum.last_mut().unwrap() ^= 1;
        assert!(t.udp_payload(&bad_checksum).is_none());
        let mut bad_length = response.clone();
        bad_length.push(0);
        assert!(t.udp_payload(&bad_length).is_none());
        let mut fragment = response.clone();
        fragment[6] |= 0x20;
        assert!(t.udp_payload(&fragment).is_none());
        let mut no_udp_checksum = response.clone();
        no_udp_checksum[26..28].fill(0);
        assert_eq!(t.udp_payload(&no_udp_checksum), Some(b"reply".as_slice()));
        assert_eq!(t.udp_packet(&vec![1; MAX_DATAGRAM]).unwrap().len(), MTU);
        assert!(t.udp_packet(&vec![1; MAX_DATAGRAM + 1]).is_err());
        // The gateway may send but must not accept the gateway's own packet
        // as a reply from the remote encrypted peer.
        assert!(!t.accepts(&t.udp_packet(b"outbound").unwrap(), IpProtocol::Udp));
    }

    #[tokio::test]
    async fn udp_association_preserves_datagrams_and_cancels() {
        time::timeout(Duration::from_secs(2), async {
            let t = tuple();
            let (bridge_packets, mut peer_packets) = packet_pair();
            let (app_tx, app_rx) = mpsc::channel(4);
            let (reply_tx, mut reply_rx) = mpsc::channel(4);
            let (cancel, stop) = watch::channel(false);
            let driver = tokio::spawn(run_udp(
                t,
                bridge_packets,
                app_rx,
                reply_tx,
                stop,
                || true,
                Duration::from_secs(2),
            ));
            for payload in [vec![], b"first".to_vec(), b"second".to_vec()] {
                app_tx.send(payload.clone()).await.unwrap();
                let sent = peer_packets.incoming.recv().await.unwrap();
                assert_eq!(&sent[28..], payload.as_slice());
                peer_packets
                    .outgoing
                    .send(udp_reply(
                        "10.77.0.3:7455".parse().unwrap(),
                        t.source(),
                        b"bad",
                    ))
                    .await
                    .unwrap();
                peer_packets
                    .outgoing
                    .send(udp_reply(t.target(), t.source(), &payload))
                    .await
                    .unwrap();
                assert_eq!(reply_rx.recv().await.unwrap(), payload);
            }
            cancel.send(true).unwrap();
            assert_eq!(
                driver.await.unwrap().unwrap_err().kind(),
                ErrorKind::PermissionDenied
            );
            assert!(reply_rx.recv().await.is_none());
        })
        .await
        .unwrap();
    }

    // True packet simulation through a second independent smoltcp interface,
    // not a mocked stream or OS socket. Drop initial SYN and one data segment
    // to prove retransmit/congestion behavior of the underlying TCP stack.
    async fn serve_peer(
        t: BridgeTuple,
        mut packets: PacketIo,
        expected: Vec<u8>,
        response: Vec<u8>,
        server_first: bool,
    ) -> io::Result<()> {
        let mut device = PacketDevice::default();
        let mut iface = interface(&mut device, *t.target().ip(), 0x123456);
        let mut sockets = SocketSet::new(vec![]);
        let handle = sockets.add(tcp_socket());
        sockets
            .get_mut::<tcp::Socket>(handle)
            .listen(t.target().port())
            .unwrap();
        let mut received = vec![];
        let mut response_offset = 0;
        let mut syn_dropped = false;
        let mut payload_dropped = false;
        let mut accepted = false;
        let mut sent_fin = false;
        let mut rx = [0; 8192];
        loop {
            if device.incoming.is_none() {
                match packets.incoming.try_recv() {
                    Ok(packet) => {
                        let ip = t
                            .checked_packet(&packet, IpProtocol::Tcp, false)
                            .expect("outbound bridge frame");
                        let tcp = TcpPacket::new_checked(ip.payload()).unwrap();
                        if tcp.syn() && !tcp.ack() && !syn_dropped {
                            syn_dropped = true;
                        } else if !tcp.payload().is_empty() && !payload_dropped {
                            payload_dropped = true;
                        } else {
                            device.incoming = Some(packet);
                        }
                    }
                    Err(mpsc::error::TryRecvError::Empty) => {}
                    Err(mpsc::error::TryRecvError::Disconnected) => break,
                }
            }
            iface.poll(StackInstant::now(), &mut device, &mut sockets);
            let socket = sockets.get_mut::<tcp::Socket>(handle);
            accepted |= socket.may_send();
            if socket.can_recv() {
                let n = socket.recv_slice(&mut rx).unwrap();
                received.extend_from_slice(&rx[..n]);
                assert!(received.len() <= expected.len(), "duplicate replay to peer");
            }
            if accepted && (server_first || !socket.may_recv()) && socket.can_send() && !sent_fin {
                let n = socket.send_slice(&response[response_offset..]).unwrap();
                response_offset += n;
                if response_offset == response.len() {
                    socket.close();
                    sent_fin = true;
                }
            }
            iface.poll(StackInstant::now(), &mut device, &mut sockets);
            while let Some(packet) = device.outgoing.pop_front() {
                if packets.outgoing.send(packet).await.is_err() {
                    break;
                }
            }
            // A real peer tunnel stays available while its TCP socket is in
            // TIME-WAIT. Keep the simulated packet path open until the
            // bridge finishes; dropping its channels early would model a
            // tunnel outage, not normal TCP closure.
            time::sleep(Duration::from_millis(2)).await;
        }
        assert!(syn_dropped && payload_dropped && sent_fin);
        assert_eq!(received, expected);
        assert_eq!(response_offset, response.len());
        Ok(())
    }

    #[tokio::test]
    async fn tcp_packet_loss_retransmits_and_preserves_half_close() {
        time::timeout(Duration::from_secs(20), async {
            let t = tuple();
            let (bridge_packets, peer_packets) = packet_pair();
            let (mut application, driver_stream) = tokio::io::duplex(APP_CHUNK);
            let (ready, established) = oneshot::channel();
            let (_cancel, stop) = watch::channel(false);
            let expected: Vec<u8> = (0..100_000u32).map(|n| (n % 251) as u8).collect();
            let response: Vec<u8> = (0..75_000u32).map(|n| (n % 239) as u8).collect();
            let peer = tokio::spawn(serve_peer(
                t,
                peer_packets,
                expected.clone(),
                response.clone(),
                false,
            ));
            let driver = tokio::spawn(run_tcp(
                t,
                bridge_packets,
                driver_stream,
                ready,
                stop,
                || true,
                0x654321,
                TcpLimits::default(),
            ));
            established.await.unwrap().unwrap();
            application.write_all(&expected).await.unwrap();
            // Client sends FIN but still receives the entire server reply.
            application.shutdown().await.unwrap();
            let mut bytes = vec![];
            application.read_to_end(&mut bytes).await.unwrap();
            assert_eq!(bytes, response);
            driver.await.unwrap().unwrap();
            peer.await.unwrap().unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn tcp_server_can_half_close_before_client_sends() {
        time::timeout(Duration::from_secs(20), async {
            let t = tuple();
            let (bridge_packets, peer_packets) = packet_pair();
            let (mut application, driver_stream) = tokio::io::duplex(APP_CHUNK);
            let (ready, established) = oneshot::channel();
            let (_cancel, stop) = watch::channel(false);
            let expected = b"client reply after receiving peer FIN".to_vec();
            let response = b"server first".to_vec();
            let peer = tokio::spawn(serve_peer(
                t,
                peer_packets,
                expected.clone(),
                response.clone(),
                true,
            ));
            let driver = tokio::spawn(run_tcp(
                t,
                bridge_packets,
                driver_stream,
                ready,
                stop,
                || true,
                0x654322,
                TcpLimits::default(),
            ));
            established.await.unwrap().unwrap();
            let mut bytes = vec![];
            application.read_to_end(&mut bytes).await.unwrap();
            assert_eq!(bytes, response);
            application.write_all(&expected).await.unwrap();
            application.shutdown().await.unwrap();
            driver.await.unwrap().unwrap();
            peer.await.unwrap().unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn udp_revocation_discards_queued_datagram() {
        time::timeout(Duration::from_secs(2), async {
            let t = tuple();
            let (outgoing, mut captured) = mpsc::channel(1);
            outgoing.send(vec![99]).await.unwrap(); // intentional backpressure
            let (_peer_tx, incoming) = mpsc::channel(1);
            let (app_tx, app_input) = mpsc::channel(1);
            let (app_output, _app_rx) = mpsc::channel(1);
            let (cancel, stop) = watch::channel(false);
            let driver = tokio::spawn(run_udp(
                t,
                PacketIo { incoming, outgoing },
                app_input,
                app_output,
                stop,
                || true,
                Duration::from_secs(2),
            ));
            app_tx.send(b"queued".to_vec()).await.unwrap();
            // Wait until the driver has consumed the app payload, so it is
            // blocked by the full packet queue rather than the app channel.
            while app_tx.capacity() == 0 {
                tokio::task::yield_now().await;
            }
            cancel.send(true).unwrap();
            assert_eq!(
                driver.await.unwrap().unwrap_err().kind(),
                ErrorKind::PermissionDenied
            );
            assert_eq!(captured.recv().await, Some(vec![99]));
            assert!(captured.recv().await.is_none());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn tcp_cancelled_before_handshake_does_not_report_success() {
        time::timeout(Duration::from_secs(2), async {
            let t = tuple();
            let (bridge_packets, mut peer_packets) = packet_pair();
            let (_, driver_stream) = tokio::io::duplex(APP_CHUNK);
            let (ready, established) = oneshot::channel();
            let (cancel, stop) = watch::channel(false);
            let driver = tokio::spawn(run_tcp(
                t,
                bridge_packets,
                driver_stream,
                ready,
                stop,
                || true,
                5,
                TcpLimits::default(),
            ));
            let syn = peer_packets.incoming.recv().await.unwrap();
            let ip = t.checked_packet(&syn, IpProtocol::Tcp, false).unwrap();
            assert!(TcpPacket::new_checked(ip.payload()).unwrap().syn());
            cancel.send(true).unwrap();
            assert_eq!(
                established.await.unwrap().unwrap_err().kind(),
                ErrorKind::PermissionDenied
            );
            assert_eq!(
                driver.await.unwrap().unwrap_err().kind(),
                ErrorKind::PermissionDenied
            );
            assert!(peer_packets.incoming.recv().await.is_none());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn tcp_handshake_is_bounded() {
        time::timeout(Duration::from_secs(2), async {
            let t = tuple();
            let (bridge_packets, _peer_packets) = packet_pair();
            let (_, driver_stream) = tokio::io::duplex(APP_CHUNK);
            let (ready, established) = oneshot::channel();
            let (_cancel, stop) = watch::channel(false);
            let limits = TcpLimits {
                connect_timeout: Duration::from_millis(50),
                ..TcpLimits::default()
            };
            let driver = tokio::spawn(run_tcp(
                t,
                bridge_packets,
                driver_stream,
                ready,
                stop,
                || true,
                5,
                limits,
            ));
            assert_eq!(
                established.await.unwrap().unwrap_err().kind(),
                ErrorKind::TimedOut
            );
            assert_eq!(
                driver.await.unwrap().unwrap_err().kind(),
                ErrorKind::TimedOut
            );
        })
        .await
        .unwrap();
    }
}
