import { get, post } from "./client";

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
