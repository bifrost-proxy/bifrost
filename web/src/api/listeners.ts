import { del, get, post, put } from "./client";

export const protocols: Record<string, string> = {
  https: "HTTPS",
  tuic: "TUIC",
  hysteria2: "Hysteria 2",
  wireguard: "WireGuard",
  trojan: "Trojan",
  ss: "Shadowsocks",
};
export const transport: Record<string, string> = {
  https: "TLS / TCP",
  tuic: "QUIC / UDP",
  hysteria2: "QUIC / UDP",
  wireguard: "UDP",
  trojan: "TLS / TCP",
  ss: "TCP + UDP",
};
export interface SocketInfo {
  protocol: string;
  address: string;
  port: number;
}
export interface ManagedListenerItem {
  protocol: string;
  port: number;
  enabled: boolean;
  listening: boolean;
  address: string | null;
  env_override: boolean;
}
export interface ManagedListenersState {
  manageable: boolean;
  bind: string;
  main_port: number;
  main_port_editable: boolean;
  listeners: ManagedListenerItem[];
}
export interface UpdateManagedListenerRequest {
  protocol: string;
  enabled?: boolean;
  port?: number;
}
export interface UpdateMainPortResponse {
  expected_port: number;
  actual_port: number;
}
export const loadListeners = () => get<SocketInfo[]>("/config/vpn/listeners");

export type CheckLayer =
  | { status: "passed"; elapsed_ms: number }
  | { status: "failed" | "timeout" | "unknown" };

export const checkSteps = ["client", "quic_tls", "auth", "tcp", "udp"] as const;
export type CheckResults = Record<(typeof checkSteps)[number], CheckLayer> & {
  reason?: "no_loopback" | "no_test_account" | "unavailable";
};
interface CheckResponse extends SocketInfo {
  scope: "loopback";
  listening: boolean;
  layers: CheckResults;
}

export async function diagnose(socket: SocketInfo, signal: AbortSignal) {
  const reply = await post<CheckResponse>(
    "/config/vpn/quic/diagnose",
    { protocol: socket.protocol },
    { signal, timeout: 13000 },
  );
  if (
    !reply.listening ||
    reply.scope !== "loopback" ||
    reply.protocol !== socket.protocol ||
    reply.address !== socket.address ||
    reply.port !== socket.port
  ) {
    throw new Error("Listener changed");
  }
  return reply.layers;
}
export const loadManagedListeners = () =>
  get<ManagedListenersState>("/config/vpn/listeners/manage");
export const updateManagedListener = (payload: UpdateManagedListenerRequest) =>
  put<ManagedListenersState>("/config/vpn/listeners/manage", payload);
export const updateMainServerPort = (port: number) =>
  put<UpdateMainPortResponse>("/config/server", { port });

export type QuicHopRole = "inbound" | "upstream";
export type QuicProtocolName = "hysteria2" | "tuic";
export type QuicConnectionState =
  | "handshaking"
  | "authenticated"
  | "forwarding"
  | "closed";

export interface QuicStageStatus {
  handshake_ok: boolean;
  auth_ok: boolean;
  forward_ok: boolean;
}

export interface QuicDirectionMetrics {
  local_rx_payload_bytes: number;
  local_tx_payload_bytes: number;
  local_rx_tunnel_bytes: number;
  local_tx_tunnel_bytes: number;
  client_upload_payload_bytes: number;
  client_download_payload_bytes: number;
  client_upload_tunnel_bytes: number;
  client_download_tunnel_bytes: number;
  retransmit_overhead_bytes: number;
  client_upload_bps: number | null;
  client_download_bps: number | null;
  local_rx_tunnel_bps: number | null;
  local_tx_tunnel_bps: number | null;
}

export interface QuicMetricSample {
  adaptive?: {
    reason: string;
    previous_bytes: number;
    window_bytes: number;
    before_bytes_sec: number;
    after_bytes_sec: number | null;
    rollbacks: number;
  };
  ts_ms: number;
  elapsed_ms: number;
  rtt_ms: number | null;
  min_rtt_ms: number | null;
  cwnd_bytes: number | null;
  current_mtu: number | null;
  bytes_in_flight: number | null;
  flow_control_blocked_ms: number | null;
  recovery_events: number | null;
  sent_packets: number;
  lost_packets: number;
  estimated_loss_rate: number | null;
  congestion_events: number;
  active_streams: number;
  active_udp_flows: number;
  udp_queue_overflows: number;
  udp_capacity_drops?: number;
  udp_reclaims?: number;
  datagram_drops: number;
  tx_data_blocked_frames: number;
  rx_data_blocked_frames: number;
  direction: QuicDirectionMetrics;
}

export interface QuicMarker {
  ts_ms: number;
  kind: string;
  detail: string;
}

export interface QuicConnectionSummary {
  id: string;
  role: QuicHopRole;
  protocol: QuicProtocolName;
  node: string;
  correlation_scope: string;
  established_at_ms: number;
  closed_at_ms: number | null;
  config_version: number;
  congestion_control: string;
  state: QuicConnectionState;
  stages: QuicStageStatus;
  handshake_ms: number | null;
  auth_ms: number | null;
  close_reason: string | null;
  active_streams: number;
  total_streams: number;
  reused_streams: number;
  active_udp_flows: number;
  udp_queue_overflows: number;
  udp_capacity_drops?: number;
  udp_reclaims?: number;
  datagram_drops: number;
  latest: QuicMetricSample | null;
}

export interface QuicConnectionsPage {
  page: number;
  page_size: number;
  total: number;
  active_count: number;
  sampling_interval_secs: number;
  retention_secs: number;
  items: QuicConnectionSummary[];
}

export interface QuicConnectionDetail {
  summary: QuicConnectionSummary;
  sample_interval_secs: number;
  retention_secs: number;
  detail_sampling_active: boolean;
  notes: string[];
  markers: QuicMarker[];
  samples: QuicMetricSample[];
}

export interface LoadQuicConnectionsParams {
  role?: QuicHopRole;
  protocol?: QuicProtocolName;
  include_closed?: boolean;
  page?: number;
  page_size?: number;
}

export function loadQuicConnections(
  params: LoadQuicConnectionsParams = {},
  signal?: AbortSignal,
) {
  const qs = new URLSearchParams();
  if (params.role) qs.set("role", params.role);
  if (params.protocol) qs.set("protocol", params.protocol);
  if (params.include_closed !== undefined) {
    qs.set("include_closed", String(params.include_closed));
  }
  if (params.page !== undefined) qs.set("page", String(params.page));
  if (params.page_size !== undefined) {
    qs.set("page_size", String(params.page_size));
  }
  const suffix = qs.toString() ? `?${qs.toString()}` : "";
  return get<QuicConnectionsPage>(`/config/vpn/quic/connections${suffix}`, {
    signal,
  });
}

export function loadQuicConnectionDetail(id: string, signal?: AbortSignal) {
  return get<QuicConnectionDetail>(
    `/config/vpn/quic/connections/${encodeURIComponent(id)}`,
    { signal },
  );
}

export function releaseQuicConnectionSampling(id: string) {
  return del<{ id: string; released: boolean }>(
    `/config/vpn/quic/connections/${encodeURIComponent(id)}/sampling`,
  );
}
