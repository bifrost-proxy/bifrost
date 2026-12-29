import { describe, expect, it } from "vitest";
import type { Accounts, Observed, Policy } from "../../api/policy";
import {
  ALL_ROLES,
  SHARED_ROLES,
  buildDeviceViews,
  buildOverviewStats,
  buildPolicyImpactItems,
  canConfirmRollbackTarget,
  classifyAttention,
  computePolicyDiff,
  evaluatePolicyImpact,
  matchesHost,
  patternsOverlap,
  simulateDeviceHost,
  summarizeFetches,
  summarizeRollbackFetchEvidence,
} from "./model";

function makeBasePolicy(): Policy {
  return {
    nodes: [
      {
        id: "sg-edge",
        endpoint: "trojan://sg-edge.example:8443",
        credential: "DEMO_SG",
      },
      {
        id: "jp-relay",
        endpoint: "trojan://jp-relay.example:8443",
        credential: "DEMO_JP",
      },
    ],
    sets: [
      {
        id: "cn-direct",
        entries: ["cn.portal.example"],
        srs: "https://raw.githubusercontent.com/demo/rules/geosite-cn.srs",
      },
      {
        id: "media-ai",
        entries: [
          "chat.ai.example",
          "video.media.example",
          "docs.dev.example",
          "192.0.2.0/24",
        ],
        srs: null,
      },
      {
        id: "shop-global",
        entries: ["api.shop.example"],
        srs: null,
      },
    ],
    groups: [
      { id: "g-local", mode: "fixed", options: ["local"], default: "local" },
      {
        id: "g-asia",
        mode: "urltest",
        options: ["sg-edge", "jp-relay", "direct"],
        default: "sg-edge",
      },
      {
        id: "g-jp",
        mode: "select",
        options: ["jp-relay", "sg-edge"],
        default: "jp-relay",
      },
    ],
    routes: [
      { set: "cn-direct", group: "g-local", transport: "standard" },
      { set: "media-ai", group: "g-asia", transport: "standard" },
      { set: "shop-global", group: "g-jp", transport: "fakeip-tcp" },
    ],
    bindings: [
      {
        protocol: "ss",
        user: "demo-ss-05",
        target: "sg-edge",
        device: "Demo-TV",
      },
    ],
    plans: [
      {
        id: "work-default",
        rules: [
          { pattern: "ads.tracker.example", target: "reject" },
          {
            pattern: "video.media.example",
            target: "sg-edge",
            dns: "global",
            ipv4_only: true,
            no_quic: true,
          },
          { pattern: "192.0.2.0/24", target: "direct" },
        ],
      },
    ],
    assignments: [
      {
        protocol: "tuic",
        user: "demo-tuic-01",
        plan: "work-default",
        rules: [
          { pattern: "video.media.example", no_quic: false },
          { pattern: "192.0.2.42", target: "local" },
        ],
      },
      {
        protocol: "trojan",
        user: "demo-trojan-02",
        plan: "work-default",
        rules: [],
      },
      {
        protocol: "hysteria2",
        user: "demo-hy2-03",
        plan: "work-default",
        rules: [],
      },
      {
        protocol: "wireguard",
        user: "demo-wg-04",
        plan: null,
        rules: [
          {
            pattern: "docs.dev.example",
            target: "jp-relay",
            dns: "global",
            ipv4_only: true,
          },
        ],
      },
    ],
  };
}

function makeRoleMap(
  roles: readonly { key: string }[],
  revision: number,
  time = 1700000000,
) {
  const entries: Record<string, { revision: number; time: number }> = {};
  for (const role of roles) {
    entries[role.key] = { revision, time };
  }
  return entries;
}

describe("Policy model host matching", () => {
  it("matches domain suffixes, IPv4/IPv6 addresses and CIDRs accurately", () => {
    expect(matchesHost("example.org", "example.org")).toBe(true);
    expect(matchesHost(".example.org", "api.example.org.")).toBe(true);
    expect(matchesHost("example.org", "notexample.org")).toBe(false);
    expect(matchesHost("192.0.2.0/24", "192.0.2.42")).toBe(true);
    expect(matchesHost("192.0.2.0/24", "198.51.100.1")).toBe(false);
    expect(matchesHost("192.0.2.42", "192.0.2.42")).toBe(true);
    expect(matchesHost("2001:db8::/32", "2001:db8::1")).toBe(true);
    expect(matchesHost("2001:db8::1", "2001:db8:0:0:0:0:0:1")).toBe(true);
    expect(matchesHost("2001:db8::/32", "2001:db9::1")).toBe(false);
  });
});

describe("Policy model tri-state classification and semantic guardrails", () => {
  it("classifies 15/15 current revision fetches as fetched_unconfirmed, never confirmed", () => {
    const summary = summarizeFetches(makeRoleMap(ALL_ROLES, 12), 12);
    expect(summary.currentCount).toBe(15);
    expect(summary.mixed).toBe(false);
    expect(
      classifyAttention({
        enabled: true,
        target: "auto",
        available: true,
        needsTuic: false,
        fetches: summary,
        currentRevision: 12,
      }),
    ).toBe("fetched_unconfirmed");
  });

  it("treats empty fetch records on an available listener as no_fetch_recorded rather than failure", () => {
    const summary = summarizeFetches(undefined, 12);
    expect(
      classifyAttention({
        enabled: true,
        target: "auto",
        available: true,
        needsTuic: false,
        fetches: summary,
        currentRevision: 12,
      }),
    ).toBe("no_fetch_recorded");
  });

  it("distinguishes listener_blocked when WireGuard lacks TUIC listener", () => {
    const summary = summarizeFetches(undefined, 12);
    expect(
      classifyAttention({
        enabled: true,
        target: "auto",
        available: true,
        needsTuic: true,
        fetches: summary,
        currentRevision: 12,
      }),
    ).toBe("listener_blocked");
  });

  it("distinguishes partial_fetch from 5/5 shared_only and version_mixed", () => {
    const partialTwoShared = summarizeFetches(
      makeRoleMap(SHARED_ROLES.slice(0, 2), 12),
      12,
    );
    expect(
      classifyAttention({
        enabled: true,
        target: "auto",
        available: true,
        needsTuic: false,
        fetches: partialTwoShared,
        currentRevision: 12,
      }),
    ).toBe("partial_fetch");

    const fiveSharedOnly = summarizeFetches(makeRoleMap(SHARED_ROLES, 12), 12);
    expect(
      classifyAttention({
        enabled: true,
        target: "auto",
        available: true,
        needsTuic: false,
        fetches: fiveSharedOnly,
        currentRevision: 12,
      }),
    ).toBe("shared_only");

    const mixed = summarizeFetches(
      {
        ...makeRoleMap(ALL_ROLES, 12),
        "policy:fakeip": { revision: 11, time: 1699999000 },
      },
      12,
    );
    expect(mixed.mixed).toBe(true);
    expect(
      classifyAttention({
        enabled: true,
        target: "auto",
        available: true,
        needsTuic: false,
        fetches: mixed,
        currentRevision: 12,
      }),
    ).toBe("version_mixed");

    const behind = summarizeFetches(makeRoleMap(ALL_ROLES, 11), 12);
    expect(
      classifyAttention({
        enabled: true,
        target: "auto",
        available: true,
        needsTuic: false,
        fetches: behind,
        currentRevision: 12,
      }),
    ).toBe("behind_revision");
  });

  it("ignores named role entries in the 15-feed count", () => {
    const summary = summarizeFetches(
      {
        ...makeRoleMap(ALL_ROLES, 12),
        named: { revision: 12, time: 1700000100 },
      },
      12,
    );
    expect(summary.total).toBe(15);
    expect(summary.currentCount).toBe(15);
  });
});

describe("Policy model layered simulation, impact lookup and diff", () => {
  const doc = makeBasePolicy();
  const accounts: Accounts = {
    revision: 4,
    listeners: [
      { protocol: "tuic", host: "127.0.0.1", port: 8446, supported: true },
      { protocol: "trojan", host: "127.0.0.1", port: 8444, supported: true },
      { protocol: "hysteria2", host: "127.0.0.1", port: 8445, supported: true },
      { protocol: "ss", host: "127.0.0.1", port: 8388, supported: true },
    ],
    rows: [
      {
        id: "demo-tuic-01",
        protocol: "tuic",
        name: "Demo-Phone",
        target: "auto",
        managed: true,
        export_blocked: null,
        enabled: true,
        available: true,
        online: true,
        last: 1700000000,
        ip: "198.51.100.14",
        up: 1024,
        down: 2048,
      },
      {
        id: "demo-trojan-02",
        protocol: "trojan",
        name: "Demo-Laptop",
        target: "auto",
        managed: true,
        export_blocked: null,
        enabled: true,
        available: true,
        online: true,
        last: 1700000000,
        ip: "198.51.100.28",
        up: 512,
        down: 4096,
      },
      {
        id: "demo-hy2-03",
        protocol: "hysteria2",
        name: "Demo-Tablet",
        target: "auto",
        managed: true,
        export_blocked: null,
        enabled: true,
        available: true,
        online: true,
        last: 1700000000,
        ip: "203.0.113.19",
        up: 256,
        down: 512,
      },
      {
        id: "demo-ss-05",
        protocol: "ss",
        name: "Demo-TV",
        target: "sg-edge",
        managed: false,
        export_blocked: "requires_auto",
        enabled: true,
        available: true,
        online: true,
        last: 1700000000,
        ip: "203.0.113.88",
        up: 100,
        down: 9000,
      },
      {
        id: "demo-wg-04",
        protocol: "wireguard",
        name: "Demo-Linux",
        target: "auto",
        managed: true,
        export_blocked: null,
        enabled: true,
        available: true,
        online: true,
        last: 1700000000,
        ip: "198.51.100.45",
        up: 64,
        down: 128,
      },
    ],
  };
  const observed: Observed = {
    revision: 12,
    accounts: {
      "tuic/demo-tuic-01": {
        decisions: 142,
        last_target: "sg-edge",
        last_set: "media-ai",
      },
      "ss/demo-ss-05": {
        decisions: 518,
        last_target: "sg-edge",
      },
    },
    fetches: {
      "tuic/demo-tuic-01": makeRoleMap(ALL_ROLES, 12),
      "trojan/demo-trojan-02": {
        ...makeRoleMap(ALL_ROLES, 12),
        "policy:fakeip": { revision: 11, time: 1699999000 },
      },
      "hysteria2/demo-hy2-03": makeRoleMap(SHARED_ROLES, 12),
    },
  };

  const views = buildDeviceViews(doc, 12, accounts, observed, undefined);

  it("merges dimension-independent overrides across assignment and shared plan", () => {
    const phone = views.find((item) => item.id === "demo-tuic-01")!;
    const videoSim = simulateDeviceHost(doc, phone, "video.media.example");
    expect(videoSim.gatewayTarget).toBe("sg-edge");
    expect(videoSim.clientDns).toBe("global");
    expect(videoSim.ipv4Only).toBe(true);
    expect(videoSim.noQuic).toBe(false);
    expect(videoSim.noQuicSource).toBe("assignment");

    const ipSim = simulateDeviceHost(doc, phone, "192.0.2.42");
    expect(ipSim.clientRouteKind).toBe("local");
    expect(ipSim.layer).toBe("assignment");

    const fallbackSim = simulateDeviceHost(doc, phone, "unknown.site.example");
    expect(fallbackSim.unmatched).toBe(true);
    expect(fallbackSim.clientRouteKind).toBe("fallback_direct");
    expect(fallbackSim.gatewayTarget).toBe("inherit");
    expect(fallbackSim.clientDns).toBe("cn");
  });

  it("warns when an IP hits global shared routes because 5 shared feeds skip IP/CIDR", () => {
    const wg = views.find((item) => item.id === "demo-wg-04")!;
    const ipSim = simulateDeviceHost(doc, wg, "192.0.2.50");
    expect(ipSim.layer).toBe("route");
    expect(ipSim.warnings).toContain("shared_feeds_skip_ip");
    expect(ipSim.gatewayTarget).toBe("sg-edge");
  });

  it("defaults unbound startup assignments outside devices.rows to inherit", () => {
    const withOrphan: Policy = {
      ...doc,
      assignments: [
        ...(doc.assignments ?? []),
        { protocol: "trojan", user: "orphan-startup", plan: null, rules: [] },
      ],
    };
    const orphanViews = buildDeviceViews(
      withOrphan,
      12,
      accounts,
      observed,
      undefined,
    );
    const orphan = orphanViews.find((item) => item.id === "orphan-startup")!;
    expect(orphan.target).toBe("inherit");
    expect(orphan.attentionKind).toBe("fixed_or_disabled");
    const sim = simulateDeviceHost(withOrphan, orphan, "chat.ai.example");
    expect(sim.gatewayTarget).toBe("inherit");
  });

  it("short-circuits fixed-exit accounts", () => {
    const tv = views.find((item) => item.id === "demo-ss-05")!;
    const tvSim = simulateDeviceHost(doc, tv, "ads.tracker.example");
    expect(tvSim.layer).toBe("gate");
    expect(tvSim.gatewayTarget).toBe("sg-edge");
    expect(tvSim.warnings).toContain("fixed_exit_short_circuit");
  });

  it("evaluates reverse policy impact across plans, sets and nodes", () => {
    const items = buildPolicyImpactItems(doc);
    const workPlan = items.find((item) => item.id === "plan:work-default")!;
    const planImpacts = evaluatePolicyImpact(doc, workPlan, views);
    expect(
      planImpacts.find((entry) => entry.device.id === "demo-tuic-01")?.status,
    ).toBe("partial_override");
    expect(
      planImpacts.find((entry) => entry.device.id === "demo-hy2-03")?.status,
    ).toBe("shared_only_risk");
    expect(
      planImpacts.find((entry) => entry.device.id === "demo-ss-05")?.status,
    ).toBe("fixed_bypass");

    const sgNode = items.find((item) => item.id === "node:sg-edge")!;
    const nodeImpacts = evaluatePolicyImpact(doc, sgNode, views);
    expect(
      nodeImpacts.find((entry) => entry.device.id === "demo-ss-05")?.status,
    ).toBe("fixed_pinned");
  });

  it("computes overview KPIs and semantic diff with dropped-pattern default exit warnings", () => {
    const overview = buildOverviewStats(12, views, accounts, undefined);
    expect(overview.fullyFetchedUnconfirmed).toBe(1);
    expect(overview.observedActive).toBe(2);
    expect(overview.countsByAttention.version_mixed).toBe(1);
    expect(overview.countsByAttention.shared_only).toBe(1);

    const draft: Policy = structuredClone(doc);
    draft.sets = draft.sets.map((setItem) =>
      setItem.id === "media-ai"
        ? {
            ...setItem,
            entries: ["chat.ai.example", "video.media.example", "192.0.2.0/24"],
          }
        : setItem,
    );
    draft.plans = [
      {
        id: "work-default",
        rules: [
          ...(draft.plans?.[0].rules ?? []),
          {
            pattern: "internal.corp.example",
            target: "local",
            dns: "system",
          },
        ],
      },
    ];

    const diff = computePolicyDiff(doc, draft, views);
    expect(diff.hasChanges).toBe(true);
    expect(diff.items.some((item) => item.section === "sets")).toBe(true);
    expect(diff.items.some((item) => item.section === "plans")).toBe(true);
    expect(
      diff.droppedPatterns.some((item) => item.pattern === "docs.dev.example"),
    ).toBe(true);
    const dropped = diff.droppedPatterns.find(
      (item) => item.pattern === "docs.dev.example",
    )!;
    expect(dropped.affectedDeviceNames).toContain("Demo-Phone");
    expect(dropped.affectedDeviceNames).not.toContain("Demo-TV");
    expect(
      diff.deviceImpacts.find((entry) => entry.device.id === "demo-hy2-03")
        ?.status,
    ).toBe("limited_visibility");
    expect(
      diff.deviceImpacts.find((entry) => entry.device.id === "demo-ss-05")
        ?.status,
    ).toBe("fixed_exempt");
  });

  it("computes rollback diff including route reorders and removed assignment rules", () => {
    const previousDoc: Policy = structuredClone(doc);
    previousDoc.routes = [
      doc.routes[1],
      doc.routes[0],
      { set: "shop-global", group: "g-jp", transport: "standard" },
    ];
    previousDoc.assignments = (doc.assignments ?? []).map((entry) =>
      entry.user === "demo-tuic-01"
        ? {
            ...entry,
            rules: [{ pattern: "video.media.example", no_quic: false }],
          }
        : entry,
    );
    const rollbackDiff = computePolicyDiff(doc, previousDoc, views);
    expect(rollbackDiff.hasChanges).toBe(true);
    expect(
      rollbackDiff.items.some(
        (item) => item.section === "routes" && item.entityId === "cn-direct",
      ),
    ).toBe(true);
    expect(
      rollbackDiff.items.some(
        (item) =>
          item.section === "assignments" &&
          item.entityId === "tuic/demo-tuic-01",
      ),
    ).toBe(true);
  });

  it("separates complete 15/15 pulls from partial/mixed and unrecorded pulls in rollback fetch evidence", () => {
    const mixedAndPartialObserved: Observed = {
      revision: 12,
      accounts: {},
      fetches: {
        "tuic/demo-tuic-01": makeRoleMap(ALL_ROLES, 12),
        "trojan/demo-trojan-02": {
          ...makeRoleMap(ALL_ROLES, 12),
          "policy:fakeip": { revision: 11, time: 1699999000 },
        },
        "hysteria2/demo-hy2-03": makeRoleMap(SHARED_ROLES, 12),
        "wireguard/demo-wg-04": makeRoleMap(ALL_ROLES, 11),
        "ss/demo-ss-05": makeRoleMap(ALL_ROLES, 12),
      },
    };
    const extraAccounts: Accounts = {
      ...accounts,
      rows: [
        ...accounts.rows,
        {
          id: "demo-tuic-06",
          protocol: "tuic",
          name: "Demo-NoRecord",
          target: "auto",
          managed: true,
          export_blocked: null,
          enabled: true,
          available: true,
          online: false,
          last: null,
          ip: null,
          up: 0,
          down: 0,
        },
        {
          id: "demo-tuic-07",
          protocol: "tuic",
          name: "Demo-Disabled",
          target: "auto",
          managed: true,
          export_blocked: null,
          enabled: false,
          available: true,
          online: false,
          last: null,
          ip: null,
          up: 0,
          down: 0,
        },
      ],
    };
    const evidenceViews = buildDeviceViews(
      doc,
      12,
      extraAccounts,
      mixedAndPartialObserved,
      undefined,
    );
    const evidence = summarizeRollbackFetchEvidence(evidenceViews, 12);
    expect(evidence).toEqual({
      autoDevices: 5,
      completeCurrentPullDevices: 1,
      partialCurrentPullDevices: 2,
      noCurrentPullEvidenceDevices: 2,
    });

    const namedOnlyAndExtraMixed: Observed = {
      revision: 12,
      accounts: {},
      fetches: {
        "tuic/demo-tuic-01": {
          ...makeRoleMap(ALL_ROLES, 12),
          "extra:legacy": { revision: 11, time: 1699999000 },
        },
        "trojan/demo-trojan-02": {
          named: { revision: 12, time: 1700000100 },
        },
      },
    };
    const edgeViews = buildDeviceViews(
      doc,
      12,
      accounts,
      namedOnlyAndExtraMixed,
      undefined,
    );
    expect(summarizeRollbackFetchEvidence(edgeViews, 12)).toEqual({
      autoDevices: 4,
      completeCurrentPullDevices: 0,
      partialCurrentPullDevices: 1,
      noCurrentPullEvidenceDevices: 3,
    });
  });

  it("blocks rollback confirmation on wrong target, selection change, stale base rev, dirty draft or busy state", () => {
    const base = {
      pendingTargetRev: 11,
      pendingBaseRev: 12,
      activePreviewRev: 11,
      currentRevision: 12,
      availableHistoryRevs: [11, 10],
      dirty: false,
      busy: false,
    };
    expect(canConfirmRollbackTarget(base)).toBe(true);
    expect(canConfirmRollbackTarget({ ...base, activePreviewRev: 10 })).toBe(
      false,
    );
    expect(canConfirmRollbackTarget({ ...base, pendingTargetRev: 10 })).toBe(
      false,
    );
    expect(canConfirmRollbackTarget({ ...base, pendingTargetRev: null })).toBe(
      false,
    );
    expect(canConfirmRollbackTarget({ ...base, currentRevision: 13 })).toBe(
      false,
    );
    expect(
      canConfirmRollbackTarget({ ...base, availableHistoryRevs: [10] }),
    ).toBe(false);
    expect(canConfirmRollbackTarget({ ...base, dirty: true })).toBe(false);
    expect(canConfirmRollbackTarget({ ...base, busy: true })).toBe(false);
  });

  it("resolves startup-account draft binding changes (deny, fixed, removal) without overwriting managed registry targets", () => {
    const startupAccounts: Accounts = {
      revision: 6,
      listeners: [
        { protocol: "tuic", host: "127.0.0.1", port: 8446, supported: true },
      ],
      rows: [
        {
          id: "startup-tuic-01",
          protocol: "tuic",
          name: "Startup-Phone",
          target: "auto",
          managed: false,
          export_blocked: null,
          enabled: true,
          available: true,
          online: true,
          last: 1700000000,
          ip: "198.51.100.10",
          up: 10,
          down: 20,
        },
        {
          id: "managed-tuic-01",
          protocol: "tuic",
          name: "Managed-Phone",
          target: "auto",
          managed: true,
          export_blocked: null,
          enabled: true,
          available: true,
          online: true,
          last: 1700000000,
          ip: "198.51.100.11",
          up: 10,
          down: 20,
        },
      ],
    };

    const denyDraft: Policy = {
      ...structuredClone(doc),
      bindings: [
        {
          protocol: "tuic",
          user: "startup-tuic-01",
          target: "deny",
          device: "Startup-Phone",
        },
        {
          protocol: "tuic",
          user: "managed-tuic-01",
          target: "deny",
          device: "Ignored-For-Managed",
        },
      ],
    };
    const denyViews = buildDeviceViews(
      denyDraft,
      12,
      startupAccounts,
      undefined,
      undefined,
    );
    const deniedStartup = denyViews.find(
      (item) => item.id === "startup-tuic-01",
    )!;
    expect(deniedStartup.target).toBe("deny");
    expect(deniedStartup.enabled).toBe(false);
    expect(deniedStartup.exportBlocked).toBe("requires_auto");
    expect(deniedStartup.attentionKind).toBe("fixed_or_disabled");
    const deniedSim = simulateDeviceHost(
      denyDraft,
      deniedStartup,
      "chat.ai.example",
    );
    expect(deniedSim.layer).toBe("gate");
    expect(deniedSim.clientRouteKind).toBe("blocked");
    expect(deniedSim.gatewayTarget).toBe("deny");

    const managedUnchanged = denyViews.find(
      (item) => item.id === "managed-tuic-01",
    )!;
    expect(managedUnchanged.target).toBe("auto");
    expect(managedUnchanged.enabled).toBe(true);
    expect(managedUnchanged.name).toBe("Managed-Phone");

    const removedBindingDraft: Policy = {
      ...structuredClone(doc),
      bindings: [],
    };
    const removedViews = buildDeviceViews(
      removedBindingDraft,
      12,
      startupAccounts,
      undefined,
      undefined,
    );
    const unboundStartup = removedViews.find(
      (item) => item.id === "startup-tuic-01",
    )!;
    expect(unboundStartup.target).toBe("inherit");
    expect(unboundStartup.enabled).toBe(true);
    expect(unboundStartup.exportBlocked).toBe("requires_auto");
    const unboundSim = simulateDeviceHost(
      removedBindingDraft,
      unboundStartup,
      "chat.ai.example",
    );
    expect(unboundSim.layer).toBe("gate");
    expect(unboundSim.clientRouteKind).toBe("fallback_direct");
    expect(unboundSim.gatewayTarget).toBe("inherit");
    expect(unboundSim.unmatched).toBe(true);
  });

  it("evaluates client sing-box feed precedence independently from gateway first-match order on overlapping shared sets", () => {
    const overlapDoc: Policy = {
      ...structuredClone(doc),
      sets: [
        { id: "set-gw-first", entries: ["overlap.example.org"], srs: null },
        { id: "set-local-second", entries: ["overlap.example.org"], srs: null },
        {
          id: "set-fakeip-first",
          entries: ["transport.example.org"],
          srs: null,
        },
        { id: "set-tcp-second", entries: ["transport.example.org"], srs: null },
      ],
      routes: [
        { set: "set-gw-first", group: "g-asia", transport: "standard" },
        { set: "set-local-second", group: "g-local", transport: "standard" },
        { set: "set-fakeip-first", group: "g-jp", transport: "fakeip" },
        { set: "set-tcp-second", group: "g-asia", transport: "tcp" },
      ],
      assignments: [],
    };
    const overlapViews = buildDeviceViews(
      overlapDoc,
      12,
      accounts,
      undefined,
      undefined,
    );
    const phone = overlapViews.find((item) => item.id === "demo-tuic-01")!;

    const routeSim = simulateDeviceHost(
      overlapDoc,
      phone,
      "overlap.example.org",
    );
    expect(routeSim.gatewayTarget).toBe("sg-edge");
    expect(routeSim.matchedSetId).toBe("set-gw-first");
    expect(routeSim.clientRouteKind).toBe("local");
    expect(routeSim.clientDns).toBe("cn");
    expect(routeSim.warnings).toContain("shared_feed_overlap_precedence");

    const transportSim = simulateDeviceHost(
      overlapDoc,
      phone,
      "transport.example.org",
    );
    expect(transportSim.gatewayTarget).toBe("jp-relay");
    expect(transportSim.matchedSetId).toBe("set-fakeip-first");
    expect(transportSim.clientRouteKind).toBe("tunnel");
    expect(transportSim.clientDns).toBe("global");
    expect(transportSim.ipv4Only).toBe(true);
    expect(transportSim.noQuic).toBe(true);
    expect(transportSim.warnings).toContain("shared_feed_overlap_precedence");

    const accountLocalOverTcpDoc: Policy = {
      ...structuredClone(overlapDoc),
      assignments: [
        {
          protocol: "tuic",
          user: "demo-tuic-01",
          plan: null,
          rules: [{ pattern: "transport.example.org", target: "local" }],
        },
      ],
    };
    const localViews = buildDeviceViews(
      accountLocalOverTcpDoc,
      12,
      accounts,
      undefined,
      undefined,
    );
    const localPhone = localViews.find((item) => item.id === "demo-tuic-01")!;
    const localOverTcpSim = simulateDeviceHost(
      accountLocalOverTcpDoc,
      localPhone,
      "transport.example.org",
    );
    expect(localOverTcpSim.clientRouteKind).toBe("local");
    expect(localOverTcpSim.noQuic).toBeNull();
  });

  it("reports dropped inherited plan patterns when deleting an assignment with empty own rules", () => {
    const baseWithInheritedPlan: Policy = {
      ...structuredClone(doc),
      plans: [
        {
          id: "private-plan",
          rules: [
            {
              pattern: "private.example.org",
              target: "sg-edge",
              dns: "global",
            },
          ],
        },
      ],
      assignments: [
        {
          protocol: "tuic",
          user: "demo-tuic-01",
          plan: "private-plan",
          rules: [],
        },
      ],
    };
    const afterDelete: Policy = {
      ...structuredClone(baseWithInheritedPlan),
      assignments: [],
    };
    const afterViews = buildDeviceViews(
      afterDelete,
      12,
      accounts,
      observed,
      undefined,
    );
    const diff = computePolicyDiff(
      baseWithInheritedPlan,
      afterDelete,
      afterViews,
    );
    expect(
      diff.droppedPatterns.some(
        (entry) =>
          entry.pattern === "private.example.org" &&
          entry.sourceSection === "assignments" &&
          entry.sourceId === "tuic/demo-tuic-01",
      ),
    ).toBe(true);
    const phoneImpact = diff.deviceImpacts.find(
      (entry) => entry.device.id === "demo-tuic-01",
    );
    expect(phoneImpact?.status).toBe("affected");
    expect(phoneImpact?.droppedPatterns).toContain("private.example.org");
  });

  it("matches backend domain-suffix, leading-dot, case and CIDR boundary rules without simulating * wildcards", () => {
    expect(matchesHost("example.org", "api.example.org")).toBe(true);
    expect(matchesHost(".example.org", "example.org")).toBe(true);
    expect(matchesHost(".example.org", "sub.example.org")).toBe(true);
    expect(matchesHost("EXAMPLE.ORG", "sub.example.org")).toBe(true);
    expect(matchesHost("example.org", "notexample.org")).toBe(false);
    expect(matchesHost("*.example.org", "api.example.org")).toBe(false);

    expect(patternsOverlap("example.org", "api.example.org")).toBe(true);
    expect(patternsOverlap(".example.org", "sub.example.org")).toBe(true);
    expect(patternsOverlap("EXAMPLE.ORG", "example.org")).toBe(true);
    expect(patternsOverlap("example.org", "notexample.org")).toBe(false);
    expect(patternsOverlap("*.example.org", "api.example.org")).toBe(false);
    expect(patternsOverlap("192.0.2.0/24", "192.0.2.42")).toBe(true);
    expect(patternsOverlap("192.0.2.0/24", "198.51.100.42")).toBe(false);
  });
});

it("detects profile-only edits and reset in publication previews", () => {
  const doc = makeBasePolicy();
  const full: Policy = {
    ...doc,
    profile_sync: { mode: "full", interval_seconds: 60 },
  };
  expect(computePolicyDiff(doc, full, []).items).toMatchObject([
    { section: "profile_sync", changeKind: "added" },
  ]);
  expect(
    computePolicyDiff(
      full,
      { ...full, profile_sync: { mode: "full", interval_seconds: 120 } },
      [],
    ).hasChanges,
  ).toBe(true);
  expect(computePolicyDiff(full, doc, []).items).toMatchObject([
    { section: "profile_sync", changeKind: "removed" },
  ]);
});
