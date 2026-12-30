//! Performance observability center: per-protocol forwarding stats, bounded
//! time-series snapshots, and overload / bottleneck diagnosis for `bifrost-vpn`.
use crate::{
    flows::Plane,
    paths::{quality::now_epoch_secs, quality::RoutingSummary, Graph},
    policy::Plan,
    tunnel::Status,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

pub(crate) const MAX_SERIES_SAMPLES: usize = 60;
const PROTOCOL_NAMES: [&str; 9] = [
    "hysteria2",
    "tuic",
    "trojan",
    "shadowsocks",
    "wireguard",
    "direct",
    "dns",
    "rejected",
    "other",
];

fn protocol_slot(name: &str) -> usize {
    if name.eq_ignore_ascii_case("hysteria2") || name.eq_ignore_ascii_case("hy2") {
        0
    } else if name.eq_ignore_ascii_case("tuic") {
        1
    } else if name.eq_ignore_ascii_case("trojan") {
        2
    } else if name.eq_ignore_ascii_case("shadowsocks") || name.eq_ignore_ascii_case("ss") {
        3
    } else if name.eq_ignore_ascii_case("wireguard") || name.eq_ignore_ascii_case("wg") {
        4
    } else if name.eq_ignore_ascii_case("direct") {
        5
    } else if name.eq_ignore_ascii_case("dns") {
        6
    } else if name.eq_ignore_ascii_case("rejected") {
        7
    } else {
        8
    }
}

#[derive(Default)]
pub(crate) struct ProtocolBucket {
    pub connections: AtomicU64,
    pub active: AtomicU64,
    pub errors: AtomicU64,
    pub tx_bytes: AtomicU64,
    pub rx_bytes: AtomicU64,
    pub connect_latency_us_sum: AtomicU64,
    pub connect_samples: AtomicU64,
}

#[derive(Default)]
pub(crate) struct ProtocolMetrics {
    buckets: [ProtocolBucket; 9],
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct ProtocolSnapshot {
    pub protocol: &'static str,
    pub connections: u64,
    pub active: u64,
    pub errors: u64,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub avg_connect_ms: Option<f64>,
}

impl ProtocolMetrics {
    pub fn record_connection(&self, protocol: &str) {
        self.buckets[protocol_slot(protocol)]
            .connections
            .fetch_add(1, Relaxed);
    }

    pub fn record_connect_latency(&self, protocol: &str, elapsed: Duration) {
        let bucket = &self.buckets[protocol_slot(protocol)];
        bucket
            .connect_latency_us_sum
            .fetch_add(elapsed.as_micros() as u64, Relaxed);
        bucket.connect_samples.fetch_add(1, Relaxed);
    }

    pub fn record_error(&self, protocol: &str) {
        self.buckets[protocol_slot(protocol)]
            .errors
            .fetch_add(1, Relaxed);
    }

    pub fn record_bytes(&self, protocol: &str, tx: u64, rx: u64) {
        let bucket = &self.buckets[protocol_slot(protocol)];
        if tx != 0 {
            bucket.tx_bytes.fetch_add(tx, Relaxed);
        }
        if rx != 0 {
            bucket.rx_bytes.fetch_add(rx, Relaxed);
        }
    }

    pub fn enter_active(plane: &Arc<Plane>, protocol: &str) -> ProtocolActiveGuard {
        let slot = protocol_slot(protocol);
        plane.protocols.buckets[slot].active.fetch_add(1, Relaxed);
        ProtocolActiveGuard {
            plane: plane.clone(),
            slot,
        }
    }

    pub fn snapshot(&self) -> Vec<ProtocolSnapshot> {
        PROTOCOL_NAMES
            .iter()
            .enumerate()
            .filter_map(|(i, &name)| {
                let b = &self.buckets[i];
                let connections = b.connections.load(Relaxed);
                let active = b.active.load(Relaxed);
                let errors = b.errors.load(Relaxed);
                let tx_bytes = b.tx_bytes.load(Relaxed);
                let rx_bytes = b.rx_bytes.load(Relaxed);
                let samples = b.connect_samples.load(Relaxed);
                if connections == 0 && active == 0 && errors == 0 && tx_bytes == 0 && rx_bytes == 0
                {
                    return None;
                }
                let avg_connect_ms = if samples > 0 {
                    let ms =
                        (b.connect_latency_us_sum.load(Relaxed) as f64) / (samples as f64) / 1000.0;
                    Some((ms * 10.0).round() / 10.0)
                } else {
                    None
                };
                Some(ProtocolSnapshot {
                    protocol: name,
                    connections,
                    active,
                    errors,
                    tx_bytes,
                    rx_bytes,
                    avg_connect_ms,
                })
            })
            .collect()
    }
}

pub(crate) struct ProtocolActiveGuard {
    plane: Arc<Plane>,
    slot: usize,
}

impl Drop for ProtocolActiveGuard {
    fn drop(&mut self) {
        let active = &self.plane.protocols.buckets[self.slot].active;
        let _ = active.fetch_update(Relaxed, Relaxed, |v| Some(v.saturating_sub(1)));
    }
}

pub(crate) struct ActiveFlowGuard {
    plane: Arc<Plane>,
    udp: bool,
}

impl ActiveFlowGuard {
    pub fn tcp(plane: &Arc<Plane>) -> Self {
        plane.active_tcp_flows.fetch_add(1, Relaxed);
        Self {
            plane: plane.clone(),
            udp: false,
        }
    }

    pub fn udp(plane: &Arc<Plane>) -> Self {
        plane.active_udp_flows.fetch_add(1, Relaxed);
        Self {
            plane: plane.clone(),
            udp: true,
        }
    }
}

impl Drop for ActiveFlowGuard {
    fn drop(&mut self) {
        let counter = if self.udp {
            &self.plane.active_udp_flows
        } else {
            &self.plane.active_tcp_flows
        };
        let _ = counter.fetch_update(Relaxed, Relaxed, |v| Some(v.saturating_sub(1)));
    }
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct MetricsSample {
    pub timestamp: u64,
    pub tun_rx_bps: u64,
    pub tun_tx_bps: u64,
    pub tun_rx_pps: u64,
    pub tun_tx_pps: u64,
    pub drops_per_sec: u64,
    pub errors_per_sec: u64,
    pub active_flows: u64,
    pub tun_slow_writes_delta: u64,
    pub avg_node_rtt_ms: Option<f64>,
    pub avg_health_score: Option<u8>,
}

#[derive(Default)]
struct SeriesBaseline {
    at: Option<Instant>,
    tun_rx_bytes: u64,
    tun_tx_bytes: u64,
    tun_rx_packets: u64,
    tun_tx_packets: u64,
    drops: u64,
    errors: u64,
    tun_slow_writes: u64,
}

#[derive(Default)]
struct SeriesInner {
    baseline: SeriesBaseline,
    samples: VecDeque<MetricsSample>,
}

#[derive(Default)]
pub(crate) struct TimeSeries {
    inner: Mutex<SeriesInner>,
}

impl TimeSeries {
    pub fn sample(
        &self,
        plane: &Plane,
        summary: Option<&RoutingSummary>,
        now: Instant,
        force: bool,
    ) {
        let mut inner = self.inner.lock().unwrap();
        let rx_bytes = plane.tun_rx_bytes.load(Relaxed);
        let tx_bytes = plane.tun_tx_bytes.load(Relaxed);
        let rx_packets = plane.tun_rx_packets.load(Relaxed);
        let tx_packets = plane.tun_packets.load(Relaxed);
        let drops = plane.total_drops();
        let errors = plane.relay_errors.load(Relaxed);
        let slow = plane.tun_slow_writes.load(Relaxed);
        let active_flows =
            plane.active_tcp_flows.load(Relaxed) + plane.active_udp_flows.load(Relaxed);

        let elapsed_secs = match inner.baseline.at {
            None => {
                inner.baseline = SeriesBaseline {
                    at: Some(now),
                    tun_rx_bytes: rx_bytes,
                    tun_tx_bytes: tx_bytes,
                    tun_rx_packets: rx_packets,
                    tun_tx_packets: tx_packets,
                    drops,
                    errors,
                    tun_slow_writes: slow,
                };
                if force {
                    inner.samples.push_back(MetricsSample {
                        timestamp: now_epoch_secs(),
                        tun_rx_bps: 0,
                        tun_tx_bps: 0,
                        tun_rx_pps: 0,
                        tun_tx_pps: 0,
                        drops_per_sec: 0,
                        errors_per_sec: 0,
                        active_flows,
                        tun_slow_writes_delta: 0,
                        avg_node_rtt_ms: summary.and_then(|s| s.avg_rtt_ms),
                        avg_health_score: summary.and_then(|s| s.avg_health_score),
                    });
                }
                return;
            }
            Some(prev) => {
                let elapsed = now.saturating_duration_since(prev);
                if !force && elapsed < Duration::from_millis(900) {
                    return;
                }
                elapsed.as_secs_f64().max(0.001)
            }
        };

        let rate = |curr: u64, prev: u64| -> u64 {
            let delta = curr.saturating_sub(prev) as f64;
            (delta / elapsed_secs).round() as u64
        };
        let point = MetricsSample {
            timestamp: now_epoch_secs(),
            tun_rx_bps: rate(rx_bytes, inner.baseline.tun_rx_bytes),
            tun_tx_bps: rate(tx_bytes, inner.baseline.tun_tx_bytes),
            tun_rx_pps: rate(rx_packets, inner.baseline.tun_rx_packets),
            tun_tx_pps: rate(tx_packets, inner.baseline.tun_tx_packets),
            drops_per_sec: rate(drops, inner.baseline.drops),
            errors_per_sec: rate(errors, inner.baseline.errors),
            active_flows,
            tun_slow_writes_delta: slow.saturating_sub(inner.baseline.tun_slow_writes),
            avg_node_rtt_ms: summary.and_then(|s| s.avg_rtt_ms),
            avg_health_score: summary.and_then(|s| s.avg_health_score),
        };
        inner.baseline = SeriesBaseline {
            at: Some(now),
            tun_rx_bytes: rx_bytes,
            tun_tx_bytes: tx_bytes,
            tun_rx_packets: rx_packets,
            tun_tx_packets: tx_packets,
            drops,
            errors,
            tun_slow_writes: slow,
        };
        if inner.samples.len() >= MAX_SERIES_SAMPLES {
            inner.samples.pop_front();
        }
        inner.samples.push_back(point);
    }

    pub fn snapshot(&self) -> Vec<MetricsSample> {
        self.inner.lock().unwrap().samples.iter().cloned().collect()
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub(crate) struct BottleneckAlert {
    pub code: &'static str,
    pub severity: &'static str,
    pub count: u64,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct OverloadSnapshot {
    pub level: &'static str,
    pub backpressure_drops: u64,
    pub flow_limit_hits: u64,
    pub relay_error_rate: f64,
    pub tun_slow_write_ratio: f64,
    pub tun_avg_write_us: u64,
    pub bottlenecks: Vec<BottleneckAlert>,
}

pub(crate) fn diagnose_overload(
    plane: &Plane,
    routing: Option<&RoutingSummary>,
) -> OverloadSnapshot {
    let tcp_full = plane.tcp_full.load(Relaxed);
    let udp_full = plane.udp_full.load(Relaxed);
    let private_full = plane.private_full.load(Relaxed);
    let backpressure_drops = tcp_full + udp_full + private_full;
    let flow_limit_hits = plane.flow_limit.load(Relaxed);
    let relay_errors = plane.relay_errors.load(Relaxed);
    let admitted = plane.tcp_admitted.load(Relaxed) + plane.udp_admitted.load(Relaxed);
    let tun_packets = plane.tun_packets.load(Relaxed);
    let tun_slow_writes = plane.tun_slow_writes.load(Relaxed);
    let tun_write_us_total = plane.tun_write_us_total.load(Relaxed);

    let round4 = |v: f64| (v * 10000.0).round() / 10000.0;
    let relay_error_rate = if admitted > 0 {
        round4(((relay_errors as f64) / (admitted as f64)).clamp(0.0, 1.0))
    } else {
        0.0
    };
    let tun_slow_write_ratio = if tun_packets > 0 {
        round4(((tun_slow_writes as f64) / (tun_packets as f64)).clamp(0.0, 1.0))
    } else {
        0.0
    };
    let tun_avg_write_us = tun_write_us_total.checked_div(tun_packets).unwrap_or(0);

    let mut bottlenecks = Vec::new();
    let mut critical = false;
    let mut elevated = false;

    if backpressure_drops > 0 {
        let sev = if backpressure_drops >= 100 {
            critical = true;
            "critical"
        } else {
            elevated = true;
            "warning"
        };
        bottlenecks.push(BottleneckAlert {
            code: "tun_backpressure",
            severity: sev,
            count: backpressure_drops,
        });
    }
    if flow_limit_hits > 0 {
        let sev = if flow_limit_hits >= 16 {
            critical = true;
            "critical"
        } else {
            elevated = true;
            "warning"
        };
        bottlenecks.push(BottleneckAlert {
            code: "flow_capacity",
            severity: sev,
            count: flow_limit_hits,
        });
    }
    if tun_slow_writes > 0 && tun_slow_write_ratio >= 0.05 {
        let sev = if tun_slow_write_ratio >= 0.2 {
            critical = true;
            "critical"
        } else {
            elevated = true;
            "warning"
        };
        bottlenecks.push(BottleneckAlert {
            code: "tun_slow_write",
            severity: sev,
            count: tun_slow_writes,
        });
    }
    if relay_errors >= 5 && relay_error_rate >= 0.1 {
        let sev = if relay_error_rate >= 0.3 {
            critical = true;
            "critical"
        } else {
            elevated = true;
            "warning"
        };
        bottlenecks.push(BottleneckAlert {
            code: "high_relay_error",
            severity: sev,
            count: relay_errors,
        });
    }
    if let Some(r) = routing {
        if r.circuit_open_nodes > 0 {
            let all_open =
                r.total_nodes > 0 && r.circuit_open_nodes + r.disabled_nodes >= r.total_nodes;
            let sev = if all_open {
                critical = true;
                "critical"
            } else {
                elevated = true;
                "warning"
            };
            bottlenecks.push(BottleneckAlert {
                code: "node_circuit_open",
                severity: sev,
                count: r.circuit_open_nodes as u64,
            });
        }
        let degraded = r.degraded_nodes + r.poor_nodes;
        if degraded > 0 {
            elevated = true;
            bottlenecks.push(BottleneckAlert {
                code: "node_degraded",
                severity: "warning",
                count: degraded as u64,
            });
        }
    }

    let level = if critical {
        "overloaded"
    } else if elevated {
        "elevated"
    } else {
        "normal"
    };

    OverloadSnapshot {
        level,
        backpressure_drops,
        flow_limit_hits,
        relay_error_rate,
        tun_slow_write_ratio,
        tun_avg_write_us,
        bottlenecks,
    }
}

pub(crate) fn sample_plane(plane: &Plane, graph: Option<&Graph>) {
    let summary = graph.map(Graph::routing_summary);
    plane
        .series
        .sample(plane, summary.as_ref(), Instant::now(), false);
}

pub(crate) fn build_diagnostics(status: &Status, plan: Option<&Plan>) -> Value {
    let plane = status.plane();
    let summary = plan.map(|p| p.paths.routing_summary());
    plane
        .series
        .sample(plane, summary.as_ref(), Instant::now(), false);
    let overload = diagnose_overload(plane, summary.as_ref());
    let series = plane.series.snapshot();
    let latest = series.last();
    let active_tcp = plane.active_tcp_flows.load(Relaxed);
    let active_udp = plane.active_udp_flows.load(Relaxed);

    json!({
        "timestamp": now_epoch_secs(),
        "state": status.state,
        "reconnects": status.reconnects,
        "tun": {
            "rx_packets": plane.tun_rx_packets.load(Relaxed),
            "rx_bytes": plane.tun_rx_bytes.load(Relaxed),
            "tx_packets": plane.tun_packets.load(Relaxed),
            "tx_bytes": plane.tun_tx_bytes.load(Relaxed),
            "rx_bps": latest.map_or(0, |s| s.tun_rx_bps),
            "tx_bps": latest.map_or(0, |s| s.tun_tx_bps),
            "rx_pps": latest.map_or(0, |s| s.tun_rx_pps),
            "tx_pps": latest.map_or(0, |s| s.tun_tx_pps),
            "slow_writes": plane.tun_slow_writes.load(Relaxed),
            "avg_write_us": overload.tun_avg_write_us,
            "max_write_us": plane.tun_max_write_us.load(Relaxed),
            "tcp_drops": plane.tcp_full.load(Relaxed),
            "udp_drops": plane.udp_full.load(Relaxed),
            "private_drops": plane.private_full.load(Relaxed),
        },
        "connections": {
            "active_tcp": active_tcp,
            "active_udp": active_udp,
            "active_total": active_tcp + active_udp,
            "tcp_admitted": plane.tcp_admitted.load(Relaxed),
            "udp_admitted": plane.udp_admitted.load(Relaxed),
            "flow_limit_hits": plane.flow_limit.load(Relaxed),
            "relay_errors": plane.relay_errors.load(Relaxed),
            "max_tcp_flows": 1024,
            "max_udp_flows": 1024,
        },
        "overload": overload,
        "protocols": plane.protocols.snapshot(),
        "routing": match plan {
            Some(p) => json!({
                "summary": summary,
                "outbounds": p.paths.report(),
                "decisions": p.paths.decisions_report(),
            }),
            None => json!({
                "summary": null,
                "outbounds": [],
                "decisions": [],
            }),
        },
        "time_series": series,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_metrics_tracks_slots_active_guards_and_latency() {
        let plane = Arc::new(Plane::default());
        assert!(plane.protocols.snapshot().is_empty());
        for (proto, expected) in [
            ("hy2", "hysteria2"),
            ("TUIC", "tuic"),
            ("trojan", "trojan"),
            ("ss", "shadowsocks"),
            ("wg", "wireguard"),
            ("Direct", "direct"),
            ("DNS", "dns"),
            ("Rejected", "rejected"),
            ("custom", "other"),
        ] {
            plane.protocols.record_connection(proto);
            plane
                .protocols
                .record_connect_latency(proto, Duration::from_millis(25));
            plane.protocols.record_bytes(proto, 128, 256);
            plane.protocols.record_error(proto);
            let guard = ProtocolMetrics::enter_active(&plane, proto);
            let snap = plane.protocols.snapshot();
            let row = snap.iter().find(|r| r.protocol == expected).unwrap();
            assert_eq!(row.connections, 1);
            assert_eq!(row.active, 1);
            assert_eq!(row.errors, 1);
            assert_eq!(row.tx_bytes, 128);
            assert_eq!(row.rx_bytes, 256);
            assert_eq!(row.avg_connect_ms, Some(25.0));
            drop(guard);
            let snap_after = plane.protocols.snapshot();
            let row_after = snap_after.iter().find(|r| r.protocol == expected).unwrap();
            assert_eq!(row_after.active, 0);
        }
    }

    #[test]
    fn time_series_computes_rates_and_caps_window() {
        let plane = Arc::new(Plane::default());
        let start = Instant::now();
        plane.series.sample(&plane, None, start, true);
        assert_eq!(plane.series.snapshot().len(), 1);

        let tcp_guard = ActiveFlowGuard::tcp(&plane);
        let udp_guard = ActiveFlowGuard::udp(&plane);
        plane.read_tun(1000);
        plane.written_bytes(2000, Duration::from_micros(1500));
        plane.tcp_full.fetch_add(2, Relaxed);
        plane.relay_errors.fetch_add(1, Relaxed);

        // Within 900ms without force, sampling is skipped.
        plane
            .series
            .sample(&plane, None, start + Duration::from_millis(200), false);
        assert_eq!(plane.series.snapshot().len(), 1);

        let summary = RoutingSummary {
            total_nodes: 2,
            healthy_nodes: 2,
            avg_health_score: Some(92),
            avg_rtt_ms: Some(34.5),
            ..Default::default()
        };
        plane.series.sample(
            &plane,
            Some(&summary),
            start + Duration::from_secs(1),
            false,
        );
        let points = plane.series.snapshot();
        assert_eq!(points.len(), 2);
        let latest = points.last().unwrap();
        assert_eq!(latest.tun_rx_bps, 1000);
        assert_eq!(latest.tun_tx_bps, 2000);
        assert_eq!(latest.tun_rx_pps, 1);
        assert_eq!(latest.tun_tx_pps, 1);
        assert_eq!(latest.drops_per_sec, 2);
        assert_eq!(latest.errors_per_sec, 1);
        assert_eq!(latest.active_flows, 2);
        assert_eq!(latest.tun_slow_writes_delta, 1);
        assert_eq!(latest.avg_node_rtt_ms, Some(34.5));
        assert_eq!(latest.avg_health_score, Some(92));

        drop(tcp_guard);
        drop(udp_guard);
        assert_eq!(plane.active_tcp_flows.load(Relaxed), 0);
        assert_eq!(plane.active_udp_flows.load(Relaxed), 0);

        for step in 2..=(MAX_SERIES_SAMPLES as u64 + 10) {
            plane
                .series
                .sample(&plane, None, start + Duration::from_secs(step), false);
        }
        assert_eq!(plane.series.snapshot().len(), MAX_SERIES_SAMPLES);
    }

    #[test]
    fn overload_diagnosis_classifies_normal_elevated_and_overloaded() {
        let plane = Plane::default();
        let normal = diagnose_overload(&plane, None);
        assert_eq!(normal.level, "normal");
        assert!(normal.bottlenecks.is_empty());

        plane.tcp_full.store(10, Relaxed);
        plane.flow_limit.store(2, Relaxed);
        plane.written_bytes(1200, Duration::from_micros(2000));
        let routing_warn = RoutingSummary {
            total_nodes: 2,
            healthy_nodes: 1,
            degraded_nodes: 1,
            circuit_open_nodes: 0,
            ..Default::default()
        };
        let elevated = diagnose_overload(&plane, Some(&routing_warn));
        assert_eq!(elevated.level, "overloaded"); // 100% slow writes triggers critical
        assert!(elevated
            .bottlenecks
            .iter()
            .any(|b| b.code == "tun_backpressure" && b.severity == "warning"));
        assert!(elevated
            .bottlenecks
            .iter()
            .any(|b| b.code == "flow_capacity" && b.severity == "warning"));
        assert!(elevated
            .bottlenecks
            .iter()
            .any(|b| b.code == "tun_slow_write" && b.severity == "critical"));
        assert!(elevated
            .bottlenecks
            .iter()
            .any(|b| b.code == "node_degraded"));

        let plane_elev = Plane::default();
        plane_elev.tcp_admitted.store(40, Relaxed);
        plane_elev.relay_errors.store(6, Relaxed); // 15% -> warning
        for _ in 0..9 {
            plane_elev.written_bytes(100, Duration::from_micros(200));
        }
        plane_elev.written_bytes(100, Duration::from_micros(1500)); // 10% slow -> warning
        let partial_open = RoutingSummary {
            total_nodes: 2,
            healthy_nodes: 1,
            circuit_open_nodes: 1,
            ..Default::default()
        };
        let elev_only = diagnose_overload(&plane_elev, Some(&partial_open));
        assert_eq!(elev_only.level, "elevated");
        assert!(elev_only
            .bottlenecks
            .iter()
            .any(|b| b.code == "tun_slow_write" && b.severity == "warning"));
        assert!(elev_only
            .bottlenecks
            .iter()
            .any(|b| b.code == "high_relay_error" && b.severity == "warning"));
        assert!(elev_only
            .bottlenecks
            .iter()
            .any(|b| b.code == "node_circuit_open" && b.severity == "warning"));

        let plane2 = Plane::default();
        plane2.tcp_admitted.store(10, Relaxed);
        plane2.relay_errors.store(5, Relaxed);
        plane2.tcp_full.store(120, Relaxed);
        plane2.flow_limit.store(20, Relaxed);
        let all_open = RoutingSummary {
            total_nodes: 2,
            circuit_open_nodes: 2,
            ..Default::default()
        };
        let crit = diagnose_overload(&plane2, Some(&all_open));
        assert_eq!(crit.level, "overloaded");
        assert!(crit
            .bottlenecks
            .iter()
            .any(|b| b.code == "high_relay_error" && b.severity == "critical"));
        assert!(crit
            .bottlenecks
            .iter()
            .any(|b| b.code == "node_circuit_open" && b.severity == "critical"));
    }

    #[test]
    fn build_diagnostics_covers_with_and_without_plan() {
        let profile = crate::tests::test_profile();
        let status = Status::new(&profile, "utun9");
        sample_plane(status.plane(), Some(&profile.plan.paths));
        let with_plan = build_diagnostics(&status, Some(&profile.plan));
        assert_eq!(with_plan["state"], "connecting");
        assert!(with_plan["routing"]["outbounds"].is_array());
        assert!(with_plan["routing"]["decisions"].is_array());
        assert!(with_plan["routing"]["summary"].is_object());

        let without_plan = build_diagnostics(&status, None);
        assert!(without_plan["routing"]["summary"].is_null());
        assert_eq!(without_plan["routing"]["outbounds"], json!([]));
    }
}
