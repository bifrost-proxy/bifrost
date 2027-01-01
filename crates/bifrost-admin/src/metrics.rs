use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use sysinfo::{
    CpuRefreshKind, Disks, MemoryRefreshKind, Pid, ProcessRefreshKind, ProcessesToUpdate,
    RefreshKind, System,
};
use tokio::task::JoinHandle;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrafficType {
    Http,
    Https,
    Tunnel,
    Ws,
    Wss,
    H3,
    Socks5,
    #[serde(rename = "https_proxy")]
    HttpsProxy,
    Shadowsocks,
    Trojan,
    Hysteria2,
    Tuic,
    Wireguard,
}

impl TrafficType {
    pub fn from_vpn_protocol(protocol: &str) -> Option<Self> {
        match protocol.trim().to_ascii_lowercase().as_str() {
            "https" | "https_proxy" => Some(Self::HttpsProxy),
            "ss" | "shadowsocks" => Some(Self::Shadowsocks),
            "trojan" => Some(Self::Trojan),
            "hysteria2" => Some(Self::Hysteria2),
            "tuic" => Some(Self::Tuic),
            "wireguard" => Some(Self::Wireguard),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TrafficTypeMetrics {
    pub requests: u64,
    pub bytes_sent: u64,
    pub bytes_received: u64,
    pub active_connections: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetricsSnapshot {
    pub timestamp: u64,
    pub memory_used: u64,
    pub memory_total: u64,
    pub memory_usage_percent: f32,
    pub cpu_usage: f32,
    pub total_requests: u64,
    #[serde(default)]
    pub total_flows: u64,
    pub active_connections: u64,
    pub bytes_sent: u64,
    pub bytes_received: u64,
    pub total_traffic_bytes: u64,
    pub bytes_sent_rate: f32,
    pub bytes_received_rate: f32,
    pub qps: f32,
    pub max_qps: f32,
    pub max_bytes_sent_rate: f32,
    pub max_bytes_received_rate: f32,
    pub client_process_resolution_failures: u64,
    pub client_process_policy_unknown_decisions: u64,
    pub http: TrafficTypeMetrics,
    pub https: TrafficTypeMetrics,
    pub tunnel: TrafficTypeMetrics,
    pub ws: TrafficTypeMetrics,
    pub wss: TrafficTypeMetrics,
    pub h3: TrafficTypeMetrics,
    pub socks5: TrafficTypeMetrics,
    #[serde(default)]
    pub https_proxy: TrafficTypeMetrics,
    #[serde(default)]
    pub shadowsocks: TrafficTypeMetrics,
    #[serde(default)]
    pub trojan: TrafficTypeMetrics,
    #[serde(default)]
    pub hysteria2: TrafficTypeMetrics,
    #[serde(default)]
    pub tuic: TrafficTypeMetrics,
    #[serde(default)]
    pub wireguard: TrafficTypeMetrics,
}

#[derive(Default)]
struct TrafficTypeCounters {
    requests: AtomicU64,
    bytes_sent: AtomicU64,
    bytes_received: AtomicU64,
    active_connections: AtomicU64,
}

impl TrafficTypeCounters {
    fn new() -> Self {
        Self::default()
    }

    fn to_metrics(&self) -> TrafficTypeMetrics {
        TrafficTypeMetrics {
            requests: self.requests.load(Ordering::Relaxed),
            bytes_sent: self.bytes_sent.load(Ordering::Relaxed),
            bytes_received: self.bytes_received.load(Ordering::Relaxed),
            active_connections: self.active_connections.load(Ordering::Relaxed),
        }
    }
}

struct CachedCpuMetrics {
    memory_used: AtomicU64,
    memory_total: AtomicU64,
    smoothed_cpu_usage: RwLock<f32>,
    last_raw_cpu_usage: RwLock<f32>,
    last_refresh_time: AtomicU64,
}

impl Default for CachedCpuMetrics {
    fn default() -> Self {
        Self {
            memory_used: AtomicU64::new(0),
            memory_total: AtomicU64::new(0),
            smoothed_cpu_usage: RwLock::new(0.0),
            last_raw_cpu_usage: RwLock::new(0.0),
            last_refresh_time: AtomicU64::new(0),
        }
    }
}

struct CachedMetricsSnapshot {
    snapshot: RwLock<Option<MetricsSnapshot>>,
    last_refresh_time: AtomicU64,
}

impl Default for CachedMetricsSnapshot {
    fn default() -> Self {
        Self {
            snapshot: RwLock::new(None),
            last_refresh_time: AtomicU64::new(0),
        }
    }
}

const REALTIME_BUCKET_MS: u64 = 50;
const REALTIME_RETENTION_MS: u64 = 10_000;
const REALTIME_WINDOW_MS: u64 = 1_000;
const REALTIME_BUCKET_COUNT: usize = (REALTIME_RETENTION_MS / REALTIME_BUCKET_MS) as usize + 1;
const REALTIME_WINDOW_SHARDS: usize = 16;

#[derive(Clone, Default)]
struct RealtimeBucket {
    start_ms: u64,
    requests: u64,
    bytes_sent: u64,
    bytes_received: u64,
}

struct RealtimeWindow {
    buckets: Vec<RealtimeBucket>,
}

impl RealtimeWindow {
    fn new() -> Self {
        Self {
            buckets: vec![RealtimeBucket::default(); REALTIME_BUCKET_COUNT],
        }
    }

    fn record(&mut self, now: u64, requests: u64, bytes_sent: u64, bytes_received: u64) {
        if requests == 0 && bytes_sent == 0 && bytes_received == 0 {
            return;
        }

        let bucket_start = now - (now % REALTIME_BUCKET_MS);
        let index = ((bucket_start / REALTIME_BUCKET_MS) as usize) % REALTIME_BUCKET_COUNT;
        let bucket = &mut self.buckets[index];
        if bucket.start_ms != bucket_start {
            *bucket = RealtimeBucket {
                start_ms: bucket_start,
                ..RealtimeBucket::default()
            };
        }

        bucket.requests = bucket.requests.saturating_add(requests);
        bucket.bytes_sent = bucket.bytes_sent.saturating_add(bytes_sent);
        bucket.bytes_received = bucket.bytes_received.saturating_add(bytes_received);
    }

    fn rates(&self, now: u64) -> (u64, u64, u64) {
        let cutoff = now.saturating_sub(REALTIME_WINDOW_MS);
        self.buckets
            .iter()
            .filter(|bucket| {
                bucket.start_ms <= now
                    && bucket.start_ms.saturating_add(REALTIME_BUCKET_MS) > cutoff
            })
            .fold((0u64, 0u64, 0u64), |(requests, sent, received), bucket| {
                (
                    requests.saturating_add(bucket.requests),
                    sent.saturating_add(bucket.bytes_sent),
                    received.saturating_add(bucket.bytes_received),
                )
            })
    }
}

pub struct MetricsCollector {
    usage: Option<Arc<crate::usage::Usage>>,
    total_requests: AtomicU64,
    active_connections: AtomicU64,
    bytes_sent: AtomicU64,
    bytes_received: AtomicU64,
    history: RwLock<VecDeque<MetricsSnapshot>>,
    max_history: usize,
    last_request_count: AtomicU64,
    last_bytes_sent: AtomicU64,
    last_bytes_received: AtomicU64,
    last_snapshot_time: AtomicU64,
    system: RwLock<Option<System>>,
    pid: Pid,
    max_qps: RwLock<f32>,
    max_bytes_sent_rate: RwLock<f32>,
    max_bytes_received_rate: RwLock<f32>,
    client_process_resolution_failures: AtomicU64,
    client_process_policy_unknown_decisions: AtomicU64,
    cached_cpu: CachedCpuMetrics,
    cached_snapshot: CachedMetricsSnapshot,
    realtime_shard_cursor: AtomicUsize,
    realtime_windows: [Mutex<RealtimeWindow>; REALTIME_WINDOW_SHARDS],
    http: TrafficTypeCounters,
    https: TrafficTypeCounters,
    tunnel: TrafficTypeCounters,
    ws: TrafficTypeCounters,
    wss: TrafficTypeCounters,
    h3: TrafficTypeCounters,
    socks5: TrafficTypeCounters,
    https_proxy: TrafficTypeCounters,
    shadowsocks: TrafficTypeCounters,
    trojan: TrafficTypeCounters,
    hysteria2: TrafficTypeCounters,
    tuic: TrafficTypeCounters,
    wireguard: TrafficTypeCounters,
}

fn refresh_process_metrics(system: &mut System, pid: Pid) {
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing().with_cpu().with_memory(),
    );
}

impl MetricsCollector {
    pub fn new(max_history: usize) -> Self {
        let pid = Pid::from_u32(std::process::id());
        let mut system = System::new().ok();
        if let Some(system) = &mut system {
            system.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
            refresh_process_metrics(system, pid);
        }
        let memory_total = system.as_ref().map_or(0, System::total_memory);
        Self {
            usage: None,
            total_requests: AtomicU64::new(0),
            active_connections: AtomicU64::new(0),
            bytes_sent: AtomicU64::new(0),
            bytes_received: AtomicU64::new(0),
            history: RwLock::new(VecDeque::with_capacity(max_history)),
            max_history,
            last_request_count: AtomicU64::new(0),
            last_bytes_sent: AtomicU64::new(0),
            last_bytes_received: AtomicU64::new(0),
            last_snapshot_time: AtomicU64::new(0),
            system: RwLock::new(system),
            pid,
            max_qps: RwLock::new(0.0),
            max_bytes_sent_rate: RwLock::new(0.0),
            max_bytes_received_rate: RwLock::new(0.0),
            client_process_resolution_failures: AtomicU64::new(0),
            client_process_policy_unknown_decisions: AtomicU64::new(0),
            cached_cpu: CachedCpuMetrics {
                memory_total: AtomicU64::new(memory_total),
                ..Default::default()
            },
            cached_snapshot: CachedMetricsSnapshot::default(),
            realtime_shard_cursor: AtomicUsize::new(0),
            realtime_windows: std::array::from_fn(|_| Mutex::new(RealtimeWindow::new())),
            http: TrafficTypeCounters::new(),
            https: TrafficTypeCounters::new(),
            tunnel: TrafficTypeCounters::new(),
            ws: TrafficTypeCounters::new(),
            wss: TrafficTypeCounters::new(),
            h3: TrafficTypeCounters::new(),
            socks5: TrafficTypeCounters::new(),
            https_proxy: TrafficTypeCounters::new(),
            shadowsocks: TrafficTypeCounters::new(),
            trojan: TrafficTypeCounters::new(),
            hysteria2: TrafficTypeCounters::new(),
            tuic: TrafficTypeCounters::new(),
            wireguard: TrafficTypeCounters::new(),
        }
    }

    fn get_counters(&self, traffic_type: TrafficType) -> &TrafficTypeCounters {
        match traffic_type {
            TrafficType::Http => &self.http,
            TrafficType::Https => &self.https,
            TrafficType::Tunnel => &self.tunnel,
            TrafficType::Ws => &self.ws,
            TrafficType::Wss => &self.wss,
            TrafficType::H3 => &self.h3,
            TrafficType::Socks5 => &self.socks5,
            TrafficType::HttpsProxy => &self.https_proxy,
            TrafficType::Shadowsocks => &self.shadowsocks,
            TrafficType::Trojan => &self.trojan,
            TrafficType::Hysteria2 => &self.hysteria2,
            TrafficType::Tuic => &self.tuic,
            TrafficType::Wireguard => &self.wireguard,
        }
    }

    fn invalidate_cached_snapshot(&self) {
        self.cached_snapshot
            .last_refresh_time
            .store(0, Ordering::Relaxed);
        *self.cached_snapshot.snapshot.write() = None;
    }

    pub fn increment_requests(&self) {
        self.total_requests.fetch_add(1, Ordering::Relaxed);
        self.record_realtime(1, 0, 0);
        self.invalidate_cached_snapshot();
    }

    pub fn increment_requests_by_type(&self, traffic_type: TrafficType) {
        self.total_requests.fetch_add(1, Ordering::Relaxed);
        self.get_counters(traffic_type)
            .requests
            .fetch_add(1, Ordering::Relaxed);
        self.record_realtime(1, 0, 0);
        self.invalidate_cached_snapshot();
    }

    pub fn increment_connections(&self) {
        self.active_connections.fetch_add(1, Ordering::Relaxed);
        self.invalidate_cached_snapshot();
    }

    pub fn increment_connections_by_type(&self, traffic_type: TrafficType) {
        self.active_connections.fetch_add(1, Ordering::Relaxed);
        self.get_counters(traffic_type)
            .active_connections
            .fetch_add(1, Ordering::Relaxed);
        self.invalidate_cached_snapshot();
    }

    pub fn decrement_connections(&self) {
        self.active_connections.fetch_sub(1, Ordering::Relaxed);
        self.invalidate_cached_snapshot();
    }

    pub fn decrement_connections_by_type(&self, traffic_type: TrafficType) {
        self.active_connections.fetch_sub(1, Ordering::Relaxed);
        self.get_counters(traffic_type)
            .active_connections
            .fetch_sub(1, Ordering::Relaxed);
        self.invalidate_cached_snapshot();
    }

    pub fn add_bytes_sent(&self, bytes: u64) {
        self.bytes_sent.fetch_add(bytes, Ordering::Relaxed);
        self.record_realtime(0, bytes, 0);
        self.invalidate_cached_snapshot();
    }

    pub fn add_bytes_sent_by_type(&self, traffic_type: TrafficType, bytes: u64) {
        self.bytes_sent.fetch_add(bytes, Ordering::Relaxed);
        self.get_counters(traffic_type)
            .bytes_sent
            .fetch_add(bytes, Ordering::Relaxed);
        self.record_realtime(0, bytes, 0);
        self.invalidate_cached_snapshot();
    }

    pub fn add_bytes_received(&self, bytes: u64) {
        self.bytes_received.fetch_add(bytes, Ordering::Relaxed);
        self.record_realtime(0, 0, bytes);
        self.invalidate_cached_snapshot();
    }

    pub fn add_bytes_received_by_type(&self, traffic_type: TrafficType, bytes: u64) {
        self.bytes_received.fetch_add(bytes, Ordering::Relaxed);
        self.get_counters(traffic_type)
            .bytes_received
            .fetch_add(bytes, Ordering::Relaxed);
        self.record_realtime(0, 0, bytes);
        self.invalidate_cached_snapshot();
    }

    pub fn increment_requests_type_only(&self, traffic_type: TrafficType) {
        self.get_counters(traffic_type)
            .requests
            .fetch_add(1, Ordering::Relaxed);
        self.invalidate_cached_snapshot();
    }

    pub fn increment_connections_type_only(&self, traffic_type: TrafficType) {
        self.get_counters(traffic_type)
            .active_connections
            .fetch_add(1, Ordering::Relaxed);
        self.invalidate_cached_snapshot();
    }

    pub fn decrement_connections_type_only(&self, traffic_type: TrafficType) {
        self.get_counters(traffic_type)
            .active_connections
            .fetch_sub(1, Ordering::Relaxed);
        self.invalidate_cached_snapshot();
    }

    pub fn add_bytes_sent_type_only(&self, traffic_type: TrafficType, bytes: u64) {
        if bytes == 0 {
            return;
        }
        self.get_counters(traffic_type)
            .bytes_sent
            .fetch_add(bytes, Ordering::Relaxed);
        self.invalidate_cached_snapshot();
    }

    pub fn add_bytes_received_type_only(&self, traffic_type: TrafficType, bytes: u64) {
        if bytes == 0 {
            return;
        }
        self.get_counters(traffic_type)
            .bytes_received
            .fetch_add(bytes, Ordering::Relaxed);
        self.invalidate_cached_snapshot();
    }

    fn now_ms() -> u64 {
        chrono::Utc::now().timestamp_millis() as u64
    }

    fn record_realtime(&self, requests: u64, bytes_sent: u64, bytes_received: u64) {
        let now = Self::now_ms();
        self.record_realtime_at(now, requests, bytes_sent, bytes_received);
    }

    fn record_realtime_at(&self, now: u64, requests: u64, bytes_sent: u64, bytes_received: u64) {
        let shard =
            self.realtime_shard_cursor.fetch_add(1, Ordering::Relaxed) % REALTIME_WINDOW_SHARDS;
        self.realtime_windows[shard]
            .lock()
            .record(now, requests, bytes_sent, bytes_received);
    }

    fn realtime_window_rates(&self, now: u64) -> (f32, f32, f32) {
        let window_secs = REALTIME_WINDOW_MS as f32 / 1000.0;
        let (request_count, bytes_sent, bytes_received) = self
            .realtime_windows
            .iter()
            .map(|window| window.lock().rates(now))
            .fold((0u64, 0u64, 0u64), |(requests, sent, received), current| {
                (
                    requests.saturating_add(current.0),
                    sent.saturating_add(current.1),
                    received.saturating_add(current.2),
                )
            });

        (
            request_count as f32 / window_secs,
            bytes_sent as f32 / window_secs,
            bytes_received as f32 / window_secs,
        )
    }

    pub fn increment_client_process_resolution_failure(&self) {
        self.client_process_resolution_failures
            .fetch_add(1, Ordering::Relaxed);
        self.invalidate_cached_snapshot();
    }

    pub fn increment_client_process_policy_unknown_decision(&self) {
        self.client_process_policy_unknown_decisions
            .fetch_add(1, Ordering::Relaxed);
        self.invalidate_cached_snapshot();
    }

    pub fn refresh_cpu_metrics(&self) {
        let mut system = self.system.write();
        if let Some(system) = system.as_mut() {
            refresh_process_metrics(system, self.pid);
        }

        let (memory_used, raw_cpu_usage) =
            if let Some(process) = system.as_ref().and_then(|s| s.process(self.pid)) {
                (process.memory(), process.cpu_usage())
            } else {
                (0, 0.0)
            };

        self.cached_cpu
            .memory_used
            .store(memory_used, Ordering::Relaxed);

        let smoothing_alpha: f32 = 0.3;
        let mut smoothed = self.cached_cpu.smoothed_cpu_usage.write();
        let mut last_raw = self.cached_cpu.last_raw_cpu_usage.write();

        if *last_raw > 0.0 || raw_cpu_usage > 0.0 {
            *smoothed = smoothing_alpha * raw_cpu_usage + (1.0 - smoothing_alpha) * *smoothed;
        } else {
            *smoothed = raw_cpu_usage;
        }
        *last_raw = raw_cpu_usage;

        let now = chrono::Utc::now().timestamp_millis() as u64;
        self.cached_cpu
            .last_refresh_time
            .store(now, Ordering::Relaxed);

        tracing::trace!(
            raw_cpu = raw_cpu_usage,
            smoothed_cpu = *smoothed,
            memory_used = memory_used,
            "[METRICS] CPU metrics refreshed"
        );
    }

    pub(crate) fn with_usage(mut self, usage: Arc<crate::usage::Usage>) -> Self {
        self.usage = Some(usage);
        self
    }

    pub fn get_current(&self) -> MetricsSnapshot {
        let mut snapshot = self.runtime_snapshot();
        // Read after the 250 ms runtime cache, including immediately after clear.
        if let Some(usage) = &self.usage {
            let t = usage.totals();
            snapshot.total_requests = t.requests;
            snapshot.total_flows = t.flows;
            snapshot.bytes_sent = t.upload_bytes;
            snapshot.bytes_received = t.download_bytes;
            snapshot.total_traffic_bytes = t.upload_bytes.saturating_add(t.download_bytes);
            snapshot.bytes_sent_rate = t.upload_bps as f32;
            snapshot.bytes_received_rate = t.download_bps as f32;
        }
        snapshot
    }

    fn runtime_snapshot(&self) -> MetricsSnapshot {
        let now = chrono::Utc::now().timestamp_millis() as u64;
        let cached_at = self
            .cached_snapshot
            .last_refresh_time
            .load(Ordering::Relaxed);
        if now.saturating_sub(cached_at) <= 250 {
            if let Some(snapshot) = self.cached_snapshot.snapshot.read().clone() {
                return snapshot;
            }
        }

        let memory_used = self.cached_cpu.memory_used.load(Ordering::Relaxed);
        let memory_total = self.cached_cpu.memory_total.load(Ordering::Relaxed);
        let cpu_usage = *self.cached_cpu.smoothed_cpu_usage.read();

        let total_requests = self.total_requests.load(Ordering::Relaxed);
        let bytes_sent = self.bytes_sent.load(Ordering::Relaxed);
        let bytes_received = self.bytes_received.load(Ordering::Relaxed);

        let (qps, bytes_sent_rate, bytes_received_rate) = self.realtime_window_rates(now);

        let max_qps = *self.max_qps.read();
        let max_bytes_sent_rate = *self.max_bytes_sent_rate.read();
        let max_bytes_received_rate = *self.max_bytes_received_rate.read();

        let snapshot = MetricsSnapshot {
            timestamp: now,
            memory_used,
            memory_total,
            memory_usage_percent: if memory_total == 0 {
                0.0
            } else {
                (memory_used as f64 / memory_total as f64 * 100.0) as f32
            },
            cpu_usage,
            total_requests,
            total_flows: 0,
            active_connections: self.active_connections.load(Ordering::Relaxed),
            bytes_sent,
            bytes_received,
            total_traffic_bytes: bytes_sent.saturating_add(bytes_received),
            bytes_sent_rate,
            bytes_received_rate,
            qps,
            max_qps,
            max_bytes_sent_rate,
            max_bytes_received_rate,
            client_process_resolution_failures: self
                .client_process_resolution_failures
                .load(Ordering::Relaxed),
            client_process_policy_unknown_decisions: self
                .client_process_policy_unknown_decisions
                .load(Ordering::Relaxed),
            http: self.http.to_metrics(),
            https: self.https.to_metrics(),
            tunnel: self.tunnel.to_metrics(),
            ws: self.ws.to_metrics(),
            wss: self.wss.to_metrics(),
            h3: self.h3.to_metrics(),
            socks5: self.socks5.to_metrics(),
            https_proxy: self.https_proxy.to_metrics(),
            shadowsocks: self.shadowsocks.to_metrics(),
            trojan: self.trojan.to_metrics(),
            hysteria2: self.hysteria2.to_metrics(),
            tuic: self.tuic.to_metrics(),
            wireguard: self.wireguard.to_metrics(),
        };

        *self.cached_snapshot.snapshot.write() = Some(snapshot.clone());
        self.cached_snapshot
            .last_refresh_time
            .store(now, Ordering::Relaxed);

        snapshot
    }

    pub fn take_snapshot(&self) -> MetricsSnapshot {
        let mut snapshot = self.get_current();

        self.last_request_count
            .store(snapshot.total_requests, Ordering::Relaxed);
        self.last_bytes_sent
            .store(snapshot.bytes_sent, Ordering::Relaxed);
        self.last_bytes_received
            .store(snapshot.bytes_received, Ordering::Relaxed);
        self.last_snapshot_time
            .store(snapshot.timestamp, Ordering::Relaxed);

        {
            let mut max_qps = self.max_qps.write();
            if snapshot.qps > *max_qps {
                *max_qps = snapshot.qps;
            }
            snapshot.max_qps = *max_qps;
        }

        {
            let mut max_sent = self.max_bytes_sent_rate.write();
            if snapshot.bytes_sent_rate > *max_sent {
                *max_sent = snapshot.bytes_sent_rate;
            }
            snapshot.max_bytes_sent_rate = *max_sent;
        }

        {
            let mut max_recv = self.max_bytes_received_rate.write();
            if snapshot.bytes_received_rate > *max_recv {
                *max_recv = snapshot.bytes_received_rate;
            }
            snapshot.max_bytes_received_rate = *max_recv;
        }

        let mut history = self.history.write();
        if history.len() >= self.max_history {
            history.pop_front();
        }
        history.push_back(snapshot.clone());

        snapshot
    }

    pub fn get_history(&self, limit: Option<usize>) -> Vec<MetricsSnapshot> {
        let history = self.history.read();
        match limit {
            Some(n) => history.iter().rev().take(n).cloned().collect(),
            None => history.iter().cloned().collect(),
        }
    }

    pub fn get_total_requests(&self) -> u64 {
        self.total_requests.load(Ordering::Relaxed)
    }

    pub fn get_active_connections(&self) -> u64 {
        self.active_connections.load(Ordering::Relaxed)
    }
}

impl Default for MetricsCollector {
    fn default() -> Self {
        Self::new(3600)
    }
}

pub type SharedMetricsCollector = Arc<MetricsCollector>;

pub fn start_metrics_collector_task(
    collector: SharedMetricsCollector,
    interval_secs: u64,
) -> Vec<JoinHandle<()>> {
    let mut handles = Vec::new();

    let collector_snapshot = collector.clone();
    handles.push(tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(interval_secs));
        loop {
            interval.tick().await;
            collector_snapshot.take_snapshot();
        }
    }));

    let collector_cpu = collector.clone();
    handles.push(tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        loop {
            interval.tick().await;
            collector_cpu.refresh_cpu_metrics();
        }
    }));

    handles
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemInfo {
    pub version: String,
    pub data_dir_fingerprint: String,
    pub device_name: String,
    pub os: String,
    pub arch: String,
    pub cpu_logical_cores: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_physical_cores: Option<usize>,
    pub memory_total_bytes: u64,
    pub memory_available_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage_total_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage_available_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage_mount_point: Option<String>,
    pub uptime_secs: u64,
    pub pid: u32,
}

// Both HTTP and periodic overview pushes need CPU topology and current RAM,
// but neither needs a process inventory, CPU frequencies or swap statistics.
fn overview_system() -> Option<System> {
    System::new_with_specifics(
        RefreshKind::nothing()
            .with_cpu(CpuRefreshKind::nothing())
            .with_memory(MemoryRefreshKind::nothing().with_ram()),
    )
    .ok()
}

static RUNTIME_VERSION: OnceLock<&'static str> = OnceLock::new();

pub fn set_runtime_version(version: &'static str) {
    let trimmed = version.trim();
    if !trimmed.is_empty() {
        let _ = RUNTIME_VERSION.set(trimmed);
    }
}

pub fn runtime_version() -> &'static str {
    resolve_runtime_version(RUNTIME_VERSION.get().copied(), env!("CARGO_PKG_VERSION"))
}

fn resolve_runtime_version(
    override_version: Option<&'static str>,
    fallback: &'static str,
) -> &'static str {
    override_version
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(fallback)
}

impl SystemInfo {
    pub fn new(start_time: u64) -> Self {
        let now = chrono::Utc::now().timestamp() as u64;
        let system = overview_system();
        let storage = current_storage_info(std::env::current_dir().ok().as_deref());
        Self {
            version: runtime_version().to_string(),
            data_dir_fingerprint: bifrost_storage::data_dir_fingerprint(),
            device_name: System::host_name().unwrap_or_else(|_| "unknown".to_string()),
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            cpu_logical_cores: system.as_ref().map_or(0, |s| s.cpus().len()),
            cpu_physical_cores: System::physical_core_count().ok(),
            memory_total_bytes: system.as_ref().map_or(0, System::total_memory),
            memory_available_bytes: system.as_ref().map_or(0, System::available_memory),
            storage_total_bytes: storage.as_ref().map(|s| s.total_bytes),
            storage_available_bytes: storage.as_ref().map(|s| s.available_bytes),
            storage_mount_point: storage.map(|s| s.mount_point),
            uptime_secs: now.saturating_sub(start_time),
            pid: std::process::id(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StorageInfo {
    total_bytes: u64,
    available_bytes: u64,
    mount_point: String,
}

fn current_storage_info(current_dir: Option<&Path>) -> Option<StorageInfo> {
    let disks = Disks::new_with_refreshed_list().ok()?;
    select_storage_disk(&disks, current_dir).map(|disk| StorageInfo {
        total_bytes: disk.total_space(),
        available_bytes: disk.available_space(),
        mount_point: disk.mount_point().display().to_string(),
    })
}

fn select_storage_disk<'a>(
    disks: &'a [sysinfo::Disk],
    current_dir: Option<&Path>,
) -> Option<&'a sysinfo::Disk> {
    if let Some(path) = current_dir {
        if let Some(disk) = disks
            .iter()
            .filter(|disk| path.starts_with(disk.mount_point()))
            .max_by_key(|disk| disk.mount_point().components().count())
        {
            return Some(disk);
        }
    }

    disks
        .iter()
        .find(|disk| disk.mount_point() == Path::new("/"))
        .or_else(|| disks.first())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn sampling_keeps_only_the_current_process() {
        let collector = MetricsCollector::new(8);
        collector.refresh_cpu_metrics();
        let guard = collector.system.read();
        let system = guard.as_ref().unwrap();
        assert_eq!(system.processes().len(), 1);
        assert!(system.process(collector.pid).unwrap().memory() > 0);
        assert!(system.total_memory() > 0);
    }

    #[test]
    fn test_metrics_collector() {
        let collector = MetricsCollector::new(100);

        assert_eq!(collector.get_total_requests(), 0);
        assert_eq!(collector.get_active_connections(), 0);

        collector.increment_requests();
        collector.increment_requests();
        assert_eq!(collector.get_total_requests(), 2);

        collector.increment_connections();
        assert_eq!(collector.get_active_connections(), 1);

        collector.decrement_connections();
        assert_eq!(collector.get_active_connections(), 0);
    }

    #[test]
    fn test_metrics_snapshot() {
        let collector = MetricsCollector::new(10);

        collector.increment_requests();
        collector.add_bytes_sent(100);
        collector.add_bytes_received(200);

        let snapshot = collector.take_snapshot();
        assert_eq!(snapshot.total_requests, 1);
        assert_eq!(snapshot.bytes_sent, 100);
        assert_eq!(snapshot.bytes_received, 200);
        assert_eq!(snapshot.total_traffic_bytes, 300);
        assert_eq!(snapshot.memory_usage_percent, 0.0);
    }

    #[test]
    fn test_metrics_snapshot_derives_memory_percent_on_server() {
        let collector = MetricsCollector::new(10);
        collector
            .cached_cpu
            .memory_used
            .store(256, Ordering::Relaxed);
        collector
            .cached_cpu
            .memory_total
            .store(1024, Ordering::Relaxed);

        let snapshot = collector.get_current();

        assert_eq!(snapshot.memory_usage_percent, 25.0);
    }

    #[test]
    fn test_metrics_history() {
        let collector = MetricsCollector::new(3);

        for _ in 0..5 {
            collector.increment_requests();
            collector.take_snapshot();
        }

        let history = collector.get_history(None);
        assert_eq!(history.len(), 3);
    }

    #[test]
    fn overview_reads_cpu_and_ram_without_loading_processes() {
        let system = overview_system().unwrap();
        assert!(system.processes().is_empty());
        assert!(!system.cpus().is_empty());
        assert!(system.total_memory() > 0);
    }

    #[test]
    fn collector_only_tracks_its_own_process() {
        let collector = MetricsCollector::new(1);
        collector.refresh_cpu_metrics();
        let guard = collector.system.read();
        let system = guard.as_ref().unwrap();
        assert_eq!(system.processes().len(), 1);
        let process = system.process(collector.pid).unwrap();
        assert!(process.memory() > 0);
        let snapshot = collector.get_current();
        assert_eq!(snapshot.memory_used, process.memory());
        assert!(snapshot.memory_total > 0);
        assert!(snapshot.cpu_usage.is_finite());
    }

    #[test]
    fn test_system_info() {
        let start_time = chrono::Utc::now().timestamp() as u64 - 60;
        let info = SystemInfo::new(start_time);

        assert!(!info.version.is_empty());
        assert!(!info.device_name.is_empty());
        assert!(!info.os.is_empty());
        assert!(info.cpu_logical_cores > 0);
        assert!(info.memory_total_bytes > 0);
        assert!(info.memory_available_bytes <= info.memory_total_bytes);
        if let Some(total) = info.storage_total_bytes {
            assert!(total > 0);
            assert!(info.storage_available_bytes.unwrap_or_default() <= total);
        }
        assert!(info.uptime_secs >= 60);
    }

    #[test]
    fn test_traffic_type_metrics() {
        let collector = MetricsCollector::new(10);

        collector.increment_requests_by_type(TrafficType::Http);
        collector.increment_requests_by_type(TrafficType::Http);
        collector.increment_requests_by_type(TrafficType::Https);
        collector.add_bytes_sent_by_type(TrafficType::Http, 100);
        collector.add_bytes_received_by_type(TrafficType::Https, 200);

        let snapshot = collector.take_snapshot();
        assert_eq!(snapshot.total_requests, 3);
        assert_eq!(snapshot.http.requests, 2);
        assert_eq!(snapshot.https.requests, 1);
        assert_eq!(snapshot.http.bytes_sent, 100);
        assert_eq!(snapshot.https.bytes_received, 200);
    }

    #[test]
    fn test_realtime_metrics_use_recent_event_window() {
        let collector = MetricsCollector::new(10);

        collector.increment_requests_by_type(TrafficType::Http);
        collector.increment_requests_by_type(TrafficType::Http);
        collector.add_bytes_sent_by_type(TrafficType::Http, 512);
        collector.add_bytes_received_by_type(TrafficType::Http, 1024);

        let snapshot = collector.get_current();
        assert_eq!(snapshot.total_requests, 2);
        assert!(snapshot.qps >= 2.0, "qps was {}", snapshot.qps);
        assert!(
            snapshot.bytes_sent_rate >= 512.0,
            "upload rate was {}",
            snapshot.bytes_sent_rate
        );
        assert!(
            snapshot.bytes_received_rate >= 1024.0,
            "download rate was {}",
            snapshot.bytes_received_rate
        );

        std::thread::sleep(Duration::from_millis(1_300));

        let expired = collector.get_current();
        assert_eq!(expired.total_requests, 2);
        assert_eq!(expired.qps, 0.0);
        assert_eq!(expired.bytes_sent_rate, 0.0);
        assert_eq!(expired.bytes_received_rate, 0.0);
    }

    #[test]
    fn test_realtime_metrics_bucket_window_expires_without_residual_rates() {
        let collector = MetricsCollector::new(10);
        let base = 60_000;

        for i in 0..10_000 {
            collector.record_realtime_at(base + (i % 20), 1, 2, 3);
        }

        let (qps, upload_rate, download_rate) = collector.realtime_window_rates(base + 500);
        assert_eq!(qps, 10_000.0);
        assert_eq!(upload_rate, 20_000.0);
        assert_eq!(download_rate, 30_000.0);

        let expired_at = base + REALTIME_WINDOW_MS + REALTIME_BUCKET_MS + 1;
        let (expired_qps, expired_upload, expired_download) =
            collector.realtime_window_rates(expired_at);
        assert_eq!(expired_qps, 0.0);
        assert_eq!(expired_upload, 0.0);
        assert_eq!(expired_download, 0.0);
    }

    #[test]
    fn test_realtime_metrics_use_fixed_capacity_buckets_under_high_event_volume() {
        let collector = MetricsCollector::new(10);
        let initial_bucket_count: usize = collector
            .realtime_windows
            .iter()
            .map(|window| window.lock().buckets.len())
            .sum();

        for i in 0..50_000 {
            collector.record_realtime_at(120_000 + i, 1, 64, 128);
        }

        let final_bucket_count: usize = collector
            .realtime_windows
            .iter()
            .map(|window| window.lock().buckets.len())
            .sum();
        assert_eq!(
            initial_bucket_count,
            REALTIME_BUCKET_COUNT * REALTIME_WINDOW_SHARDS
        );
        assert_eq!(final_bucket_count, initial_bucket_count);
    }

    #[test]
    fn test_connection_tracking_by_type() {
        let collector = MetricsCollector::new(10);

        collector.increment_connections_by_type(TrafficType::Ws);
        collector.increment_connections_by_type(TrafficType::Wss);
        collector.increment_connections_by_type(TrafficType::Tunnel);

        let snapshot = collector.get_current();
        assert_eq!(snapshot.active_connections, 3);
        assert_eq!(snapshot.ws.active_connections, 1);
        assert_eq!(snapshot.wss.active_connections, 1);
        assert_eq!(snapshot.tunnel.active_connections, 1);

        collector.decrement_connections_by_type(TrafficType::Ws);
        let snapshot = collector.get_current();
        assert_eq!(snapshot.active_connections, 2);
        assert_eq!(snapshot.ws.active_connections, 0);
    }

    #[test]
    fn test_vpn_and_https_proxy_traffic_types_track_without_double_counting_totals() {
        let collector = MetricsCollector::new(10);
        assert_eq!(
            TrafficType::from_vpn_protocol("https"),
            Some(TrafficType::HttpsProxy)
        );
        assert_eq!(
            TrafficType::from_vpn_protocol("ss"),
            Some(TrafficType::Shadowsocks)
        );
        assert_eq!(
            TrafficType::from_vpn_protocol("trojan"),
            Some(TrafficType::Trojan)
        );
        assert_eq!(
            TrafficType::from_vpn_protocol("hysteria2"),
            Some(TrafficType::Hysteria2)
        );
        assert_eq!(
            TrafficType::from_vpn_protocol("tuic"),
            Some(TrafficType::Tuic)
        );
        assert_eq!(
            TrafficType::from_vpn_protocol("wireguard"),
            Some(TrafficType::Wireguard)
        );
        assert_eq!(TrafficType::from_vpn_protocol("unknown"), None);

        collector.increment_requests_by_type(TrafficType::Shadowsocks);
        collector.increment_connections_by_type(TrafficType::Shadowsocks);
        collector.add_bytes_sent_by_type(TrafficType::Shadowsocks, 128);
        collector.add_bytes_received_by_type(TrafficType::Shadowsocks, 256);

        collector.increment_requests_type_only(TrafficType::HttpsProxy);
        collector.increment_connections_type_only(TrafficType::HttpsProxy);
        collector.add_bytes_sent_type_only(TrafficType::HttpsProxy, 0);
        collector.add_bytes_sent_type_only(TrafficType::HttpsProxy, 64);
        collector.add_bytes_received_type_only(TrafficType::HttpsProxy, 0);
        collector.add_bytes_received_type_only(TrafficType::HttpsProxy, 32);

        let snapshot = collector.get_current();
        assert_eq!(snapshot.total_requests, 1);
        assert_eq!(snapshot.active_connections, 1);
        assert_eq!(snapshot.shadowsocks.requests, 1);
        assert_eq!(snapshot.shadowsocks.active_connections, 1);
        assert_eq!(snapshot.shadowsocks.bytes_sent, 128);
        assert_eq!(snapshot.shadowsocks.bytes_received, 256);
        assert_eq!(snapshot.https_proxy.requests, 1);
        assert_eq!(snapshot.https_proxy.active_connections, 1);
        assert_eq!(snapshot.https_proxy.bytes_sent, 64);
        assert_eq!(snapshot.https_proxy.bytes_received, 32);

        collector.decrement_connections_type_only(TrafficType::HttpsProxy);
        collector.decrement_connections_by_type(TrafficType::Shadowsocks);
        let after = collector.get_current();
        assert_eq!(after.active_connections, 0);
        assert_eq!(after.https_proxy.active_connections, 0);
        assert_eq!(after.shadowsocks.active_connections, 0);
    }

    #[test]
    fn test_runtime_version_prefers_non_empty_override_and_falls_back_to_crate_version() {
        assert_eq!(resolve_runtime_version(Some("0.0.999"), "0.0.1"), "0.0.999");
        assert_eq!(
            resolve_runtime_version(Some("  0.0.999  "), "0.0.1"),
            "0.0.999"
        );
        assert_eq!(resolve_runtime_version(Some("   "), "0.0.1"), "0.0.1");
        assert_eq!(resolve_runtime_version(None, "0.0.1"), "0.0.1");

        set_runtime_version("   ");
        set_runtime_version(env!("CARGO_PKG_VERSION"));
        assert_eq!(runtime_version(), env!("CARGO_PKG_VERSION"));
        assert_eq!(SystemInfo::new(0).version, env!("CARGO_PKG_VERSION"));
    }
}
