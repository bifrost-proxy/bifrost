//! Single consumer. Only authenticated, parsed private packets reach this queue.
//! No async wait inside any policy, registry or scheduler guard.
use super::*;
use bifrost_policy::policy::devices::WireguardPlane;
use std::{collections::VecDeque, sync::atomic::Ordering::Relaxed};

const QUANTUM: usize = 2 * MTU;
const TARGET: Duration = Duration::from_millis(5);
const INTERVAL: Duration = Duration::from_millis(100);

struct Entry {
    packet: Forwarded,
    at: Instant,
}

#[derive(Default)]
struct Lane {
    packets: VecDeque<Entry>,
    credit: usize,
    above: Option<Instant>,
    interval: Option<Duration>,
}
#[derive(Default)]
struct Peer {
    flows: VecDeque<Tuple>,
    credit: usize,
}
#[derive(Default)]
struct Queue {
    lanes: HashMap<Tuple, Lane>,
    active: VecDeque<Ipv4Addr>,
    peers: HashMap<Ipv4Addr, Peer>,
    spare: VecDeque<Entry>,
    len: usize,
    bytes: usize,
    // Limit bulk admission by measured time in queue, not link speed.
    congested: bool,
}
impl Queue {
    fn push(&mut self, key: Tuple, entry: Entry, stats: &WireguardPlane) -> bool {
        let size = entry.packet.bytes.len();
        if size > MTU || self.len >= QUEUE || self.bytes + size > QUEUE * MTU {
            return false;
        }
        let lane = self.lanes.entry(key).or_insert_with(|| {
            // One outer turn per authenticated source, however many ports
            // it opens. The inner ring still orders packets within each flow.
            let peer = self.peers.entry(key.src).or_insert_with(|| {
                self.active.push_back(key.src);
                Peer {
                    credit: QUANTUM,
                    ..Peer::default()
                }
            });
            peer.flows.push_back(key);
            Lane {
                credit: QUANTUM,
                packets: std::mem::take(&mut self.spare),
                ..Lane::default()
            }
        });
        lane.packets.push_back(entry);
        self.len += 1;
        self.bytes += size;
        stats
            .sources_peak
            .fetch_max(self.peers.len() as u64, Relaxed);
        stats.queue_peak.fetch_max(self.len as u64, Relaxed);
        stats.bytes_peak.fetch_max(self.bytes as u64, Relaxed);
        true
    }
    fn pop(&mut self, now: Instant, stats: &WireguardPlane) -> Option<Forwarded> {
        while let Some(src) = self.active.pop_front() {
            let peer = self.peers.get_mut(&src).unwrap();
            let key = peer.flows.pop_front().unwrap();
            let lane = self.lanes.get_mut(&key).unwrap();
            let entry = lane.packets.pop_front().unwrap();
            let size = entry.packet.bytes.len();
            let delay = now.saturating_duration_since(entry.at);
            stats
                .max_delay_us
                .fetch_max(delay.as_micros() as u64, Relaxed);
            if delay >= TARGET {
                self.congested = true;
                stats.delayed_packets.fetch_add(1, Relaxed);
            } else if delay < TARGET / 2 && self.len < QUEUE / 8 {
                self.congested = false;
            }
            self.len -= 1;
            if self.len == 0 {
                self.congested = false;
            }
            self.bytes -= size;
            lane.credit -= size;
            let mut shed = false;
            if let Some(next) = lane.packets.front() {
                // Sustained delay with a backlog, never a single burst. Leave
                // FIN, SYN, RST, pure ACKs and bridge delivery untouched.
                if delay < TARGET || lane.packets.len() < 2 {
                    lane.above = None;
                    lane.interval = None;
                } else if now >= *lane.above.get_or_insert(now + INTERVAL)
                    && matches!(entry.packet.origin, ForwardOrigin::Wireguard { .. })
                    && (key.proto == 17
                        || (key.proto == 6 && size > 80 && entry.packet.bytes[33] & 7 == 0))
                {
                    shed = true;
                    // Shorten feedback only for sustained overload on this
                    // flow. Restore the full grace period when it drains.
                    let interval = (lane.interval.unwrap_or(INTERVAL) / 2).max(TARGET * 2);
                    lane.interval = Some(interval);
                    lane.above = Some(now + interval);
                }
                if next.packet.bytes.len() <= lane.credit {
                    peer.flows.push_front(key);
                } else {
                    lane.credit += QUANTUM;
                    peer.flows.push_back(key);
                }
            } else {
                if lane.packets.capacity() <= 32 {
                    self.spare = std::mem::take(&mut lane.packets);
                }
                self.lanes.remove(&key);
            }
            if let Some(next) = peer.flows.front() {
                peer.credit -= size;
                if self.lanes[next].packets[0].packet.bytes.len() <= peer.credit {
                    self.active.push_front(src);
                } else {
                    peer.credit += QUANTUM;
                    self.active.push_back(src);
                }
            } else {
                self.peers.remove(&src);
            }
            if !shed {
                return Some(entry.packet);
            }
            stats.delay_drops.fetch_add(1, Relaxed);
        }
        None
    }
}

struct Shared {
    queue: Mutex<Queue>,
    stats: Arc<WireguardPlane>,
}
#[derive(Clone)]
pub(super) struct Sender {
    shared: Arc<Shared>,
    ready: mpsc::Sender<()>,
}
pub(crate) struct Receiver {
    shared: Arc<Shared>,
    ready: mpsc::Receiver<()>,
    burst: usize,
}

pub(super) fn channel(stats: Arc<WireguardPlane>) -> (Sender, Receiver) {
    let shared = Arc::new(Shared {
        queue: Default::default(),
        stats,
    });
    let (tx, rx) = mpsc::channel(1);
    (
        Sender {
            shared: shared.clone(),
            ready: tx,
        },
        Receiver {
            shared,
            ready: rx,
            burst: 0,
        },
    )
}
impl Sender {
    pub(super) fn is_closed(&self) -> bool {
        self.ready.is_closed()
    }
    pub(super) fn enqueue(&self, key: Tuple, packet: Forwarded) -> io::Result<()> {
        let mut queue = self.shared.queue.lock();
        if self.is_closed() {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        // A saturated bulk sender should not crowd out handshakes or
        // sparse sources. Only signal congestion on established data flows.
        let watermark = if queue.congested {
            QUEUE / 4
        } else {
            QUEUE / 2
        };
        if queue.len >= watermark
            && key.proto == 6
            && packet.bytes.len() >= 40
            && packet.bytes[33] & 7 == 0
            && matches!(packet.origin, ForwardOrigin::Wireguard { .. })
            && queue.lanes.get(&key).is_some_and(|lane| {
                lane.packets.len() >= 8 && (packet.bytes.len() > 80 || queue.len >= QUEUE * 3 / 4)
            })
        {
            self.shared.stats.delay_drops.fetch_add(1, Relaxed);
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let wake = queue.len == 0;
        if !queue.push(
            key,
            Entry {
                packet,
                at: Instant::now(),
            },
            &self.shared.stats,
        ) {
            self.shared.stats.queue_full.fetch_add(1, Relaxed);
            return Err(io::ErrorKind::WouldBlock.into());
        }
        drop(queue);
        if wake {
            let _ = self.ready.try_send(());
        }
        Ok(())
    }
}

impl Receiver {
    pub(crate) async fn recv(&mut self) -> Option<Forwarded> {
        loop {
            // Pace busy peers cooperatively. Do not impose a timer on idle links.
            if self.burst >= 32 {
                self.burst = 0;
                tokio::task::yield_now().await;
            }
            if let Some(packet) = self
                .shared
                .queue
                .lock()
                .pop(Instant::now(), &self.shared.stats)
            {
                self.burst += 1;
                return Some(packet);
            }
            self.burst = 0;
            self.ready.recv().await?;
        }
    }
    #[cfg(test)]
    pub(crate) fn close(&mut self) {
        self.ready.close()
    }
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.shared.queue.lock().len
    }
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }
    #[cfg(test)]
    pub(crate) fn try_recv(&mut self) -> Result<Forwarded, ()> {
        self.shared
            .queue
            .lock()
            .pop(Instant::now(), &self.shared.stats)
            .ok_or(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn tuple(port: u16) -> Tuple {
        Tuple {
            src: "10.77.0.2".parse().unwrap(),
            dst: "10.77.0.3".parse().unwrap(),
            proto: 17,
            sport: port,
            dport: 80,
        }
    }
    fn packet(seq: u8, size: usize) -> Forwarded {
        Forwarded {
            policy_revision: 0,
            ha: None,
            bytes: vec![seq; size],
            origin: ForwardOrigin::Bridge {
                port: 1,
                generation: 0,
            },
        }
    }
    #[tokio::test]
    async fn sparse_flow_jumps_a_bulk_backlog_and_closure_wakes_reader() {
        let stats = Arc::new(WireguardPlane::default());
        let (tx, mut rx) = channel(stats.clone());
        for i in 0..64 {
            tx.enqueue(tuple(1), packet(i, MTU)).unwrap();
        }
        tx.enqueue(tuple(2), packet(99, 64)).unwrap();
        assert_eq!(stats.queue_peak.load(Relaxed), 65);
        assert_eq!(stats.bytes_peak.load(Relaxed), 64 * MTU as u64 + 64);
        for i in [0, 1, 99].into_iter().chain(2..64) {
            assert_eq!(rx.recv().await.unwrap().bytes[0], i);
        }
        assert!(rx.is_empty());
        let (v, _) = tokio::join!(rx.recv(), async {
            tokio::task::yield_now().await;
            drop(tx);
        });
        assert!(v.is_none());
    }
    #[test]
    fn many_ports_share_one_source_quantum() {
        let stats = WireguardPlane::default();
        let mut q = Queue::default();
        let at = Instant::now();
        for i in 0..32 {
            assert!(q.push(
                tuple(i),
                Entry {
                    packet: packet(i as u8, MTU),
                    at
                },
                &stats
            ));
        }
        let mut other = tuple(1);
        other.src = Ipv4Addr::new(10, 77, 0, 4);
        assert!(q.push(
            other,
            Entry {
                packet: packet(99, 60),
                at
            },
            &stats
        ));
        for seq in [0, 1, 99].into_iter().chain(2..32) {
            assert_eq!(q.pop(at + TARGET, &stats).unwrap().bytes[0], seq);
        }
        assert!(q.peers.is_empty());
        assert_eq!(stats.sources_peak.load(Relaxed), 2);
        assert_eq!(stats.delayed_packets.load(Relaxed), 33);
    }
    #[test]
    fn high_water_mark_preserves_sparse_data_and_control_packets() {
        let (_dir, _center, source, _, _) = super::super::flow_tests::setup_three_peers();
        let a = Arc::new(source);
        let make = |flags| {
            let mut p = packet(0, 128);
            p.bytes[33] = flags;
            p.origin = ForwardOrigin::Wireguard {
                source: a.clone(),
                source_ip: tuple(1).src,
                source_generation: 0,
                target_generation: 1,
            };
            p
        };
        let mut bulk = tuple(1);
        bulk.proto = 6;
        let (tx, mut rx) = channel(Arc::default());
        for _ in 0..QUEUE / 2 {
            tx.enqueue(bulk, make(16)).unwrap();
        }
        assert_eq!(
            tx.enqueue(bulk, make(16)).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        for flags in [1, 2, 4] {
            tx.enqueue(bulk, make(flags)).unwrap();
        }
        tx.enqueue(Tuple { sport: 2, ..bulk }, make(16)).unwrap();
        assert_eq!(tx.shared.stats.delay_drops.load(Relaxed), 1);
        let later = Instant::now() + TARGET;
        {
            let mut q = tx.shared.queue.lock();
            for _ in 0..8 {
                q.pop(later, &tx.shared.stats).unwrap();
            }
            assert!(q.congested);
        }
        assert!(tx.enqueue(bulk, make(16)).is_err());
        while rx.try_recv().is_ok() {}
        assert!(!tx.shared.queue.lock().congested);
        tx.enqueue(bulk, make(16)).unwrap();
    }
    #[test]
    fn persistent_delay_sheds_only_data_and_resets_when_drained() {
        let (_dir, _center, a, _, _) = super::super::flow_tests::setup_three_peers();
        let stats = WireguardPlane::default();
        let mut q = Queue::default();
        let at = Instant::now();
        for seq in 0..6 {
            let mut p = packet(seq, 256);
            p.origin = ForwardOrigin::Wireguard {
                source: Arc::new(a.clone()),
                source_ip: tuple(1).src,
                source_generation: 0,
                target_generation: 1,
            };
            assert!(q.push(tuple(1), Entry { packet: p, at }, &stats));
        }
        let first = at + TARGET;
        assert_eq!(q.pop(first, &stats).unwrap().bytes[0], 0);
        assert_eq!(q.pop(first + INTERVAL, &stats).unwrap().bytes[0], 2);
        assert_eq!(stats.delay_drops.load(Relaxed), 1);
        while q.pop(first + INTERVAL, &stats).is_some() {}
        assert!(q.lanes.is_empty() && q.active.is_empty() && q.bytes == 0);
        let (tx, _rx) = channel(Arc::default());
        for i in 0..QUEUE {
            tx.enqueue(tuple(1), packet(i as u8, 30)).unwrap();
        }
        assert_eq!(
            tx.enqueue(tuple(1), packet(1, 30)).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(tx.shared.stats.queue_full.load(Relaxed), 1);
    }
}
