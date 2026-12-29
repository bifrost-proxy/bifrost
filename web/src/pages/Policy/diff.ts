import type { Assignment, Entity, Policy } from "../../api/policy";
import {
  getSetEntries,
  matchesHost,
  resolveStartupBindingGate,
  type DeviceDiffImpact,
  type DeviceView,
  type DroppedPatternWarning,
  type PolicyDiffResult,
  type SemanticDiffItem,
} from "./model";
import { simulateDeviceHost } from "./simulation";

function stableJson(value: unknown): string {
  return JSON.stringify(value);
}

function indexByKey<T>(list: T[], keyFn: (item: T) => string): Map<string, T> {
  const map = new Map<string, T>();
  for (const item of list) {
    map.set(keyFn(item), item);
  }
  return map;
}

export function computePolicyDiff(
  fromDoc: Policy,
  toDoc: Policy,
  deviceViews: DeviceView[],
): PolicyDiffResult {
  const items: SemanticDiffItem[] = [];
  if (stableJson(fromDoc.profile_sync) !== stableJson(toDoc.profile_sync)) {
    items.push({
      id: "profile_sync:default",
      section: "profile_sync",
      entityId: "default",
      changeKind: !fromDoc.profile_sync
        ? "added"
        : !toDoc.profile_sync
          ? "removed"
          : "modified",
      summary: `VPN · ${fromDoc.profile_sync?.mode ?? "rules_only"} → ${toDoc.profile_sync?.mode ?? "rules_only"}`,
      before: fromDoc.profile_sync,
      after: toDoc.profile_sync,
    });
  }
  const droppedCandidates: Array<{
    pattern: string;
    sourceSection: DroppedPatternWarning["sourceSection"];
    sourceId: string;
    scopedIdentity?: string;
    scopedPlanId?: string;
  }> = [];

  const diffKeyedEntities = (
    section: "nodes" | "sets" | "groups" | "bindings",
    fromList: Entity[],
    toList: Entity[],
    keyFn: (entity: Entity) => string,
  ) => {
    const fromMap = indexByKey(fromList, keyFn);
    const toMap = indexByKey(toList, keyFn);
    for (const [entityId, toEntity] of toMap) {
      const fromEntity = fromMap.get(entityId);
      if (!fromEntity) {
        items.push({
          id: `${section}:add:${entityId}`,
          section,
          changeKind: "added",
          entityId,
          summary: `+ ${entityId}`,
          after: toEntity,
        });
      } else if (stableJson(fromEntity) !== stableJson(toEntity)) {
        const detailParts: string[] = [];
        if (section === "sets") {
          const oldEntries = new Set(getSetEntries(fromEntity));
          const newEntries = new Set(getSetEntries(toEntity));
          const addedEntries = [...newEntries].filter(
            (entry) => !oldEntries.has(entry),
          );
          const removedEntries = [...oldEntries].filter(
            (entry) => !newEntries.has(entry),
          );
          if (addedEntries.length > 0) {
            detailParts.push(`+${addedEntries.join(", ")}`);
          }
          if (removedEntries.length > 0) {
            detailParts.push(`-${removedEntries.join(", ")}`);
            const wasRouted = fromDoc.routes.some(
              (route) => String(route.set ?? "") === entityId,
            );
            if (wasRouted) {
              for (const removed of removedEntries) {
                droppedCandidates.push({
                  pattern: removed,
                  sourceSection: "sets",
                  sourceId: entityId,
                });
              }
            }
          }
          if ((fromEntity.srs ?? null) !== (toEntity.srs ?? null)) {
            detailParts.push("srs");
          }
        }
        items.push({
          id: `${section}:mod:${entityId}`,
          section,
          changeKind: "modified",
          entityId,
          summary:
            detailParts.length > 0
              ? `${entityId} (${detailParts.join(" · ")})`
              : `~ ${entityId}`,
          before: fromEntity,
          after: toEntity,
        });
      }
    }
    for (const [entityId, fromEntity] of fromMap) {
      if (!toMap.has(entityId)) {
        items.push({
          id: `${section}:rem:${entityId}`,
          section,
          changeKind: "removed",
          entityId,
          summary: `- ${entityId}`,
          before: fromEntity,
        });
        if (
          section === "sets" &&
          fromDoc.routes.some((route) => String(route.set ?? "") === entityId)
        ) {
          for (const removed of getSetEntries(fromEntity)) {
            droppedCandidates.push({
              pattern: removed,
              sourceSection: "sets",
              sourceId: entityId,
            });
          }
        }
      }
    }
  };

  diffKeyedEntities("nodes", fromDoc.nodes, toDoc.nodes, (entity) =>
    String(entity.id ?? ""),
  );
  diffKeyedEntities("sets", fromDoc.sets, toDoc.sets, (entity) =>
    String(entity.id ?? ""),
  );
  diffKeyedEntities("groups", fromDoc.groups, toDoc.groups, (entity) =>
    String(entity.id ?? ""),
  );
  diffKeyedEntities(
    "bindings",
    fromDoc.bindings,
    toDoc.bindings,
    (entity) => `${String(entity.protocol ?? "")}/${String(entity.user ?? "")}`,
  );

  const fromRoutesBySet = indexByKey(fromDoc.routes, (route) =>
    String(route.set ?? ""),
  );
  const toRoutesBySet = indexByKey(toDoc.routes, (route) =>
    String(route.set ?? ""),
  );
  for (let index = 0; index < toDoc.routes.length; index += 1) {
    const route = toDoc.routes[index];
    const setId = String(route.set ?? "");
    const previous = fromRoutesBySet.get(setId);
    const previousIndex = fromDoc.routes.findIndex(
      (item) => String(item.set ?? "") === setId,
    );
    if (!previous) {
      items.push({
        id: `routes:add:${setId}`,
        section: "routes",
        changeKind: "added",
        entityId: setId,
        summary: `#${index + 1} ${setId} -> ${String(route.group ?? "")} (${String(route.transport ?? "standard")})`,
        after: route,
      });
    } else if (
      stableJson(previous) !== stableJson(route) ||
      previousIndex !== index
    ) {
      items.push({
        id: `routes:mod:${setId}`,
        section: "routes",
        changeKind: "modified",
        entityId: setId,
        summary: `${setId}: #${previousIndex + 1} -> #${index + 1} · ${String(previous.group ?? "")}->${String(route.group ?? "")} · ${String(previous.transport ?? "standard")}->${String(route.transport ?? "standard")}`,
        before: previous,
        after: route,
      });
    }
  }
  for (const [setId, removedRoute] of fromRoutesBySet) {
    if (!toRoutesBySet.has(setId)) {
      items.push({
        id: `routes:rem:${setId}`,
        section: "routes",
        changeKind: "removed",
        entityId: setId,
        summary: `- ${setId} -> ${String(removedRoute.group ?? "")}`,
        before: removedRoute,
      });
      const oldSet = fromDoc.sets.find(
        (item) => String(item.id ?? "") === setId,
      );
      if (oldSet) {
        for (const removed of getSetEntries(oldSet)) {
          droppedCandidates.push({
            pattern: removed,
            sourceSection: "routes",
            sourceId: setId,
          });
        }
      }
    }
  }

  const fromPlans = indexByKey(fromDoc.plans ?? [], (plan) => plan.id);
  const toPlans = indexByKey(toDoc.plans ?? [], (plan) => plan.id);
  for (const [planId, toPlan] of toPlans) {
    const fromPlan = fromPlans.get(planId);
    if (!fromPlan) {
      items.push({
        id: `plans:add:${planId}`,
        section: "plans",
        changeKind: "added",
        entityId: planId,
        summary: `+ ${planId} (${toPlan.rules.length})`,
        after: toPlan,
      });
    } else if (stableJson(fromPlan) !== stableJson(toPlan)) {
      const oldPatterns = new Map(
        fromPlan.rules.map((rule) => [rule.pattern, rule]),
      );
      const newPatterns = new Map(
        toPlan.rules.map((rule) => [rule.pattern, rule]),
      );
      const added = [...newPatterns.keys()].filter(
        (pattern) => !oldPatterns.has(pattern),
      );
      const removed = [...oldPatterns.keys()].filter(
        (pattern) => !newPatterns.has(pattern),
      );
      for (const removedPattern of removed) {
        droppedCandidates.push({
          pattern: removedPattern,
          sourceSection: "plans",
          sourceId: planId,
          scopedPlanId: planId,
        });
      }
      const notes = [
        added.length ? `+${added.join(", ")}` : "",
        removed.length ? `-${removed.join(", ")}` : "",
      ]
        .filter(Boolean)
        .join(" · ");
      items.push({
        id: `plans:mod:${planId}`,
        section: "plans",
        changeKind: "modified",
        entityId: planId,
        summary: notes ? `${planId} (${notes})` : `~ ${planId}`,
        before: fromPlan,
        after: toPlan,
      });
    }
  }
  for (const [planId, fromPlan] of fromPlans) {
    if (!toPlans.has(planId)) {
      items.push({
        id: `plans:rem:${planId}`,
        section: "plans",
        changeKind: "removed",
        entityId: planId,
        summary: `- ${planId}`,
        before: fromPlan,
      });
      for (const rule of fromPlan.rules) {
        droppedCandidates.push({
          pattern: rule.pattern,
          sourceSection: "plans",
          sourceId: planId,
          scopedPlanId: planId,
        });
      }
    }
  }

  const assignmentKey = (assignment: Assignment) =>
    `${assignment.protocol}/${assignment.user}`;
  const fromAssignments = indexByKey(fromDoc.assignments ?? [], assignmentKey);
  const toAssignments = indexByKey(toDoc.assignments ?? [], assignmentKey);
  for (const [identity, toAssignment] of toAssignments) {
    const fromAssignment = fromAssignments.get(identity);
    if (!fromAssignment) {
      items.push({
        id: `assignments:add:${identity}`,
        section: "assignments",
        changeKind: "added",
        entityId: identity,
        summary: `+ ${identity}${toAssignment.plan ? ` · plan=${toAssignment.plan}` : ""} (${toAssignment.rules.length})`,
        after: toAssignment,
      });
    } else if (stableJson(fromAssignment) !== stableJson(toAssignment)) {
      const oldPatterns = new Set(
        fromAssignment.rules.map((rule) => rule.pattern),
      );
      const newPatterns = new Set(
        toAssignment.rules.map((rule) => rule.pattern),
      );
      for (const removedPattern of oldPatterns) {
        if (!newPatterns.has(removedPattern)) {
          droppedCandidates.push({
            pattern: removedPattern,
            sourceSection: "assignments",
            sourceId: identity,
            scopedIdentity: identity,
          });
        }
      }
      if (fromAssignment.plan && fromAssignment.plan !== toAssignment.plan) {
        const previousPlan = fromPlans.get(fromAssignment.plan);
        for (const rule of previousPlan?.rules ?? []) {
          droppedCandidates.push({
            pattern: rule.pattern,
            sourceSection: "assignments",
            sourceId: identity,
            scopedIdentity: identity,
          });
        }
      }
      items.push({
        id: `assignments:mod:${identity}`,
        section: "assignments",
        changeKind: "modified",
        entityId: identity,
        summary: `${identity} · plan: ${fromAssignment.plan ?? "—"} -> ${toAssignment.plan ?? "—"} · rules: ${fromAssignment.rules.length} -> ${toAssignment.rules.length}`,
        before: fromAssignment,
        after: toAssignment,
      });
    }
  }
  for (const [identity, fromAssignment] of fromAssignments) {
    if (!toAssignments.has(identity)) {
      items.push({
        id: `assignments:rem:${identity}`,
        section: "assignments",
        changeKind: "removed",
        entityId: identity,
        summary: `- ${identity}`,
        before: fromAssignment,
      });
      for (const rule of fromAssignment.rules) {
        droppedCandidates.push({
          pattern: rule.pattern,
          sourceSection: "assignments",
          sourceId: identity,
          scopedIdentity: identity,
        });
      }
      if (fromAssignment.plan) {
        const previousPlan = fromPlans.get(fromAssignment.plan);
        for (const rule of previousPlan?.rules ?? []) {
          droppedCandidates.push({
            pattern: rule.pattern,
            sourceSection: "assignments",
            sourceId: identity,
            scopedIdentity: identity,
          });
        }
      }
    }
  }

  const droppedPatterns: DroppedPatternWarning[] = [];
  const seenDropped = new Set<string>();
  const gateForDoc = (targetDoc: Policy, device: DeviceView) =>
    device.managed
      ? { target: device.target, enabled: device.enabled }
      : resolveStartupBindingGate(targetDoc, device.protocol, device.id);
  const autoDevices = deviceViews.filter((device) => {
    const beforeGate = gateForDoc(fromDoc, device);
    return beforeGate.enabled && beforeGate.target === "auto";
  });

  for (const candidate of droppedCandidates) {
    const dedupKey = `${candidate.sourceSection}:${candidate.sourceId}:${candidate.pattern}`;
    if (seenDropped.has(dedupKey)) continue;
    seenDropped.add(dedupKey);

    const sampleHost = candidate.pattern.includes("/")
      ? candidate.pattern.split("/")[0]
      : candidate.pattern.replace(/^\.+/, "");

    const affectedDevices = autoDevices.filter((device) => {
      if (
        candidate.scopedIdentity &&
        device.identityKey !== candidate.scopedIdentity
      ) {
        return false;
      }
      if (
        candidate.scopedPlanId &&
        fromAssignments.get(device.identityKey)?.plan !== candidate.scopedPlanId
      ) {
        return false;
      }
      const beforeSim = simulateDeviceHost(fromDoc, device, sampleHost);
      const afterSim = simulateDeviceHost(toDoc, device, sampleHost);
      return !beforeSim.unmatched && afterSim.unmatched;
    });

    if (affectedDevices.length > 0 || autoDevices.length === 0) {
      const sampleUnmatched =
        autoDevices.length === 0
          ? !toDoc.routes.some((route) => {
              const setEntity = toDoc.sets.find(
                (item) => String(item.id ?? "") === String(route.set ?? ""),
              );
              return (
                setEntity &&
                getSetEntries(setEntity).some((entry) =>
                  matchesHost(entry, sampleHost),
                )
              );
            })
          : true;
      if (sampleUnmatched) {
        droppedPatterns.push({
          pattern: candidate.pattern,
          sourceSection: candidate.sourceSection,
          sourceId: candidate.sourceId,
          affectedDeviceKeys: affectedDevices.map((device) => device.rowKey),
          affectedDeviceNames: affectedDevices.map(
            (device) => device.name || device.identityKey,
          ),
        });
      }
    }
  }

  const changedSections = new Set(items.map((item) => item.section));
  const routesOrSetsChanged =
    changedSections.has("routes") ||
    changedSections.has("sets") ||
    changedSections.has("groups");
  const plansOrAssignmentsChanged =
    changedSections.has("plans") || changedSections.has("assignments");

  const deviceImpacts: DeviceDiffImpact[] = deviceViews.map((device) => {
    const beforeGate = gateForDoc(fromDoc, device);
    const afterGate = gateForDoc(toDoc, device);
    const autoInEither =
      (beforeGate.enabled && beforeGate.target === "auto") ||
      (afterGate.enabled && afterGate.target === "auto");
    const syncChanged = (item: SemanticDiffItem) => {
      if (item.section === "profile_sync") return true;
      if (item.section !== "plans" && item.section !== "assignments")
        return false;
      if (
        item.section === "assignments"
          ? item.entityId !== device.identityKey
          : ![
              fromAssignments.get(device.identityKey)?.plan,
              toAssignments.get(device.identityKey)?.plan,
            ].includes(item.entityId)
      )
        return false;
      return (
        stableJson((item.before as Assignment | undefined)?.profile_sync) !==
        stableJson((item.after as Assignment | undefined)?.profile_sync)
      );
    };
    if (!autoInEither) {
      const bindingChanged = items.some(
        (item) =>
          item.section === "bindings" && item.entityId === device.identityKey,
      );
      const pinnedNodeChanged = items.some(
        (item) =>
          item.section === "nodes" &&
          (item.entityId === beforeGate.target ||
            item.entityId === afterGate.target),
      );
      if (bindingChanged || pinnedNodeChanged || items.some(syncChanged)) {
        return {
          device,
          status: "affected",
          changedItems: items
            .filter(
              (item) =>
                syncChanged(item) ||
                (item.section === "bindings" &&
                  item.entityId === device.identityKey) ||
                (item.section === "nodes" &&
                  (item.entityId === beforeGate.target ||
                    item.entityId === afterGate.target)),
            )
            .map((item) => item.summary),
          droppedPatterns: [],
        };
      }
      return {
        device,
        status: "fixed_exempt",
        changedItems: [],
        droppedPatterns: [],
      };
    }

    const relevantChanges = items.filter((item) => {
      if (
        item.section === "profile_sync" ||
        item.section === "routes" ||
        item.section === "sets" ||
        item.section === "groups" ||
        item.section === "nodes"
      ) {
        return true;
      }
      if (item.section === "bindings") {
        return item.entityId === device.identityKey;
      }
      if (item.section === "assignments") {
        return item.entityId === device.identityKey;
      }
      if (item.section === "plans") {
        const beforePlan = fromAssignments.get(device.identityKey)?.plan;
        const afterPlan = toAssignments.get(device.identityKey)?.plan;
        return item.entityId === beforePlan || item.entityId === afterPlan;
      }
      return false;
    });

    const deviceDropped = droppedPatterns
      .filter((entry) => entry.affectedDeviceKeys.includes(device.rowKey))
      .map((entry) => entry.pattern);

    if (relevantChanges.length === 0) {
      return {
        device,
        status: "unchanged",
        changedItems: [],
        droppedPatterns: [],
      };
    }

    const limitedVisibility =
      device.attentionKind === "listener_blocked" ||
      (device.attentionKind === "shared_only" &&
        relevantChanges.some(
          (item) => item.section === "plans" || item.section === "assignments",
        ));

    return {
      device,
      status: limitedVisibility ? "limited_visibility" : "affected",
      changedItems: relevantChanges.map((item) => item.summary),
      droppedPatterns: deviceDropped,
    };
  });

  return {
    hasChanges: items.length > 0,
    items,
    droppedPatterns,
    deviceImpacts,
    routesOrSetsChanged,
    plansOrAssignmentsChanged,
  };
}
