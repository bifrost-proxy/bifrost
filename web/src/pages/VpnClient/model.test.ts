import { describe, expect, it } from "vitest";
import {
  defaults,
  formatBytes,
  formatPercent,
  formatRate,
  isLocal,
  modes,
  ports,
  profileName,
  readProfile,
  split,
} from "./model";

describe("VPN client", () => {
  const gateway = {
    name: "work",
    protocol: "trojan",
    ip: "",
    private: false,
    settings: null,
  };
  it("limits routing choices to profile capabilities and remembers settings", () => {
    expect(modes(gateway)).toEqual(["profile", "smart", "global"]);
    expect(modes({ ...gateway, protocol: "direct" })).toEqual(["profile"]);
    expect(defaults(gateway).mode).toBe("profile");
    const combined = { ...gateway, private: true };
    expect(defaults(combined).mode).toBe("private");
    expect(modes(combined)).toContain("global");
    expect(modes({ ...combined, protocol: null })).toEqual(["private"]);
    const saved = { ...defaults(gateway), auto: true };
    expect(defaults({ ...gateway, settings: saved })).toEqual(saved);
  });
  it("accepts valid networks and ports, rejecting bad numbers", () => {
    expect(split("192.0.2.0/24， ::1/128")).toEqual([
      "192.0.2.0/24",
      "::1/128",
    ]);
    expect(ports("1, 443，65535")).toEqual([1, 443, 65535]);
    expect(ports("")).toEqual([]);
    for (const bad of ["-1", "0", "65536", "80.1", "1e2", "abc"])
      expect(ports(bad)).toBeNull();
  });
  it("preserves profile bytes and normalizes local names", async () => {
    expect(profileName("SG Test.BPF")).toBe("SG-Test");
    expect(profileName("a".repeat(100) + ".json")).toHaveLength(64);
    const bytes = new Uint8Array(8201).fill(255);
    const file = { arrayBuffer: async () => bytes.buffer } as File;
    expect(atob(await readProfile(file))).toBe("\xff".repeat(bytes.length));
  });
  it("only offers file selection on known loopback names", () => {
    for (const name of ["localhost", "[::1]", "127.0.0.1"])
      expect(isLocal(name)).toBe(true);
    for (const name of [
      "localhost.example",
      "10.77.0.3",
      "vpn.example",
      "127.0.0.1.example",
    ])
      expect(isLocal(name)).toBe(false);
  });
  it("formats throughput, byte totals and percentages cleanly", () => {
    expect(formatBytes(-5)).toBe("0 B");
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(2048)).toBe("2.0 KiB");
    expect(formatBytes(3 * 1024 * 1024)).toBe("3.0 MiB");
    expect(formatBytes(2 * 1024 * 1024 * 1024)).toBe("2.00 GiB");
    expect(formatRate(1024)).toBe("1.0 KiB/s");
    expect(formatPercent(0.125)).toBe("12.5%");
    expect(formatPercent(2)).toBe("100.0%");
  });
});
