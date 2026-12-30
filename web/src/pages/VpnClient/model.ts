export type Mode = "private" | "profile" | "smart" | "global";

export type Selection = {
  profile: string;
  mode: Mode;
  auto: boolean;
  direct: string[];
  listen_tcp: number[];
  listen_udp: number[];
  outbound_only: boolean;
};
export type Profile = {
  name: string;
  private: boolean;
  protocol: string | null;
  ip: string;
  settings: Selection | null;
};
export type LivePolicy = {
  refresh: {
    loading: boolean;
    pending: boolean;
    applied: number;
    last_success: number;
    failed: boolean;
    reason: string;
  };
  sets: number;
  interval_seconds?: number;
  feeds?: {
    tag: string;
    update_interval: string | null;
    http_client: string | null;
  }[];
  outbounds: {
    index: number;
    type: string;
    tag: string;
    enabled: boolean;
    members?: number[];
    selected?: number;
    latency_ms: number | null;
    detour?: number | null;
  }[];
  rules: { index: number; action: string; enabled: boolean; locked: boolean }[];
};
export type ManagerState = {
  system: boolean;
  offline?: boolean;
  foreground?: boolean;
  running: boolean;
  selection: Selection | null;
  profiles: Profile[];
  error: string | null;
  status: {
    policy?: LivePolicy;
    state: string;
    interface?: string;
    ip?: string;
    profile_sync?: {
      phase: string;
      active: number;
      target: number | null;
    } | null;
    handshake_age_seconds?: number | null;
    private_dns?: boolean;
    tx_bytes?: number;
    rx_bytes?: number;
    reconnects?: number;
    services?: { kind: string; ip: string; port: number }[];
    peers?: string[];
  } | null;
};
export type Notice = { type: "error" | "success"; message: string };
export type Operation =
  | { action: "save" | "connect"; settings: Selection }
  | { action: "remove" | "switch"; name: string }
  | { action: "refresh_rules" | "test_groups" }
  | { action: "set_rule" | "set_node"; index: number; enabled: boolean }
  | { action: "select_member"; group: number; member: number }
  | { action: "disconnect" | "reconnect" | "personal" }
  | { action: "setup"; settings?: Selection; connect?: boolean };

export function defaults(profile: Profile): Selection {
  return (
    profile.settings ?? {
      profile: profile.name,
      mode: profile.private ? "private" : "profile",
      auto: false,
      direct: [],
      listen_tcp: [],
      listen_udp: [],
      outbound_only: false,
    }
  );
}

export function modes(profile: Profile): Mode[] {
  const choices: Mode[] = profile.private ? ["private"] : [];
  if (profile.protocol === "direct") return ["profile"];
  if (profile.protocol) choices.push("profile", "smart", "global");
  return choices;
}

export function split(text: string) {
  return text.split(/[\s,，]+/).filter(Boolean);
}

export function ports(text: string) {
  const parts = split(text);
  if (
    parts.some(
      (value) =>
        !/^\d+$/.test(value) || Number(value) < 1 || Number(value) > 65535,
    )
  )
    return null;
  return parts.map(Number);
}

export function profileName(filename: string) {
  return filename
    .replace(/\.(bpf|json)$/i, "")
    .replace(/[^a-zA-Z0-9_-]+/g, "-")
    .slice(0, 64);
}

export function isLocal(host: string) {
  return ["localhost", "127.0.0.1", "[::1]"].includes(host);
}

export async function readProfile(file: File): Promise<string> {
  const bytes = new Uint8Array(await file.arrayBuffer());
  let binary = "";
  for (let i = 0; i < bytes.length; i += 8192) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 8192));
  }
  return btoa(binary);
}
