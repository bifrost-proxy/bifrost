//! Bounded connection metadata only. The manager owns the journal, so one
//! user's tunnel never shares a process-global stream with another manager.
use super::*;
use serde::Deserialize;
use std::{
    net::SocketAddr,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        Arc, Mutex,
    },
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// A profile owns these counters. Reading status does not drain the traffic journal.
#[derive(Default, Serialize)]
pub(crate) struct Plane {
    pub tcp_admitted: AtomicU64,
    pub udp_admitted: AtomicU64,
    pub active_tcp_flows: AtomicU64,
    pub active_udp_flows: AtomicU64,
    pub flow_limit: AtomicU64,
    pub relay_errors: AtomicU64,
    pub tcp_full: AtomicU64,
    pub udp_full: AtomicU64,
    pub private_full: AtomicU64,
    pub tun_rx_packets: AtomicU64,
    pub tun_rx_bytes: AtomicU64,
    pub tun_packets: AtomicU64,
    pub tun_tx_bytes: AtomicU64,
    pub tun_write_us_total: AtomicU64,
    pub tun_slow_writes: AtomicU64,
    pub tun_max_write_us: AtomicU64,
    #[serde(skip)]
    pub protocols: crate::metrics::ProtocolMetrics,
    #[serde(skip)]
    pub series: crate::metrics::TimeSeries,
}
impl Plane {
    pub fn read_tun_batch(&self, packets: u64, bytes: u64) {
        if packets == 0 {
            return;
        }
        self.tun_rx_packets.fetch_add(packets, Relaxed);
        if bytes != 0 {
            self.tun_rx_bytes.fetch_add(bytes, Relaxed);
        }
    }
    #[cfg(test)]
    pub fn read_tun(&self, bytes: usize) {
        self.read_tun_batch(1, bytes as u64);
    }
    #[cfg(test)]
    pub fn written(&self, elapsed: Duration) {
        self.written_batch(1, 0, elapsed);
    }
    #[cfg(test)]
    pub fn written_bytes(&self, bytes: usize, elapsed: Duration) {
        self.written_batch(1, bytes as u64, elapsed);
    }
    pub fn written_batch(&self, packets: u64, bytes: u64, elapsed: Duration) {
        if packets == 0 {
            return;
        }
        self.tun_packets.fetch_add(packets, Relaxed);
        if bytes != 0 {
            self.tun_tx_bytes.fetch_add(bytes, Relaxed);
        }
        let us = elapsed.as_micros() as u64;
        self.tun_write_us_total.fetch_add(us, Relaxed);
        if us >= 1000 {
            self.tun_slow_writes.fetch_add(1, Relaxed);
        }
        if us > self.tun_max_write_us.load(Relaxed) {
            self.tun_max_write_us.fetch_max(us, Relaxed);
        }
    }
    pub fn total_drops(&self) -> u64 {
        self.tcp_full.load(Relaxed)
            + self.udp_full.load(Relaxed)
            + self.private_full.load(Relaxed)
            + self.flow_limit.load(Relaxed)
    }
    pub fn enter_tcp(self: &Arc<Self>) -> crate::metrics::ActiveFlowGuard {
        crate::metrics::ActiveFlowGuard::tcp(self)
    }
    pub fn enter_udp(self: &Arc<Self>) -> crate::metrics::ActiveFlowGuard {
        crate::metrics::ActiveFlowGuard::udp(self)
    }
    pub fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        Serialize::serialize(self, s)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Flow {
    pub id: String,
    pub source: SocketAddr,
    pub target: SocketAddr,
    pub host: String,
    pub network: String,
    pub route: String,
    pub up: u64,
    pub down: u64,
    pub elapsed_ms: u64,
    pub open: bool,
}
#[derive(Default)]
struct Totals {
    sent: AtomicU64,
    received: AtomicU64,
}
struct Entry {
    totals: Arc<Totals>,
    flow: Mutex<Flow>,
    labeled: AtomicBool,
    start: Instant,
    up: AtomicU64,
    down: AtomicU64,
}
#[derive(Default, Clone)]
pub(crate) struct Journal(Arc<Mutex<Vec<Arc<Entry>>>>, Arc<Totals>);
tokio::task_local! {pub(crate) static CURRENT: Journal;}
const LIMIT: usize = 1024;

impl Journal {
    pub fn totals(&self) -> (u64, u64) {
        (self.1.sent.load(Relaxed), self.1.received.load(Relaxed))
    }
    pub fn active(&self) -> Vec<Flow> {
        self.view(false)
    }
    pub fn snapshot(&self) -> Vec<Flow> {
        self.view(true)
    }
    fn view(&self, drain: bool) -> Vec<Flow> {
        let mut rows = vec![];
        self.0.lock().unwrap().retain(|entry| {
            let meta = entry.flow.lock().unwrap();
            let mut row = meta.clone();
            row.open = Arc::strong_count(entry) > 1;
            // Wait for DNS/SNI and the actual routing decision before creating
            // an immutable host/protocol bucket in the traffic store.
            if !entry.labeled.load(Relaxed) {
                if row.open {
                    return true;
                }
                row.route = "Unknown".into();
            }
            row.up = entry.up.load(Relaxed);
            row.down = entry.down.load(Relaxed);
            row.elapsed_ms = entry.start.elapsed().as_millis() as u64;
            let open = row.open;
            if open || drain {
                rows.push(row);
            }
            open || !drain
        });
        rows
    }
    pub fn begin(
        &self,
        source: SocketAddr,
        target: SocketAddr,
        network: &str,
        route: &str,
    ) -> Meter {
        let mut all = self.0.lock().unwrap();
        if all.len() >= LIMIT {
            if let Some(i) = all.iter().position(|e| Arc::strong_count(e) == 1) {
                all.swap_remove(i);
            } else {
                return Meter::default();
            }
        }
        let entry = Arc::new(Entry {
            totals: self.1.clone(),
            flow: Mutex::new(Flow {
                id: uuid::Uuid::new_v4().simple().to_string(),
                source,
                target,
                host: String::new(),
                network: network.into(),
                route: route.into(),
                up: 0,
                down: 0,
                elapsed_ms: 0,
                open: true,
            }),
            labeled: AtomicBool::new(route == "WireGuard"),
            start: Instant::now(),
            up: AtomicU64::new(0),
            down: AtomicU64::new(0),
        });
        all.push(entry.clone());
        Meter(Some(entry), Mutex::new(None))
    }
}

#[derive(Default)]
pub(crate) struct Meter(Option<Arc<Entry>>, Mutex<Option<Arc<Plane>>>);
impl Meter {
    pub fn start(src: SocketAddr, dst: SocketAddr, network: &str, route: &str) -> Self {
        CURRENT
            .try_with(|j| j.begin(src, dst, network, route))
            .unwrap_or_default()
    }
    pub fn attach_plane(&self, plane: Arc<Plane>) {
        *self.1.lock().unwrap() = Some(plane);
    }
    pub fn label(&self, host: &str, route: Option<&str>) {
        if let Some(entry) = &self.0 {
            let mut flow = entry.flow.lock().unwrap();
            if !host.is_empty()
                && host.len() <= 253
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
            {
                flow.host = host.trim_end_matches('.').to_ascii_lowercase();
            }
            entry.labeled.store(true, Relaxed);
            if let Some(route) = route {
                flow.route = route.into()
            }
        }
    }
    pub fn count(&self, up: usize, down: usize) {
        if let Some(e) = &self.0 {
            if up != 0 {
                e.up.fetch_add(up as u64, Relaxed);
                e.totals.sent.fetch_add(up as u64, Relaxed);
            }
            if down != 0 {
                e.down.fetch_add(down as u64, Relaxed);
                e.totals.received.fetch_add(down as u64, Relaxed);
            }
            if (up != 0 || down != 0) && self.1.lock().unwrap().is_some() {
                let route = e.flow.lock().unwrap().route.clone();
                if let Some(plane) = self.1.lock().unwrap().as_ref() {
                    plane.protocols.record_bytes(&route, up as u64, down as u64);
                }
            }
        }
    }
    pub fn stream<S>(&self, stream: S) -> Measured<'_, S> {
        Measured(self, stream)
    }
}

pub(crate) struct Measured<'a, S>(&'a Meter, S);
impl<S: AsyncRead + Unpin> AsyncRead for Measured<'_, S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let r = Pin::new(&mut self.1).poll_read(cx, buf);
        self.0.count(0, buf.filled().len() - before);
        r
    }
}
impl<S: AsyncWrite + Unpin> AsyncWrite for Measured<'_, S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let r = Pin::new(&mut self.1).poll_write(cx, buf);
        if let Poll::Ready(Ok(n)) = r {
            self.0.count(n, 0);
        }
        r
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.1).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.1).poll_shutdown(cx)
    }
}

#[derive(Default)]
pub(crate) struct Private(std::collections::HashMap<packets::Flow, (Instant, Meter)>);
impl Private {
    pub fn prune(&mut self, now: Instant) {
        self.0
            .retain(|_, (last, _)| now.duration_since(*last) < Duration::from_secs(60));
    }
    #[cfg(test)]
    pub fn packet(&mut self, ip: Ipv4Addr, key: packets::Flow, up: usize, down: usize) {
        self.packet_at(ip, key, up, down, Instant::now());
    }
    pub fn packet_at(
        &mut self,
        ip: Ipv4Addr,
        key: packets::Flow,
        up: usize,
        down: usize,
        now: Instant,
    ) {
        if self.0.len() >= LIMIT && !self.0.contains_key(&key) {
            return;
        }
        let (last, meter) = self.0.entry(key).or_insert_with(|| {
            let network = match key.protocol {
                6 => "TCP",
                17 => "UDP",
                _ => "ICMP",
            };
            (
                now,
                Meter::start(
                    (ip, key.local).into(),
                    (key.peer, key.remote).into(),
                    network,
                    "WireGuard",
                ),
            )
        });
        *last = now;
        meter.count(up, down);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plane_tracks_slow_writes_without_reset_on_read() {
        let plane = Plane::default();
        plane.read_tun_batch(0, 999);
        plane.written_batch(0, 999, Duration::from_micros(9999));
        for us in [0, 1000, 5500, 999] {
            plane.written(Duration::from_micros(us));
        }
        plane.read_tun(1200);
        plane.read_tun_batch(2, 800);
        plane.written_bytes(600, Duration::from_micros(250));
        plane.written_batch(9, 1400, Duration::from_micros(250));
        plane.tcp_full.fetch_add(1, Relaxed);
        plane.udp_full.fetch_add(2, Relaxed);
        plane.private_full.fetch_add(3, Relaxed);
        plane.flow_limit.fetch_add(4, Relaxed);
        assert_eq!(plane.total_drops(), 10);
        for _ in 0..2 {
            let stats = serde_json::json!(plane);
            assert_eq!(stats["tun_packets"], 14);
            assert_eq!(stats["tun_rx_packets"], 3);
            assert_eq!(stats["tun_rx_bytes"], 2000);
            assert_eq!(stats["tun_tx_bytes"], 2000);
            assert_eq!(stats["tun_slow_writes"], 2);
            assert_eq!(stats["tun_max_write_us"], 5500);
        }
        let log = Journal::default();
        let src = "10.77.0.2:443".parse().unwrap();
        let plane = Arc::new(plane);
        let meter = log.begin(src, src, "TCP", "hysteria2");
        meter.attach_plane(plane.clone());
        meter.count(100, 200);
        let protos = plane.protocols.snapshot();
        assert_eq!(protos.len(), 1);
        assert_eq!(protos[0].protocol, "hysteria2");
        assert_eq!(protos[0].tx_bytes, 100);
        assert_eq!(protos[0].rx_bytes, 200);
    }
    #[tokio::test]
    async fn private_flows_expire_and_finished_connections_are_delivered_once() {
        let log = Journal::default();
        let local = Ipv4Addr::new(10, 77, 0, 2);
        let mut cache = Private::default();
        CURRENT
            .scope(log.clone(), async {
                for protocol in [1, 6, 17] {
                    let key = packets::Flow {
                        peer: DNS,
                        local: 1234,
                        remote: 53,
                        protocol,
                    };
                    cache.packet(local, key, 42, 0);
                    cache.packet(local, key, 0, 56);
                }
            })
            .await;
        let rows = log.snapshot();
        assert_eq!(rows.len(), 3);
        assert!(rows
            .iter()
            .all(|r| r.open && r.up == 42 && r.down == 56 && r.route == "WireGuard"));
        cache.prune(Instant::now() + Duration::from_secs(61));
        let rows = log.snapshot();
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|r| !r.open));
        assert!(log.snapshot().is_empty());
    }
    #[test]
    fn bounded_journal_never_evicts_live_connections_or_accepts_urls() {
        let log = Journal::default();
        let src = "10.77.0.2:443".parse().unwrap();
        let create = || log.begin(src, src, "TCP", "hysteria2");
        let mut active: Vec<_> = (0..LIMIT).map(|_| create()).collect();
        assert!(create().0.is_none());
        assert!(log.snapshot().is_empty());
        for meter in &active {
            meter.label("", None);
        }
        active.pop();
        let last = create();
        last.label("APP.Example.", None);
        last.label("https://not-a-host/path", Some("Rejected"));
        let rows = log.snapshot();
        assert_eq!(rows.len(), LIMIT);
        let row = rows.last().unwrap();
        assert_eq!(row.host, "app.example");
        assert_eq!(row.route, "Rejected");
        assert!(serde_json::to_vec(&rows).unwrap().len() < 1024 * 1024);
    }
}
