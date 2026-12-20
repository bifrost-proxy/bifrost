import type { FilterCondition, TrafficSummary } from "../types";

export const dimensions = [
  "accounts",
  "devices",
  "hosts",
  "client_ips",
] as const;
export type Dimension = (typeof dimensions)[number];
export interface UsageKey {
  name: string | null;
  overflow: boolean;
}
export interface Observation extends UsageKey {
  group: Dimension;
}
const knownIngress = /^(trojan|ss|hysteria2|tuic|wireguard)\/(.+)$/;

export function matchesObservation(r: TrafficSummary, focus: Observation) {
  if (focus.overflow) return false;
  const name = focus.name ?? "";
  switch (focus.group) {
    case "client_ips":
      return (r.client_ip || "") === name;
    case "hosts":
      return (r.host || "").replace(/\.$/, "").toLowerCase() === name;
    case "devices":
      // Ordinary anonymous HTTP is counted as unassigned. Authenticated
      // inspected rows lack a binding snapshot, so don't infer one.
      if (!r.vpn) return !name && !r.account_name;
      return (r.vpn.device_name ?? "") === name;
    case "accounts": {
      const parts = knownIngress.exec(name);
      if (!r.vpn) return (r.account_name ?? "") === name;
      if (!parts) return !name && !r.account_name;
      return r.method.toLowerCase() === parts[1] && r.account_name === parts[2];
    }
  }
}

// Retain only the most recent drill-down in this tab. Don't put identities
// in the URL, persisted Network filters or browser history state.
let last:
  | {
      key: string;
      focus: Observation;
      returnUrl: string;
      conditions: FilterCondition[];
    }
  | undefined;
export function openObservation(focus: Observation, returnUrl: string) {
  const key = Array.from(crypto.getRandomValues(new Uint32Array(3)), (n) =>
    n.toString(36),
  ).join("-");
  last = {
    key,
    focus,
    returnUrl,
    conditions: [
      { id: key, field: "observation", operator: "equals", value: key },
    ],
  };
  return "/traffic?observation=" + key;
}
export function getObservation(key: string | null) {
  return key && key === last?.key ? last : undefined;
}
export function testObservation(key: string, r: TrafficSummary) {
  const current = getObservation(key);
  return !!current && matchesObservation(r, current.focus);
}
