import { renderToStaticMarkup } from "react-dom/server";
import { it, expect, vi } from "vitest";
import VpnClient from "./index";
import LiveRules from "./LiveRules";
import PerformanceCenter from "./PerformanceCenter";
import type { LivePolicy, VpnDiagnostics } from "./model";

it("never offers upload or system authorization on a remote admin page", () => {
  vi.stubGlobal("location", { hostname: "gateway.example.org" });
  try {
    const html = renderToStaticMarkup(<VpnClient />);
    expect(html).toContain('data-testid="vpn-remote"');
    expect(html).not.toContain('type="file"');
    expect(html).not.toContain('data-testid="vpn-setup"');
  } finally {
    vi.unstubAllGlobals();
  }
});

it("shows live selection, health and an unsuccessful refresh without a credential", () => {
  const data: LivePolicy = {
    refresh: {
      loading: false,
      pending: false,
      failed: true,
      reason: "manual",
      last_success: 1200,
      applied: 7,
    },
    sets: 1,
    interval_seconds: 900,
    feeds: [{ tag: "regional", http_client: "test", update_interval: "1h" }],
    outbounds: [
      {
        index: 0,
        type: "trojan",
        tag: "entry-test",
        latency_ms: 12,
        enabled: true,
        quality: {
          health_score: 95,
          status: "healthy",
          ewma_rtt_ms: 12.4,
          jitter_ms: 1.5,
          last_rtt_ms: 12,
          loss_rate: 0,
          error_rate: 0,
          probe_attempts: 4,
          probe_failures: 0,
          probe_timeouts: 0,
          connect_attempts: 10,
          connect_errors: 0,
          connect_timeouts: 0,
          forward_attempts: 10,
          forward_errors: 0,
          consecutive_failures: 0,
          circuit_state: "closed",
          cooldown_remaining_ms: 0,
          trips: 0,
          last_updated: 1200,
        },
      },
      {
        index: 1,
        type: "selector",
        tag: "pool-test",
        latency_ms: null,
        enabled: true,
        selected: 0,
        members: [0],
      },
      {
        index: 2,
        type: "urltest",
        tag: "smart-pool",
        latency_ms: null,
        enabled: true,
        selected: 0,
        selected_tag: "entry-test",
        selection_reason: "failover_circuit_open",
        members: [0],
      },
    ],
    rules: [{ index: 0, action: "Reject", enabled: true, locked: true }],
  };
  const html = renderToStaticMarkup(
    <LiveRules busy={false} submit={() => {}} data={data} />,
  );
  expect(html).toContain("pool-test");
  expect(html).toContain("12.4 ms");
  expect(html).toContain("95");
  expect(html).toContain("v7");
  expect(html).toContain("900 s");
  expect(html).toContain("ant-alert-warning");
  expect(html).not.toContain("password");
});

it("renders the Performance Observability Center with bottlenecks, trends and smart-routing telemetry", () => {
  const diagnostics: VpnDiagnostics = {
    timestamp: 1700000100,
    state: "connected",
    reconnects: 1,
    tun: {
      rx_packets: 1200,
      rx_bytes: 1048576,
      tx_packets: 1100,
      tx_bytes: 2097152,
      rx_bps: 65536,
      tx_bps: 131072,
      rx_pps: 80,
      tx_pps: 95,
      slow_writes: 12,
      avg_write_us: 420,
      max_write_us: 3200,
      tcp_drops: 5,
      udp_drops: 3,
      private_drops: 1,
    },
    connections: {
      active_tcp: 24,
      active_udp: 6,
      active_total: 30,
      tcp_admitted: 300,
      udp_admitted: 50,
      flow_limit_hits: 2,
      relay_errors: 4,
      max_tcp_flows: 1024,
      max_udp_flows: 1024,
    },
    overload: {
      level: "elevated",
      backpressure_drops: 9,
      flow_limit_hits: 2,
      relay_error_rate: 0.0114,
      tun_slow_write_ratio: 0.0109,
      tun_avg_write_us: 420,
      bottlenecks: [
        { code: "tun_backpressure", severity: "warning", count: 9 },
        { code: "node_circuit_open", severity: "warning", count: 1 },
      ],
    },
    protocols: [
      {
        protocol: "hysteria2",
        connections: 120,
        active: 14,
        errors: 1,
        tx_bytes: 512000,
        rx_bytes: 1024000,
        avg_connect_ms: 32.5,
      },
    ],
    routing: {
      summary: {
        total_nodes: 2,
        healthy_nodes: 1,
        degraded_nodes: 0,
        poor_nodes: 0,
        circuit_open_nodes: 1,
        half_open_nodes: 0,
        disabled_nodes: 0,
        avg_health_score: 46,
        avg_rtt_ms: 38.2,
      },
      outbounds: [
        {
          index: 0,
          type: "hysteria2",
          tag: "sg-primary",
          enabled: true,
          latency_ms: 38,
          quality: {
            health_score: 92,
            status: "healthy",
            ewma_rtt_ms: 38.2,
            jitter_ms: 4.1,
            last_rtt_ms: 38,
            loss_rate: 0,
            error_rate: 0.01,
            probe_attempts: 5,
            probe_failures: 0,
            probe_timeouts: 0,
            connect_attempts: 40,
            connect_errors: 0,
            connect_timeouts: 0,
            forward_attempts: 40,
            forward_errors: 0,
            consecutive_failures: 0,
            circuit_state: "closed",
            cooldown_remaining_ms: 0,
            trips: 0,
            last_updated: 1700000100,
          },
        },
        {
          index: 1,
          type: "trojan",
          tag: "jp-backup",
          enabled: true,
          latency_ms: null,
          quality: {
            health_score: 0,
            status: "circuit_open",
            ewma_rtt_ms: 410.5,
            jitter_ms: 85.0,
            last_rtt_ms: 420,
            loss_rate: 0.6,
            error_rate: 0.5,
            probe_attempts: 4,
            probe_failures: 3,
            probe_timeouts: 2,
            connect_attempts: 10,
            connect_errors: 5,
            connect_timeouts: 3,
            forward_attempts: 8,
            forward_errors: 3,
            consecutive_failures: 3,
            circuit_state: "open",
            cooldown_remaining_ms: 14000,
            trips: 1,
            last_updated: 1700000100,
          },
        },
        {
          index: 2,
          type: "urltest",
          tag: "auto",
          enabled: true,
          latency_ms: null,
          selected: 0,
          selected_tag: "sg-primary",
          selection_reason: "failover_circuit_open",
          dwell_remaining_ms: 18000,
          members: [0, 1],
        },
      ],
      decisions: [
        {
          timestamp: 1700000090,
          group_index: 2,
          group_tag: "auto",
          from_index: 1,
          from_tag: "jp-backup",
          to_index: 0,
          to_tag: "sg-primary",
          reason: "failover_circuit_open",
          old_score: 0,
          new_score: 92,
        },
      ],
    },
    time_series: [
      {
        timestamp: 1700000099,
        tun_rx_bps: 32768,
        tun_tx_bps: 65536,
        tun_rx_pps: 40,
        tun_tx_pps: 50,
        drops_per_sec: 1,
        errors_per_sec: 0,
        active_flows: 22,
        tun_slow_writes_delta: 0,
        avg_node_rtt_ms: 42.0,
        avg_health_score: 50,
      },
      {
        timestamp: 1700000100,
        tun_rx_bps: 65536,
        tun_tx_bps: 131072,
        tun_rx_pps: 80,
        tun_tx_pps: 95,
        drops_per_sec: 3,
        errors_per_sec: 1,
        active_flows: 30,
        tun_slow_writes_delta: 2,
        avg_node_rtt_ms: 38.2,
        avg_health_score: 46,
      },
    ],
  };

  const html = renderToStaticMarkup(
    <PerformanceCenter diagnostics={diagnostics} busy={false} submit={() => {}} />,
  );
  expect(html).toContain('data-testid="vpn-performance-center"');
  expect(html).toContain('data-testid="vpn-bottlenecks"');
  expect(html).toContain("64.0 KiB/s");
  expect(html).toContain("128.0 KiB/s");
  expect(html).toContain("24 / 6");
  expect(html).toContain("420 / 3200 µs");
  expect(html).toContain("46/100");
  expect(html).toContain("<svg");
  expect(html).toContain("38.2 ms");
});
