//! Multi-core pipelined WireGuard data plane.
//!
//! Splits UDP receive (`recvmmsg` / `UDP_GRO`), WireGuard AEAD + policy
//! filtering, UDP transmit (`sendmmsg` / `UDP_SEGMENT`), and TUN batch I/O
//! (Linux `IFF_VNET_HDR` TSO/GSO/GRO) across concurrent Tokio tasks connected
//! by bounded packet-batch channels and a shared zero-copy `BufPool`.
use super::{
    batch_udp::{BatchUdp, UDP_BATCH},
    inactive, opens,
    pool::BufPool,
    tun_io::{pack_with_headroom, TunReadScratch, TunWriteScratch},
    Link, Status,
};
use crate::{
    device,
    directory::Directory,
    flows, in_net, invalid,
    packets::{Filter, Packet},
    policy,
    profile::{Peers, Profile},
    Options,
};
use boringtun::noise::{Tunn, TunnResult};
use std::{
    collections::HashMap,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::{
    net::UdpSocket,
    sync::{mpsc, watch},
    task::JoinHandle,
    time::interval,
};

const STAGE_QUEUE_BATCHES: usize = 64;

/// Abort a spawned stage task if `exchange` exits early or is cancelled.
struct AbortGuard(Option<JoinHandle<io::Result<()>>>);

impl AbortGuard {
    fn new(handle: JoinHandle<io::Result<()>>) -> Self {
        Self(Some(handle))
    }

    async fn join(&mut self) -> io::Result<()> {
        let Some(handle) = self.0.take() else {
            return std::future::pending().await;
        };
        handle
            .await
            .unwrap_or_else(|_| Err(io::Error::new(io::ErrorKind::BrokenPipe, "worker stopped")))
    }
}

impl Drop for AbortGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

/// Fast IPv4 header check selecting control and interactive traffic that can
/// safely bypass bulk queues without reordering any established TCP flow.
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
        // Only brand-new TCP SYNs (SYN=1, ACK=0) take the priority lane;
        // established TCP packets stay strictly ordered in the bulk lane.
        6 if bytes.len() >= 40 => bytes[33] & 0x12 == 0x02,
        _ => false,
    }
}

struct CryptoConfig {
    ip: Ipv4Addr,
    mtu: u16,
    index: usize,
    main: bool,
    probe: bool,
    remote_ip: IpAddr,
    peers: Peers,
    plan: Arc<policy::Plan>,
    plane: Arc<flows::Plane>,
    private_ready: Arc<AtomicBool>,
    channel: Option<crate::internet::sync::Pipe>,
    options: Options,
    tx: watch::Sender<Status>,
}

impl CryptoConfig {
    #[inline]
    fn parse(&self, bytes: &[u8], inbound: bool) -> Option<Packet> {
        Packet::scoped(bytes, self.ip, inbound, self.mtu, |a| {
            self.peers.owner(a) == Some(self.index)
        })
    }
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
    let udp = Arc::new(BatchUdp::new(socket));
    let remote: SocketAddr = udp.peer_addr()?;
    let main = index == 0;
    let (public, psk, keepalive) = if main {
        (*public, p.preshared, p.keepalive)
    } else {
        let m = &p.peers.members[index - 1];
        (m.public, m.psk, m.keepalive)
    };
    let tunnel = Tunn::new(
        private.clone(),
        public,
        psk,
        keepalive,
        rand::random::<u32>() >> 8,
        None,
    );

    let rx_pool = BufPool::default();
    let tx_pool = BufPool::default();
    let tun_pool = BufPool::default();

    let (udp_in_tx, udp_in_rx) = mpsc::channel::<Vec<Vec<u8>>>(STAGE_QUEUE_BATCHES);
    let (udp_prio_tx, udp_prio_rx) = mpsc::channel::<Vec<Vec<u8>>>(STAGE_QUEUE_BATCHES);
    let (udp_bulk_tx, udp_bulk_rx) = mpsc::channel::<Vec<Vec<u8>>>(STAGE_QUEUE_BATCHES);
    let (tun_prio_tx, tun_prio_rx) = mpsc::channel::<Vec<Vec<u8>>>(STAGE_QUEUE_BATCHES);
    let (tun_bulk_tx, tun_bulk_rx) = mpsc::channel::<Vec<Vec<u8>>>(STAGE_QUEUE_BATCHES);
    let (tun_out_tx, mut tun_out_rx) = mpsc::channel::<Vec<Vec<u8>>>(STAGE_QUEUE_BATCHES);

    let mut udp_rx_guard = {
        let udp = udp.clone();
        let rx_pool = rx_pool.clone();
        AbortGuard::new(tokio::spawn(async move {
            udp_reader_loop(udp, udp_in_tx, rx_pool).await
        }))
    };
    let mut udp_tx_guard = {
        let udp = udp.clone();
        let tx_pool = tx_pool.clone();
        AbortGuard::new(tokio::spawn(async move {
            udp_writer_loop(udp, udp_prio_rx, udp_bulk_rx, tx_pool).await
        }))
    };

    let cfg = CryptoConfig {
        ip: p.ip,
        mtu: p.mtu,
        index,
        main,
        probe: L::PROBE,
        remote_ip: remote.ip(),
        peers: p.peers.clone(),
        plan: p.plan.clone(),
        plane: p.plane.clone(),
        private_ready: p.private_ready.clone(),
        channel: p.channel.clone(),
        options: options.clone(),
        tx: tx.clone(),
    };
    let journal = flows::CURRENT.try_with(Clone::clone).ok();
    let mut crypto_guard = {
        let rx_pool = rx_pool.clone();
        let tx_pool = tx_pool.clone();
        let tun_pool = tun_pool.clone();
        AbortGuard::new(tokio::spawn(async move {
            let fut = crypto_loop(
                cfg,
                tunnel,
                udp_in_rx,
                tun_prio_rx,
                tun_bulk_rx,
                udp_prio_tx,
                udp_bulk_tx,
                tun_out_tx,
                rx_pool,
                tx_pool,
                tun_pool,
            );
            if let Some(j) = journal {
                flows::CURRENT.scope(j, fut).await
            } else {
                fut.await
            }
        }))
    };

    let tun_read_pool = tun_pool.clone();
    let tun_reader = async {
        let mut scratch = TunReadScratch::default();
        let mut batch = Vec::with_capacity(super::tun_io::TUN_BATCH);
        let mut prio = Vec::new();
        let mut bulk = Vec::new();
        loop {
            batch.clear();
            let n = dev
                .read_batch(&mut scratch, &mut batch, &tun_read_pool)
                .await?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            for pkt in batch.drain(..) {
                if is_priority_outbound(&pkt) {
                    prio.push(pkt);
                } else {
                    bulk.push(pkt);
                }
            }
            if !prio.is_empty() && tun_prio_tx.send(std::mem::take(&mut prio)).await.is_err() {
                return Ok(());
            }
            if !bulk.is_empty() && tun_bulk_tx.send(std::mem::take(&mut bulk)).await.is_err() {
                return Ok(());
            }
        }
    };

    let plane = p.plane.clone();
    let tun_write_pool = tun_pool.clone();
    let tun_writer = async {
        let mut scratch = TunWriteScratch::default();
        while let Some(mut batch) = tun_out_rx.recv().await {
            let start = Instant::now();
            let written = dev.write_batch(&mut scratch, &mut batch).await?;
            plane.written_batch(written as u64, start.elapsed());
            tun_write_pool.put_batch(&mut batch);
        }
        Ok::<(), io::Error>(())
    };

    tokio::pin!(tun_reader, tun_writer);
    tokio::select! {
        r = &mut tun_reader => r,
        r = &mut tun_writer => r,
        r = crypto_guard.join() => r,
        r = udp_rx_guard.join() => r,
        r = udp_tx_guard.join() => r,
    }
}

async fn udp_reader_loop(
    udp: Arc<BatchUdp>,
    tx: mpsc::Sender<Vec<Vec<u8>>>,
    pool: BufPool,
) -> io::Result<()> {
    loop {
        let mut batch = Vec::with_capacity(UDP_BATCH);
        if udp.recv_batch(&mut batch, &pool, UDP_BATCH).await? > 0 && tx.send(batch).await.is_err()
        {
            return Ok(());
        }
    }
}

async fn next_writer_batch(
    prio_rx: &mut mpsc::Receiver<Vec<Vec<u8>>>,
    bulk_rx: &mut mpsc::Receiver<Vec<Vec<u8>>>,
) -> Option<Vec<Vec<u8>>> {
    if let Ok(b) = prio_rx.try_recv() {
        return Some(b);
    }
    tokio::select! {
        biased;
        b = prio_rx.recv() => match b {
            Some(b) => Some(b),
            None => bulk_rx.recv().await,
        },
        b = bulk_rx.recv() => match b {
            Some(b) => Some(b),
            None => prio_rx.recv().await,
        },
    }
}

async fn udp_writer_loop(
    udp: Arc<BatchUdp>,
    mut prio_rx: mpsc::Receiver<Vec<Vec<u8>>>,
    mut bulk_rx: mpsc::Receiver<Vec<Vec<u8>>>,
    pool: BufPool,
) -> io::Result<()> {
    while let Some(mut batch) = next_writer_batch(&mut prio_rx, &mut bulk_rx).await {
        // Coalesce immediately available batches up to UDP_BATCH so one
        // sendmmsg/UDP_SEGMENT syscall flushes the full burst.
        while batch.len() < UDP_BATCH {
            if let Ok(mut more) = prio_rx.try_recv() {
                batch.append(&mut more);
            } else if let Ok(mut more) = bulk_rx.try_recv() {
                batch.append(&mut more);
            } else {
                break;
            }
        }
        udp.send_batch(&batch).await?;
        pool.put_batch(&mut batch);
    }
    Ok(())
}

fn push_encapsulated(
    tunnel: &mut Tunn,
    plaintext: &[u8],
    scratch: &mut [u8],
    out: &mut Vec<Vec<u8>>,
    pool: &BufPool,
) -> io::Result<()> {
    match tunnel.encapsulate(plaintext, scratch) {
        TunnResult::WriteToNetwork(bytes) => {
            let mut buf = pool.take();
            buf.extend_from_slice(bytes);
            out.push(buf);
            Ok(())
        }
        TunnResult::Done => Ok(()),
        _ => Err(inactive()),
    }
}

fn enqueue_nonblocking(
    tx: &mpsc::Sender<Vec<Vec<u8>>>,
    mut batch: Vec<Vec<u8>>,
    pool: &BufPool,
    plane: &flows::Plane,
) {
    if batch.is_empty() {
        return;
    }
    let count = batch.len() as u64;
    if let Err(err) = tx.try_send(batch) {
        batch = err.into_inner();
        pool.put_batch(&mut batch);
        plane.private_full.fetch_add(count, Ordering::Relaxed);
    }
}

#[allow(clippy::too_many_arguments)]
fn process_outbound_batch(
    cfg: &CryptoConfig,
    tunnel: &mut Tunn,
    filter: &mut Filter,
    opens: &mut opens::Opens,
    meters: &mut flows::Private,
    batch: &[Vec<u8>],
    scratch: &mut [u8],
    tx_pool: &BufPool,
    now: Instant,
) -> io::Result<Vec<Vec<u8>>> {
    let mut enc = Vec::with_capacity(batch.len());
    for bytes in batch {
        let Some(packet) = cfg.parse(bytes, false) else {
            continue;
        };
        if packet.new_syn && opens.defer(packet.flow, bytes, now) {
            continue;
        }
        if packet.fin || packet.reset {
            opens.finish(packet.flow);
        }
        filter.outbound(&packet, now);
        push_encapsulated(tunnel, bytes, scratch, &mut enc, tx_pool)?;
        meters.packet_at(cfg.ip, packet.flow, bytes.len(), 0, now);
    }
    Ok(enc)
}

#[allow(clippy::too_many_arguments)]
async fn crypto_loop(
    cfg: CryptoConfig,
    mut tunnel: Tunn,
    mut udp_in_rx: mpsc::Receiver<Vec<Vec<u8>>>,
    mut tun_prio_rx: mpsc::Receiver<Vec<Vec<u8>>>,
    mut tun_bulk_rx: mpsc::Receiver<Vec<Vec<u8>>>,
    udp_prio_tx: mpsc::Sender<Vec<Vec<u8>>>,
    udp_bulk_tx: mpsc::Sender<Vec<Vec<u8>>>,
    tun_out_tx: mpsc::Sender<Vec<Vec<u8>>>,
    rx_pool: BufPool,
    tx_pool: BufPool,
    tun_pool: BufPool,
) -> io::Result<()> {
    let mut out = vec![0u8; 65_536 + 256];
    let mut tick = interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last = Instant::now();
    let mut next_lookup = last;
    let mut next_publish = last;
    let mut filter = Filter::default();
    let mut opens = opens::Opens::default();
    let mut meters = flows::Private::default();
    let mut seen: HashMap<Ipv4Addr, Instant> = HashMap::new();
    let mut dir = Directory::new(cfg.ip);
    let mut previous: Option<(Directory, Instant)> = None;

    // Kick off WireGuard handshake initiation immediately.
    if let TunnResult::WriteToNetwork(bytes) = tunnel.format_handshake_initiation(&mut out, false) {
        let mut init = tx_pool.take();
        init.extend_from_slice(bytes);
        let _ = udp_prio_tx.send(vec![init]).await;
    }

    loop {
        let mut queries: Vec<Vec<u8>> = Vec::new();
        tokio::select! {
            biased;
            _ = tick.tick() => {
                let now = Instant::now();
                let online = tunnel.time_since_last_handshake().is_some();
                if now.saturating_duration_since(last).as_secs() >= if online { 45 } else { 15 } {
                    return Err(inactive());
                }
                match tunnel.update_timers(&mut out) {
                    TunnResult::WriteToNetwork(bytes) => {
                        let mut buf = tx_pool.take();
                        buf.extend_from_slice(bytes);
                        let _ = udp_prio_tx.send(vec![buf]).await;
                    }
                    TunnResult::Done => {}
                    _ => return Err(inactive()),
                }
                if cfg.main && online && now >= next_lookup {
                    let mut next = Directory::new(cfg.ip);
                    next.peers.clone_from(&dir.peers);
                    previous = Some((dir, now + Duration::from_secs(1)));
                    dir = next;
                    queries = dir.start(&cfg.options)?;
                    next_lookup = now + Duration::from_secs(4);
                } else if cfg.main && online && !dir.done() {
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
                    if cfg.main {
                        cfg.tx.send_modify(|s| s.update(&tunnel, visible, &seen));
                    }
                    next_publish = now + Duration::from_secs(1);
                }
            }
            Some(packet) = async {
                match &cfg.channel {
                    Some(pipe) => pipe.next().await,
                    None => std::future::pending().await,
                }
            }, if cfg.main && tunnel.time_since_last_handshake().is_some() => {
                queries.push(packet);
            }
            _ = opens.ready(), if opens.pending() => {
                let now = Instant::now();
                let mut enc = Vec::with_capacity(8);
                for bytes in opens.drain(now) {
                    if let Some(packet) = cfg.parse(&bytes, false) {
                        filter.outbound(&packet, now);
                        push_encapsulated(&mut tunnel, &bytes, &mut out, &mut enc, &tx_pool)?;
                        meters.packet_at(cfg.ip, packet.flow, bytes.len(), 0, now);
                    }
                }
                if !enc.is_empty() {
                    let _ = udp_prio_tx.send(enc).await;
                }
            }
            rx_batch = udp_in_rx.recv() => {
                let Some(mut rx_batch) = rx_batch else {
                    return Ok(());
                };
                let now = Instant::now();
                let mut tun_batch = Vec::with_capacity(rx_batch.len());
                let mut net_replies = Vec::new();
                for datagram in &rx_batch {
                    if datagram.is_empty() {
                        continue;
                    }
                    let mut raw: &[u8] = datagram;
                    loop {
                        match tunnel.decapsulate(Some(cfg.remote_ip), raw, &mut out) {
                            TunnResult::WriteToNetwork(bytes) => {
                                let mut buf = tx_pool.take();
                                buf.extend_from_slice(bytes);
                                net_replies.push(buf);
                            }
                            TunnResult::WriteToTunnelV4(bytes, _) => {
                                last = now;
                                if cfg.main
                                    && bifrost_proxy::vpn_egress::sync_packet::is_reply(bytes, cfg.ip)
                                {
                                    if let Some(pipe) = &cfg.channel {
                                        pipe.accept(bytes);
                                    }
                                    break;
                                }
                                if let Some(packet) = cfg.parse(bytes, true) {
                                    if cfg.main && dir.owns(&packet.flow) {
                                        queries.extend(dir.answer(&bytes[28..])?);
                                        cfg.private_ready
                                            .store(dir.responded, Ordering::Release);
                                        if dir.done() {
                                            cfg.tx.send_modify(|s| s.update(&tunnel, &dir, &seen));
                                            if cfg.probe {
                                                rx_pool.put_batch(&mut rx_batch);
                                                return Ok(());
                                            }
                                        }
                                    } else if filter.permit_scoped(
                                        &packet,
                                        &cfg.options,
                                        now,
                                        dir.peers.current(now)
                                            && dir.peers.full.contains(&packet.flow.peer),
                                        in_net(packet.flow.peer) && cfg.plan.allows(&packet.flow),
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
                                        tun_batch.push(pack_with_headroom(&tun_pool, bytes));
                                        meters.packet_at(cfg.ip, packet.flow, 0, bytes.len(), now);
                                    }
                                }
                                break;
                            }
                            TunnResult::Done => {
                                if !raw.is_empty() {
                                    last = now;
                                }
                                break;
                            }
                            _ => break,
                        }
                        if !raw.is_empty() && tunnel.time_since_last_handshake().is_some() {
                            last = now;
                        }
                        raw = &[];
                    }
                }
                rx_pool.put_batch(&mut rx_batch);
                if !net_replies.is_empty() {
                    let _ = udp_prio_tx.send(net_replies).await;
                }
                enqueue_nonblocking(&tun_out_tx, tun_batch, &tun_pool, &cfg.plane);
            }
            prio_batch = tun_prio_rx.recv() => {
                let Some(mut prio_batch) = prio_batch else {
                    return Ok(());
                };
                let now = Instant::now();
                let enc = process_outbound_batch(
                    &cfg,
                    &mut tunnel,
                    &mut filter,
                    &mut opens,
                    &mut meters,
                    &prio_batch,
                    &mut out,
                    &tx_pool,
                    now,
                )?;
                tun_pool.put_batch(&mut prio_batch);
                if !enc.is_empty() {
                    let _ = udp_prio_tx.send(enc).await;
                }
            }
            bulk_batch = tun_bulk_rx.recv() => {
                let Some(mut bulk_batch) = bulk_batch else {
                    return Ok(());
                };
                let now = Instant::now();
                let enc = process_outbound_batch(
                    &cfg,
                    &mut tunnel,
                    &mut filter,
                    &mut opens,
                    &mut meters,
                    &bulk_batch,
                    &mut out,
                    &tx_pool,
                    now,
                )?;
                tun_pool.put_batch(&mut bulk_batch);
                enqueue_nonblocking(&udp_bulk_tx, enc, &tx_pool, &cfg.plane);
            }
        }
        if !queries.is_empty() {
            let mut enc = Vec::with_capacity(queries.len());
            for packet in queries {
                push_encapsulated(&mut tunnel, &packet, &mut out, &mut enc, &tx_pool)?;
            }
            if !enc.is_empty() {
                let _ = udp_prio_tx.send(enc).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use boringtun::x25519::{PublicKey, StaticSecret};
    use etherparse::PacketBuilder;
    use tokio::sync::Mutex;

    #[test]
    fn outbound_priority_classifier_separates_dns_icmp_small_udp_and_new_syn() {
        let mut dns = Vec::new();
        PacketBuilder::ipv4([10, 77, 0, 2], [10, 77, 0, 1], 64)
            .udp(40000, 53)
            .write(&mut dns, &[0u8; 300])
            .unwrap();
        assert!(is_priority_outbound(&dns));

        let mut small_udp = Vec::new();
        PacketBuilder::ipv4([10, 77, 0, 2], [10, 77, 0, 3], 64)
            .udp(40000, 47805)
            .write(&mut small_udp, &[0u8; 64])
            .unwrap();
        assert!(is_priority_outbound(&small_udp));

        let mut bulk_udp = Vec::new();
        PacketBuilder::ipv4([10, 77, 0, 2], [10, 77, 0, 3], 64)
            .udp(40000, 47805)
            .write(&mut bulk_udp, &[0u8; 1000])
            .unwrap();
        assert!(!is_priority_outbound(&bulk_udp));

        let mut syn = Vec::new();
        PacketBuilder::ipv4([10, 77, 0, 2], [10, 77, 0, 3], 64)
            .tcp(40000, 443, 1, 65535)
            .syn()
            .write(&mut syn, &[])
            .unwrap();
        assert!(is_priority_outbound(&syn));

        let mut ack = Vec::new();
        PacketBuilder::ipv4([10, 77, 0, 2], [10, 77, 0, 3], 64)
            .tcp(40000, 443, 2, 65535)
            .ack(10)
            .write(&mut ack, &[1u8; 100])
            .unwrap();
        assert!(!is_priority_outbound(&ack));

        let mut icmp = Vec::new();
        PacketBuilder::ipv4([10, 77, 0, 2], [10, 77, 0, 3], 64)
            .icmpv4_echo_request(1, 2)
            .write(&mut icmp, b"ping")
            .unwrap();
        assert!(is_priority_outbound(&icmp));

        assert!(!is_priority_outbound(&[0x60; 40]));
        assert!(!is_priority_outbound(&[0x45; 10]));
    }

    #[test]
    fn enqueue_nonblocking_recycles_and_counts_drops_when_channel_is_full() {
        let (tx, _rx) = mpsc::channel(1);
        let pool = BufPool::new(8, 2048);
        let plane = flows::Plane::default();

        enqueue_nonblocking(&tx, vec![], &pool, &plane);
        assert_eq!(plane.private_full.load(Ordering::Relaxed), 0);

        let b1 = vec![vec![1; 100]];
        enqueue_nonblocking(&tx, b1, &pool, &plane);
        assert_eq!(plane.private_full.load(Ordering::Relaxed), 0);

        let b2 = vec![vec![2; 100], vec![3; 100]];
        enqueue_nonblocking(&tx, b2, &pool, &plane);
        assert_eq!(plane.private_full.load(Ordering::Relaxed), 2);
        assert_eq!(pool.len(), 2);
    }

    #[test]
    fn headroom_constant_covers_virtio_net_hdr() {
        const {
            assert!(super::super::pool::HEADROOM >= 10);
        }
    }

    #[tokio::test]
    async fn udp_writer_prioritizes_control_coalesces_batches_and_exits_on_close() {
        let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        a.connect(b.local_addr().unwrap()).await.unwrap();
        b.connect(a.local_addr().unwrap()).await.unwrap();

        let udp = Arc::new(BatchUdp::new(a));
        let rx_udp = BatchUdp::new(b);
        let pool = BufPool::default();
        let (prio_tx, prio_rx) = mpsc::channel(8);
        let (bulk_tx, bulk_rx) = mpsc::channel(8);

        bulk_tx.send(vec![b"bulk-1".to_vec()]).await.unwrap();
        bulk_tx.send(vec![b"bulk-2".to_vec()]).await.unwrap();
        prio_tx.send(vec![b"prio-1".to_vec()]).await.unwrap();
        drop(prio_tx);
        drop(bulk_tx);

        udp_writer_loop(udp, prio_rx, bulk_rx, pool.clone())
            .await
            .unwrap();
        let mut got = Vec::new();
        while got.len() < 3 {
            rx_udp.recv_batch(&mut got, &pool, UDP_BATCH).await.unwrap();
        }
        assert_eq!(
            got,
            vec![b"prio-1".to_vec(), b"bulk-1".to_vec(), b"bulk-2".to_vec()]
        );
    }

    #[tokio::test]
    async fn abort_guard_reports_cancelled_task_and_drops_cleanly() {
        let handle = tokio::spawn(async {
            std::future::pending::<()>().await;
            Ok(())
        });
        handle.abort();
        let mut guard = AbortGuard::new(handle);
        assert_eq!(
            guard.join().await.unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        let dropped = AbortGuard::new(tokio::spawn(async {
            std::future::pending::<()>().await;
            Ok(())
        }));
        drop(dropped);
    }

    struct MemLink {
        rx: Mutex<mpsc::Receiver<Vec<u8>>>,
        tx: mpsc::Sender<Vec<u8>>,
    }
    impl Link for MemLink {
        async fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
            let Some(pkt) = self.rx.lock().await.recv().await else {
                return Ok(0);
            };
            buf[..pkt.len()].copy_from_slice(&pkt);
            Ok(pkt.len())
        }
        async fn write(&self, buf: &[u8]) -> io::Result<()> {
            let _ = self.tx.send(buf.to_vec()).await;
            Ok(())
        }
    }

    #[tokio::test]
    async fn pipeline_handles_bulk_tcp_udp_opens_pacing_and_eof() {
        let client_sk = StaticSecret::from([11u8; 32]);
        let server_sk = StaticSecret::from([22u8; 32]);
        let client_pk = PublicKey::from(&client_sk);
        let server_pk = PublicKey::from(&server_sk);

        let srv_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let cli_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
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
            plane: Arc::default(),
            private_ready: Arc::default(),
            channel: None,
            sync_status: Default::default(),
            keepalive: None,
            mtu: 1280,
            preshared: None,
            plan: Arc::new(policy::Plan::parse(&serde_json::json!({})).unwrap()),
            ip,
            host: "127.0.0.1".into(),
            uplink: None,
            gateway: None,
            port: srv_sock.local_addr().unwrap().port(),
            keys: Some((client_sk, server_pk)),
            detour: false,
            detour_index: None,
        };
        let (status_tx, _status_rx) = watch::channel(Status::new(&profile, "mem0"));
        let (to_tun_tx, to_tun_rx) = mpsc::channel(256);
        let (from_tun_tx, mut from_tun_rx) = mpsc::channel(256);
        let dev = MemLink {
            rx: Mutex::new(to_tun_rx),
            tx: from_tun_tx,
        };

        // Server side BoringTun echoing authenticated IPv4 packets back to client.
        let server_task = tokio::spawn(async move {
            let mut srv = Tunn::new(server_sk, client_pk, None, None, 1, None);
            let mut rx_buf = vec![0u8; 65536];
            let mut out = vec![0u8; 65536];
            let mut enc = vec![0u8; 65536];
            let mut seen_data = 0usize;
            while seen_data < 70 {
                let n = srv_sock.recv(&mut rx_buf).await.unwrap();
                let mut raw = &rx_buf[..n];
                loop {
                    match srv.decapsulate(None, raw, &mut out) {
                        TunnResult::WriteToNetwork(b) => {
                            srv_sock.send(b).await.unwrap();
                        }
                        TunnResult::WriteToTunnelV4(pkt, _) => {
                            seen_data += 1;
                            // Reply to the bulk UDP and a TCP SYN-ACK + FIN.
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
                                if sport == 20000 {
                                    let mut fin = Vec::new();
                                    PacketBuilder::ipv4(peer_ip.octets(), ip.octets(), 64)
                                        .tcp(443, sport, 2, 65535)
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
            // Wait briefly for handshake completion, then send 68 SYNs (triggers opens.defer + drain),
            // established TCP ACK+FIN (bulk lane), and a 500-byte bulk UDP (bulk lane).
            tokio::time::sleep(Duration::from_millis(60)).await;
            for i in 0..68u16 {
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
            for _ in 0..120 {
                let pkt = tokio::time::timeout(Duration::from_secs(2), from_tun_rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                if pkt[9] == 17 && pkt.len() > 300 {
                    got_udp_reply = true;
                    break;
                }
            }
            assert!(got_udp_reply);
            // Close TUN reader -> UnexpectedEof shuts down pipeline cleanly.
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
        assert!(profile.plane.tun_packets.load(Ordering::Relaxed) >= 1);
        server_task.abort();
    }
}
