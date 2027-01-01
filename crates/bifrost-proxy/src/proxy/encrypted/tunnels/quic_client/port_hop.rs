//! Port-hopping port planner and UDP blackhole quarantine circuit breaker.
//!
//! Stores configured port ranges compactly as sorted inclusive `(start, end)` pairs
//! rather than materializing tens of thousands of individual ports. Supports
//! exponential quarantine when a port exhibits a UDP blackhole or sustained severe
//! packet loss, allowing `< 2 s` failover to healthy ports.

use rand::Rng;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

const QUARANTINE_BASE: Duration = Duration::from_secs(30);
const QUARANTINE_MAX: Duration = Duration::from_secs(120);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PortPlan {
    ranges: Vec<(u16, u16)>,
    total: u32,
}

impl PortPlan {
    pub(super) fn from_spec(base_port: u16, port_hopping: Option<&str>) -> Self {
        if let Some(spec) = port_hopping {
            if let Ok(ranges) = bifrost_storage::QuicTuning::parse_port_hopping(spec) {
                let total = ranges
                    .iter()
                    .map(|(a, b)| u32::from(*b) - u32::from(*a) + 1)
                    .sum::<u32>();
                if total > 0 {
                    return Self { ranges, total };
                }
            }
        }
        Self {
            ranges: vec![(base_port, base_port)],
            total: 1,
        }
    }

    pub(super) fn len(&self) -> u32 {
        self.total
    }

    pub(super) fn has_alternatives(&self) -> bool {
        self.total > 1
    }

    pub(super) fn port_at(&self, index: u32) -> u16 {
        let mut rem = index % self.total;
        for &(start, end) in &self.ranges {
            let span = u32::from(end) - u32::from(start) + 1;
            if rem < span {
                return start + rem as u16;
            }
            rem -= span;
        }
        self.ranges[0].0
    }
}

#[derive(Clone, Copy, Debug)]
struct QuarantineEntry {
    until: Instant,
    strikes: u8,
}

#[derive(Debug)]
pub(super) struct PortHopState {
    plan: PortPlan,
    quarantined: HashMap<u16, QuarantineEntry>,
    cursor: u32,
}

impl PortHopState {
    pub(super) fn new(base_port: u16, port_hopping: Option<&str>) -> Self {
        let plan = PortPlan::from_spec(base_port, port_hopping);
        let cursor = if plan.len() > 1 {
            rand::thread_rng().gen_range(0..plan.len())
        } else {
            0
        };
        Self {
            plan,
            quarantined: HashMap::new(),
            cursor,
        }
    }

    pub(super) fn has_alternatives(&self) -> bool {
        self.plan.has_alternatives()
    }

    pub(super) fn mark_blackholed(&mut self, port: u16, now: Instant) {
        let strikes = self
            .quarantined
            .get(&port)
            .map(|e| e.strikes.saturating_add(1))
            .unwrap_or(1);
        let shift = strikes.saturating_sub(1).min(2);
        let duration = QUARANTINE_BASE
            .checked_mul(1u32 << shift)
            .unwrap_or(QUARANTINE_MAX)
            .min(QUARANTINE_MAX);
        self.quarantined.insert(
            port,
            QuarantineEntry {
                until: now + duration,
                strikes,
            },
        );
    }

    pub(super) fn mark_healthy(&mut self, port: u16) {
        self.quarantined.remove(&port);
    }

    pub(super) fn is_quarantined(&self, port: u16, now: Instant) -> bool {
        self.quarantined
            .get(&port)
            .is_some_and(|entry| now < entry.until)
    }

    /// Pick a candidate port, preferring non-quarantined ports and avoiding `exclude`.
    /// When every configured port is currently quarantined, falls back to the port
    /// whose quarantine expires soonest so dialing never stalls permanently.
    pub(super) fn pick_port(&mut self, exclude: Option<u16>, now: Instant) -> u16 {
        self.quarantined.retain(|_, entry| now < entry.until);
        let total = self.plan.len();
        if total <= 1 {
            return self.plan.port_at(0);
        }

        // Probe up to `min(total, 64)` deterministic rotating positions to find a
        // healthy, non-excluded port in O(1) bounded work even on 30,000-port ranges.
        let attempts = total.min(64);
        let step = if total > 64 {
            // Coprime-friendly stride across large ranges for wide spread.
            ((total / 64).max(1) | 1).min(total - 1)
        } else {
            1
        };

        let mut candidate_idx = self.cursor % total;
        for _ in 0..attempts {
            let port = self.plan.port_at(candidate_idx);
            candidate_idx = (candidate_idx + step) % total;
            if exclude == Some(port) {
                continue;
            }
            if !self.is_quarantined(port, now) {
                self.cursor = candidate_idx;
                return port;
            }
        }

        // If `exclude` itself is healthy (e.g. 2-port range where the other is quarantined),
        // use it rather than a quarantined port.
        if let Some(ex) = exclude {
            if !self.is_quarantined(ex, now) {
                return ex;
            }
        }

        // Every sampled port is quarantined; choose the one expiring earliest.
        self.quarantined
            .iter()
            .filter(|(&p, _)| exclude != Some(p) || self.quarantined.len() == 1)
            .min_by_key(|(_, entry)| entry.until)
            .map(|(&p, _)| p)
            .unwrap_or_else(|| self.plan.port_at(self.cursor))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_plan_indexes_multi_range_compactly_and_falls_back_on_invalid_spec() {
        let plan = PortPlan::from_spec(8445, Some("20000-20002,30000:30001"));
        assert_eq!(plan.len(), 5);
        assert!(plan.has_alternatives());
        let ports: Vec<u16> = (0..5).map(|i| plan.port_at(i)).collect();
        assert_eq!(ports, vec![20000, 20001, 20002, 30000, 30001]);

        let single = PortPlan::from_spec(8445, None);
        assert_eq!(single.len(), 1);
        assert!(!single.has_alternatives());
        assert_eq!(single.port_at(99), 8445);

        let fallback = PortPlan::from_spec(8445, Some("invalid-range"));
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback.port_at(0), 8445);
    }

    #[test]
    fn blackhole_quarantine_avoids_failed_ports_and_recovers_after_expiry() {
        let t0 = Instant::now();
        let mut hop = PortHopState::new(8445, Some("20000-20002"));
        hop.cursor = 0;

        let first = hop.pick_port(None, t0);
        assert_eq!(first, 20000);

        // Blackhole 20000 -> next pick must avoid 20000.
        hop.mark_blackholed(20000, t0);
        assert!(hop.is_quarantined(20000, t0 + Duration::from_secs(1)));
        let second = hop.pick_port(Some(20000), t0 + Duration::from_secs(1));
        assert_ne!(second, 20000);

        // Blackhole second port -> third remaining healthy port is chosen.
        hop.mark_blackholed(second, t0 + Duration::from_secs(2));
        let third = hop.pick_port(Some(second), t0 + Duration::from_secs(3));
        assert_ne!(third, 20000);
        assert_ne!(third, second);

        // Blackhole all three -> picks the one expiring earliest (20000).
        hop.mark_blackholed(third, t0 + Duration::from_secs(4));
        let fallback = hop.pick_port(Some(third), t0 + Duration::from_secs(5));
        assert_eq!(fallback, 20000);

        // Exponential quarantine: second strike on 20000 lasts 60s.
        hop.mark_blackholed(20000, t0 + Duration::from_secs(5));
        assert!(hop.is_quarantined(20000, t0 + Duration::from_secs(50)));
        assert!(!hop.is_quarantined(20000, t0 + Duration::from_secs(66)));

        // Marking healthy clears quarantine immediately.
        hop.mark_blackholed(20001, t0 + Duration::from_secs(70));
        assert!(hop.is_quarantined(20001, t0 + Duration::from_secs(71)));
        hop.mark_healthy(20001);
        assert!(!hop.is_quarantined(20001, t0 + Duration::from_secs(71)));
    }

    #[test]
    fn large_range_port_hopping_distributes_ports_in_o1_time() {
        let t0 = Instant::now();
        let mut hop = PortHopState::new(8445, Some("20000-50000"));
        let mut seen = std::collections::HashSet::new();
        let mut prev = None;
        for _ in 0..32 {
            let p = hop.pick_port(prev, t0);
            assert!((20000..=50000).contains(&p));
            assert_ne!(Some(p), prev);
            seen.insert(p);
            prev = Some(p);
        }
        assert!(seen.len() >= 16);
    }
}
