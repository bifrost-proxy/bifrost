import { describe, expect, it } from "vitest";
import { adaptiveReason, buildSanitizedExport } from "./QuicConnectionsPanel";
import type { QuicConnectionDetail } from "../../../api/listeners";

describe("QuicConnectionsPanel sanitized export", () => {
  const sampleDetail: QuicConnectionDetail = {
    summary: {
      id: "qc-000001",
      role: "inbound",
      protocol: "tuic",
      node: "listener",
      correlation_scope: "local_hop_only",
      established_at_ms: 1700000000000,
      closed_at_ms: null,
      config_version: 1,
      congestion_control: "auto",
      state: "forwarding",
      stages: { handshake_ok: true, auth_ok: true, forward_ok: true },
      handshake_ms: 11,
      auth_ms: 3,
      close_reason: null,
      active_streams: 1,
      total_streams: 4,
      reused_streams: 3,
      active_udp_flows: 1,
      udp_queue_overflows: 0,
      udp_reclaims: 42,
      udp_capacity_drops: 2,
      datagram_drops: 0,
      latest: {
        ts_ms: 1700000002000,
        elapsed_ms: 2000,
        rtt_ms: 22.4,
        min_rtt_ms: 18.1,
        cwnd_bytes: 65536,
        current_mtu: 1280,
        bytes_in_flight: null,
        flow_control_blocked_ms: null,
        recovery_events: null,
        sent_packets: 100,
        lost_packets: 2,
        estimated_loss_rate: 0.02,
        congestion_events: 1,
        active_streams: 1,
        active_udp_flows: 1,
        udp_queue_overflows: 0,
        udp_reclaims: 42,
        udp_capacity_drops: 2,
        datagram_drops: 0,
        tx_data_blocked_frames: 0,
        rx_data_blocked_frames: 0,
        direction: {
          local_rx_payload_bytes: 1024,
          local_tx_payload_bytes: 4096,
          local_rx_tunnel_bytes: 1200,
          local_tx_tunnel_bytes: 4500,
          client_upload_payload_bytes: 1024,
          client_download_payload_bytes: 4096,
          client_upload_tunnel_bytes: 1200,
          client_download_tunnel_bytes: 4500,
          retransmit_overhead_bytes: 2400,
          client_upload_bps: 512,
          client_download_bps: 2048,
          local_rx_tunnel_bps: 600,
          local_tx_tunnel_bps: 2250,
        },
      },
    },
    sample_interval_secs: 2,
    retention_secs: 300,
    detail_sampling_active: true,
    notes: [],
    markers: [],
    samples: [],
  };

  it("localizes decisions and handles newer server reasons", () => {
    expect(adaptiveReason("rollback", (_, zh) => zh)).toContain("回退");
    expect(adaptiveReason("pressure", (en) => en)).toContain("loss");
    expect(adaptiveReason("new", (en) => en)).toBe("Unknown");
  });

  it("produces sanitized export payload preserving null unavailable fields", () => {
    const exported = buildSanitizedExport(sampleDetail, null);
    expect(exported.sanitized).toBe(true);
    expect(exported.primary.summary.id).toBe("qc-000001");
    expect(exported.primary.summary.latest?.bytes_in_flight).toBeNull();
    expect(exported.primary.summary.latest?.flow_control_blocked_ms).toBeNull();
    expect(exported.primary.summary.udp_reclaims).toBe(42);
    expect(exported.primary.summary.udp_capacity_drops).toBe(2);
    expect(exported.compare).toBeNull();
  });
});
