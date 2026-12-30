//! Isolate inner TCP tuples so a new SYN cannot match an older TIME_WAIT
//! socket. The authenticated peer can recycle a source port immediately.
//! smoltcp handles the handshake, retransmission and flow control.
use super::*;
use futures_util::FutureExt;
use netstack_smoltcp::smoltcp::wire::{
    IpProtocol, IpVersion, Ipv4Packet, Ipv6Packet, TcpPacket, TcpSeqNumber,
};
use std::{collections::HashMap, future::Future};
use tokio::time::timeout;

// A full 192 KiB window sent at once can overflow the receiving UDP queue.
// Allow ACKs to release bytes immediately and otherwise pause only this flow
// until the next timer tick. Keep the full TCP window for longer paths.
const BURST_BYTES: usize = 24 * 1024;

type Tuple = (SocketAddr, SocketAddr);
type Packets = mpsc::Sender<Vec<u8>>;
pub(super) struct Header {
    tuple: Tuple,
    syn: bool,
    fin: bool,
    reset: bool,
    ack: Option<TcpSeqNumber>,
    end: TcpSeqNumber,
    payload: usize,
}

pub(super) fn header(data: &[u8]) -> Option<Header> {
    data.first()?;
    let (src, dst, proto, body) = match IpVersion::of_packet(data).ok()? {
        IpVersion::Ipv4 => {
            let ip = Ipv4Packet::new_checked(data).ok()?;
            (
                IpAddr::V4(ip.src_addr()),
                IpAddr::V4(ip.dst_addr()),
                ip.next_header(),
                ip.payload(),
            )
        }
        IpVersion::Ipv6 => {
            let ip = Ipv6Packet::new_checked(data).ok()?;
            (
                IpAddr::V6(ip.src_addr()),
                IpAddr::V6(ip.dst_addr()),
                ip.next_header(),
                ip.payload(),
            )
        }
    };
    if proto != IpProtocol::Tcp {
        return None;
    }
    let tcp = TcpPacket::new_checked(body).ok()?;
    Some(Header {
        tuple: (
            SocketAddr::new(src, tcp.src_port()),
            SocketAddr::new(dst, tcp.dst_port()),
        ),
        syn: tcp.syn() && !tcp.ack(),
        fin: tcp.fin(),
        reset: tcp.rst(),
        ack: tcp.ack().then(|| tcp.ack_number()),
        end: tcp.seq_number() + tcp.segment_len(),
        payload: tcp.payload().len(),
    })
}

#[derive(Default)]
pub(super) struct Pool {
    entries: HashMap<Tuple, Packets>,
    tasks: JoinSet<io::Result<()>>,
}

impl Pool {
    pub(super) fn forward(
        &mut self,
        h: Header,
        packet: Vec<u8>,
        session: &Session,
        output: &Packets,
    ) {
        if let Some(tx) = self.entries.get(&h.tuple).filter(|tx| !tx.is_closed()) {
            // netstack-smoltcp allocates a listener for every SYN. An
            // existing socket already retransmits its own SYN-ACK.
            if !h.syn {
                let _ = tx.try_send(packet);
            }
            return;
        }
        if !h.syn {
            return;
        }
        while self.tasks.try_join_next().is_some() {}
        if self.tasks.len() >= MAX_FLOWS {
            return;
        }
        self.entries.retain(|_, tx| !tx.is_closed());
        let (tx, rx) = mpsc::channel(128);
        let _ = tx.try_send(packet);
        self.entries.insert(h.tuple, tx);
        self.tasks.spawn(serve(rx, output.clone(), session.clone()));
    }
}

// Release the buffers after both FINs have been acknowledged. No payload
// or packet headers are modified. Do not drop a half-closed download.
#[derive(Default)]
struct Progress {
    fin: [Option<TcpSeqNumber>; 2],
    ack: [bool; 2],
    reset: bool,
    last_ack: Option<TcpSeqNumber>,
    burst: usize,
}
impl Progress {
    fn observe(&mut self, direction: usize, data: &[u8]) {
        let Some(h) = header(data) else { return };
        if direction == 1 {
            self.burst += h.payload;
        } else if let Some(ack) = h.ack {
            // Compare TCP sequence numbers before subtracting, including at wrap.
            // Duplicate and reordered ACKs must not open another burst.
            match self.last_ack {
                Some(prev) if ack > prev => {
                    self.burst = self.burst.saturating_sub(ack - prev);
                    self.last_ack = Some(ack);
                }
                None => self.last_ack = Some(ack),
                _ => {}
            }
        }
        self.reset |= h.reset;
        if h.fin {
            self.fin[direction] = Some(h.end);
        }
        let other = 1 - direction;
        if h.ack.is_some() && h.ack == self.fin[other] {
            self.ack[other] = true;
        }
    }
}
pub fn client_tuple(packet: &[u8]) -> Option<(SocketAddr, SocketAddr, bool)> {
    let h = header(packet)?;
    Some((h.tuple.0, h.tuple.1, h.syn))
}

/// Each local TCP connection owns its smoltcp socket set through the last
/// FIN acknowledgement. A recycled tuple cannot land in an old TIME_WAIT.
pub async fn client_flow<F: Future<Output = io::Result<()>>>(
    input: mpsc::Receiver<Vec<u8>>,
    output: Packets,
    mtu: u16,
    relay: impl FnOnce(InnerTcp<netstack_smoltcp::TcpStream>) -> F,
) -> io::Result<()> {
    pump(input, output, mtu, false, |io, _, _| relay(io)).await
}

async fn serve(
    input: mpsc::Receiver<Vec<u8>>,
    output: Packets,
    mut session: Session,
) -> io::Result<()> {
    pump(input, output, 1280, true, move |io, src, dst| async move {
        session.set_source(src);
        session.tcp(io, Address::SocketAddress(dst), false).await
    })
    .await
}

// Client packets are already classified as TCP by client_tuple or
// emitted by the TCP-only stack. Until the other half sends a FIN, only
// FIN/RST packets can change teardown state. The WireGuard peer also
// measures payload and ACK progress, so it still observes every packet.
fn closing(data: &[u8]) -> bool {
    let offset = match data.first().map(|byte| byte >> 4) {
        Some(4) => usize::from(data[0] & 15) * 4,
        Some(6) => 40,
        _ => return false,
    };
    data.get(offset + 13).is_some_and(|flags| flags & 5 != 0)
}

async fn pump<F: Future<Output = io::Result<()>>>(
    mut input: mpsc::Receiver<Vec<u8>>,
    output: Packets,
    mtu: u16,
    wireguard: bool,
    connect: impl FnOnce(InnerTcp<netstack_smoltcp::TcpStream>, SocketAddr, SocketAddr) -> F,
) -> io::Result<()> {
    // Amortize scheduling only when frames are already waiting. Never
    // wait to fill a batch or bypass the peer's per-packet pacing.
    const BATCH: usize = 16;
    let burst = if wireguard { BURST_BYTES } else { usize::MAX };
    let (stack, runner, _, tcp) = StackBuilder::default()
        .enable_tcp(true)
        .mtu(mtu.into())
        .tcp_recv_buffer_size(if wireguard { 128 * 1024 } else { 64 * 1024 })
        .tcp_send_buffer_size(if wireguard { 192 * 1024 } else { 64 * 1024 })
        .build()?;
    let (mut writer, mut reader) = stack.split();
    let mut tcp = tcp.ok_or_else(invalid)?;
    let relay = async move {
        let (io, src, dst) = timeout(Duration::from_secs(10), tcp.next())
            .await?
            .ok_or_else(invalid)?;
        connect(InnerTcp(io), src, dst).await
    };
    tokio::pin!(relay);
    let runner = runner.ok_or_else(invalid)?;
    tokio::pin!(runner);
    let mut progress = Progress::default();
    let mut result = None;
    let drain = tokio::time::sleep(Duration::ZERO);
    tokio::pin!(drain);
    let pause = tokio::time::sleep(Duration::ZERO);
    tokio::pin!(pause);
    loop {
        tokio::select! {
            r = &mut runner => return r,
            r = &mut relay, if result.is_none() => {
                result = Some(r);
                drain.as_mut().reset(tokio::time::Instant::now() + Duration::from_secs(30));
            }
            _ = &mut drain, if result.is_some() => return result.unwrap_or(Ok(())),
            packet = input.recv() => {
                let Some(mut packet) = packet else { return Ok(()) };
                for i in 1..=BATCH {
                    if wireguard || progress.fin[1].is_some() || closing(&packet) {
                        progress.observe(0, &packet);
                    }
                    // Poll the runner for capacity only if the write blocks.
                    tokio::select! {
                        biased;
                        r = writer.send(packet) => r?,
                        r = &mut runner => return r,
                    }
                    if wireguard || i == BATCH { break }
                    let Ok(next) = input.try_recv() else { break };
                    packet = next;
                }
            }
            _ = &mut pause, if progress.burst >= burst => progress.burst = 0,
            Some(frame) = reader.next(), if progress.burst < burst => {
                let mut packet = frame?;
                for i in 1..=BATCH {
                    if wireguard || progress.fin[0].is_some() || closing(&packet) {
                        progress.observe(1, &packet);
                    }
                    if progress.burst >= burst {
                        pause.as_mut().reset(tokio::time::Instant::now() + Duration::from_micros(1));
                    }
                    output.send(packet).await.map_err(|_| io::ErrorKind::BrokenPipe)?;
                    if wireguard || i == BATCH { break }
                    let Some(Some(next)) = reader.next().now_or_never() else { break };
                    packet = next?;
                }
            }
        }
        if progress.reset || progress.ack == [true, true] {
            if let Some(r) = result {
                return r;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::NoOpRulesResolver;
    use etherparse::PacketBuilder;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn client(port: u16, seq: u32, ack: Option<u32>, end: bool, body: &[u8]) -> Vec<u8> {
        let mut frame = Vec::new();
        let builder =
            PacketBuilder::ipv4([10, 31, 0, 2], [127, 0, 0, 1], 64).tcp(30901, port, seq, u16::MAX);
        let builder = if let Some(n) = ack {
            builder.ack(n)
        } else {
            builder.syn()
        };
        let builder = if end { builder.fin() } else { builder };
        builder.write(&mut frame, body).unwrap();
        frame
    }

    #[test]
    fn vpn_wireguard_burst_counts_only_forward_ack_progress() {
        let mut state = Progress::default();
        let start = u32::MAX - 4;
        state.observe(0, &client(443, 1, Some(start), false, &[]));
        state.observe(1, &client(443, start, Some(1), false, b"0123456789"));
        assert_eq!(state.burst, 10);
        for ack in [start, start - 1, 1, 1, u32::MAX] {
            state.observe(0, &client(443, 1, Some(ack), false, &[]));
        }
        assert_eq!(state.burst, 4);
        state.observe(0, &client(443, 1, Some(5), false, &[]));
        assert_eq!(state.burst, 0);
    }

    #[tokio::test]
    async fn vpn_wireguard_reuses_tcp_tuple_after_both_fin_acks() {
        exercise_reuse(b"pong").await;
    }

    #[tokio::test]
    async fn vpn_wireguard_large_reply_resumes_without_an_immediate_ack() {
        // The peer advertises a full window but withholds ACKs until the next burst.
        exercise_reuse(&[0x5a; 60 * 1024]).await;
    }

    #[test]
    fn teardown_fast_path_handles_tcp_options_ipv6_and_short_frames() {
        assert!(!closing(&[]));
        assert!(!closing(&[0x45]));
        assert!(!closing(&client(443, 1, None, false, &[])));
        assert!(closing(&client(443, 1, Some(2), true, &[])));
        let mut packet = vec![0; 60];
        packet[0] = 0x46;
        packet[37] = 4;
        assert!(closing(&packet));
        packet[0] = 0x60;
        assert!(!closing(&packet));
        packet[53] = 1;
        assert!(closing(&packet));
    }

    async fn exercise_reuse(reply: &'static [u8]) {
        let mut v6 = Vec::new();
        PacketBuilder::ipv6([1; 16], [2; 16], 64)
            .tcp(30901, 443, 44, 8192)
            .syn()
            .write(&mut v6, &[])
            .unwrap();
        assert!(header(&v6).unwrap().syn);
        assert!(header(&[]).is_none());

        let routes = Routes {
            inspection: None,
            rules: Arc::new(NoOpRulesResolver),
            dns: Arc::default(),
            policies: Arc::default(),
            private_network: super::private_network::NetworkSlot::default(),
        };
        let s = routes.session("wireguard", "peer", "127.0.0.1:51820".parse().unwrap());
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        let (output, mut rx) = mpsc::channel(16);
        let mut pool = Pool::default();
        let deliver = |pool: &mut Pool, frame: Vec<u8>| {
            pool.forward(header(&frame).unwrap(), frame, &s, &output)
        };
        let origin = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut conn, _) = server.accept().await.unwrap();
                let mut body = Vec::new();
                conn.read_to_end(&mut body).await.unwrap();
                assert_eq!(body, b"ping");
                conn.write_all(reply).await.unwrap();
                conn.shutdown().await.unwrap();
            }
        });
        timeout(Duration::from_secs(6), async {
            for seq in [123, 98765] {
                deliver(&mut pool, client(port, seq, None, false, &[]));
                deliver(&mut pool, client(port, seq, None, false, &[]));
                assert_eq!(pool.tasks.len(), 1);
                let syn_ack = header(&rx.recv().await.unwrap()).unwrap();
                assert_eq!(syn_ack.ack.unwrap().0 as u32, seq + 1);
                let peer = syn_ack.end.0 as u32;
                deliver(&mut pool, client(port, seq + 1, Some(peer), true, b"ping"));
                let mut received = Vec::new();
                loop {
                    let frame = rx.recv().await.unwrap();
                    let h = header(&frame).unwrap();
                    let ip = Ipv4Packet::new_checked(frame.as_slice()).unwrap();
                    let segment = TcpPacket::new_checked(ip.payload()).unwrap();
                    received.extend_from_slice(segment.payload());
                    if !h.fin && received.len() < reply.len().min(BURST_BYTES + 2048) {
                        continue;
                    }
                    deliver(
                        &mut pool,
                        client(port, seq + 6, Some(h.end.0 as u32), false, &[]),
                    );
                    if h.fin {
                        break;
                    }
                }
                assert_eq!(received, reply);
                pool.tasks.join_next().await.unwrap().unwrap().unwrap();
                deliver(
                    &mut pool,
                    client(
                        port,
                        seq + 6,
                        Some(peer.wrapping_add(reply.len() as u32 + 1)),
                        false,
                        &[],
                    ),
                );
                assert!(pool.tasks.is_empty());
            }
            origin.await.unwrap();
        })
        .await
        .unwrap();
    }
}
