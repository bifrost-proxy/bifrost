import { describe, expect, it } from "vitest";
import type { ToolbarFilters, TrafficSummaryCompact } from "../types";
import { filterRecords } from "./trafficFilters";
import {
  compactTrafficSummaryToTrafficSummary as expand,
  isPendingRecord,
  getDisplaySizeBytes,
  shouldReplaceRecord,
} from "./trafficRecordModel";

const compact: TrafficSummaryCompact = {
  id: "vpn-1",
  seq: 1,
  ts: 1,
  m: "TROJAN",
  h: "example.test",
  p: ":443",
  s: 0,
  req_sz: 3,
  res_sz: 7,
  up: 3,
  down: 7,
  dur: 50,
  lp: 1443,
  proto: "TCP",
  cip: "127.0.0.1",
  acct: "alice",
  flags: 1,
  fc: 0,
  st: "test",
  rc: 0,
  rp: [],
  vpn: { device_name: "Phone", target_port: 443, client_port: 5151 },
  ss: {
    is_open: true,
    frame_count: 0,
    send_count: 0,
    receive_count: 0,
    send_bytes: 3,
    receive_bytes: 7,
  },
};
const toolbar: ToolbarFilters = {
  rule: [],
  protocol: [],
  type: [],
  status: [],
  imported: [],
};
const condition = (field: string, operator: string, value: string) => ({
  id: field,
  field,
  operator,
  value,
});

describe("VPN Network rows", () => {
  it("keeps transport, device and lifetime without inventing an HTTP status", () => {
    const open = expand(compact);
    const closed = expand({
      ...compact,
      ss: { ...compact.ss!, is_open: false },
    });
    expect(open.url).toBe("tcp://example.test:443");
    expect(expand({ ...compact, proto: "UDP", h: "::1" }).url).toBe(
      "udp://[::1]:443",
    );
    expect(isPendingRecord(open)).toBe(true);
    expect(isPendingRecord(closed)).toBe(false);
    expect(shouldReplaceRecord(open, closed)).toBe(true);
    expect(getDisplaySizeBytes(closed)).toBe(10);
    expect(
      filterRecords([open, closed], { ...toolbar, status: ["error"] }, []),
    ).toHaveLength(0);
  });
  it("combines IP, host, account, device, TCP/UDP and directional byte conditions", () => {
    const one = expand(compact);
    const two = expand({
      ...compact,
      seq: 2,
      id: "vpn-2",
      acct: "bob",
      proto: "UDP",
      vpn: { ...compact.vpn!, device_name: null },
    });
    const both = [one, two];
    const filters = [
      condition("client_ip", "equals", "127.0.0.1"),
      condition("account_name", "equals", "alice"),
      condition("device_name", "contains", "phone"),
      condition("host", "equals", "example.test"),
      condition("upload_bytes", "gte", "3"),
      condition("download_bytes", "lte", "7"),
    ];
    expect(
      filterRecords(both, { ...toolbar, protocol: ["TCP"] }, filters),
    ).toEqual([one]);
    expect(
      filterRecords(both, { ...toolbar, protocol: ["UDP"] }, filters),
    ).toHaveLength(0);
    expect(
      filterRecords(both, toolbar, [condition("device_name", "is_empty", "")]),
    ).toEqual([two]);
    expect(
      filterRecords(both, toolbar, [condition("upload_bytes", "equals", "3")]),
    ).toHaveLength(2);
    for (const [op, val] of [
      ["gte", "4"],
      ["lte", "2"],
      ["equals", "-1"],
      ["gte", "xx"],
    ]) {
      expect(
        filterRecords(both, toolbar, [condition("upload_bytes", op, val)]),
      ).toEqual([]);
    }
  });
});
