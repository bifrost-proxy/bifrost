//! Bound simultaneous private TCP starts, leaving established traffic,
//! datagrams and WireGuard timers free to progress.
use super::*;
use crate::packets::Flow;
use std::collections::VecDeque;

const WINDOW: usize = 64;
// A slow or long-lived flow cannot permanently occupy a start slot.
const LEASE: Duration = Duration::from_millis(200);
const MAX_AGE: Duration = Duration::from_secs(3);
const LIMIT: usize = 4096;

#[derive(Default)]
pub(super) struct Opens {
    recent: VecDeque<(Flow, Instant)>,
    order: VecDeque<Flow>,
    waiting: HashMap<Flow, (Instant, Vec<u8>)>,
}

impl Opens {
    pub(super) fn pending(&self) -> bool {
        !self.order.is_empty()
    }
    pub(super) async fn ready(&self) {
        if self.recent.len() == WINDOW {
            tokio::time::sleep_until((self.recent[0].1 + LEASE).into()).await;
        }
    }
    fn expire(&mut self, now: Instant) {
        while self
            .recent
            .front()
            .is_some_and(|(_, since)| now.duration_since(*since) >= LEASE)
        {
            self.recent.pop_front();
        }
    }
    pub(super) fn defer(&mut self, key: Flow, bytes: &[u8], now: Instant) -> bool {
        self.expire(now);
        if !self.pending() && self.recent.len() < WINDOW {
            self.recent.push_back((key, now));
            return false;
        }
        // Keep only the latest SYN per tuple. Never synthesize retries or
        // enqueue beyond the bound. TCP can retransmit dropped opens.
        if let Some(entry) = self.waiting.get_mut(&key) {
            entry.0 = now;
            entry.1.clear();
            entry.1.extend_from_slice(bytes);
        } else if self.order.len() < LIMIT {
            self.order.push_back(key);
            self.waiting.insert(key, (now, bytes.to_vec()));
        }
        true
    }
    pub(super) fn finish(&mut self, key: Flow) {
        if let Some(i) = self.recent.iter().position(|(flow, _)| *flow == key) {
            self.recent.remove(i);
        }
        self.cancel(key);
    }
    pub(super) fn cancel(&mut self, key: Flow) {
        if let Some((_, bytes)) = self.waiting.get_mut(&key) {
            bytes.clear();
        }
    }
    pub(super) fn drain(&mut self, now: Instant) -> Vec<Vec<u8>> {
        self.expire(now);
        let mut batch = vec![];
        while self.recent.len() < WINDOW && batch.len() < 8 {
            let Some(key) = self.order.pop_front() else {
                break;
            };
            let (since, bytes) = self.waiting.remove(&key).unwrap();
            if !bytes.is_empty() && now.duration_since(since) < MAX_AGE {
                self.recent.push_back((key, now));
                batch.push(bytes);
            }
        }
        batch
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(i: usize) -> Flow {
        Flow {
            peer: Ipv4Addr::new(10, 77, 0, 2),
            local: i as u16 + 1,
            remote: 443,
            protocol: 6,
        }
    }

    #[tokio::test]
    async fn completion_admits_waiters_and_retries_keep_their_place() {
        let now = Instant::now();
        let mut q = Opens::default();
        for i in 0..WINDOW {
            assert!(!q.defer(key(i), &[1], now));
        }
        assert!(!q.pending());
        for i in WINDOW..=WINDOW + LIMIT {
            assert!(q.defer(key(i), &[1], now));
        }
        assert_eq!(q.order.len(), LIMIT);
        assert_eq!(q.waiting.len(), LIMIT);
        assert!(!q.waiting.contains_key(&key(WINDOW + LIMIT)));
        assert!(q.drain(now).is_empty());
        q.cancel(key(WINDOW));
        assert!(q.defer(key(WINDOW + 1), &[2], now));
        q.finish(key(0));
        q.ready().await;
        assert_eq!(q.drain(now), [vec![2]]);
        assert_eq!(q.recent.len(), WINDOW);
        assert_eq!(q.drain(now + LEASE), vec![vec![1]; 8]);
        assert!(q.drain(now + MAX_AGE).is_empty());
        assert!(!q.pending());
        assert!(q.waiting.is_empty());
    }

    #[tokio::test]
    async fn lease_wakes_even_without_replies() {
        let mut q = Opens::default();
        let now = Instant::now();
        for i in 0..=WINDOW {
            q.defer(key(i), &[1], now);
        }
        q.ready().await;
        assert_eq!(q.drain(Instant::now()), [vec![1]]);
        assert!(!q.pending());
    }
}
