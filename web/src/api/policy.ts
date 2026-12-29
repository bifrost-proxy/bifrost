import { get, post } from "./client";
export const collections = [
  "nodes",
  "sets",
  "groups",
  "routes",
  "bindings",
] as const;
export type Collection = (typeof collections)[number];
export type Entity = Record<
  string,
  | string
  | string[]
  | Record<string, string | undefined>
  | Record<string, number>
  | null
>;
export interface AccountRule {
  pattern: string;
  target?: string | null;
  dns?: string | null;
  ipv4_only?: boolean | null;
  no_quic?: boolean | null;
}
export interface ProfileSync {
  mode: "off" | "rules_only" | "full";
  interval_seconds: number;
  template?: {
    gateway_port?: number;
    wireguard_port?: number;
    keepalive?: number;
    final_outbound?: string;
    final_dns?: string;
    route_rules?: unknown[];
    dns_rules?: unknown[];
    route_exclude_address?: string[];
  };
}
export interface Plan {
  profile_sync?: ProfileSync;
  id: string;
  rules: AccountRule[];
}
export interface Assignment {
  profile_sync?: ProfileSync;
  protocol: string;
  user: string;
  plan?: string | null;
  rules: AccountRule[];
}
export type Policy = Record<Collection, Entity[]> & {
  profile_sync?: ProfileSync;
  plans?: Plan[];
  assignments?: Assignment[];
};
export interface Snapshot {
  revision: number;
  document: Policy;
  history: [number, Policy][];
}
export const loadPolicy = () => get<Snapshot>("/policy");
export const publish = (revision: number, document: Policy) =>
  post<Snapshot>("/policy", { action: "publish", revision, document });
export const rollback = (revision: number, to: number) =>
  post<Snapshot>("/policy", { action: "rollback", revision, to });
export const validate = (document: Policy) =>
  post("/policy", { action: "validate", document });
export const explain = (protocol: string, user: string, host: string) =>
  post<{ target: string; matched?: string }>("/policy", {
    action: "explain",
    protocol,
    user,
    host,
  });
export function parseDraft(text: string): Policy {
  const doc = JSON.parse(text);
  if (
    !doc ||
    !collections.every(
      (k) =>
        Array.isArray(doc[k]) &&
        doc[k].every(
          (item: unknown) =>
            !!item &&
            typeof item === "object" &&
            !Array.isArray(item) &&
            Object.entries(item).every(
              ([key, v]) =>
                (k === "groups" &&
                  key === "weights" &&
                  v !== null &&
                  typeof v === "object" &&
                  !Array.isArray(v) &&
                  Object.values(v).every(
                    (w) =>
                      typeof w === "number" &&
                      Number.isInteger(w) &&
                      w >= 0 &&
                      w <= 65535,
                  )) ||
                v === null ||
                typeof v === "string" ||
                (Array.isArray(v) && v.every((s) => typeof s === "string")),
            ),
        ),
    )
  )
    throw Error("Expected nodes, sets, groups, routes and bindings arrays");
  for (const key of ["plans", "assignments"]) {
    const rows = doc[key];
    if (
      rows !== undefined &&
      (!Array.isArray(rows) ||
        rows.some(
          (row) =>
            !row ||
            (key === "plans"
              ? typeof row.id !== "string"
              : typeof row.user !== "string" ||
                typeof row.protocol !== "string") ||
            !Array.isArray(row.rules) ||
            row.rules.some(
              (r: AccountRule) => !r || typeof r.pattern !== "string",
            ),
        ))
    )
      throw Error("Invalid " + key);
  }
  return doc;
}
export function move(rows: Entity[], index: number, offset: number) {
  const next = rows.slice();
  const dest = index + offset;
  if (index >= 0 && index < rows.length && dest >= 0 && dest < rows.length) {
    [next[index], next[dest]] = [next[dest], next[index]];
  }
  return next;
}

export interface Observed {
  profile_sync?: Record<
    string,
    { target: number; active: number; outcome: string }
  >;
  fetches?: Record<string, Record<string, { revision: number; time: number }>>;
  revision: number;
  accounts: Record<
    string,
    { decisions: number; last_target: string; last_set?: string }
  >;
}
export const stats = () => get<Observed>("/policy/stats");

export interface Device {
  owner_id?: string;
  pair?: {
    id: string;
    network: {
      ip: string;
      via_proxy: boolean;
      system_interface?: boolean;
      tcp: number[];
      udp: number[];
    };
  };
  id: string;
  protocol: string;
  name: string;
  target: string;
  managed: boolean;
  private_only?: boolean;
  export_blocked:
    | "requires_auto"
    | "missing_credentials"
    | "conflict"
    | "private_only_export"
    | null;
  enabled: boolean;
  available: boolean;
  private_endpoint_available?: boolean;
  online: boolean;
  last: number | null;
  ip: string | null;
  up: number;
  down: number;
  private_ip?: string | null;
  private_device_id?: string | null;
  wireguard_status?: {
    online: boolean;
    last: number | null;
    last_handshake: number | null;
    handshake_rtt_ms: number | null;
    reconnects: number;
    endpoint_changes: number;
  } | null;
}
export interface PrivateService {
  service: string;
  transport: "tcp" | "udp";
  port: number;
}
export interface ServiceDirectory {
  available: boolean;
  records: (PrivateService & {
    device_id: string;
    address: string;
    ttl_seconds: number;
  })[];
}
export const loadPrivateServices = () =>
  get<ServiceDirectory>("/policy/private-services");
export interface Accounts {
  auto_services?: Record<string, PrivateService[]>;
  created_id?: string;
  private_enabled?: boolean;
  revision: number;
  private_ha_mode?: boolean;
  local_ips?: string[];
  listeners: {
    protocol: string;
    host: string;
    port: number;
    supported: boolean;
    private_network?: boolean;
  }[];
  rows: Device[];
}

export function suggestedDeviceHosts(
  listenerHost?: string,
  localIps?: string[],
): string[] {
  const hosts: string[] = [];
  const seen = new Set<string>();
  for (const candidate of [listenerHost ?? "", ...(localIps ?? [])]) {
    const trimmed = candidate.trim();
    if (!trimmed || seen.has(trimmed)) continue;
    seen.add(trimmed);
    hosts.push(trimmed);
  }
  return hosts;
}
export interface Profile {
  config: object;
  bpf: string;
  frames: string[];
}
const devicesPath = "/policy/devices";
export const devices = () => get<Accounts>(devicesPath);
export const changeDevice = (
  revision: number,
  change: Record<string, unknown>,
) => post<Accounts>(devicesPath, { ...change, revision });
export const exportDevice = (
  revision: number,
  { id, protocol, managed }: Pick<Device, "id" | "protocol" | "managed">,
  host: string,
) =>
  post<Profile>(devicesPath, {
    ...(managed
      ? { action: "export" }
      : { action: "export_startup", protocol }),
    revision,
    id,
    host,
  });
export const exportMixedDevice = (
  revision: number,
  id: string,
  privateId: string,
  host: string,
) =>
  post<Profile>(devicesPath, {
    action: "export_mixed",
    revision,
    id,
    private_id: privateId,
    host,
  });
export function profileFile(profile: Profile, format: "bpf" | "json") {
  return format === "json"
    ? new Blob([JSON.stringify(profile.config, null, 2)], {
        type: "application/json",
      })
    : new Blob([Uint8Array.from(atob(profile.bpf), (c) => c.charCodeAt(0))], {
        type: "application/octet-stream",
      });
}

export interface PrivateNetworkRule {
  full?: boolean;
  from: string;
  to: string;
  tcp: number[];
  udp: number[];
}

export interface PrivateNetworkGroup {
  full?: boolean;
  id: string;
  members: string[];
  mutual: boolean;
  tcp: number[];
  udp: number[];
}

export interface PrivateNetworkPolicy {
  enabled: boolean;
  rules: PrivateNetworkRule[];
  groups: PrivateNetworkGroup[];
}

export interface PrivateNetworkSnapshot extends PrivateNetworkPolicy {
  revision: number;
  supported: boolean;
  hot_update: boolean;
  initialization_required: boolean;
  effective: boolean;
  reserved: boolean;
  ha_mode: boolean;
  listener_available: boolean;
}

const privateNetworkPath = "/policy/private-network";
export const loadPrivateNetwork = () =>
  get<PrivateNetworkSnapshot>(privateNetworkPath);
export const applyPrivateNetwork = (
  revision: number,
  policy: PrivateNetworkPolicy,
) => post<PrivateNetworkSnapshot>(privateNetworkPath, { revision, ...policy });
