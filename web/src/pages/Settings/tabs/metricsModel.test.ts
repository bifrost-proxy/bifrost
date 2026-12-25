import { describe, it, expect } from "vitest";
import {
  appendRate,
  rateSeries,
  chronological,
  protocols,
  viewKey,
} from "./metricsModel";
import type { MetricsSnapshot } from "../../../types";
const total = {
  requests: 0,
  flows: 1,
  upload_bytes: 30,
  download_bytes: 60,
  upload_bps: 10,
  download_bps: 20,
};
describe("Observability snapshots", () => {
  it("bounds samples and breaks the curve across a stale interval", () => {
    let history = appendRate([], total, 0);
    for (let i = 1; i < 72; i++) history = appendRate(history, total, 1000 * i);
    expect(history).toHaveLength(60);
    expect(history[0].time).toBe(12000);
    const resumed = appendRate(history, total, 76000);
    expect(rateSeries(resumed, "up").slice(-2)).toEqual([
      [75000, null],
      [76000, 10],
    ]);
    expect(rateSeries(resumed, "down").at(-1)).toEqual([76000, 20]);
    expect(appendRate(resumed, total, 200000)).toHaveLength(1);
  });
  it("orders reversed history and keeps only the latest value at a time", () => {
    const raw = [
      { timestamp: 33 },
      { timestamp: 22 },
      { timestamp: 11 },
      { timestamp: 22, qps: 48 },
    ] as MetricsSnapshot[];
    expect(chronological(raw)).toEqual([raw[2], raw[3], raw[0]]);
    expect(raw[0].timestamp).toBe(33);
    expect(viewKey("health")).toBe("health");
    expect(viewKey("breakdown")).toBe("breakdown");
    expect(viewKey("runs")).toBe("runs");
    expect(viewKey("notifications")).toBe("notifications");
    expect(viewKey("invalid")).toBe("usage");
    expect(viewKey(null)).toBe("usage");
  });
  it("includes all transport, proxy, and VPN ingress protocols", () => {
    expect(protocols).toEqual([
      "http",
      "https",
      "tunnel",
      "ws",
      "wss",
      "h3",
      "socks5",
      "https_proxy",
      "shadowsocks",
      "trojan",
      "hysteria2",
      "tuic",
      "wireguard",
    ]);
  });
});
