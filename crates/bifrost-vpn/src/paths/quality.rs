//! Dynamic quality feedback, circuit-breaker backoff, and anti-flap smart
//! selection for multi-node VPN outbound graphs.
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub(crate) const ALPHA_RTT: f64 = 0.25;
pub(crate) const ALPHA_JITTER: f64 = 0.25;
pub(crate) const ALPHA_LOSS: f64 = 0.20;
pub(crate) const ALPHA_ERROR: f64 = 0.20;
pub(crate) const ALPHA_FORWARD_ERROR: f64 = 0.15;
pub(crate) const CIRCUIT_FAILURE_THRESHOLD: u32 = 3;
pub(crate) const BASE_COOLDOWN: Duration = Duration::from_secs(15);
pub(crate) const MAX_COOLDOWN: Duration = Duration::from_secs(180);
pub(crate) const MIN_DWELL: Duration = Duration::from_secs(30);
pub(crate) const SCORE_HYSTERESIS: u8 = 8;
pub(crate) const MAX_DECISIONS: usize = 32;

pub(crate) fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum CircuitState {
    #[default]
    Closed,
    Open {
        until: Instant,
        trips: u32,
    },
    HalfOpen {
        trips: u32,
    },
}

#[derive(Clone, Debug, Default)]
pub(crate) struct NodeQuality {
    pub ewma_rtt_ms: Option<f64>,
    pub jitter_ms: Option<f64>,
    pub last_rtt_ms: Option<u64>,
    pub loss_rate: f64,
    pub error_rate: f64,
    pub probe_attempts: u64,
    pub probe_failures: u64,
    pub probe_timeouts: u64,
    pub connect_attempts: u64,
    pub connect_errors: u64,
    pub connect_timeouts: u64,
    pub forward_attempts: u64,
    pub forward_errors: u64,
    pub consecutive_failures: u32,
    pub circuit: CircuitState,
    pub last_updated_epoch: Option<u64>,
}

impl NodeQuality {
    fn update_rtt(&mut self, rtt_ms: u64) {
        let sample = rtt_ms as f64;
        self.last_rtt_ms = Some(rtt_ms);
        match self.ewma_rtt_ms {
            None => {
                self.ewma_rtt_ms = Some(sample);
                self.jitter_ms = Some(0.0);
            }
            Some(prev) => {
                let diff = (sample - prev).abs();
                let next_rtt = ALPHA_RTT * sample + (1.0 - ALPHA_RTT) * prev;
                let prev_jitter = self.jitter_ms.unwrap_or(0.0);
                let next_jitter = ALPHA_JITTER * diff + (1.0 - ALPHA_JITTER) * prev_jitter;
                self.ewma_rtt_ms = Some(next_rtt);
                self.jitter_ms = Some(next_jitter);
            }
        }
    }

    fn close_on_success(&mut self) {
        self.consecutive_failures = 0;
        self.circuit = CircuitState::Closed;
    }

    pub fn reset_circuit(&mut self) {
        self.consecutive_failures = 0;
        self.circuit = CircuitState::Closed;
    }

    fn trip_if_needed(&mut self, now: Instant) -> bool {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        match self.circuit {
            CircuitState::HalfOpen { trips } => {
                let next_trips = trips.saturating_add(1);
                let cooldown = cooldown_for_trips(next_trips);
                self.circuit = CircuitState::Open {
                    until: now + cooldown,
                    trips: next_trips,
                };
                true
            }
            CircuitState::Closed if self.consecutive_failures >= CIRCUIT_FAILURE_THRESHOLD => {
                let cooldown = cooldown_for_trips(1);
                self.circuit = CircuitState::Open {
                    until: now + cooldown,
                    trips: 1,
                };
                true
            }
            CircuitState::Open { until, trips } if now >= until => {
                let next_trips = trips.saturating_add(1);
                let cooldown = cooldown_for_trips(next_trips);
                self.circuit = CircuitState::Open {
                    until: now + cooldown,
                    trips: next_trips,
                };
                true
            }
            _ => false,
        }
    }

    pub fn record_probe_success(&mut self, rtt_ms: u64, _now: Instant) {
        self.probe_attempts = self.probe_attempts.saturating_add(1);
        self.update_rtt(rtt_ms);
        self.loss_rate = (self.loss_rate * (1.0 - ALPHA_LOSS)).clamp(0.0, 1.0);
        self.close_on_success();
        self.last_updated_epoch = Some(now_epoch_secs());
    }

    pub fn record_probe_failure(&mut self, timed_out: bool, now: Instant) -> bool {
        self.probe_attempts = self.probe_attempts.saturating_add(1);
        self.probe_failures = self.probe_failures.saturating_add(1);
        if timed_out {
            self.probe_timeouts = self.probe_timeouts.saturating_add(1);
        }
        self.loss_rate = (ALPHA_LOSS + (1.0 - ALPHA_LOSS) * self.loss_rate).clamp(0.0, 1.0);
        self.last_updated_epoch = Some(now_epoch_secs());
        self.trip_if_needed(now)
    }

    pub fn record_connect_success(&mut self, rtt_ms: u64, _now: Instant) {
        self.connect_attempts = self.connect_attempts.saturating_add(1);
        self.update_rtt(rtt_ms);
        self.error_rate = (self.error_rate * (1.0 - ALPHA_ERROR)).clamp(0.0, 1.0);
        self.close_on_success();
        self.last_updated_epoch = Some(now_epoch_secs());
    }

    pub fn record_connect_failure(&mut self, timed_out: bool, now: Instant) -> bool {
        self.connect_attempts = self.connect_attempts.saturating_add(1);
        self.connect_errors = self.connect_errors.saturating_add(1);
        if timed_out {
            self.connect_timeouts = self.connect_timeouts.saturating_add(1);
            self.loss_rate =
                (ALPHA_LOSS * 0.5 + (1.0 - ALPHA_LOSS * 0.5) * self.loss_rate).clamp(0.0, 1.0);
        }
        self.error_rate = (ALPHA_ERROR + (1.0 - ALPHA_ERROR) * self.error_rate).clamp(0.0, 1.0);
        self.last_updated_epoch = Some(now_epoch_secs());
        self.trip_if_needed(now)
    }

    pub fn record_forward_result(&mut self, ok: bool, now: Instant) -> bool {
        self.forward_attempts = self.forward_attempts.saturating_add(1);
        self.last_updated_epoch = Some(now_epoch_secs());
        if ok {
            self.error_rate = (self.error_rate * (1.0 - ALPHA_FORWARD_ERROR)).clamp(0.0, 1.0);
            if matches!(
                self.circuit,
                CircuitState::Closed | CircuitState::HalfOpen { .. }
            ) {
                self.close_on_success();
            }
            false
        } else {
            self.forward_errors = self.forward_errors.saturating_add(1);
            self.error_rate = (ALPHA_FORWARD_ERROR + (1.0 - ALPHA_FORWARD_ERROR) * self.error_rate)
                .clamp(0.0, 1.0);
            self.trip_if_needed(now)
        }
    }

    /// Transitions an expired `Open` circuit into `HalfOpen` so recovery
    /// probes can re-test the node. Returns `true` when a transition occurred.
    pub fn advance_circuit(&mut self, now: Instant) -> bool {
        if let CircuitState::Open { until, trips } = self.circuit {
            if now >= until {
                self.circuit = CircuitState::HalfOpen { trips };
                return true;
            }
        }
        false
    }

    pub fn is_open(&self, now: Instant) -> bool {
        matches!(self.circuit, CircuitState::Open { until, .. } if now < until)
    }

    pub fn is_half_open(&self, now: Instant) -> bool {
        match self.circuit {
            CircuitState::HalfOpen { .. } => true,
            CircuitState::Open { until, .. } => now >= until,
            CircuitState::Closed => false,
        }
    }

    pub fn cooldown_remaining_ms(&self, now: Instant) -> u64 {
        match self.circuit {
            CircuitState::Open { until, .. } if until > now => {
                until.duration_since(now).as_millis() as u64
            }
            _ => 0,
        }
    }

    pub fn trips(&self) -> u32 {
        match self.circuit {
            CircuitState::Closed => 0,
            CircuitState::Open { trips, .. } | CircuitState::HalfOpen { trips } => trips,
        }
    }

    pub fn circuit_label(&self, now: Instant) -> &'static str {
        if self.is_open(now) {
            "open"
        } else if self.is_half_open(now) {
            "half_open"
        } else {
            "closed"
        }
    }

    pub fn has_samples(&self) -> bool {
        self.probe_attempts > 0 || self.connect_attempts > 0 || self.forward_attempts > 0
    }

    /// Computes a composite 0..=100 health score combining EWMA RTT, jitter,
    /// loss/timeout rate, connect/forward error rate, and circuit state.
    pub fn health_score(&self, disabled: bool, now: Instant) -> u8 {
        if disabled || self.is_open(now) {
            return 0;
        }
        if !self.has_samples() {
            return 80;
        }
        let rtt_penalty = match self.ewma_rtt_ms {
            Some(rtt) if rtt > 40.0 => ((rtt - 40.0) / 760.0).clamp(0.0, 1.0) * 40.0,
            _ => 0.0,
        };
        let jitter_penalty = match self.jitter_ms {
            Some(j) if j > 0.0 => (j / 150.0).clamp(0.0, 1.0) * 15.0,
            _ => 0.0,
        };
        let loss_penalty = self.loss_rate.clamp(0.0, 1.0) * 25.0;
        let error_penalty = self.error_rate.clamp(0.0, 1.0) * 20.0;
        let mut score =
            (100.0 - rtt_penalty - jitter_penalty - loss_penalty - error_penalty).clamp(0.0, 100.0);
        if self.is_half_open(now) {
            score = score.min(45.0);
        }
        score.round() as u8
    }

    pub fn status_label(&self, disabled: bool, now: Instant) -> &'static str {
        if disabled {
            return "disabled";
        }
        if self.is_open(now) {
            return "circuit_open";
        }
        if self.is_half_open(now) {
            return "half_open";
        }
        let score = self.health_score(false, now);
        if score >= 75 {
            "healthy"
        } else if score >= 40 {
            "degraded"
        } else {
            "poor"
        }
    }

    pub fn report(&self, disabled: bool, now: Instant) -> Value {
        let round1 = |v: f64| (v * 10.0).round() / 10.0;
        let round4 = |v: f64| (v * 10000.0).round() / 10000.0;
        json!({
            "health_score": self.health_score(disabled, now),
            "status": self.status_label(disabled, now),
            "ewma_rtt_ms": self.ewma_rtt_ms.map(round1),
            "jitter_ms": self.jitter_ms.map(round1),
            "last_rtt_ms": self.last_rtt_ms,
            "loss_rate": round4(self.loss_rate),
            "error_rate": round4(self.error_rate),
            "probe_attempts": self.probe_attempts,
            "probe_failures": self.probe_failures,
            "probe_timeouts": self.probe_timeouts,
            "connect_attempts": self.connect_attempts,
            "connect_errors": self.connect_errors,
            "connect_timeouts": self.connect_timeouts,
            "forward_attempts": self.forward_attempts,
            "forward_errors": self.forward_errors,
            "consecutive_failures": self.consecutive_failures,
            "circuit_state": self.circuit_label(now),
            "cooldown_remaining_ms": self.cooldown_remaining_ms(now),
            "trips": self.trips(),
            "last_updated": self.last_updated_epoch,
        })
    }
}

pub(crate) fn cooldown_for_trips(trips: u32) -> Duration {
    let shift = trips.saturating_sub(1).min(4);
    let secs = BASE_COOLDOWN.as_secs().saturating_mul(1u64 << shift);
    Duration::from_secs(secs.min(MAX_COOLDOWN.as_secs()))
}

pub(crate) fn dwell_remaining_ms(
    last_switch: Option<Instant>,
    min_dwell: Duration,
    now: Instant,
) -> u64 {
    match last_switch {
        Some(prev) => min_dwell
            .saturating_sub(now.saturating_duration_since(prev))
            .as_millis() as u64,
        None => 0,
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub(crate) struct RoutingSummary {
    pub total_nodes: usize,
    pub healthy_nodes: usize,
    pub degraded_nodes: usize,
    pub poor_nodes: usize,
    pub circuit_open_nodes: usize,
    pub half_open_nodes: usize,
    pub disabled_nodes: usize,
    pub avg_health_score: Option<u8>,
    pub avg_rtt_ms: Option<f64>,
}

impl RoutingSummary {
    pub fn observe(&mut self, quality: &NodeQuality, disabled: bool, now: Instant) {
        self.total_nodes += 1;
        match quality.status_label(disabled, now) {
            "disabled" => self.disabled_nodes += 1,
            "circuit_open" => self.circuit_open_nodes += 1,
            "half_open" => self.half_open_nodes += 1,
            "healthy" => self.healthy_nodes += 1,
            "degraded" => self.degraded_nodes += 1,
            _ => self.poor_nodes += 1,
        }
    }

    pub fn finalize(&mut self, score_sum: u64, score_count: u64, rtt_sum: f64, rtt_count: u64) {
        if score_count > 0 {
            self.avg_health_score = Some(((score_sum as f64) / (score_count as f64)).round() as u8);
        }
        if rtt_count > 0 {
            let avg = rtt_sum / (rtt_count as f64);
            self.avg_rtt_ms = Some((avg * 10.0).round() / 10.0);
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Candidate {
    pub member: usize,
    pub enabled: bool,
    pub score: u8,
    pub rtt_ms: Option<f64>,
    pub circuit_open: bool,
    pub cooldown_remaining_ms: u64,
    pub probe_ok: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Choice {
    pub member: usize,
    pub reason: &'static str,
    pub switched: bool,
}

/// Selects the target member for a smart `urltest` group, enforcing failover
/// on disabled/circuit-open/failed nodes while applying minimum dwell window
/// and score/latency hysteresis when the current node is healthy.
pub(crate) fn choose_member(
    current: usize,
    last_switch: Option<Instant>,
    tolerance_ms: u16,
    min_dwell: Duration,
    hysteresis: u8,
    candidates: &[Candidate],
    now: Instant,
) -> Option<Choice> {
    let enabled: Vec<&Candidate> = candidates.iter().filter(|c| c.enabled).collect();
    if enabled.is_empty() {
        return None;
    }
    let cur = candidates.iter().find(|c| c.member == current);
    let failover_reason = match cur {
        None => Some("failover_disabled"),
        Some(c) if !c.enabled => Some("failover_disabled"),
        Some(c) if c.circuit_open => Some("failover_circuit_open"),
        Some(c) if c.probe_ok == Some(false) => Some("failover_probe_failed"),
        _ => None,
    };

    let usable: Vec<&Candidate> = enabled
        .iter()
        .copied()
        .filter(|c| !c.circuit_open && c.probe_ok != Some(false))
        .collect();

    if usable.is_empty() {
        // All enabled members are currently degraded/open; pick the one whose
        // cooldown ends soonest (tie-broken by highest score, keeping current if tied).
        let best_fallback = enabled.iter().copied().min_by(|a, b| {
            a.cooldown_remaining_ms
                .cmp(&b.cooldown_remaining_ms)
                .then_with(|| b.score.cmp(&a.score))
                .then_with(|| (a.member != current).cmp(&(b.member != current)))
        })?;
        return Some(Choice {
            member: best_fallback.member,
            reason: "cooldown_fallback",
            switched: best_fallback.member != current,
        });
    }

    let best = pick_best(&usable, current)?;
    if let Some(reason) = failover_reason {
        return Some(Choice {
            member: best.member,
            reason,
            switched: best.member != current,
        });
    }

    let cur = cur?;
    if last_switch.is_none() {
        let should_switch = best.member != current
            && (best.score > cur.score
                || rtt_beats(best.rtt_ms, cur.rtt_ms, f64::from(tolerance_ms)));
        let chosen = if should_switch { best.member } else { current };
        return Some(Choice {
            member: chosen,
            reason: "initial_probe",
            switched: chosen != current,
        });
    }

    if let Some(prev) = last_switch {
        if now.saturating_duration_since(prev) < min_dwell {
            return None;
        }
    }

    if best.member == current {
        return None;
    }

    let score_upgrade = best.score >= cur.score.saturating_add(hysteresis);
    let latency_upgrade =
        best.score >= cur.score && rtt_beats(best.rtt_ms, cur.rtt_ms, f64::from(tolerance_ms));
    if score_upgrade || latency_upgrade {
        Some(Choice {
            member: best.member,
            reason: "quality_upgrade",
            switched: true,
        })
    } else {
        None
    }
}

fn rtt_beats(best: Option<f64>, current: Option<f64>, tolerance_ms: f64) -> bool {
    match (best, current) {
        (Some(b), Some(c)) => c > b + tolerance_ms,
        (Some(_), None) => true,
        _ => false,
    }
}

fn pick_best<'a>(candidates: &[&'a Candidate], current: usize) -> Option<&'a Candidate> {
    candidates.iter().copied().max_by(|a, b| {
        a.score
            .cmp(&b.score)
            .then_with(|| compare_rtt_desc(a.rtt_ms, b.rtt_ms))
            .then_with(|| (a.member == current).cmp(&(b.member == current)))
    })
}

fn compare_rtt_desc(a: Option<f64>, b: Option<f64>) -> std::cmp::Ordering {
    // Lower RTT is better, so smaller RTT compares Greater.
    match (a, b) {
        (Some(x), Some(y)) => y.total_cmp(&x),
        (Some(_), None) => std::cmp::Ordering::Greater,
        (None, Some(_)) => std::cmp::Ordering::Less,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct DecisionRecord {
    pub timestamp: u64,
    pub group_index: usize,
    pub group_tag: String,
    pub from_index: usize,
    pub from_tag: String,
    pub to_index: usize,
    pub to_tag: String,
    pub reason: String,
    pub old_score: u8,
    pub new_score: u8,
}

#[derive(Default)]
pub(crate) struct DecisionLog {
    entries: VecDeque<DecisionRecord>,
}

impl DecisionLog {
    pub fn push(&mut self, record: DecisionRecord) {
        if self.entries.len() >= MAX_DECISIONS {
            self.entries.pop_front();
        }
        self.entries.push_back(record);
    }

    pub fn snapshot(&self) -> Vec<DecisionRecord> {
        self.entries.iter().cloned().collect()
    }
}
