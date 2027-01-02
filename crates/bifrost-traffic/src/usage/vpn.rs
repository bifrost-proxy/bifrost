//! A relay owns a single in-memory row. Never feed the row through record_traffic:
//! the forwarding meter already counts its flow and bytes in aggregate usage.
use super::{Identity, Meter};
use crate::{
    metrics::{SharedMetricsCollector, TrafficType},
    traffic::VpnFlowInfo,
    SocketStatus, TrafficDbStore, TrafficRecord,
};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Weak,
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
pub enum Transport {
    Tcp(u16),
    Udp(u16),
    /// Local adapter flows bypass HTTP capture. They only have metadata.
    Client {
        network: &'static str,
        port: u16,
        elapsed: Duration,
    },
}

pub(super) struct ProtocolMeter {
    collector: SharedMetricsCollector,
    traffic_type: TrafficType,
}

impl ProtocolMeter {
    pub(super) fn add(&self, up: u64, down: u64) {
        if up != 0 {
            self.collector.add_bytes_sent_by_type(self.traffic_type, up);
        }
        if down != 0 {
            self.collector
                .add_bytes_received_by_type(self.traffic_type, down);
        }
    }
}

impl Drop for ProtocolMeter {
    fn drop(&mut self) {
        self.collector
            .decrement_connections_by_type(self.traffic_type);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn vpn_flow(
    usage: &super::Usage,
    metrics_collector: &SharedMetricsCollector,
    traffic_db_store: Option<&Arc<TrafficDbStore>>,
    super_performance_mode: bool,
    identity: Identity<'_>,
    ingress: &str,
    listener_port: u16,
    client_port: u16,
    tunnel_source: Option<std::net::SocketAddr>,
    transport: Transport,
) -> Meter {
    let mut meter = usage.flow(identity);
    let client = matches!(transport, Transport::Client { .. });
    if let Some(traffic_type) =
        TrafficType::from_vpn_protocol(ingress).or_else(|| client.then_some(TrafficType::Tunnel))
    {
        metrics_collector.increment_requests_by_type(traffic_type);
        metrics_collector.increment_connections_by_type(traffic_type);
        meter.protocol = Some(Arc::new(ProtocolMeter {
            collector: Arc::clone(metrics_collector),
            traffic_type,
        }));
    }
    let Some(store) = traffic_db_store.filter(|_| client || super_performance_mode) else {
        return meter;
    };
    let (network, target_port) = match transport {
        Transport::Tcp(port) => ("tcp", port),
        Transport::Udp(port) => ("udp", port),
        Transport::Client { network, port, .. } => (network, port),
    };
    let host = identity.host.trim_end_matches('.').to_ascii_lowercase();
    let authority = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.clone()
    };
    let id = format!("vpn-{}", uuid::Uuid::new_v4().simple());
    let mut r = TrafficRecord::new(
        id.clone(),
        ingress.to_ascii_uppercase(),
        format!("{network}://{authority}:{target_port}"),
    );
    let mut start = Instant::now();
    if let Transport::Client { elapsed, .. } = transport {
        r.client_app = Some(format!("Bifrost VPN · {ingress}"));
        r.timestamp = r.timestamp.saturating_sub(elapsed.as_millis() as u64);
        start = start.checked_sub(elapsed).unwrap_or(start);
    }
    r.protocol = network.to_ascii_uppercase();
    r.host = host;
    r.path = format!(":{target_port}");
    r.is_tunnel = true;
    r.client_ip = identity.client_ip.into();
    r.listener_port = listener_port;
    r.account_name = identity
        .account
        .map(|a| a.split_once('/').map_or(a, |(_, name)| name).to_owned());
    r.vpn = Some(VpnFlowInfo {
        device_name: identity.device.map(str::to_owned),
        client_port,
        tunnel_source,
        target_port,
    });
    r.socket_status = Some(SocketStatus::default());
    store.record_metadata(r);
    meter.live = Some(Arc::new(Live {
        store: Arc::downgrade(store),
        id,
        start,
        up: AtomicU64::new(0),
        down: AtomicU64::new(0),
        pending: AtomicBool::new(false),
    }));
    meter
}

pub(super) struct Live {
    store: Weak<TrafficDbStore>,
    id: String,
    start: Instant,
    up: AtomicU64,
    down: AtomicU64,
    pending: AtomicBool,
}

impl Live {
    pub(super) fn add(self: &Arc<Self>, up: u64, down: u64) {
        if up != 0 {
            self.up.fetch_add(up, Ordering::Relaxed);
        }
        if down != 0 {
            self.down.fetch_add(down, Ordering::Relaxed);
        }
        // Schedule at most one trailing snapshot per busy interval. A weak
        // reference lets disconnect/cancellation flush immediately on drop.
        if !self.pending.swap(true, Ordering::AcqRel) {
            let live = Arc::downgrade(self);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(250)).await;
                if let Some(live) = live.upgrade() {
                    live.pending.swap(false, Ordering::AcqRel);
                    live.flush(true);
                }
            });
        }
    }

    fn flush(&self, open: bool) {
        if let Some(store) = self.store.upgrade() {
            // Only mutate the original slot. Never resurrect cleared rows or
            // fall through to the ordinary writer following a mode switch.
            let retained = store.update_metadata(&self.id, |r| {
                let up = self.up.load(Ordering::Relaxed);
                let down = self.down.load(Ordering::Relaxed);
                r.upload_bytes = up as usize;
                r.download_bytes = down as usize;
                r.request_size = r.upload_bytes;
                r.response_size = r.download_bytes;
                r.duration_ms = self.start.elapsed().as_millis() as u64;
                r.socket_status = Some(SocketStatus {
                    is_open: open,
                    send_bytes: up,
                    receive_bytes: down,
                    ..Default::default()
                });
            });
            if !retained {
                self.pending.store(true, Ordering::Release);
            }
        }
    }
}
impl Drop for Live {
    fn drop(&mut self) {
        self.flush(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MetricsCollector, QueryParams, TrafficSummaryCompact};

    struct TestState {
        usage: Arc<crate::usage::Usage>,
        metrics_collector: SharedMetricsCollector,
        traffic_db_store: Option<Arc<TrafficDbStore>>,
        super_performance_mode: AtomicBool,
    }

    impl TestState {
        fn set_super_performance_mode(&self, enabled: bool) {
            self.super_performance_mode.store(enabled, Ordering::SeqCst);
        }

        fn vpn_flow(
            &self,
            identity: Identity<'_>,
            ingress: &str,
            listener_port: u16,
            client_port: u16,
            tunnel_source: Option<std::net::SocketAddr>,
            transport: Transport,
        ) -> Meter {
            vpn_flow(
                &self.usage,
                &self.metrics_collector,
                self.traffic_db_store.as_ref(),
                self.super_performance_mode.load(Ordering::Relaxed),
                identity,
                ingress,
                listener_port,
                client_port,
                tunnel_source,
                transport,
            )
        }

        fn reconcile_socket_summary(&self, _row: &mut TrafficSummaryCompact) {}
        fn reconcile_traffic_record(&self, _detail: &mut TrafficRecord) {}
    }

    fn fixture() -> (tempfile::TempDir, TestState, Arc<TrafficDbStore>) {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(TrafficDbStore::new(dir.path().to_path_buf(), 64, 0, None).unwrap());
        let usage = Arc::new(crate::usage::Usage::default());
        let metrics_collector = Arc::new(MetricsCollector::default().with_usage(usage.clone()));
        let state = TestState {
            usage,
            metrics_collector,
            traffic_db_store: Some(store.clone()),
            super_performance_mode: AtomicBool::new(true),
        };
        (dir, state, store)
    }

    fn identity() -> Identity<'static> {
        Identity {
            account: Some("trojan/a/b"),
            device: Some("Home Phone"),
            host: "EXAMPLE.test.",
            client_ip: "127.0.0.1",
        }
    }

    #[tokio::test]
    async fn client_and_gateway_share_upload_direction_and_metadata() {
        for performance in [false, true] {
            let (_dir, state, store) = fixture();
            state.set_super_performance_mode(performance);
            for transport in [
                Transport::Client {
                    network: "tcp",
                    port: 443,
                    elapsed: Duration::from_secs(1),
                },
                Transport::Tcp(443),
            ] {
                let meter = state.vpn_flow(identity(), "hysteria2", 0, 1234, None, transport);
                meter.add(1024, 4096);
            }
            let rows = store.query(&Default::default()).records;
            assert_eq!(rows.len(), if performance { 2 } else { 1 });
            for row in rows {
                assert_eq!((row.up, row.down), (1024, 4096));
                assert!(!row.ss.unwrap().is_open);
            }
            let m = state.metrics_collector.get_current();
            assert_eq!((m.bytes_sent, m.bytes_received), (2048, 8192));
        }
    }

    #[tokio::test]
    async fn vpn_flows_coalesce_progress_flush_on_close_and_never_double_count() {
        let (_dir, state, store) = fixture();
        let flow = state.vpn_flow(identity(), "trojan", 1234, 5678, None, Transport::Tcp(443));
        let other = state.vpn_flow(
            Identity {
                device: None,
                host: "::1",
                ..identity()
            },
            "trojan",
            1234,
            5679,
            None,
            Transport::Udp(53),
        );
        for _ in 0..64 {
            flow.add(2, 0);
        }
        flow.add(0, 16);
        other.add(1, 2);
        let mut q = QueryParams {
            device_name: Some("phone".into()),
            upload_bytes_min: Some(128),
            download_bytes_max: Some(16),
            ..Default::default()
        };
        let mut row = tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                if let Some(row) = store.query(&q).records.pop() {
                    break row;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .unwrap();
        state.reconcile_socket_summary(&mut row);
        assert_eq!((row.up, row.down, row.lp), (128, 16, 1234));
        assert_eq!(
            (row.proto.as_str(), row.m.as_str(), row.h.as_str()),
            ("TCP", "TROJAN", "example.test")
        );
        assert_eq!(row.acct.as_deref(), Some("a/b"));
        assert!(row.ss.unwrap().is_open && row.et.is_none());
        let mut detail = store.get_by_id(&row.id).unwrap();
        state.reconcile_traffic_record(&mut detail);
        assert!(detail.socket_status.unwrap().is_open);
        assert_eq!(detail.url, "tcp://example.test:443");
        let info = detail.vpn.unwrap();
        assert_eq!((info.client_port, info.target_port), (5678, 443));
        q.device_name_match = crate::traffic_db::TextMatchMode::Equals;
        assert!(store.query(&q).records.is_empty());
        q.device_name = Some("Home Phone".into());
        q.download_bytes_min = Some(16);
        q.upload_bytes_max = Some(128);
        assert_eq!(store.query_with_exact_total(&q).total, 1);
        state.set_super_performance_mode(false);
        flow.add(3, 4);
        drop(flow);
        drop(other);
        assert!(store.query(&q).records.is_empty());
        let closed = store.get_by_ids(&[&row.id]).pop().unwrap();
        assert_eq!((closed.seq, closed.up, closed.down), (row.seq, 131, 20));
        assert!(!closed.ss.unwrap().is_open);
        let unknown = store
            .query(&QueryParams {
                device_name_empty: Some(true),
                ..Default::default()
            })
            .records;
        assert_eq!(unknown.len(), 1);
        assert_eq!(
            store.get_by_id(&unknown[0].id).unwrap().url,
            "udp://[::1]:53"
        );
        let normal = state.vpn_flow(identity(), "trojan", 1234, 9000, None, Transport::Tcp(443));
        normal.add(1, 2);
        assert_eq!(store.count(), 2);
        let totals = state.usage.snapshot().total;
        assert_eq!(
            (
                totals.flows,
                totals.requests,
                totals.upload_bytes,
                totals.download_bytes
            ),
            (3, 0, 133, 24)
        );
    }

    #[tokio::test]
    async fn vpn_flows_do_not_restore_removed_rows_or_persist_at_mode_switch() {
        let (_dir, state, store) = fixture();
        let flow = state.vpn_flow(identity(), "trojan", 1234, 5678, None, Transport::Udp(443));
        let key = store.query(&Default::default()).records.pop().unwrap().id;
        flow.add(2, 3);
        store.delete_by_ids(std::slice::from_ref(&key)).unwrap();
        state.set_super_performance_mode(false);
        tokio::time::sleep(Duration::from_millis(300)).await;
        flow.add(1, 1);
        drop(flow);
        assert!(store.get_by_id(&key).is_none());
        assert_eq!(store.count(), 0);
        assert_eq!(state.usage.snapshot().total.upload_bytes, 3);
    }
}
