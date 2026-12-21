import type { AccountRule, Entity, Policy } from "../../api/policy";
import {
  getSetEntries,
  isIpOrCidr,
  matchesHost,
  type DeviceView,
  type HostSimulationResult,
} from "./model";

export function simulateDeviceHost(
  doc: Policy,
  device: DeviceView,
  rawHost: string,
): HostSimulationResult {
  const host = rawHost.trim().toLowerCase().replace(/\.$/, "");
  if (!host) {
    return {
      host: "",
      valid: false,
      layer: "unmatched",
      layerDetail: "",
      matchedPattern: null,
      matchedSetId: null,
      matchedGroupId: null,
      matchedRouteIndex: null,
      clientRouteKind: "fallback_direct",
      clientDns: "cn",
      clientDnsSource: null,
      noQuic: null,
      noQuicSource: null,
      ipv4Only: null,
      ipv4OnlySource: null,
      gatewayTarget: "inherit",
      unmatched: true,
      warnings: [],
    };
  }

  if (!device.enabled || device.target === "deny") {
    return {
      host,
      valid: true,
      layer: "gate",
      layerDetail: !device.enabled ? "disabled" : "deny",
      matchedPattern: null,
      matchedSetId: null,
      matchedGroupId: null,
      matchedRouteIndex: null,
      clientRouteKind: "blocked",
      clientDns: "none",
      clientDnsSource: null,
      noQuic: null,
      noQuicSource: null,
      ipv4Only: null,
      ipv4OnlySource: null,
      gatewayTarget: "deny",
      unmatched: false,
      warnings: [],
    };
  }

  if (device.target !== "auto") {
    const validTarget =
      device.target === "direct" ||
      device.target === "inherit" ||
      doc.nodes.some((node) => String(node.id) === device.target);
    return {
      host,
      valid: true,
      layer: "gate",
      layerDetail: device.target,
      matchedPattern: null,
      matchedSetId: null,
      matchedGroupId: null,
      matchedRouteIndex: null,
      clientRouteKind:
        device.target === "inherit" ? "fallback_direct" : "fixed_tunnel",
      clientDns: "client_default",
      clientDnsSource: null,
      noQuic: null,
      noQuicSource: null,
      ipv4Only: null,
      ipv4OnlySource: null,
      gatewayTarget: validTarget ? device.target : "deny",
      unmatched: device.target === "inherit",
      warnings: device.target === "inherit" ? [] : ["fixed_exit_short_circuit"],
    };
  }

  const hostIsIp = isIpOrCidr(host);
  const assignment =
    (doc.assignments ?? []).find(
      (item) => item.protocol === device.protocol && item.user === device.id,
    ) ?? null;
  const plan = assignment?.plan
    ? ((doc.plans ?? []).find((item) => item.id === assignment.plan) ?? null)
    : null;

  const overrideLayers: Array<{
    layer: "assignment" | "plan";
    sourceId: string;
    rule: AccountRule;
  }> = [];

  for (const rule of assignment?.rules ?? []) {
    overrideLayers.push({
      layer: "assignment",
      sourceId: device.identityKey,
      rule,
    });
  }
  for (const rule of plan?.rules ?? []) {
    overrideLayers.push({
      layer: "plan",
      sourceId: plan?.id ?? "",
      rule,
    });
  }

  let effectiveTarget: string | null = null;
  let effectiveTargetLayer: "assignment" | "plan" | null = null;
  let effectiveTargetSource: string | null = null;
  let effectiveTargetPattern: string | null = null;

  let effectiveDns: string | null = null;
  let effectiveDnsSource: string | null = null;

  let effectiveIpv4: boolean | null = null;
  let effectiveIpv4Source: string | null = null;

  let effectiveNoQuic: boolean | null = null;
  let effectiveNoQuicSource: string | null = null;

  let usedAccountOverride = false;

  for (const item of overrideLayers) {
    if (!matchesHost(item.rule.pattern, host)) continue;
    if (effectiveTarget === null && item.rule.target) {
      effectiveTarget = item.rule.target;
      effectiveTargetLayer = item.layer;
      effectiveTargetSource =
        item.layer === "plan" ? `plan:${item.sourceId}` : "assignment";
      effectiveTargetPattern = item.rule.pattern;
      usedAccountOverride = true;
    }
    if (effectiveDns === null && item.rule.dns && !hostIsIp) {
      effectiveDns = item.rule.dns;
      effectiveDnsSource =
        item.layer === "plan" ? `plan:${item.sourceId}` : "assignment";
      usedAccountOverride = true;
    }
    if (
      effectiveIpv4 === null &&
      item.rule.ipv4_only !== null &&
      item.rule.ipv4_only !== undefined &&
      !hostIsIp
    ) {
      effectiveIpv4 = item.rule.ipv4_only;
      effectiveIpv4Source =
        item.layer === "plan" ? `plan:${item.sourceId}` : "assignment";
      usedAccountOverride = true;
    }
    if (
      effectiveNoQuic === null &&
      item.rule.no_quic !== null &&
      item.rule.no_quic !== undefined
    ) {
      effectiveNoQuic = item.rule.no_quic;
      effectiveNoQuicSource =
        item.layer === "plan" ? `plan:${item.sourceId}` : "assignment";
      usedAccountOverride = true;
    }
  }

  let matchedRoute: Entity | null = null;
  let matchedSet: Entity | null = null;
  let matchedGroup: Entity | null = null;
  let matchedRouteIndex: number | null = null;

  for (let index = 0; index < doc.routes.length; index += 1) {
    const route = doc.routes[index];
    const setId = String(route.set ?? "");
    const foundSet = doc.sets.find((item) => String(item.id) === setId);
    if (!foundSet) continue;
    if (getSetEntries(foundSet).some((entry) => matchesHost(entry, host))) {
      matchedRoute = route;
      matchedSet = foundSet;
      matchedGroup =
        doc.groups.find(
          (item) => String(item.id) === String(route.group ?? ""),
        ) ?? null;
      matchedRouteIndex = index;
      break;
    }
  }

  const warnings: string[] = [];
  let layer: HostSimulationResult["layer"] = "unmatched";
  let layerDetail = "fallback";
  let matchedPattern: string | null = null;
  let clientRouteKind: HostSimulationResult["clientRouteKind"] =
    "fallback_direct";
  let gatewayTarget = "inherit";
  let unmatched = false;

  const routeDefaultExit = matchedGroup
    ? String(matchedGroup.default ?? "auto")
    : "deny";
  const routeGatewayExit =
    matchedRoute && matchedGroup
      ? routeDefaultExit === "auto" || routeDefaultExit === "local"
        ? "inherit"
        : routeDefaultExit
      : "inherit";

  if (effectiveTarget && effectiveTargetLayer) {
    layer = effectiveTargetLayer;
    layerDetail = effectiveTargetSource ?? effectiveTargetLayer;
    matchedPattern = effectiveTargetPattern;
    if (effectiveTarget === "local") {
      clientRouteKind = "local";
      gatewayTarget = routeGatewayExit;
    } else if (effectiveTarget === "reject") {
      clientRouteKind = "reject";
      gatewayTarget = "deny";
    } else if (effectiveTarget === "gateway") {
      clientRouteKind = "tunnel";
      gatewayTarget = routeGatewayExit;
    } else {
      clientRouteKind = "tunnel";
      gatewayTarget = effectiveTarget;
    }
  } else if (matchedRoute && matchedSet && matchedGroup) {
    layer = "route";
    layerDetail = String(matchedSet.id ?? "");
    matchedPattern = String(matchedSet.id ?? "");
    if (hostIsIp) {
      warnings.push("shared_feeds_skip_ip");
      clientRouteKind = "fallback_direct";
    } else if (routeDefaultExit === "local") {
      clientRouteKind = "local";
    } else {
      clientRouteKind = "tunnel";
    }
    gatewayTarget = routeGatewayExit;
    if (matchedSet.srs) {
      warnings.push("remote_srs_client_only");
    }
  } else {
    unmatched = true;
    layer = "unmatched";
    layerDetail = "default_fallback";
    clientRouteKind = "fallback_direct";
    gatewayTarget = "inherit";
  }

  let clientDns = "cn";
  let clientDnsSource: string | null = "default";
  if (hostIsIp) {
    clientDns = "ip_bypass";
    clientDnsSource = null;
  } else if (effectiveDns) {
    clientDns = effectiveDns;
    clientDnsSource = effectiveDnsSource;
  } else if (effectiveTarget === "local") {
    clientDns = "cn";
    clientDnsSource = effectiveTargetSource;
  } else if (effectiveTarget && effectiveTarget !== "reject") {
    clientDns = "global";
    clientDnsSource = effectiveTargetSource;
  } else if (matchedRoute && matchedGroup && routeDefaultExit !== "local") {
    const transportMode = String(matchedRoute.transport ?? "standard");
    clientDns =
      transportMode === "fakeip" || transportMode === "fakeip-tcp"
        ? "fakeip"
        : "global";
    clientDnsSource = `route:${String(matchedRoute.set ?? "")}`;
  }

  let finalNoQuic = effectiveNoQuic;
  let finalNoQuicSource = effectiveNoQuicSource;
  if (finalNoQuic === null && matchedRoute && routeDefaultExit !== "local") {
    const transportMode = String(matchedRoute.transport ?? "standard");
    if (transportMode === "tcp" || transportMode === "fakeip-tcp") {
      finalNoQuic = true;
      finalNoQuicSource = `route:${String(matchedRoute.set ?? "")}`;
    }
  }

  let finalIpv4 = effectiveIpv4;
  let finalIpv4Source = effectiveIpv4Source;
  if (
    !hostIsIp &&
    finalIpv4 === null &&
    matchedRoute &&
    routeDefaultExit !== "local"
  ) {
    const transportMode = String(matchedRoute.transport ?? "standard");
    if (transportMode === "tcp") {
      finalIpv4 = true;
      finalIpv4Source = `route:${String(matchedRoute.set ?? "")}`;
    }
  }

  if (device.attentionKind === "shared_only" && usedAccountOverride) {
    warnings.push("shared_only_account_override_risk");
  }
  if (device.attentionKind === "version_mixed") {
    warnings.push("version_mixed_drift");
  }
  if (device.attentionKind === "listener_blocked") {
    warnings.push("listener_blocked_stale_cache");
  }

  return {
    host,
    valid: true,
    layer,
    layerDetail,
    matchedPattern,
    matchedSetId: matchedSet ? String(matchedSet.id ?? "") : null,
    matchedGroupId: matchedGroup ? String(matchedGroup.id ?? "") : null,
    matchedRouteIndex,
    clientRouteKind,
    clientDns,
    clientDnsSource,
    noQuic: finalNoQuic,
    noQuicSource: finalNoQuicSource,
    ipv4Only: finalIpv4,
    ipv4OnlySource: finalIpv4Source,
    gatewayTarget,
    unmatched,
    warnings,
  };
}
