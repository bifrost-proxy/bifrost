//! Multi-core pipelined WireGuard data plane.
//!
//! Splits UDP receive (`recvmmsg` / `UDP_GRO`), WireGuard AEAD + policy
//! filtering + batched UDP transmit (`sendmmsg` / `UDP_SEGMENT`), and TUN
//! batch I/O (Linux `IFF_VNET_HDR` TSO/GSO/GRO) across concurrent Tokio tasks
//! connected by bounded packet-batch channels and shared zero-copy `BufPool`s.
use super::{
    batch_udp::{BatchUdp, UDP_BATCH},
    inactive, opens,
    pool::{BufPool, HEADROOM},
    tun_io::{TunReadScratch, TunWriteScratch},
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

/// Classify decrypted inbound IPv4 packets that must never be dropped when the
/// bulk TCP TUN write queue is saturated: ICMP, UDP (DNS/probes/datagrams) and
/// TCP control flags (SYN/FIN/RST).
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
    let tun_tx_pool = BufPool::tun_tx();

    let (udp_in_tx, udp_in_rx) = mpsc::channel::<Vec<Vec<u8>>>(STAGE_QUEUE_BATCHES);
    let (tun_prio_tx, tun_prio_rx) = mpsc::channel::<Vec<Vec<u8>>>(STAGE_QUEUE_BATCHES);
    let (tun_bulk_tx, tun_bulk_rx) = mpsc::channel::<Vec<Vec<u8>>>(STAGE_QUEUE_BATCHES);
    let (tun_out_prio_tx, mut tun_out_prio_rx) = mpsc::channel::<Vec<Vec<u8>>>(STAGE_QUEUE_BATCHES);
    let (tun_out_tx, mut tun_out_rx) = mpsc::channel::<Vec<Vec<u8>>>(STAGE_QUEUE_BATCHES * 4);

    let mut udp_rx_guard = {
        let udp = udp.clone();
        let rx_pool = rx_pool.clone();
        AbortGuard::new(tokio::spawn(async move {
            udp_reader_loop(udp, udp_in_tx, rx_pool).await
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
        let udp = udp.clone();
        let rx_pool = rx_pool.clone();
        let tx_pool = tx_pool.clone();
        let tun_pool = tun_pool.clone();
        let tun_tx_pool = tun_tx_pool.clone();
        AbortGuard::new(tokio::spawn(async move {
            let fut = crypto_loop(
                cfg,
                tunnel,
                udp,
                udp_in_rx,
                tun_prio_rx,
                tun_bulk_rx,
                tun_out_prio_tx,
                tun_out_tx,
                rx_pool,
                tx_pool,
                tun_pool,
                tun_tx_pool,
            );
            if let Some(j) = journal {
                flows::CURRENT.scope(j, fut).await
            } else {
                fut.await
            }
        }))
    };

    let tun_read_pool = tun_pool.clone();
    let tun_read_plane = p.plane.clone();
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
            let mut rx_pkts = 0u64;
            let mut rx_bytes = 0u64;
            for pkt in batch.drain(..) {
                rx_pkts += 1;
                rx_bytes += pkt.len() as u64;
                if is_priority_outbound(&pkt) {
                    prio.push(pkt);
                } else {
                    bulk.push(pkt);
                }
            }
            tun_read_plane.read_tun_batch(rx_pkts, rx_bytes);
            if !prio.is_empty() && tun_prio_tx.send(std::mem::take(&mut prio)).await.is_err() {
                return Ok(());
            }
            if !bulk.is_empty() && tun_bulk_tx.send(std::mem::take(&mut bulk)).await.is_err() {
                return Ok(());
            }
        }
    };

    let plane = p.plane.clone();
    let tun_write_pool = tun_tx_pool.clone();
    let tun_writer = async {
        let mut scratch = TunWriteScratch::default();
        loop {
            let mut batch = tokio::select! {
                biased;
                maybe = tun_out_prio_rx.recv() => match maybe {
                    Some(b) => b,
                    None => break,
                },
                maybe = tun_out_rx.recv() => match maybe {
                    Some(mut b) => {
                        while b.len() < super::tun_io::TUN_BATCH {
                            match tun_out_rx.try_recv() {
                                Ok(more) => b.extend(more),
                                Err(_) => break,
                            }
                        }
                        b
                    }
                    None => break,
                },
            };
            let tx_bytes: u64 = batch
                .iter()
                .map(|b| b.len().saturating_sub(HEADROOM) as u64)
                .sum();
            let start = Instant::now();
            let written = dev.write_batch(&mut scratch, &mut batch).await?;
            plane.written_batch(written as u64, tx_bytes, start.elapsed());
            plane.protocols.record_bytes("wireguard", 0, tx_bytes);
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
    }
}

async fn udp_reader_loop(
    udp: Arc<BatchUdp>,
    tx: mpsc::Sender<Vec<Vec<u8>>>,
    pool: BufPool,
) -> io::Result<()> {
    let mut scratch = udp.make_recv_scratch();
    loop {
        let mut batch = Vec::with_capacity(UDP_BATCH);
        if udp
            .recv_batch(&mut scratch, &mut batch, &pool, UDP_BATCH)
            .await?
            > 0
            && tx.send(batch).await.is_err()
        {
            return Ok(());
        }
    }
}

/// Encrypt `plaintext` directly into a pooled buffer with zero intermediate copy.
fn push_encapsulated(
    tunnel: &mut Tunn,
    plaintext: &[u8],
    out: &mut Vec<Vec<u8>>,
    pool: &BufPool,
) -> io::Result<()> {
    let mut buf = pool.take();
    let need = (plaintext.len() + 64).max(148);
    if buf.capacity() < need {
        buf.reserve(need - buf.capacity());
    }
    buf.resize(need, 0);
    match tunnel.encapsulate(plaintext, &mut buf) {
        TunnResult::WriteToNetwork(bytes) => {
            let len = bytes.len();
            buf.truncate(len);
            out.push(buf);
            Ok(())
        }
        TunnResult::Done => {
            pool.put(buf);
            Ok(())
        }
        _ => {
            pool.put(buf);
            Err(inactive())
        }
    }
}

async fn flush_udp_batch(
    udp: &BatchUdp,
    batch: &mut Vec<Vec<u8>>,
    pool: &BufPool,
) -> io::Result<()> {
    if batch.is_empty() {
        return Ok(());
    }
    let res = udp.send_batch(batch).await;
    pool.put_batch(batch);
    res.map(|_| ())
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
    enc: &mut Vec<Vec<u8>>,
    tx_pool: &BufPool,
    now: Instant,
) -> io::Result<()> {
    let mut tx_bytes = 0u64;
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
        push_encapsulated(tunnel, bytes, enc, tx_pool)?;
        tx_bytes += bytes.len() as u64;
        meters.packet_at(cfg.ip, packet.flow, bytes.len(), 0, now);
    }
    if tx_bytes != 0 {
        cfg.plane.protocols.record_bytes("wireguard", tx_bytes, 0);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn crypto_loop(
    cfg: CryptoConfig,
    mut tunnel: Tunn,
    udp: Arc<BatchUdp>,
    mut udp_in_rx: mpsc::Receiver<Vec<Vec<u8>>>,
    mut tun_prio_rx: mpsc::Receiver<Vec<Vec<u8>>>,
    mut tun_bulk_rx: mpsc::Receiver<Vec<Vec<u8>>>,
    tun_out_prio_tx: mpsc::Sender<Vec<Vec<u8>>>,
    tun_out_tx: mpsc::Sender<Vec<Vec<u8>>>,
    rx_pool: BufPool,
    tx_pool: BufPool,
    tun_pool: BufPool,
    tun_tx_pool: BufPool,
) -> io::Result<()> {
    let mut ctrl_out = [0u8; 256];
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
    let mut enc_batch: Vec<Vec<u8>> = Vec::with_capacity(UDP_BATCH);

    if let TunnResult::WriteToNetwork(bytes) =
        tunnel.format_handshake_initiation(&mut ctrl_out, false)
    {
        let mut init = tx_pool.take();
        init.extend_from_slice(bytes);
        enc_batch.push(init);
        flush_udp_batch(&udp, &mut enc_batch, &tx_pool).await?;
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
                match tunnel.update_timers(&mut ctrl_out) {
                    TunnResult::WriteToNetwork(bytes) => {
                        let mut buf = tx_pool.take();
                        buf.extend_from_slice(bytes);
                        enc_batch.push(buf);
                        flush_udp_batch(&udp, &mut enc_batch, &tx_pool).await?;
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
                for bytes in opens.drain(now) {
                    if let Some(packet) = cfg.parse(&bytes, false) {
                        filter.outbound(&packet, now);
                        push_encapsulated(&mut tunnel, &bytes, &mut enc_batch, &tx_pool)?;
                        meters.packet_at(cfg.ip, packet.flow, bytes.len(), 0, now);
                    }
                }
                flush_udp_batch(&udp, &mut enc_batch, &tx_pool).await?;
            }
            rx_batch = udp_in_rx.recv() => {
                let Some(mut rx_batch) = rx_batch else {
                    return Ok(());
                };
                let now = Instant::now();
                let mut tun_prio_batch = Vec::new();
                let mut tun_batch = Vec::with_capacity(rx_batch.len());
                for datagram in &rx_batch {
                    if datagram.is_empty() {
                        continue;
                    }
                    let mut raw: &[u8] = datagram;
                    loop {
                        let mut dst = tun_tx_pool.take();
                        let need = HEADROOM + raw.len().max(148) + 64;
                        if dst.capacity() < need {
                            dst.reserve(need - dst.capacity());
                        }
                        dst.resize(need, 0);
                        let mut keep_len: Option<usize> = None;
                        let mut done_packet = false;
                        match tunnel.decapsulate(Some(cfg.remote_ip), raw, &mut dst[HEADROOM..]) {
                            TunnResult::WriteToNetwork(bytes) => {
                                let mut reply = tx_pool.take();
                                reply.extend_from_slice(bytes);
                                enc_batch.push(reply);
                            }
                            TunnResult::WriteToTunnelV4(bytes, _) => {
                                last = now;
                                done_packet = true;
                                if cfg.main
                                    && bifrost_proxy::vpn_egress::sync_packet::is_reply(bytes, cfg.ip)
                                {
                                    if let Some(pipe) = &cfg.channel {
                                        pipe.accept(bytes);
                                    }
                                } else if let Some(packet) = cfg.parse(bytes, true) {
                                    if cfg.main && dir.owns(&packet.flow) {
                                        queries.extend(dir.answer(&bytes[28..])?);
                                        cfg.private_ready
                                            .store(dir.responded, Ordering::Release);
                                        if dir.done() {
                                            cfg.tx.send_modify(|s| s.update(&tunnel, &dir, &seen));
                                            if cfg.probe {
                                                tun_pool.put(dst);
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
                                        let pkt_len = bytes.len();
                                        meters.packet_at(cfg.ip, packet.flow, 0, pkt_len, now);
                                        keep_len = Some(pkt_len);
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
                        if let Some(pkt_len) = keep_len {
                            dst.truncate(HEADROOM + pkt_len);
                            if is_priority_inbound(&dst[HEADROOM..]) {
                                tun_prio_batch.push(dst);
                            } else {
                                tun_batch.push(dst);
                            }
                        } else {
                            tun_tx_pool.put(dst);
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
                rx_pool.put_batch(&mut rx_batch);
                flush_udp_batch(&udp, &mut enc_batch, &tx_pool).await?;
                if !tun_prio_batch.is_empty() && tun_out_prio_tx.send(tun_prio_batch).await.is_err()
                {
                    return Ok(());
                }
                enqueue_nonblocking(&tun_out_tx, tun_batch, &tun_tx_pool, &cfg.plane);
            }
            prio_batch = tun_prio_rx.recv() => {
                let Some(mut prio_batch) = prio_batch else {
                    return Ok(());
                };
                let now = Instant::now();
                process_outbound_batch(
                    &cfg,
                    &mut tunnel,
                    &mut filter,
                    &mut opens,
                    &mut meters,
                    &prio_batch,
                    &mut enc_batch,
                    &tx_pool,
                    now,
                )?;
                tun_pool.put_batch(&mut prio_batch);
                while enc_batch.len() < UDP_BATCH {
                    let Ok(mut more) = tun_prio_rx.try_recv() else {
                        break;
                    };
                    process_outbound_batch(
                        &cfg,
                        &mut tunnel,
                        &mut filter,
                        &mut opens,
                        &mut meters,
                        &more,
                        &mut enc_batch,
                        &tx_pool,
                        now,
                    )?;
                    tun_pool.put_batch(&mut more);
                }
                flush_udp_batch(&udp, &mut enc_batch, &tx_pool).await?;
            }
            bulk_batch = tun_bulk_rx.recv() => {
                let Some(mut bulk_batch) = bulk_batch else {
                    return Ok(());
                };
                let now = Instant::now();
                process_outbound_batch(
                    &cfg,
                    &mut tunnel,
                    &mut filter,
                    &mut opens,
                    &mut meters,
                    &bulk_batch,
                    &mut enc_batch,
                    &tx_pool,
                    now,
                )?;
                tun_pool.put_batch(&mut bulk_batch);
                while enc_batch.len() < UDP_BATCH {
                    let Ok(mut more) = tun_bulk_rx.try_recv() else {
                        break;
                    };
                    process_outbound_batch(
                        &cfg,
                        &mut tunnel,
                        &mut filter,
                        &mut opens,
                        &mut meters,
                        &more,
                        &mut enc_batch,
                        &tx_pool,
                        now,
                    )?;
                    tun_pool.put_batch(&mut more);
                }
                flush_udp_batch(&udp, &mut enc_batch, &tx_pool).await?;
            }
        }
        if !queries.is_empty() {
            for packet in queries {
                push_encapsulated(&mut tunnel, &packet, &mut enc_batch, &tx_pool)?;
            }
            flush_udp_batch(&udp, &mut enc_batch, &tx_pool).await?;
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

        let mut gre = vec![0u8; 40];
        gre[0] = 0x45;
        gre[9] = 47;
        assert!(!is_priority_outbound(&gre));
        assert!(!is_priority_outbound(&[0x60; 40]));
        assert!(!is_priority_outbound(&[0x45; 10]));

        assert!(is_priority_inbound(&dns));
        assert!(is_priority_inbound(&bulk_udp));
        assert!(is_priority_inbound(&icmp));
        assert!(is_priority_inbound(&syn));
        assert!(!is_priority_inbound(&ack));
        assert!(!is_priority_inbound(&gre));
        assert!(!is_priority_inbound(&[0x60; 40]));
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
            assert!(HEADROOM >= 10);
        }
    }

    #[tokio::test]
    async fn flush_udp_batch_sends_and_recycles_buffers() {
        let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        a.connect(b.local_addr().unwrap()).await.unwrap();
        b.connect(a.local_addr().unwrap()).await.unwrap();

        let tx_udp = BatchUdp::new(a);
        let rx_udp = BatchUdp::new(b);
        let pool = BufPool::new(16, 2048);
        let mut batch = Vec::new();
        flush_udp_batch(&tx_udp, &mut batch, &pool).await.unwrap();
        assert_eq!(pool.len(), 0);

        batch.push(b"one".to_vec());
        batch.push(b"two".to_vec());
        flush_udp_batch(&tx_udp, &mut batch, &pool).await.unwrap();
        assert!(batch.is_empty());
        assert_eq!(pool.len(), 2);

        let mut scratch = rx_udp.make_recv_scratch();
        let mut got = Vec::new();
        while got.len() < 2 {
            rx_udp
                .recv_batch(&mut scratch, &mut got, &pool, UDP_BATCH)
                .await
                .unwrap();
        }
        assert_eq!(got, vec![b"one".to_vec(), b"two".to_vec()]);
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
                                // Leave ports 20001..20064 unanswered so the 64-slot open
                                // window saturates and `opens.ready()` drains deferred SYNs.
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
            tokio::time::sleep(Duration::from_millis(60)).await;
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
        assert!(profile.plane.tun_packets.load(Ordering::Relaxed) >= 1);
        server_task.abort();
    }
}
