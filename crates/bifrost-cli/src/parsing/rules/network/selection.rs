//! One pool per rule publication. In-flight requests hold a ticket, never the
//! pool, so a late failure cannot poison a new rule set or a later selection.
use super::*;
use std::sync::Weak;
use tokio::sync::Notify;

const PERIOD: Duration = Duration::from_secs(5);
const HYSTERESIS: Duration = Duration::from_millis(10);

pub(super) struct Pool {
    name: String,
    nodes: Vec<String>,
    state: RwLock<State>,
    wake: Notify,
    automatic: bool,
}

#[derive(Default)]
struct State {
    current: Option<Arc<Ticket>>,
    available: Vec<(Duration, usize)>,
    cooling: HashMap<usize, Instant>,
}

#[derive(Debug)]
struct Ticket {
    pool: Weak<Pool>,
    index: usize,
}

impl bifrost_proxy::UpstreamFeedback for Ticket {
    fn failed(&self) {
        let Some(pool) = self.pool.upgrade() else {
            return;
        };
        let mut state = pool.state.write();
        if !state
            .current
            .as_deref()
            .is_some_and(|active| std::ptr::eq(active, self))
        {
            return;
        }
        let now = Instant::now();
        state.cooling.insert(self.index, now + PERIOD);
        pool.select(&mut state, now);
        // Only one failure per selection reaches here. Notify retains a permit
        // if a probe is still running. Never replay the triggering request.
        pool.wake.notify_one();
    }
}

impl Pool {
    pub(super) fn new(name: String, mut nodes: Vec<String>, automatic: bool) -> Arc<Self> {
        let mut seen = HashSet::new();
        nodes.retain(|node| seen.insert(node.clone()));
        let pool = Arc::new(Self {
            name,
            nodes,
            automatic,
            state: RwLock::default(),
            wake: Notify::new(),
        });
        if !automatic && !pool.nodes.is_empty() {
            pool.state.write().current = Some(Arc::new(Ticket {
                pool: Weak::new(),
                index: 0,
            }));
        }
        pool
    }

    // Carry over observations, never the ticket held by old requests. A
    // failure on a retired publication must not evict the current choice.
    pub(super) fn inherit(self: &Arc<Self>, old: &Self) {
        if !self.automatic || !old.automatic || self.nodes != old.nodes {
            return;
        }
        let old = old.state.read();
        let mut state = self.state.write();
        state.available.clone_from(&old.available);
        state.cooling.clone_from(&old.cooling);
        state.current = old.current.as_ref().map(|ticket| {
            Arc::new(Ticket {
                pool: Arc::downgrade(self),
                index: ticket.index,
            })
        });
    }

    pub(super) fn read(&self) -> Option<(String, bifrost_proxy::SelectionFeedback)> {
        let ticket = self.state.read().current.clone()?;
        Some((
            self.nodes[ticket.index].clone(),
            self.automatic.then_some(ticket),
        ))
    }

    fn select(self: &Arc<Self>, state: &mut State, now: Instant) {
        state.cooling.retain(|_, until| now < *until);
        let mut eligible = state
            .available
            .iter()
            .filter(|(_, index)| !state.cooling.contains_key(index));
        let best = eligible.next().copied();
        if let (Some(active), Some((latency, index))) = (&state.current, best) {
            if active.index == index
                || eligible.any(|&(d, i)| i == active.index && d <= latency + HYSTERESIS)
            {
                return;
            }
        } else if state.current.is_none() && best.is_none() {
            return;
        }
        state.current = best.map(|(_, index)| {
            Arc::new(Ticket {
                pool: Arc::downgrade(self),
                index,
            })
        });
        tracing::info!(
            name = %self.name,
            node = ?best.map(|(_, index)| index),
            rtt_ms = ?best.map(|(latency, _)| latency.as_millis()),
            "upstream selection changed"
        );
    }

    fn publish(self: &Arc<Self>, mut samples: Vec<(Duration, usize)>, now: Instant) {
        samples.sort_unstable();
        let mut state = self.state.write();
        state.available = samples;
        self.select(&mut state, now);
    }

    pub(super) async fn run(self: Arc<Self>) {
        loop {
            let mut probes = tokio::task::JoinSet::new();
            for (i, endpoint) in self.nodes.iter().cloned().enumerate() {
                probes.spawn(async move { Some((probe(&endpoint).await?, i)) });
            }
            let mut available = Vec::new();
            while let Some(result) = probes.join_next().await {
                if let Ok(Some(sample)) = result {
                    available.push(sample);
                }
            }
            self.publish(available, Instant::now());
            tokio::select! {
                _ = self.wake.notified() => {}
                _ = tokio::time::sleep(PERIOD) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_once_then_promote_standby_and_ignore_late_errors() {
        let pool = Pool::new(
            "pool".into(),
            vec!["a".into(), "a".into(), "b".into()],
            true,
        );
        let now = Instant::now();
        let samples = vec![(Duration::ZERO, 0), (HYSTERESIS, 1)];
        assert!(pool.read().is_none());
        pool.publish(samples.clone(), now);
        let (a, first) = pool.read().unwrap();
        assert_eq!(a, "a");
        let ticket = first.unwrap();
        ticket.failed();
        ticket.failed();
        pool.publish(samples.clone(), now);
        assert_eq!(pool.read().unwrap().0, "b");
        let back = pool.read().unwrap().1.unwrap();
        back.failed();
        pool.publish(samples.clone(), now);
        assert!(pool.read().is_none());
        pool.publish(samples.clone(), Instant::now() + PERIOD);
        ticket.failed();
        assert_eq!(pool.read().unwrap().0, "a");
        pool.publish(
            vec![(HYSTERESIS, 0), (Duration::ZERO, 1)],
            Instant::now() + PERIOD,
        );
        assert_eq!(pool.read().unwrap().0, "a");
        pool.publish(
            vec![(PERIOD, 0), (Duration::ZERO, 1)],
            Instant::now() + PERIOD,
        );
        assert_eq!(pool.read().unwrap().0, "b");
        pool.publish(vec![], now);
        assert!(pool.read().is_none());
        drop(pool);
        ticket.failed();
    }

    #[test]
    fn publication_preserves_only_unchanged_groups_and_isolates_feedback() {
        let build = || Pool::new("pool".into(), vec!["a".into(), "b".into()], true);
        let old = build();
        let now = Instant::now();
        let samples = vec![(Duration::ZERO, 0), (HYSTERESIS, 1)];
        old.publish(samples.clone(), now);
        old.read().unwrap().1.unwrap().failed();
        let fresh = build();
        fresh.inherit(&old);
        old.read().unwrap().1.unwrap().failed();
        assert_eq!(fresh.read().unwrap().0, "b");
        fresh.publish(samples, now);
        assert_eq!(fresh.read().unwrap().0, "b");
        fresh.read().unwrap().1.unwrap().failed();
        assert!(fresh.read().is_none());
        let changed = Pool::new("pool".into(), vec!["c".into()], true);
        changed.inherit(&fresh);
        assert!(changed.read().is_none());
        let fixed = Pool::new("pool".into(), vec!["a".into(), "b".into()], false);
        fixed.inherit(&fresh);
        assert!(fixed.read().unwrap().1.is_none());
        let automatic = build();
        automatic.inherit(&fixed);
        assert!(automatic.read().is_none());
    }

    #[tokio::test]
    async fn manual_selection_has_no_feedback_and_unavailable_nodes_fail_closed() {
        let pool = Pool::new("pool".into(), vec!["one".into(), "two".into()], false);
        let (endpoint, feedback) = pool.read().unwrap();
        assert_eq!(endpoint, "one");
        assert!(feedback.is_none());
        let node = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let pool = Pool::new(
            "pool".into(),
            vec![format!("http://{}", node.local_addr().unwrap())],
            true,
        );
        let job = tokio::spawn(pool.clone().run());
        tokio::time::timeout(Duration::from_secs(2), async {
            node.accept().await.unwrap();
            while pool.read().is_none() {
                tokio::task::yield_now().await;
            }
            pool.read().unwrap().1.unwrap().failed();
            assert!(pool.read().is_none());
            node.accept().await.unwrap();
        })
        .await
        .unwrap();
        job.abort();
    }
}
