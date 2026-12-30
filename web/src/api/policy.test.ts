import { describe, it, expect, vi } from "vitest";
vi.mock("./client", () => ({ get: vi.fn(), post: vi.fn() }));
import { move, parseDraft, explain, publish, rollback } from "./policy";
import { post } from "./client";
describe("policy editor", () => {
  const doc = {
    nodes: [],
    sets: [],
    groups: [],
    routes: [{ set: "media" }, { set: "other" }],
    bindings: [],
  };
  it("preserves source order and never mutates a published revision", () => {
    expect(move(doc.routes, 1, -1)[0].set).toBe("other");
    expect(move(doc.routes, 0, -1)).toEqual(doc.routes);
    expect(doc.routes[0].set).toBe("media");
    expect(parseDraft(JSON.stringify(doc))).toEqual(doc);
    for (const value of [null, {}, { ...doc, groups: [{ options: [{}] }] }])
      expect(() => parseDraft(JSON.stringify(value))).toThrow();
  });
  it("sends base revision for each mutation", () => {
    publish(7, doc);
    expect(post).toHaveBeenCalledWith("/policy", {
      action: "publish",
      revision: 7,
      document: doc,
    });
    rollback(8, 3);
    expect(post).toHaveBeenCalledWith("/policy", {
      action: "rollback",
      revision: 8,
      to: 3,
    });
    explain("ss", "phone", "example.org");
    expect(post).toHaveBeenCalledWith("/policy", {
      action: "explain",
      protocol: "ss",
      user: "phone",
      host: "example.org",
    });
  });
});

import {
  changeDevice,
  exportDevice,
  exportMixedDevice,
  profileFile,
  suggestedDeviceHosts,
} from "./policy";
it("exports only the selected account by POST and preserves the binary profile", async () => {
  changeDevice(3, { action: "enable", id: "abc", enabled: false });
  expect(post).toHaveBeenCalledWith("/policy/devices", {
    revision: 3,
    action: "enable",
    id: "abc",
    enabled: false,
  });
  exportDevice(
    4,
    { id: "abc", protocol: "tuic", managed: false },
    "vpn.example.org",
  );
  expect(post).toHaveBeenCalledWith("/policy/devices", {
    action: "export_startup",
    protocol: "tuic",
    revision: 4,
    id: "abc",
    host: "vpn.example.org",
  });
  exportDevice(
    4,
    { id: "abc", protocol: "tuic", managed: true },
    "vpn.example.org",
  );
  expect(post).toHaveBeenCalledWith("/policy/devices", {
    action: "export",
    revision: 4,
    id: "abc",
    host: "vpn.example.org",
  });
  exportMixedDevice(4, "abc", "wg-abc", "vpn.example.org");
  expect(post).toHaveBeenCalledWith("/policy/devices", {
    action: "export_mixed",
    revision: 4,
    id: "abc",
    private_id: "wg-abc",
    host: "vpn.example.org",
  });
  const profile = { config: { outbounds: [] }, bpf: "AwH/", frames: [] };
  expect(
    Array.from(new Uint8Array(await profileFile(profile, "bpf").arrayBuffer())),
  ).toEqual([3, 1, 255]);
  expect(JSON.parse(await profileFile(profile, "json").text())).toEqual(
    profile.config,
  );
});

it("deduplicates and orders suggested device export hosts", () => {
  expect(
    suggestedDeviceHosts("192.168.8.48", ["192.168.8.48", "192.168.8.68"]),
  ).toEqual(["192.168.8.48", "192.168.8.68"]);
  expect(
    suggestedDeviceHosts("43.160.209.254", ["10.3.0.3", "43.160.209.254"]),
  ).toEqual(["43.160.209.254", "10.3.0.3"]);
  expect(suggestedDeviceHosts("  ", [" 192.168.8.48 ", ""])).toEqual([
    "192.168.8.48",
  ]);
  expect(suggestedDeviceHosts(undefined, undefined)).toEqual([]);
});

it("round-trips plan rules and rejects broken account drafts", () => {
  const base = { bindings: [], routes: [], sets: [], nodes: [], groups: [] };
  const draft = {
    ...base,
    plans: [{ id: "home", rules: [{ pattern: "a.test", no_quic: false }] }],
    assignments: [{ protocol: "tuic", user: "phone", plan: "home", rules: [] }],
  };
  expect(parseDraft(JSON.stringify(draft))).toEqual(draft);
  for (const invalid of [
    { plans: {} },
    { plans: [{ id: "x", rules: [{}] }] },
    { assignments: [{ user: "x", rules: [] }] },
  ])
    expect(() => parseDraft(JSON.stringify({ ...base, ...invalid }))).toThrow();
});

it("round trips integer weights and rejects malformed maps", () => {
  const draft = (weight: unknown) =>
    JSON.stringify({
      nodes: [],
      sets: [],
      groups: [
        {
          id: "exit",
          mode: "weighted",
          options: ["a", "b"],
          default: "a",
          weights: { a: weight, b: 0 },
        },
      ],
      routes: [],
      bindings: [],
    });
  expect(parseDraft(draft(3)).groups[0].weights).toEqual({ a: 3, b: 0 });
  for (const w of [-1, 2.5, "3", 65536])
    expect(() => parseDraft(draft(w))).toThrow();
});
