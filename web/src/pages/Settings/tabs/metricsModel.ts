import type { MetricsSnapshot } from "../../../types";
import type { Dimension, UsageKey } from "../../../stores/observation";

export interface Counts {
  requests: number;
  flows: number;
  upload_bytes: number;
  download_bytes: number;
  upload_bps: number;
  download_bps: number;
}
export interface UsageRow extends Counts, UsageKey {}
export type Snapshot = Record<Dimension, UsageRow[]> & {
  total: Counts;
  window_seconds: number;
};
export type Point = { time: number; up: number; down: number };
export function appendRate(points: Point[], total: Counts, time: number) {
  const recent = points.filter((p) => p.time > time - 60000 && p.time < time);
  return [
    ...recent.slice(-59),
    { time, up: total.upload_bps, down: total.download_bps },
  ];
}
export function rateSeries(points: Point[], field: "up" | "down") {
  const values: [number, number | null][] = [];
  points.forEach((p, i) => {
    if (i && p.time - points[i - 1].time > 2500)
      values.push([p.time - 1000, null]);
    values.push([p.time, p[field]]);
  });
  return values;
}
export function chronological(history: MetricsSnapshot[]) {
  if (!Array.isArray(history)) return [];
  const map = new Map(history.map((p) => [p.timestamp, p]));
  return Array.from(map.values()).sort((a, b) => a.timestamp - b.timestamp);
}
export const protocols = [
  "http",
  "https",
  "tunnel",
  "ws",
  "wss",
  "h3",
  "h3s",
  "socks5",
] as const;
export function viewKey(raw: string | null) {
  return raw === "health" || raw === "breakdown" ? raw : "usage";
}
