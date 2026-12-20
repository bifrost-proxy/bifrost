import { describe, expect, it } from "vitest";
import { validPorts } from "./vpn";
const ports = {
  https_port: 8443,
  ss_port: 8388,
  trojan_port: 8444,
  tuic_port: 8443,
  hysteria2_port: 8444,
  wireguard_port: 51820,
};
describe("managed ports", () => {
  it("permits sharing between TCP and UDP", () =>
    expect(validPorts("vpn", ports)).toBe(true));
  it("checks both SS transports", () => {
    for (const key of [
      "trojan_port",
      "https_port",
      "tuic_port",
      "hysteria2_port",
      "wireguard_port",
    ])
      expect(validPorts("vpn", { ...ports, [key]: 8388 })).toBe(false);
  });
  it("limits active listeners and rejects invalid input", () => {
    expect(validPorts("https", { ...ports, https_port: 8388 })).toBe(true);
    for (const value of [0, 1.2, 65536])
      expect(validPorts("https", { ...ports, https_port: value })).toBe(false);
  });
});
