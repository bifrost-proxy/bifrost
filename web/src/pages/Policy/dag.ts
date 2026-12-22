import type {
  AccountRule,
  Assignment,
  Entity,
  Plan,
  Policy,
} from "../../api/policy";
import {
  getGroupOptions,
  getSetEntries,
  isIpOrCidr,
  resolveStartupBindingGate,
  type DeviceView,
} from "./model";
import {
  detectSharedRouteOverlaps,
  type DagOverlapNotice,
} from "./dagOverlap";

export type { DagOverlapNotice } from "./dagOverlap";

export type PolicyScope =
  | { kind: "global" }
  | { kind: "plan"; planId: string }
  | { kind: "assignment"; protocol: string; user: string };

export type DagPerspective = "client" | "gateway";

export type DagDnsKey = "cn" | "global" | "system" | "fakeip" | "ipv4";

export type DagEntityRef =
  | { kind: "global_entry" }
  | { kind: "plan_entry"; planId: string }
  | { kind: "assignment_entry"; protocol: string; user: string }
  | { kind: "route"; routeIndex: number; setId: string; groupId: string }
  | { kind: "plan_rule"; planId: string; ruleIndex: number }
  | {
      kind: "assignment_rule";
      protocol: string;
      user: string;
      ruleIndex: number;
    }
  | { kind: "group"; groupId: string }
  | { kind: "node"; nodeId: string }
  | {
      kind: "builtin_exit";
      target: "local" | "direct" | "gateway" | "reject" | "deny" | "inherit";
    }
  | { kind: "fallback" }
  | { kind: "inherit_global" }
  | { kind: "gateway_continue" }
  | { kind: "client_private_ip" }
  | { kind: "dns"; dnsKey: DagDnsKey }
  | {
      kind: "broken";
      missingKind: "set" | "group" | "node" | "plan";
      missingId: string;
      fromLabel: string;
    };

export interface DagNode {
  id: string;
  column: "entry" | "match" | "group" | "exit" | "dns";
  title: string;
  subtitle: string;
  meta?: string[];
  rank?: number;
  tone: "default" | "primary" | "muted" | "warn" | "danger";
  broken?: boolean;
  collapsible?: boolean;
  isFallback?: boolean;
  entityRef: DagEntityRef;
}

export interface DagEdge {
  id: string;
  from: string;
  to: string;
  kind: "route" | "fallback" | "dns" | "inherit" | "broken" | "divergence";
  label?: string;
  dashed?: boolean;
}

export interface DagBrokenRef {
  id: string;
  missingKind: "set" | "group" | "node" | "plan";
  missingId: string;
  sourceLabel: string;
}

export interface PolicyListEntry {
  key: string;
  scope: PolicyScope;
  title: string;
  subtitle: string;
  ruleCount: number;
  accountCount: number;
  dnsKeys: DagDnsKey[];
  brokenCount: number;
  hasOverlap: boolean;
  isEmpty: boolean;
  gateLabel?: string;
}

export interface PolicyDagProjection {
  scope: PolicyScope;
  perspective: DagPerspective;
  isEmpty: boolean;
  gateShortCircuit: {
    target: string;
    enabled: boolean;
    reason: "disabled" | "deny" | "fixed" | "inherit";
  } | null;
  entryNode: DagNode;
  matchNodes: DagNode[];
  groupNodes: DagNode[];
  exitNodes: DagNode[];
  dnsNodes: DagNode[];
  edges: DagEdge[];
  overlaps: DagOverlapNotice[];
  brokenRefs: DagBrokenRef[];
  hasPerspectiveDivergence: boolean;
  ipBypassedCount: number;
  dnsFeedSources: Record<DagDnsKey, string[]>;
  dnsPrecedenceOrder: DagDnsKey[];
}

const BUILTIN_EXITS = new Set([
  "local",
  "direct",
  "gateway",
  "reject",
  "deny",
  "inherit",
  "auto",
]);

const DNS_PRECEDENCE_ORDER: DagDnsKey[] = [
  "ipv4",
  "fakeip",
  "cn",
  "global",
  "system",
];

export function scopeKey(scope: PolicyScope): string {
  if (scope.kind === "global") return "global";
  if (scope.kind === "plan") return `plan:${scope.planId}`;
  return `assignment:${scope.protocol}/${scope.user}`;
}

function routeTransportDns(
  isLocal: boolean,
  transport: string,
): { primary: DagDnsKey; extraIpv4: boolean } {
  if (isLocal) {
    return { primary: "cn", extraIpv4: false };
  }
  if (transport === "tcp") {
    return { primary: "global", extraIpv4: true };
  }
  if (transport === "fakeip" || transport === "fakeip-tcp") {
    return { primary: "fakeip", extraIpv4: false };
  }
  return { primary: "global", extraIpv4: false };
}

function resolveAccountGateForScope(
  doc: Policy,
  protocol: string,
  user: string,
  deviceViews: DeviceView[],
): { target: string; enabled: boolean; managed: boolean } {
  const identity = `${protocol}/${user}`;
  const found = deviceViews.find((view) => view.identityKey === identity);
  if (found && found.managed) {
    return { target: found.target, enabled: found.enabled, managed: true };
  }
  const startupGate = resolveStartupBindingGate(doc, protocol, user);
  return {
    target: startupGate.target,
    enabled: startupGate.enabled,
    managed: false,
  };
}

function setHasDomainOrSrs(setEntity: Entity): boolean {
  if (typeof setEntity.srs === "string" && setEntity.srs.trim().length > 0) {
    return true;
  }
  if (Array.isArray(setEntity.srs) && setEntity.srs.length > 0) {
    return true;
  }
  const entries = getSetEntries(setEntity);
  for (const entry of entries) {
    if (!isIpOrCidr(entry)) return true;
  }
  return false;
}

function sortDnsKeys(dnsSet: Set<DagDnsKey>): DagDnsKey[] {
  return DNS_PRECEDENCE_ORDER.filter((key) => dnsSet.has(key));
}

function collectRuleSummary(
  rules: AccountRule[],
  nodeIds: Set<string>,
  dnsSet: Set<DagDnsKey>,
): number {
  let brokenCount = 0;
  for (const rule of rules) {
    if (
      rule.target &&
      !BUILTIN_EXITS.has(rule.target) &&
      !nodeIds.has(rule.target)
    ) {
      brokenCount += 1;
    }
    if (!isIpOrCidr(rule.pattern)) {
      if (
        rule.dns === "cn" ||
        rule.dns === "global" ||
        rule.dns === "system" ||
        rule.dns === "fakeip"
      ) {
        dnsSet.add(rule.dns);
      } else if (rule.target === "local") {
        dnsSet.add("cn");
      } else if (rule.target && rule.target !== "reject") {
        dnsSet.add("global");
      }
      if (rule.ipv4_only === true) {
        dnsSet.add("ipv4");
      }
    }
  }
  return brokenCount;
}

export function buildPolicyListItems(
  doc: Policy,
  deviceViews: DeviceView[],
): PolicyListEntry[] {
  const entries: PolicyListEntry[] = [];
  const setsById = new Map<string, Entity>();
  for (const item of doc.sets) {
    setsById.set(String(item.id ?? ""), item);
  }
  const groupsById = new Map<string, Entity>();
  for (const item of doc.groups) {
    groupsById.set(String(item.id ?? ""), item);
  }
  const nodeIds = new Set<string>();
  for (const item of doc.nodes) {
    nodeIds.add(String(item.id ?? ""));
  }
  const plansById = new Map<string, Plan>();
  for (const plan of doc.plans ?? []) {
    plansById.set(plan.id, plan);
  }
  const assignedCountByPlan = new Map<string, number>();
  for (const assignment of doc.assignments ?? []) {
    if (assignment.plan) {
      assignedCountByPlan.set(
        assignment.plan,
        (assignedCountByPlan.get(assignment.plan) ?? 0) + 1,
      );
    }
  }

  const autoAccountCount = deviceViews.filter((view) => {
    const gate = view.managed
      ? { target: view.target, enabled: view.enabled }
      : resolveStartupBindingGate(doc, view.protocol, view.id);
    return gate.enabled && gate.target === "auto";
  }).length;

  const globalDnsSet = new Set<DagDnsKey>(["cn"]);
  const checkedGroupExits = new Set<string>();
  let globalBrokenCount = 0;
  for (const route of doc.routes) {
    const setId = String(route.set ?? "");
    const groupId = String(route.group ?? "");
    const setEntity = setsById.get(setId);
    const groupEntity = groupsById.get(groupId);
    if (!setEntity) {
      globalBrokenCount += 1;
    }
    if (!groupEntity) {
      globalBrokenCount += 1;
      continue;
    }
    const defaultTarget = String(groupEntity.default ?? "auto");
    const isLocalGroup = defaultTarget === "local";
    const options = getGroupOptions(groupEntity);
    const exitTargets = options.length > 0 ? options : [defaultTarget];
    for (const target of exitTargets) {
      const edgeKey = `${groupId}->${target}`;
      if (checkedGroupExits.has(edgeKey)) continue;
      checkedGroupExits.add(edgeKey);
      if (!BUILTIN_EXITS.has(target) && !nodeIds.has(target)) {
        globalBrokenCount += 1;
      }
    }
    if (setEntity && setHasDomainOrSrs(setEntity)) {
      const transport = String(route.transport ?? "standard");
      const dnsInfo = routeTransportDns(isLocalGroup, transport);
      globalDnsSet.add(dnsInfo.primary);
      if (dnsInfo.extraIpv4) {
        globalDnsSet.add("ipv4");
      }
    }
  }
  const globalHasOverlap = detectSharedRouteOverlaps(doc, true).length > 0;

  entries.push({
    key: "global",
    scope: { kind: "global" },
    title: "global",
    subtitle: `${doc.routes.length} routes · ${doc.sets.length} sets · ${doc.groups.length} groups · ${doc.nodes.length} nodes`,
    ruleCount: doc.routes.length,
    accountCount: autoAccountCount,
    dnsKeys: sortDnsKeys(globalDnsSet),
    brokenCount: globalBrokenCount,
    hasOverlap: globalHasOverlap,
    isEmpty: doc.routes.length === 0,
  });

  for (const plan of doc.plans ?? []) {
    const planScope: PolicyScope = { kind: "plan", planId: plan.id };
    const assignedCount = assignedCountByPlan.get(plan.id) ?? 0;
    const planDnsSet = new Set<DagDnsKey>(["cn"]);
    const planBrokenCount = collectRuleSummary(plan.rules, nodeIds, planDnsSet);
    entries.push({
      key: scopeKey(planScope),
      scope: planScope,
      title: plan.id,
      subtitle: `${plan.rules.length} rules · ${assignedCount} accounts`,
      ruleCount: plan.rules.length,
      accountCount: assignedCount,
      dnsKeys: sortDnsKeys(planDnsSet),
      brokenCount: planBrokenCount,
      hasOverlap: false,
      isEmpty: plan.rules.length === 0,
    });
  }

  for (const assignment of doc.assignments ?? []) {
    const assignmentScope: PolicyScope = {
      kind: "assignment",
      protocol: assignment.protocol,
      user: assignment.user,
    };
    const gate = resolveAccountGateForScope(
      doc,
      assignment.protocol,
      assignment.user,
      deviceViews,
    );
    const isAuto = gate.enabled && gate.target === "auto";
    const assignmentDnsSet = new Set<DagDnsKey>();
    let assignmentBrokenCount = 0;
    let assignmentIsEmpty = assignment.rules.length === 0 && !assignment.plan;
    if (!isAuto) {
      const exitTarget =
        !gate.enabled || gate.target === "deny" ? "reject" : gate.target;
      if (!BUILTIN_EXITS.has(exitTarget) && !nodeIds.has(exitTarget)) {
        assignmentBrokenCount += 1;
      }
    } else {
      assignmentDnsSet.add("cn");
      assignmentBrokenCount += collectRuleSummary(
        assignment.rules,
        nodeIds,
        assignmentDnsSet,
      );
      const inheritedPlan = assignment.plan
        ? (plansById.get(assignment.plan) ?? null)
        : null;
      if (assignment.plan && !inheritedPlan) {
        assignmentBrokenCount += 1;
      } else if (inheritedPlan) {
        assignmentBrokenCount += collectRuleSummary(
          inheritedPlan.rules,
          nodeIds,
          assignmentDnsSet,
        );
      }
      assignmentIsEmpty =
        assignment.rules.length === 0 &&
        (inheritedPlan?.rules.length ?? 0) === 0;
    }
    entries.push({
      key: scopeKey(assignmentScope),
      scope: assignmentScope,
      title: `${assignment.protocol}/${assignment.user}`,
      subtitle: assignment.plan
        ? `plan:${assignment.plan} · ${assignment.rules.length} rules`
        : `${assignment.rules.length} rules`,
      ruleCount: assignment.rules.length,
      accountCount: 1,
      dnsKeys: sortDnsKeys(assignmentDnsSet),
      brokenCount: assignmentBrokenCount,
      hasOverlap: false,
      isEmpty: assignmentIsEmpty,
      gateLabel: !gate.enabled ? "disabled" : gate.target,
    });
  }

  return entries;
}

export function buildPolicyDag(
  doc: Policy,
  scope: PolicyScope,
  perspective: DagPerspective,
  deviceViews: DeviceView[],
): PolicyDagProjection {
  const setsById = new Map<string, Entity>();
  for (const item of doc.sets) {
    setsById.set(String(item.id ?? ""), item);
  }
  const groupsById = new Map<string, Entity>();
  for (const item of doc.groups) {
    groupsById.set(String(item.id ?? ""), item);
  }
  const nodesById = new Map<string, Entity>();
  for (const item of doc.nodes) {
    nodesById.set(String(item.id ?? ""), item);
  }
  const plansById = new Map<string, Plan>();
  for (const plan of doc.plans ?? []) {
    plansById.set(plan.id, plan);
  }

  const matchNodes: DagNode[] = [];
  const groupNodesMap = new Map<string, DagNode>();
  const exitNodesMap = new Map<string, DagNode>();
  const edges: DagEdge[] = [];
  const brokenRefs: DagBrokenRef[] = [];
  const dnsFeedSources: Record<DagDnsKey, string[]> = {
    cn: [],
    global: [],
    system: [],
    fakeip: [],
    ipv4: [],
  };
  let ipBypassedCount = 0;
  let hasNonFixedGroup = false;
  let hasRemoteSrs = false;
  let hasSharedIp = false;

  const recordDns = (
    key: DagDnsKey,
    sourceNodeId: string,
    sourceLabel: string,
    edgeLabel?: string,
  ) => {
    if (perspective !== "client") return;
    if (!dnsFeedSources[key].includes(sourceLabel)) {
      dnsFeedSources[key].push(sourceLabel);
    }
    const edgeId = `dns:${sourceNodeId}->dns:${key}`;
    if (!edges.some((edge) => edge.id === edgeId)) {
      edges.push({
        id: edgeId,
        from: sourceNodeId,
        to: `dns:${key}`,
        kind: "dns",
        label: edgeLabel,
        dashed: true,
      });
    }
  };

  const ensureGatewayContinueExit = (): string => {
    const id = "exit:gateway-continue";
    if (!exitNodesMap.has(id)) {
      exitNodesMap.set(id, {
        id,
        column: "exit",
        title: "gateway_continue",
        subtitle: "continue to later rules",
        tone: "muted",
        entityRef: { kind: "gateway_continue" },
      });
    }
    return id;
  };

  const ensureInheritGlobalExit = (): string => {
    const id = "exit:inherit-global";
    if (!exitNodesMap.has(id)) {
      exitNodesMap.set(id, {
        id,
        column: "exit",
        title: "inherit_global",
        subtitle: `routes:${doc.routes.length}`,
        tone: "muted",
        entityRef: { kind: "inherit_global" },
      });
    }
    return id;
  };

  const appendClientPrivateIpCondition = (parentEntryId: string) => {
    if (perspective !== "client" || ipBypassedCount === 0) return;
    const condId = "match:client-private-ip";
    matchNodes.push({
      id: condId,
      column: "match",
      title: "ip_is_private",
      subtitle: "after account-reject, before account-tcp/gateway",
      tone: "muted",
      isFallback: true,
      entityRef: { kind: "client_private_ip" },
    });
    edges.push({
      id: `edge:${parentEntryId}->${condId}`,
      from: parentEntryId,
      to: condId,
      kind: "inherit",
      dashed: true,
    });
    const localExit = ensureExitNode("local", "sing-box ip_is_private");
    edges.push({
      id: `edge:${condId}->${localExit.nodeId}`,
      from: condId,
      to: localExit.nodeId,
      kind: "inherit",
      label: "ip_is_private",
      dashed: true,
    });
  };

  const ensureExitNode = (
    rawTarget: string,
    sourceLabel: string,
  ): { nodeId: string; broken: boolean } => {
    if (
      rawTarget === "local" ||
      rawTarget === "direct" ||
      rawTarget === "gateway" ||
      rawTarget === "reject" ||
      rawTarget === "deny" ||
      rawTarget === "inherit"
    ) {
      const id = `exit:builtin:${rawTarget}`;
      if (!exitNodesMap.has(id)) {
        exitNodesMap.set(id, {
          id,
          column: "exit",
          title: rawTarget,
          subtitle: "builtin",
          tone:
            rawTarget === "reject" || rawTarget === "deny"
              ? "danger"
              : rawTarget === "inherit"
                ? "muted"
                : "default",
          entityRef: { kind: "builtin_exit", target: rawTarget },
        });
      }
      return { nodeId: id, broken: false };
    }
    if (rawTarget === "auto") {
      return ensureExitNode("inherit", sourceLabel);
    }
    const nodeEntity = nodesById.get(rawTarget);
    if (nodeEntity) {
      const id = `exit:node:${rawTarget}`;
      if (!exitNodesMap.has(id)) {
        exitNodesMap.set(id, {
          id,
          column: "exit",
          title: rawTarget,
          subtitle: String(nodeEntity.endpoint ?? ""),
          meta: nodeEntity.credential
            ? [`cred:${String(nodeEntity.credential)}`]
            : [],
          tone: "primary",
          entityRef: { kind: "node", nodeId: rawTarget },
        });
      }
      return { nodeId: id, broken: false };
    }
    const brokenId = `exit:broken:node:${rawTarget}`;
    if (!exitNodesMap.has(brokenId)) {
      exitNodesMap.set(brokenId, {
        id: brokenId,
        column: "exit",
        title: rawTarget || "(empty)",
        subtitle: "missing_node",
        tone: "danger",
        broken: true,
        entityRef: {
          kind: "broken",
          missingKind: "node",
          missingId: rawTarget,
          fromLabel: sourceLabel,
        },
      });
    }
    brokenRefs.push({
      id: `broken:node:${rawTarget}:${sourceLabel}`,
      missingKind: "node",
      missingId: rawTarget,
      sourceLabel,
    });
    return { nodeId: brokenId, broken: true };
  };

  const overlaps =
    scope.kind === "global" ? detectSharedRouteOverlaps(doc) : [];
  const overlapRouteIndices = new Set<number>();
  for (const ov of overlaps) {
    overlapRouteIndices.add(ov.firstRouteIndex);
    overlapRouteIndices.add(ov.secondRouteIndex);
  }

  let gateShortCircuit: PolicyDagProjection["gateShortCircuit"] = null;
  let entryNode: DagNode;
  let isEmpty = false;

  if (scope.kind === "global") {
    const autoCount = deviceViews.filter((view) => {
      const gate = view.managed
        ? { target: view.target, enabled: view.enabled }
        : resolveStartupBindingGate(doc, view.protocol, view.id);
      return gate.enabled && gate.target === "auto";
    }).length;
    entryNode = {
      id: "entry:global",
      column: "entry",
      title: "global",
      subtitle: `auto:${autoCount}`,
      meta: [`routes:${doc.routes.length}`, `nodes:${doc.nodes.length}`],
      tone: "primary",
      entityRef: { kind: "global_entry" },
    };
    isEmpty = doc.routes.length === 0;

    doc.routes.forEach((route, routeIndex) => {
      const setId = String(route.set ?? "");
      const groupId = String(route.group ?? "");
      const transport = String(route.transport ?? "standard");
      const setEntity = setsById.get(setId);
      const groupEntity = groupsById.get(groupId);
      const matchId = `match:route:${routeIndex}:${setId}`;
      const setEntries = setEntity ? getSetEntries(setEntity) : [];
      const ipEntries = setEntries.filter((entry) => isIpOrCidr(entry));
      if (ipEntries.length > 0) {
        hasSharedIp = true;
        ipBypassedCount += ipEntries.length;
      }
      if (setEntity?.srs) {
        hasRemoteSrs = true;
      }
      const hasDomainEntries =
        setEntries.some((entry) => !isIpOrCidr(entry)) ||
        Boolean(setEntity?.srs);
      const gatewaySrsOnlySkip =
        perspective === "gateway" &&
        Boolean(setEntity) &&
        setEntries.length === 0 &&
        Boolean(setEntity?.srs);
      const clientIpOnlySkip =
        perspective === "client" &&
        Boolean(setEntity) &&
        setEntries.length > 0 &&
        !hasDomainEntries;
      const isBrokenSet = !setEntity;
      if (isBrokenSet) {
        brokenRefs.push({
          id: `broken:set:${setId}:route#${routeIndex + 1}`,
          missingKind: "set",
          missingId: setId,
          sourceLabel: `route #${routeIndex + 1}`,
        });
      }
      const isOverlapping = overlapRouteIndices.has(routeIndex);
      const meta: string[] = [];
      if (setEntity) {
        meta.push(`entries:${setEntries.length}`);
        if (setEntity.srs) meta.push("srs");
        if (ipEntries.length > 0) meta.push(`ip:${ipEntries.length}`);
      } else {
        meta.push("missing_set");
      }
      if (transport !== "standard") {
        meta.push(transport);
      }
      if (isOverlapping) {
        meta.push("overlap");
      }

      matchNodes.push({
        id: matchId,
        column: "match",
        title: setId || `route #${routeIndex + 1}`,
        subtitle: gatewaySrsOnlySkip
          ? "client-only .srs · gateway continues"
          : clientIpOnlySkip
            ? `${setEntries.slice(0, 2).join(", ")} · skipped on client shared feeds`
            : setEntries.slice(0, 2).join(", ") ||
              (setEntity?.srs ? "remote .srs" : "—"),
        meta,
        rank: routeIndex + 1,
        tone: isBrokenSet
          ? "danger"
          : isOverlapping || clientIpOnlySkip
            ? "warn"
            : gatewaySrsOnlySkip
              ? "muted"
              : "default",
        broken: isBrokenSet,
        entityRef: isBrokenSet
          ? {
              kind: "broken",
              missingKind: "set",
              missingId: setId,
              fromLabel: `route #${routeIndex + 1}`,
            }
          : { kind: "route", routeIndex, setId, groupId },
      });

      edges.push({
        id: `edge:${entryNode.id}->${matchId}`,
        from: entryNode.id,
        to: matchId,
        kind: isBrokenSet ? "broken" : "route",
        label: `#${routeIndex + 1}`,
        dashed: isBrokenSet,
      });

      if (gatewaySrsOnlySkip) {
        const continueId = ensureGatewayContinueExit();
        edges.push({
          id: `edge:${matchId}->${continueId}`,
          from: matchId,
          to: continueId,
          kind: "inherit",
          dashed: true,
        });
      } else if (!groupEntity) {
        const brokenGroupId = `group:broken:${groupId}`;
        if (!groupNodesMap.has(brokenGroupId)) {
          groupNodesMap.set(brokenGroupId, {
            id: brokenGroupId,
            column: "group",
            title: groupId || "(empty)",
            subtitle: "missing_group",
            tone: "danger",
            broken: true,
            entityRef: {
              kind: "broken",
              missingKind: "group",
              missingId: groupId,
              fromLabel: `route #${routeIndex + 1} (${setId})`,
            },
          });
        }
        brokenRefs.push({
          id: `broken:group:${groupId}:route#${routeIndex + 1}`,
          missingKind: "group",
          missingId: groupId,
          sourceLabel: `route #${routeIndex + 1} (${setId})`,
        });
        edges.push({
          id: `edge:${matchId}->${brokenGroupId}`,
          from: matchId,
          to: brokenGroupId,
          kind: "broken",
          dashed: true,
        });
      } else {
        const gNodeId = `group:${groupId}`;
        const mode = String(groupEntity.mode ?? "select");
        const defaultTarget = String(groupEntity.default ?? "auto");
        const options = getGroupOptions(groupEntity);
        if (mode !== "fixed" && options.length > 1) {
          hasNonFixedGroup = true;
        }
        if (!groupNodesMap.has(gNodeId)) {
          groupNodesMap.set(gNodeId, {
            id: gNodeId,
            column: "group",
            title: groupId,
            subtitle: `${mode} · default:${defaultTarget}`,
            meta: options.slice(0, 3),
            tone: "default",
            entityRef: { kind: "group", groupId },
          });
        }
        edges.push({
          id: `edge:${matchId}->${gNodeId}`,
          from: matchId,
          to: gNodeId,
          kind:
            (isOverlapping && perspective === "client") || clientIpOnlySkip
              ? "divergence"
              : "route",
          dashed:
            (isOverlapping && perspective === "client") || clientIpOnlySkip,
        });

        const isLocalGroup = defaultTarget === "local";
        const exitTargets =
          perspective === "gateway"
            ? [
                defaultTarget === "auto" || isLocalGroup
                  ? "inherit"
                  : defaultTarget,
              ]
            : options.length > 0
              ? options
              : [defaultTarget];
        for (const target of exitTargets) {
          const exitInfo = ensureExitNode(target, `group ${groupId}`);
          const edgeId = `edge:${gNodeId}->${exitInfo.nodeId}`;
          if (!edges.some((edge) => edge.id === edgeId)) {
            edges.push({
              id: edgeId,
              from: gNodeId,
              to: exitInfo.nodeId,
              kind: exitInfo.broken ? "broken" : "route",
              label: target === defaultTarget ? "default" : undefined,
              dashed: exitInfo.broken || target !== defaultTarget,
            });
          }
        }

        if (hasDomainEntries) {
          const dnsInfo = routeTransportDns(isLocalGroup, transport);
          recordDns(
            dnsInfo.primary,
            matchId,
            `#${routeIndex + 1} ${setId}`,
            transport !== "standard" ? transport : undefined,
          );
          if (dnsInfo.extraIpv4) {
            recordDns("ipv4", matchId, `#${routeIndex + 1} ${setId}`, "tcp");
          }
        }
      }
    });

    const fallbackId = "match:fallback";
    matchNodes.push({
      id: fallbackId,
      column: "match",
      title: "fallback",
      subtitle: perspective === "client" ? "final: DIRECT + CN-DNS" : "inherit",
      tone: "muted",
      isFallback: true,
      entityRef: { kind: "fallback" },
    });
    edges.push({
      id: `edge:${entryNode.id}->${fallbackId}`,
      from: entryNode.id,
      to: fallbackId,
      kind: "fallback",
      dashed: true,
    });
    const fallbackExit = ensureExitNode(
      perspective === "client" ? "local" : "inherit",
      "fallback",
    );
    edges.push({
      id: `edge:${fallbackId}->${fallbackExit.nodeId}`,
      from: fallbackId,
      to: fallbackExit.nodeId,
      kind: "fallback",
      label: perspective === "client" ? "final: DIRECT" : "inherit",
      dashed: true,
    });
    if (perspective === "client") {
      recordDns("cn", fallbackId, "unmatched fallback", "final");
    }
  } else if (scope.kind === "plan") {
    const plan = plansById.get(scope.planId) ?? null;
    const assignedCount = (doc.assignments ?? []).filter(
      (item) => item.plan === scope.planId,
    ).length;
    entryNode = {
      id: `entry:plan:${scope.planId}`,
      column: "entry",
      title: scope.planId,
      subtitle: `accounts:${assignedCount}`,
      meta: [`rules:${plan?.rules.length ?? 0}`],
      tone: plan ? "primary" : "danger",
      broken: !plan,
      entityRef: plan
        ? { kind: "plan_entry", planId: scope.planId }
        : {
            kind: "broken",
            missingKind: "plan",
            missingId: scope.planId,
            fromLabel: "selected plan",
          },
    };
    if (!plan) {
      brokenRefs.push({
        id: `broken:plan:${scope.planId}`,
        missingKind: "plan",
        missingId: scope.planId,
        sourceLabel: "plan selection",
      });
    }
    const rules = plan?.rules ?? [];
    isEmpty = rules.length === 0;
    appendRuleBranch({
      rules,
      sourceKind: "plan_rule",
      planId: scope.planId,
      entryNodeId: entryNode.id,
      perspective,
      matchNodes,
      edges,
      ensureExitNode,
      ensureGatewayContinueExit,
      ensureInheritGlobalExit,
      recordDns,
      onIpBypass: () => {
        ipBypassedCount += 1;
      },
    });
    appendClientPrivateIpCondition(entryNode.id);
    const inheritId = "match:inherit-global";
    matchNodes.push({
      id: inheritId,
      column: "match",
      title: "inherit_global",
      subtitle: `routes:${doc.routes.length}`,
      tone: "muted",
      isFallback: true,
      entityRef: { kind: "inherit_global" },
    });
    edges.push({
      id: `edge:${entryNode.id}->${inheritId}`,
      from: entryNode.id,
      to: inheritId,
      kind: "inherit",
      dashed: true,
    });
    const inheritExit = ensureExitNode(
      perspective === "client" ? "local" : "inherit",
      "unmatched",
    );
    edges.push({
      id: `edge:${inheritId}->${inheritExit.nodeId}`,
      from: inheritId,
      to: inheritExit.nodeId,
      kind: "fallback",
      dashed: true,
    });
    if (perspective === "client") {
      recordDns("cn", inheritId, "unmatched fallback", "final");
    }
  } else {
    const identity = `${scope.protocol}/${scope.user}`;
    const assignment: Assignment | null =
      (doc.assignments ?? []).find(
        (item) =>
          item.protocol === scope.protocol && item.user === scope.user,
      ) ?? null;
    const gate = resolveAccountGateForScope(
      doc,
      scope.protocol,
      scope.user,
      deviceViews,
    );
    const isAuto = gate.enabled && gate.target === "auto";
    if (!isAuto) {
      gateShortCircuit = {
        target: gate.target,
        enabled: gate.enabled,
        reason: !gate.enabled
          ? gate.target === "deny"
            ? "deny"
            : "disabled"
          : gate.target === "inherit"
            ? "inherit"
            : "fixed",
      };
    }
    entryNode = {
      id: `entry:assignment:${identity}`,
      column: "entry",
      title: identity,
      subtitle: !gate.enabled
        ? "deny"
        : gate.target === "auto"
          ? "auto"
          : `gate:${gate.target}`,
      meta: assignment?.plan ? [`plan:${assignment.plan}`] : [],
      tone: !isAuto ? "warn" : "primary",
      entityRef: {
        kind: "assignment_entry",
        protocol: scope.protocol,
        user: scope.user,
      },
    };
    if (gateShortCircuit) {
      const exitTarget =
        gateShortCircuit.reason === "disabled" ||
        gateShortCircuit.reason === "deny"
          ? perspective === "gateway"
            ? "deny"
            : "reject"
          : gateShortCircuit.target;
      const exitInfo = ensureExitNode(exitTarget, `account ${identity}`);
      edges.push({
        id: `edge:${entryNode.id}->${exitInfo.nodeId}`,
        from: entryNode.id,
        to: exitInfo.nodeId,
        kind: exitInfo.broken ? "broken" : "route",
        label: gateShortCircuit.reason,
      });
    } else {
      const ownRules = assignment?.rules ?? [];
      const inheritedPlan = assignment?.plan
        ? (plansById.get(assignment.plan) ?? null)
        : null;
      if (assignment?.plan && !inheritedPlan) {
        const brokenPlanNodeId = `match:broken:plan:${assignment.plan}`;
        matchNodes.push({
          id: brokenPlanNodeId,
          column: "match",
          title: assignment.plan,
          subtitle: "missing_plan",
          tone: "danger",
          broken: true,
          entityRef: {
            kind: "broken",
            missingKind: "plan",
            missingId: assignment.plan,
            fromLabel: `assignment ${identity}`,
          },
        });
        brokenRefs.push({
          id: `broken:plan:${assignment.plan}:${identity}`,
          missingKind: "plan",
          missingId: assignment.plan,
          sourceLabel: `assignment ${identity}`,
        });
        edges.push({
          id: `edge:${entryNode.id}->${brokenPlanNodeId}`,
          from: entryNode.id,
          to: brokenPlanNodeId,
          kind: "broken",
          dashed: true,
        });
      }
      isEmpty =
        ownRules.length === 0 && (inheritedPlan?.rules.length ?? 0) === 0;
      appendRuleBranch({
        rules: ownRules,
        sourceKind: "assignment_rule",
        protocol: scope.protocol,
        user: scope.user,
        entryNodeId: entryNode.id,
        perspective,
        matchNodes,
        edges,
        ensureExitNode,
        ensureGatewayContinueExit,
        ensureInheritGlobalExit,
        recordDns,
        onIpBypass: () => {
          ipBypassedCount += 1;
        },
      });
      if (inheritedPlan) {
        appendRuleBranch({
          rules: inheritedPlan.rules,
          sourceKind: "plan_rule",
          planId: inheritedPlan.id,
          rankOffset: ownRules.length,
          entryNodeId: entryNode.id,
          perspective,
          matchNodes,
          edges,
          ensureExitNode,
          ensureGatewayContinueExit,
          ensureInheritGlobalExit,
          recordDns,
          onIpBypass: () => {
            ipBypassedCount += 1;
          },
        });
      }
      appendClientPrivateIpCondition(entryNode.id);
      const inheritId = "match:inherit-global";
      matchNodes.push({
        id: inheritId,
        column: "match",
        title: "inherit_global",
        subtitle: `routes:${doc.routes.length}`,
        tone: "muted",
        isFallback: true,
        entityRef: { kind: "inherit_global" },
      });
      edges.push({
        id: `edge:${entryNode.id}->${inheritId}`,
        from: entryNode.id,
        to: inheritId,
        kind: "inherit",
        dashed: true,
      });
      const inheritExit = ensureExitNode(
        perspective === "client" ? "local" : "inherit",
        "unmatched",
      );
      edges.push({
        id: `edge:${inheritId}->${inheritExit.nodeId}`,
        from: inheritId,
        to: inheritExit.nodeId,
        kind: "fallback",
        dashed: true,
      });
      if (perspective === "client") {
        recordDns("cn", inheritId, "unmatched fallback", "final");
      }
    }
  }

  const dnsNodes: DagNode[] = [];
  for (const key of DNS_PRECEDENCE_ORDER) {
    const sources = dnsFeedSources[key];
    if (sources.length === 0) continue;
    dnsNodes.push({
      id: `dns:${key}`,
      column: "dns",
      title: key,
      subtitle: sources.slice(0, 2).join(" · "),
      meta: [`sources:${sources.length}`],
      tone: key === "fakeip" || key === "ipv4" ? "warn" : "default",
      entityRef: { kind: "dns", dnsKey: key },
    });
  }

  const hasPerspectiveDivergence =
    overlaps.length > 0 ||
    hasNonFixedGroup ||
    hasRemoteSrs ||
    hasSharedIp;

  return {
    scope,
    perspective,
    isEmpty,
    gateShortCircuit,
    entryNode,
    matchNodes,
    groupNodes: Array.from(groupNodesMap.values()),
    exitNodes: Array.from(exitNodesMap.values()),
    dnsNodes,
    edges,
    overlaps,
    brokenRefs,
    hasPerspectiveDivergence,
    ipBypassedCount,
    dnsFeedSources,
    dnsPrecedenceOrder: dnsNodes.map((node) =>
      node.entityRef.kind === "dns" ? node.entityRef.dnsKey : "cn",
    ),
  };
}

function appendRuleBranch(params: {
  rules: AccountRule[];
  sourceKind: "plan_rule" | "assignment_rule";
  planId?: string;
  protocol?: string;
  user?: string;
  rankOffset?: number;
  entryNodeId: string;
  perspective: DagPerspective;
  matchNodes: DagNode[];
  edges: DagEdge[];
  ensureExitNode: (
    rawTarget: string,
    sourceLabel: string,
  ) => { nodeId: string; broken: boolean };
  ensureGatewayContinueExit: () => string;
  ensureInheritGlobalExit: () => string;
  recordDns: (
    key: DagDnsKey,
    sourceNodeId: string,
    sourceLabel: string,
    edgeLabel?: string,
  ) => void;
  onIpBypass: () => void;
}) {
  const {
    rules,
    sourceKind,
    planId,
    protocol,
    user,
    rankOffset = 0,
    entryNodeId,
    perspective,
    matchNodes,
    edges,
    ensureExitNode,
    ensureGatewayContinueExit,
    ensureInheritGlobalExit,
    recordDns,
    onIpBypass,
  } = params;

  rules.forEach((rule, index) => {
    const rank = rankOffset + index + 1;
    const nodeId = `match:${sourceKind}:${planId ?? `${protocol}/${user}`}:${index}`;
    const patternIsIp = isIpOrCidr(rule.pattern);
    if (patternIsIp) {
      onIpBypass();
    }
    const gatewayInapplicable = perspective === "gateway" && !rule.target;
    const meta: string[] = [];
    if (rule.target) meta.push(`target:${rule.target}`);
    if (rule.dns && !patternIsIp) meta.push(`dns:${rule.dns}`);
    if (rule.ipv4_only === true && !patternIsIp) meta.push("ipv4");
    if (rule.no_quic === true) meta.push("no-quic");
    if (rule.no_quic === false) meta.push("allow-quic");
    if (sourceKind === "plan_rule" && planId) meta.push(`plan:${planId}`);
    if (gatewayInapplicable) meta.push("gateway continues");

    matchNodes.push({
      id: nodeId,
      column: "match",
      title: rule.pattern,
      subtitle: meta.join(" · ") || "override",
      meta,
      rank,
      tone:
        rule.target === "reject"
          ? "danger"
          : gatewayInapplicable
            ? "muted"
            : "default",
      entityRef:
        sourceKind === "plan_rule"
          ? { kind: "plan_rule", planId: planId ?? "", ruleIndex: index }
          : {
              kind: "assignment_rule",
              protocol: protocol ?? "",
              user: user ?? "",
              ruleIndex: index,
            },
    });

    edges.push({
      id: `edge:${entryNodeId}->${nodeId}`,
      from: entryNodeId,
      to: nodeId,
      kind: "route",
      label: `#${rank}`,
    });

    if (perspective === "gateway") {
      if (!rule.target) {
        const continueId = ensureGatewayContinueExit();
        edges.push({
          id: `edge:${nodeId}->${continueId}`,
          from: nodeId,
          to: continueId,
          kind: "inherit",
          dashed: true,
        });
      } else if (rule.target === "local" || rule.target === "gateway") {
        const globalExitId = ensureInheritGlobalExit();
        edges.push({
          id: `edge:${nodeId}->${globalExitId}`,
          from: nodeId,
          to: globalExitId,
          kind: "inherit",
          dashed: true,
        });
      } else {
        const resolvedTarget = rule.target === "reject" ? "deny" : rule.target;
        const exitInfo = ensureExitNode(
          resolvedTarget,
          `${sourceKind} #${rank} (${rule.pattern})`,
        );
        edges.push({
          id: `edge:${nodeId}->${exitInfo.nodeId}`,
          from: nodeId,
          to: exitInfo.nodeId,
          kind: exitInfo.broken ? "broken" : "route",
          dashed: exitInfo.broken,
        });
      }
    } else if (rule.target) {
      const exitInfo = ensureExitNode(
        rule.target,
        `${sourceKind} #${rank} (${rule.pattern})`,
      );
      edges.push({
        id: `edge:${nodeId}->${exitInfo.nodeId}`,
        from: nodeId,
        to: exitInfo.nodeId,
        kind: exitInfo.broken ? "broken" : "route",
        dashed: exitInfo.broken,
      });
    } else {
      const globalExitId = ensureInheritGlobalExit();
      edges.push({
        id: `edge:${nodeId}->${globalExitId}`,
        from: nodeId,
        to: globalExitId,
        kind: "inherit",
        dashed: true,
      });
    }

    if (!patternIsIp) {
      if (
        rule.dns === "cn" ||
        rule.dns === "global" ||
        rule.dns === "system" ||
        rule.dns === "fakeip"
      ) {
        recordDns(rule.dns, nodeId, rule.pattern, rule.dns);
      } else if (rule.target === "local") {
        recordDns("cn", nodeId, rule.pattern);
      } else if (rule.target && rule.target !== "reject") {
        recordDns("global", nodeId, rule.pattern);
      }
      if (rule.ipv4_only === true) {
        recordDns("ipv4", nodeId, rule.pattern, "ipv4");
      }
    }
  });
}

export function isBuiltinExit(target: string): boolean {
  return BUILTIN_EXITS.has(target);
}
