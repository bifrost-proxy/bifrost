import { test, expect } from "@playwright/test";
import { closeActiveDrawer } from "./helpers/policy-vpn-origin";

const POLICY_ENDPOINT = "/_bifrost/api/policy";

test("PolicyNodeEditor preserves, sets and clears optional scalar srs URL through real backend validate, publish and reload", async ({
  page,
}) => {
  page.setDefaultTimeout(20000);
  const baseline = await (await page.request.get(POLICY_ENDPOINT)).json();
  const srsKeepUrl =
    "https://raw.githubusercontent.com/demo/rules/geosite-cn.srs";
  const srsAddedUrl =
    "https://raw.githubusercontent.com/demo/rules/media-extra.srs";

  const seededDoc = {
    nodes: [
      {
        id: "sg-srs",
        endpoint: "trojan://sg-srs.example.org:8443",
        credential: "SG_SRS",
      },
    ],
    sets: [
      {
        id: "srs-keep",
        entries: ["cn.example.org"],
        srs: srsKeepUrl,
      },
      {
        id: "srs-empty",
        entries: ["media.example.org"],
        srs: null,
      },
    ],
    groups: [
      { id: "g-local", mode: "fixed", options: ["local"], default: "local" },
      {
        id: "g-asia",
        mode: "fixed",
        options: ["sg-srs"],
        default: "sg-srs",
      },
    ],
    routes: [
      { set: "srs-keep", group: "g-local", transport: "standard" },
      { set: "srs-empty", group: "g-asia", transport: "standard" },
    ],
    bindings: [],
    plans: [],
    assignments: [],
  };

  const seedRes = await page.request.post(POLICY_ENDPOINT, {
    data: {
      action: "publish",
      revision: baseline.revision,
      document: seededDoc,
    },
  });
  expect(seedRes.ok()).toBeTruthy();
  const seededSnap = await seedRes.json();

  try {
    await page.setViewportSize({ width: 1400, height: 900 });
    await page.goto("/_bifrost/policy");
    await page.getByTestId("policy-row-global").click();

    // 1) Unrelated edit on a set that already has a scalar srs URL
    await page.getByTestId("dag-node-match:route:0:srs-keep").click();
    const inspector = page.getByTestId("policy-node-inspector");
    await expect(inspector).toBeVisible();
    await expect(inspector.locator("#entries")).toHaveAttribute(
      "placeholder",
      "example.org\n192.0.2.0/24",
    );
    const srsInput = inspector.locator("input#srs");
    await expect(srsInput).toHaveValue(srsKeepUrl);
    await inspector
      .locator("#entries")
      .fill("cn.example.org\ncn2.example.org");
    await inspector
      .getByRole("button", { name: "Apply to draft" })
      .nth(1)
      .click();
    await closeActiveDrawer(page);

    await page.getByRole("button", { name: "Validate" }).click();
    await expect(page.getByText("Valid policy")).toBeVisible();
    await page
      .getByRole("button", { name: "Publish Global Policy", exact: true })
      .click();
    await page
      .getByRole("dialog")
      .getByRole("button", {
        name: `Confirm Publish Global v${seededSnap.revision + 1}`,
      })
      .click();
    await expect(page.getByTestId("policy-revision-tag")).toContainText(
      `v${seededSnap.revision + 1} · Published`,
    );

    await page.reload();
    const afterUnrelated = await (
      await page.request.get(POLICY_ENDPOINT)
    ).json();
    const keepAfterUnrelated = afterUnrelated.document.sets.find(
      (item: { id: string }) => item.id === "srs-keep",
    );
    expect(typeof keepAfterUnrelated.srs).toBe("string");
    expect(Array.isArray(keepAfterUnrelated.srs)).toBe(false);
    expect(keepAfterUnrelated.srs).toBe(srsKeepUrl);
    expect(keepAfterUnrelated.entries).toEqual([
      "cn.example.org",
      "cn2.example.org",
    ]);

    await page.getByTestId("policy-row-global").click();
    await page.getByTestId("dag-node-match:route:0:srs-keep").click();
    await expect(inspector.locator("input#srs")).toHaveValue(srsKeepUrl);
    await closeActiveDrawer(page);

    // 2) Set scalar srs URL on a set that previously had srs: null
    await page.getByTestId("dag-node-match:route:1:srs-empty").click();
    await expect(inspector.locator("input#srs")).toHaveValue("");
    await inspector.locator("input#srs").fill(srsAddedUrl);
    await inspector
      .getByRole("button", { name: "Apply to draft" })
      .nth(1)
      .click();
    await closeActiveDrawer(page);

    await page.getByRole("button", { name: "Validate" }).click();
    await expect(page.getByText("Valid policy")).toBeVisible();
    await page
      .getByRole("button", { name: "Publish Global Policy", exact: true })
      .click();
    await page
      .getByRole("dialog")
      .getByRole("button", {
        name: `Confirm Publish Global v${seededSnap.revision + 2}`,
      })
      .click();
    await expect(page.getByTestId("policy-revision-tag")).toContainText(
      `v${seededSnap.revision + 2} · Published`,
    );

    await page.reload();
    const afterSet = await (await page.request.get(POLICY_ENDPOINT)).json();
    const emptyAfterSet = afterSet.document.sets.find(
      (item: { id: string }) => item.id === "srs-empty",
    );
    expect(typeof emptyAfterSet.srs).toBe("string");
    expect(emptyAfterSet.srs).toBe(srsAddedUrl);

    await page.getByTestId("policy-row-global").click();
    await page.getByTestId("dag-node-match:route:1:srs-empty").click();
    await expect(inspector.locator("input#srs")).toHaveValue(srsAddedUrl);
    await closeActiveDrawer(page);

    // 3) Clear scalar srs URL back to null
    await page.getByTestId("dag-node-match:route:0:srs-keep").click();
    await inspector.locator("input#srs").fill("");
    await inspector
      .getByRole("button", { name: "Apply to draft" })
      .nth(1)
      .click();
    await closeActiveDrawer(page);

    await page.getByRole("button", { name: "Validate" }).click();
    await expect(page.getByText("Valid policy")).toBeVisible();
    await page
      .getByRole("button", { name: "Publish Global Policy", exact: true })
      .click();
    await page
      .getByRole("dialog")
      .getByRole("button", {
        name: `Confirm Publish Global v${seededSnap.revision + 3}`,
      })
      .click();
    await expect(page.getByTestId("policy-revision-tag")).toContainText(
      `v${seededSnap.revision + 3} · Published`,
    );

    await page.reload();
    const afterClear = await (await page.request.get(POLICY_ENDPOINT)).json();
    const keepAfterClear = afterClear.document.sets.find(
      (item: { id: string }) => item.id === "srs-keep",
    );
    expect(keepAfterClear.srs).toBeNull();
    await page.getByTestId("policy-row-global").click();
    await page.getByTestId("dag-node-match:route:0:srs-keep").click();
    await expect(inspector.locator("input#srs")).toHaveValue("");
  } finally {
    const current = await (await page.request.get(POLICY_ENDPOINT)).json();
    const reset = await page.request.post(POLICY_ENDPOINT, {
      data: {
        action: "publish",
        revision: current.revision,
        document: baseline.document,
      },
    });
    expect(reset.ok()).toBeTruthy();
  }
});

test("real backend validates domain suffixes/CIDRs, rejects * wildcards, and DAG reflects gateway continuation and conditional client ip_is_private node", async ({
  page,
}) => {
  page.setDefaultTimeout(20000);
  const baseline = await (await page.request.get(POLICY_ENDPOINT)).json();
  const semDoc = {
    nodes: [
      {
        id: "sg-sem",
        endpoint: "trojan://sg-sem.example.org:8443",
        credential: "SG_SEM",
      },
    ],
    sets: [
      {
        id: "srs-only-set",
        entries: [],
        srs: "https://raw.githubusercontent.com/demo/rules/remote-only.srs",
      },
      {
        id: "gw-domain-set",
        entries: [".app.example.org", "UPPER.EXAMPLE.ORG", "192.0.2.0/24"],
        srs: null,
      },
    ],
    groups: [
      { id: "g-sem", mode: "fixed", options: ["sg-sem"], default: "sg-sem" },
    ],
    routes: [
      { set: "srs-only-set", group: "g-sem", transport: "standard" },
      { set: "gw-domain-set", group: "g-sem", transport: "standard" },
    ],
    bindings: [
      {
        protocol: "tuic",
        user: "sem-user",
        target: "auto",
        device: "sem-user",
      },
    ],
    plans: [
      {
        id: "sem-plan",
        rules: [
          { pattern: "quic-only.example.org", no_quic: false },
          { pattern: "app.example.org", target: "local" },
          { pattern: "blocked.example.org", target: "reject" },
          { pattern: "10.0.0.0/8", target: "sg-sem" },
          { pattern: "100.64.0.0/10", target: "sg-sem" },
          { pattern: "192.168.1.0/24", target: "reject" },
          { pattern: "192.0.2.0/24", target: "sg-sem" },
        ],
      },
    ],
    assignments: [
      {
        protocol: "tuic",
        user: "sem-user",
        plan: "sem-plan",
        rules: [],
      },
    ],
  };

  // Confirm real backend rejects * wildcard entries in both Set.entries and Plan.rules
  const wildcardSetRes = await page.request.post(POLICY_ENDPOINT, {
    data: {
      action: "validate",
      document: {
        ...semDoc,
        sets: [
          ...semDoc.sets,
          { id: "bad-wild-set", entries: ["*.example.org"], srs: null },
        ],
      },
    },
  });
  expect(wildcardSetRes.status()).toBe(400);
  expect(await wildcardSetRes.text()).toContain("Invalid set bad-wild-set");

  const wildcardGlobSetRes = await page.request.post(POLICY_ENDPOINT, {
    data: {
      action: "validate",
      document: {
        ...semDoc,
        sets: [
          ...semDoc.sets,
          { id: "bad-glob-set", entries: ["api-*.example.org"], srs: null },
        ],
      },
    },
  });
  expect(wildcardGlobSetRes.status()).toBe(400);

  const wildcardPlanRes = await page.request.post(POLICY_ENDPOINT, {
    data: {
      action: "validate",
      document: {
        ...semDoc,
        plans: [
          {
            id: "sem-plan",
            rules: [{ pattern: "*.example.org", target: "sg-sem" }],
          },
        ],
      },
    },
  });
  expect(wildcardPlanRes.status()).toBe(400);

  const seedRes = await page.request.post(POLICY_ENDPOINT, {
    data: {
      action: "publish",
      revision: baseline.revision,
      document: semDoc,
    },
  });
  expect(seedRes.ok()).toBeTruthy();

  try {
    // Confirm real Rust backend explain decisions match leading-dot, case, dot-boundary, CIDR and continuation semantics
    const explainSubdomain = await (
      await page.request.post(POLICY_ENDPOINT, {
        data: {
          action: "explain",
          protocol: "tuic",
          user: "sem-user",
          host: "sub.upper.example.org",
        },
      })
    ).json();
    expect(explainSubdomain.target).toBe("sg-sem");
    expect(explainSubdomain.matched).toBe("gw-domain-set");

    const explainBoundaryMiss = await (
      await page.request.post(POLICY_ENDPOINT, {
        data: {
          action: "explain",
          protocol: "tuic",
          user: "sem-user",
          host: "notapp.example.org",
        },
      })
    ).json();
    expect(explainBoundaryMiss.target).toBe("inherit");

    const explainQuicOnly = await (
      await page.request.post(POLICY_ENDPOINT, {
        data: {
          action: "explain",
          protocol: "tuic",
          user: "sem-user",
          host: "quic-only.example.org",
        },
      })
    ).json();
    expect(explainQuicOnly.target).toBe("inherit");

    const explainLocalFallthrough = await (
      await page.request.post(POLICY_ENDPOINT, {
        data: {
          action: "explain",
          protocol: "tuic",
          user: "sem-user",
          host: "app.example.org",
        },
      })
    ).json();
    expect(explainLocalFallthrough.target).toBe("sg-sem");
    expect(explainLocalFallthrough.matched).toBe("gw-domain-set");

    const explainPrivateTunnel = await (
      await page.request.post(POLICY_ENDPOINT, {
        data: {
          action: "explain",
          protocol: "tuic",
          user: "sem-user",
          host: "10.0.0.1",
        },
      })
    ).json();
    expect(explainPrivateTunnel.target).toBe("sg-sem");

    const explainPrivateReject = await (
      await page.request.post(POLICY_ENDPOINT, {
        data: {
          action: "explain",
          protocol: "tuic",
          user: "sem-user",
          host: "192.168.1.5",
        },
      })
    ).json();
    expect(explainPrivateReject.target).toBe("deny");

    await page.setViewportSize({ width: 1400, height: 900 });
    await page.goto("/_bifrost/policy");

    // Global DAG in Gateway view: remote-SRS-only set continues on gateway and gateway has no client DNS nodes
    await page.getByTestId("policy-row-global").click();
    await page.getByText("Gateway view (Bifrost)", { exact: true }).click();
    await expect(
      page.getByTestId("dag-node-exit:gateway-continue"),
    ).toBeVisible();
    await expect(page.getByTestId("policy-dag-dns-branch")).toContainText(
      "Gateway view does not evaluate client DNS rules",
    );
    await expect(page.locator('[data-testid^="dag-node-dns:"]')).toHaveCount(0);

    // Plan DAG in Gateway view: no-target rule continues, local rule falls through to global routes, reject -> deny
    await page.getByTestId("policy-back-to-list").click();
    await page.getByTestId("policy-row-plan:sem-plan").click();
    await expect(
      page.getByTestId("dag-node-exit:gateway-continue"),
    ).toBeVisible();
    await expect(
      page.getByTestId("dag-node-exit:inherit-global"),
    ).toBeVisible();
    await expect(
      page.getByTestId("dag-node-exit:builtin:deny"),
    ).toBeVisible();
    await expect(
      page.locator(
        '.policy-dag-svg path[data-edge-from="match:plan_rule:sem-plan:0"][data-edge-to="exit:gateway-continue"]',
      ),
    ).toHaveCount(1);
    await expect(
      page.locator(
        '.policy-dag-svg path[data-edge-from="match:plan_rule:sem-plan:1"][data-edge-to="exit:inherit-global"]',
      ),
    ).toHaveCount(1);

    // Switch Plan DAG to Client view: explicit conditional ip_is_private node without forcing CIDRs to deterministic DIRECT
    await page.getByText("Client view (sing-box)", { exact: true }).click();
    const privateCondNode = page.getByTestId(
      "dag-node-match:client-private-ip",
    );
    await expect(privateCondNode).toBeVisible();
    await expect(privateCondNode).toContainText("ip_is_private");
    await expect(
      page.locator(
        '.policy-dag-svg path[data-edge-from="match:client-private-ip"][data-edge-to="exit:builtin:local"]',
      ),
    ).toHaveCount(1);
    await expect(
      page.locator(
        '.policy-dag-svg path[data-edge-from="match:plan_rule:sem-plan:3"][data-edge-to="exit:node:sg-sem"]',
      ),
    ).toHaveCount(1);
    await expect(
      page.locator(
        '.policy-dag-svg path[data-edge-from="match:plan_rule:sem-plan:4"][data-edge-to="exit:node:sg-sem"]',
      ),
    ).toHaveCount(1);
    await expect(
      page.locator(
        '.policy-dag-svg path[data-edge-from="match:plan_rule:sem-plan:5"][data-edge-to="exit:builtin:reject"]',
      ),
    ).toHaveCount(1);
    await page.getByTestId("dag-toggle-dense-rules").click();
    await expect(
      page.locator(
        '.policy-dag-svg path[data-edge-from="match:plan_rule:sem-plan:6"][data-edge-to="exit:node:sg-sem"]',
      ),
    ).toHaveCount(1);
    await privateCondNode.click();
    const inspector = page.getByTestId("policy-node-inspector");
    await expect(inspector).toContainText("100.64.0.0/10");
    await expect(inspector).toContainText("IsPublicAddr");
    await closeActiveDrawer(page);
  } finally {
    const current = await (await page.request.get(POLICY_ENDPOINT)).json();
    const reset = await page.request.post(POLICY_ENDPOINT, {
      data: {
        action: "publish",
        revision: current.revision,
        document: baseline.document,
      },
    });
    expect(reset.ok()).toBeTruthy();
  }
});

test("1500+1500 non-diverging and overlapping policies stay responsive on first screen and live edit against real isolated backend", async ({
  page,
}) => {
  page.setDefaultTimeout(30000);
  const baseline = await (await page.request.get(POLICY_ENDPOINT)).json();
  const entriesA = Array.from(
    { length: 1500 },
    (_, idx) => `svc-${idx}.alpha.example.org`,
  );
  const entriesBNonOverlap = Array.from(
    { length: 1500 },
    (_, idx) => `svc-${idx}.notalpha.example.org`,
  );
  const entriesBOverlap = entriesBNonOverlap.slice();
  entriesBOverlap[1499] = "edge.svc-1499.alpha.example.org";

  const nonDivergingDoc = {
    nodes: [
      {
        id: "sg-big",
        endpoint: "trojan://sg-big.example.org:8443",
        credential: "SG_BIG",
      },
    ],
    sets: [
      { id: "big-set-a", entries: entriesA, srs: null },
      { id: "big-set-b", entries: entriesBNonOverlap, srs: null },
    ],
    groups: [
      { id: "g-big-gw", mode: "fixed", options: ["sg-big"], default: "sg-big" },
      { id: "g-big-local", mode: "fixed", options: ["local"], default: "local" },
    ],
    routes: [
      { set: "big-set-a", group: "g-big-gw", transport: "standard" },
      { set: "big-set-b", group: "g-big-gw", transport: "standard" },
    ],
    bindings: [],
    plans: [
      {
        id: "big-plan",
        rules: [{ pattern: "plan.example.org", target: "sg-big" }],
      },
    ],
    assignments: [],
  };

  const seed1 = await page.request.post(POLICY_ENDPOINT, {
    data: {
      action: "publish",
      revision: baseline.revision,
      document: nonDivergingDoc,
    },
  });
  expect(seed1.ok()).toBeTruthy();
  const snap1 = await seed1.json();

  try {
    await page.setViewportSize({ width: 1400, height: 900 });

    // 1) Non-diverging 1500+1500 first screen + live edit
    const firstScreenStart = Date.now();
    await page.goto("/_bifrost/policy");
    await expect(page.getByTestId("policy-row-global")).toBeVisible();
    const nonDivFirstScreenMs = Date.now() - firstScreenStart;
    await expect(page.getByTestId("policy-row-global")).not.toContainText(
      "Client/Gateway differ",
    );
    await page.getByTestId("policy-row-global").click();
    await expect(page.getByTestId("dag-overlap-alert")).toHaveCount(0);

    await page.getByTestId("dag-node-match:route:1:big-set-b").click();
    const inspector = page.getByTestId("policy-node-inspector");
    await inspector.locator("#group").click();
    await page
      .locator(".ant-select-item-option-content:visible")
      .getByText("g-big-local", { exact: true })
      .click();
    const editStart = Date.now();
    await inspector
      .getByRole("button", { name: "Apply to draft" })
      .first()
      .click();
    await expect(page.getByTestId("policy-revision-tag")).toContainText(
      "Draft",
    );
    const nonDivEditMs = Date.now() - editStart;
    // Even after switching route #2 to local, domain boundary (alpha vs notalpha) must NOT false-positive
    await expect(page.getByTestId("dag-overlap-alert")).toHaveCount(0);
    await closeActiveDrawer(page);

    // 2) Publish applicable diverging 1500+1500 with end-of-list subdomain overlap
    const overlappingDoc = {
      ...nonDivergingDoc,
      sets: [
        { id: "big-set-a", entries: entriesA, srs: null },
        { id: "big-set-b", entries: entriesBOverlap, srs: null },
      ],
      routes: [
        { set: "big-set-a", group: "g-big-gw", transport: "standard" },
        { set: "big-set-b", group: "g-big-local", transport: "standard" },
      ],
    };
    const seed2 = await page.request.post(POLICY_ENDPOINT, {
      data: {
        action: "publish",
        revision: snap1.revision,
        document: overlappingDoc,
      },
    });
    expect(seed2.ok()).toBeTruthy();

    const overlapFirstStart = Date.now();
    await page.goto("/_bifrost/policy");
    await expect(page.getByTestId("policy-row-global")).toContainText(
      "Client/Gateway differ",
    );
    const overlapFirstScreenMs = Date.now() - overlapFirstStart;

    await page.getByTestId("policy-row-global").click();
    await expect(page.getByTestId("dag-overlap-alert")).toContainText(
      "svc-1499.alpha.example.org",
    );

    // Live edit route #2 back to g-big-gw -> overlap clears immediately
    await page.getByTestId("dag-node-match:route:1:big-set-b").click();
    await inspector.locator("#group").click();
    await page
      .locator(".ant-select-item-option-content:visible")
      .getByText("g-big-gw", { exact: true })
      .click();
    const overlapEditStart = Date.now();
    await inspector
      .getByRole("button", { name: "Apply to draft" })
      .first()
      .click();
    await expect(page.getByTestId("dag-overlap-alert")).toHaveCount(0);
    const overlapEditMs = Date.now() - overlapEditStart;

    expect(nonDivFirstScreenMs).toBeLessThan(8000);
    expect(nonDivEditMs).toBeLessThan(2000);
    expect(overlapFirstScreenMs).toBeLessThan(8000);
    expect(overlapEditMs).toBeLessThan(2000);
  } finally {
    const current = await (await page.request.get(POLICY_ENDPOINT)).json();
    const reset = await page.request.post(POLICY_ENDPOINT, {
      data: {
        action: "publish",
        revision: current.revision,
        document: baseline.document,
      },
    });
    expect(reset.ok()).toBeTruthy();
  }
});
