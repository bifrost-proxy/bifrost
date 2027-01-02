//! Delivery-rate congestion controller (BBRv2-inspired) for Auto QUIC paths.
//!
//! Addresses pathological behaviors in `quinn_proto::congestion::Bbr`:
//! 1. Unbounded Startup cwnd growth (`cwnd_gain < target_window` bug) that drove
//!    Quinn's pacer (`1.25 * cwnd / rtt`) into severe self-inflicted queue drops
//!    even on lossless links.
//! 2. Immediate `ProbeRtt` on the first non-app-limited ACK (`None => expired`),
//!    stalling First-MiB delivery by ~250 ms at `4 * MTU`.
//! 3. Premature Startup exit on a single random packet loss and unbounded
//!    `recovery_window` subtraction under sustained random or burst loss.
use quinn::congestion::{Controller, ControllerMetrics};
use quinn_proto::RttEstimator;
use std::{
    any::Any,
    time::{Duration, Instant},
};

const BW_WINDOW: usize = 8;
const PROBE_RTT_INTERVAL: Duration = Duration::from_secs(10);
const PROBE_RTT_DURATION: Duration = Duration::from_millis(120);
const MIN_EPOCH: Duration = Duration::from_millis(20);
const MAX_EPOCH: Duration = Duration::from_millis(500);
// 16-phase ProbeBw cycle: ProbeUp, brief gentle Drain, then 14 Cruise phases.
// Quinn's pacer sends at `1.25 * window() / smoothed_rtt`, so a 1.25x BDP
// cruise window saturates the link at >=93% efficiency with zero packet drops.
const PROBE_CYCLE: [f64; 16] = [
    1.32, 0.96, 1.25, 1.25, 1.25, 1.25, 1.25, 1.25, 1.25, 1.25, 1.25, 1.25, 1.25, 1.25, 1.25, 1.25,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Startup,
    Drain,
    ProbeBw,
    ProbeRtt,
}

#[derive(Clone, Debug)]
pub(super) struct DeliveryBbr {
    init_cwnd: u64,
    mtu: u64,
    min_cwnd: u64,
    cwnd: u64,
    mode: Mode,
    min_rtt: Option<Duration>,
    min_rtt_stamp: Option<Instant>,
    probe_rtt_end: Option<Instant>,
    epoch_start: Option<Instant>,
    epoch_acked: u64,
    epoch_non_app_limited_acked: u64,
    epoch_lost: u64,
    bw_samples: [u64; BW_WINDOW],
    bw_cursor: usize,
    has_full_epoch: bool,
    startup_best_bw: u64,
    startup_stalled_rounds: u8,
    cycle_index: usize,
    probe_up_rounds: u8,
    probe_up_stalls: u8,
    probe_up_baseline_bw: u64,
    had_queue: bool,
    queued_streak: u8,
    unqueued_streak: u8,
    was_app_limited: bool,
    smoothed_loss: f64,
    last_rtt: Duration,
    last_queued: bool,
    brutal_target_bps: Option<u64>,
    brutal_cooldown_epochs: u8,
}

impl DeliveryBbr {
    #[cfg(test)]
    pub(super) fn new(initial_window: u64, mtu: u16) -> Self {
        Self::new_with_target(initial_window, mtu, None)
    }

    pub(super) fn new_with_target(
        initial_window: u64,
        mtu: u16,
        brutal_target_bps: Option<u64>,
    ) -> Self {
        let mtu = u64::from(mtu).max(1200);
        let min_cwnd = mtu.saturating_mul(4);
        let init_cwnd = initial_window.max(min_cwnd);
        Self {
            init_cwnd,
            mtu,
            min_cwnd,
            cwnd: init_cwnd,
            mode: Mode::Startup,
            min_rtt: None,
            min_rtt_stamp: None,
            probe_rtt_end: None,
            epoch_start: None,
            epoch_acked: 0,
            epoch_non_app_limited_acked: 0,
            epoch_lost: 0,
            bw_samples: [0; BW_WINDOW],
            bw_cursor: 0,
            has_full_epoch: false,
            startup_best_bw: 0,
            startup_stalled_rounds: 0,
            cycle_index: 2,
            probe_up_rounds: 0,
            probe_up_stalls: 0,
            probe_up_baseline_bw: 0,
            had_queue: false,
            queued_streak: 0,
            unqueued_streak: 0,
            was_app_limited: false,
            smoothed_loss: 0.0,
            last_rtt: Duration::ZERO,
            last_queued: false,
            brutal_target_bps: brutal_target_bps.filter(|&bps| bps > 0),
            brutal_cooldown_epochs: 0,
        }
    }

    fn max_bw(&self) -> u64 {
        self.bw_samples.iter().copied().max().unwrap_or(0)
    }

    fn record_bw(&mut self, bw: u64) {
        self.bw_samples[self.bw_cursor] = bw;
        self.bw_cursor = (self.bw_cursor + 1) % BW_WINDOW;
    }

    fn loss_compensation(&self, queued: bool) -> f64 {
        if queued || self.brutal_cooldown_epochs > 0 || self.smoothed_loss < 0.05 {
            1.0
        } else {
            // Queue-aware safe Brutal compensation: invert unqueued random loss
            // up to 60% (2.5x ceiling). Disarms immediately when RTT rises.
            1.0 / (1.0 - self.smoothed_loss.min(0.60))
        }
    }

    fn bdp(&self) -> u64 {
        let Some(min_rtt) = self.min_rtt else {
            return 0;
        };
        let bw = self.max_bw();
        if bw == 0 || min_rtt.is_zero() {
            return 0;
        }
        (bw as f64 * min_rtt.as_secs_f64()) as u64
    }

    fn brutal_cwnd(&self, gain: f64, queued: bool) -> u64 {
        if queued || self.brutal_cooldown_epochs > 0 || gain < 1.0 {
            return 0;
        }
        let (Some(target_bps), Some(min_rtt)) = (self.brutal_target_bps, self.min_rtt) else {
            return 0;
        };
        if min_rtt.is_zero() {
            return 0;
        }
        let brutal_bdp = (target_bps as f64 * min_rtt.as_secs_f64()) as u64;
        let comp = self.loss_compensation(false);
        let raw = (brutal_bdp as f64 * comp) as u64;
        // Strict upper bound: never exceed 2.5x target BDP.
        let cap = brutal_bdp.saturating_mul(5) / 2;
        raw.min(cap)
    }

    fn target_cwnd(&self, gain: f64, queued: bool) -> u64 {
        let bdp = self.bdp();
        let brutal = self.brutal_cwnd(gain, queued);
        if bdp == 0 && brutal == 0 {
            return self.init_cwnd;
        }
        let scaled = ((bdp as f64 * gain * self.loss_compensation(queued)) as u64).max(brutal);
        // Add a modest 2-MSS slack for ACK aggregation without bloating small queues.
        scaled
            .saturating_add(self.mtu.saturating_mul(2))
            .max(self.min_cwnd)
    }

    fn probe_up_gain(&self) -> f64 {
        // Use a brisk 1.75x step when climbing out of a small bottleneck
        // (BDP < 512 KiB), and a gentler 1.32x probe on already high-BDP paths
        // so probing does not overflow modest queues.
        if self.bdp() < 512 * 1024 {
            1.75
        } else {
            PROBE_CYCLE[0]
        }
    }

    fn enter_probe_up(&mut self, baseline_bw: u64) {
        self.cycle_index = 0;
        self.probe_up_rounds = 1;
        self.probe_up_stalls = 0;
        self.probe_up_baseline_bw = baseline_bw;
        self.had_queue = false;
        self.queued_streak = 0;
        self.unqueued_streak = 0;
        let gain = self.probe_up_gain();
        let target = self.target_cwnd(gain, false);
        self.cwnd = if self.bdp() < 512 * 1024 {
            target.max(self.cwnd.saturating_add(self.cwnd.saturating_mul(3) / 4))
        } else {
            target
        };
    }

    fn complete_epoch(
        &mut self,
        now: Instant,
        elapsed: Duration,
        rtt: Duration,
        min_rtt: Duration,
    ) {
        let acked = self.epoch_acked;
        let non_app_limited = self.epoch_non_app_limited_acked;
        let lost = self.epoch_lost;
        self.epoch_acked = 0;
        self.epoch_non_app_limited_acked = 0;
        self.epoch_lost = 0;
        self.epoch_start = Some(now);

        let total = acked.saturating_add(lost);
        if total == 0 {
            return;
        }

        // Keep queued detection cleanly above normal Cruise (+25% BDP) jitter so
        // lossless full-rate transfers do not falsely trigger queue drain.
        // When Brutal target or heavy loss compensation is active, guard with a
        // tighter queue threshold (+20% / >= 10 ms) to disarm before queue bloat.
        let brutal_engaged = (self.brutal_target_bps.is_some() || self.smoothed_loss >= 0.30)
            && self.brutal_cooldown_epochs == 0;
        let rtt_excess = rtt.saturating_sub(min_rtt);
        let standard_queued =
            !min_rtt.is_zero() && rtt_excess >= (min_rtt * 3 / 10).max(Duration::from_millis(12));
        let brutal_queued = brutal_engaged
            && !min_rtt.is_zero()
            && rtt_excess >= (min_rtt / 5).max(Duration::from_millis(10));
        let queued = standard_queued || brutal_queued;
        self.last_queued = queued;
        if queued {
            self.queued_streak = self.queued_streak.saturating_add(1);
            if self.queued_streak >= 3 {
                self.had_queue = true;
            }
            self.unqueued_streak = 0;
            self.brutal_cooldown_epochs = 4;
        } else {
            self.queued_streak = 0;
            self.unqueued_streak = self.unqueued_streak.saturating_add(1);
            self.brutal_cooldown_epochs = self.brutal_cooldown_epochs.saturating_sub(1);
        }

        let epoch_loss = lost as f64 / total as f64;
        if queued {
            self.smoothed_loss = 0.0;
        } else {
            self.smoothed_loss = if self.smoothed_loss == 0.0 {
                epoch_loss
            } else {
                0.5 * self.smoothed_loss + 0.5 * epoch_loss
            };
        }

        let sample_bw = (acked as f64 / elapsed.as_secs_f64()) as u64;
        let prev_max = self.max_bw();
        let predominantly_app_limited = non_app_limited.saturating_mul(2) < acked;
        let exited_app_limited = self.was_app_limited && !predominantly_app_limited;
        self.was_app_limited = predominantly_app_limited;

        // Ignore tiny app-limited warmup epochs during Startup so a 16 KiB
        // preflight never caps the real bulk download's initial ramp.
        if !predominantly_app_limited {
            self.has_full_epoch = true;
            self.record_bw(sample_bw);
        } else if self.mode != Mode::Startup && sample_bw > prev_max {
            self.record_bw(sample_bw);
        }

        let cur_max = self.max_bw();
        match self.mode {
            Mode::Startup => {
                if queued && lost.saturating_mul(10) >= total {
                    self.mode = Mode::Drain;
                    self.cwnd = self.target_cwnd(0.85, true);
                } else if !predominantly_app_limited && cur_max > 0 {
                    let growth_target = self
                        .startup_best_bw
                        .saturating_add(self.startup_best_bw / 4);
                    if cur_max >= growth_target {
                        self.startup_best_bw = cur_max;
                        self.startup_stalled_rounds = 0;
                    } else {
                        self.startup_stalled_rounds = self.startup_stalled_rounds.saturating_add(1);
                        if self.startup_stalled_rounds >= 3 {
                            self.mode = if queued { Mode::Drain } else { Mode::ProbeBw };
                            self.cycle_index = 2;
                            self.cwnd = self.target_cwnd(if queued { 0.85 } else { 1.25 }, queued);
                        }
                    }
                }
            }
            Mode::Drain => {
                self.mode = Mode::ProbeBw;
                self.cycle_index = 2;
                self.cwnd = self.target_cwnd(
                    if queued {
                        0.85
                    } else {
                        PROBE_CYCLE[self.cycle_index]
                    },
                    queued,
                );
            }
            Mode::ProbeBw => {
                if self.cycle_index == 0 {
                    // Account for the 1-RTT feedback lag: round 1 transmits at the
                    // higher ProbeUp cwnd; round 2 observes the resulting ACKs.
                    // Tolerate one noisy random-loss epoch before exiting ProbeUp.
                    let up_gain = self.probe_up_gain();
                    if queued {
                        self.probe_up_rounds = 0;
                        self.probe_up_stalls = 0;
                        self.cycle_index = 1;
                        self.cwnd = self.target_cwnd(0.85, true);
                    } else if self.probe_up_rounds < 2 {
                        self.probe_up_rounds = self.probe_up_rounds.saturating_add(1);
                        self.cwnd = self.cwnd.max(self.target_cwnd(up_gain, false));
                    } else {
                        let threshold = self
                            .probe_up_baseline_bw
                            .saturating_add(self.probe_up_baseline_bw / 12);
                        if self.probe_up_baseline_bw > 0 && sample_bw >= threshold {
                            self.probe_up_baseline_bw = sample_bw;
                            self.probe_up_stalls = 0;
                            let target = self.target_cwnd(up_gain, false);
                            self.cwnd = if self.bdp() < 512 * 1024 {
                                target
                                    .max(self.cwnd.saturating_add(self.cwnd.saturating_mul(3) / 4))
                            } else {
                                target
                            };
                        } else if self.probe_up_stalls == 0 {
                            self.probe_up_stalls = 1;
                            self.cwnd = self.cwnd.max(self.target_cwnd(up_gain, false));
                        } else {
                            self.probe_up_rounds = 0;
                            self.probe_up_stalls = 0;
                            self.cycle_index = 1;
                            self.cwnd = self.target_cwnd(PROBE_CYCLE[1], false);
                        }
                    }
                } else if !queued
                    && ((self.had_queue && self.unqueued_streak >= 1)
                        || (exited_app_limited && self.bdp() < 512 * 1024))
                {
                    // Once a sustained bottleneck queue drains or a small-BDP
                    // send-window stall lifts, immediately probe upward.
                    self.enter_probe_up(cur_max.max(sample_bw));
                } else {
                    let next = (self.cycle_index + 1) % PROBE_CYCLE.len();
                    if next == 0 && !queued {
                        self.enter_probe_up(cur_max.max(sample_bw));
                    } else {
                        self.cycle_index = if next == 0 { 2 } else { next };
                        // Actively drain standing queues (< 1.0x BDP) so smoothed_rtt
                        // returns to min_rtt and Quinn's pacer stays at full rate.
                        let gain = if queued {
                            0.85
                        } else {
                            PROBE_CYCLE[self.cycle_index]
                        };
                        self.cwnd = self.target_cwnd(gain, queued);
                    }
                }
            }
            Mode::ProbeRtt => {
                if self.probe_rtt_end.is_some_and(|end| now >= end) {
                    self.probe_rtt_end = None;
                    self.min_rtt_stamp = Some(now);
                    self.mode = Mode::ProbeBw;
                    self.cycle_index = 2;
                    self.cwnd = self.target_cwnd(PROBE_CYCLE[self.cycle_index], queued);
                }
            }
        }

        // Only enter ProbeRtt after 10 full seconds without a new min_rtt,
        // never on initial startup / First MiB.
        if self.mode == Mode::ProbeBw
            && !predominantly_app_limited
            && self
                .min_rtt_stamp
                .is_some_and(|stamp| now.saturating_duration_since(stamp) >= PROBE_RTT_INTERVAL)
        {
            self.mode = Mode::ProbeRtt;
            self.probe_rtt_end = Some(now + min_rtt.max(PROBE_RTT_DURATION));
            self.cwnd = (self.bdp() / 2).max(self.min_cwnd);
        }
    }

    fn on_ack_sample(
        &mut self,
        now: Instant,
        bytes: u64,
        app_limited: bool,
        cur_rtt: Duration,
        est_min: Duration,
    ) {
        self.last_rtt = cur_rtt;

        if !est_min.is_zero() {
            match self.min_rtt {
                None => {
                    self.min_rtt = Some(est_min);
                    self.min_rtt_stamp = Some(now);
                }
                Some(prev) if est_min <= prev => {
                    self.min_rtt = Some(est_min);
                    self.min_rtt_stamp = Some(now);
                }
                Some(_) => {}
            }
        }

        let start = *self.epoch_start.get_or_insert(now);
        let period = self.min_rtt.unwrap_or(cur_rtt).clamp(MIN_EPOCH, MAX_EPOCH);
        let elapsed = now.saturating_duration_since(start);

        // Discard stale idle epochs without poisoning bandwidth history.
        if elapsed > period.saturating_mul(6) {
            self.epoch_start = Some(now);
            self.epoch_acked = 0;
            self.epoch_non_app_limited_acked = 0;
            self.epoch_lost = 0;
        }

        self.epoch_acked = self.epoch_acked.saturating_add(bytes);
        if !app_limited {
            self.epoch_non_app_limited_acked =
                self.epoch_non_app_limited_acked.saturating_add(bytes);
        }

        if self.mode == Mode::Startup {
            let unqueued_loss = !self.last_queued
                && (self.smoothed_loss >= 0.08 || self.brutal_target_bps.is_some());
            let cap = if !self.has_full_epoch {
                self.init_cwnd
                    .saturating_mul(if unqueued_loss { 8 } else { 6 })
            } else if unqueued_loss {
                self.target_cwnd(2.60, false)
                    .max(self.init_cwnd.saturating_mul(5))
            } else {
                self.target_cwnd(1.80, self.last_queued)
                    .max(self.init_cwnd.saturating_mul(2))
            };
            let step = if unqueued_loss {
                (bytes as f64 * 1.5 * self.loss_compensation(false)) as u64
            } else if !self.has_full_epoch && !self.last_queued {
                // Before the first full epoch completes, ramp cleanly at 1.5x per ACK
                // up to 3 * init_cwnd (768 KiB) so random loss on RTT 1 never stalls First MiB.
                bytes.saturating_add(bytes / 2)
            } else {
                bytes
            };
            if self.cwnd < cap {
                self.cwnd = self.cwnd.saturating_add(step).min(cap);
            }
        }

        let elapsed = now.saturating_duration_since(self.epoch_start.unwrap_or(now));
        if elapsed >= period {
            let min_rtt = self.min_rtt.unwrap_or(cur_rtt);
            self.complete_epoch(now, elapsed, cur_rtt, min_rtt);
        }
    }
}

impl Controller for DeliveryBbr {
    fn on_sent(&mut self, _now: Instant, _bytes: u64, _last_packet_number: u64) {}

    fn on_ack(
        &mut self,
        now: Instant,
        _sent: Instant,
        bytes: u64,
        app_limited: bool,
        rtt: &RttEstimator,
    ) {
        self.on_ack_sample(now, bytes, app_limited, rtt.get(), rtt.min());
    }

    fn on_end_acks(
        &mut self,
        _now: Instant,
        _in_flight: u64,
        _app_limited: bool,
        _largest_packet_num_acked: Option<u64>,
    ) {
    }

    fn on_congestion_event(
        &mut self,
        now: Instant,
        _sent: Instant,
        is_persistent_congestion: bool,
        lost_bytes: u64,
    ) {
        self.epoch_lost = self.epoch_lost.saturating_add(lost_bytes);
        if is_persistent_congestion {
            // During a tiny pre-bulk warmup under high random loss, avoid
            // collapsing below a modest floor that would stall First-MiB ramp.
            self.cwnd = if self.has_full_epoch {
                self.min_cwnd
            } else {
                (self.init_cwnd / 4).max(self.min_cwnd)
            };
            self.bw_samples = [0; BW_WINDOW];
            self.has_full_epoch = false;
            self.mode = Mode::Startup;
            self.startup_best_bw = 0;
            self.startup_stalled_rounds = 0;
            self.probe_up_rounds = 0;
            self.probe_up_stalls = 0;
            self.probe_up_baseline_bw = 0;
            self.had_queue = false;
            self.queued_streak = 0;
            self.unqueued_streak = 0;
            self.epoch_start = Some(now);
            self.epoch_acked = 0;
            self.epoch_non_app_limited_acked = 0;
            self.epoch_lost = 0;
        }
    }

    fn on_mtu_update(&mut self, new_mtu: u16) {
        self.mtu = u64::from(new_mtu).max(1200);
        self.min_cwnd = self.mtu.saturating_mul(4);
        self.init_cwnd = self.init_cwnd.max(self.min_cwnd);
        self.cwnd = self.cwnd.max(self.min_cwnd);
    }

    fn window(&self) -> u64 {
        self.cwnd.max(self.min_cwnd)
    }

    fn metrics(&self) -> ControllerMetrics {
        let bw = self.max_bw();
        let mut metrics = ControllerMetrics::default();
        metrics.congestion_window = self.window();
        metrics.pacing_rate = (bw > 0).then_some(bw.saturating_mul(8));
        metrics
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(self.clone())
    }

    fn initial_window(&self) -> u64 {
        self.init_cwnd
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_ignores_tiny_warmup_and_bounds_lossless_cruise_without_probe_rtt_stall() {
        let t0 = Instant::now();
        let mut bbr = DeliveryBbr::new(262_144, 1350);
        let rtt = Duration::from_millis(50);

        // App-limited 16 KiB warmup must not poison Startup or trigger ProbeRtt.
        bbr.on_ack_sample(t0, 16_384, true, rtt, rtt);
        bbr.on_ack_sample(t0 + Duration::from_millis(55), 16_384, true, rtt, rtt);
        assert_eq!(bbr.mode, Mode::Startup);
        assert!(!bbr.has_full_epoch);

        // Feed full 200 Mbps (1.25 MiB per 50 ms RTT) epochs -> Startup converges cleanly to ProbeBw.
        let mut now = t0 + Duration::from_millis(110);
        for _ in 0..6 {
            bbr.on_ack_sample(now, 1_250_000, false, rtt, rtt);
            now += Duration::from_millis(50);
        }
        assert_eq!(bbr.mode, Mode::ProbeBw);
        assert!(bbr.window() >= 1_200_000 && bbr.window() <= 2_200_000);
        assert!(bbr.metrics().pacing_rate.unwrap() > 0);
        assert_eq!(bbr.initial_window(), 262_144);

        // ProbeRtt only enters after 10 s without a new min_rtt, keeps >= 0.5*BDP, and exits cleanly.
        let higher_rtt = Duration::from_millis(52);
        let after_10s = now + PROBE_RTT_INTERVAL + Duration::from_millis(100);
        bbr.on_ack_sample(after_10s, 1_250_000, false, higher_rtt, higher_rtt);
        bbr.on_ack_sample(
            after_10s + Duration::from_millis(55),
            1_250_000,
            false,
            higher_rtt,
            higher_rtt,
        );
        assert_eq!(bbr.mode, Mode::ProbeRtt);
        assert!(bbr.window() >= 500_000);
        let after_probe = after_10s + Duration::from_millis(250);
        bbr.on_ack_sample(after_probe, 600_000, false, rtt, rtt);
        assert_eq!(bbr.mode, Mode::ProbeBw);
    }

    #[test]
    fn queued_bottleneck_drains_and_fast_probes_up_when_capacity_returns() {
        let t0 = Instant::now();
        let mut bbr = DeliveryBbr::new(262_144, 1350);
        let min_rtt = Duration::from_millis(50);
        let queued_rtt = Duration::from_millis(85);

        // Prime min_rtt then hit sustained queueing + >=10% loss on a 15 Mbps bottleneck.
        bbr.on_ack_sample(t0, 100_000, false, min_rtt, min_rtt);
        let mut now = t0 + Duration::from_millis(55);
        for _ in 0..6 {
            bbr.on_congestion_event(now, now, false, 30_000);
            bbr.on_ack_sample(now, 90_000, false, queued_rtt, min_rtt);
            now += Duration::from_millis(55);
        }
        assert_eq!(bbr.mode, Mode::ProbeBw);
        assert!(bbr.had_queue);
        let bottleneck_cwnd = bbr.window();
        assert!(bottleneck_cwnd < 300_000);

        // Once queue drains for 2 unqueued epochs, fast ProbeUp ramps cwnd rapidly.
        for _ in 0..2 {
            bbr.on_ack_sample(now, 120_000, false, min_rtt, min_rtt);
            now += Duration::from_millis(55);
        }
        assert_eq!(bbr.cycle_index, 0);
        // Feed growing delivery across ProbeUp epochs (with 1 noisy stall tolerance).
        for bytes in [160_000u64, 240_000, 240_000, 360_000, 540_000] {
            bbr.on_ack_sample(now, bytes, false, min_rtt, min_rtt);
            now += Duration::from_millis(55);
        }
        assert!(bbr.window() > bottleneck_cwnd * 3);
        // If queue returns during ProbeUp, immediately exit to Drain.
        bbr.on_ack_sample(now, 300_000, false, queued_rtt, min_rtt);
        assert_eq!(bbr.cycle_index, 1);
    }

    #[test]
    fn random_loss_compensation_persistent_congestion_and_mtu_updates() {
        let t0 = Instant::now();
        let mut bbr = DeliveryBbr::new(262_144, 1350);
        let rtt = Duration::from_millis(50);

        // Warmup persistent congestion keeps a safe init_cwnd / 4 floor.
        bbr.on_congestion_event(t0, t0, true, 50_000);
        assert_eq!(bbr.window(), 262_144 / 4);

        // Unqueued 25% loss compensates cwnd without collapsing.
        let mut now = t0 + Duration::from_millis(55);
        for _ in 0..8 {
            bbr.on_congestion_event(now, now, false, 300_000);
            bbr.on_ack_sample(now, 900_000, false, rtt, rtt);
            now += Duration::from_millis(55);
        }
        assert!(bbr.loss_compensation(false) > 1.25);
        assert_eq!(bbr.loss_compensation(true), 1.0);
        assert!(bbr.window() >= 1_000_000);

        // Bulk persistent congestion resets to RFC 9002 min_cwnd (4 * MTU).
        bbr.on_mtu_update(1452);
        assert_eq!(bbr.min_cwnd, 4 * 1452);
        bbr.on_congestion_event(now, now, true, 100_000);
        assert_eq!(bbr.window(), 4 * 1452);
        assert_eq!(bbr.mode, Mode::Startup);

        // Clone and no-op callbacks preserve state cleanly.
        bbr.on_sent(now, 1452, 1);
        bbr.on_end_acks(now, 1452, false, Some(1));
        let cloned = bbr.clone_box();
        assert_eq!(cloned.window(), bbr.window());
    }

    #[test]
    fn queue_aware_brutal_compensation_boosts_unqueued_loss_and_disarms_on_queue() {
        let t0 = Instant::now();
        let min_rtt = Duration::from_millis(50);
        let queued_rtt = Duration::from_millis(65); // +30% / +15ms -> triggers brutal queue guard
                                                    // Configure explicit 25 MB/s (200 Mbps) target rate.
        let mut bbr = DeliveryBbr::new_with_target(262_144, 1350, Some(25_000_000));

        // Prime min_rtt with 50% unqueued random loss -> compensation reaches 2.0x (within 2.5x cap).
        let mut now = t0;
        for _ in 0..8 {
            bbr.on_congestion_event(now, now, false, 500_000);
            bbr.on_ack_sample(now, 500_000, false, min_rtt, min_rtt);
            now += Duration::from_millis(55);
        }
        assert!(bbr.loss_compensation(false) > 1.9);
        assert!(bbr.loss_compensation(false) <= 2.5);
        // 25 MB/s * 50ms = 1.25 MB BDP; with ~2x loss comp -> ~2.5 MB cwnd.
        let brutal_window = bbr.window();
        assert!((2_000_000..=3_200_000).contains(&brutal_window));

        // Even at 80% unqueued loss, compensation is strictly capped at 60% (2.5x).
        for _ in 0..6 {
            bbr.on_congestion_event(now, now, false, 800_000);
            bbr.on_ack_sample(now, 200_000, false, min_rtt, min_rtt);
            now += Duration::from_millis(55);
        }
        assert!((bbr.loss_compensation(false) - 2.5).abs() < 0.01);

        // As soon as RTT rises (queueing detected), Brutal compensation disarms immediately.
        bbr.on_congestion_event(now, now, false, 100_000);
        bbr.on_ack_sample(now, 400_000, false, queued_rtt, min_rtt);
        assert_eq!(bbr.loss_compensation(false), 1.0);
        assert!(bbr.brutal_cooldown_epochs > 0);
        assert!(bbr.window() < brutal_window);
    }
}
