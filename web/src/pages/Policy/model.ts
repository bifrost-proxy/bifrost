import type {
  AccountRule,
  Accounts,
  Assignment,
  Device,
  Entity,
  Observed,
  Plan,
  Policy,
} from "../../api/policy";
import type { SocketInfo } from "../../api/listeners";

export { simulateDeviceHost } from "./simulation";
export { buildPolicyImpactItems, evaluatePolicyImpact } from "./impact";
export { computePolicyDiff } from "./diff";

export interface RoleMeta {
  key: string;
  feed: string;
  group: "shared" | "account";
}

export const SHARED_ROLES: readonly RoleMeta[] = [
  { key: "shared:gateway", feed: "policy-gateway", group: "shared" },
  { key: "shared:local", feed: "policy-local", group: "shared" },
  { key: "shared:tcp", feed: "policy-tcp", group: "shared" },
  { key: "shared:fakeip", feed: "policy-fakeip", group: "shared" },
  { key: "shared:ipv4", feed: "policy-ipv4", group: "shared" },
];

export const ACCOUNT_ROLES: readonly RoleMeta[] = [
  { key: "policy:local", feed: "account-local", group: "account" },
  { key: "policy:gateway", feed: "account-gateway", group: "account" },
  { key: "policy:reject", feed: "account-reject", group: "account" },
  { key: "policy:cn", feed: "account-cn", group: "account" },
  { key: "policy:global", feed: "account-global", group: "account" },
  { key: "policy:system", feed: "account-system", group: "account" },
  { key: "policy:fakeip", feed: "account-fakeip", group: "account" },
  { key: "policy:ipv4", feed: "account-ipv4", group: "account" },
  { key: "policy:tcp", feed: "account-tcp", group: "account" },
  { key: "policy:allow-quic", feed: "account-allow-quic", group: "account" },
];

export const ALL_ROLES: readonly RoleMeta[] = [
  ...SHARED_ROLES,
  ...ACCOUNT_ROLES,
];

const STARTUP_FEED_PROTOCOLS = new Set(["tuic", "trojan", "ss", "hysteria2"]);

export function resolveStartupBindingGate(
  doc: Policy,
  protocol: string,
  id: string,
): { target: string; enabled: boolean; binding: Entity | null } {
  if (!id) {
    return { target: "inherit", enabled: true, binding: null };
  }
  const binding =
    doc.bindings.find(
      (item) =>
        String(item.protocol ?? "") === protocol &&
        String(item.user ?? "") === id,
    ) ?? null;
  const target =
    binding && typeof binding.target === "string" && binding.target
      ? binding.target
      : "inherit";
  return {
    target,
    enabled: target !== "deny",
    binding,
  };
}

export type AttentionKind =
  | "listener_blocked"
  | "version_mixed"
  | "behind_revision"
  | "shared_only"
  | "partial_fetch"
  | "no_fetch_recorded"
  | "fetched_unconfirmed"
  | "fixed_or_disabled";

export interface FetchSummary {
  total: number;
  currentCount: number;
  sharedCount: number;
  policyCount: number;
  revisions: Record<number, number>;
  revisionKeys: number[];
  mixed: boolean;
  latestTime: number | null;
  latestRevision: number | null;
  roles: Record<string, { revision: number; time: number }>;
}

export interface MergedRuleEntry {
  source: "assignment" | "plan";
  planId: string | null;
  pattern: string;
  rule: AccountRule;
  shadowsPattern: string | null;
  overriddenByPattern: string | null;
}

export interface ObservedAccountStats {
  decisions: number;
  last_target: string;
  last_set?: string;
}

export interface DeviceView {
  rowKey: string;
  identityKey: string;
  id: string;
  protocol: string;
  name: string;
  managed: boolean;
  target: string;
  enabled: boolean;
  available: boolean;
  online: boolean;
  last: number | null;
  ip: string | null;
  up: number;
  down: number;
  exportBlocked: Device["export_blocked"];
  hasIdConflict: boolean;
  isAnonymous: boolean;
  listenerPort: number | null;
  listenerHost: string | null;
  needsTuic: boolean;
  assignment: Assignment | null;
  plan: Plan | null;
  binding: Entity | null;
  mergedRules: MergedRuleEntry[];
  fetches: FetchSummary;
  observed: ObservedAccountStats | null;
  attentionKind: AttentionKind;
  priorityRank: number;
}

export interface PolicyOverviewStats {
  publishedRevision: number;
  totalDevices: number;
  autoDevices: number;
  fullyFetchedUnconfirmed: number;
  attentionCount: number;
  observedActive: number;
  countsByAttention: Record<AttentionKind, number>;
  needsTuicGlobal: boolean;
  hasSupportedListeners: boolean;
  activeListenerProtocols: string[];
}

export interface RollbackFetchEvidenceSummary {
  autoDevices: number;
  completeCurrentPullDevices: number;
  partialCurrentPullDevices: number;
  noCurrentPullEvidenceDevices: number;
}

export interface RollbackConfirmGuardInput {
  pendingTargetRev: number | null;
  pendingBaseRev: number | null;
  activePreviewRev: number | null;
  currentRevision: number;
  availableHistoryRevs: number[];
  dirty: boolean;
  busy: boolean;
}

export interface HostSimulationResult {
  host: string;
  valid: boolean;
  layer: "gate" | "assignment" | "plan" | "route" | "unmatched";
  layerDetail: string;
  matchedPattern: string | null;
  matchedSetId: string | null;
  matchedGroupId: string | null;
  matchedRouteIndex: number | null;
  clientRouteKind:
    | "blocked"
    | "fixed_tunnel"
    | "local"
    | "reject"
    | "tunnel"
    | "fallback_direct";
  clientDns: string;
  clientDnsSource: string | null;
  noQuic: boolean | null;
  noQuicSource: string | null;
  ipv4Only: boolean | null;
  ipv4OnlySource: string | null;
  gatewayTarget: string;
  unmatched: boolean;
  warnings: string[];
}

export type PolicyImpactKind = "plan" | "set" | "group" | "route" | "node";

export interface PolicyImpactItem {
  id: string;
  kind: PolicyImpactKind;
  rawId: string;
  title: string;
  subtitle: string;
  priorityStep: 1 | 2 | 3 | 4 | 5;
  routeIndex?: number;
}

export type DeviceImpactStatus =
  | "full"
  | "partial_override"
  | "fixed_bypass"
  | "fixed_pinned"
  | "disabled"
  | "listener_blocked"
  | "shared_only_risk"
  | "version_mixed_risk"
  | "behind_revision_risk"
  | "unused";

export interface DevicePolicyImpact {
  device: DeviceView;
  status: DeviceImpactStatus;
  reasonCode: string;
  detailParams: Record<string, string | number>;
}

export type DiffChangeKind = "added" | "removed" | "modified";

export interface SemanticDiffItem {
  id: string;
  section:
    | "nodes"
    | "sets"
    | "groups"
    | "routes"
    | "bindings"
    | "plans"
    | "assignments"
    | "profile_sync";
  changeKind: DiffChangeKind;
  entityId: string;
  summary: string;
  before?: unknown;
  after?: unknown;
}

export interface DroppedPatternWarning {
  pattern: string;
  sourceSection: "sets" | "plans" | "assignments" | "routes";
  sourceId: string;
  affectedDeviceKeys: string[];
  affectedDeviceNames: string[];
}

export interface DeviceDiffImpact {
  device: DeviceView;
  status: "affected" | "limited_visibility" | "fixed_exempt" | "unchanged";
  changedItems: string[];
  droppedPatterns: string[];
}

export interface PolicyDiffResult {
  hasChanges: boolean;
  items: SemanticDiffItem[];
  droppedPatterns: DroppedPatternWarning[];
  deviceImpacts: DeviceDiffImpact[];
  routesOrSetsChanged: boolean;
  plansOrAssignmentsChanged: boolean;
}

const ATTENTION_PRIORITY: Record<AttentionKind, number> = {
  listener_blocked: 0,
  version_mixed: 1,
  behind_revision: 2,
  shared_only: 3,
  partial_fetch: 4,
  no_fetch_recorded: 5,
  fetched_unconfirmed: 6,
  fixed_or_disabled: 7,
};

export function isIpOrCidr(value: string): boolean {
  const trimmed = value.trim();
  if (!trimmed) return false;
  if (trimmed.includes(":")) {
    return parseIpv6Cidr(trimmed) !== null;
  }
  return parseIpv4Cidr(trimmed) !== null;
}

function parseIpv4(input: string): number | null {
  const parts = input.split(".");
  if (parts.length !== 4) return null;
  let result = 0;
  for (const part of parts) {
    if (!/^\d{1,3}$/.test(part)) return null;
    const octet = Number(part);
    if (octet < 0 || octet > 255) return null;
    result = ((result << 8) | octet) >>> 0;
  }
  return result;
}

function parseIpv4Cidr(input: string): { addr: number; prefix: number } | null {
  const slashIndex = input.indexOf("/");
  if (slashIndex === -1) {
    const addr = parseIpv4(input);
    return addr === null ? null : { addr, prefix: 32 };
  }
  const addr = parseIpv4(input.slice(0, slashIndex));
  const prefixText = input.slice(slashIndex + 1);
  if (addr === null || !/^\d{1,2}$/.test(prefixText)) return null;
  const prefix = Number(prefixText);
  if (prefix < 0 || prefix > 32) return null;
  return { addr, prefix };
}

function parseIpv6(input: string): bigint | null {
  const clean = input.trim().toLowerCase();
  if (!clean || clean.includes(".")) return null;
  const doubleColonParts = clean.split("::");
  if (doubleColonParts.length > 2) return null;
  const left = doubleColonParts[0] ? doubleColonParts[0].split(":") : [];
  const right =
    doubleColonParts.length === 2 && doubleColonParts[1]
      ? doubleColonParts[1].split(":")
      : [];
  if (doubleColonParts.length === 1 && left.length !== 8) return null;
  if (doubleColonParts.length === 2 && left.length + right.length > 7) {
    return null;
  }
  const missing = 8 - (left.length + right.length);
  const groups = [...left, ...Array<string>(missing).fill("0"), ...right];
  if (groups.length !== 8) return null;
  let result = 0n;
  for (const group of groups) {
    if (!/^[0-9a-f]{1,4}$/.test(group)) return null;
    result = (result << 16n) | BigInt(parseInt(group, 16));
  }
  return result;
}

function parseIpv6Cidr(input: string): { addr: bigint; prefix: number } | null {
  const slashIndex = input.indexOf("/");
  if (slashIndex === -1) {
    const addr = parseIpv6(input);
    return addr === null ? null : { addr, prefix: 128 };
  }
  const addr = parseIpv6(input.slice(0, slashIndex));
  const prefixText = input.slice(slashIndex + 1);
  if (addr === null || !/^\d{1,3}$/.test(prefixText)) return null;
  const prefix = Number(prefixText);
  if (prefix < 0 || prefix > 128) return null;
  return { addr, prefix };
}

function isValidDomainSuffix(domain: string): boolean {
  if (!domain || domain.length > 253) return false;
  const labels = domain.split(".");
  for (const label of labels) {
    if (!label || label.length > 63 || !/^[a-z0-9-]+$/.test(label)) {
      return false;
    }
  }
  return true;
}

export function normalizeDomainSuffix(raw: string): string | null {
  const trimmed = raw.trim().toLowerCase();
  if (!trimmed || isIpOrCidr(trimmed)) return null;
  const domain = trimmed.replace(/^\.+/, "");
  if (!isValidDomainSuffix(domain)) return null;
  return domain;
}

export function matchesHost(entry: string, host: string): boolean {
  const cleanHost = host.trim().toLowerCase().replace(/\.$/, "");
  const cleanEntry = entry.trim().toLowerCase();
  if (!cleanHost || !cleanEntry) return false;

  if (cleanEntry.includes("/")) {
    const entryV4 = parseIpv4Cidr(cleanEntry);
    const hostV4 = parseIpv4(cleanHost);
    if (entryV4 !== null && hostV4 !== null) {
      const mask =
        entryV4.prefix === 0 ? 0 : (~0 << (32 - entryV4.prefix)) >>> 0;
      return (entryV4.addr & mask) === (hostV4 & mask);
    }
    const entryV6 = parseIpv6Cidr(cleanEntry);
    const hostV6 = parseIpv6(cleanHost);
    if (entryV6 !== null && hostV6 !== null) {
      if (entryV6.prefix === 0) return true;
      const shift = BigInt(128 - entryV6.prefix);
      return entryV6.addr >> shift === hostV6 >> shift;
    }
    return false;
  }

  const exactV4 = parseIpv4(cleanEntry);
  if (exactV4 !== null) {
    return parseIpv4(cleanHost) === exactV4;
  }
  const exactV6 = parseIpv6(cleanEntry);
  if (exactV6 !== null) {
    return parseIpv6(cleanHost) === exactV6;
  }

  const domain = cleanEntry.replace(/^\.+/, "");
  if (!domain) return false;
  return cleanHost === domain || cleanHost.endsWith("." + domain);
}

export function patternsOverlap(first: string, second: string): boolean {
  const firstIsIp = isIpOrCidr(first);
  const secondIsIp = isIpOrCidr(second);
  if (firstIsIp !== secondIsIp) return false;
  if (firstIsIp) {
    const firstAddr = first.split("/")[0];
    const secondAddr = second.split("/")[0];
    return matchesHost(first, secondAddr) || matchesHost(second, firstAddr);
  }
  const domainA = normalizeDomainSuffix(first);
  const domainB = normalizeDomainSuffix(second);
  if (!domainA || !domainB) return false;
  return (
    domainA === domainB ||
    domainA.endsWith("." + domainB) ||
    domainB.endsWith("." + domainA)
  );
}

export function summarizeFetches(
  rawRoles: Record<string, { revision: number; time: number }> | undefined,
  currentRevision: number,
): FetchSummary {
  const filtered: Record<string, { revision: number; time: number }> = {};
  const revisions: Record<number, number> = {};
  let currentCount = 0;
  let sharedCount = 0;
  let policyCount = 0;
  let latestTime: number | null = null;
  let latestRevision: number | null = null;

  for (const [role, entry] of Object.entries(rawRoles ?? {})) {
    if (role === "named") continue;
    filtered[role] = entry;
    revisions[entry.revision] = (revisions[entry.revision] ?? 0) + 1;
    if (entry.revision === currentRevision) {
      currentCount += 1;
    }
    if (role.startsWith("shared:")) {
      sharedCount += 1;
    } else if (role.startsWith("policy:")) {
      policyCount += 1;
    }
    if (latestTime === null || entry.time >= latestTime) {
      latestTime = entry.time;
      latestRevision = entry.revision;
    }
  }

  const revisionKeys = Object.keys(revisions)
    .map(Number)
    .sort((left, right) => right - left);

  return {
    total: Object.keys(filtered).length,
    currentCount,
    sharedCount,
    policyCount,
    revisions,
    revisionKeys,
    mixed: revisionKeys.length > 1,
    latestTime,
    latestRevision,
    roles: filtered,
  };
}

export function classifyAttention(params: {
  enabled: boolean;
  target: string;
  available: boolean;
  needsTuic: boolean;
  fetches: FetchSummary;
  currentRevision: number;
}): AttentionKind {
  const { enabled, target, available, needsTuic, fetches, currentRevision } =
    params;

  if (!enabled || target !== "auto") {
    return "fixed_or_disabled";
  }
  if (needsTuic || !available) {
    return "listener_blocked";
  }
  if (fetches.total === 0) {
    return "no_fetch_recorded";
  }
  if (fetches.mixed) {
    return "version_mixed";
  }
  if (
    fetches.revisionKeys.length === 1 &&
    fetches.revisionKeys[0] < currentRevision
  ) {
    return "behind_revision";
  }
  if (
    fetches.sharedCount === SHARED_ROLES.length &&
    fetches.policyCount === 0
  ) {
    return "shared_only";
  }
  if (
    fetches.currentCount === ALL_ROLES.length &&
    fetches.revisionKeys.length === 1 &&
    fetches.revisionKeys[0] === currentRevision
  ) {
    return "fetched_unconfirmed";
  }
  return "partial_fetch";
}

function buildMergedRules(
  assignment: Assignment | null,
  plan: Plan | null,
): MergedRuleEntry[] {
  const merged: MergedRuleEntry[] = [];
  const assignmentRules = assignment?.rules ?? [];
  const planRules = plan?.rules ?? [];

  for (const rule of assignmentRules) {
    const shadowed = planRules.find((planRule) =>
      patternsOverlap(planRule.pattern, rule.pattern),
    );
    merged.push({
      source: "assignment",
      planId: null,
      pattern: rule.pattern,
      rule,
      shadowsPattern: shadowed?.pattern ?? null,
      overriddenByPattern: null,
    });
  }

  for (const rule of planRules) {
    const overriding = assignmentRules.find((accountRule) =>
      patternsOverlap(rule.pattern, accountRule.pattern),
    );
    merged.push({
      source: "plan",
      planId: plan?.id ?? null,
      pattern: rule.pattern,
      rule,
      shadowsPattern: null,
      overriddenByPattern: overriding?.pattern ?? null,
    });
  }

  return merged;
}

export function buildDeviceViews(
  doc: Policy,
  publishedRevision: number,
  accounts: Accounts | undefined,
  observed: Observed | undefined,
  liveListeners: SocketInfo[] | undefined,
): DeviceView[] {
  const activeListeners = accounts?.listeners ?? [];
  const socketMap = new Map<string, SocketInfo>();
  for (const socket of liveListeners ?? []) {
    socketMap.set(socket.protocol, socket);
  }
  const hasTuicListener =
    activeListeners.some((listener) => listener.protocol === "tuic") ||
    socketMap.has("tuic");

  const plansById = new Map<string, Plan>();
  for (const plan of doc.plans ?? []) {
    plansById.set(plan.id, plan);
  }

  const assignmentsByIdentity = new Map<string, Assignment>();
  for (const assignment of doc.assignments ?? []) {
    assignmentsByIdentity.set(
      `${assignment.protocol}/${assignment.user}`,
      assignment,
    );
  }

  const bindingsByIdentity = new Map<string, Entity>();
  for (const binding of doc.bindings) {
    const protocol = String(binding.protocol ?? "");
    const user = String(binding.user ?? "");
    if (protocol && user) {
      bindingsByIdentity.set(`${protocol}/${user}`, binding);
    }
  }

  const rows: DeviceView[] = [];
  const seenIdentities = new Set<string>();

  const makeView = (input: {
    rowKey: string;
    identityKey: string;
    id: string;
    protocol: string;
    name: string;
    managed: boolean;
    target: string;
    enabled: boolean;
    available: boolean;
    online: boolean;
    last: number | null;
    ip: string | null;
    up: number;
    down: number;
    exportBlocked: Device["export_blocked"];
  }): DeviceView => {
    const assignment = assignmentsByIdentity.get(input.identityKey) ?? null;
    const plan = assignment?.plan
      ? (plansById.get(assignment.plan) ?? null)
      : null;
    const binding = bindingsByIdentity.get(input.identityKey) ?? null;
    const listenerInfo = activeListeners.find(
      (listener) => listener.protocol === input.protocol,
    );
    const liveSocket = socketMap.get(input.protocol);
    const needsTuic = input.protocol === "wireguard" && !hasTuicListener;
    const fetches = summarizeFetches(
      observed?.fetches?.[input.identityKey],
      publishedRevision,
    );
    const observedStats = observed?.accounts?.[input.identityKey] ?? null;
    const attentionKind = classifyAttention({
      enabled: input.enabled,
      target: input.target,
      available: input.available,
      needsTuic,
      fetches,
      currentRevision: publishedRevision,
    });

    return {
      ...input,
      hasIdConflict: input.exportBlocked === "conflict",
      isAnonymous: !input.id,
      listenerPort: listenerInfo?.port ?? liveSocket?.port ?? null,
      listenerHost: listenerInfo?.host ?? liveSocket?.address ?? null,
      needsTuic,
      assignment,
      plan,
      binding,
      mergedRules:
        input.enabled && input.target === "auto"
          ? buildMergedRules(assignment, plan)
          : [],
      fetches,
      observed: observedStats,
      attentionKind,
      priorityRank: ATTENTION_PRIORITY[attentionKind],
    };
  };

  for (const device of accounts?.rows ?? []) {
    const identityKey = `${device.protocol}/${device.id}`;
    const rowKey = `${device.managed ? "managed" : "startup"}/${device.protocol}/${device.id || "__anonymous__"}`;
    if (device.id) {
      seenIdentities.add(identityKey);
    }
    const binding = device.id ? bindingsByIdentity.get(identityKey) : undefined;
    const startupGate = device.managed
      ? null
      : resolveStartupBindingGate(doc, device.protocol, device.id);
    const resolvedTarget = startupGate ? startupGate.target : device.target;
    const resolvedEnabled = startupGate ? startupGate.enabled : device.enabled;
    const resolvedName = device.managed
      ? device.name || device.id || ""
      : (binding && typeof binding.device === "string" && binding.device) ||
        device.id ||
        "";
    const resolvedExportBlocked: Device["export_blocked"] = device.managed
      ? device.export_blocked
      : device.export_blocked === "missing_credentials" ||
          device.export_blocked === "conflict"
        ? device.export_blocked
        : resolvedTarget === "auto" &&
            STARTUP_FEED_PROTOCOLS.has(device.protocol)
          ? null
          : "requires_auto";
    rows.push(
      makeView({
        rowKey,
        identityKey,
        id: device.id,
        protocol: device.protocol,
        name: resolvedName,
        managed: device.managed,
        target: resolvedTarget,
        enabled: resolvedEnabled,
        available: device.available,
        online: device.online,
        last: device.last,
        ip: device.ip,
        up: device.up,
        down: device.down,
        exportBlocked: resolvedExportBlocked,
      }),
    );
  }

  const extraIdentities = new Set<string>([
    ...bindingsByIdentity.keys(),
    ...assignmentsByIdentity.keys(),
    ...Object.keys(observed?.fetches ?? {}),
    ...Object.keys(observed?.accounts ?? {}),
  ]);

  for (const identityKey of extraIdentities) {
    if (seenIdentities.has(identityKey)) continue;
    const slashIndex = identityKey.indexOf("/");
    if (slashIndex <= 0) continue;
    const protocol = identityKey.slice(0, slashIndex);
    const user = identityKey.slice(slashIndex + 1);
    if (!user) continue;
    const binding = bindingsByIdentity.get(identityKey);
    const target =
      binding && typeof binding.target === "string"
        ? binding.target
        : "inherit";
    const available =
      activeListeners.some((listener) => listener.protocol === protocol) ||
      socketMap.has(protocol);
    const deviceLabel =
      (binding && typeof binding.device === "string" && binding.device) || user;
    rows.push(
      makeView({
        rowKey: `policy/${identityKey}`,
        identityKey,
        id: user,
        protocol,
        name: deviceLabel,
        managed: false,
        target,
        enabled: target !== "deny",
        available,
        online: false,
        last: null,
        ip: null,
        up: 0,
        down: 0,
        exportBlocked: target === "auto" ? null : "requires_auto",
      }),
    );
  }

  rows.sort((left, right) => {
    if (left.priorityRank !== right.priorityRank) {
      return left.priorityRank - right.priorityRank;
    }
    if (left.online !== right.online) {
      return left.online ? -1 : 1;
    }
    return left.name.localeCompare(right.name);
  });

  return rows;
}

export function buildOverviewStats(
  publishedRevision: number,
  deviceViews: DeviceView[],
  accounts: Accounts | undefined,
  liveListeners: SocketInfo[] | undefined,
): PolicyOverviewStats {
  const countsByAttention: Record<AttentionKind, number> = {
    listener_blocked: 0,
    version_mixed: 0,
    behind_revision: 0,
    shared_only: 0,
    partial_fetch: 0,
    no_fetch_recorded: 0,
    fetched_unconfirmed: 0,
    fixed_or_disabled: 0,
  };

  let autoDevices = 0;
  let observedActive = 0;

  for (const device of deviceViews) {
    countsByAttention[device.attentionKind] += 1;
    if (device.enabled && device.target === "auto") {
      autoDevices += 1;
    }
    if ((device.observed?.decisions ?? 0) > 0) {
      observedActive += 1;
    }
  }

  const activeListenerSet = new Set<string>([
    ...(accounts?.listeners.map((listener) => listener.protocol) ?? []),
    ...(liveListeners?.map((socket) => socket.protocol) ?? []),
  ]);

  const attentionCount =
    countsByAttention.listener_blocked +
    countsByAttention.version_mixed +
    countsByAttention.behind_revision +
    countsByAttention.shared_only +
    countsByAttention.partial_fetch;

  return {
    publishedRevision,
    totalDevices: deviceViews.length,
    autoDevices,
    fullyFetchedUnconfirmed: countsByAttention.fetched_unconfirmed,
    attentionCount,
    observedActive,
    countsByAttention,
    needsTuicGlobal:
      activeListenerSet.has("wireguard") && !activeListenerSet.has("tuic"),
    hasSupportedListeners: (accounts?.listeners ?? []).some(
      (listener) => listener.supported,
    ),
    activeListenerProtocols: Array.from(activeListenerSet),
  };
}

export function summarizeRollbackFetchEvidence(
  deviceViews: DeviceView[],
  publishedRevision: number,
): RollbackFetchEvidenceSummary {
  let autoDevices = 0;
  let completeCurrentPullDevices = 0;
  let partialCurrentPullDevices = 0;
  let noCurrentPullEvidenceDevices = 0;

  for (const device of deviceViews) {
    if (!device.enabled || device.target !== "auto") {
      continue;
    }
    autoDevices += 1;

    let currentRoleHits = 0;
    for (const role of ALL_ROLES) {
      if (device.fetches.roles[role.key]?.revision === publishedRevision) {
        currentRoleHits += 1;
      }
    }

    if (
      currentRoleHits === ALL_ROLES.length &&
      !device.fetches.mixed &&
      device.fetches.revisionKeys.length === 1 &&
      device.fetches.revisionKeys[0] === publishedRevision
    ) {
      completeCurrentPullDevices += 1;
    } else if (currentRoleHits > 0) {
      partialCurrentPullDevices += 1;
    } else {
      noCurrentPullEvidenceDevices += 1;
    }
  }

  return {
    autoDevices,
    completeCurrentPullDevices,
    partialCurrentPullDevices,
    noCurrentPullEvidenceDevices,
  };
}

export function canConfirmRollbackTarget(
  input: RollbackConfirmGuardInput,
): boolean {
  const {
    pendingTargetRev,
    pendingBaseRev,
    activePreviewRev,
    currentRevision,
  } = input;
  if (input.dirty || input.busy) return false;
  if (pendingTargetRev === null || activePreviewRev === null) return false;
  if (pendingTargetRev !== activePreviewRev) return false;
  if (pendingBaseRev !== currentRevision) return false;
  return input.availableHistoryRevs.includes(pendingTargetRev);
}

export function getSetEntries(entity: Entity): string[] {
  return Array.isArray(entity.entries) ? entity.entries : [];
}

export function getGroupOptions(entity: Entity): string[] {
  return Array.isArray(entity.options) ? entity.options : [];
}

export function buildFeedUrls(): Array<{ role: RoleMeta; url: string }> {
  return ALL_ROLES.map((role) => {
    const query =
      role.group === "shared"
        ? `rule=${role.key.slice("shared:".length)}`
        : `policy=${role.key.slice("policy:".length)}`;
    return {
      role,
      url: `http://rules.bifrost.invalid/v1/rules?client=sing-box&format=source&${query}`,
    };
  });
}

export function collectSampleHosts(doc: Policy, device: DeviceView): string[] {
  const candidates: string[] = [];
  const pushUnique = (pattern: string) => {
    const cleaned = pattern.trim().replace(/^\.+/, "");
    if (!cleaned || candidates.includes(cleaned)) return;
    candidates.push(cleaned);
  };

  for (const rule of device.assignment?.rules ?? []) {
    pushUnique(rule.pattern);
  }
  for (const rule of device.plan?.rules ?? []) {
    pushUnique(rule.pattern);
  }
  for (const route of doc.routes) {
    const foundSet = doc.sets.find(
      (item) => String(item.id ?? "") === String(route.set ?? ""),
    );
    if (!foundSet) continue;
    for (const entry of getSetEntries(foundSet).slice(0, 2)) {
      pushUnique(entry);
    }
  }
  if (candidates.length < 4) {
    pushUnique("unknown.site.example");
  }
  return candidates.slice(0, 6);
}
