//! Route each tuple to its own bounded stack. A busy flow can lose packets
//! (and rely on TCP retransmission) but cannot stall the TUN reader.
use super::*;
use std::sync::atomic::Ordering::Relaxed;

type Packets = mpsc::Sender<Vec<u8>>;
const MAX_STREAMS: usize = 1024;
pub(super) struct Pool {
    mtu: u16,
    entries: HashMap<(SocketAddr, SocketAddr), Packets>,
    tasks: JoinSet<()>,
    bufs: crate::tunnel::pool::BufPool,
}

impl Default for Pool {
    fn default() -> Self {
        Self::new(MTU)
    }
}

impl Pool {
    pub(super) fn new(mtu: u16) -> Self {
        Self {
            mtu,
            entries: HashMap::new(),
            tasks: JoinSet::new(),
            bufs: crate::tunnel::pool::BufPool::default(),
        }
    }
    pub(super) fn forward(
        &mut self,
        key: (SocketAddr, SocketAddr),
        syn: bool,
        packet: &[u8],
        exit: &Arc<Exit>,
        output: &mut egress::Output,
    ) {
        let plane = &exit.plane;
        if let Some(tx) = self.entries.get(&key).filter(|tx| !tx.is_closed()) {
            // The socket retransmits its own SYN-ACK. Sending another SYN to
            // netstack would allocate a duplicate listener for this tuple.
            if !syn {
                if let Ok(slot) = tx.try_reserve() {
                    let mut buf = self.bufs.take();
                    buf.extend_from_slice(packet);
                    slot.send(buf);
                } else {
                    plane.tcp_full.fetch_add(1, Relaxed);
                }
            }
            return;
        }
        if !syn {
            return;
        }
        while self.tasks.try_join_next().is_some() {}
        if self.tasks.len() >= MAX_STREAMS {
            plane.flow_limit.fetch_add(1, Relaxed);
            return;
        }
        if self.entries.len() >= MAX_STREAMS {
            self.entries.retain(|_, tx| !tx.is_closed());
        }
        let (tx, rx) = mpsc::channel(64);
        let _ = tx.try_send(packet.to_vec());
        self.entries.insert(key, tx);
        plane.tcp_admitted.fetch_add(1, Relaxed);
        let (src, dst) = key;
        let meter = flows::Meter::start(src, dst, "TCP", exit.protocol);
        let exit = exit.clone();
        let output = output.assign();
        let mtu = self.mtu;
        self.tasks.spawn(async move {
            let _active_tcp = exit.plane.enter_tcp();
            meter.attach_plane(exit.plane.clone());
            let r = bifrost_proxy::vpn_egress::client_flow(rx, output, mtu, |io| {
                exit.tcp_from(Some(src), io, dst, &meter)
            })
            .await;
            if r.is_err() {
                exit.plane.relay_errors.fetch_add(1, Relaxed);
            }
        });
    }
}
