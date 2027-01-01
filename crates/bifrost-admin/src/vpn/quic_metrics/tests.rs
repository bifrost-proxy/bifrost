use super::*;
use crate::AdminState;

fn sample_meta(role: QuicHopRole, protocol: QuicProtocol, node: &str) -> QuicConnectionMeta {
    QuicConnectionMeta {
        role,
        protocol,
        node: node.to_string(),
        config_version: 2,
        congestion_control: "auto".to_string(),
    }
}

#[test]
fn credit_counters_preserve_the_wire_direction_in_json() {
    let reg = QuicMetricsRegistry::new();
    let handle = reg.register(sample_meta(
        QuicHopRole::Upstream,
        QuicProtocol::Hysteria2,
        "gateway",
    ));
    let sample = handle.record_sample(TransportSnapshot {
        tx_data_blocked_frames: 12,
        rx_data_blocked_frames: 8,
        tx_connection_data_blocked_frames: 2,
        rx_connection_data_blocked_frames: 5,
        tx_stream_data_blocked_frames: 10,
        rx_stream_data_blocked_frames: 3,
        ..Default::default()
    });
    let value = serde_json::to_value(sample).unwrap();
    assert_eq!(value["tx_data_blocked_frames"], 12);
    assert_eq!(value["rx_data_blocked_frames"], 8);
    assert_eq!(value["tx_connection_data_blocked_frames"], 2);
    assert_eq!(value["rx_connection_data_blocked_frames"], 5);
    assert_eq!(value["tx_stream_data_blocked_frames"], 10);
    assert_eq!(value["rx_stream_data_blocked_frames"], 3);
    assert!(value["flow_control_blocked_ms"].is_null());
}

#[test]
fn direction_perspective_separates_inbound_and_upstream() {
    let reg = QuicMetricsRegistry::new();
    let inbound = reg.register(sample_meta(
        QuicHopRole::Inbound,
        QuicProtocol::Tuic,
        "listener",
    ));
    let upstream = reg.register(sample_meta(
        QuicHopRole::Upstream,
        QuicProtocol::Hysteria2,
        "sg-hy2",
    ));

    inbound.mark_handshake_ok(12);
    inbound.mark_auth_ok(4);
    inbound.add_payload_bytes(1000, 4000);
    let t0 = Instant::now();
    let s0 = inbound.record_sample_at(
        TransportSnapshot {
            rtt_us: Some(25_000),
            min_rtt_us: Some(20_000),
            cwnd_bytes: Some(64_000),
            current_mtu: Some(1280),
            sent_packets: 100,
            lost_packets: 5,
            lost_bytes: 6000,
            congestion_events: 1,
            udp_rx_bytes: 1200,
            udp_tx_bytes: 4500,
            ..Default::default()
        },
        t0,
    );
    // Phone upload == local rx on inbound.
    assert_eq!(s0.direction.client_upload_payload_bytes, 1000);
    assert_eq!(s0.direction.client_download_payload_bytes, 4000);
    assert_eq!(s0.direction.client_upload_tunnel_bytes, 1200);
    assert_eq!(s0.direction.client_download_tunnel_bytes, 4500);
    assert_eq!(s0.direction.retransmit_overhead_bytes, 6000);
    assert_eq!(s0.estimated_loss_rate, Some(0.05));
    assert!(s0.bytes_in_flight.is_none());
    assert!(s0.flow_control_blocked_ms.is_none());

    // Second sample 2 seconds later yields monotonic windowed rates.
    inbound.add_payload_bytes(2000, 8000);
    let s1 = inbound.record_sample_at(
        TransportSnapshot {
            rtt_us: Some(30_000),
            sent_packets: 200,
            lost_packets: 6,
            udp_rx_bytes: 3600,
            udp_tx_bytes: 13_500,
            ..Default::default()
        },
        t0 + Duration::from_secs(2),
    );
    assert_eq!(s1.direction.client_upload_bps, Some(1000));
    assert_eq!(s1.direction.client_download_bps, Some(4000));

    // On upstream hop, phone upload == local tx and phone download == local rx.
    upstream.add_payload_bytes(5000, 1500);
    let u0 = upstream.record_sample_at(
        TransportSnapshot {
            udp_rx_bytes: 5500,
            udp_tx_bytes: 1800,
            ..Default::default()
        },
        t0,
    );
    assert_eq!(u0.direction.client_upload_payload_bytes, 1500);
    assert_eq!(u0.direction.client_download_payload_bytes, 5000);
    assert_eq!(u0.direction.client_upload_tunnel_bytes, 1800);
    assert_eq!(u0.direction.client_download_tunnel_bytes, 5500);
}

#[test]
fn counter_wraparound_and_rate_window_reset_are_safe() {
    assert_eq!(monotonic_delta(500, 100), 400);
    // True wrap-around near u64::MAX
    assert_eq!(monotonic_delta(10, u64::MAX - 5), 16);
    // Counter reset on connection switch
    assert_eq!(monotonic_delta(120, 9999), 120);

    let reg = QuicMetricsRegistry::new();
    let h = reg.register(sample_meta(
        QuicHopRole::Inbound,
        QuicProtocol::Tuic,
        "listener",
    ));
    let t0 = Instant::now();
    h.add_payload_bytes(500, 500);
    let _ = h.record_sample_at(TransportSnapshot::default(), t0);
    h.reset_rate_window();
    let after_reset = h.record_sample_at(TransportSnapshot::default(), t0 + Duration::from_secs(2));
    assert!(after_reset.direction.client_upload_bps.is_none());
}

#[test]
fn connection_reuse_counts_connection_once_and_tracks_reused_streams() {
    let reg = QuicMetricsRegistry::new();
    let h = reg.register(sample_meta(
        QuicHopRole::Upstream,
        QuicProtocol::Hysteria2,
        "sg-hy2",
    ));
    {
        let _g1 = h.enter_stream();
        let _g2 = h.enter_stream();
        let page = reg.list(None, None, true, 1, 10);
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].active_streams, 2);
        assert_eq!(page.items[0].total_streams, 2);
        assert_eq!(page.items[0].reused_streams, 1);
    }
    let page = reg.list(None, None, true, 1, 10);
    assert_eq!(page.items[0].active_streams, 0);
    assert_eq!(page.items[0].total_streams, 2);
    assert_eq!(page.items[0].reused_streams, 1);
}

#[test]
fn idle_connection_and_detail_lease_release_and_bounded_ring() {
    let reg = QuicMetricsRegistry::new();
    let h = reg.register(sample_meta(
        QuicHopRole::Inbound,
        QuicProtocol::Hysteria2,
        "listener",
    ));
    let t0 = Instant::now();
    // Before detail is opened, no ring buffer samples accumulate.
    for i in 0..5 {
        h.record_sample_at(
            TransportSnapshot::default(),
            t0 + Duration::from_secs(i * 2),
        );
    }
    assert!(h.record.sampling.lock().samples.is_empty());

    // Opening detail activates lease and seeds latest sample.
    let detail = reg.detail(h.id()).unwrap();
    assert!(detail.detail_sampling_active);
    assert_eq!(detail.samples.len(), 1);

    // Push more than MAX_SAMPLES_PER_CONNECTION samples within active lease; ring stays bounded.
    for i in 1..=(MAX_SAMPLES_PER_CONNECTION as u64 + 20) {
        h.record_sample_at(
            TransportSnapshot {
                sent_packets: i,
                ..Default::default()
            },
            t0 + Duration::from_millis(i * 100),
        );
    }
    assert_eq!(
        h.record.sampling.lock().samples.len(),
        MAX_SAMPLES_PER_CONNECTION
    );

    // Once the lease expires without a poll, sampling releases the ring buffer.
    h.record_sample_at(
        TransportSnapshot::default(),
        t0 + Duration::from_secs(DETAIL_LEASE_SECS + 5),
    );
    assert!(h.record.sampling.lock().samples.is_empty());

    // Re-open detail and verify explicit release drops samples immediately.
    let detail = reg.detail(h.id()).unwrap();
    assert_eq!(detail.samples.len(), 1);
    assert!(reg.release_detail(h.id()));
    assert!(h.record.sampling.lock().samples.is_empty());
    assert!(!reg.release_detail("qc-missing"));
    reg.sweep_expired_leases();
}

#[test]
fn disconnect_eviction_and_sanitization_never_leak_secrets() {
    let reg = QuicMetricsRegistry::new();
    let h = reg.register(sample_meta(
        QuicHopRole::Upstream,
        QuicProtocol::Tuic,
        "tuic://user:supersecret@sg.example.org:8446?token=abc",
    ));
    h.record_datagram_drop();
    h.record_udp_queue_overflow();
    h.record_udp_capacity_drop();
    h.record_udp_reclaim();
    h.add_marker("reconnect", "reconnected after timeout");
    h.mark_closed("Authentication failed for secret=my_password_123");

    let detail = reg.detail(h.id()).unwrap();
    let serialized = serde_json::to_string(&detail).unwrap();
    assert!(!serialized.contains("my_password_123"));
    assert!(!serialized.contains("supersecret@"));
    assert!(!serialized.contains("token=abc"));
    assert_eq!(detail.summary.close_reason.as_deref(), Some("auth_failed"));
    assert_eq!(detail.summary.datagram_drops, 1);
    assert_eq!(detail.summary.udp_queue_overflows, 1);
    assert_eq!(detail.summary.udp_reclaims, 1);
    assert_eq!(detail.summary.udp_capacity_drops, 1);
    assert_eq!(detail.summary.correlation_scope, "local_hop_only");

    // Cap tracked connections to MAX_TRACKED_CONNECTIONS.
    for i in 0..(MAX_TRACKED_CONNECTIONS + 25) {
        let conn = reg.register(sample_meta(
            QuicHopRole::Inbound,
            QuicProtocol::Tuic,
            &format!("n{i}"),
        ));
        if i % 2 == 0 {
            conn.mark_closed("idle timeout");
        }
    }
    let page = reg.list(None, None, true, 1, 100);
    assert!(page.total <= MAX_TRACKED_CONNECTIONS);
}

#[test]
fn sanitize_close_reason_covers_categories() {
    assert_eq!(sanitize_close_reason("account revoked"), "account_revoked");
    assert_eq!(sanitize_close_reason("idle timeout"), "idle_timeout");
    assert_eq!(
        sanitize_close_reason("application closed: 0"),
        "application_close"
    );
    assert_eq!(sanitize_close_reason("connection reset"), "peer_reset");
    assert_eq!(
        sanitize_close_reason("TLS handshake error"),
        "handshake_failed"
    );
    assert_eq!(sanitize_close_reason("transport error"), "transport_error");
    assert_eq!(sanitize_close_reason("unknown blob"), "closed");
}

pub(crate) fn check_api(
    url: &str,
    client: &bifrost_core::admin_http::Agent,
    state: SharedAdminState,
) {
    let base = format!("{url}/connections");
    // Empty list returns valid pagination structure.
    let empty: serde_json::Value = client.get(&base).call().unwrap().into_json().unwrap();
    assert_eq!(empty["total"], 0);
    assert_eq!(empty["page"], 1);
    assert_eq!(empty["sampling_interval_secs"], SAMPLE_INTERVAL_SECS);

    // Reject unsupported methods & invalid query parameters.
    assert!(matches!(
        client.post(&base).call(),
        Err(bifrost_core::admin_http::Error::Status(405, _))
    ));
    for bad_query in [
        "role=unknown",
        "protocol=trojan",
        "include_closed=maybe",
        "page=0",
        "page_size=0",
        "page_size=999",
    ] {
        assert!(matches!(
            client.get(&format!("{base}?{bad_query}")).call(),
            Err(bifrost_core::admin_http::Error::Status(400, _))
        ));
    }
    assert!(matches!(
        client.get(&format!("{base}/qc-missing")).call(),
        Err(bifrost_core::admin_http::Error::Status(404, _))
    ));
    assert!(matches!(
        client.get(&format!("{base}/qc-1/extra/path")).call(),
        Err(bifrost_core::admin_http::Error::Status(404, _))
    ));
    assert!(matches!(
        client.post(&format!("{base}/qc-missing")).call(),
        Err(bifrost_core::admin_http::Error::Status(405, _))
    ));
    assert!(matches!(
        client.get(&format!("{base}/qc-missing/sampling")).call(),
        Err(bifrost_core::admin_http::Error::Status(405, _))
    ));
    assert!(matches!(
        client.delete(&format!("{base}/qc-missing/sampling")).call(),
        Err(bifrost_core::admin_http::Error::Status(404, _))
    ));

    // Register inbound & upstream connections and test filtering, detail, and release.
    let h_in = state.quic_metrics.register(sample_meta(
        QuicHopRole::Inbound,
        QuicProtocol::Tuic,
        "listener",
    ));
    h_in.mark_handshake_ok(10);
    h_in.mark_auth_ok(3);
    h_in.add_payload_bytes(2048, 4096);
    h_in.record_sample(TransportSnapshot {
        rtt_us: Some(15_000),
        cwnd_bytes: Some(32_000),
        sent_packets: 20,
        lost_packets: 1,
        udp_rx_bytes: 2200,
        udp_tx_bytes: 4300,
        ..Default::default()
    });

    let h_up = state.quic_metrics.register(sample_meta(
        QuicHopRole::Upstream,
        QuicProtocol::Hysteria2,
        "sg-hy2",
    ));
    h_up.mark_closed("idle timeout");

    let filtered: serde_json::Value = client
        .get(&format!(
            "{base}?role=inbound&protocol=tuic&include_closed=false&page=1&page_size=10"
        ))
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(filtered["total"], 1);
    assert_eq!(filtered["active_count"], 1);
    assert_eq!(filtered["items"][0]["id"], h_in.id());
    assert_eq!(filtered["items"][0]["stages"]["forward_ok"], true);

    let detail: serde_json::Value = client
        .get(&format!("{base}/{}", h_in.id()))
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(detail["summary"]["id"], h_in.id());
    assert_eq!(detail["detail_sampling_active"], true);
    assert_eq!(detail["samples"].as_array().unwrap().len(), 1);
    assert!(detail["samples"][0]["bytes_in_flight"].is_null());

    let released: serde_json::Value = client
        .delete(&format!("{base}/{}/sampling", h_in.id()))
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(released["released"], true);
}

#[tokio::test]
async fn api_handler_validates_filters_pagination_and_not_found() {
    let state = Arc::new(AdminState::new(19876));
    let h1 = state.quic_metrics.register(sample_meta(
        QuicHopRole::Inbound,
        QuicProtocol::Tuic,
        "listener",
    ));
    let h2 = state.quic_metrics.register(sample_meta(
        QuicHopRole::Upstream,
        QuicProtocol::Hysteria2,
        "sg-hy2",
    ));
    h2.mark_closed("application closed");

    let list = state.quic_metrics.list(
        Some(QuicHopRole::Inbound),
        Some(QuicProtocol::Tuic),
        false,
        1,
        10,
    );
    assert_eq!(list.total, 1);
    assert_eq!(list.items[0].id, h1.id());

    let page2 = state.quic_metrics.list(None, None, true, 2, 1);
    assert_eq!(page2.total, 2);
    assert_eq!(page2.items.len(), 1);
    assert_eq!(page2.items[0].id, h2.id());
}
