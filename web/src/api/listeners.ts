import { get } from "./client";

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
interface SocketInfo {
  protocol: string;
  address: string;
  port: number;
}
export const loadListeners = () => get<SocketInfo[]>("/config/vpn/listeners");
