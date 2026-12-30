//! Zero-copy slab-batched WireGuard data plane.
//!
//! Runs a cache-hot event loop per WireGuard peer over L2-resident fixed
//! packet slabs (`32 × 2 KiB`), combining Linux `recvmmsg`/`sendmmsg` batching,
//! non-blocking TUN batch draining, batched timestamps/metrics, and in-batch
//! priority scheduling for DNS, ICMP, interactive UDP and TCP control frames
//! without adding cross-thread channel hops or software TCP checksum overhead.
use super::{
    batch_udp::{BatchUdp, UdpRecvScratch, UDP_BATCH},
    inactive, opens,
    tun_io::{SLOT_CAP, TUN_BATCH},
    Link, Status,
};
use crate::{
    device,
    directory::Directory,
    flows, in_net, invalid,
    packets::{Filter, Packet},
    profile::{Peers, Profile},
    Options,
};
use boringtun::noise::{Tunn, TunnResult};
use std::{
    collections::HashMap,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
use tokio::{net::UdpSocket, sync::watch, time::interval};

/// Fast IPv4 header check selecting control and interactive outbound packets
/// that can safely move ahead of bulk traffic inside a batch without reordering
/// any established TCP stream.
#[inline]
pub(crate) fn is_priority_outbound(bytes: &[u8]) -> bool {
    if bytes.len() < 28 || bytes[0] != 0x45 {
        return false;
    }
    match bytes[9] {
        1 => true,
        17 => {
            let sport = u16::from_be_bytes([bytes[20], bytes[21]]);
            let dport = u16::from_be_bytes([bytes[22], bytes[23]]);
            sport == 53 || dport == 53 || sport == 853 || dport == 853 || bytes.len() <= 256
        }
        // Only brand-new TCP SYNs (SYN=1, ACK=0) take priority; established
        // TCP packets stay strictly ordered in the bulk group.
        6 if bytes.len() >= 40 => bytes[33] & 0x12 == 0x02,
        _ => false,
    }
}

/// Fast IPv4 header check for decrypted inbound control/interactive packets
/// (ICMP, UDP/DNS, TCP SYN/FIN/RST) written to TUN ahead of bulk TCP data.
#[inline]
pub(crate) fn is_priority_inbound(bytes: &[u8]) -> bool {
    if bytes.len() < 28 || bytes[0] != 0x45 {
        return false;
    }
    match bytes[9] {
        1 | 17 => true,
        6 if bytes.len() >= 40 => bytes[33] & 0x07 != 0,
        _ => false,
    }
}

#[inline]
fn parse_packet(
    ip: Ipv4Addr,
    mtu: u16,
    peers: &Peers,
    index: usize,
    bytes: &[u8],
    inbound: bool,
) -> Option<Packet> {
    Packet::scoped(bytes, ip, inbound, mtu, |a| peers.owner(a) == Some(index))
}

#[inline]
fn push_udp_raw(bufs: &mut Vec<[u8; SLOT_CAP]>, lens: &mut Vec<usize>, bytes: &[u8]) {
    let idx = lens.len();
    if idx == bufs.len() {
        bufs.push([0u8; SLOT_CAP]);
    }
    let len = bytes.len().min(SLOT_CAP);
    bufs[idx][..len].copy_from_slice(&bytes[..len]);
    lens.push(len);
}

#[inline]
fn push_encapsulated(
    tunnel: &mut Tunn,
    plaintext: &[u8],
    bufs: &mut Vec<[u8; SLOT_CAP]>,
    lens: &mut Vec<usize>,
) -> io::Result<()> {
    let idx = lens.len();
    if idx == bufs.len() {
        bufs.push([0u8; SLOT_CAP]);
    }
    match tunnel.encapsulate(plaintext, &mut bufs[idx]) {
        TunnResult::WriteToNetwork(bytes) => {
            lens.push(bytes.len());
            Ok(())
        }
        TunnResult::Done => Ok(()),
        _ => Err(inactive()),
    }
}

async fn flush_udp(
    udp: &BatchUdp,
    bufs: &[[u8; SLOT_CAP]],
    lens: &mut Vec<usize>,
) -> io::Result<()> {
    if !lens.is_empty() {
        udp.send_batch_slices(bufs, lens).await?;
        lens.clear();
    }
    Ok(())
}

pub(super) async fn exchange<L: Link>(
    p: &Profile,
    options: &Options,
    dev: &L,
    tx: &watch::Sender<Status>,
    socket: UdpSocket,
    index: usize,
) -> io::Result<()> {
    let (private, public) = p
        .keys
        .as_ref()
        .ok_or_else(|| invalid("Missing WireGuard keys"))?;
    let remote: SocketAddr = socket.peer_addr()?;
    let remote_ip: IpAddr = remote.ip();
    let main = index == 0;
    let (public, psk, keepalive) = if main {
        (*public, p.preshared, p.keepalive)
    } else {
        let m = &p.peers.members[index - 1];
        (m.public, m.psk, m.keepalive)
    };
    let mut tunnel = Tunn::new(
        private.clone(),
        public,
        psk,
        keepalive,
        rand::random::<u32>() >> 8,
        None,
    );
    let udp = BatchUdp::new(socket);

    // Pre-allocated L2-resident slabs (zero heap allocation in the steady state).
    let mut udp_rx = UdpRecvScratch::new();
    let mut udp_tx = vec![[0u8; SLOT_CAP]; UDP_BATCH];
    let mut udp_tx_lens = Vec::with_capacity(UDP_BATCH);
    let mut tun_rx = vec![[0u8; SLOT_CAP]; TUN_BATCH];
    let mut tun_rx_lens = vec![0usize; TUN_BATCH];
    let mut tun_tx = vec![[0u8; SLOT_CAP]; UDP_BATCH];
    let mut tun_tx_lens = Vec::with_capacity(UDP_BATCH);
    let mut prio_idx = Vec::with_capacity(TUN_BATCH);
    let mut bulk_idx = Vec::with_capacity(TUN_BATCH);
    let mut write_order = Vec::with_capacity(UDP_BATCH);
    let mut ctrl_out = [0u8; SLOT_CAP];

    let mut dir = Directory::new(p.ip);
    let mut previous: Option<(Directory, Instant)> = None;
    let mut seen: HashMap<Ipv4Addr, Instant> = HashMap::new();
    let mut filter = Filter::default();
    let mut opens = opens::Opens::default();
    let mut meters = flows::Private::default();
    let mut tick = interval(Duration::from_millis(250));
    let mut last = Instant::now();
    let mut next_lookup = Instant::now();
    let mut next_publish = Instant::now() + Duration::from_secs(1);

    if let TunnResult::WriteToNetwork(bytes) =
        tunnel.format_handshake_initiation(&mut ctrl_out, false)
    {
        push_udp_raw(&mut udp_tx, &mut udp_tx_lens, bytes);
        flush_udp(&udp, &udp_tx, &mut udp_tx_lens).await?;
    }

    loop {
        let mut queries: Vec<Vec<u8>> = Vec::new();
        tokio::select! {
            _ = tick.tick() => {
                let now = Instant::now();
                let online = tunnel.time_since_last_handshake().is_some();
                if now.saturating_duration_since(last).as_secs() >= if online { 45 } else { 15 } {
                    return Err(inactive());
                }
                match tunnel.update_timers(&mut ctrl_out) {
                    TunnResult::WriteToNetwork(bytes) => {
                        push_udp_raw(&mut udp_tx, &mut udp_tx_lens, bytes);
                        flush_udp(&udp, &udp_tx, &mut udp_tx_lens).await?;
                    }
                    TunnResult::Done => {}
                    _ => return Err(inactive()),
                }
                if main && online && now >= next_lookup {
                    let mut next = Directory::new(p.ip);
                    next.peers.clone_from(&dir.peers);
                    previous = Some((dir, now + Duration::from_secs(1)));
                    dir = next;
                    queries = dir.start(options)?;
                    next_lookup = now + Duration::from_secs(4);
                } else if main && online && !dir.done() {
                    queries = dir.retry(now);
                }
                if now >= next_publish {
                    seen.retain(|_, at| now.duration_since(*at) < Duration::from_secs(90));
                    filter.prune(now);
                    meters.prune(now);
                    let visible = previous
                        .as_ref()
                        .filter(|(_, until)| now < *until && !dir.done())
                        .map(|(d, _)| d)
                        .unwrap_or(&dir);
                    if main {
                        tx.send_modify(|s| s.update(&tunnel, visible, &seen));
                    }
                    next_publish = now + Duration::from_secs(1);
                }
            }
            Some(packet) = async {
                match &p.channel {
                    Some(pipe) => pipe.next().await,
                    None => std::future::pending().await,
                }
            }, if main && tunnel.time_since_last_handshake().is_some() => {
                queries.push(packet);
            }
            _ = opens.ready(), if opens.pending() => {
                let now = Instant::now();
                let mut tx_bytes = 0u64;
                for bytes in opens.drain(now) {
                    if let Some(packet) =
                        parse_packet(p.ip, p.mtu, &p.peers, index, &bytes, false)
                    {
                        filter.outbound(&packet, now);
                        push_encapsulated(&mut tunnel, &bytes, &mut udp_tx, &mut udp_tx_lens)?;
                        tx_bytes += bytes.len() as u64;
                        meters.packet_at(p.ip, packet.flow, bytes.len(), 0, now);
                    }
                }
                if tx_bytes != 0 {
                    p.plane.protocols.record_bytes("wireguard", tx_bytes, 0);
                }
                flush_udp(&udp, &udp_tx, &mut udp_tx_lens).await?;
            }
            n = udp.recv_batch_in_place(&mut udp_rx, UDP_BATCH) => {
                let count = n?;
                let now = Instant::now();
                tun_tx_lens.clear();
                prio_idx.clear();
                bulk_idx.clear();
                let mut rx_bytes = 0u64;

                for i in 0..count {
                    let datagram = udp_rx.packet(i);
                    if datagram.is_empty() {
                        continue;
                    }
                    let mut raw = datagram;
                    loop {
                        let slot = tun_tx_lens.len();
                        if slot == tun_tx.len() {
                            tun_tx.push([0u8; SLOT_CAP]);
                        }
                        let mut done_packet = false;
                        match tunnel.decapsulate(Some(remote_ip), raw, &mut tun_tx[slot]) {
                            TunnResult::WriteToNetwork(bytes) => {
                                push_udp_raw(&mut udp_tx, &mut udp_tx_lens, bytes);
                            }
                            TunnResult::WriteToTunnelV4(bytes, _) => {
                                last = now;
                                done_packet = true;
                                if main
                                    && bifrost_proxy::vpn_egress::sync_packet::is_reply(bytes, p.ip)
                                {
                                    if let Some(pipe) = &p.channel {
                                        pipe.accept(bytes);
                                    }
                                } else if let Some(packet) = parse_packet(
                                    p.ip, p.mtu, &p.peers, index, bytes, true,
                                ) {
                                    if main && dir.owns(&packet.flow) {
                                        queries.extend(dir.answer(&bytes[28..])?);
                                        p.private_ready.store(dir.responded, Ordering::Release);
                                        if dir.done() {
                                            tx.send_modify(|s| s.update(&tunnel, &dir, &seen));
                                            if L::PROBE {
                                                return Ok(());
                                            }
                                        }
                                    } else if filter.permit_scoped(
                                        &packet,
                                        options,
                                        now,
                                        dir.peers.current(now)
                                            && dir.peers.full.contains(&packet.flow.peer),
                                        in_net(packet.flow.peer) && p.plan.allows(&packet.flow),
                                    ) {
                                        if opens.pending()
                                            && packet.flow.protocol == 6
                                            && !packet.new_syn
                                        {
                                            opens.cancel(packet.flow);
                                        }
                                        if packet.fin || packet.reset {
                                            opens.finish(packet.flow);
                                        }
                                        if device(packet.flow.peer) {
                                            seen.insert(packet.flow.peer, now);
                                        }
                                        let pkt_len = bytes.len();
                                        let prio = is_priority_inbound(bytes);
                                        meters.packet_at(p.ip, packet.flow, 0, pkt_len, now);
                                        tun_tx_lens.push(pkt_len);
                                        rx_bytes += pkt_len as u64;
                                        if prio {
                                            prio_idx.push(slot);
                                        } else {
                                            bulk_idx.push(slot);
                                        }
                                    }
                                }
                            }
                            TunnResult::Done => {
                                if !raw.is_empty() {
                                    last = now;
                                }
                                done_packet = true;
                            }
                            _ => {
                                done_packet = true;
                            }
                        }
                        if done_packet {
                            break;
                        }
                        if !raw.is_empty() && tunnel.time_since_last_handshake().is_some() {
                            last = now;
                        }
                        raw = &[];
                    }
                }

                flush_udp(&udp, &udp_tx, &mut udp_tx_lens).await?;
                if !tun_tx_lens.is_empty() {
                    write_order.clear();
                    write_order.extend_from_slice(&prio_idx);
                    write_order.extend_from_slice(&bulk_idx);
                    let start = Instant::now();
                    let written = dev.write_slab(&tun_tx, &tun_tx_lens, &write_order).await?;
                    p.plane
                        .written_batch(written as u64, rx_bytes, start.elapsed());
                    p.plane.protocols.record_bytes("wireguard", 0, rx_bytes);
                }
            }
            n = dev.read_slab(&mut tun_rx, &mut tun_rx_lens) => {
                let count = n?;
                if count == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                let now = Instant::now();
                prio_idx.clear();
                bulk_idx.clear();
                let mut tun_bytes = 0u64;
                for i in 0..count {
                    let len = tun_rx_lens[i];
                    tun_bytes += len as u64;
                    if is_priority_outbound(&tun_rx[i][..len]) {
                        prio_idx.push(i);
                    } else {
                        bulk_idx.push(i);
                    }
                }
                p.plane.read_tun_batch(count as u64, tun_bytes);

                let mut tx_bytes = 0u64;
                for &idx in prio_idx.iter().chain(bulk_idx.iter()) {
                    let bytes = &tun_rx[idx][..tun_rx_lens[idx]];
                    let Some(packet) =
                        parse_packet(p.ip, p.mtu, &p.peers, index, bytes, false)
                    else {
                        continue;
                    };
                    if packet.new_syn && opens.defer(packet.flow, bytes, now) {
                        continue;
                    }
                    if packet.fin || packet.reset {
                        opens.finish(packet.flow);
                    }
                    filter.outbound(&packet, now);
                    push_encapsulated(&mut tunnel, bytes, &mut udp_tx, &mut udp_tx_lens)?;
                    tx_bytes += bytes.len() as u64;
                    meters.packet_at(p.ip, packet.flow, bytes.len(), 0, now);
                }
                if tx_bytes != 0 {
                    p.plane.protocols.record_bytes("wireguard", tx_bytes, 0);
                }
                flush_udp(&udp, &udp_tx, &mut udp_tx_lens).await?;
            }
        }
        if !queries.is_empty() {
            for packet in queries {
                push_encapsulated(&mut tunnel, &packet, &mut udp_tx, &mut udp_tx_lens)?;
            }
            flush_udp(&udp, &udp_tx, &mut udp_tx_lens).await?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy;
    use boringtun::x25519::{PublicKey, StaticSecret};
    use etherparse::PacketBuilder;
    use tokio::sync::{mpsc, Mutex};

    struct FakeLink {
        rx: Mutex<mpsc::Receiver<Vec<u8>>>,
        tx: mpsc::Sender<Vec<u8>>,
    }

    impl Link for FakeLink {
        async fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
            let Some(pkt) = self.rx.lock().await.recv().await else {
                return Ok(0);
            };
            let n = pkt.len().min(buf.len());
            buf[..n].copy_from_slice(&pkt[..n]);
            Ok(n)
        }
        async fn write(&self, buf: &[u8]) -> io::Result<()> {
            self.tx
                .send(buf.to_vec())
                .await
                .map_err(|_| io::ErrorKind::BrokenPipe)?;
            Ok(())
        }
    }

    #[test]
    fn priority_classifiers_separate_control_interactive_and_bulk_packets() {
        let mut dns = Vec::new();
        PacketBuilder::ipv4([10, 77, 0, 2], [10, 77, 0, 1], 64)
            .udp(50000, 53)
            .write(&mut dns, &[0u8; 300])
            .unwrap();
        assert!(is_priority_outbound(&dns));
        assert!(is_priority_inbound(&dns));

        let mut small_udp = Vec::new();
        PacketBuilder::ipv4([10, 77, 0, 2], [10, 77, 0, 3], 64)
            .udp(50001, 47805)
            .write(&mut small_udp, &[0u8; 64])
            .unwrap();
        assert!(is_priority_outbound(&small_udp));
        assert!(is_priority_inbound(&small_udp));

        let mut bulk_udp = Vec::new();
        PacketBuilder::ipv4([10, 77, 0, 2], [10, 77, 0, 3], 64)
            .udp(50002, 47805)
            .write(&mut bulk_udp, &[0u8; 1000])
            .unwrap();
        assert!(!is_priority_outbound(&bulk_udp));
        assert!(is_priority_inbound(&bulk_udp));

        let mut syn = Vec::new();
        PacketBuilder::ipv4([10, 77, 0, 2], [10, 77, 0, 3], 64)
            .tcp(40000, 443, 1, 65535)
            .syn()
            .write(&mut syn, &[])
            .unwrap();
        assert!(is_priority_outbound(&syn));
        assert!(is_priority_inbound(&syn));

        let mut ack = Vec::new();
        PacketBuilder::ipv4([10, 77, 0, 2], [10, 77, 0, 3], 64)
            .tcp(40000, 443, 2, 65535)
            .ack(10)
            .write(&mut ack, &[1u8; 100])
            .unwrap();
        assert!(!is_priority_outbound(&ack));
        assert!(!is_priority_inbound(&ack));

        let mut icmp = Vec::new();
        PacketBuilder::ipv4([10, 77, 0, 2], [10, 77, 0, 3], 64)
            .icmpv4_echo_request(1, 2)
            .write(&mut icmp, b"ping")
            .unwrap();
        assert!(is_priority_outbound(&icmp));
        assert!(is_priority_inbound(&icmp));

        let mut gre = vec![0u8; 40];
        gre[0] = 0x45;
        gre[9] = 47;
        assert!(!is_priority_outbound(&gre));
        assert!(!is_priority_inbound(&gre));
        assert!(!is_priority_outbound(&[0x60; 40]));
        assert!(!is_priority_inbound(&[0x60; 40]));
        assert!(!is_priority_outbound(&[0x45; 10]));
    }

    #[tokio::test]
    async fn slab_pipeline_handles_bulk_tcp_udp_opens_pacing_and_eof() {
        let cli_secret = StaticSecret::from([11u8; 32]);
        let srv_secret = StaticSecret::from([22u8; 32]);
        let cli_pub = PublicKey::from(&cli_secret);
        let srv_pub = PublicKey::from(&srv_secret);

        let cli_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let srv_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        cli_sock
            .connect(srv_sock.local_addr().unwrap())
            .await
            .unwrap();
        srv_sock
            .connect(cli_sock.local_addr().unwrap())
            .await
            .unwrap();

        let ip = Ipv4Addr::new(10, 77, 0, 2);
        let peer_ip = Ipv4Addr::new(10, 77, 0, 3);
        let profile = Profile {
            peers: Peers::default(),
            plane: std::sync::Arc::default(),
            private_ready: std::sync::Arc::default(),
            channel: None,
            sync_status: Default::default(),
            keepalive: None,
            mtu: 1280,
            preshared: None,
            plan: std::sync::Arc::new(policy::Plan::parse(&serde_json::json!({})).unwrap()),
            ip,
            host: "127.0.0.1".into(),
            uplink: None,
            gateway: None,
            port: srv_sock.local_addr().unwrap().port(),
            keys: Some((cli_secret, srv_pub)),
            detour: false,
            detour_index: None,
        };
        let (status_tx, _status_rx) = watch::channel(Status::new(&profile, "utun-test"));
        let (to_tun_tx, to_tun_rx) = mpsc::channel(256);
        let (from_tun_tx, mut from_tun_rx) = mpsc::channel(256);
        let dev = FakeLink {
            rx: Mutex::new(to_tun_rx),
            tx: from_tun_tx,
        };

        let server_task = tokio::spawn(async move {
            let mut srv = Tunn::new(srv_secret, cli_pub, None, None, 1, None);
            let mut rx = [0u8; 2048];
            let mut dec = [0u8; 2048];
            let mut enc = [0u8; 2048];
            loop {
                let n = srv_sock.recv(&mut rx).await.unwrap();
                let mut raw = &rx[..n];
                loop {
                    match srv.decapsulate(None, raw, &mut dec) {
                        TunnResult::WriteToNetwork(b) => {
                            srv_sock.send(b).await.unwrap();
                        }
                        TunnResult::WriteToTunnelV4(pkt, _) => {
                            if pkt[9] == 17 && pkt.len() > 300 {
                                let mut reply = Vec::new();
                                PacketBuilder::ipv4(peer_ip.octets(), ip.octets(), 64)
                                    .udp(47805, u16::from_be_bytes([pkt[20], pkt[21]]))
                                    .write(&mut reply, &[0x5a; 400])
                                    .unwrap();
                                if let TunnResult::WriteToNetwork(b) =
                                    srv.encapsulate(&reply, &mut enc)
                                {
                                    srv_sock.send(b).await.unwrap();
                                }
                            } else if pkt[9] == 6 && pkt.len() >= 40 && pkt[33] & 0x02 != 0 {
                                let sport = u16::from_be_bytes([pkt[20], pkt[21]]);
                                if sport == 20000 || sport >= 20065 {
                                    let mut reply = Vec::new();
                                    PacketBuilder::ipv4(peer_ip.octets(), ip.octets(), 64)
                                        .tcp(443, sport, 1, 65535)
                                        .syn()
                                        .ack(2)
                                        .write(&mut reply, &[])
                                        .unwrap();
                                    if let TunnResult::WriteToNetwork(b) =
                                        srv.encapsulate(&reply, &mut enc)
                                    {
                                        srv_sock.send(b).await.unwrap();
                                    }
                                }
                                if sport == 20000 {
                                    if let TunnResult::WriteToNetwork(b) =
                                        srv.encapsulate(&[], &mut enc)
                                    {
                                        srv_sock.send(b).await.unwrap();
                                    }
                                    for seq in [2u32, 302u32] {
                                        let mut data_ack = Vec::new();
                                        PacketBuilder::ipv4(peer_ip.octets(), ip.octets(), 64)
                                            .tcp(443, sport, seq, 65535)
                                            .ack(2)
                                            .write(&mut data_ack, &[0x42; 300])
                                            .unwrap();
                                        if let TunnResult::WriteToNetwork(b) =
                                            srv.encapsulate(&data_ack, &mut enc)
                                        {
                                            srv_sock.send(b).await.unwrap();
                                        }
                                    }
                                    let mut fin = Vec::new();
                                    PacketBuilder::ipv4(peer_ip.octets(), ip.octets(), 64)
                                        .tcp(443, sport, 602, 65535)
                                        .fin()
                                        .ack(2)
                                        .write(&mut fin, &[])
                                        .unwrap();
                                    if let TunnResult::WriteToNetwork(b) =
                                        srv.encapsulate(&fin, &mut enc)
                                    {
                                        srv_sock.send(b).await.unwrap();
                                    }
                                }
                            }
                            break;
                        }
                        _ => break,
                    }
                    raw = &[];
                }
            }
        });

        let opts = Options::default();
        let journal = flows::Journal::default();
        let feed = async {
            tokio::time::sleep(Duration::from_millis(280)).await;
            for i in 0..70u16 {
                let mut syn = Vec::new();
                PacketBuilder::ipv4(ip.octets(), peer_ip.octets(), 64)
                    .tcp(20000 + i, 443, 1, 65535)
                    .syn()
                    .write(&mut syn, &[])
                    .unwrap();
                to_tun_tx.send(syn).await.unwrap();
            }
            let mut ack = Vec::new();
            PacketBuilder::ipv4(ip.octets(), peer_ip.octets(), 64)
                .tcp(20000, 443, 2, 65535)
                .ack(2)
                .fin()
                .write(&mut ack, &[1u8; 64])
                .unwrap();
            to_tun_tx.send(ack).await.unwrap();

            let mut bulk_udp = Vec::new();
            PacketBuilder::ipv4(ip.octets(), peer_ip.octets(), 64)
                .udp(31000, 47805)
                .write(&mut bulk_udp, &[0xa5; 500])
                .unwrap();
            to_tun_tx.send(bulk_udp).await.unwrap();

            let mut got_udp_reply = false;
            let mut got_bulk_tcp = false;
            let mut got_deferred_synack = false;
            for _ in 0..200 {
                let pkt = tokio::time::timeout(Duration::from_secs(2), from_tun_rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                if pkt[9] == 17 && pkt.len() > 300 {
                    got_udp_reply = true;
                } else if pkt[9] == 6 && pkt.len() >= 40 {
                    let dport = u16::from_be_bytes([pkt[22], pkt[23]]);
                    if pkt.len() > 100 && pkt[33] & 0x07 == 0 {
                        got_bulk_tcp = true;
                    }
                    if dport >= 20065 {
                        got_deferred_synack = true;
                    }
                }
                if got_udp_reply && got_bulk_tcp && got_deferred_synack {
                    break;
                }
            }
            assert!(got_udp_reply);
            assert!(got_bulk_tcp);
            assert!(got_deferred_synack);
            drop(to_tun_tx);
        };

        let (ex_res, ()) = flows::CURRENT
            .scope(journal.clone(), async {
                tokio::join!(
                    exchange(&profile, &opts, &dev, &status_tx, cli_sock, 0),
                    feed
                )
            })
            .await;
        assert_eq!(ex_res.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        assert!(profile.plane.tun_packets.load(Ordering::Relaxed) >= 3);
        server_task.abort();
    }

    #[test]
    fn slab_push_helpers_grow_when_capacity_exceeded() {
        let mut bufs: Vec<[u8; SLOT_CAP]> = Vec::new();
        let mut lens = Vec::new();
        push_udp_raw(&mut bufs, &mut lens, b"hello");
        assert_eq!(bufs.len(), 1);
        assert_eq!(&bufs[0][..lens[0]], b"hello");

        let cli_secret = StaticSecret::from([33u8; 32]);
        let srv_secret = StaticSecret::from([44u8; 32]);
        let mut tunn = Tunn::new(
            cli_secret,
            PublicKey::from(&srv_secret),
            None,
            None,
            1,
            None,
        );
        let mut enc_bufs: Vec<[u8; SLOT_CAP]> = Vec::new();
        let mut enc_lens = Vec::new();
        push_encapsulated(&mut tunn, b"payload", &mut enc_bufs, &mut enc_lens).unwrap();
        assert_eq!(enc_bufs.len(), 1);
    }
}
