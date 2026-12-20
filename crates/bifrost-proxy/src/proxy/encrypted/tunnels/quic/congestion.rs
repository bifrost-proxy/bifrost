//! Select a stock Quinn controller once, on the first acknowledged flight.
//! A low-latency path can fill a small UDP queue before BBR gets feedback.
//! On longer paths keep BBR, including its existing delivery samples.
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
}

impl ControllerFactory for Auto {
    fn build(self: Arc<Self>, now: Instant, mtu: u16) -> Box<dyn Controller> {
        Box::new(Startup {
            pending: Some((self.max_rtt, mtu)),
            inner: self.bbr.clone().build(now, mtu),
        })
    }
}

struct Startup {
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
    }

    fn on_end_acks(&mut self, now: Instant, flight: u64, limited: bool, largest: Option<u64>) {
        self.inner.on_end_acks(now, flight, limited, largest);
    }

    fn on_congestion_event(&mut self, now: Instant, sent: Instant, persistent: bool, lost: u64) {
        // Never reset a controller in recovery, even if the first ACK is fast.
        self.pending = None;
        self.inner.on_congestion_event(now, sent, persistent, lost);
    }

    fn on_mtu_update(&mut self, mtu: u16) {
        if let Some((_, current)) = &mut self.pending {
            *current = mtu;
        }
        self.inner.on_mtu_update(mtu);
    }

    fn window(&self) -> u64 {
        self.inner.window()
    }
    fn initial_window(&self) -> u64 {
        self.inner.initial_window()
    }
    fn metrics(&self) -> ControllerMetrics {
        self.inner.metrics()
    }
    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(Self {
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
    use quinn::congestion::{Bbr, Cubic};

    fn fresh(now: Instant) -> Box<Startup> {
        let mut cfg = BbrConfig::default();
        cfg.initial_window(64_000);
        let factory = Arc::new(Auto {
            bbr: Arc::new(cfg),
            max_rtt: Duration::from_millis(7),
        });
        factory
            .build(now, 1200)
            .into_any()
            .downcast::<Startup>()
            .unwrap()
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
        assert!(long.inner.into_any().is::<Bbr>());

        let mut loss = fresh(t);
        loss.on_sent(t, 1200, 1);
        loss.on_congestion_event(early, t, false, 1200);
        loss.select(early, t);
        assert!(loss.pending.is_none());
        assert_eq!(loss.metrics().congestion_window, loss.window());
        assert!(loss.inner.into_any().is::<Bbr>());
    }
}
