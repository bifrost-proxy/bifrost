//! Real-time per-connection and per-direction QUIC metrics telemetry.
//!
//! Tracks inbound (listener) and outbound (upstream) Hysteria 2 / TUIC v5 QUIC
//! connections using process-local anonymous connection IDs, lock-free hot-path
//! atomic counters, and on-demand bounded ring-buffer sampling (2 s cadence,
//! 5 min retention = 150 samples per active connection, capped connection count).
//!
//! Never stores or emits passwords, URIs, tokens, payloads, private keys, or
//! raw user identifiers.

use crate::handlers::{error_response, json_response, method_not_allowed, BoxBody};
use crate::state::SharedAdminState;
use hyper::{body::Incoming, Method, Request, Response, StatusCode};
use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Default sampling interval for connection time-series snapshots.
pub const SAMPLE_INTERVAL_SECS: u64 = 2;
/// Retention window per connection (5 minutes = 150 samples at 2 s).
pub const MAX_SAMPLES_PER_CONNECTION: usize = 150;
/// Maximum simultaneously tracked connections (active + recently closed).
pub const MAX_TRACKED_CONNECTIONS: usize = 256;
/// Retention of closed connections before eviction so detail views can inspect
/// close reasons and final samples briefly after disconnect.
pub const CLOSED_RETENTION_SECS: u64 = 300;
/// Detail sampling lease duration after the last detail poll/subscribe request.
/// Once expired without a poll, per-connection time-series sampling pauses and
/// buffers are released to keep steady-state overhead minimal.
pub const DETAIL_LEASE_SECS: u64 = 30;
/// Default page size for the connections list endpoint.
pub const DEFAULT_PAGE_SIZE: usize = 50;
/// Maximum page size for the connections list endpoint.
pub const MAX_PAGE_SIZE: usize = 100;

/// Role of a QUIC hop relative to this Bifrost process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QuicHopRole {
    Inbound,
    Upstream,
}

impl QuicHopRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inbound => "inbound",
            Self::Upstream => "upstream",
        }
    }
}

/// Supported QUIC tunnel protocols.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QuicProtocol {
    Hysteria2,
    Tuic,
}

impl QuicProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hysteria2 => "hysteria2",
            Self::Tuic => "tuic",
        }
    }

    pub fn from_protocol_str(s: &str) -> Option<Self> {
        match s {
            "hysteria2" => Some(Self::Hysteria2),
            "tuic" => Some(Self::Tuic),
            _ => None,
        }
    }
}

/// Connection lifecycle phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QuicConnectionState {
    Handshaking,
    Authenticated,
    Forwarding,
    Closed,
}

/// Stage readiness separated into handshake, auth, and actual forwarding.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct StageStatus {
    pub handshake_ok: bool,
    pub auth_ok: bool,
    pub forward_ok: bool,
}

/// Low-level transport snapshot captured from Quinn `ConnectionStats`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransportSnapshot {
    /// Current smoothed RTT estimate in microseconds. `None` if unavailable.
    pub rtt_us: Option<u64>,
    /// Minimum observed RTT in microseconds. `None` if unavailable.
    pub min_rtt_us: Option<u64>,
    /// Current congestion window in bytes. `None` if unavailable.
    pub cwnd_bytes: Option<u64>,
    /// Current path MTU in bytes. `None` if unavailable.
    pub current_mtu: Option<u16>,
    /// Cumulative QUIC packets sent by this local endpoint.
    pub sent_packets: u64,
    /// Cumulative QUIC packets declared lost by this local endpoint.
    pub lost_packets: u64,
    /// Cumulative QUIC bytes declared lost by this local endpoint.
    pub lost_bytes: u64,
    /// Cumulative congestion events observed on this local endpoint.
    pub congestion_events: u64,
    /// Cumulative UDP tunnel bytes received by this local endpoint.
    pub udp_rx_bytes: u64,
    /// Cumulative UDP tunnel bytes transmitted by this local endpoint.
    pub udp_tx_bytes: u64,
    /// Cumulative UDP datagrams received by this local endpoint.
    pub udp_rx_datagrams: u64,
    /// Cumulative UDP datagrams transmitted by this local endpoint.
    pub udp_tx_datagrams: u64,
    /// Flow-control blocked frames transmitted (`DATA_BLOCKED` + `STREAM_DATA_BLOCKED`).
    pub tx_data_blocked_frames: u64,
    /// Flow-control blocked frames received from peer (`DATA_BLOCKED` + `STREAM_DATA_BLOCKED`).
    pub rx_data_blocked_frames: u64,
    /// Local DATA_BLOCKED frames, a subset of tx_data_blocked_frames.
    pub tx_connection_data_blocked_frames: u64,
    /// Peer DATA_BLOCKED frames, a subset of rx_data_blocked_frames.
    pub rx_connection_data_blocked_frames: u64,
    /// Local STREAM_DATA_BLOCKED frames, a subset of tx_data_blocked_frames.
    pub tx_stream_data_blocked_frames: u64,
    /// Peer STREAM_DATA_BLOCKED frames, a subset of rx_data_blocked_frames.
    pub rx_stream_data_blocked_frames: u64,
    /// Bytes currently in flight (optional; Quinn 0.11 does not expose directly).
    pub bytes_in_flight: Option<u64>,
    /// Flow-control blocked time in milliseconds (optional; unavailable in Quinn 0.11).
    pub flow_control_blocked_ms: Option<u64>,
    /// Recovery events count (optional; unavailable directly in Quinn 0.11).
    pub recovery_events: Option<u64>,
}

/// Direction-aware byte counters and windowed throughput rates.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct DirectionMetrics {
    /// Local host receive bytes (business payload).
    pub local_rx_payload_bytes: u64,
    /// Local host transmit bytes (business payload).
    pub local_tx_payload_bytes: u64,
    /// Local host receive bytes (outer QUIC/UDP tunnel).
    pub local_rx_tunnel_bytes: u64,
    /// Local host transmit bytes (outer QUIC/UDP tunnel).
    pub local_tx_tunnel_bytes: u64,
    /// Client/phone perspective upload payload bytes.
    /// For `inbound`, phone upload == local_rx. For `upstream`, phone upload == local_tx.
    pub client_upload_payload_bytes: u64,
    /// Client/phone perspective download payload bytes.
    /// For `inbound`, phone download == local_tx. For `upstream`, phone download == local_rx.
    pub client_download_payload_bytes: u64,
    /// Client/phone perspective upload tunnel bytes.
    pub client_upload_tunnel_bytes: u64,
    /// Client/phone perspective download tunnel bytes.
    pub client_download_tunnel_bytes: u64,
    /// Estimated retransmission overhead bytes (QUIC `lost_bytes`).
    pub retransmit_overhead_bytes: u64,
    /// Windowed client upload payload rate in bytes/sec (monotonic clock delta).
    pub client_upload_bps: Option<u64>,
    /// Windowed client download payload rate in bytes/sec (monotonic clock delta).
    pub client_download_bps: Option<u64>,
    /// Windowed local rx tunnel rate in bytes/sec.
    pub local_rx_tunnel_bps: Option<u64>,
    /// Windowed local tx tunnel rate in bytes/sec.
    pub local_tx_tunnel_bps: Option<u64>,
}

/// Last local Auto backpressure decision. Rates are UDP transmit bytes/s,
/// not application goodput. No path or account identifiers are exposed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct AdaptiveWindow {
    pub reason: &'static str,
    pub previous_bytes: u64,
    pub window_bytes: u64,
    pub before_bytes_sec: u64,
    pub after_bytes_sec: Option<u64>,
    pub rollbacks: u32,
}

/// One point-in-time sample for a QUIC connection time series.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct QuicMetricSample {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adaptive: Option<AdaptiveWindow>,
    /// Unix epoch milliseconds when the sample was recorded.
    pub ts_ms: u64,
    /// Monotonic milliseconds elapsed since connection establishment.
    pub elapsed_ms: u64,
    /// RTT in milliseconds (`None` = unavailable).
    pub rtt_ms: Option<f64>,
    /// Minimum RTT in milliseconds (`None` = unavailable).
    pub min_rtt_ms: Option<f64>,
    /// Congestion window in bytes (`None` = unavailable).
    pub cwnd_bytes: Option<u64>,
    /// Path MTU in bytes (`None` = unavailable).
    pub current_mtu: Option<u16>,
    /// In-flight bytes (`None` = unavailable in Quinn 0.11).
    pub bytes_in_flight: Option<u64>,
    /// Flow-control blocked milliseconds (`None` = unavailable in Quinn 0.11).
    pub flow_control_blocked_ms: Option<u64>,
    /// Recovery events (`None` = unavailable in Quinn 0.11).
    pub recovery_events: Option<u64>,
    /// Cumulative QUIC packets sent by this local endpoint.
    pub sent_packets: u64,
    /// Cumulative QUIC packets declared lost by this local endpoint.
    pub lost_packets: u64,
    /// Cumulative estimated sender loss ratio (`lost_packets / sent_packets`).
    /// Explicitly marked as cumulative estimate because QUIC loss detection may
    /// occur in a later sampling window than packet transmission.
    pub estimated_loss_rate: Option<f64>,
    /// Cumulative congestion events.
    pub congestion_events: u64,
    /// Active bidirectional streams on this connection.
    pub active_streams: u32,
    /// Active UDP associations/flows on this connection.
    pub active_udp_flows: u32,
    /// Cumulative application UDP queue overflows.
    pub udp_queue_overflows: u64,
    pub udp_reclaims: u64,
    pub udp_capacity_drops: u64,
    /// Cumulative application datagram drops (separate from QUIC sender loss).
    pub datagram_drops: u64,
    /// Flow-control `DATA_BLOCKED` + `STREAM_DATA_BLOCKED` frames sent by local endpoint.
    pub tx_data_blocked_frames: u64,
    /// Flow-control `DATA_BLOCKED` + `STREAM_DATA_BLOCKED` frames received from peer.
    pub rx_data_blocked_frames: u64,
    /// Local DATA_BLOCKED frames, a subset of tx_data_blocked_frames.
    pub tx_connection_data_blocked_frames: u64,
    /// Peer DATA_BLOCKED frames, a subset of rx_data_blocked_frames.
    pub rx_connection_data_blocked_frames: u64,
    /// Local STREAM_DATA_BLOCKED frames, a subset of tx_data_blocked_frames.
    pub tx_stream_data_blocked_frames: u64,
    /// Peer STREAM_DATA_BLOCKED frames, a subset of rx_data_blocked_frames.
    pub rx_stream_data_blocked_frames: u64,
    /// Direction-aware counters and windowed rates.
    pub direction: DirectionMetrics,
}

/// Optional connection event marker (e.g., config update, reconnect).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct QuicMarker {
    pub ts_ms: u64,
    pub kind: String,
    pub detail: String,
}

/// Summary view returned by `GET /_bifrost/api/config/vpn/quic/connections`.
#[derive(Clone, Debug, Serialize)]
pub struct QuicConnectionSummary {
    pub id: String,
    pub role: QuicHopRole,
    pub protocol: QuicProtocol,
    /// Safe node identifier (for upstream) or listener role tag (e.g. "listener").
    pub node: String,
    /// Scope note for cross-hop correlation (always explicit, never guessed).
    pub correlation_scope: &'static str,
    pub established_at_ms: u64,
    pub closed_at_ms: Option<u64>,
    pub config_version: u64,
    pub congestion_control: String,
    pub state: QuicConnectionState,
    pub stages: StageStatus,
    pub handshake_ms: Option<u64>,
    pub auth_ms: Option<u64>,
    pub close_reason: Option<String>,
    pub active_streams: u32,
    pub total_streams: u64,
    pub reused_streams: u64,
    pub active_udp_flows: u32,
    pub udp_queue_overflows: u64,
    pub udp_reclaims: u64,
    pub udp_capacity_drops: u64,
    pub datagram_drops: u64,
    pub latest: Option<QuicMetricSample>,
}

/// Detailed view returned by `GET /_bifrost/api/config/vpn/quic/connections/{id}`.
#[derive(Clone, Debug, Serialize)]
pub struct QuicConnectionDetail {
    pub summary: QuicConnectionSummary,
    pub sample_interval_secs: u64,
    pub retention_secs: u64,
    pub detail_sampling_active: bool,
    pub notes: Vec<&'static str>,
    pub markers: Vec<QuicMarker>,
    pub samples: Vec<QuicMetricSample>,
}

/// Paginated list response for `GET /_bifrost/api/config/vpn/quic/connections`.
#[derive(Clone, Debug, Serialize)]
pub struct QuicConnectionsPage {
    pub page: usize,
    pub page_size: usize,
    pub total: usize,
    pub active_count: usize,
    pub sampling_interval_secs: u64,
    pub retention_secs: u64,
    pub items: Vec<QuicConnectionSummary>,
}

/// Registration metadata for a new QUIC connection. No secrets or raw user IDs.
#[derive(Clone, Debug)]
pub struct QuicConnectionMeta {
    pub role: QuicHopRole,
    pub protocol: QuicProtocol,
    /// Safe node ID (upstream) or "listener" (inbound). Never a raw user ID or URI.
    pub node: String,
    pub config_version: u64,
    pub congestion_control: String,
}

#[derive(Default)]
struct RateBaseline {
    at: Option<Instant>,
    local_rx_payload: u64,
    local_tx_payload: u64,
    local_rx_tunnel: u64,
    local_tx_tunnel: u64,
}

struct SamplingBuffer {
    adaptive: Option<AdaptiveWindow>,
    lease_until: Option<Instant>,
    baseline: RateBaseline,
    latest: Option<QuicMetricSample>,
    samples: VecDeque<QuicMetricSample>,
    markers: VecDeque<QuicMarker>,
}

impl SamplingBuffer {
    fn new() -> Self {
        Self {
            adaptive: None,
            lease_until: None,
            baseline: RateBaseline::default(),
            latest: None,
            samples: VecDeque::new(),
            markers: VecDeque::new(),
        }
    }

    fn has_active_lease(&self, now: Instant) -> bool {
        self.lease_until.is_some_and(|until| now < until)
    }

    fn renew_lease(&mut self, now: Instant) {
        self.lease_until = Some(now + Duration::from_secs(DETAIL_LEASE_SECS));
    }

    fn release_if_expired(&mut self, now: Instant) {
        if !self.has_active_lease(now) {
            self.lease_until = None;
            if !self.samples.is_empty() {
                self.samples.clear();
                self.samples.shrink_to_fit();
            }
        }
    }
}

struct ConnectionRecord {
    id: String,
    role: QuicHopRole,
    protocol: QuicProtocol,
    node: String,
    config_version: AtomicU64,
    congestion_control: RwLock<String>,
    established_at_ms: u64,
    established_instant: Instant,
    closed_at_ms: AtomicU64,
    closed_instant: Mutex<Option<Instant>>,
    handshake_ok: AtomicBool,
    auth_ok: AtomicBool,
    forward_ok: AtomicBool,
    handshake_ms: AtomicU64,
    has_handshake_ms: AtomicBool,
    auth_ms: AtomicU64,
    has_auth_ms: AtomicBool,
    close_reason: RwLock<Option<String>>,
    active_streams: AtomicU32,
    total_streams: AtomicU64,
    active_udp_flows: AtomicU32,
    local_rx_payload_bytes: AtomicU64,
    local_tx_payload_bytes: AtomicU64,
    udp_queue_overflows: AtomicU64,
    udp_reclaims: AtomicU64,
    udp_capacity_drops: AtomicU64,
    datagram_drops: AtomicU64,
    sampling: Mutex<SamplingBuffer>,
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn sanitize_node_label(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "listener".to_string();
    }
    let clean: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(64)
        .collect();
    if clean.is_empty() {
        "listener".to_string()
    } else {
        clean
    }
}

/// Sanitize a close reason so arbitrary error strings can never leak secrets,
/// URIs, query strings, credentials, or raw user identifiers.
pub fn sanitize_close_reason(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("revok") {
        return "account_revoked".to_string();
    }
    if lower.contains("idle") || lower.contains("timed out") || lower.contains("timeout") {
        return "idle_timeout".to_string();
    }
    if lower.contains("application closed") || lower.contains("locally closed") {
        return "application_close".to_string();
    }
    if lower.contains("connection reset") || lower.contains("reset") {
        return "peer_reset".to_string();
    }
    if lower.contains("permission") || lower.contains("auth") || lower.contains("denied") {
        return "auth_failed".to_string();
    }
    if lower.contains("tls") || lower.contains("cert") || lower.contains("handshake") {
        return "handshake_failed".to_string();
    }
    if lower.contains("transport error") || lower.contains("protocol") {
        return "transport_error".to_string();
    }
    if lower.contains("eof") || lower.contains("closed") {
        return "closed".to_string();
    }
    "closed".to_string()
}

/// Wrapping-safe delta for monotonic u64 counters.
/// Handles wrap-around (or counter reset to a lower value) without underflow panic.
#[inline]
fn monotonic_delta(current: u64, previous: u64) -> u64 {
    if current >= previous {
        current - previous
    } else {
        let wrapped = current.wrapping_sub(previous);
        // Distinguish true u64 wrap-around (previous near u64::MAX, current near 0)
        // from a counter reset (e.g. connection swap / test reset).
        if previous > u64::MAX - (1 << 32) && current < (1 << 32) {
            wrapped
        } else {
            current
        }
    }
}

#[inline]
fn compute_bps(delta_bytes: u64, elapsed: Duration) -> Option<u64> {
    let micros = elapsed.as_micros();
    if micros == 0 {
        return None;
    }
    let bps = (u128::from(delta_bytes).saturating_mul(1_000_000)) / micros;
    Some(bps.min(u128::from(u64::MAX)) as u64)
}

impl ConnectionRecord {
    fn state(&self) -> QuicConnectionState {
        if self.closed_at_ms.load(Ordering::Acquire) != 0 {
            QuicConnectionState::Closed
        } else if self.forward_ok.load(Ordering::Acquire) {
            QuicConnectionState::Forwarding
        } else if self.auth_ok.load(Ordering::Acquire) {
            QuicConnectionState::Authenticated
        } else {
            QuicConnectionState::Handshaking
        }
    }

    fn record_sample(&self, snapshot: TransportSnapshot, now: Instant) -> QuicMetricSample {
        let local_rx_payload = self.local_rx_payload_bytes.load(Ordering::Relaxed);
        let local_tx_payload = self.local_tx_payload_bytes.load(Ordering::Relaxed);
        let local_rx_tunnel = snapshot.udp_rx_bytes;
        let local_tx_tunnel = snapshot.udp_tx_bytes;

        let (
            client_upload_payload,
            client_download_payload,
            client_upload_tunnel,
            client_download_tunnel,
        ) = match self.role {
            QuicHopRole::Inbound => (
                local_rx_payload,
                local_tx_payload,
                local_rx_tunnel,
                local_tx_tunnel,
            ),
            QuicHopRole::Upstream => (
                local_tx_payload,
                local_rx_payload,
                local_tx_tunnel,
                local_rx_tunnel,
            ),
        };

        let mut buf = self.sampling.lock();
        let (local_rx_payload_bps, local_tx_payload_bps, local_rx_tunnel_bps, local_tx_tunnel_bps) =
            if let Some(prev_at) = buf.baseline.at {
                let dt = now.saturating_duration_since(prev_at);
                let rx_p = monotonic_delta(local_rx_payload, buf.baseline.local_rx_payload);
                let tx_p = monotonic_delta(local_tx_payload, buf.baseline.local_tx_payload);
                let rx_t = monotonic_delta(local_rx_tunnel, buf.baseline.local_rx_tunnel);
                let tx_t = monotonic_delta(local_tx_tunnel, buf.baseline.local_tx_tunnel);
                (
                    compute_bps(rx_p, dt),
                    compute_bps(tx_p, dt),
                    compute_bps(rx_t, dt),
                    compute_bps(tx_t, dt),
                )
            } else {
                (None, None, None, None)
            };

        buf.baseline = RateBaseline {
            at: Some(now),
            local_rx_payload,
            local_tx_payload,
            local_rx_tunnel,
            local_tx_tunnel,
        };

        let (client_upload_bps, client_download_bps) = match self.role {
            QuicHopRole::Inbound => (local_rx_payload_bps, local_tx_payload_bps),
            QuicHopRole::Upstream => (local_tx_payload_bps, local_rx_payload_bps),
        };

        let estimated_loss_rate = if snapshot.sent_packets > 0 {
            Some((snapshot.lost_packets as f64 / snapshot.sent_packets as f64).clamp(0.0, 1.0))
        } else {
            None
        };

        let sample = QuicMetricSample {
            adaptive: buf.adaptive,
            ts_ms: unix_ms(),
            elapsed_ms: now
                .saturating_duration_since(self.established_instant)
                .as_millis() as u64,
            rtt_ms: snapshot.rtt_us.map(|us| us as f64 / 1000.0),
            min_rtt_ms: snapshot.min_rtt_us.map(|us| us as f64 / 1000.0),
            cwnd_bytes: snapshot.cwnd_bytes,
            current_mtu: snapshot.current_mtu,
            bytes_in_flight: snapshot.bytes_in_flight,
            flow_control_blocked_ms: snapshot.flow_control_blocked_ms,
            recovery_events: snapshot.recovery_events,
            sent_packets: snapshot.sent_packets,
            lost_packets: snapshot.lost_packets,
            estimated_loss_rate,
            congestion_events: snapshot.congestion_events,
            active_streams: self.active_streams.load(Ordering::Relaxed),
            active_udp_flows: self.active_udp_flows.load(Ordering::Relaxed),
            udp_queue_overflows: self.udp_queue_overflows.load(Ordering::Relaxed),
            udp_reclaims: self.udp_reclaims.load(Ordering::Relaxed),
            udp_capacity_drops: self.udp_capacity_drops.load(Ordering::Relaxed),
            datagram_drops: self.datagram_drops.load(Ordering::Relaxed),
            tx_data_blocked_frames: snapshot.tx_data_blocked_frames,
            rx_data_blocked_frames: snapshot.rx_data_blocked_frames,
            tx_connection_data_blocked_frames: snapshot.tx_connection_data_blocked_frames,
            rx_connection_data_blocked_frames: snapshot.rx_connection_data_blocked_frames,
            tx_stream_data_blocked_frames: snapshot.tx_stream_data_blocked_frames,
            rx_stream_data_blocked_frames: snapshot.rx_stream_data_blocked_frames,
            direction: DirectionMetrics {
                local_rx_payload_bytes: local_rx_payload,
                local_tx_payload_bytes: local_tx_payload,
                local_rx_tunnel_bytes: local_rx_tunnel,
                local_tx_tunnel_bytes: local_tx_tunnel,
                client_upload_payload_bytes: client_upload_payload,
                client_download_payload_bytes: client_download_payload,
                client_upload_tunnel_bytes: client_upload_tunnel,
                client_download_tunnel_bytes: client_download_tunnel,
                retransmit_overhead_bytes: snapshot.lost_bytes,
                client_upload_bps,
                client_download_bps,
                local_rx_tunnel_bps,
                local_tx_tunnel_bps,
            },
        };

        buf.latest = Some(sample.clone());
        buf.release_if_expired(now);
        if buf.has_active_lease(now) {
            if buf.samples.len() >= MAX_SAMPLES_PER_CONNECTION {
                buf.samples.pop_front();
            }
            buf.samples.push_back(sample.clone());
        }
        sample
    }

    fn summary(&self) -> QuicConnectionSummary {
        let closed = self.closed_at_ms.load(Ordering::Acquire);
        let total = self.total_streams.load(Ordering::Relaxed);
        let live_rx = self.local_rx_payload_bytes.load(Ordering::Relaxed);
        let live_tx = self.local_tx_payload_bytes.load(Ordering::Relaxed);
        let (live_up, live_down) = match self.role {
            QuicHopRole::Inbound => (live_rx, live_tx),
            QuicHopRole::Upstream => (live_tx, live_rx),
        };
        let latest = self.sampling.lock().latest.clone().map(|mut s| {
            s.active_streams = self.active_streams.load(Ordering::Relaxed);
            s.active_udp_flows = self.active_udp_flows.load(Ordering::Relaxed);
            s.udp_queue_overflows = self.udp_queue_overflows.load(Ordering::Relaxed);
            s.udp_reclaims = self.udp_reclaims.load(Ordering::Relaxed);
            s.udp_capacity_drops = self.udp_capacity_drops.load(Ordering::Relaxed);
            s.datagram_drops = self.datagram_drops.load(Ordering::Relaxed);
            s.direction.local_rx_payload_bytes = live_rx;
            s.direction.local_tx_payload_bytes = live_tx;
            s.direction.client_upload_payload_bytes = live_up;
            s.direction.client_download_payload_bytes = live_down;
            s
        });
        QuicConnectionSummary {
            id: self.id.clone(),
            role: self.role,
            protocol: self.protocol,
            node: self.node.clone(),
            correlation_scope: "local_hop_only",
            established_at_ms: self.established_at_ms,
            closed_at_ms: (closed != 0).then_some(closed),
            config_version: self.config_version.load(Ordering::Relaxed),
            congestion_control: self.congestion_control.read().clone(),
            state: self.state(),
            stages: StageStatus {
                handshake_ok: self.handshake_ok.load(Ordering::Acquire),
                auth_ok: self.auth_ok.load(Ordering::Acquire),
                forward_ok: self.forward_ok.load(Ordering::Acquire),
            },
            handshake_ms: self
                .has_handshake_ms
                .load(Ordering::Acquire)
                .then(|| self.handshake_ms.load(Ordering::Relaxed)),
            auth_ms: self
                .has_auth_ms
                .load(Ordering::Acquire)
                .then(|| self.auth_ms.load(Ordering::Relaxed)),
            close_reason: self.close_reason.read().clone(),
            active_streams: self.active_streams.load(Ordering::Relaxed),
            total_streams: total,
            reused_streams: total.saturating_sub(1),
            active_udp_flows: self.active_udp_flows.load(Ordering::Relaxed),
            udp_queue_overflows: self.udp_queue_overflows.load(Ordering::Relaxed),
            udp_reclaims: self.udp_reclaims.load(Ordering::Relaxed),
            udp_capacity_drops: self.udp_capacity_drops.load(Ordering::Relaxed),
            datagram_drops: self.datagram_drops.load(Ordering::Relaxed),
            latest,
        }
    }

    fn detail(&self, now: Instant) -> QuicConnectionDetail {
        let summary = self.summary();
        let mut buf = self.sampling.lock();
        if self.closed_at_ms.load(Ordering::Acquire) == 0 {
            buf.renew_lease(now);
            if buf.samples.is_empty() {
                if let Some(latest) = buf.latest.clone() {
                    buf.samples.push_back(latest);
                }
            }
        }
        let samples: Vec<QuicMetricSample> = buf.samples.iter().cloned().collect();
        let markers: Vec<QuicMarker> = buf.markers.iter().cloned().collect();
        let active = buf.has_active_lease(now);
        drop(buf);

        QuicConnectionDetail {
            summary,
            sample_interval_secs: SAMPLE_INTERVAL_SECS,
            retention_secs: SAMPLE_INTERVAL_SECS * MAX_SAMPLES_PER_CONNECTION as u64,
            detail_sampling_active: active,
            notes: vec![
                "estimated_loss_rate is cumulative lost_packets / sent_packets from this local sender; QUIC loss detection may occur in a later window",
                "datagram_drops and udp_queue_overflows are local application counters and are separate from QUIC sender loss",
                "cross-machine hop pairing is never guessed by timestamp; correlation_scope is local_hop_only",
                "unavailable transport fields (such as bytes_in_flight or peer send window) are null instead of 0",
            ],
            markers,
            samples,
        }
    }
}

/// Process-local handle held by a live QUIC connection task.
/// Hot-path payload/drop/stream updates are purely atomic with zero locking.
#[derive(Clone)]
pub struct QuicConnectionHandle {
    record: Arc<ConnectionRecord>,
}

impl QuicConnectionHandle {
    pub fn set_adaptive_window(&self, decision: AdaptiveWindow) {
        self.record.sampling.lock().adaptive = Some(decision);
    }

    pub fn id(&self) -> &str {
        &self.record.id
    }

    pub fn mark_handshake_ok(&self, elapsed_ms: u64) {
        self.record
            .handshake_ms
            .store(elapsed_ms, Ordering::Relaxed);
        self.record.has_handshake_ms.store(true, Ordering::Release);
        self.record.handshake_ok.store(true, Ordering::Release);
    }

    pub fn mark_auth_ok(&self, elapsed_ms: u64) {
        self.record.auth_ms.store(elapsed_ms, Ordering::Relaxed);
        self.record.has_auth_ms.store(true, Ordering::Release);
        self.record.auth_ok.store(true, Ordering::Release);
    }

    #[inline]
    pub fn mark_forward_ok(&self) {
        if !self.record.forward_ok.load(Ordering::Relaxed) {
            self.record.forward_ok.store(true, Ordering::Release);
        }
    }

    /// Record application payload bytes transferred on this local connection.
    /// `local_rx` = bytes read from peer; `local_tx` = bytes written to peer.
    #[inline]
    pub fn add_payload_bytes(&self, local_rx: u64, local_tx: u64) {
        if local_rx > 0 {
            self.record
                .local_rx_payload_bytes
                .fetch_add(local_rx, Ordering::Relaxed);
            self.mark_forward_ok();
        }
        if local_tx > 0 {
            self.record
                .local_tx_payload_bytes
                .fetch_add(local_tx, Ordering::Relaxed);
            self.mark_forward_ok();
        }
    }

    /// Enter a bidirectional stream on this connection; returns a RAII guard
    /// that decrements `active_streams` when the stream ends.
    pub fn enter_stream(&self) -> StreamGuard {
        self.record.active_streams.fetch_add(1, Ordering::Relaxed);
        self.record.total_streams.fetch_add(1, Ordering::Relaxed);
        StreamGuard {
            record: Arc::clone(&self.record),
        }
    }

    #[inline]
    pub fn set_active_udp_flows(&self, count: u32) {
        self.record.active_udp_flows.store(count, Ordering::Relaxed);
    }

    pub fn record_udp_reclaim(&self) {
        self.record.udp_reclaims.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_udp_capacity_drop(&self) {
        self.record
            .udp_capacity_drops
            .fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn record_udp_queue_overflow(&self) {
        self.record
            .udp_queue_overflows
            .fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn record_datagram_drop(&self) {
        self.record.datagram_drops.fetch_add(1, Ordering::Relaxed);
    }

    /// Record a connection event marker (e.g., `config_change`, `reconnect`).
    pub fn add_marker(&self, kind: &str, detail: &str) {
        let mut buf = self.record.sampling.lock();
        if buf.markers.len() >= 32 {
            buf.markers.pop_front();
        }
        buf.markers.push_back(QuicMarker {
            ts_ms: unix_ms(),
            kind: sanitize_node_label(kind),
            detail: detail.chars().take(120).collect(),
        });
    }

    /// Reset windowed rate baseline (for example on path/connection switch).
    pub fn reset_rate_window(&self) {
        let mut buf = self.record.sampling.lock();
        buf.baseline = RateBaseline::default();
    }

    /// Record a periodic transport sample from Quinn `ConnectionStats`.
    pub fn record_sample(&self, snapshot: TransportSnapshot) -> QuicMetricSample {
        self.record.record_sample(snapshot, Instant::now())
    }

    #[cfg(test)]
    pub(crate) fn record_sample_at(
        &self,
        snapshot: TransportSnapshot,
        now: Instant,
    ) -> QuicMetricSample {
        self.record.record_sample(snapshot, now)
    }

    /// Mark the connection closed with a sanitized reason and zero active stream counts.
    pub fn mark_closed(&self, reason: &str) {
        if self
            .record
            .closed_at_ms
            .compare_exchange(0, unix_ms(), Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            *self.record.close_reason.write() = Some(sanitize_close_reason(reason));
            *self.record.closed_instant.lock() = Some(Instant::now());
            self.record.active_streams.store(0, Ordering::Relaxed);
            self.record.active_udp_flows.store(0, Ordering::Relaxed);
        }
    }
}

/// RAII guard for tracking active streams on a QUIC connection.
pub struct StreamGuard {
    record: Arc<ConnectionRecord>,
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        let _ =
            self.record
                .active_streams
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                    Some(v.saturating_sub(1))
                });
    }
}

/// Bounded in-memory registry of active and recently closed QUIC connections.
pub struct QuicMetricsRegistry {
    next_seq: AtomicU64,
    config_version: AtomicU64,
    connections: RwLock<BTreeMap<String, Arc<ConnectionRecord>>>,
}

impl Default for QuicMetricsRegistry {
    fn default() -> Self {
        Self {
            next_seq: AtomicU64::new(1),
            config_version: AtomicU64::new(1),
            connections: RwLock::new(BTreeMap::new()),
        }
    }
}

impl QuicMetricsRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn current_config_version(&self) -> u64 {
        self.config_version.load(Ordering::Relaxed)
    }

    pub fn bump_config_version(&self) -> u64 {
        self.config_version.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Register a new QUIC connection and return its process-local anonymous handle.
    pub fn register(&self, meta: QuicConnectionMeta) -> QuicConnectionHandle {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let id = format!("qc-{seq:06}");
        let now = Instant::now();
        let record = Arc::new(ConnectionRecord {
            id: id.clone(),
            role: meta.role,
            protocol: meta.protocol,
            node: sanitize_node_label(&meta.node),
            config_version: AtomicU64::new(meta.config_version),
            congestion_control: RwLock::new(sanitize_node_label(&meta.congestion_control)),
            established_at_ms: unix_ms(),
            established_instant: now,
            closed_at_ms: AtomicU64::new(0),
            closed_instant: Mutex::new(None),
            handshake_ok: AtomicBool::new(false),
            auth_ok: AtomicBool::new(false),
            forward_ok: AtomicBool::new(false),
            handshake_ms: AtomicU64::new(0),
            has_handshake_ms: AtomicBool::new(false),
            auth_ms: AtomicU64::new(0),
            has_auth_ms: AtomicBool::new(false),
            close_reason: RwLock::new(None),
            active_streams: AtomicU32::new(0),
            total_streams: AtomicU64::new(0),
            active_udp_flows: AtomicU32::new(0),
            local_rx_payload_bytes: AtomicU64::new(0),
            local_tx_payload_bytes: AtomicU64::new(0),
            udp_queue_overflows: AtomicU64::new(0),
            udp_reclaims: AtomicU64::new(0),
            udp_capacity_drops: AtomicU64::new(0),
            datagram_drops: AtomicU64::new(0),
            sampling: Mutex::new(SamplingBuffer::new()),
        });

        let mut map = self.connections.write();
        Self::evict_locked(&mut map, now);
        map.insert(id, Arc::clone(&record));
        QuicConnectionHandle { record }
    }

    fn evict_locked(map: &mut BTreeMap<String, Arc<ConnectionRecord>>, now: Instant) {
        let retention = Duration::from_secs(CLOSED_RETENTION_SECS);
        map.retain(|_, rec| {
            let closed_at = *rec.closed_instant.lock();
            match closed_at {
                Some(t) => now.saturating_duration_since(t) < retention,
                None => true,
            }
        });
        while map.len() >= MAX_TRACKED_CONNECTIONS {
            // Prefer evicting the oldest closed connection first, then oldest active.
            let candidate = map
                .iter()
                .filter(|(_, rec)| rec.closed_at_ms.load(Ordering::Relaxed) != 0)
                .min_by_key(|(_, rec)| rec.closed_at_ms.load(Ordering::Relaxed))
                .or_else(|| map.iter().min_by_key(|(_, rec)| rec.established_at_ms))
                .map(|(k, _)| k.clone());
            match candidate {
                Some(key) => {
                    map.remove(&key);
                }
                None => break,
            }
        }
    }

    /// Release expired detail sampling buffers across all tracked connections.
    pub fn sweep_expired_leases(&self) {
        let now = Instant::now();
        let mut map = self.connections.write();
        Self::evict_locked(&mut map, now);
        for rec in map.values() {
            rec.sampling.lock().release_if_expired(now);
        }
    }

    /// Explicitly release detail sampling buffer for a connection (e.g. when UI closes detail view).
    pub fn release_detail(&self, id: &str) -> bool {
        let map = self.connections.read();
        let Some(rec) = map.get(id) else {
            return false;
        };
        let mut buf = rec.sampling.lock();
        buf.lease_until = None;
        buf.samples.clear();
        buf.samples.shrink_to_fit();
        true
    }

    /// Return a paginated, filtered snapshot of connections.
    pub fn list(
        &self,
        role: Option<QuicHopRole>,
        protocol: Option<QuicProtocol>,
        include_closed: bool,
        page: usize,
        page_size: usize,
    ) -> QuicConnectionsPage {
        let now = Instant::now();
        {
            let mut map = self.connections.write();
            Self::evict_locked(&mut map, now);
            for rec in map.values() {
                rec.sampling.lock().release_if_expired(now);
            }
        }

        let page = page.max(1);
        let page_size = page_size.clamp(1, MAX_PAGE_SIZE);

        let map = self.connections.read();
        let mut summaries: Vec<QuicConnectionSummary> = map
            .values()
            .filter(|rec| role.is_none_or(|r| rec.role == r))
            .filter(|rec| protocol.is_none_or(|p| rec.protocol == p))
            .filter(|rec| include_closed || rec.closed_at_ms.load(Ordering::Relaxed) == 0)
            .map(|rec| rec.summary())
            .collect();

        // Active connections first, then newest established first.
        summaries.sort_by(|a, b| {
            let a_closed = a.closed_at_ms.is_some();
            let b_closed = b.closed_at_ms.is_some();
            a_closed
                .cmp(&b_closed)
                .then_with(|| b.established_at_ms.cmp(&a.established_at_ms))
                .then_with(|| b.id.cmp(&a.id))
        });

        let active_count = summaries
            .iter()
            .filter(|s| s.closed_at_ms.is_none())
            .count();
        let total = summaries.len();
        let start = (page - 1).saturating_mul(page_size);
        let items = if start < total {
            summaries[start..(start + page_size).min(total)].to_vec()
        } else {
            Vec::new()
        };

        QuicConnectionsPage {
            page,
            page_size,
            total,
            active_count,
            sampling_interval_secs: SAMPLE_INTERVAL_SECS,
            retention_secs: SAMPLE_INTERVAL_SECS * MAX_SAMPLES_PER_CONNECTION as u64,
            items,
        }
    }

    /// Return detailed connection telemetry and renew its detail sampling lease.
    pub fn detail(&self, id: &str) -> Option<QuicConnectionDetail> {
        let now = Instant::now();
        let map = self.connections.read();
        map.get(id).map(|rec| rec.detail(now))
    }
}

fn parse_query_params(query: Option<&str>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(q) = query else {
        return out;
    };
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        out.insert(k.to_string(), v.to_string());
    }
    out
}

/// Handle `GET /_bifrost/api/config/vpn/quic/connections` and
/// `GET /_bifrost/api/config/vpn/quic/connections/{id}` (plus `DELETE /{id}/sampling`).
pub(crate) async fn handle_connections(
    req: Request<Incoming>,
    state: SharedAdminState,
    path: &str,
) -> Response<BoxBody> {
    let base = "/api/config/vpn/quic/connections";
    let rest = path.strip_prefix(base).unwrap_or("");
    let rest = rest.trim_matches('/');

    if rest.is_empty() {
        if req.method() != Method::GET {
            return method_not_allowed();
        }
        let params = parse_query_params(req.uri().query());
        let role = match params.get("role").map(String::as_str) {
            None | Some("") => None,
            Some("inbound") => Some(QuicHopRole::Inbound),
            Some("upstream") => Some(QuicHopRole::Upstream),
            Some(_) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "Invalid role filter; expected inbound or upstream",
                );
            }
        };
        let protocol = match params.get("protocol").map(String::as_str) {
            None | Some("") => None,
            Some(p) => match QuicProtocol::from_protocol_str(p) {
                Some(proto) => Some(proto),
                None => {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        "Invalid protocol filter; expected hysteria2 or tuic",
                    );
                }
            },
        };
        let include_closed = match params.get("include_closed").map(String::as_str) {
            None | Some("") | Some("true") | Some("1") => true,
            Some("false") | Some("0") => false,
            Some(_) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "Invalid include_closed flag; expected true or false",
                );
            }
        };
        let page = match params.get("page").map(String::as_str) {
            None | Some("") => 1,
            Some(raw) => match raw.parse::<usize>() {
                Ok(n) if n >= 1 => n,
                _ => {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        "Invalid page parameter; expected positive integer",
                    );
                }
            },
        };
        let page_size = match params.get("page_size").map(String::as_str) {
            None | Some("") => DEFAULT_PAGE_SIZE,
            Some(raw) => match raw.parse::<usize>() {
                Ok(n) if (1..=MAX_PAGE_SIZE).contains(&n) => n,
                _ => {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        "Invalid page_size parameter; expected 1..100",
                    );
                }
            },
        };
        let snapshot = state
            .quic_metrics
            .list(role, protocol, include_closed, page, page_size);
        return json_response(&snapshot);
    }

    if let Some(id) = rest.strip_suffix("/sampling") {
        if req.method() != Method::DELETE {
            return method_not_allowed();
        }
        if id.is_empty() || id.contains('/') {
            return error_response(StatusCode::BAD_REQUEST, "Invalid connection id");
        }
        if state.quic_metrics.release_detail(id) {
            return json_response(&serde_json::json!({ "id": id, "released": true }));
        }
        return error_response(StatusCode::NOT_FOUND, "QUIC connection not found");
    }

    if rest.contains('/') {
        return error_response(StatusCode::NOT_FOUND, "Unknown QUIC connections endpoint");
    }

    if req.method() != Method::GET {
        return method_not_allowed();
    }

    match state.quic_metrics.detail(rest) {
        Some(detail) => json_response(&detail),
        None => error_response(StatusCode::NOT_FOUND, "QUIC connection not found"),
    }
}

#[cfg(test)]
pub(crate) mod tests;
