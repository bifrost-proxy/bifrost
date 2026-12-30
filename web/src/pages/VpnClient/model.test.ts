import { describe, expect, it } from "vitest";
import {
  defaults,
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
});
