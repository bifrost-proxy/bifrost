export type Mode = "private" | "profile" | "smart" | "global";

export type Selection = {
  profile: string;
  mode: Mode;
  auto: boolean;
  direct: string[];
  listen_tcp: number[];
  listen_udp: number[];
  outbound_only: boolean;
};
export type Profile = {
  name: string;
  private: boolean;
  protocol: string | null;
  ip: string;
  settings: Selection | null;
};
export type NodeQuality = {
  health_score: number;
  status:
    | "healthy"
    | "degraded"
    | "poor"
    | "circuit_open"
    | "half_open"
    | "disabled"
    | string;
  ewma_rtt_ms: number | null;
  jitter_ms: number | null;
  last_rtt_ms: number | null;
  loss_rate: number;
  error_rate: number;
  probe_attempts: number;
  probe_failures: number;
  probe_timeouts: number;
  connect_attempts: number;
  connect_errors: number;
  connect_timeouts: number;
  forward_attempts: number;
  forward_errors: number;
  consecutive_failures: number;
  circuit_state: "closed" | "open" | "half_open" | string;
  cooldown_remaining_ms: number;
  trips: number;
  last_updated: number | null;
};
export type OutboundItem = {
  index: number;
  type: string;
  tag: string;
  enabled: boolean;
  members?: number[];
  selected?: number;
  selected_tag?: string;
  selection_reason?: string;
  last_switch?: number | null;
  tolerance_ms?: number;
  dwell_remaining_ms?: number;
  latency_ms: number | null;
  detour?: number | null;
  quality?: NodeQuality;
};
export type RoutingDecision = {
  timestamp: number;
  group_index: number;
  group_tag: string;
  from_index: number;
  from_tag: string;
  to_index: number;
  to_tag: string;
  reason: string;
  old_score: number;
  new_score: number;
};
export type RoutingSummary = {
  total_nodes: number;
  healthy_nodes: number;
  degraded_nodes: number;
  poor_nodes: number;
  circuit_open_nodes: number;
  half_open_nodes: number;
  disabled_nodes: number;
  avg_health_score: number | null;
  avg_rtt_ms: number | null;
};
export type BottleneckAlert = {
  code: string;
  severity: "warning" | "critical" | string;
  count: number;
};
export type MetricsSample = {
  timestamp: number;
  tun_rx_bps: number;
  tun_tx_bps: number;
  tun_rx_pps: number;
  tun_tx_pps: number;
  drops_per_sec: number;
  errors_per_sec: number;
  active_flows: number;
  tun_slow_writes_delta: number;
  avg_node_rtt_ms: number | null;
  avg_health_score: number | null;
};
export type ProtocolStat = {
  protocol: string;
  connections: number;
  active: number;
  errors: number;
  tx_bytes: number;
  rx_bytes: number;
  avg_connect_ms: number | null;
};
export type VpnDiagnostics = {
  timestamp: number;
  state: string;
  reconnects: number;
  tun: {
    rx_packets: number;
    rx_bytes: number;
    tx_packets: number;
    tx_bytes: number;
    rx_bps: number;
    tx_bps: number;
    rx_pps: number;
    tx_pps: number;
    slow_writes: number;
    avg_write_us: number;
    max_write_us: number;
    tcp_drops: number;
    udp_drops: number;
    private_drops: number;
  };
  connections: {
    active_tcp: number;
    active_udp: number;
    active_total: number;
    tcp_admitted: number;
    udp_admitted: number;
    flow_limit_hits: number;
    relay_errors: number;
    max_tcp_flows: number;
    max_udp_flows: number;
  };
  overload: {
    level: "normal" | "elevated" | "overloaded" | string;
    backpressure_drops: number;
    flow_limit_hits: number;
    relay_error_rate: number;
    tun_slow_write_ratio: number;
    tun_avg_write_us: number;
    bottlenecks: BottleneckAlert[];
  };
  protocols: ProtocolStat[];
  routing: {
    summary: RoutingSummary | null;
    outbounds: OutboundItem[];
    decisions: RoutingDecision[];
  };
  time_series: MetricsSample[];
};
export type LivePolicy = {
  refresh: {
    loading: boolean;
    pending: boolean;
    applied: number;
    last_success: number;
    failed: boolean;
    reason: string;
  };
  sets: number;
  interval_seconds?: number;
  feeds?: {
    tag: string;
    update_interval: string | null;
    http_client: string | null;
  }[];
  outbounds: OutboundItem[];
  routing_decisions?: RoutingDecision[];
  routing_summary?: RoutingSummary;
  rules: { index: number; action: string; enabled: boolean; locked: boolean }[];
};
export type ManagerState = {
  system: boolean;
  offline?: boolean;
  foreground?: boolean;
  running: boolean;
  selection: Selection | null;
  profiles: Profile[];
  error: string | null;
  status: {
    policy?: LivePolicy;
    diagnostics?: VpnDiagnostics;
    state: string;
    interface?: string;
    ip?: string;
    profile_sync?: {
      phase: string;
      active: number;
      target: number | null;
    } | null;
    handshake_age_seconds?: number | null;
    private_dns?: boolean;
    tx_bytes?: number;
    rx_bytes?: number;
    reconnects?: number;
    services?: { kind: string; ip: string; port: number }[];
    peers?: string[];
  } | null;
};
export type Notice = { type: "error" | "success"; message: string };
export type Operation =
  | { action: "save" | "connect"; settings: Selection }
  | { action: "remove" | "switch"; name: string }
  | { action: "refresh_rules" | "test_groups" }
  | { action: "set_rule" | "set_node"; index: number; enabled: boolean }
  | { action: "select_member"; group: number; member: number }
  | { action: "disconnect" | "reconnect" | "personal" }
  | { action: "setup"; settings?: Selection; connect?: boolean };

export function defaults(profile: Profile): Selection {
  return (
    profile.settings ?? {
      profile: profile.name,
      mode: profile.private ? "private" : "profile",
      auto: false,
      direct: [],
      listen_tcp: [],
      listen_udp: [],
      outbound_only: false,
    }
  );
}

export function modes(profile: Profile): Mode[] {
  const choices: Mode[] = profile.private ? ["private"] : [];
  if (profile.protocol === "direct") return ["profile"];
  if (profile.protocol) choices.push("profile", "smart", "global");
  return choices;
}

export function split(text: string) {
  return text.split(/[\s,，]+/).filter(Boolean);
}

export function ports(text: string) {
  const parts = split(text);
  if (
    parts.some(
      (value) =>
        !/^\d+$/.test(value) || Number(value) < 1 || Number(value) > 65535,
    )
  )
    return null;
  return parts.map(Number);
}

export function profileName(filename: string) {
  return filename
    .replace(/\.(bpf|json)$/i, "")
    .replace(/[^a-zA-Z0-9_-]+/g, "-")
    .slice(0, 64);
}

export function isLocal(host: string) {
  return ["localhost", "127.0.0.1", "[::1]"].includes(host);
}

export async function readProfile(file: File): Promise<string> {
  const bytes = new Uint8Array(await file.arrayBuffer());
  let binary = "";
  for (let i = 0; i < bytes.length; i += 8192) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 8192));
  }
  return btoa(binary);
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B";
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  if (bytes < 1024 * 1024 * 1024)
    return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GiB`;
}

export function formatRate(bps: number): string {
  return `${formatBytes(bps)}/s`;
}

export function formatPercent(rate: number): string {
  return `${(Math.max(0, Math.min(1, rate)) * 100).toFixed(1)}%`;
}
