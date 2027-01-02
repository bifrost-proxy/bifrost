//! Health-aware elastic multi-connection pool helpers and 200 ms UDP blackhole detector.
//!
//! Keeps single-stream healthy traffic on 1 connection (minimal RSS), scales up
//! elastically (up to `pool_max_connections`) under multi-stream concurrency or
//! single-connection degradation, schedules new streams to the healthiest least-loaded
//! connection, and shrinks idle secondary connections back down to 1.

use quinn::ConnectionStats;
use std::time::{Duration, Instant};

pub(super) const HEALTH_TICK: Duration = Duration::from_millis(200);
pub(super) const POOL_SCALE_DOWN_IDLE: Duration = Duration::from_secs(20);
pub(super) const HOP_PROBE_TIMEOUT: Duration = Duration::from_millis(1200);

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ConnHealth {
    Healthy = 0,
    Degraded = 1,
    Blackholed = 2,
    Draining = 3,
}

impl ConnHealth {
    pub(super) fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Healthy,
            1 => Self::Degraded,
            2 => Self::Blackholed,
            _ => Self::Draining,
        }
    }

    pub(super) fn is_schedulable(self) -> bool {
        matches!(self, Self::Healthy | Self::Degraded)
    }

    pub(super) fn weight_penalty(self) -> usize {
        match self {
            Self::Healthy => 0,
            Self::Degraded => 1000,
            Self::Blackholed | Self::Draining => usize::MAX,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HealthAction {
    None,
    Changed(ConnHealth),
    Blackholed,
}

#[derive(Clone, Debug)]
pub(super) struct HealthEvaluator {
    no_rx_since: Option<Instant>,
    tx_since_rx: u64,
    tx_blackhole_ticks: u8,
    severe_loss_ticks: u8,
    degraded_ticks: u8,
    healthy_ticks: u8,
    state: ConnHealth,
}

impl Default for HealthEvaluator {
    fn default() -> Self {
        Self {
            no_rx_since: None,
            tx_since_rx: 0,
            tx_blackhole_ticks: 0,
            severe_loss_ticks: 0,
            degraded_ticks: 0,
            healthy_ticks: 0,
            state: ConnHealth::Healthy,
        }
    }
}

impl HealthEvaluator {
    pub(super) fn evaluate(
        &mut self,
        prev: &ConnectionStats,
        cur: &ConnectionStats,
        now: Instant,
    ) -> HealthAction {
        if matches!(self.state, ConnHealth::Blackholed | ConnHealth::Draining) {
            return HealthAction::None;
        }
        let tx_pkts = cur.path.sent_packets.saturating_sub(prev.path.sent_packets);
        let tx_dgrams = cur
            .udp_tx
            .datagrams
            .saturating_sub(prev.udp_tx.datagrams)
            .max(tx_pkts);
        let rx_dgrams = cur.udp_rx.datagrams.saturating_sub(prev.udp_rx.datagrams);
        let lost_pkts = cur.path.lost_packets.saturating_sub(prev.path.lost_packets);

        // 1. 100% UDP blackhole detection: datagrams are actively transmitted (including
        //    PTO probes / ACKs) but zero UDP datagrams arrive for >= clamp(3 * min_rtt, 350ms..800ms).
        if rx_dgrams > 0 {
            self.tx_since_rx = 0;
            self.no_rx_since = None;
        } else if tx_dgrams > 0 {
            self.tx_since_rx = self.tx_since_rx.saturating_add(tx_dgrams);
            let since = *self.no_rx_since.get_or_insert(now);
            let min_rtt = cur.path.min_rtt.max(Duration::from_millis(20));
            let bh_window = min_rtt
                .saturating_mul(3)
                .clamp(Duration::from_millis(350), Duration::from_millis(800));
            if self.tx_since_rx >= 2 && now.saturating_duration_since(since) >= bh_window {
                self.state = ConnHealth::Blackholed;
                return HealthAction::Blackholed;
            }
        }

        // 1b. Asymmetric TX blackhole detection (e.g. client->server UDP dropped while
        //     server's in-flight downlink retransmits briefly keep rx_dgrams > 0):
        //     >=90% TX packet loss across 3 consecutive ticks (600 ms) trips Blackholed.
        if tx_pkts >= 2 && lost_pkts.saturating_mul(10) >= tx_pkts.saturating_mul(9) {
            self.tx_blackhole_ticks = self.tx_blackhole_ticks.saturating_add(1);
            if self.tx_blackhole_ticks >= 3 {
                self.state = ConnHealth::Blackholed;
                return HealthAction::Blackholed;
            }
        } else if tx_pkts > 0 && lost_pkts.saturating_mul(10) < tx_pkts.saturating_mul(9) {
            self.tx_blackhole_ticks = 0;
        }

        // 2. Sustained >=80% loss burst -> fast degrade at 400 ms, blackhole trip at 800 ms.
        if tx_pkts >= 8 && lost_pkts.saturating_mul(5) >= tx_pkts.saturating_mul(4) {
            self.severe_loss_ticks = self.severe_loss_ticks.saturating_add(1);
            self.healthy_ticks = 0;
            if self.severe_loss_ticks >= 4 {
                self.state = ConnHealth::Blackholed;
                return HealthAction::Blackholed;
            }
            if self.severe_loss_ticks >= 2 && self.state == ConnHealth::Healthy {
                self.state = ConnHealth::Degraded;
                return HealthAction::Changed(ConnHealth::Degraded);
            }
            return HealthAction::None;
        } else if rx_dgrams > 0 {
            self.severe_loss_ticks = 0;
        }

        // 3. Soft degradation signals (high RTT inflation, >=35% loss, or collapsed cwnd <=32 KiB)
        //    used to deprioritize a degraded connection and trigger elastic pool expansion.
        let min_rtt = cur.path.min_rtt;
        let rtt_bad = !min_rtt.is_zero()
            && cur.path.rtt > min_rtt.saturating_mul(5) / 2
            && cur.path.rtt >= Duration::from_millis(80);
        let loss_bad = tx_pkts >= 10 && lost_pkts.saturating_mul(100) >= tx_pkts.saturating_mul(35);
        let cwnd_bad = tx_pkts >= 4 && cur.path.cwnd > 0 && cur.path.cwnd <= 32 * 1024;
        if rtt_bad || loss_bad || cwnd_bad {
            self.degraded_ticks = self.degraded_ticks.saturating_add(1);
            self.healthy_ticks = 0;
            if self.degraded_ticks >= 2 && self.state == ConnHealth::Healthy {
                self.state = ConnHealth::Degraded;
                return HealthAction::Changed(ConnHealth::Degraded);
            }
        } else if rx_dgrams > 0 {
            self.degraded_ticks = 0;
            self.healthy_ticks = self.healthy_ticks.saturating_add(1);
            if self.healthy_ticks >= 3 && self.state == ConnHealth::Degraded {
                self.state = ConnHealth::Healthy;
                return HealthAction::Changed(ConnHealth::Healthy);
            }
        }

        HealthAction::None
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ConnSnapshot {
    pub health: ConnHealth,
    pub active_streams: usize,
    pub rtt_us: u64,
    pub last_used: Instant,
}

/// Choose the best schedulable connection minimizing `(health_penalty, active_streams, rtt_us)`.
pub(super) fn select_best_index(conns: &[ConnSnapshot]) -> Option<usize> {
    conns
        .iter()
        .enumerate()
        .filter(|(_, c)| c.health.is_schedulable())
        .min_by_key(|(_, c)| (c.health.weight_penalty(), c.active_streams, c.rtt_us))
        .map(|(i, _)| i)
}

/// Decide whether the elastic pool should dial an additional connection.
pub(super) fn should_scale_up(
    conns: &[ConnSnapshot],
    pending_scale: usize,
    max_conns: usize,
    streams_per_conn: usize,
) -> bool {
    if max_conns <= 1 || conns.len().saturating_add(pending_scale) >= max_conns {
        return false;
    }
    let healthy_min_active = conns
        .iter()
        .filter(|c| c.health == ConnHealth::Healthy)
        .map(|c| c.active_streams)
        .min();
    match healthy_min_active {
        // No healthy connection available (all degraded): expand immediately.
        None => true,
        // All healthy connections are at or above the stream threshold: expand.
        Some(min_active) => min_active >= streams_per_conn.max(1),
    }
}

/// Return indices of idle secondary connections that should be trimmed to shrink back to 1.
pub(super) fn idle_secondary_indices(
    conns: &[ConnSnapshot],
    now: Instant,
    scale_down_idle: Duration,
) -> Vec<usize> {
    if conns.len() <= 1 {
        return Vec::new();
    }
    // Always retain the healthiest, most recently used primary connection.
    let keep = conns
        .iter()
        .enumerate()
        .min_by_key(|(_, c)| {
            (
                c.health.weight_penalty(),
                std::cmp::Reverse(c.active_streams),
                now.saturating_duration_since(c.last_used),
            )
        })
        .map(|(i, _)| i)
        .unwrap_or(0);

    conns
        .iter()
        .enumerate()
        .filter(|&(i, c)| {
            i != keep
                && c.active_streams == 0
                && now.saturating_duration_since(c.last_used) >= scale_down_idle
        })
        .map(|(i, _)| i)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(
        sent: u64,
        lost: u64,
        rx: u64,
        rtt_ms: u64,
        min_rtt_ms: u64,
        cwnd: u64,
    ) -> ConnectionStats {
        let mut s = ConnectionStats::default();
        s.path.sent_packets = sent;
        s.path.lost_packets = lost;
        s.udp_rx.datagrams = rx;
        s.path.rtt = Duration::from_millis(rtt_ms);
        s.path.min_rtt = Duration::from_millis(min_rtt_ms);
        s.path.cwnd = cwnd;
        s
    }

    #[test]
    fn health_evaluator_trips_blackhole_under_one_second_on_zero_rx() {
        let t0 = Instant::now();
        let mut eval = HealthEvaluator::default();
        let s0 = stats(100, 0, 100, 50, 50, 512_000);
        // Tick 1 (t=0): 2 tx packets, 0 rx -> starts timer.
        let s1 = stats(102, 0, 100, 50, 50, 512_000);
        assert_eq!(eval.evaluate(&s0, &s1, t0), HealthAction::None);
        // Tick 2 (t=200ms): 2 more tx packets, 0 rx -> < 400 ms window.
        let s2 = stats(104, 1, 100, 50, 50, 512_000);
        assert_eq!(
            eval.evaluate(&s1, &s2, t0 + Duration::from_millis(200)),
            HealthAction::None
        );
        // Tick 3 (t=450ms): 2 more tx packets, 0 rx -> >= 400 ms & >= 3 tx -> Blackholed!
        let s3 = stats(106, 2, 100, 50, 50, 512_000);
        assert_eq!(
            eval.evaluate(&s2, &s3, t0 + Duration::from_millis(450)),
            HealthAction::Blackholed
        );
    }

    #[test]
    fn health_evaluator_handles_80pct_loss_blackhole_and_degraded_recovery() {
        let t0 = Instant::now();
        let mut eval = HealthEvaluator::default();
        let mut prev = stats(0, 0, 0, 50, 50, 512_000);

        // 40% loss -> Degraded after 2 ticks, then recovers to Healthy after 3 clean ticks.
        for i in 1..=2u64 {
            let cur = stats(i * 20, i * 8, i * 12, 50, 50, 512_000);
            let action = eval.evaluate(&prev, &cur, t0 + Duration::from_millis(i * 200));
            if i == 2 {
                assert_eq!(action, HealthAction::Changed(ConnHealth::Degraded));
            }
            prev = cur;
        }
        for i in 3..=5u64 {
            let cur = stats(i * 20, 16, i * 20, 50, 50, 512_000);
            let action = eval.evaluate(&prev, &cur, t0 + Duration::from_millis(i * 200));
            if i == 5 {
                assert_eq!(action, HealthAction::Changed(ConnHealth::Healthy));
            }
            prev = cur;
        }

        // Sustained 85% loss for 4 ticks (800 ms) trips Blackholed.
        for i in 6..=9u64 {
            let cur = stats(
                prev.path.sent_packets + 20,
                prev.path.lost_packets + 17,
                prev.udp_rx.datagrams + 3,
                50,
                50,
                512_000,
            );
            let action = eval.evaluate(&prev, &cur, t0 + Duration::from_millis(i * 200));
            if i == 7 {
                assert_eq!(action, HealthAction::Changed(ConnHealth::Degraded));
            } else if i == 9 {
                assert_eq!(action, HealthAction::Blackholed);
            }
            prev = cur;
        }
    }

    #[test]
    fn elastic_pool_scheduling_scale_up_and_idle_shrink() {
        let t0 = Instant::now();
        let healthy = |active, rtt_us, age_secs| ConnSnapshot {
            health: ConnHealth::Healthy,
            active_streams: active,
            rtt_us,
            last_used: t0 - Duration::from_secs(age_secs),
        };
        let degraded = |active| ConnSnapshot {
            health: ConnHealth::Degraded,
            active_streams: active,
            rtt_us: 200_000,
            last_used: t0,
        };

        // Single healthy stream stays on 1 connection (no scale-up when threshold=2).
        let one = [healthy(1, 50_000, 0)];
        assert!(!should_scale_up(&one, 0, 4, 2));
        assert_eq!(select_best_index(&one), Some(0));

        // 2 active streams hits threshold=2 -> triggers scale-up.
        let busy = [healthy(2, 50_000, 0)];
        assert!(should_scale_up(&busy, 0, 4, 2));
        // Respects pending_scale and max_conns=1.
        assert!(!should_scale_up(&busy, 0, 1, 2));
        assert!(!should_scale_up(&busy, 3, 4, 2));

        // Degraded connection triggers immediate scale-up and is deprioritized behind healthy conn.
        let mixed = [degraded(0), healthy(3, 50_000, 0)];
        assert_eq!(select_best_index(&mixed), Some(1));
        assert!(should_scale_up(&[degraded(0)], 0, 4, 2));

        // Equal health selects least-loaded connection for symmetric fairness.
        let balanced = [healthy(2, 50_000, 0), healthy(1, 50_000, 0)];
        assert_eq!(select_best_index(&balanced), Some(1));

        // Idle secondary connections shrink back to 1 after scale_down_idle.
        assert!(idle_secondary_indices(&one, t0, POOL_SCALE_DOWN_IDLE).is_empty());
        let idle = [
            healthy(0, 50_000, 2),
            healthy(0, 50_000, 25),
            healthy(1, 50_000, 30),
        ];
        assert_eq!(
            idle_secondary_indices(&idle, t0, POOL_SCALE_DOWN_IDLE),
            vec![1]
        );
        // Exercise all ConnHealth variants and penalties.
        assert_eq!(ConnHealth::from_u8(0), ConnHealth::Healthy);
        assert_eq!(ConnHealth::from_u8(1), ConnHealth::Degraded);
        assert_eq!(ConnHealth::from_u8(2), ConnHealth::Blackholed);
        assert_eq!(ConnHealth::from_u8(3), ConnHealth::Draining);
        assert_eq!(ConnHealth::Blackholed.weight_penalty(), usize::MAX);
        assert!(!ConnHealth::Draining.is_schedulable());

        // Asymmetric TX blackhole (>=90% TX loss while server retransmits keep rx_dgrams > 0).
        let mut asym = HealthEvaluator::default();
        let mut prev = stats(10, 0, 10, 50, 50, 512_000);
        for i in 1..=3u64 {
            let cur = stats(10 + i * 3, i * 3, 10 + i * 5, 50, 50, 512_000);
            let act = asym.evaluate(&prev, &cur, t0 + Duration::from_millis(i * 200));
            if i == 3 {
                assert_eq!(act, HealthAction::Blackholed);
            }
            prev = cur;
        }
        // Once Blackholed, subsequent ticks are no-ops.
        assert_eq!(
            asym.evaluate(&prev, &prev, t0 + Duration::from_secs(2)),
            HealthAction::None
        );
    }
}
