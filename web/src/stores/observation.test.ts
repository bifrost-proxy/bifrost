import { describe, it, expect } from "vitest";
import {
  getObservation,
  matchesObservation,
  openObservation,
} from "./observation";
import type { TrafficSummary } from "../types";
import { filterRecords } from "./trafficFilters";
const phone = {
  id: "one",
  method: "TROJAN",
  account_name: "Alice/1",
  host: "EXAMPLE.test.",
  vpn: { device_name: "phone" },
  client_ip: "127.0.0.1",
  protocol: "TCP",
} as TrafficSummary;
const other = {
  ...phone,
  id: "two",
  method: "TUIC",
  vpn: { ...phone.vpn!, device_name: null },
};
describe("Observation drill-down", () => {
  it("separates protocol-scoped accounts including slashes and shared-IP clients", () => {
    const a = {
      group: "accounts",
      name: "trojan/Alice/1",
      overflow: false,
    } as const;
    expect(matchesObservation(phone, a)).toBe(true);
    expect(matchesObservation(other, a)).toBe(false);
    expect(matchesObservation(phone, { ...a, name: "trojan/alice/1" })).toBe(
      false,
    );
    expect(
      matchesObservation(phone, { ...a, group: "hosts", name: "example.test" }),
    ).toBe(true);
    expect(
      matchesObservation(phone, {
        ...a,
        group: "client_ips",
        name: "127.0.0.10",
      }),
    ).toBe(false);
    expect(
      matchesObservation(other, {
        overflow: false,
        group: "devices",
        name: null,
      }),
    ).toBe(true);
    expect(
      matchesObservation(
        { ...phone, vpn: undefined },
        { overflow: false, group: "devices", name: null },
      ),
    ).toBe(false);
    expect(matchesObservation(phone, { ...a, overflow: true })).toBe(false);
  });
  it("includes anonymous HTTP in unassigned usage without mixing named accounts across ingress", () => {
    const http = { ...phone, method: "GET", vpn: undefined };
    const anonymous = { ...http, account_name: undefined };
    const device = { group: "devices", name: null, overflow: false } as const;
    expect(matchesObservation(anonymous, device)).toBe(true);
    expect(matchesObservation(http, device)).toBe(false);
    const account = {
      group: "accounts",
      name: "Alice/1",
      overflow: false,
    } as const;
    expect(matchesObservation(http, account)).toBe(true);
    expect(matchesObservation(phone, account)).toBe(false);
    expect(
      matchesObservation(
        { ...phone, account_name: undefined },
        { ...account, name: null },
      ),
    ).toBe(true);
  });
  it("keeps focus out of shared links, fails closed on expiry and combines with the toolbar", () => {
    const target = {
      group: "devices",
      name: "phone",
      overflow: false,
    } as const;
    const url = openObservation(target, "/settings?tab=metrics");
    expect(url).not.toContain("phone");
    const key = new URL(url, "http://localhost").searchParams.get(
      "observation",
    );
    const focus = getObservation(key)!;
    const options = {
      protocol: ["TCP"],
      type: [],
      status: [],
      rule: [],
      imported: [],
    };
    expect(filterRecords([phone, other], options, focus.conditions)).toEqual([
      phone,
    ]);
    expect(
      filterRecords(
        [phone],
        { ...options, protocol: ["UDP"] },
        focus.conditions,
      ),
    ).toEqual([]);
    openObservation({ ...target, name: "different" }, "/settings?tab=metrics");
    expect(getObservation(key)).toBeUndefined();
    expect(filterRecords([phone], options, focus.conditions)).toEqual([]);
  });
});
