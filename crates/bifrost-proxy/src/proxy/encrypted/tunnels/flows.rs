//! HY2 has no per-association close frame. Retire the oldest answered
//! single exchange under pressure, but never an unanswered or reused flow.
use super::*;
use tokio::task::{AbortHandle, Id};

#[derive(PartialEq, Debug)]
pub(super) enum Admission {
    Accepted,
    Reclaimed,
    Busy,
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Waiting,
    Answered(std::time::Instant),
    Persistent,
}

// Keep the original sender: an association may close and reuse its tuple
// while a reliable packet waits for space.
pub(super) struct BlockedPacket {
    pub(super) tx: mpsc::Sender<Vec<u8>>,
    pub(super) data: Vec<u8>,
}

struct Flow {
    tx: mpsc::Sender<Vec<u8>>,
    task: AbortHandle,
    state: State,
}

type Replies<K> = mpsc::Receiver<(Id, K, FlowReply)>;

pub(super) struct Flows<K> {
    map: HashMap<(K, Address), Flow>,
    tasks: JoinSet<io::Result<()>>,
    tx: ReplyQueue<K>,
    rx: Replies<K>,
    reliable: Option<(ReplyQueue<K>, Replies<K>)>,
    hy: bool,
    limit: usize,
    flow_channel_capacity: usize,
    tuning: bifrost_storage::TunnelTuning,
}

fn limit(value: Option<&str>, default_limit: usize) -> usize {
    value
        .and_then(|v| v.parse().ok())
        .filter(|v| (8..=2048).contains(v))
        .unwrap_or(default_limit)
}

impl<K: Copy + Eq + Hash + Send + 'static> Flows<K> {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn new(hy: bool) -> Self {
        Self::new_with_tuning(hy, bifrost_storage::TunnelTuning::default())
    }

    pub(super) fn new_with_tuning(hy: bool, tuning: bifrost_storage::TunnelTuning) -> Self {
        let reply_cap = (tuning.udp_reply_queue_capacity as usize).max(64);
        let flow_cap = (tuning.udp_flow_channel_capacity as usize).max(32);
        let default_limit = (tuning.udp_max_flows as usize).max(16);
        let (tx, rx) = mpsc::channel(reply_cap);
        Self {
            map: HashMap::new(),
            tasks: JoinSet::new(),
            tx,
            rx,
            reliable: None,
            hy,
            limit: if hy {
                limit(
                    std::env::var("BIFROST_HY2_UDP_FLOWS").ok().as_deref(),
                    default_limit,
                )
            } else {
                default_limit
            },
            flow_channel_capacity: flow_cap,
            tuning,
        }
    }

    pub(super) fn remove(&mut self, key: K) {
        self.map.retain(|(id, _), f| {
            if *id == key {
                f.task.abort();
                false
            } else {
                true
            }
        });
    }
    pub(super) fn active_len(&self) -> u32 {
        self.map.values().filter(|f| !f.tx.is_closed()).count() as u32
    }
    // Queued replies may outlive a close and subsequent reuse of the tuple.
    pub(super) async fn receive(&mut self) -> Option<(K, FlowReply)> {
        self.receive_ready(true).await
    }

    // A peer can withhold TUIC stream credit indefinitely. Leave those replies
    // in a bounded channel so native datagrams can still make progress.
    pub(super) async fn receive_ready(&mut self, can_write: bool) -> Option<(K, FlowReply)> {
        loop {
            let (generation, key, reply) = match &mut self.reliable {
                Some((_, reliable)) if can_write => tokio::select! {
                    message = reliable.recv() => message,
                    message = self.rx.recv() => message,
                },
                _ => self.rx.recv().await,
            }?;
            if self
                .map
                .get(&(key, reply.0.clone()))
                .is_some_and(|f| f.task.id() == generation)
            {
                return Some((key, reply));
            }
        }
    }
    pub(super) fn delivered(&mut self, key: K, addr: Address) {
        if let Some(f) = self.map.get_mut(&(key, addr)) {
            f.state = match f.state {
                State::Waiting => State::Answered(std::time::Instant::now()),
                _ => State::Persistent,
            };
        }
    }
    fn make_room(&mut self) -> Admission {
        self.map.retain(|_, f| !f.tx.is_closed());
        // Bound the number of cancelled tasks still waiting to be polled.
        if self.tasks.len() >= self.limit * 2 {
            return Admission::Full;
        }
        if self.map.len() < self.limit {
            return Admission::Accepted;
        }
        let oldest = self
            .map
            .iter()
            .filter_map(|(key, f)| match f.state {
                State::Answered(t) => Some((key.clone(), t)),
                _ => None,
            })
            .min_by_key(|(_, time)| *time);
        let Some((key, _)) = oldest else {
            return Admission::Full;
        };
        if let Some(f) = self.map.remove(&key) {
            f.task.abort();
        }
        Admission::Reclaimed
    }
    pub(super) fn forward(
        &mut self,
        s: &Session,
        key: K,
        addr: Address,
        data: Vec<u8>,
    ) -> Admission {
        self.try_forward(s, key, addr, data, false)
            .unwrap_or(Admission::Busy)
    }

    pub(super) fn try_forward(
        &mut self,
        s: &Session,
        key: K,
        addr: Address,
        data: Vec<u8>,
        reliable: bool,
    ) -> Result<Admission, BlockedPacket> {
        while let Some(result) = self.tasks.try_join_next() {
            if matches!(result, Ok(Err(_))) {
                tracing::debug!(protocol = s.protocol, "UDP flow stopped");
            }
        }
        let tuple = (key, addr.clone());
        if let Some(f) = self.map.get_mut(&tuple).filter(|f| !f.tx.is_closed()) {
            f.state = State::Persistent;
            return match f.tx.try_send(data) {
                Ok(()) => Ok(Admission::Accepted),
                Err(mpsc::error::TrySendError::Full(data)) => Err(BlockedPacket {
                    tx: f.tx.clone(),
                    data,
                }),
                Err(mpsc::error::TrySendError::Closed(_)) => Ok(Admission::Busy),
            };
        }
        let admission = self.make_room();
        if admission == Admission::Full {
            return Ok(admission);
        }
        let (tx, rx) = mpsc::channel(self.flow_channel_capacity);
        if tx.try_send(data).is_err() {
            return Ok(Admission::Busy);
        }
        let state = if self.hy && !routing::is_private_overlay_host(&addr.host()) {
            State::Waiting
        } else {
            State::Persistent
        };
        let replies = if reliable {
            &self
                .reliable
                .get_or_insert_with(|| mpsc::channel(self.tx.max_capacity()))
                .0
        } else {
            &self.tx
        };
        let task = self.tasks.spawn(relay(
            s.clone(),
            key,
            addr,
            rx,
            replies.clone(),
            self.tuning,
        ));
        self.map.insert(tuple, Flow { tx, task, state });
        Ok(admission)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn bounded_admission_preserves_busy_flows_and_rejects_stale_replies() {
        assert_eq!(limit(Some("0"), MAX_FLOWS), 128);
        assert_eq!(limit(Some("129"), MAX_FLOWS), 129);
        assert_eq!(limit(Some("2049"), MAX_FLOWS), 128);
        let mut flows = Flows::new(true);
        flows.limit = 3;
        let addr = Address::SocketAddress("127.0.0.1:53".parse().unwrap());
        for i in 0..3 {
            let (tx, mut rx) = mpsc::channel(1);
            let task = flows.tasks.spawn(async move {
                rx.recv().await;
                Ok(())
            });
            flows.map.insert(
                (i, addr.clone()),
                Flow {
                    tx,
                    task,
                    state: State::Waiting,
                },
            );
        }
        assert_eq!(flows.make_room(), Admission::Full);
        flows.delivered(0, addr.clone());
        flows.delivered(0, addr.clone());
        flows.delivered(1, addr.clone());
        let stale = flows.map[&(1, addr.clone())].task.id();
        assert_eq!(flows.make_room(), Admission::Reclaimed);
        assert_eq!(flows.active_len(), 2);
        let live = flows.map[&(0, addr.clone())].task.id();
        for id in [stale, live] {
            flows
                .tx
                .send((id, 0, (addr.clone(), vec![], None)))
                .await
                .unwrap();
        }
        assert_eq!(flows.receive().await.unwrap().0, 0);
        assert!(flows.rx.is_empty());
        // Saturating the reliable writers must not consume (or lose) the
        // queued reply. A stale generation must still be rejected on resume.
        let (tx, rx) = mpsc::channel(2);
        for (id, byte) in [(stale, 1), (live, 2)] {
            tx.send((id, 0, (addr.clone(), vec![byte], None)))
                .await
                .unwrap();
        }
        flows.reliable = Some((tx, rx));
        flows
            .tx
            .send((live, 0, (addr.clone(), vec![3], None)))
            .await
            .unwrap();
        let (_, (_, native, _)) = flows.receive_ready(false).await.unwrap();
        let (_, (_, reliable, _)) = flows.receive_ready(true).await.unwrap();
        assert_eq!(native, [3]);
        assert_eq!(reliable, [2]);
        flows.remove(0);
        assert_eq!(flows.active_len(), 1);
        assert_eq!(flows.make_room(), Admission::Accepted);
    }
    #[tokio::test]
    async fn pressure_keeps_active_socket_and_blocks_if_no_slot_is_reusable() {
        let dir = tempfile::tempdir().unwrap();
        let routes = Routes {
            inspection: None,
            rules: Arc::new(crate::server::NoOpRulesResolver),
            dns: Arc::default(),
            policies: Arc::new(bifrost_policy::policy::Center::open(dir.path())),
            private_network: wireguard::private_network::NetworkSlot::default(),
        };
        let session = routes.session("hysteria2", "test", "127.0.0.1:1234".parse().unwrap());
        let mut flows = Flows::new(true);
        flows.limit = 2;
        let echo = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = Address::SocketAddress(echo.local_addr().unwrap());
        let mut original = None;
        timeout(Duration::from_secs(10), async {
            for (id, expect) in [
                (0, Admission::Accepted),
                (0, Admission::Accepted),
                (1, Admission::Accepted),
                (2, Admission::Reclaimed),
                (0, Admission::Accepted),
                (2, Admission::Accepted),
            ] {
                assert_eq!(flows.forward(&session, id, addr.clone(), vec![id]), expect);
                let mut packet = [0u8; 2];
                let (n, peer) = echo.recv_from(&mut packet).await.unwrap();
                assert_eq!(&packet[..n], &[id]);
                if id == 0 {
                    assert_eq!(*original.get_or_insert(peer), peer);
                }
                echo.send_to(&packet[..n], peer).await.unwrap();
                let (received, (target, bytes, _)) = flows.receive().await.unwrap();
                assert_eq!((received, &target, bytes), (id, &addr, vec![id]));
                flows.delivered(id, target);
            }
            assert_eq!(
                flows.forward(&session, 3, addr.clone(), vec![3]),
                Admission::Full
            );
            for _ in 0..flows.flow_channel_capacity {
                assert_eq!(
                    flows.forward(&session, 0, addr.clone(), vec![0]),
                    Admission::Accepted
                );
            }
            assert_eq!(
                flows.forward(&session, 0, addr.clone(), vec![0]),
                Admission::Busy
            );
            flows.remove(0);
            flows.remove(2);
            assert_eq!(flows.active_len(), 0);
            assert!(matches!(
                flows.try_forward(&session, 4, addr.clone(), vec![4], true),
                Ok(Admission::Accepted)
            ));
            let mut packet = [0; 2];
            let (n, peer) = echo.recv_from(&mut packet).await.unwrap();
            echo.send_to(&packet[..n], peer).await.unwrap();
            assert!(
                timeout(Duration::from_millis(30), flows.receive_ready(false))
                    .await
                    .is_err()
            );
            let (key, (_, data, _)) = flows.receive_ready(true).await.unwrap();
            assert_eq!((key, data), (4, vec![4]));
        })
        .await
        .unwrap();
    }
}
