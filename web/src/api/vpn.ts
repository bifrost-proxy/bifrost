import { get, put } from "./client";
export const listeners = [
  ["https_port", "HTTPS", "TCP"],
  ["ss_port", "Shadowsocks", "TCP + UDP"],
  ["trojan_port", "Trojan", "TCP"],
  ["hysteria2_port", "Hysteria 2", "UDP"],
  ["tuic_port", "TUIC", "UDP"],
  ["wireguard_port", "WireGuard", "UDP"],
] as const;
export type Ports = Record<(typeof listeners)[number][0], number>;
export type Settings = { mode: "vpn" | "https" | null; ports: Ports };
export const loadPorts = (signal: AbortSignal) =>
  get<Settings>("/config/vpn", { signal });
export const applyPorts = (expected: Ports, ports: Ports) =>
  put<Settings>("/config/vpn", { expected, ports });

export function validPorts(mode: Settings["mode"], ports: Ports) {
  const used = new Set<string>();
  for (const [key, , protocol] of listeners) {
    if (mode === "https" && key !== "https_port") continue;
    const value = ports[key];
    if (!Number.isInteger(value) || value < 1 || value > 65535) return false;
    for (const network of protocol.split(" + ")) {
      const id = network + value;
      if (used.has(id)) return false;
      used.add(id);
    }
  }
  return true;
}
