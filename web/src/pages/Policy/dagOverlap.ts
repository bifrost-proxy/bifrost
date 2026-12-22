import type { Entity, Policy } from "../../api/policy";
import { getSetEntries, normalizeDomainSuffix } from "./model";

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

type DomainOverlapIndex = Map<string, string>;

function buildDomainOverlapIndex(entries: string[]): DomainOverlapIndex {
  const suffixMap = new Map<string, string>();
  for (const raw of entries) {
    const suffix = normalizeDomainSuffix(raw);
    if (!suffix) continue;
    if (!suffixMap.has(suffix)) {
      suffixMap.set(suffix, raw);
    }
  }
  return suffixMap;
}

function findFirstOverlappingDomain(
  first: DomainOverlapIndex,
  second: DomainOverlapIndex,
): string | null {
  if (first.size === 0 || second.size === 0) return null;

  for (const [suffixA, rawA] of first) {
    if (second.has(suffixA)) return rawA;
    let dotIdx = suffixA.indexOf(".");
    while (dotIdx !== -1) {
      const parent = suffixA.slice(dotIdx + 1);
      if (second.has(parent)) return rawA;
      dotIdx = suffixA.indexOf(".", dotIdx + 1);
    }
  }

  for (const suffixB of second.keys()) {
    let dotIdx = suffixB.indexOf(".");
    while (dotIdx !== -1) {
      const parent = suffixB.slice(dotIdx + 1);
      const matchedA = first.get(parent);
      if (matchedA !== undefined) return matchedA;
      dotIdx = suffixB.indexOf(".", dotIdx + 1);
    }
  }

  return null;
}

export function detectSharedRouteOverlaps(
  doc: Policy,
  stopAtFirst = false,
): DagOverlapNotice[] {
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
  const domainIndexCache = new Map<string, DomainOverlapIndex>();
  const getDomainIndex = (setId: string, setEntity: Entity) => {
    let cached = domainIndexCache.get(setId);
    if (!cached) {
      cached = buildDomainOverlapIndex(getSetEntries(setEntity));
      domainIndexCache.set(setId, cached);
    }
    return cached;
  };

  for (let firstIdx = 0; firstIdx < doc.routes.length; firstIdx += 1) {
    const firstRoute = doc.routes[firstIdx];
    const firstSetId = String(firstRoute.set ?? "");
    const firstSet = setsById.get(firstSetId);
    const firstGroup = groupsById.get(String(firstRoute.group ?? ""));
    if (!firstSet || !firstGroup) continue;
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
      const secondIsLocal = String(secondGroup.default ?? "auto") === "local";
      const secondTransport = String(secondRoute.transport ?? "standard");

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
        (firstTransport === "standard" || firstTransport === "fakeip") &&
        (secondTransport === "tcp" || secondTransport === "fakeip-tcp");

      if (
        !localOverridesGateway &&
        !ipv4OverridesFakeip &&
        !fakeipOverridesStandard &&
        !tcpOverridesStandard
      ) {
        continue;
      }

      const overlappingEntry = findFirstOverlappingDomain(
        getDomainIndex(firstSetId, firstSet),
        getDomainIndex(secondSetId, secondSet),
      );
      if (!overlappingEntry) continue;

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
      if (stopAtFirst) return overlaps;
    }
  }
  return overlaps;
}
