import { describe, expect, it } from "vitest";
import type { Accounts, Policy } from "../../api/policy";
import { buildPolicyDag, buildPolicyListItems } from "./dag";
import { buildDeviceViews } from "./model";

function makeDemoPolicy(): Policy {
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
        entries: ["chat.ai.example", "192.0.2.0/24"],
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
        options: ["sg-edge", "jp-relay"],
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
      { set: "media-ai", group: "g-asia", transport: "tcp" },
      { set: "shop-global", group: "g-jp", transport: "fakeip-tcp" },
    ],
    bindings: [
      {
        protocol: "tuic",
        user: "startup-tuic-01",
        target: "auto",
        device: "Startup-Phone",
      },
    ],
    plans: [
      {
        id: "work-default",
        rules: [
          { pattern: "ads.tracker.example", target: "reject" },
          {
            pattern: "internal.corp.example",
            target: "local",
            dns: "system",
          },
          {
            pattern: "video.media.example",
            target: "sg-edge",
            dns: "global",
            ipv4_only: true,
          },
          { pattern: "192.0.2.42", target: "local" },
        ],
      },
    ],
    assignments: [
      {
        protocol: "tuic",
        user: "startup-tuic-01",
        plan: "work-default",
        rules: [{ pattern: "override.example.org", target: "jp-relay" }],
      },
    ],
  };
}

const baseAccounts: Accounts = {
  revision: 3,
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
      last: 1735000000,
      ip: "198.51.100.10",
      up: 100,
      down: 200,
    },
  ],
};

describe("Policy JSON-to-DAG projection", () => {
  it("lists real policies without duplicating global JSON", () => {
    const doc = makeDemoPolicy();
    const views = buildDeviceViews(doc, 12, baseAccounts, undefined, undefined);
    const list = buildPolicyListItems(doc, views);
    expect(list.map((item) => item.key)).toEqual([
      "global",
      "plan:work-default",
      "assignment:tuic/startup-tuic-01",
    ]);
    expect(list[0].ruleCount).toBe(3);
    expect(list[0].accountCount).toBe(1);
    expect(list[1].accountCount).toBe(1);
  });

  it("projects left-to-right global DAG with independent DNS branch and IP DNS bypass count", () => {
    const doc = makeDemoPolicy();
    const views = buildDeviceViews(doc, 12, baseAccounts, undefined, undefined);
    const clientDag = buildPolicyDag(doc, { kind: "global" }, "client", views);
    expect(clientDag.isEmpty).toBe(false);
    expect(clientDag.brokenRefs).toEqual([]);
    expect(clientDag.matchNodes.map((n) => n.title)).toEqual([
      "cn-direct",
      "media-ai",
      "shop-global",
      "fallback",
    ]);
    expect(clientDag.groupNodes.map((n) => n.title)).toEqual([
      "g-local",
      "g-asia",
      "g-jp",
    ]);
    expect(clientDag.exitNodes.map((n) => n.title)).toEqual([
      "local",
      "sg-edge",
      "jp-relay",
    ]);
    expect(clientDag.dnsNodes.map((n) => n.title)).toEqual([
      "ipv4",
      "fakeip",
      "cn",
      "global",
    ]);
    expect(clientDag.ipBypassedCount).toBe(1);
    expect(clientDag.hasPerspectiveDivergence).toBe(true);

    const gatewayDag = buildPolicyDag(doc, { kind: "global" }, "gateway", views);
    expect(gatewayDag.exitNodes.map((n) => n.title)).toContain("inherit");
    expect(
      gatewayDag.edges.some(
        (e) => e.from === "group:g-asia" && e.to === "exit:node:jp-relay",
      ),
    ).toBe(false);
    expect(
      gatewayDag.edges.some(
        (e) => e.from === "group:g-asia" && e.to === "exit:node:sg-edge",
      ),
    ).toBe(true);
  });

  it("detects overlapping shared route precedence divergence between client and gateway", () => {
    const doc = makeDemoPolicy();
    doc.sets = [
      { id: "set-gw-first", entries: ["overlap.example.org"], srs: null },
      { id: "set-local-second", entries: ["overlap.example.org"], srs: null },
    ];
    doc.routes = [
      { set: "set-gw-first", group: "g-asia", transport: "standard" },
      { set: "set-local-second", group: "g-local", transport: "standard" },
    ];
    const views = buildDeviceViews(doc, 12, baseAccounts, undefined, undefined);
    const dag = buildPolicyDag(doc, { kind: "global" }, "client", views);
    expect(dag.overlaps).toHaveLength(1);
    expect(dag.overlaps[0].pattern).toBe("overlap.example.org");
    expect(dag.overlaps[0].clientSummary).toContain("policy-local");
    expect(dag.overlaps[0].gatewaySummary).toContain("sg-edge");
    expect(dag.hasPerspectiveDivergence).toBe(true);
  });

  it("handles empty policy cleanly with unmatched default fallback", () => {
    const emptyDoc: Policy = {
      nodes: [],
      sets: [],
      groups: [],
      routes: [],
      bindings: [],
      plans: [],
      assignments: [],
    };
    const dag = buildPolicyDag(emptyDoc, { kind: "global" }, "client", []);
    expect(dag.isEmpty).toBe(true);
    expect(dag.brokenRefs).toEqual([]);
    expect(dag.matchNodes).toHaveLength(1);
    expect(dag.matchNodes[0].isFallback).toBe(true);
    expect(dag.exitNodes.map((n) => n.title)).toEqual(["local"]);
    expect(dag.dnsNodes.map((n) => n.title)).toEqual(["cn"]);
  });

  it("surfaces broken references for missing set, group, node, and plan", () => {
    const brokenDoc: Policy = {
      nodes: [],
      sets: [{ id: "ok-set", entries: ["a.example.org"], srs: null }],
      groups: [
        {
          id: "g-missing-node",
          mode: "fixed",
          options: ["ghost-node"],
          default: "ghost-node",
        },
      ],
      routes: [
        { set: "ghost-set", group: "ghost-group", transport: "standard" },
        { set: "ok-set", group: "g-missing-node", transport: "standard" },
      ],
      bindings: [
        {
          protocol: "tuic",
          user: "startup-tuic-01",
          target: "auto",
          device: "",
        },
      ],
      plans: [],
      assignments: [
        {
          protocol: "tuic",
          user: "startup-tuic-01",
          plan: "ghost-plan",
          rules: [],
        },
      ],
    };
    const views = buildDeviceViews(
      brokenDoc,
      12,
      baseAccounts,
      undefined,
      undefined,
    );
    const globalDag = buildPolicyDag(
      brokenDoc,
      { kind: "global" },
      "client",
      views,
    );
    expect(globalDag.brokenRefs.map((b) => b.missingKind).sort()).toEqual([
      "group",
      "node",
      "set",
    ]);

    const assignmentDag = buildPolicyDag(
      brokenDoc,
      { kind: "assignment", protocol: "tuic", user: "startup-tuic-01" },
      "client",
      views,
    );
    expect(assignmentDag.brokenRefs.some((b) => b.missingKind === "plan")).toBe(
      true,
    );
  });

  it("reflects draft startup binding deny/removal short-circuit in assignment DAG", () => {
    const doc = makeDemoPolicy();
    doc.bindings = [
      {
        protocol: "tuic",
        user: "startup-tuic-01",
        target: "deny",
        device: "Startup-Phone",
      },
    ];
    const views = buildDeviceViews(doc, 12, baseAccounts, undefined, undefined);
    const dag = buildPolicyDag(
      doc,
      { kind: "assignment", protocol: "tuic", user: "startup-tuic-01" },
      "client",
      views,
    );
    expect(dag.gateShortCircuit?.reason).toBe("deny");
    expect(dag.exitNodes.map((n) => n.title)).toEqual(["reject"]);
    expect(dag.matchNodes).toEqual([]);
  });

  it("projects plan DNS branch with system, global, ipv4 and excludes IP patterns from DNS", () => {
    const doc = makeDemoPolicy();
    const views = buildDeviceViews(doc, 12, baseAccounts, undefined, undefined);
    const planDag = buildPolicyDag(
      doc,
      { kind: "plan", planId: "work-default" },
      "client",
      views,
    );
    expect(planDag.dnsNodes.map((n) => n.title)).toEqual([
      "ipv4",
      "cn",
      "global",
      "system",
    ]);
    expect(planDag.ipBypassedCount).toBe(1);
  });

  it("never places DNS as a mandatory serial hop and guarantees zero outgoing edges from DNS nodes", () => {
    const doc = makeDemoPolicy();
    const views = buildDeviceViews(doc, 12, baseAccounts, undefined, undefined);
    const scopes = [
      { kind: "global" as const },
      { kind: "plan" as const, planId: "work-default" },
      {
        kind: "assignment" as const,
        protocol: "tuic",
        user: "startup-tuic-01",
      },
    ];
    for (const scope of scopes) {
      for (const perspective of ["client", "gateway"] as const) {
        const dag = buildPolicyDag(doc, scope, perspective, views);
        for (const node of [
          dag.entryNode,
          ...dag.matchNodes,
          ...dag.groupNodes,
          ...dag.exitNodes,
        ]) {
          expect(node.column).not.toBe("dns");
        }
        expect(dag.edges.some((edge) => edge.from.startsWith("dns:"))).toBe(
          false,
        );
      }
    }

    const ipOnlyPlanDoc: Policy = {
      ...makeDemoPolicy(),
      plans: [
        {
          id: "ip-only",
          rules: [{ pattern: "198.51.100.0/24", target: "direct" }],
        },
      ],
    };
    const ipOnlyClientDag = buildPolicyDag(
      ipOnlyPlanDoc,
      { kind: "plan", planId: "ip-only" },
      "client",
      views,
    );
    expect(
      ipOnlyClientDag.edges.filter(
        (edge) =>
          edge.from === "match:plan_rule:ip-only:0" && edge.kind === "dns",
      ),
    ).toEqual([]);
    expect(ipOnlyClientDag.ipBypassedCount).toBe(1);

    const ipOnlyGatewayDag = buildPolicyDag(
      ipOnlyPlanDoc,
      { kind: "plan", planId: "ip-only" },
      "gateway",
      views,
    );
    expect(ipOnlyGatewayDag.dnsNodes).toEqual([]);
    expect(ipOnlyGatewayDag.ipBypassedCount).toBe(1);
  });

  it("matches backend domain-suffix, leading-dot, case and dot-boundary overlap semantics without simulating * wildcards", () => {
    const checkOverlap = (entriesA: string[], entriesB: string[]) => {
      const doc = makeDemoPolicy();
      doc.sets = [
        { id: "set-gw", entries: entriesA, srs: null },
        { id: "set-local", entries: entriesB, srs: null },
      ];
      doc.routes = [
        { set: "set-gw", group: "g-asia", transport: "standard" },
        { set: "set-local", group: "g-local", transport: "standard" },
      ];
      return buildPolicyDag(doc, { kind: "global" }, "client", []).overlaps;
    };

    expect(checkOverlap(["example.org"], ["api.example.org"])).toHaveLength(1);
    expect(checkOverlap(["api.example.org"], ["example.org"])).toHaveLength(1);
    expect(checkOverlap([".example.org"], ["example.org"])).toHaveLength(1);
    expect(checkOverlap([".example.org"], ["sub.example.org"])).toHaveLength(1);
    expect(checkOverlap(["EXAMPLE.ORG"], ["sub.example.org"])).toHaveLength(1);

    expect(checkOverlap(["example.org"], ["notexample.org"])).toEqual([]);
    expect(checkOverlap([".example.org"], ["notexample.org"])).toEqual([]);
    expect(checkOverlap(["*.example.org"], ["api.example.org"])).toEqual([]);
    expect(checkOverlap(["*.example.org"], ["example.org"])).toEqual([]);
    expect(checkOverlap(["api-*.example.org"], ["api-v1.example.org"])).toEqual(
      [],
    );
  });

  it("skips non-diverging 1500+1500 sets quickly and detects end-of-list overlaps on all applicable diverging types", () => {
    const entriesA = Array.from(
      { length: 1500 },
      (_, idx) => `svc-${idx}.alpha.example.org`,
    );
    const entriesBNoOverlap = Array.from(
      { length: 1500 },
      (_, idx) => `svc-${idx}.beta.example.org`,
    );
    const entriesBOverlap = entriesBNoOverlap.slice();
    entriesBOverlap[1499] = "edge.svc-1499.alpha.example.org";

    const nonDivergingDoc: Policy = {
      ...makeDemoPolicy(),
      sets: [
        { id: "big-a", entries: entriesA, srs: null },
        { id: "big-b", entries: entriesBNoOverlap, srs: null },
      ],
      routes: [
        { set: "big-a", group: "g-asia", transport: "standard" },
        { set: "big-b", group: "g-jp", transport: "standard" },
      ],
    };
    const t0 = performance.now();
    const listItems = buildPolicyListItems(nonDivergingDoc, []);
    const globalDag = buildPolicyDag(
      nonDivergingDoc,
      { kind: "global" },
      "client",
      [],
    );
    const nonDivergingMs = performance.now() - t0;
    expect(listItems[0].hasOverlap).toBe(false);
    expect(globalDag.overlaps).toEqual([]);
    expect(nonDivergingMs).toBeLessThan(200);

    const divergingCases: Array<{
      label: string;
      firstGroup: string;
      firstTransport: string;
      secondGroup: string;
      secondTransport: string;
      expectedClientSummary: string;
    }> = [
      {
        label: "gateway before local",
        firstGroup: "g-asia",
        firstTransport: "standard",
        secondGroup: "g-local",
        secondTransport: "standard",
        expectedClientSummary: "policy-local",
      },
      {
        label: "fakeip before tcp",
        firstGroup: "g-asia",
        firstTransport: "fakeip",
        secondGroup: "g-jp",
        secondTransport: "tcp",
        expectedClientSummary: "policy-ipv4",
      },
      {
        label: "standard before fakeip",
        firstGroup: "g-asia",
        firstTransport: "standard",
        secondGroup: "g-jp",
        secondTransport: "fakeip",
        expectedClientSummary: "policy-fakeip",
      },
      {
        label: "standard before tcp",
        firstGroup: "g-asia",
        firstTransport: "standard",
        secondGroup: "g-jp",
        secondTransport: "tcp",
        expectedClientSummary: "policy-tcp",
      },
      {
        label: "fakeip before fakeip-tcp",
        firstGroup: "g-asia",
        firstTransport: "fakeip",
        secondGroup: "g-jp",
        secondTransport: "fakeip-tcp",
        expectedClientSummary: "policy-tcp",
      },
    ];

    for (const testCase of divergingCases) {
      const doc: Policy = {
        ...makeDemoPolicy(),
        sets: [
          { id: "big-a", entries: entriesA, srs: null },
          { id: "big-b", entries: entriesBOverlap, srs: null },
        ],
        routes: [
          {
            set: "big-a",
            group: testCase.firstGroup,
            transport: testCase.firstTransport,
          },
          {
            set: "big-b",
            group: testCase.secondGroup,
            transport: testCase.secondTransport,
          },
        ],
      };
      const start = performance.now();
      const summary = buildPolicyListItems(doc, []);
      const dag = buildPolicyDag(doc, { kind: "global" }, "client", []);
      const elapsedMs = performance.now() - start;
      expect(summary[0].hasOverlap, testCase.label).toBe(true);
      expect(dag.overlaps, testCase.label).toHaveLength(1);
      expect(dag.overlaps[0].pattern, testCase.label).toBe(
        "svc-1499.alpha.example.org",
      );
      expect(dag.overlaps[0].clientSummary, testCase.label).toContain(
        testCase.expectedClientSummary,
      );
      expect(elapsedMs, testCase.label).toBeLessThan(200);
    }
  });

  it("matches gateway continuation semantics and shows an explicit conditional client ip_is_private node without overriding CIDRs to deterministic DIRECT", () => {
    const doc: Policy = {
      ...makeDemoPolicy(),
      sets: [
        {
          id: "srs-only",
          entries: [],
          srs: "https://raw.githubusercontent.com/demo/rules/remote.srs",
        },
        { id: "gw-set", entries: ["app.example.org"], srs: null },
      ],
      routes: [
        { set: "srs-only", group: "g-asia", transport: "standard" },
        { set: "gw-set", group: "g-jp", transport: "standard" },
      ],
      plans: [
        {
          id: "mixed-plan",
          rules: [
            { pattern: "quic-only.example.org", no_quic: false },
            { pattern: "local.example.org", target: "local" },
            { pattern: "blocked.example.org", target: "reject" },
            { pattern: "10.0.0.0/8", target: "sg-edge" },
            { pattern: "100.64.0.0/10", target: "sg-edge" },
            { pattern: "192.168.1.0/24", target: "reject" },
            { pattern: "192.0.2.0/24", target: "sg-edge" },
          ],
        },
      ],
    };

    const globalGw = buildPolicyDag(doc, { kind: "global" }, "gateway", []);
    expect(globalGw.dnsNodes).toEqual([]);
    expect(
      globalGw.edges.some(
        (edge) =>
          edge.from === "match:route:0:srs-only" &&
          edge.to === "exit:gateway-continue",
      ),
    ).toBe(true);

    const planGw = buildPolicyDag(
      doc,
      { kind: "plan", planId: "mixed-plan" },
      "gateway",
      [],
    );
    expect(planGw.dnsNodes).toEqual([]);
    expect(
      planGw.edges.some(
        (edge) =>
          edge.from === "match:plan_rule:mixed-plan:0" &&
          edge.to === "exit:gateway-continue",
      ),
    ).toBe(true);
    expect(
      planGw.edges.some(
        (edge) =>
          edge.from === "match:plan_rule:mixed-plan:1" &&
          edge.to === "exit:inherit-global",
      ),
    ).toBe(true);
    expect(
      planGw.edges.some(
        (edge) =>
          edge.from === "match:plan_rule:mixed-plan:2" &&
          edge.to === "exit:builtin:deny",
      ),
    ).toBe(true);
    expect(
      planGw.edges.some(
        (edge) =>
          edge.from === "match:plan_rule:mixed-plan:3" &&
          edge.to === "exit:node:sg-edge",
      ),
    ).toBe(true);

    const planClient = buildPolicyDag(
      doc,
      { kind: "plan", planId: "mixed-plan" },
      "client",
      [],
    );
    expect(
      planClient.matchNodes.some(
        (node) =>
          node.id === "match:client-private-ip" &&
          node.entityRef.kind === "client_private_ip",
      ),
    ).toBe(true);
    expect(
      planClient.edges.some(
        (edge) =>
          edge.from === "match:client-private-ip" &&
          edge.to === "exit:builtin:local" &&
          edge.kind === "inherit",
      ),
    ).toBe(true);
    expect(
      planClient.edges.some(
        (edge) =>
          edge.from === "match:plan_rule:mixed-plan:3" &&
          edge.to === "exit:node:sg-edge",
      ),
    ).toBe(true);
    expect(
      planClient.edges.some(
        (edge) =>
          edge.from === "match:plan_rule:mixed-plan:4" &&
          edge.to === "exit:node:sg-edge",
      ),
    ).toBe(true);
    expect(
      planClient.edges.some(
        (edge) =>
          edge.from === "match:plan_rule:mixed-plan:5" &&
          edge.to === "exit:builtin:reject",
      ),
    ).toBe(true);
    expect(
      planClient.edges.some(
        (edge) =>
          edge.from === "match:plan_rule:mixed-plan:6" &&
          edge.to === "exit:node:sg-edge",
      ),
    ).toBe(true);
  });

  it("keeps lightweight buildPolicyListItems summary strictly consistent with full buildPolicyDag", () => {
    const doc = makeDemoPolicy();
    const views = buildDeviceViews(doc, 12, baseAccounts, undefined, undefined);
    const items = buildPolicyListItems(doc, views);
    for (const item of items) {
      const dag = buildPolicyDag(doc, item.scope, "client", views);
      expect(item.dnsKeys).toEqual(
        dag.dnsNodes.map((node) =>
          node.entityRef.kind === "dns" ? node.entityRef.dnsKey : "cn",
        ),
      );
      expect(item.brokenCount).toBe(dag.brokenRefs.length);
      expect(item.hasOverlap).toBe(dag.overlaps.length > 0);
      expect(item.isEmpty).toBe(dag.isEmpty);
    }
  });
});
