//! Select a congestion controller once, on the first acknowledged flight.
//! A low-latency path can fill a small UDP queue before BBR gets feedback.
//! On longer paths keep our delivery-rate BBR controller, including its existing samples.
mod bbr;

use bbr::DeliveryBbr;
use quinn::congestion::{BbrConfig, Controller, ControllerFactory, ControllerMetrics, CubicConfig};
use quinn_proto::RttEstimator;
use std::{
    any::Any,
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) struct Auto {
    pub bbr: Arc<BbrConfig>,
    pub max_rtt: Duration,
    pub brutal_target_bps: Option<u64>,
}

impl ControllerFactory for Auto {
    fn build(self: Arc<Self>, now: Instant, mtu: u16) -> Box<dyn Controller> {
        let initial_window = self.bbr.clone().build(now, mtu).initial_window();
        Box::new(Startup {
            brake: LossBrake {
                brutal_target_bps: self.brutal_target_bps,
                ..Default::default()
            },
            pending: Some((self.max_rtt, mtu)),
            inner: Box::new(DeliveryBbr::new_with_target(
                initial_window,
                mtu,
                self.brutal_target_bps,
            )),
        })
    }
}

// Quinn uses window() for both admission and pacing. A BBR estimate
// learned during a short burst may outlive a sudden link capacity drop.
// Bound it by recent ACK delivery only after substantial measured loss.
#[derive(Clone, Copy, Default)]
struct LossBrake {
    start: Option<Instant>,
    acked: u64,
    lost: u64,
    severe_flight: Option<u64>,
    bulk: [u64; 2],
    cap: Option<u64>,
    brutal_target_bps: Option<u64>,
}

impl LossBrake {
    fn ack(&mut self, now: Instant, bytes: u64, rtt: Duration, min_rtt: Duration, native: u64) {
        let elapsed = now.saturating_duration_since(*self.start.get_or_insert(now));
        let period = rtt.clamp(Duration::from_millis(40), Duration::from_secs(1));
        if elapsed > period * 5 {
            *self = Self {
                start: Some(now),
                brutal_target_bps: self.brutal_target_bps,
                ..Default::default()
            };
        }
        self.acked = self.acked.saturating_add(bytes);
        if elapsed < period || elapsed > period * 5 {
            return;
        }
        let total = self.acked.saturating_add(self.lost);
        // A single compressed ACK batch or random radio loss must not
        // collapse the window. Require two severe epochs and retain the
        // better delivery estimate of the pair.
        let flight = (self.acked as f64 * rtt.as_secs_f64() / elapsed.as_secs_f64()) as u64;
        // A large delivery sample with persistent moderate loss can keep
        // growing a stale BBR estimate even though goodput is flat. Only
        // constrain bulk transfers after three consecutive full epochs.
        // Persistent random loss alone is not a queue signal. Without a
        // delay increase, keep the original severe-loss guard and probing.
        let queued = rtt.saturating_sub(min_rtt) >= (min_rtt / 5).max(Duration::from_millis(8));
        let bulk = queued && flight >= 512 * 1024 && self.lost.saturating_mul(10) >= total;
        // Store only our delivery bound. window() already applies the live
        // controller window. Latching a temporary recovery dip here can
        // keep a connection below even the severe-loss floor for many RTTs.
        if bulk && (self.bulk[0] != 0 || self.cap.is_some()) {
            let best = flight.max(self.bulk[0]).max(self.bulk[1]);
            let target = best.saturating_add(best / 4);
            self.cap = Some(self.cap.unwrap_or(target).min(target));
            self.severe_flight = None;
        } else if self.lost >= 8 * 1200 && self.lost.saturating_mul(4) >= total {
            if let Some(previous) = self.severe_flight.replace(flight) {
                // Under unqueued 45%..55% random loss, `2 * flight` equals `1.0 * cwnd`
                // and would pin cwnd at 128 KiB forever. Allow a 3x unqueued ceiling so
                // DeliveryBbr's safe Brutal compensation can sustain high goodput while
                // queueing or >55% collapse remains tightly bounded.
                let unqueued_heavy_random = !queued
                    && self.lost.saturating_mul(100) >= total.saturating_mul(45)
                    && self.lost.saturating_mul(100) <= total.saturating_mul(55);
                let mut target = if unqueued_heavy_random {
                    previous.max(flight).saturating_mul(3).max(256 * 1024)
                } else {
                    previous.max(flight).saturating_mul(2).max(128 * 1024)
                };
                if !queued {
                    if let Some(bps) = self.brutal_target_bps.filter(|&b| b > 0) {
                        let brutal_floor = (bps as f64 * min_rtt.as_secs_f64() * 2.5) as u64;
                        target = target.max(brutal_floor);
                    }
                }
                let cap = self.cap.unwrap_or(target);
                // With sustained loss and no queue, allow brisk 2x recovery probing
                // (still bounded by recent delivery target) if both recent samples
                // support the current bound.
                let floor_div = if unqueued_heavy_random { 3 } else { 2 };
                let next = if !queued && previous.min(flight) >= cap / floor_div {
                    cap.saturating_mul(2)
                } else {
                    cap
                };
                self.cap = Some(next.min(target));
            }
        } else {
            self.severe_flight = None;
            if let Some(cap) = self.cap {
                // Probe more slowly while a queue persists. A 25% increase every
                // RTT can undo a bulk cap before another loss sample arrives.
                let step = if queued && cap >= 512 * 1024 {
                    cap / 16
                } else {
                    cap / 4
                };
                let probe = cap.saturating_add(step.max(1200));
                self.cap = (probe < native).then_some(probe);
            }
        }
        self.bulk = if bulk { [self.bulk[1], flight] } else { [0; 2] };
        self.acked = 0;
        self.lost = 0;
        self.start = Some(now);
    }
}

struct Startup {
    brake: LossBrake,
    pending: Option<(Duration, u16)>,
    inner: Box<dyn Controller>,
}

impl Startup {
    fn select(&mut self, now: Instant, sent: Instant) {
        // Quinn updates its RTT estimator after this ACK batch. Use the
        // acknowledged packet's own send timestamp, never the initial estimate.
        if let Some((max_rtt, mtu)) = self.pending.take() {
            if now
                .checked_duration_since(sent)
                .is_some_and(|age| age <= max_rtt)
            {
                self.inner = Arc::new(CubicConfig::default()).build(now, mtu);
            }
        }
    }
}

impl Controller for Startup {
    fn on_sent(&mut self, now: Instant, bytes: u64, last: u64) {
        self.inner.on_sent(now, bytes, last);
    }

    fn on_ack(
        &mut self,
        now: Instant,
        sent: Instant,
        bytes: u64,
        limited: bool,
        rtt: &RttEstimator,
    ) {
        self.select(now, sent);
        self.inner.on_ack(now, sent, bytes, limited, rtt);
        self.brake
            .ack(now, bytes, rtt.get(), rtt.min(), self.inner.window());
    }

    fn on_end_acks(&mut self, now: Instant, flight: u64, limited: bool, largest: Option<u64>) {
        self.inner.on_end_acks(now, flight, limited, largest);
    }

    fn on_congestion_event(&mut self, now: Instant, sent: Instant, persistent: bool, lost: u64) {
        // Never reset a controller in recovery, even if the first ACK is fast.
        self.pending = None;
        self.brake.lost = self.brake.lost.saturating_add(lost);
        self.inner.on_congestion_event(now, sent, persistent, lost);
    }

    fn on_mtu_update(&mut self, mtu: u16) {
        if let Some((_, current)) = &mut self.pending {
            *current = mtu;
        }
        self.inner.on_mtu_update(mtu);
    }

    fn window(&self) -> u64 {
        self.inner.window().min(self.brake.cap.unwrap_or(u64::MAX))
    }
    fn initial_window(&self) -> u64 {
        self.inner.initial_window()
    }
    fn metrics(&self) -> ControllerMetrics {
        let mut metrics = self.inner.metrics();
        metrics.congestion_window = self.window();
        metrics
    }
    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(Self {
            brake: self.brake,
            pending: self.pending,
            inner: self.inner.clone_box(),
        })
    }
    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quinn::congestion::Cubic;

    fn fresh(now: Instant) -> Box<Startup> {
        let mut cfg = BbrConfig::default();
        cfg.initial_window(64_000);
        let factory = Arc::new(Auto {
            bbr: Arc::new(cfg),
            max_rtt: Duration::from_millis(7),
            brutal_target_bps: None,
        });
        factory
            .build(now, 1200)
            .into_any()
            .downcast::<Startup>()
            .unwrap()
    }

    #[test]
    fn loss_brake_tracks_delivery_without_increasing_native_window() {
        let t = Instant::now();
        let period = Duration::from_millis(50);
        let mut a = fresh(t);
        let b = fresh(t);
        a.brake.ack(t, 40_000, period, period, 300_000);
        a.on_congestion_event(t, t, false, 20_000);
        a.brake.ack(t + period, 40_000, period, period, 300_000);
        assert_eq!(
            a.brake.severe_flight, None,
            "20% loss alone must not throttle"
        );
        a.brake.lost = 40_000;
        a.brake.ack(t + period * 2, 80_000, period, period, 300_000);
        assert_eq!(a.brake.cap, None);
        a.brake.lost = 40_000;
        a.brake.ack(t + period * 3, 10_000, period, period, 300_000);
        assert_eq!(a.brake.cap, Some(160_000));
        assert!(a.window() <= a.inner.window());
        assert_eq!(a.metrics().congestion_window, a.window());
        assert_eq!(b.brake.cap, None);
        a.brake.ack(t + period * 4, 80_000, period, period, 300_000);
        assert_eq!(a.brake.cap, Some(200_000));
        a.brake.ack(t + period * 5, 80_000, period, period, 210_000);
        assert_eq!(a.brake.cap, None);
        for i in 6..=7 {
            a.brake.lost = 10_000;
            a.brake.ack(t + period * i, 1200, period, period, 300_000);
        }
        assert_eq!(a.brake.cap, Some(131_072));
        a.brake.ack(t + period * 13, 1200, period, period, 300_000);
        assert_eq!(a.brake.cap, None);
        assert_eq!(a.brake.severe_flight, None);
    }

    #[test]
    fn recovery_dip_does_not_latch_below_the_delivery_bound() {
        let t = Instant::now();
        let rtt = Duration::from_millis(50);
        let mut a = fresh(t);
        a.brake.ack(t, 0, rtt, rtt, 56_972);
        for i in 1..=3 {
            a.brake.lost = 40_000;
            let native = if i < 3 { 56_972 } else { 512_000 };
            a.brake.ack(t + rtt * i, 30_000, rtt, rtt, native);
            if i >= 2 {
                assert_eq!(a.brake.cap, Some(128 * 1024));
                assert_eq!(a.window(), a.inner.window().min(128 * 1024));
            }
        }
        a.brake.ack(t + rtt * 4, 80_000, rtt, rtt, 512_000);
        assert_eq!(a.brake.cap, Some(160 * 1024));

        let mut bulk = LossBrake::default();
        let base = Duration::from_millis(35);
        bulk.ack(t, 0, rtt, base, 8_000_000);
        for i in 1..=3 {
            bulk.lost = 200_000;
            bulk.ack(t + rtt * i, 1_000_000, rtt, base, 600_000);
        }
        assert_eq!(bulk.cap, Some(1_250_000));
    }

    #[test]
    fn severe_loss_probes_only_when_delivery_recovers_without_a_queue() {
        let t = Instant::now();
        let rtt = Duration::from_millis(50);
        let mut b = LossBrake::default();
        b.ack(t, 0, rtt, rtt, 2_000_000);
        for (i, (delivered, min_ms, expected)) in [
            (30_000, 50, None),
            (30_000, 50, Some(131_072)),
            (90_000, 50, Some(131_072)),
            (90_000, 35, Some(131_072)),
            (90_000, 50, Some(180_000)),
            (120_000, 50, Some(240_000)),
        ]
        .into_iter()
        .enumerate()
        {
            b.lost = 50_000;
            b.ack(
                t + rtt * (i as u32 + 1),
                delivered,
                rtt,
                Duration::from_millis(min_ms),
                2_000_000,
            );
            assert_eq!(b.cap, expected);
        }
    }

    #[test]
    fn sustained_bulk_loss_reduces_overshoot_and_releases_on_recovery() {
        let t = Instant::now();
        let rtt = Duration::from_millis(60);
        let base_rtt = Duration::from_millis(45);
        let mut brake = LossBrake::default();
        brake.ack(t, 0, rtt, base_rtt, 8_000_000);
        for i in 1..=3 {
            brake.lost = 200_000;
            brake.ack(t + rtt * i, 1_000_000, rtt, base_rtt, 8_000_000);
            if i < 3 {
                assert!(brake.cap.is_none());
            }
        }
        assert_eq!(brake.cap, Some(1_250_000));
        brake.lost = 300_000;
        brake.ack(t + rtt * 4, 2_000_000, rtt, base_rtt, 8_000_000);
        assert_eq!(brake.cap, Some(1_250_000));
        brake.ack(t + rtt * 5, 1_000_000, rtt, base_rtt, 8_000_000);
        assert_eq!(brake.cap, Some(1_328_125));
        brake.lost = 200_000;
        brake.ack(t + rtt * 6, 1_000_000, rtt, base_rtt, 8_000_000);
        assert_eq!(brake.cap, Some(1_250_000));
        brake.ack(t + rtt * 12, 1_000, rtt, base_rtt, 8_000_000);
        assert!(brake.cap.is_none());
        assert_eq!(brake.bulk, [0; 2]);
    }

    #[test]
    fn sustained_loss_without_queue_growth_does_not_pin_bulk_window() {
        let t = Instant::now();
        let rtt = Duration::from_millis(50);
        let base_rtt = Duration::from_millis(48);
        let mut brake = LossBrake::default();
        brake.ack(t, 0, rtt, rtt, 8_000_000);
        for i in 1..=6 {
            brake.lost = 200_000;
            brake.ack(t + rtt * i, 1_000_000, rtt, base_rtt, 8_000_000);
        }
        assert_eq!(brake.cap, None);
        assert_eq!(brake.bulk, [0; 2]);
        brake.cap = Some(1_000_000);
        brake.lost = 200_000;
        brake.ack(t + rtt * 7, 1_000_000, rtt, rtt, 8_000_000);
        assert_eq!(brake.cap, Some(1_250_000));
    }

    #[test]
    fn quic_tuning_selects_once_and_preserves_recovery() {
        let t = Instant::now();
        let early = t + Duration::from_millis(7);
        let late = early + Duration::from_micros(1);
        let mut short = fresh(t);
        assert_eq!(short.initial_window(), 64_000);
        short.on_mtu_update(1280);
        assert_eq!(short.pending.unwrap().1, 1280);
        let mut long = short.clone_box().into_any().downcast::<Startup>().unwrap();
        short.select(early, t);
        short.select(late, t);
        assert!(short.inner.into_any().is::<Cubic>());
        long.select(late, t);
        long.select(early, t);
        assert!(long.inner.into_any().is::<DeliveryBbr>());

        let mut loss = fresh(t);
        loss.on_sent(t, 1200, 1);
        loss.on_congestion_event(early, t, false, 1200);
        loss.select(early, t);
        assert!(loss.pending.is_none());
        assert_eq!(loss.metrics().congestion_window, loss.window());
        assert!(loss.inner.into_any().is::<DeliveryBbr>());
    }

    #[test]
    fn loss_brake_honors_brutal_floor_only_when_unqueued() {
        let t = Instant::now();
        let rtt = Duration::from_millis(50);
        let mut brake = LossBrake {
            brutal_target_bps: Some(20_000_000),
            ..Default::default()
        };
        brake.ack(t, 0, rtt, rtt, 4_000_000);
        for i in 1..=2 {
            brake.lost = 100_000;
            brake.ack(t + rtt * i, 100_000, rtt, rtt, 4_000_000);
        }
        // Unqueued: 20 MB/s * 50 ms * 2.5 = 2.5 MB floor keeps Brutal target unthrottled.
        assert!(brake.cap.unwrap() >= 2_400_000);

        // Once RTT rises (queueing), LossBrake immediately caps based on measured delivery.
        let mut queued_brake = LossBrake {
            brutal_target_bps: Some(20_000_000),
            ..Default::default()
        };
        let queued_rtt = Duration::from_millis(80);
        queued_brake.ack(t, 0, queued_rtt, rtt, 4_000_000);
        for i in 1..=2 {
            queued_brake.lost = 100_000;
            queued_brake.ack(t + queued_rtt * i, 100_000, queued_rtt, rtt, 4_000_000);
        }
        assert!(queued_brake.cap.unwrap() <= 300_000);
    }
}
