import type { Policy } from "../../api/policy";
import {
  getGroupOptions,
  getSetEntries,
  patternsOverlap,
  type DevicePolicyImpact,
  type DeviceView,
  type PolicyImpactItem,
} from "./model";

export function buildPolicyImpactItems(doc: Policy): PolicyImpactItem[] {
  const items: PolicyImpactItem[] = [];

  for (const plan of doc.plans ?? []) {
    items.push({
      id: `plan:${plan.id}`,
      kind: "plan",
      rawId: plan.id,
      title: plan.id,
      subtitle: `${plan.rules.length}`,
      priorityStep: 3,
    });
  }

  for (const setItem of doc.sets) {
    const setId = String(setItem.id ?? "");
    const entriesCount = getSetEntries(setItem).length;
    items.push({
      id: `set:${setId}`,
      kind: "set",
      rawId: setId,
      title: setId,
      subtitle: setItem.srs ? `${entriesCount}+SRS` : `${entriesCount}`,
      priorityStep: 4,
    });
  }

  for (let index = 0; index < doc.routes.length; index += 1) {
    const route = doc.routes[index];
    const setId = String(route.set ?? "");
    const groupId = String(route.group ?? "");
    items.push({
      id: `route:${index}:${setId}`,
      kind: "route",
      rawId: `${setId} -> ${groupId}`,
      title: `#${index + 1} ${setId} -> ${groupId}`,
      subtitle: String(route.transport ?? "standard"),
      priorityStep: 4,
      routeIndex: index,
    });
  }

  for (const group of doc.groups) {
    const groupId = String(group.id ?? "");
    items.push({
      id: `group:${groupId}`,
      kind: "group",
      rawId: groupId,
      title: groupId,
      subtitle: `${String(group.mode ?? "select")} · ${String(group.default ?? "")}`,
      priorityStep: 4,
    });
  }

  for (const node of doc.nodes) {
    const nodeId = String(node.id ?? "");
    items.push({
      id: `node:${nodeId}`,
      kind: "node",
      rawId: nodeId,
      title: nodeId,
      subtitle: String(node.endpoint ?? ""),
      priorityStep: 5,
    });
  }

  return items;
}

export function evaluatePolicyImpact(
  doc: Policy,
  item: PolicyImpactItem,
  deviceViews: DeviceView[],
): DevicePolicyImpact[] {
  return deviceViews.map((device): DevicePolicyImpact => {
    if (!device.enabled || device.target === "deny") {
      return {
        device,
        status: "disabled",
        reasonCode: "disabled_gate",
        detailParams: {},
      };
    }

    if (item.kind === "node") {
      const nodeId = item.rawId;
      if (device.target === nodeId) {
        return {
          device,
          status: "fixed_pinned",
          reasonCode: "node_pinned",
          detailParams: { node: nodeId },
        };
      }
      if (device.target !== "auto") {
        return {
          device,
          status: "unused",
          reasonCode: "fixed_other_exit",
          detailParams: { target: device.target },
        };
      }
      const inAssignment = (device.assignment?.rules ?? []).some(
        (rule) => rule.target === nodeId,
      );
      const inPlan = (device.plan?.rules ?? []).some(
        (rule) => rule.target === nodeId,
      );
      const inRouteGroup = doc.routes.some((route) => {
        const group = doc.groups.find(
          (candidate) => String(candidate.id) === String(route.group ?? ""),
        );
        return (
          group &&
          (String(group.default ?? "") === nodeId ||
            getGroupOptions(group).includes(nodeId))
        );
      });
      if (!inAssignment && !inPlan && !inRouteGroup) {
        return {
          device,
          status: "unused",
          reasonCode: "node_unreferenced",
          detailParams: { node: nodeId },
        };
      }
      if (device.attentionKind === "listener_blocked") {
        return {
          device,
          status: "listener_blocked",
          reasonCode: "listener_blocked",
          detailParams: {},
        };
      }
      return {
        device,
        status: "full",
        reasonCode: inAssignment
          ? "node_via_assignment"
          : inPlan
            ? "node_via_plan"
            : "node_via_route",
        detailParams: { node: nodeId },
      };
    }

    if (device.target !== "auto") {
      return {
        device,
        status: "fixed_bypass",
        reasonCode: "fixed_bypass",
        detailParams: { target: device.target },
      };
    }

    if (item.kind === "plan") {
      const planId = item.rawId;
      if (device.assignment?.plan !== planId) {
        return {
          device,
          status: "unused",
          reasonCode: "plan_not_assigned",
          detailParams: { plan: planId },
        };
      }
      if (device.attentionKind === "listener_blocked") {
        return {
          device,
          status: "listener_blocked",
          reasonCode: "listener_blocked",
          detailParams: {},
        };
      }
      if (device.attentionKind === "shared_only") {
        return {
          device,
          status: "shared_only_risk",
          reasonCode: "plan_shared_only",
          detailParams: { plan: planId },
        };
      }
      if (device.attentionKind === "version_mixed") {
        return {
          device,
          status: "version_mixed_risk",
          reasonCode: "version_mixed",
          detailParams: {},
        };
      }
      if (device.attentionKind === "behind_revision") {
        return {
          device,
          status: "behind_revision_risk",
          reasonCode: "behind_revision",
          detailParams: {},
        };
      }
      const overridden = device.mergedRules.filter(
        (entry) => entry.source === "plan" && entry.overriddenByPattern,
      );
      if (overridden.length > 0) {
        return {
          device,
          status: "partial_override",
          reasonCode: "plan_overridden_by_assignment",
          detailParams: {
            pattern: overridden[0].overriddenByPattern ?? "",
            count: overridden.length,
          },
        };
      }
      return {
        device,
        status: "full",
        reasonCode: "plan_full",
        detailParams: { plan: planId },
      };
    }

    if (item.kind === "set" || item.kind === "route" || item.kind === "group") {
      const relatedRoutes =
        item.kind === "set"
          ? doc.routes
              .map((route, index) => ({ route, index }))
              .filter((entry) => String(entry.route.set ?? "") === item.rawId)
          : item.kind === "group"
            ? doc.routes
                .map((route, index) => ({ route, index }))
                .filter(
                  (entry) => String(entry.route.group ?? "") === item.rawId,
                )
            : item.routeIndex !== undefined && doc.routes[item.routeIndex]
              ? [{ route: doc.routes[item.routeIndex], index: item.routeIndex }]
              : [];

      if (relatedRoutes.length === 0) {
        return {
          device,
          status: "unused",
          reasonCode: "not_in_routes",
          detailParams: { id: item.rawId },
        };
      }

      if (device.attentionKind === "listener_blocked") {
        return {
          device,
          status: "listener_blocked",
          reasonCode: "listener_blocked",
          detailParams: {},
        };
      }
      if (device.attentionKind === "version_mixed") {
        return {
          device,
          status: "version_mixed_risk",
          reasonCode: "version_mixed",
          detailParams: {},
        };
      }
      if (device.attentionKind === "behind_revision") {
        return {
          device,
          status: "behind_revision_risk",
          reasonCode: "behind_revision",
          detailParams: {},
        };
      }

      const routeEntries: string[] = [];
      for (const related of relatedRoutes) {
        const setEntity = doc.sets.find(
          (candidate) =>
            String(candidate.id ?? "") === String(related.route.set ?? ""),
        );
        if (setEntity) {
          routeEntries.push(...getSetEntries(setEntity));
        }
      }

      const upperOverride = device.mergedRules.find((mergedEntry) =>
        routeEntries.some((setPattern) =>
          patternsOverlap(mergedEntry.pattern, setPattern),
        ),
      );
      if (upperOverride) {
        return {
          device,
          status: "partial_override",
          reasonCode: "route_overridden_by_upper",
          detailParams: {
            pattern: upperOverride.pattern,
            routeRank: relatedRoutes[0].index + 1,
          },
        };
      }

      return {
        device,
        status: "full",
        reasonCode: "route_full",
        detailParams: { routeRank: relatedRoutes[0].index + 1 },
      };
    }

    return {
      device,
      status: "unused",
      reasonCode: "not_applicable",
      detailParams: {},
    };
  });
}
