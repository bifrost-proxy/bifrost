import { describe, expect, it } from "vitest";
import { allowedSources, parseServices } from "./serviceRules";

describe("private service configuration", () => {
  it("accepts named services and explicit clear", () => {
    expect(parseServices(" ")).toEqual([]);
    expect(parseServices("http:tcp:8080\nsill:tcp:7455, dns:udp:53")).toEqual([
      { service: "http", transport: "tcp", port: 8080 },
      { service: "sill", transport: "tcp", port: 7455 },
      { service: "dns", transport: "udp", port: 53 },
    ]);
    for (const raw of [
      "-http:tcp:80",
      "x:tcp:0",
      "s:udp:65536",
      "x:tcp:1 x:tcp:2",
      "_http:tcp:80",
      "x:ftp:21",
      Array.from({ length: 9 }, (_, i) => "s" + i + ":tcp:80").join(" "),
    ])
      expect(parseServices(raw)).toBeUndefined();
  });
  it("shows exact directional grants, including mutual groups", () => {
    const policy = {
      effective: true,
      rules: [
        { from: "phone", to: "mac", tcp: [80], udp: [] },
        { from: "mac", to: "pc", tcp: [80], udp: [] },
      ],
      groups: [
        {
          id: "g",
          members: ["mac", "pad", "phone"],
          mutual: true,
          tcp: [80],
          udp: [53],
        },
      ],
    };
    expect(
      allowedSources(policy, "mac", {
        service: "http",
        transport: "tcp",
        port: 80,
      }),
    ).toEqual(["phone", "pad"]);
    expect(
      allowedSources(policy, "mac", {
        service: "http",
        transport: "udp",
        port: 80,
      }),
    ).toEqual([]);
    expect(
      allowedSources({ ...policy, effective: false }, "mac", {
        service: "dns",
        transport: "udp",
        port: 53,
      }),
    ).toEqual([]);
  });
});
