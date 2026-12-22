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
  patternsOverlap,
  resolveStartupBindingGate,
  type DeviceView,
} from "./model";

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
      target: "local" | "direct" | "gateway" | "reject" | "inherit";
    }
  | { kind: "fallback" }
  | { kind: "inherit_global" }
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

export interface DagOverlapNotice {
  id: string;
  pattern: string;
  firstRouteIndex: number;
  firstSetId: string;
  secondRouteIndex: number;
  secondSetId: string;
  gatewaySummary: string;
  clientSummary: string;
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
  "inherit",
  "auto",
]);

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

function detectSharedRouteOverlaps(doc: Policy): DagOverlapNotice[] {
  const overlaps: DagOverlapNotice[] = [];
  const seen = new Set<string>();
  const setsById = new Map<string, Entity>();
  for (const item of doc.sets) {
    setsById.set(String(item.id ?? ""), item);
  }
  const groupsById = new Map<string, Entity>();
  for (const item of doc.groups) {
    groupsById.set(String(item.id ?? ""), item);
  }

  for (let firstIdx = 0; firstIdx < doc.routes.length; firstIdx += 1) {
    const firstRoute = doc.routes[firstIdx];
    const firstSetId = String(firstRoute.set ?? "");
    const firstSet = setsById.get(firstSetId);
    const firstGroup = groupsById.get(String(firstRoute.group ?? ""));
    if (!firstSet || !firstGroup) continue;
    const firstEntries = getSetEntries(firstSet).filter(
      (entry) => !isIpOrCidr(entry),
    );
    const firstIsLocal = String(firstGroup.default ?? "auto") === "local";
    const firstTransport = String(firstRoute.transport ?? "standard");

    for (
      let secondIdx = firstIdx + 1;
      secondIdx < doc.routes.length;
      secondIdx += 1
    ) {
      const secondRoute = doc.routes[secondIdx];
      const secondSetId = String(secondRoute.set ?? "");
      const secondSet = setsById.get(secondSetId);
      const secondGroup = groupsById.get(String(secondRoute.group ?? ""));
      if (!secondSet || !secondGroup) continue;
      const secondEntries = getSetEntries(secondSet).filter(
        (entry) => !isIpOrCidr(entry),
      );
      const secondIsLocal = String(secondGroup.default ?? "auto") === "local";
      const secondTransport = String(secondRoute.transport ?? "standard");

      const overlappingEntry = firstEntries.find((entryA) =>
        secondEntries.some((entryB) => patternsOverlap(entryA, entryB)),
      );
      if (!overlappingEntry) continue;

      const localOverridesGateway = !firstIsLocal && secondIsLocal;
      const ipv4OverridesFakeip =
        !firstIsLocal &&
        !secondIsLocal &&
        (firstTransport === "fakeip" || firstTransport === "fakeip-tcp") &&
        secondTransport === "tcp";
      const fakeipOverridesStandard =
        !firstIsLocal &&
        !secondIsLocal &&
        firstTransport === "standard" &&
        (secondTransport === "fakeip" || secondTransport === "fakeip-tcp");
      const tcpOverridesStandard =
        !firstIsLocal &&
        !secondIsLocal &&
        firstTransport === "standard" &&
        (secondTransport === "tcp" || secondTransport === "fakeip-tcp");

      if (
        !localOverridesGateway &&
        !ipv4OverridesFakeip &&
        !fakeipOverridesStandard &&
        !tcpOverridesStandard
      ) {
        continue;
      }

      const dedupKey = `${firstIdx}:${secondIdx}:${overlappingEntry}`;
      if (seen.has(dedupKey)) continue;
      seen.add(dedupKey);

      const gatewayExit =
        String(firstGroup.default ?? "auto") === "auto" || firstIsLocal
          ? "inherit"
          : String(firstGroup.default ?? "inherit");
      const clientSummary = localOverridesGateway
        ? "policy-local → DIRECT + CN-DNS"
        : ipv4OverridesFakeip
          ? "policy-ipv4 → Global-DNS + IPv4-only"
          : fakeipOverridesStandard
            ? "policy-fakeip → FakeIP"
            : "policy-tcp → no-QUIC";
      overlaps.push({
        id: dedupKey,
        pattern: overlappingEntry,
        firstRouteIndex: firstIdx,
        firstSetId,
        secondRouteIndex: secondIdx,
        secondSetId,
        gatewaySummary: `#${firstIdx + 1} ${firstSetId} → ${gatewayExit}`,
        clientSummary,
      });
    }
  }
  return overlaps;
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

export function buildPolicyListItems(
  doc: Policy,
  deviceViews: DeviceView[],
): PolicyListEntry[] {
  const entries: PolicyListEntry[] = [];

  const autoAccountCount = deviceViews.filter((view) => {
    const gate = view.managed
      ? { target: view.target, enabled: view.enabled }
      : resolveStartupBindingGate(doc, view.protocol, view.id);
    return gate.enabled && gate.target === "auto";
  }).length;

  const globalDag = buildPolicyDag(
    doc,
    { kind: "global" },
    "client",
    deviceViews,
  );
  entries.push({
    key: "global",
    scope: { kind: "global" },
    title: "global",
    subtitle: `${doc.routes.length} routes · ${doc.sets.length} sets · ${doc.groups.length} groups · ${doc.nodes.length} nodes`,
    ruleCount: doc.routes.length,
    accountCount: autoAccountCount,
    dnsKeys: globalDag.dnsNodes.map((node) =>
      node.entityRef.kind === "dns" ? node.entityRef.dnsKey : "cn",
    ),
    brokenCount: globalDag.brokenRefs.length,
    hasOverlap: globalDag.overlaps.length > 0,
    isEmpty: doc.routes.length === 0,
  });

  for (const plan of doc.plans ?? []) {
    const planScope: PolicyScope = { kind: "plan", planId: plan.id };
    const planDag = buildPolicyDag(doc, planScope, "client", deviceViews);
    const assignedCount = (doc.assignments ?? []).filter(
      (item) => item.plan === plan.id,
    ).length;
    entries.push({
      key: scopeKey(planScope),
      scope: planScope,
      title: plan.id,
      subtitle: `${plan.rules.length} rules · ${assignedCount} accounts`,
      ruleCount: plan.rules.length,
      accountCount: assignedCount,
      dnsKeys: planDag.dnsNodes.map((node) =>
        node.entityRef.kind === "dns" ? node.entityRef.dnsKey : "cn",
      ),
      brokenCount: planDag.brokenRefs.length,
      hasOverlap: planDag.overlaps.length > 0,
      isEmpty: plan.rules.length === 0,
    });
  }

  for (const assignment of doc.assignments ?? []) {
    const assignmentScope: PolicyScope = {
      kind: "assignment",
      protocol: assignment.protocol,
      user: assignment.user,
    };
    const assignmentDag = buildPolicyDag(
      doc,
      assignmentScope,
      "client",
      deviceViews,
    );
    const gate = resolveAccountGateForScope(
      doc,
      assignment.protocol,
      assignment.user,
      deviceViews,
    );
    entries.push({
      key: scopeKey(assignmentScope),
      scope: assignmentScope,
      title: `${assignment.protocol}/${assignment.user}`,
      subtitle: assignment.plan
        ? `plan:${assignment.plan} · ${assignment.rules.length} rules`
        : `${assignment.rules.length} rules`,
      ruleCount: assignment.rules.length,
      accountCount: 1,
      dnsKeys: assignmentDag.dnsNodes.map((node) =>
        node.entityRef.kind === "dns" ? node.entityRef.dnsKey : "cn",
      ),
      brokenCount: assignmentDag.brokenRefs.length,
      hasOverlap: assignmentDag.overlaps.length > 0,
      isEmpty: assignment.rules.length === 0 && !assignment.plan,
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

  const ensureExitNode = (
    rawTarget: string,
    sourceLabel: string,
  ): { nodeId: string; broken: boolean } => {
    if (
      rawTarget === "local" ||
      rawTarget === "direct" ||
      rawTarget === "gateway" ||
      rawTarget === "reject" ||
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
            rawTarget === "reject"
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
        subtitle:
          setEntries.slice(0, 2).join(", ") ||
          (setEntity?.srs ? "remote .srs" : "—"),
        meta,
        rank: routeIndex + 1,
        tone: isBrokenSet ? "danger" : isOverlapping ? "warn" : "default",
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

      if (!groupEntity) {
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
            isOverlapping && perspective === "client" ? "divergence" : "route",
          dashed: isOverlapping && perspective === "client",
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

        const hasDomainEntries =
          setEntries.some((entry) => !isIpOrCidr(entry)) ||
          Boolean(setEntity?.srs);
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
      recordDns,
      onIpBypass: () => {
        ipBypassedCount += 1;
      },
    });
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
          ? "reject"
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
          recordDns,
          onIpBypass: () => {
            ipBypassedCount += 1;
          },
        });
      }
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

  const dnsOrder: DagDnsKey[] = ["ipv4", "fakeip", "cn", "global", "system"];
  const dnsNodes: DagNode[] = [];
  for (const key of dnsOrder) {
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
    overlaps.length > 0 || hasNonFixedGroup || hasRemoteSrs || hasSharedIp;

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
    const meta: string[] = [];
    if (rule.target) meta.push(`target:${rule.target}`);
    if (rule.dns && !patternIsIp) meta.push(`dns:${rule.dns}`);
    if (rule.ipv4_only === true && !patternIsIp) meta.push("ipv4");
    if (rule.no_quic === true) meta.push("no-quic");
    if (rule.no_quic === false) meta.push("allow-quic");
    if (sourceKind === "plan_rule" && planId) meta.push(`plan:${planId}`);

    matchNodes.push({
      id: nodeId,
      column: "match",
      title: rule.pattern,
      subtitle: meta.join(" · ") || "override",
      meta,
      rank,
      tone: rule.target === "reject" ? "danger" : "default",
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

    if (rule.target) {
      const resolvedTarget =
        perspective === "gateway" &&
        (rule.target === "local" || rule.target === "gateway")
          ? "inherit"
          : perspective === "gateway" && rule.target === "reject"
            ? "reject"
            : rule.target;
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
