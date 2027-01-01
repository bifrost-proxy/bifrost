//! Per authenticated QUIC connection, above Quinn's native pacing and loss
//! recovery. Only limit outstanding stream bytes, never revoke MAX_DATA credit.
use bifrost_admin::vpn::quic_metrics::{AdaptiveWindow, QuicConnectionHandle};
use bifrost_storage::{CongestionControl, QuicTuning};
use parking_lot::Mutex;
use quinn::{Connection, ConnectionStats};
use std::{
    collections::VecDeque,
    hash::{BuildHasher, Hash, RandomState},
    sync::{
        atomic::{AtomicUsize, Ordering},
        LazyLock,
    },
    time::{Duration, Instant},
};
use tokio::task::JoinSet;

const SAMPLE: Duration = Duration::from_millis(500);
// A blocked stream may require this many flights for retransmissions.
const REPAIR_FLIGHTS: u64 = 10;
// Undo at most one maximum pressure cut in a recovery probe.
const MAX_CUT: u64 = 8;
const FLOOR: u64 = 512 * 1024;
const BUDGET: u64 = 128 * 1024 * 1024;
const TTL: Duration = Duration::from_secs(300);
const CAPACITY: usize = 256;
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
static HISTORY: Mutex<History> = Mutex::new(History(VecDeque::new()));
static HASH: LazyLock<RandomState> = LazyLock::new(RandomState::new);

// Store only confirmed limits under opaque, process-local identifiers.
struct History(VecDeque<(u64, Instant, u64)>);

impl History {
    fn lookup(&self, key: u64, now: Instant) -> Option<u64> {
        self.0
            .iter()
            .find(|(k, at, _)| *k == key && now.saturating_duration_since(*at) < TTL)
            .map(|entry| entry.2)
    }

    fn update(&mut self, key: u64, now: Instant, value: Option<u64>) {
        self.0.retain(|(k, _, _)| *k != key);
        if let Some(limit) = value {
            if self.0.len() == CAPACITY {
                self.0.pop_front();
            }
            self.0.push_back((key, now, limit));
        }
    }
}

#[derive(Default)]
struct Active(bool);
impl Active {
    fn set(&mut self, sending: bool) -> usize {
        if self.0 != sending {
            self.0 = sending;
            if sending {
                ACTIVE.fetch_add(1, Ordering::Relaxed);
            } else {
                ACTIVE.fetch_sub(1, Ordering::Relaxed);
            }
        }
        ACTIVE.load(Ordering::Relaxed).max(1)
    }
}
impl Drop for Active {
    fn drop(&mut self) {
        self.set(false);
    }
}

#[derive(Clone, Copy)]
struct Load {
    rate: u64,
    net_rate: u64,
    loss_window: Option<u64>,
    repair_window: Option<u64>,
    disrupted: bool,
    arm_reopen: bool,
    delivered_flight: u64,
    pressured: bool,
    can_probe: bool,
    headroom: u64,
}

fn observe(old: ConnectionStats, now: ConnectionStats, elapsed: Duration) -> Option<Load> {
    let packets = now.path.sent_packets.saturating_sub(old.path.sent_packets);
    let bytes = now.udp_tx.bytes.saturating_sub(old.udp_tx.bytes);
    if elapsed.is_zero()
        || elapsed > SAMPLE * 4
        || packets < 32
        || bytes < 32768
        || now.frame_tx.stream.saturating_sub(old.frame_tx.stream) < 16
    {
        return None;
    }
    let rate = (bytes as f64 / elapsed.as_secs_f64()) as u64;
    let lost = now.path.lost_packets.saturating_sub(old.path.lost_packets);
    // A gross TX sample includes retransmissions. Loss declarations can
    // straddle intervals, so never use one sample as a delivery estimate.
    let lost_bytes = now.path.lost_bytes.saturating_sub(old.path.lost_bytes);
    let net_rate = (bytes.saturating_sub(lost_bytes) as f64 / elapsed.as_secs_f64()) as u64;
    let min = now.path.min_rtt;
    let rtt = now.path.rtt;
    let delay =
        !min.is_zero() && rtt.saturating_sub(min) > (min / 2).max(Duration::from_millis(20));
    let queued =
        !min.is_zero() && rtt.saturating_sub(min) >= (min / 10).max(Duration::from_millis(5));
    let bdp = (net_rate as f64 * rtt.as_secs_f64()) as u64;
    let measured = !rtt.is_zero() && rtt <= elapsed / 4 && net_rate > 0;
    let severe = lost.saturating_mul(4) >= packets && lost_bytes.saturating_mul(4) >= bytes;
    let high_loss = lost.saturating_mul(10) >= packets && lost_bytes.saturating_mul(10) >= bytes;
    // Quinn retains selectively ACKed stream bytes behind a missing prefix.
    // With stable RTT a retransmission can itself be lost several times.
    // Budget for those flights without increasing Quinn's congestion window.
    let stable = measured && !min.is_zero() && rtt.saturating_sub(min) <= min / 5;
    let repair = stable && high_loss;
    let retained = if repair {
        // A retransmission also consumes a flight. Include that cost, but
        // never let wire rate alone inflate a small or stalled connection.
        // A fresh STREAM_DATA_BLOCKED means the sender reached a peer
        // stream limit. Leave extra room for repairs on busy paths only.
        // Do not size a connection from cumulative counts or DATA_BLOCKED.
        let flights = if bdp >= FLOOR / 2
            && now.frame_tx.stream_data_blocked > old.frame_tx.stream_data_blocked
        {
            REPAIR_FLIGHTS
        } else {
            6
        };
        let useful = bdp.saturating_mul(flights);
        let wire = (rate as f64 * rtt.as_secs_f64()) as u64;
        wire.saturating_mul(flights)
            .min(useful.saturating_add(useful.saturating_sub(FLOOR)))
    } else {
        bdp.saturating_add(bdp / 4)
    };
    let loss_window = (measured && high_loss && (delay || severe)).then_some(retained.max(FLOOR));
    let headroom = if repair && severe {
        // A stale, inflated cwnd alone must never allow a severe-loss probe.
        retained
    } else {
        bdp.saturating_mul(3).max(now.path.cwnd.saturating_mul(2))
    };
    let severe_burst =
        measured && lost.saturating_mul(2) >= packets && lost_bytes.saturating_mul(2) >= bytes;
    Some(Load {
        rate,
        net_rate,
        loss_window,
        repair_window: repair.then_some(retained),
        // Only severe delay (>50% & >20 ms) or >=50% loss burst rejects an
        // active reopen trial; normal ~5-10 ms pacing ripples must not roll back.
        disrupted: delay || severe_burst,
        // Arm reopen on any queued bottleneck (even when BBR holds queue delay
        // down to ~5-10 ms) or >=50% loss burst.
        arm_reopen: delay || queued || severe_burst,
        delivered_flight: if repair && lost_bytes < bytes / 2 && lost < packets / 2 {
            bdp
        } else {
            0
        },
        can_probe: measured && !min.is_zero() && !delay && (!severe || repair),
        pressured: delay || lost.saturating_mul(50) >= packets,
        headroom: headroom.max(FLOOR),
    })
}

// A temporary bottleneck can hide a large increase in available capacity.
// Track only a cut actually made on this connection, never a cached hint.
#[derive(Default)]
enum Reopen {
    #[default]
    Inactive,
    Cut {
        before: u64,
        stable: bool,
        attempts: u8,
    },
    Trial {
        before: u64,
        rate: u64,
        attempts: u8,
    },
}

struct Policy {
    max: u64,
    decision: AdaptiveWindow,
    bad: u8,
    good: u8,
    probe_limit: u64,
    cooldown: u8,
    hint: Option<u64>,
    previous_loss_window: Option<u64>,
    probe_rate: u64,
    recent_repair: u64,
    reopen: Reopen,
}

impl Policy {
    fn new(max: u64, hint: Option<u64>) -> Self {
        Self {
            max,
            hint,
            previous_loss_window: None,
            probe_rate: 0,
            recent_repair: 0,
            reopen: Reopen::default(),
            bad: 0,
            good: 0,
            probe_limit: 0,
            cooldown: 0,
            decision: AdaptiveWindow {
                reason: "baseline",
                previous_bytes: max,
                window_bytes: max,
                before_bytes_sec: 0,
                after_bytes_sec: None,
                rollbacks: 0,
            },
        }
    }

    fn change(&mut self, reason: &'static str, limit: u64, rate: u64) {
        if limit == self.decision.window_bytes {
            return;
        }
        self.decision = AdaptiveWindow {
            reason,
            previous_bytes: self.decision.window_bytes,
            window_bytes: limit,
            before_bytes_sec: rate,
            after_bytes_sec: None,
            rollbacks: self.decision.rollbacks,
        };
        self.previous_loss_window = None;
        self.bad = 0;
        self.good = 0;
    }

    // Return a history mutation only once a probe has been evaluated.
    fn step(&mut self, load: Option<Load>, active: usize) -> Option<Option<u64>> {
        let Some(mut load) = load else {
            self.reopen = Reopen::Inactive;
            self.recent_repair = 0;
            self.previous_loss_window = None;
            self.bad = 0;
            self.good = 0;
            self.cooldown = 0;
            self.change("idle", self.max, 0);
            return None;
        };
        let ceiling = self.max.min((BUDGET / active as u64).max(FLOOR));
        // A blocked stream delivers less and would otherwise shrink its own
        // retention budget again. Age the high-water mark by 1/32 per sample
        // (about 11 s half-life). Never use it to override a queue signal.
        self.recent_repair -= self.recent_repair.div_ceil(32);
        if let Some(repair) = load.repair_window {
            self.recent_repair = self.recent_repair.max(repair).min(ceiling);
            load.headroom = load.headroom.max(self.recent_repair);
            if let Some(limit) = &mut load.loss_window {
                *limit = (*limit).max(self.recent_repair);
            }
        } else if self.recent_repair != 0 && load.loss_window.is_some() {
            // Do not mix a repair sample with a new congestion event.
            self.recent_repair = 0;
            self.previous_loss_window = None;
            self.bad = 0;
        }
        let current = self.decision.window_bytes;
        if current > ceiling {
            self.reopen = Reopen::Inactive;
            self.change("fair_share", ceiling, load.rate);
            return None;
        }
        if self.decision.after_bytes_sec.is_none() {
            self.decision.after_bytes_sec = Some(load.rate);
            if self.decision.reason == "pressure" {
                if load.net_rate < self.probe_rate.saturating_mul(3) / 4 {
                    self.reopen = Reopen::Inactive;
                    self.decision.rollbacks = self.decision.rollbacks.saturating_add(1);
                    self.change(
                        "rollback",
                        self.decision.previous_bytes.min(ceiling),
                        load.rate,
                    );
                    self.cooldown = 8;
                    return Some(None);
                }
                return Some(Some(current));
            }
        }
        // A small send buffer also limits the delivered rate used to size
        // it. Break that feedback loop for one sample after a queue or loss burst.
        // The transport's congestion window and pacer still govern packets.
        match &mut self.reopen {
            Reopen::Cut {
                before,
                stable,
                attempts,
            } => {
                let ready = self.cooldown == 0
                    && load.delivered_flight.saturating_mul(REPAIR_FLIGHTS) >= current;
                let target = (*before).min(current.saturating_mul(MAX_CUT)).min(ceiling);
                if ready && *stable && target >= current.saturating_mul(2) {
                    self.reopen = Reopen::Trial {
                        before: *before,
                        rate: load.net_rate,
                        attempts: *attempts,
                    };
                    self.change("recovery", target, load.rate);
                    return None;
                }
                *stable = ready;
            }
            Reopen::Trial {
                before,
                rate,
                attempts,
            } => {
                let useful = !load.disrupted
                    && load.can_probe
                    && load.net_rate >= rate.saturating_add(*rate / 8);
                let prev_before = *before;
                let prev_attempts = *attempts;
                self.reopen = Reopen::Inactive;
                if !useful {
                    let restored = self.decision.previous_bytes.min(ceiling);
                    self.decision.rollbacks = self.decision.rollbacks.saturating_add(1);
                    self.change("rollback", restored, load.rate);
                    self.recent_repair = 0;
                    // Congestion-aware exponential cooldown:
                    // - Real disruption or invalid feedback: full 8 -> 16 -> 32 samples (4s -> 8s -> 16s).
                    // - Clean unqueued probe (no harm done, just waiting for bottleneck to lift):
                    //   shorter 2 -> 4 -> 8 -> 16 samples (1s -> 2s -> 4s -> 8s) so post-release
                    //   recovery is not paralyzed for 4 full seconds.
                    self.cooldown = if load.disrupted || !load.can_probe {
                        8u8.saturating_mul(1u8 << prev_attempts.min(2))
                    } else {
                        2u8.saturating_mul(1u8 << prev_attempts.min(3))
                    };
                    self.reopen = Reopen::Cut {
                        before: prev_before,
                        stable: false,
                        attempts: prev_attempts.saturating_add(1),
                    };
                    return Some(None);
                }
            }
            Reopen::Inactive => {}
        }

        // A full 50% step can strand a stream just below its measured
        // repair budget. Only stable loss samples can justify a partial
        // step. Ignore marginal changes to avoid tracking sample noise.
        let full = (current + current / 2).min(ceiling);
        let next = match load.repair_window {
            Some(_) if load.headroom >= current + current / 8 => full.min(load.headroom),
            _ => full,
        };
        let probe = load.can_probe && next > current && load.headroom >= next;
        if self.cooldown > 0 {
            self.cooldown -= 1;
        } else if load.pressured && !probe {
            self.good = 0;
            self.bad = self.bad.saturating_add(1);
            let sustained = self.previous_loss_window.zip(load.loss_window);
            self.previous_loss_window = load.loss_window;
            if self.bad >= 2 {
                let target = if let Some((first, second)) = sustained {
                    // Keep the better sample and bound the first reduction.
                    first.max(second).max(current / MAX_CUT)
                } else {
                    self.hint
                        .take()
                        .unwrap_or(current / 2)
                        .clamp(current / 2, current)
                        .max(load.headroom)
                };
                if target < current {
                    if load.arm_reopen {
                        let (before, attempts) = match self.reopen {
                            Reopen::Cut {
                                before, attempts, ..
                            } => (before.max(current), attempts),
                            _ => (current, 0),
                        };
                        self.reopen = Reopen::Cut {
                            before,
                            stable: false,
                            attempts,
                        };
                    } else if let Reopen::Cut { stable, .. } = &mut self.reopen {
                        // Preserve an already-armed bottleneck reopen across a
                        // follow-up low-delay cut while requiring fresh stability.
                        *stable = false;
                    }
                    self.probe_rate = load.net_rate;
                    self.change("pressure", target, load.rate);
                }
            }
        } else {
            self.previous_loss_window = None;
            self.bad = 0;
            if next == current {
                self.good = 0;
                return None;
            }
            // A single larger sample must not promote a partial probe
            // into a full step, even when the active share also changes.
            self.probe_limit = if self.good == 0 {
                next
            } else {
                self.probe_limit.min(next)
            };
            self.good = self.good.saturating_add(1);
            if self.good >= 3 {
                // A normal increase changes the baseline for a larger trial.
                if let Reopen::Cut { stable, .. } = &mut self.reopen {
                    *stable = false;
                }
                self.change("recovery", self.probe_limit, load.rate);
            }
        }
        None
    }
}

pub(in crate::proxy::encrypted::tunnels) fn monitor(
    c: &Connection,
    tuning: QuicTuning,
    identity: impl Hash,
    metrics: Option<QuicConnectionHandle>,
) -> JoinSet<()> {
    let mut tasks = JoinSet::new();
    if tuning.congestion_control != CongestionControl::Auto {
        return tasks;
    }
    let id = HASH.hash_one(identity);
    let c = c.clone();
    tasks.spawn(async move {
        let max = u64::from(tuning.send_window_bytes);
        let mut peer = c.remote_address();
        let key = HASH.hash_one((id, peer.ip()));
        let mut policy = Policy::new(max, HISTORY.lock().lookup(key, Instant::now()));
        let mut active = Active::default();
        let mut old = c.stats();
        let mut at = Instant::now();
        loop {
            tokio::select! {
                _ = c.closed() => break,
                _ = tokio::time::sleep(SAMPLE) => {}
            }
            let now = Instant::now();
            let stats = c.stats();
            let previous = policy.decision.window_bytes;
            if peer != c.remote_address() {
                peer = c.remote_address();
                policy = Policy::new(max, None);
                active.set(false);
            } else {
                let load = observe(old, stats, now.duration_since(at));
                if let Some(update) = policy.step(load, active.set(load.is_some())) {
                    HISTORY
                        .lock()
                        .update(HASH.hash_one((id, peer.ip())), now, update);
                }
            }
            if previous != policy.decision.window_bytes {
                c.set_send_window(policy.decision.window_bytes);
            }
            if let Some(h) = &metrics {
                h.set_adaptive_window(policy.decision);
            }
            old = stats;
            at = now;
        }
    });
    tasks
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX: u64 = 16 * 1024 * 1024;
    fn busy(rate: u64, pressured: bool) -> Option<Load> {
        Some(Load {
            rate,
            net_rate: rate,
            loss_window: None,
            repair_window: None,
            disrupted: false,
            arm_reopen: false,
            delivered_flight: 0,
            pressured,
            can_probe: false,
            headroom: FLOOR,
        })
    }

    fn recovery_sample(delivered: u64, lost: u64, rtt: u64) -> Load {
        let mut stats = ConnectionStats::default();
        stats.frame_tx.stream = 1000;
        stats.path.min_rtt = Duration::from_millis(50);
        stats.path.rtt = Duration::from_millis(rtt);
        stats.path.cwnd = MAX;
        stats.udp_tx.bytes = delivered + lost;
        stats.path.sent_packets = (delivered + lost) / 1000;
        stats.path.lost_packets = lost / 1000;
        stats.path.lost_bytes = lost;
        observe(ConnectionStats::default(), stats, SAMPLE).unwrap()
    }

    fn after_queue() -> Policy {
        let mut policy = Policy::new(MAX, None);
        let slow = recovery_sample(600_000, 400_000, 85);
        for _ in 0..6 {
            policy.step(Some(slow), 1);
        }
        assert_eq!(policy.decision.window_bytes, FLOOR);
        policy
    }

    #[test]
    fn recovery_confirms_two_fresh_samples_and_a_real_gain() {
        let mut p = after_queue();
        let fast = recovery_sample(2_000_000, 1_000_000, 50);
        p.step(Some(fast), 1);
        assert_eq!(p.decision.window_bytes, FLOOR);
        p.step(Some(fast), 1);
        assert_eq!(p.decision.window_bytes, 8 * FLOOR);
        assert!(matches!(p.reopen, Reopen::Trial { .. }));
        let gain = recovery_sample(3_000_000, 1_000_000, 50);
        p.step(Some(gain), 1);
        assert!(matches!(p.reopen, Reopen::Inactive));
        assert_eq!(p.decision.window_bytes, 8 * FLOOR);
        assert_eq!(p.decision.rollbacks, 0);
    }

    #[test]
    fn loss_burst_without_delay_must_end_before_probing() {
        let mut p = Policy::new(MAX, None);
        let burst = recovery_sample(200_000, 800_000, 50);
        for _ in 0..10 {
            p.step(Some(burst), 1);
        }
        assert_eq!(p.decision.window_bytes, FLOOR);
        let weak = recovery_sample(300_000, 100_000, 50);
        let fast = recovery_sample(2_000_000, 1_000_000, 50);
        for sample in [fast, weak] {
            p.step(Some(sample), 1);
            assert_eq!(p.decision.window_bytes, FLOOR);
        }
        // The regular three-sample increase can still use recent repair
        // history, but the weak sample cannot qualify for a larger trial.
        let ordinary = FLOOR + FLOOR / 2;
        for _ in 0..2 {
            p.step(Some(fast), 1);
            assert_eq!(p.decision.window_bytes, ordinary);
        }
        p.step(Some(fast), 1);
        assert_eq!(p.decision.window_bytes, 8 * ordinary);
        let relapsed = recovery_sample(3_000_000, 3_000_000, 50);
        assert_eq!(p.step(Some(relapsed), 1), Some(None));
        assert_eq!(p.decision.window_bytes, ordinary);
    }

    #[test]
    fn unsuccessful_reopening_rolls_back_once_and_cannot_poison_history() {
        let fast = recovery_sample(2_000_000, 1_000_000, 50);
        let queued = recovery_sample(3_000_000, 1_000_000, 80);
        let unmeasured = recovery_sample(3_000_000, 1_000_000, 0);
        for (after, expected_cooldown) in [(fast, 2), (queued, 8), (unmeasured, 8)] {
            let mut p = after_queue();
            p.step(Some(fast), 1);
            p.step(Some(fast), 1);
            assert_eq!(p.step(Some(after), 1), Some(None));
            assert_eq!(p.decision.window_bytes, FLOOR);
            assert_eq!(p.decision.reason, "rollback");
            assert_eq!(p.decision.rollbacks, 1);
            assert_eq!(p.recent_repair, 0);
            assert_eq!(p.cooldown, expected_cooldown);
            for _ in 0..expected_cooldown {
                assert_eq!(p.step(Some(fast), 1), None);
                assert_eq!(p.decision.window_bytes, FLOOR);
            }
        }
    }

    #[test]
    fn queue_probe_needs_two_samples_after_cooldown_and_respects_the_original_limit() {
        let fast = recovery_sample(2_000_000, 1_000_000, 50);
        let mut p = Policy::new(3 * FLOOR, None);
        let slow = recovery_sample(600_000, 400_000, 85);
        for _ in 0..6 {
            p.step(Some(slow), 1);
        }
        assert_eq!(p.decision.window_bytes, FLOOR);
        p.cooldown = 1;
        for _ in 0..2 {
            p.step(Some(fast), 1);
            assert_eq!(p.decision.window_bytes, FLOOR);
        }
        assert_eq!(p.step(Some(fast), 1), None);
        assert_eq!(p.decision.window_bytes, 3 * FLOOR);
        assert!(matches!(p.reopen, Reopen::Trial { .. }));
    }

    #[test]
    fn queue_probe_never_uses_stale_or_retransmitted_bytes() {
        let fast = recovery_sample(2_000_000, 1_000_000, 50);
        let queued = recovery_sample(2_000_000, 1_000_000, 80);
        let severe = recovery_sample(1_000_000, 2_000_000, 50);
        assert_eq!(severe.delivered_flight, 0);
        assert_eq!(queued.delivered_flight, 0);
        for interrupted in [queued, severe] {
            let mut p = after_queue();
            p.step(Some(fast), 1);
            p.step(Some(interrupted), 1);
            p.step(Some(fast), 1);
            assert!(!matches!(p.reopen, Reopen::Trial { .. }));
            p.step(None, 1);
            assert!(matches!(p.reopen, Reopen::Inactive));
        }
        let mut p = after_queue();
        p.step(Some(fast), 1);
        p.step(Some(fast), 64);
        assert_eq!(p.decision.window_bytes, BUDGET / 64);
        p.step(Some(fast), 128);
        assert_eq!(p.decision.window_bytes, BUDGET / 128);
        assert!(matches!(p.reopen, Reopen::Inactive));
    }

    #[test]
    fn failed_reopen_rearms_with_exponential_cooldown_and_recovers_after_bottleneck_lifts() {
        let fast = recovery_sample(2_000_000, 1_000_000, 50);
        let queued = recovery_sample(2_000_000, 1_000_000, 80);
        let gain = recovery_sample(3_000_000, 1_000_000, 50);
        let mut p = after_queue();

        // Attempt 1 rolls back cleanly (!disrupted) -> short cooldown = 2.
        p.step(Some(fast), 1);
        p.step(Some(fast), 1);
        assert_eq!(p.decision.window_bytes, 8 * FLOOR);
        assert_eq!(p.step(Some(fast), 1), Some(None));
        assert_eq!(p.decision.window_bytes, FLOOR);
        assert_eq!(p.cooldown, 2);
        assert!(matches!(p.reopen, Reopen::Cut { attempts: 1, .. }));

        // Cooldown (2) + 2 stable samples -> Attempt 2 hits real queue -> cooldown = 16.
        for _ in 0..3 {
            p.step(Some(fast), 1);
            assert_eq!(p.decision.window_bytes, FLOOR);
        }
        p.step(Some(fast), 1);
        assert_eq!(p.decision.window_bytes, 8 * FLOOR);
        assert_eq!(p.step(Some(queued), 1), Some(None));
        assert_eq!(p.decision.window_bytes, FLOOR);
        assert_eq!(p.cooldown, 16);
        assert!(matches!(p.reopen, Reopen::Cut { attempts: 2, .. }));

        // Cooldown (16) + 2 stable samples -> Attempt 3 hits queue -> cooldown capped at 32.
        for _ in 0..17 {
            p.step(Some(fast), 1);
            assert_eq!(p.decision.window_bytes, FLOOR);
        }
        p.step(Some(fast), 1);
        assert_eq!(p.decision.window_bytes, 8 * FLOOR);
        assert_eq!(p.step(Some(queued), 1), Some(None));
        assert_eq!(p.decision.window_bytes, FLOOR);
        assert_eq!(p.cooldown, 32);
        assert!(matches!(p.reopen, Reopen::Cut { attempts: 3, .. }));

        // After bottleneck finally clears, the next trial succeeds and disarms reopen.
        for _ in 0..33 {
            p.step(Some(fast), 1);
            assert_eq!(p.decision.window_bytes, FLOOR);
        }
        p.step(Some(fast), 1);
        assert_eq!(p.decision.window_bytes, 8 * FLOOR);
        p.step(Some(gain), 1);
        assert_eq!(p.decision.window_bytes, 8 * FLOOR);
        assert!(matches!(p.reopen, Reopen::Inactive));
    }

    #[test]
    fn stable_repair_can_reopen_a_partial_step_but_never_exceeds_measured_room() {
        let mut p = Policy::new(MAX, None);
        p.change("pressure", 2_800_000, 0);
        let mut load = busy(12_000_000, true).unwrap();
        load.loss_window = Some(3_600_000);
        load.repair_window = Some(3_600_000);
        load.headroom = 3_600_000;
        load.can_probe = true;
        p.step(Some(load), 1); // evaluate the prior cut
        for _ in 0..2 {
            p.step(Some(load), 1);
            assert_eq!(p.decision.window_bytes, 2_800_000);
        }
        p.step(Some(load), 1);
        assert_eq!(p.decision.reason, "recovery");
        assert_eq!(p.decision.window_bytes, 3_600_000);
        for _ in 0..5 {
            p.step(Some(load), 1);
        }
        assert_eq!(p.decision.window_bytes, 3_600_000);
    }

    #[test]
    fn repair_probe_requires_sustained_room_and_respects_concurrency() {
        let mut p = Policy::new(MAX, None);
        p.change("pressure", 4_000_000, 0);
        let mut load = busy(12_000_000, true).unwrap();
        load.can_probe = true;
        load.headroom = 4_100_000;
        load.repair_window = Some(load.headroom);
        // Minor fluctuations do not grow a sender.
        for _ in 0..4 {
            p.step(Some(load), 1);
        }
        assert_eq!(p.decision.window_bytes, 4_000_000);
        load.headroom = 5_000_000;
        load.repair_window = Some(load.headroom);
        p.step(Some(load), 1);
        // One busy sample breaks the three-sample streak.
        p.step(busy(12_000_000, true), 1);
        p.step(Some(load), 1);
        p.step(Some(load), 1);
        assert_eq!(p.decision.window_bytes, 4_000_000);
        load.headroom = 8_000_000;
        load.repair_window = Some(load.headroom);
        p.step(Some(load), 1);
        assert_eq!(p.decision.window_bytes, 5_000_000);
        p.step(Some(load), 64);
        assert_eq!(p.decision.window_bytes, BUDGET / 64);
        for _ in 0..4 {
            p.step(busy(12_000_000, false), 64);
        }
        for _ in 0..3 {
            p.step(Some(load), 1);
        }
        assert_eq!(p.decision.window_bytes, 3 * (BUDGET / 64) / 2);
    }

    #[test]
    fn load_rejects_idle_datagrams_and_uses_interval_loss_and_delay() {
        let mut old = ConnectionStats::default();
        old.path.lost_packets = 20;
        old.path.sent_packets = 100;
        let mut now = old;
        assert!(observe(old, now, SAMPLE).is_none());
        now.udp_tx.bytes = 1_000_000;
        now.path.sent_packets += 100;
        assert!(observe(old, now, SAMPLE).is_none());
        now.frame_tx.stream = 64;
        now.path.rtt = Duration::from_millis(100);
        now.path.min_rtt = now.path.rtt;
        let load = observe(old, now, SAMPLE).unwrap();
        assert_eq!(
            (load.rate, load.headroom, load.pressured),
            (2_000_000, 600_000, false)
        );
        now.path.lost_packets += 2;
        assert!(observe(old, now, SAMPLE).unwrap().pressured);
        now.path.lost_packets = 0;
        now.path.rtt *= 2;
        assert!(observe(old, now, SAMPLE).unwrap().pressured);
        assert!(observe(old, now, SAMPLE * 5).is_none());
    }

    #[test]
    fn stable_loss_budgets_for_repairs_but_still_backs_off_on_queue_growth() {
        let old = ConnectionStats::default();
        let mut now = old;
        now.frame_tx.stream = 8000;
        now.path.sent_packets = 8000;
        now.path.lost_packets = 2000;
        now.udp_tx.bytes = 8_000_000;
        now.path.lost_bytes = 2_000_000;
        now.path.min_rtt = Duration::from_millis(50);
        now.path.rtt = now.path.min_rtt;
        now.path.cwnd = MAX;
        let load = observe(old, now, SAMPLE).unwrap();
        // 800 kB per flight including the lost 200 kB.
        assert_eq!(load.loss_window, Some(4_800_000));
        assert_eq!(load.headroom, 4_800_000);
        assert!(load.can_probe);
        let mut policy = Policy::new(MAX, None);
        policy.change("pressure", 2_000_000, 0);
        for _ in 0..4 {
            policy.step(Some(load), 1);
        }
        assert_eq!(policy.decision.window_bytes, 3_000_000);
        now.path.rtt = Duration::from_millis(80);
        let queued = observe(old, now, SAMPLE).unwrap();
        assert!(!queued.can_probe);
        assert_eq!(queued.loss_window, Some(1_200_000));
        for _ in 0..2 {
            policy.step(Some(queued), 1);
        }
        assert_eq!(policy.decision.window_bytes, 1_200_000);
    }

    #[test]
    fn extra_repair_requires_fresh_stream_pressure_and_useful_delivery() {
        let mut old = ConnectionStats::default();
        old.frame_tx.stream_data_blocked = 7;
        let mut now = old;
        now.frame_tx.data_blocked = 1;
        now.frame_tx.stream = 8000;
        now.path.sent_packets = 8000;
        now.path.lost_packets = 2000;
        now.udp_tx.bytes = 8_000_000;
        now.path.lost_bytes = 2_000_000;
        now.path.min_rtt = Duration::from_millis(50);
        now.path.rtt = now.path.min_rtt;
        let budget = |stats| observe(old, stats, SAMPLE).unwrap().repair_window;
        assert_eq!(budget(now), Some(4_800_000));
        now.frame_tx.stream_data_blocked += 1;
        assert_eq!(budget(now), Some(8_000_000));
        now.path.rtt = Duration::from_millis(80);
        assert_eq!(budget(now), None);
        assert_eq!(
            observe(old, now, SAMPLE).unwrap().loss_window,
            Some(1_200_000)
        );
        now.path.rtt = now.path.min_rtt;
        now.udp_tx.bytes /= 4;
        now.path.lost_bytes /= 4;
        assert_eq!(budget(now), Some(1_200_000));
    }

    #[test]
    fn repair_budget_cannot_be_driven_by_retransmissions_alone() {
        let old = ConnectionStats::default();
        let mut now = old;
        now.frame_tx.stream = 8000;
        now.path.sent_packets = 8000;
        now.path.lost_packets = 6000;
        now.udp_tx.bytes = 8_000_000;
        now.path.lost_bytes = 6_000_000;
        now.path.min_rtt = Duration::from_millis(50);
        now.path.rtt = now.path.min_rtt;
        let load = observe(old, now, SAMPLE).unwrap();
        assert_eq!(load.loss_window, Some(2 * 1_200_000 - FLOOR));
        now.path.lost_bytes = 7_800_000;
        let stalled = observe(old, now, SAMPLE).unwrap();
        assert_eq!(stalled.loss_window, Some(FLOOR));
        assert_eq!(stalled.headroom, FLOOR);
    }

    #[test]
    fn repair_window_does_not_follow_a_delivery_stall_down_to_the_floor() {
        let old = ConnectionStats::default();
        let mut now = old;
        now.frame_tx.stream = 8000;
        now.path.sent_packets = 8000;
        now.path.lost_packets = 2000;
        now.udp_tx.bytes = 8_000_000;
        now.path.lost_bytes = 2_000_000;
        now.path.min_rtt = Duration::from_millis(50);
        now.path.rtt = now.path.min_rtt;
        let mut a = Policy::new(MAX, None);
        for _ in 0..4 {
            a.step(observe(old, now, SAMPLE), 1);
        }
        let initial = a.decision.window_bytes;
        now.udp_tx.bytes /= 8;
        now.path.lost_bytes /= 8;
        for _ in 0..10 {
            a.step(observe(old, now, SAMPLE), 1);
        }
        // Five seconds of gap repair should not erase the previous capacity.
        assert!((initial * 7 / 10..initial).contains(&a.decision.window_bytes));
        // A growing queue must still be acted on immediately.
        now.path.rtt = Duration::from_millis(90);
        for _ in 0..2 {
            a.step(observe(old, now, SAMPLE), 1);
        }
        assert_eq!(a.decision.window_bytes, FLOOR);
        a.step(None, 1);
        now.path.rtt = now.path.min_rtt;
        for _ in 0..10 {
            a.step(observe(old, now, SAMPLE), 1);
        }
        assert_eq!(a.decision.window_bytes, FLOOR);
    }

    #[test]
    fn moderate_random_loss_keeps_stream_headroom_until_delay_rises() {
        let old = ConnectionStats::default();
        let mut now = old;
        now.frame_tx.stream = 10_000;
        now.path.sent_packets = 10_000;
        now.path.lost_packets = 1_500;
        now.path.cwnd = MAX;
        now.path.min_rtt = Duration::from_millis(50);
        now.path.rtt = now.path.min_rtt;
        now.udp_tx.bytes = 10_000_000;
        now.path.lost_bytes = 1_500_000;
        let mut policy = Policy::new(MAX, None);
        for _ in 0..4 {
            policy.step(observe(old, now, SAMPLE), 1);
        }
        assert_eq!(policy.decision.window_bytes, MAX);
        now.path.rtt = Duration::from_millis(85);
        for _ in 0..2 {
            policy.step(observe(old, now, SAMPLE), 1);
        }
        assert!(policy.decision.window_bytes < MAX);
    }

    #[test]
    fn moderate_loss_reopens_a_stuck_stream_buffer_only_with_headroom() {
        let old = ConnectionStats::default();
        let mut now = old;
        now.frame_tx.stream = 1000;
        now.path.sent_packets = 1000;
        now.path.lost_packets = 300;
        now.path.min_rtt = Duration::from_millis(50);
        now.path.rtt = now.path.min_rtt;
        now.path.cwnd = 600_000;
        now.udp_tx.bytes = 1_000_000;
        now.path.lost_bytes = 300_000;
        let mut policy = Policy::new(MAX, None);
        for _ in 0..10 {
            policy.step(observe(old, now, SAMPLE), 1);
        }
        assert_eq!(policy.decision.window_bytes, FLOOR);
        now.path.lost_packets = 200;
        now.path.lost_bytes = 200_000;
        now.path.cwnd = 128_000;
        for _ in 0..4 {
            policy.step(observe(old, now, SAMPLE), 1);
        }
        assert_eq!(policy.decision.window_bytes, FLOOR);
        now.path.cwnd = 600_000;
        for _ in 0..2 {
            policy.step(observe(old, now, SAMPLE), 1);
        }
        assert_eq!(policy.decision.window_bytes, FLOOR);
        now.path.rtt = Duration::from_millis(85);
        policy.step(observe(old, now, SAMPLE), 1);
        now.path.rtt = now.path.min_rtt;
        for _ in 0..2 {
            policy.step(observe(old, now, SAMPLE), 1);
        }
        assert_eq!(policy.decision.window_bytes, FLOOR);
        policy.step(observe(old, now, SAMPLE), 1);
        assert_eq!(policy.decision.reason, "recovery");
        assert_eq!(policy.decision.window_bytes, FLOOR + FLOOR / 2);
        for _ in 0..6 {
            policy.step(observe(old, now, SAMPLE), 128);
        }
        assert_eq!(policy.decision.window_bytes, BUDGET / 128);
    }

    #[test]
    fn sustained_loss_limits_overshoot_without_rolling_back_retransmission_savings() {
        let old = ConnectionStats::default();
        let mut now = old;
        now.frame_tx.stream = 10_000;
        now.path.sent_packets = 10_000;
        now.path.lost_packets = 4_000;
        now.path.cwnd = 40_000_000;
        now.path.rtt = Duration::from_millis(50);
        now.udp_tx.bytes = 15_000_000;
        now.path.lost_bytes = 6_000_000;
        let load = observe(old, now, SAMPLE);
        let mut a = Policy::new(MAX, None);
        a.step(load, 1);
        assert_eq!(a.decision.window_bytes, MAX);
        a.step(load, 1);
        assert_eq!(a.decision.window_bytes, MAX / 8);
        // Gross rate fell 40%, estimated useful throughput held steady.
        assert_eq!(a.step(busy(18_000_000, false), 1), Some(Some(MAX / 8)));
        a.step(load, 1);
        now.path.lost_bytes = 7_000_000;
        a.step(observe(old, now, SAMPLE), 1);
        assert_eq!(a.decision.window_bytes, 1_125_000);
        assert_eq!(a.step(busy(10_000_000, false), 1), Some(None));
        assert_eq!(a.decision.window_bytes, MAX / 8);
        now.path.lost_bytes = 16_000_000;
        assert_eq!(observe(old, now, SAMPLE).unwrap().loss_window, None);
        now.path.lost_bytes = 7_000_000;
        now.path.rtt = Duration::from_millis(150);
        assert_eq!(observe(old, now, SAMPLE).unwrap().loss_window, None);
    }

    #[test]
    fn independent_sessions_probe_rollback_and_recover() {
        let mut a = Policy::new(MAX, None);
        let mut b = Policy::new(MAX, Some(MAX / 2));
        let bad = busy(100, true);
        for _ in 0..2 {
            a.step(bad, 2);
            b.step(busy(100, false), 2);
        }
        assert_eq!(b.decision.window_bytes, MAX);
        assert_eq!(a.decision.window_bytes, MAX / 2);
        assert_eq!(a.step(busy(74, true), 2), Some(None));
        assert_eq!((a.decision.window_bytes, a.decision.rollbacks), (MAX, 1));
        for _ in 0..9 {
            a.step(bad, 2);
        }
        assert_eq!(a.decision.window_bytes, MAX);
        a.step(bad, 2);
        assert_eq!(a.step(bad, 2), Some(Some(MAX / 2)));
        assert_eq!(a.decision.after_bytes_sec, Some(100));
        for _ in 0..3 {
            a.step(busy(120, false), 2);
        }
        assert_eq!(a.decision.window_bytes, 3 * MAX / 4);
        a.step(None, 1);
        assert_eq!(a.decision.window_bytes, MAX);
    }

    #[test]
    fn active_budget_floor_and_small_manual_ceiling() {
        let mut active = Active::default();
        assert!(active.set(true) >= 1);
        assert!(active.set(true) >= 1);
        let mut a = Policy::new(MAX, None);
        a.step(busy(100, false), 16);
        assert_eq!(a.decision.reason, "fair_share");
        assert_eq!(a.decision.window_bytes, BUDGET / 16);
        a.step(busy(100, true), 4096);
        assert_eq!(a.decision.window_bytes, FLOOR);
        let mut b = Policy::new(16384, Some(MAX));
        for _ in 0..20 {
            b.step(busy(100, true), 4096);
        }
        assert_eq!(b.decision.window_bytes, 16384);
    }

    #[test]
    fn hints_are_scoped_bounded_expire_and_never_skip_pressure_checks() {
        let mut h = History(VecDeque::new());
        let at = Instant::now();
        for i in 0..=CAPACITY {
            h.update(i as u64, at, Some(MAX * 3 / 4));
        }
        assert_eq!(h.lookup(0, at), None);
        assert_eq!(h.lookup(1, at + TTL), None);
        let mut a = Policy::new(MAX, h.lookup(1, at));
        a.step(busy(100, true), 1);
        assert_eq!(a.decision.window_bytes, MAX);
        a.step(busy(100, true), 1);
        assert_eq!(a.decision.window_bytes, MAX * 3 / 4);
        h.update(1, at, None);
        assert_eq!(h.lookup(1, at), None);
    }
}
