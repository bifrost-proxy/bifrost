import fs from "node:fs/promises";
import { test, expect } from "@playwright/test";
import {
  closeActiveDrawer,
  installRollbackEvidenceRoutes,
  openBuiltFrontendVpnOrigin,
} from "./helpers/policy-vpn-origin";

test("edit a node, validate, publish and restore", async ({ page }) => {
  page.setDefaultTimeout(15000);
  const beforeSnap = await (
    await page.request.get("/_bifrost/api/policy")
  ).json();
  await page.goto("/_bifrost/policy");
  await page.getByRole("button", { name: "Rules & exits" }).click();
  await page.getByRole("tab", { name: /Nodes/ }).click();
  const add = page.getByRole("button", { name: /Add$/ });
  await expect(add).toBeVisible();
  await add.click();
  const dialog = page.locator('.ant-modal[role="dialog"]');
  await dialog.locator("#id").fill("sg-e2e");
  await dialog.locator("#endpoint").fill("trojan://sg.example.org:8443");
  await dialog.locator("#credential").fill("SG");
  await dialog.locator(".ant-btn-primary").click();
  await expect(page.getByText("sg-e2e", { exact: true })).toBeVisible();
  await closeActiveDrawer(page);
  await page.getByRole("button", { name: "Validate" }).click();
  await expect(page.getByText("Valid policy")).toBeVisible();
  await page
    .getByRole("button", { name: "Publish Global Policy", exact: true })
    .click();
  await page
    .getByRole("dialog")
    .getByRole("button", { name: /Confirm Publish Global/ })
    .click();
  const publishedRev = beforeSnap.revision + 1;
  const restoredRev = publishedRev + 1;
  await expect(page.getByTestId("policy-revision-tag")).toContainText(
    `v${publishedRev} · Published`,
  );
  await page.reload();
  await page.getByRole("button", { name: "Rules & exits" }).click();
  await page.getByRole("tab", { name: /Nodes/ }).click();
  await expect(page.getByText("sg-e2e", { exact: true })).toBeVisible();
  await closeActiveDrawer(page);
  await page.emulateMedia({ colorScheme: "dark" });
  await page.getByRole("button", { name: "Global diff & rollback" }).click();
  await expect(page.getByTestId("policy-changes-workspace")).toContainText(
    `Current v${publishedRev} → Target v${beforeSnap.revision} (published as v${restoredRev})`,
  );
  await expect(page.getByTestId("policy-rollback-evidence")).toContainText(
    "do not confirm client application",
  );
  await expect(page.getByTestId("policy-rollback-evidence")).toContainText(
    "no guarantee",
  );
  await page
    .getByTestId(`policy-rollback-restore-v${beforeSnap.revision}`)
    .click();
  await page
    .getByRole("button", {
      name: `Confirm Global Rollback v${beforeSnap.revision} → v${restoredRev}`,
    })
    .click();
  await expect(page.getByTestId("policy-revision-tag")).toContainText(
    `v${restoredRev} · Published`,
  );
  const afterSnap = await (
    await page.request.get("/_bifrost/api/policy")
  ).json();
  expect(afterSnap.revision).toBe(restoredRev);
  expect(afterSnap.document).toEqual(beforeSnap.document);
  await closeActiveDrawer(page);
  await page.getByRole("button", { name: "Rules & exits" }).click();
  await page.getByRole("tab", { name: /Nodes/ }).click();
  await expect(page.getByText("sg-e2e", { exact: true })).toHaveCount(0);
});

test("select a UDP listener for device bindings", async ({ page }) => {
  await page.emulateMedia({ colorScheme: "dark" });
  await page.goto("/_bifrost/policy");
  await page.getByRole("button", { name: "Rules & exits" }).click();
  await page.getByRole("tab", { name: /Bindings/ }).click();
  await page.getByRole("button", { name: /Add$/ }).click();
  const dialog = page.locator('.ant-modal[role="dialog"]');
  for (const protocol of ["hysteria2", "tuic", "wireguard"]) {
    await dialog.locator("#protocol").click();
    await page
      .locator(".ant-select-item-option-content")
      .getByText(protocol, { exact: true })
      .click();
    await expect(dialog).toContainText(protocol);
  }
});

test("issue, download and revoke an isolated device", async ({ page }) => {
  test.skip(
    process.env.BIFROST_UI_TEST_SERVE_BUILT_FRONTEND !== "1",
    "Requires the loopback admin origin with real VPN listeners",
  );
  const target = await openBuiltFrontendVpnOrigin(page);
  try {
    await page.goto(`${target.origin}/_bifrost/policy`);
    await page.getByRole("tab", { name: /Devices & Accounts/ }).click();
    await page.getByRole("button", { name: /New account$/ }).click();
    const dialog = page.getByRole("dialog");
    await dialog.locator("#name").fill("Guest tablet");
    await dialog.locator("#protocol").click();
    for (const protocol of [
      "Hysteria 2",
      "WireGuard",
      "Shadowsocks",
      "TUIC",
      "Trojan",
    ]) {
      await expect(
        page
          .locator(".ant-select-item-option-content")
          .filter({ hasText: protocol }),
      ).toHaveCount(1);
    }
    await page
      .locator(".ant-select-item-option-content")
      .filter({ hasText: /^TUIC/ })
      .click();
    await dialog.locator(".ant-modal-footer .ant-btn-primary").click();
    const row = page
      .getByTestId("accounts-credentials-panel")
      .locator("table")
      .first()
      .getByRole("row")
      .filter({ hasText: "Guest tablet" });
    await expect(row).toBeVisible();
    await page.reload();
    await page.getByRole("tab", { name: /Devices & Accounts/ }).click();
    await row.getByRole("button", { name: /QR & files$/ }).click();
    await dialog.getByRole("button", { name: "Generate profile" }).click();
    await expect(dialog.getByText(/^1 \/ \d+$/)).toBeVisible();
    await expect(dialog.getByText(/^2 \/ \d+$/)).toBeVisible();
    await dialog.getByRole("button", { name: "Pause" }).click();
    await expect(dialog.getByRole("button", { name: "Resume" })).toBeVisible();
    for (const extension of ["json", "bpf"]) {
      const ready = page.waitForEvent("download");
      await dialog
        .getByRole("button", { name: new RegExp("Download ." + extension) })
        .click();
      const file = await ready;
      expect(file.suggestedFilename()).toMatch(
        new RegExp("^Bifrost-Guest_tablet-tuic-.+\\." + extension + "$"),
      );
      expect(await file.failure()).toBeNull();
      const downloadPath = await file.path();
      expect(downloadPath).toBeTruthy();
      expect((await fs.stat(downloadPath!)).size).toBeGreaterThan(0);
      await file.delete();
    }
    await page.keyboard.press("Escape");
    await expect(dialog).toHaveCount(0);
    const confirm = async () => {
      const popover = page.locator(".ant-popconfirm:visible");
      await popover.locator(".ant-btn-primary").click();
      await expect(popover).toHaveCount(0);
    };
    await row.getByRole("button", { name: "Edit" }).click();
    await dialog.locator("#name").fill("Guest tablet 2");
    await dialog.locator(".ant-modal-footer .ant-btn-primary").click();
    await expect(row).toContainText("Guest tablet 2");
    await row.getByRole("button", { name: "Disable" }).click();
    await confirm();
    await expect(
      row.getByRole("button", { name: /QR & files$/ }),
    ).toBeDisabled();
    await row.getByRole("button", { name: "Enable" }).click();
    await confirm();
    await row.getByRole("button", { name: /Reset|Rotate/ }).click();
    await confirm();
    await page.emulateMedia({ colorScheme: "dark" });
    await page.reload();
    await page.getByRole("tab", { name: /Devices & Accounts/ }).click();
    await expect(row).toContainText("Guest tablet 2");
    await row.getByRole("button", { name: "Delete" }).click();
    await confirm();
    await expect(row).toHaveCount(0);
  } finally {
    await target.close();
  }
});

test("controlled backend verifies overlapping shared client feed vs gateway explain, removed inherited-plan fallback warning, and publish modal portal theme at narrow viewport", async ({
  page,
}) => {
  const policyEndpoint = "/_bifrost/api/policy";
  const baseline = await (await page.request.get(policyEndpoint)).json();
  const controlledDoc = {
    nodes: [
      {
        id: "sg-edge",
        endpoint: "trojan://sg.example.org:8443",
        credential: "SG",
      },
    ],
    sets: [
      { id: "set-gw-first", entries: ["overlap.example.org"], srs: null },
      { id: "set-local-second", entries: ["overlap.example.org"], srs: null },
    ],
    groups: [
      { id: "g-asia", mode: "fixed", options: ["sg-edge"], default: "sg-edge" },
      { id: "g-local", mode: "fixed", options: ["local"], default: "local" },
    ],
    routes: [
      { set: "set-gw-first", group: "g-asia", transport: "standard" },
      { set: "set-local-second", group: "g-local", transport: "standard" },
    ],
    bindings: [
      {
        protocol: "tuic",
        user: "ctrl-startup",
        target: "auto",
        device: "ctrl-startup",
      },
    ],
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
        user: "ctrl-startup",
        plan: "private-plan",
        rules: [],
      },
    ],
  };

  const seededRes = await page.request.post(policyEndpoint, {
    data: {
      action: "publish",
      revision: baseline.revision,
      document: controlledDoc,
    },
  });
  expect(seededRes.ok()).toBeTruthy();

  try {
    const overlapExplain = await (
      await page.request.post(policyEndpoint, {
        data: {
          action: "explain",
          protocol: "tuic",
          user: "ctrl-startup",
          host: "overlap.example.org",
        },
      })
    ).json();
    expect(overlapExplain.target).toBe("sg-edge");
    expect(overlapExplain.matched).toBe("set-gw-first");

    const beforePrivateExplain = await (
      await page.request.post(policyEndpoint, {
        data: {
          action: "explain",
          protocol: "tuic",
          user: "ctrl-startup",
          host: "private.example.org",
        },
      })
    ).json();
    expect(beforePrivateExplain.target).toBe("sg-edge");

    await page.goto("/_bifrost/policy");
    await expect(page.getByTestId("policy-list-view")).toBeVisible();
    await page.getByTestId("policy-row-global").click();
    await expect(page.getByTestId("dag-overlap-alert")).toContainText(
      "overlap.example.org",
    );
    await page.getByRole("button", { name: "Route test" }).click();
    await page.getByTestId("policy-simulate-account-select").click();
    await page
      .locator(".ant-select-item-option-content:visible")
      .filter({ hasText: "ctrl-startup" })
      .click();
    const simBox = page.getByTestId("policy-simulated-track");
    await simBox
      .getByLabel("Test domain or IP address")
      .fill("overlap.example.org");
    await simBox.getByRole("button", { name: "Simulate" }).click();
    await expect(simBox).toContainText("Device direct (local / DIRECT)");
    await expect(simBox).toContainText("Domestic DNS (CN-DNS)");
    await expect(page.getByTestId("policy-explain-api-result")).toContainText(
      "sg-edge",
    );
    await expect(simBox).toContainText(
      "Overlapping shared routes diverge across ends",
    );
    await closeActiveDrawer(page);

    await page.getByRole("tab", { name: /Devices & Accounts/ }).click();
    await page
      .getByTestId("accounts-subtab-switch")
      .getByText("Policy Bindings & Overrides")
      .click();
    const assignmentRow = page
      .getByRole("row")
      .filter({ hasText: "ctrl-startup" });
    await assignmentRow.getByRole("button", { name: "Remove" }).click();
    await page.locator(".ant-popconfirm:visible .ant-btn-primary").click();

    await page.setViewportSize({ width: 390, height: 844 });
    await page
      .getByRole("button", { name: "Publish Global Policy", exact: true })
      .click();
    const publishDialog = page.getByRole("dialog");
    await expect(
      publishDialog.getByTestId("policy-default-exit-warning"),
    ).toContainText("private.example.org");
    await expect(
      publishDialog.getByTestId("policy-default-exit-warning"),
    ).toContainText("final: DIRECT");
    const lightPortalStyles = await publishDialog.evaluate((dialogEl) => {
      const callout = dialogEl.querySelector(".policy-callout-amber");
      const diffCard = dialogEl.querySelector(".policy-diff-card");
      return {
        calloutBg: callout ? getComputedStyle(callout).backgroundColor : "",
        calloutColor: callout ? getComputedStyle(callout).color : "",
        diffBg: diffCard ? getComputedStyle(diffCard).backgroundColor : "",
        diffBorder: diffCard ? getComputedStyle(diffCard).borderBottomColor : "",
      };
    });
    expect(lightPortalStyles.calloutBg).toBe("rgb(255, 251, 230)");
    expect(lightPortalStyles.calloutColor).toBe("rgb(135, 77, 0)");
    expect(lightPortalStyles.diffBg).toBe("rgb(255, 255, 255)");
    expect(lightPortalStyles.diffBorder).toBe("rgb(229, 231, 235)");

    await page.emulateMedia({ colorScheme: "dark" });
    await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
    const darkPortalStyles = await publishDialog.evaluate((dialogEl) => {
      const callout = dialogEl.querySelector(".policy-callout-amber");
      const diffCard = dialogEl.querySelector(".policy-diff-card");
      return {
        calloutBg: callout ? getComputedStyle(callout).backgroundColor : "",
        calloutColor: callout ? getComputedStyle(callout).color : "",
        diffBg: diffCard ? getComputedStyle(diffCard).backgroundColor : "",
        diffBorder: diffCard ? getComputedStyle(diffCard).borderBottomColor : "",
      };
    });
    expect(darkPortalStyles.calloutBg).toBe("rgba(240, 154, 67, 0.16)");
    expect(darkPortalStyles.calloutColor).toBe("rgb(255, 213, 145)");
    expect(darkPortalStyles.diffBg).toBe("rgb(20, 20, 20)");
    expect(darkPortalStyles.diffBorder).toBe("rgb(48, 48, 48)");

    await publishDialog
      .getByRole("button", { name: /Confirm Publish Global/ })
      .click();
    await expect(publishDialog).toHaveCount(0);

    const afterPrivateExplain = await (
      await page.request.post(policyEndpoint, {
        data: {
          action: "explain",
          protocol: "tuic",
          user: "ctrl-startup",
          host: "private.example.org",
        },
      })
    ).json();
    expect(afterPrivateExplain.target).toBe("inherit");
  } finally {
    const current = await (await page.request.get(policyEndpoint)).json();
    const reset = await page.request.post(policyEndpoint, {
      data: {
        action: "publish",
        revision: current.revision,
        document: baseline.document,
      },
    });
    expect(reset.ok()).toBeTruthy();
  }
});

test("live startup account draft deny and binding removal match published backend explain, and exported sing-box template precedence diverges from gateway first-match on overlap", async ({
  page,
}) => {
  test.skip(
    process.env.BIFROST_UI_TEST_SERVE_BUILT_FRONTEND !== "1",
    "Requires built frontend served directly from loopback admin origin with live startup VPN accounts",
  );
  const target = await openBuiltFrontendVpnOrigin(page);
  try {
    const policy = `${target.origin}/_bifrost/api/policy`;
    const before = await (await page.request.get(policy)).json();
    const accounts = await (await page.request.get(`${policy}/devices`)).json();
    const startupTuic = accounts.rows.find(
      (row: { protocol: string; managed: boolean }) =>
        !row.managed && row.protocol === "tuic",
    );
    expect(startupTuic).toBeTruthy();
    const user = startupTuic.id as string;

    const overlapDoc = {
      nodes: [
        {
          id: "sg-edge",
          endpoint: "trojan://sg.example.org:8443",
          credential: "SG",
        },
      ],
      sets: [
        { id: "set-gw-first", entries: ["overlap.example.org"], srs: null },
        { id: "set-local-second", entries: ["overlap.example.org"], srs: null },
      ],
      groups: [
        {
          id: "g-asia",
          mode: "fixed",
          options: ["sg-edge"],
          default: "sg-edge",
        },
        { id: "g-local", mode: "fixed", options: ["local"], default: "local" },
      ],
      routes: [
        { set: "set-gw-first", group: "g-asia", transport: "standard" },
        { set: "set-local-second", group: "g-local", transport: "standard" },
      ],
      bindings: [
        {
          protocol: "tuic",
          user,
          target: "auto",
          device: "startup-tuic-real",
        },
      ],
      plans: [],
      assignments: [],
    };
    const pubOverlap = await page.request.post(policy, {
      data: {
        action: "publish",
        revision: before.revision,
        document: overlapDoc,
      },
    });
    expect(pubOverlap.ok()).toBeTruthy();

    try {
      const latestAccounts = await (
        await page.request.get(`${policy}/devices`)
      ).json();
      const exported = await (
        await page.request.post(`${policy}/devices`, {
          data: {
            action: "export_startup",
            protocol: "tuic",
            id: user,
            host: "127.0.0.1",
            revision: latestAccounts.revision,
          },
        })
      ).json();
      const routeRules = exported.config.route.rules as Array<{
        rule_set?: string;
        outbound?: string;
      }>;
      const dnsRules = exported.config.dns.rules as Array<{
        rule_set?: string;
        server?: string;
      }>;
      const localRouteIdx = routeRules.findIndex(
        (rule) => rule.rule_set === "policy-local",
      );
      const gwRouteIdx = routeRules.findIndex(
        (rule) => rule.rule_set === "policy-gateway",
      );
      expect(localRouteIdx).toBeGreaterThanOrEqual(0);
      expect(gwRouteIdx).toBeGreaterThan(localRouteIdx);
      expect(routeRules[localRouteIdx].outbound).toBe("DIRECT");

      const localDnsIdx = dnsRules.findIndex(
        (rule) => rule.rule_set === "policy-local",
      );
      const gwDnsIdx = dnsRules.findIndex(
        (rule) => rule.rule_set === "policy-gateway",
      );
      expect(localDnsIdx).toBeGreaterThanOrEqual(0);
      expect(gwDnsIdx).toBeGreaterThan(localDnsIdx);
      expect(dnsRules[localDnsIdx].server).toBe("CN-DNS");

      const explainOverlap = await (
        await page.request.post(policy, {
          data: {
            action: "explain",
            protocol: "tuic",
            user,
            host: "overlap.example.org",
          },
        })
      ).json();
      expect(explainOverlap.target).toBe("sg-edge");
      expect(explainOverlap.matched).toBe("set-gw-first");

      await page.setViewportSize({ width: 1380, height: 880 });
      await page.goto(`${target.origin}/_bifrost/policy`);
      await page.getByTestId("policy-row-global").click();
      await expect(page.getByTestId("dag-overlap-alert")).toContainText(
        "overlap.example.org",
      );
      await page.getByRole("button", { name: "Route test" }).click();
      await page.getByTestId("policy-simulate-account-select").click();
      await page
        .locator(".ant-select-item-option-content:visible")
        .filter({ hasText: "startup-tuic-real" })
        .click();
      const simBox = page.getByTestId("policy-simulated-track");
      await simBox
        .getByLabel("Test domain or IP address")
        .fill("overlap.example.org");
      await expect(simBox).toContainText("Device direct (local / DIRECT)");
      await expect(simBox).toContainText("Domestic DNS (CN-DNS)");
      await expect(simBox).toContainText("sg-edge");
      await expect(simBox).toContainText(
        "Overlapping shared routes diverge across ends",
      );
      await closeActiveDrawer(page);

      await page.getByRole("button", { name: "Rules & exits" }).click();
      await page.getByRole("tab", { name: /Bindings/ }).click();
      await page
        .getByRole("row")
        .filter({ hasText: "startup-tuic-real" })
        .getByRole("button", { name: "Edit" })
        .click();
      const dialog = page.locator('.ant-modal[role="dialog"]');
      await dialog.locator("#target").click();
      await page
        .locator(".ant-select-item-option-content:visible")
        .getByText("deny", { exact: true })
        .click();
      await dialog.locator(".ant-btn-primary").click();
      await expect(dialog).toHaveCount(0);
      await closeActiveDrawer(page);

      await page.getByRole("button", { name: "Route test" }).click();
      await page.getByTestId("policy-simulate-account-select").click();
      await page
        .locator(".ant-select-item-option-content:visible")
        .filter({ hasText: "startup-tuic-real" })
        .click();
      await simBox
        .getByLabel("Test domain or IP address")
        .fill("overlap.example.org");
      await expect(simBox).toContainText("Blocked");
      await expect(simBox).toContainText("Gateway deny");
      await closeActiveDrawer(page);

      await page
        .getByRole("button", { name: "Publish Global Policy", exact: true })
        .click();
      await page
        .getByRole("dialog")
        .getByRole("button", { name: /Confirm Publish Global/ })
        .click();
      await expect(page.getByRole("dialog")).toHaveCount(0);
      const explainDeny = await (
        await page.request.post(policy, {
          data: {
            action: "explain",
            protocol: "tuic",
            user,
            host: "overlap.example.org",
          },
        })
      ).json();
      expect(explainDeny.target).toBe("deny");

      await page.getByRole("button", { name: "Rules & exits" }).click();
      await page.getByRole("tab", { name: /Bindings/ }).click();
      await page
        .getByRole("row")
        .filter({ hasText: "startup-tuic-real" })
        .getByRole("button", { name: "Remove" })
        .click();
      await page.locator(".ant-popconfirm:visible .ant-btn-primary").click();
      await closeActiveDrawer(page);

      await page.getByRole("button", { name: "Route test" }).click();
      await page.getByTestId("policy-simulate-account-select").click();
      await page
        .locator(".ant-select-item-option-content:visible")
        .filter({ hasText: user })
        .click();
      await simBox
        .getByLabel("Test domain or IP address")
        .fill("overlap.example.org");
      await expect(simBox).toContainText("Inherit main Bifrost rules");
      await closeActiveDrawer(page);

      await page
        .getByRole("button", { name: "Publish Global Policy", exact: true })
        .click();
      await page
        .getByRole("dialog")
        .getByRole("button", { name: /Confirm Publish Global/ })
        .click();
      await expect(page.getByRole("dialog")).toHaveCount(0);
      const explainInherit = await (
        await page.request.post(policy, {
          data: {
            action: "explain",
            protocol: "tuic",
            user,
            host: "overlap.example.org",
          },
        })
      ).json();
      expect(explainInherit.target).toBe("inherit");
    } finally {
      const current = await (await page.request.get(policy)).json();
      const restore = await page.request.post(policy, {
        data: {
          action: "publish",
          revision: current.revision,
          document: before.document,
        },
      });
      expect(restore.ok()).toBeTruthy();
    }
  } finally {
    await target.close();
  }
});

test("settings redirects, vertical menu and account policy drafts", async ({
  page,
}) => {
  const beforeSnap = await (
    await page.request.get("/_bifrost/api/policy")
  ).json();
  await page.goto("/_bifrost/policy");
  await expect(page).toHaveURL(/settings\?tab=policy/);
  const tab = (name: RegExp | string) => page.getByRole("tab", { name });
  await expect(page.getByRole("tab", { name: /Policies$/ })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await expect(page.locator(".policy-workspace-nav [role='tab']")).toHaveCount(
    2,
  );
  await page.getByRole("button", { name: "Rules & exits" }).click();
  const plans = tab(/Shared plans/);
  await plans.click();
  const box = await plans.boundingBox();
  const status = await tab(/Rule delivery/).boundingBox();
  expect(status!.y).toBeGreaterThan(box!.y);
  await page.getByRole("button", { name: /Add$/ }).click();
  const dialog = page.locator('.ant-modal[role="dialog"]');
  await dialog.locator("#id").fill("family-test");
  await dialog.getByText("Add rule").click();
  await dialog
    .getByPlaceholder(/example.org \/ 192/)
    .fill("family.example.org");
  await dialog.locator("#rules_0_target").click();
  await page
    .locator(".ant-select-item-option-content")
    .getByText("Device direct", { exact: true })
    .click();
  await dialog.getByText("Save to draft").click();
  await expect(dialog).toBeHidden();
  await expect(
    page.getByRole("cell", { name: /^family-test\b/ }),
  ).toBeVisible();
  await closeActiveDrawer(page);
  await page.getByRole("button", { name: "Validate" }).click();
  await expect(page.getByText("Valid policy")).toBeVisible();
  await page.getByRole("button", { name: "Rules & exits" }).click();
  await page.getByRole("tab", { name: /Bindings/ }).click();
  await page.getByRole("button", { name: /Add$/ }).click();
  for (const [key, value] of [
    ["protocol", "tuic"],
    ["target", "auto"],
  ]) {
    await dialog.locator("#" + key).click();
    await page
      .locator(".ant-select-item-option-content:visible")
      .getByText(value, { exact: true })
      .click();
  }
  await dialog.locator("#user").fill("family-device");
  await dialog.locator(".ant-btn-primary").click();
  await expect(dialog).toBeHidden();
  await expect(page.getByRole("cell", { name: "family-device" })).toBeVisible();
  await tab(/Account policies/).click();
  await expect(tab(/Account policies/)).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await page.getByRole("button", { name: /Add$/ }).click();
  await dialog.locator("#id").click();
  await page
    .locator(".ant-select-item-option-content:visible")
    .filter({ hasText: "family-device" })
    .click();
  await dialog.locator("#plan").click();
  await page
    .locator(".ant-select-item-option-content:visible")
    .getByText("family-test")
    .click();
  await dialog.getByText("Save to draft").click();
  await expect(dialog).toBeHidden();
  await expect(
    page.getByRole("cell", { name: /^family-test\b/ }),
  ).toBeVisible();
  await closeActiveDrawer(page);
  await page
    .getByRole("button", { name: "Publish Global Policy", exact: true })
    .click();
  await page
    .getByRole("dialog")
    .getByRole("button", { name: /Confirm Publish Global/ })
    .click();
  const publishedRev = beforeSnap.revision + 1;
  const restoredRev = publishedRev + 1;
  await expect(page.getByTestId("policy-revision-tag")).toContainText(
    `v${publishedRev} · Published`,
  );
  await page.reload();
  await tab(/Devices & Accounts/).click();
  await page
    .getByTestId("accounts-subtab-switch")
    .getByText("Policy Bindings & Overrides")
    .click();
  await expect(
    page.getByRole("cell", { name: "family-test", exact: true }),
  ).toBeVisible();
  await expect(page.getByRole("cell", { name: /^family-test\b/ })).toHaveCount(
    2,
  );
  await page.emulateMedia({ colorScheme: "dark" });
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  await page
    .getByTestId("accounts-subtab-switch")
    .getByText("Fetch & Gateway Evidence")
    .click();
  await expect(page.getByText(/Fetches since restart/)).toBeVisible();
  await tab(/Policy Management/).click();
  await page.getByRole("button", { name: "Global diff & rollback" }).click();
  await expect(page.getByTestId("policy-changes-workspace")).toContainText(
    `Current v${publishedRev} → Target v${beforeSnap.revision} (published as v${restoredRev})`,
  );
  await page
    .getByTestId(`policy-rollback-restore-v${beforeSnap.revision}`)
    .click();
  await page
    .getByRole("button", {
      name: `Confirm Global Rollback v${beforeSnap.revision} → v${restoredRev}`,
    })
    .click();
  await expect(page.getByTestId("policy-revision-tag")).toContainText(
    `v${restoredRev} · Published`,
  );
  const afterSnap = await (
    await page.request.get("/_bifrost/api/policy")
  ).json();
  expect(afterSnap.revision).toBe(restoredRev);
  expect(afterSnap.document).toEqual(beforeSnap.document);
  await closeActiveDrawer(page);
  await expect(page.getByTestId("policy-row-plan:family-test")).toHaveCount(0);
  await page.setViewportSize({ width: 390, height: 800 });
  await expect(page.getByTestId("policy-list-mobile")).toBeVisible();
  await page.getByTestId("policy-row-global").click();
  await expect(page.getByTestId("policy-dag-mobile-list")).toBeVisible();
  const overflowPx = await page.evaluate(
    () =>
      document.documentElement.scrollWidth -
      document.documentElement.clientWidth,
  );
  expect(overflowPx).toBeLessThanOrEqual(2);
});

test("rollback guards block unpreviewed targets, close on selection change, preserve dirty protection, report pull evidence and persist exact revision content", async ({
  page,
}) => {
  const policyEndpoint = "/_bifrost/api/policy";
  const baseline = await (await page.request.get(policyEndpoint)).json();
  const docA = {
    ...structuredClone(baseline.document),
    nodes: [
      ...baseline.document.nodes,
      {
        id: "rollback-target-a",
        endpoint: "trojan://a.example.org:8443",
        credential: "REF_A",
      },
    ],
  };
  const docB = {
    ...structuredClone(baseline.document),
    nodes: [
      ...baseline.document.nodes,
      {
        id: "rollback-target-b",
        endpoint: "trojan://b.example.org:8443",
        credential: "REF_B",
      },
    ],
  };
  const docC = {
    ...structuredClone(baseline.document),
    nodes: [
      ...baseline.document.nodes,
      {
        id: "rollback-target-c",
        endpoint: "trojan://c.example.org:8443",
        credential: "REF_C",
      },
    ],
  };

  const resA = await page.request.post(policyEndpoint, {
    data: { action: "publish", revision: baseline.revision, document: docA },
  });
  expect(resA.ok()).toBeTruthy();
  const snapA = await resA.json();

  const resB = await page.request.post(policyEndpoint, {
    data: { action: "publish", revision: snapA.revision, document: docB },
  });
  expect(resB.ok()).toBeTruthy();
  const snapB = await resB.json();

  const resC = await page.request.post(policyEndpoint, {
    data: { action: "publish", revision: snapB.revision, document: docC },
  });
  expect(resC.ok()).toBeTruthy();
  const snapC = await resC.json();

  try {
    await installRollbackEvidenceRoutes(page, snapC.revision, snapB.revision);

    await page.goto("/_bifrost/policy");
    await page.getByRole("button", { name: "Global diff & rollback" }).click();

    const nextRev = snapC.revision + 1;
    await expect(page.getByTestId("policy-rollback-evidence")).toContainText(
      `v${snapC.revision} pull evidence across 3 auto-routed device(s): 1 complete (15/15) · 1 partial/mixed · 1 without v${snapC.revision} pull evidence`,
    );
    await expect(page.getByTestId("policy-rollback-evidence")).toContainText(
      "do not confirm client application",
    );
    await expect(page.getByTestId("policy-rollback-evidence")).toContainText(
      "no guarantee",
    );
    await expect(
      page.getByTestId("policy-rollback-evidence"),
    ).not.toContainText(`currently on v${snapC.revision}`);

    await expect(
      page.getByTestId(`policy-rollback-restore-v${snapB.revision}`),
    ).toBeEnabled();
    await expect(
      page.getByTestId(`policy-rollback-restore-v${snapA.revision}`),
    ).toBeDisabled();

    await page
      .getByTestId(`policy-rollback-restore-v${snapB.revision}`)
      .click();
    await expect(
      page.getByRole("button", {
        name: `Confirm Global Rollback v${snapB.revision} → v${nextRev}`,
      }),
    ).toBeVisible();
    await page
      .getByTestId(`policy-rollback-preview-v${snapA.revision}`)
      .click();
    await expect(
      page.getByRole("button", {
        name: `Confirm Global Rollback v${snapB.revision} → v${nextRev}`,
      }),
    ).toHaveCount(0);
    await expect(
      page.getByTestId(`policy-rollback-restore-v${snapB.revision}`),
    ).toBeDisabled();
    await expect(
      page.getByTestId(`policy-rollback-restore-v${snapA.revision}`),
    ).toBeEnabled();
    const unchangedSnap = await (
      await page.request.get(policyEndpoint)
    ).json();
    expect(unchangedSnap.revision).toBe(snapC.revision);

    await page
      .getByTestId(`policy-rollback-restore-v${snapA.revision}`)
      .click();
    await expect(
      page.getByRole("button", {
        name: `Confirm Global Rollback v${snapA.revision} → v${nextRev}`,
      }),
    ).toBeVisible();
    await closeActiveDrawer(page);
    await page.getByRole("button", { name: "Refresh" }).click();
    await page.getByRole("button", { name: "Global diff & rollback" }).click();
    await expect(
      page.getByRole("button", {
        name: `Confirm Global Rollback v${snapA.revision} → v${nextRev}`,
      }),
    ).toHaveCount(0);
    await closeActiveDrawer(page);

    await page.getByRole("button", { name: "Rules & exits" }).click();
    await page.getByRole("tab", { name: /Nodes/ }).click();
    await page.getByRole("button", { name: /Add$/ }).click();
    const dialog = page.locator('.ant-modal[role="dialog"]');
    await dialog.locator("#id").fill("dirty-unsaved");
    await dialog.locator("#endpoint").fill("trojan://dirty.example.org:8443");
    await dialog.locator("#credential").fill("DIRTY");
    await dialog.locator(".ant-btn-primary").click();
    await closeActiveDrawer(page);
    await page.getByRole("button", { name: "Global diff & rollback" }).click();
    await page
      .getByTestId("policy-changes-workspace")
      .getByText(/History & Rollback/)
      .click();
    await expect(page.getByTestId("policy-changes-workspace")).toContainText(
      "Discard or publish draft edits before rolling back.",
    );
    await expect(
      page.getByTestId(`policy-rollback-restore-v${snapB.revision}`),
    ).toBeDisabled();
    await expect(
      page.getByTestId(`policy-rollback-restore-v${snapA.revision}`),
    ).toBeDisabled();
    await closeActiveDrawer(page);
    await page.getByRole("button", { name: "Discard" }).click();
    await page.getByRole("button", { name: "Global diff & rollback" }).click();

    await page
      .getByTestId(`policy-rollback-preview-v${snapA.revision}`)
      .click();
    await expect(page.getByTestId("policy-changes-workspace")).toContainText(
      `Current v${snapC.revision} → Target v${snapA.revision} (published as v${nextRev})`,
    );
    await page
      .getByTestId(`policy-rollback-restore-v${snapA.revision}`)
      .click();
    await page
      .getByRole("button", {
        name: `Confirm Global Rollback v${snapA.revision} → v${nextRev}`,
      })
      .click();
    await expect(page.getByTestId("policy-revision-tag")).toContainText(
      `v${nextRev} · Published`,
    );

    const storedSnap = await (await page.request.get(policyEndpoint)).json();
    expect(storedSnap.revision).toBe(nextRev);
    expect(storedSnap.document).toEqual(snapA.document);
    expect(
      storedSnap.document.nodes.map((node: { id: string }) => node.id),
    ).toContain("rollback-target-a");
    expect(
      storedSnap.document.nodes.map((node: { id: string }) => node.id),
    ).not.toContain("rollback-target-b");
    expect(
      storedSnap.document.nodes.map((node: { id: string }) => node.id),
    ).not.toContain("rollback-target-c");
  } finally {
    const current = await (await page.request.get(policyEndpoint)).json();
    const reset = await page.request.post(policyEndpoint, {
      data: {
        action: "publish",
        revision: current.revision,
        document: baseline.document,
      },
    });
    expect(reset.ok()).toBeTruthy();
  }
});

test("protocol status separates live sockets, inactive ports and refresh errors", async ({
  page,
}) => {
  const path = "**/api/config/vpn/listeners";
  const managePath = "**/api/config/vpn/listeners/manage";
  await page.goto("/_bifrost/settings?tab=proxy");
  const card = page.getByTestId("protocol-listeners");
  await expect(card).toBeVisible();
  const mainRow = card.getByRole("row").filter({ hasText: /Main Proxy|主代理/ });
  await expect(mainRow).toBeVisible();
  await expect(card.getByTestId("listener-switch-main")).toBeDisabled();
  const row = card.getByRole("row").filter({ hasText: "TUIC" });
  await expect(row).toContainText("QUIC / UDP");
  if (process.env.BIFROST_UI_TEST_VPN === "1") {
    await expect(card.getByText("Listening", { exact: true })).toHaveCount(7);
    const settings = await (
      await page.request.get("/_bifrost/api/config/vpn")
    ).json();
    await expect(card.getByTestId("listener-port-tuic")).toHaveValue(
      String(settings.ports.tuic_port),
    );
    await expect(row).toContainText("127.0.0.1");
  }
  await page.emulateMedia({ colorScheme: "dark" });
  const refresh = () => card.getByRole("button", { name: /Refresh/ }).click();
  await page.route(path, (route) =>
    route.fulfill({ status: 503, json: { error: "unavailable" } }),
  );
  await refresh();
  await expect(card.getByText("Unknown", { exact: true })).toHaveCount(6);
  await page.unroute(path);
  await page.route(path, (route) =>
    route.fulfill({ json: [{ protocol: "tuic", address: "::", port: 18446 }] }),
  );
  await page.route(managePath, (route) =>
    route.fulfill({
      json: {
        manageable: true,
        bind: "0.0.0.0",
        main_port: 9900,
        main_port_editable: true,
        listeners: [
          { protocol: "https", port: 8443, enabled: false, listening: false, address: null, env_override: false },
          { protocol: "tuic", port: 18446, enabled: true, listening: true, address: "::", env_override: false },
          { protocol: "hysteria2", port: 8445, enabled: false, listening: false, address: null, env_override: false },
          { protocol: "wireguard", port: 51820, enabled: false, listening: false, address: null, env_override: false },
          { protocol: "trojan", port: 8444, enabled: false, listening: false, address: null, env_override: false },
          { protocol: "ss", port: 8388, enabled: false, listening: false, address: null, env_override: false },
        ],
      },
    }),
  );
  await refresh();
  await expect(card.getByTestId("listener-port-tuic")).toHaveValue("18446");
  await expect(card.getByText("Inactive", { exact: true })).toHaveCount(5);
  await expect(card.getByText("Listening", { exact: true })).toHaveCount(2);
});

test("unified protocol listeners toggle on/off, edit ports, guide empty devices, and display all observation protocols in light and dark themes", async ({
  page,
}) => {
  let managedState = {
    manageable: true,
    bind: "127.0.0.1",
    main_port: 9900,
    main_port_editable: true,
    listeners: [
      { protocol: "https", port: 8443, enabled: false, listening: false, address: null as string | null, env_override: false },
      { protocol: "tuic", port: 8446, enabled: false, listening: false, address: null as string | null, env_override: false },
      { protocol: "hysteria2", port: 8445, enabled: false, listening: false, address: null as string | null, env_override: false },
      { protocol: "wireguard", port: 51820, enabled: false, listening: false, address: null as string | null, env_override: false },
      { protocol: "trojan", port: 8444, enabled: false, listening: false, address: null as string | null, env_override: false },
      { protocol: "ss", port: 8388, enabled: false, listening: false, address: null as string | null, env_override: false },
    ],
  };
  await page.route("**/api/config/vpn/listeners", (route) => {
    const live = managedState.listeners
      .filter((item) => item.listening && item.address)
      .map((item) => ({
        protocol: item.protocol,
        address: item.address,
        port: item.port,
      }));
    return route.fulfill({ json: live });
  });
  await page.route("**/api/config/vpn/listeners/manage", async (route) => {
    if (route.request().method() === "PUT") {
      const body = route.request().postDataJSON() as {
        protocol: string;
        enabled?: boolean;
        port?: number;
      };
      if (body.port === 9900) {
        return route.fulfill({
          status: 409,
          json: { error: "Port conflicts with main proxy" },
        });
      }
      managedState = {
        ...managedState,
        listeners: managedState.listeners.map((item) => {
          if (item.protocol !== body.protocol) return item;
          const nextEnabled = body.enabled ?? item.enabled;
          return {
            ...item,
            enabled: nextEnabled,
            listening: nextEnabled,
            address: nextEnabled ? "127.0.0.1" : null,
            port: body.port ?? item.port,
          };
        }),
      };
    }
    return route.fulfill({ json: managedState });
  });

  await page.goto("/_bifrost/settings?tab=proxy");
  const card = page.getByTestId("protocol-listeners");
  await expect(card).toBeVisible();
  await expect(card.getByTestId("listener-switch-main")).toBeDisabled();
  await expect(card.getByTestId("listener-port-main")).toBeEnabled();

  await card.getByTestId("listener-switch-tuic").click();
  await expect(card.getByTestId("listener-switch-tuic")).toHaveAttribute(
    "aria-checked",
    "true",
  );
  await expect(
    card.getByRole("row").filter({ hasText: "TUIC" }).getByText("Listening"),
  ).toBeVisible();

  await card.getByTestId("listener-port-tuic").fill("9900");
  await card.getByTestId("listener-apply-tuic").click();
  await expect(card.getByText(/Port conflicts with main proxy/)).toBeVisible();

  await card.getByTestId("listener-port-tuic").fill("18446");
  await card.getByTestId("listener-apply-tuic").click();
  await expect(card.getByTestId("listener-port-tuic")).toHaveValue("18446");

  await page.emulateMedia({ colorScheme: "dark" });
  await card.getByTestId("listener-switch-tuic").click();
  await expect(card.getByTestId("listener-switch-tuic")).toHaveAttribute(
    "aria-checked",
    "false",
  );

  await page.route("**/api/policy/devices", (route) =>
    route.fulfill({ json: { revision: 0, listeners: [], rows: [] } }),
  );
  await page.goto("/_bifrost/settings?tab=policy");
  await page.getByRole("tab", { name: /Devices & Accounts/ }).click();
  await expect(
    page.getByText(/Enable a VPN listener to create accounts|启用 VPN 监听后即可新建账号/),
  ).toBeVisible();
  await expect(
    page.getByText(/Bifrost core is starting|Bifrost 核心正在启动/),
  ).toHaveCount(0);

  await page.goto("/_bifrost/settings?tab=metrics&view=breakdown");
  const breakdown = page.getByTestId("metrics-breakdown");
  await expect(breakdown).toBeVisible();
  for (const label of [
    "HTTP",
    "HTTPS",
    "Tunnel",
    "WS",
    "WSS",
    "H3",
    "SOCKS5",
    "HTTPS Proxy",
    "Shadowsocks",
    "Trojan",
    "Hysteria 2",
    "TUIC",
    "WireGuard",
  ]) {
    await expect(
      breakdown.getByRole("cell", { name: label, exact: true }),
    ).toBeVisible();
  }
  await page.emulateMedia({ colorScheme: "light" });
  await expect(
    breakdown.getByRole("cell", { name: "WireGuard", exact: true }),
  ).toBeVisible();
});

test("existing startup account keeps read-only controls and re-exports after publishing", async ({
  page,
}) => {
  test.skip(
    process.env.BIFROST_UI_TEST_SERVE_BUILT_FRONTEND !== "1",
    "Needs isolated VPN admin",
  );
  const target = await openBuiltFrontendVpnOrigin(page);
  try {
    const policy = `${target.origin}/_bifrost/api/policy`;
    const before = await (await page.request.get(policy)).json();
    const accounts = await (await page.request.get(policy + "/devices")).json();
    const user = accounts.rows.find(
      (r: { protocol: string; managed: boolean }) =>
        !r.managed && r.protocol === "tuic",
    ).id;
    const bindings = [
      ...before.document.bindings,
      { protocol: "tuic", user, target: "auto", device: "iphone" },
    ];
    const published = await page.request.post(policy, {
      data: {
        action: "publish",
        revision: before.revision,
        document: { ...before.document, bindings },
      },
    });
    expect(published.ok()).toBeTruthy();
    try {
      await page.setViewportSize({ width: 1380, height: 880 });
      await page.goto(`${target.origin}/_bifrost/policy`);
      await page.getByRole("tab", { name: /Devices & Accounts/ }).click();
      const row = page
        .getByTestId("accounts-credentials-panel")
        .locator("table")
        .first()
        .getByRole("row")
        .filter({ hasText: "iphone" });
      await expect(row.getByText("Startup · read only")).toBeVisible();
      await expect(row.getByRole("button", { name: "Edit" })).toHaveCount(0);
      await expect(row).toContainText("QUIC / UDP");
      await row.getByRole("button", { name: /QR & files$/ }).click();
      const dialog = page.getByRole("dialog");
      await dialog.getByLabel("Server address").fill("127.0.0.1");
      await dialog.getByRole("button", { name: "Generate profile" }).click();
      await expect(dialog.getByText(/^2 \/ \d+$/)).toBeVisible();
      for (const ext of ["json", "bpf"]) {
        const ready = page.waitForEvent("download");
        await dialog.getByRole("button", { name: "Download ." + ext }).click();
        const file = await ready;
        expect(await file.failure()).toBeNull();
        expect(file.suggestedFilename()).toContain("Bifrost-iphone-tuic-");
        await file.delete();
      }
      await page.keyboard.press("Escape");
    } finally {
      const restore = await page.request.post(policy, {
        data: {
          action: "publish",
          revision: (await published.json()).revision,
          document: before.document,
        },
      });
      expect(restore.ok()).toBeTruthy();
    }
    await page.reload();
    await page.getByRole("tab", { name: /Devices & Accounts/ }).click();
    await expect(
      page
        .getByTestId("accounts-credentials-panel")
        .locator("table")
        .first()
        .getByRole("row")
        .filter({ hasText: "TUIC" })
        .getByRole("button", { name: /QR & files$/ }),
    ).toBeDisabled();
  } finally {
    await target.close();
  }
});

test("named plan preview, publish and rollback operate on entire instance policy, include unrelated global/shared drafts, keep DNS non-serial and separate accounts from physical device identity", async ({
  page,
}) => {
  const policyEndpoint = "/_bifrost/api/policy";
  const baseline = await (await page.request.get(policyEndpoint)).json();
  const seededDoc = {
    nodes: [
      {
        id: "sg-base",
        endpoint: "trojan://sg-base.example.org:8443",
        credential: "SG_BASE",
      },
    ],
    sets: [
      {
        id: "shared-global-set",
        entries: ["shared.example.org", "198.51.100.0/24"],
        srs: null,
      },
    ],
    groups: [
      {
        id: "g-shared",
        mode: "fixed",
        options: ["sg-base"],
        default: "sg-base",
      },
    ],
    routes: [
      { set: "shared-global-set", group: "g-shared", transport: "standard" },
    ],
    bindings: [
      {
        protocol: "tuic",
        user: "anon-acct-no-device",
        target: "auto",
        device: "anon-acct-no-device",
      },
    ],
    plans: [
      {
        id: "plan-alpha",
        rules: [
          {
            pattern: "alpha.example.org",
            target: "sg-base",
            dns: "global",
          },
          {
            pattern: "198.51.100.10",
            target: "direct",
          },
        ],
      },
    ],
    assignments: [],
  };
  const seededRes = await page.request.post(policyEndpoint, {
    data: {
      action: "publish",
      revision: baseline.revision,
      document: seededDoc,
    },
  });
  expect(seededRes.ok()).toBeTruthy();
  const seededSnap = await seededRes.json();

  try {
    await page.setViewportSize({ width: 1400, height: 900 });
    await page.goto("/_bifrost/policy");
    await expect(page.locator(".policy-workspace-nav [role='tab']")).toHaveCount(
      2,
    );
    await expect(
      page.getByRole("tab", { name: /Devices & Accounts/ }),
    ).toBeVisible();

    await page.getByRole("button", { name: "Rules & exits" }).click();
    await page.getByRole("tab", { name: /Nodes/ }).click();
    await page.getByRole("button", { name: /Add$/ }).click();
    const modal = page.locator('.ant-modal[role="dialog"]');
    await modal.locator("#id").fill("unrelated-global-node");
    await modal
      .locator("#endpoint")
      .fill("trojan://unrelated.example.org:8443");
    await modal.locator("#credential").fill("UNRELATED");
    await modal.locator(".ant-btn-primary").click();
    await expect(modal).toHaveCount(0);
    await page.getByRole("tab", { name: /Rule sets/ }).click();
    await page
      .getByRole("row")
      .filter({ hasText: "shared-global-set" })
      .getByRole("button", { name: "Edit" })
      .click();
    await modal
      .locator("#entries")
      .fill("shared.example.org\n198.51.100.0/24\nunrelated-shared.example.org");
    await modal.locator(".ant-btn-primary").click();
    await expect(modal).toHaveCount(0);
    await closeActiveDrawer(page);

    await page.getByTestId("policy-row-plan:plan-alpha").click();
    await expect(page.getByTestId("policy-detail-view")).toBeVisible();
    await expect(page.getByTestId("dag-semantic-legend")).toContainText(
      "Derived flow",
    );
    await expect(page.getByTestId("dag-semantic-legend")).toContainText(
      "Optional DNS (non-serial)",
    );
    await expect(page.getByTestId("policy-dag-dns-branch")).toHaveAttribute(
      "data-dns-serial",
      "false",
    );
    await expect(
      page.locator('.policy-dag-svg path[data-edge-from^="dns:"]'),
    ).toHaveCount(0);
    const spineBox = await page
      .getByTestId("policy-dag-main-spine")
      .boundingBox();
    const dnsBox = await page
      .getByTestId("policy-dag-dns-branch")
      .boundingBox();
    expect(dnsBox!.y).toBeGreaterThanOrEqual(
      spineBox!.y + spineBox!.height - 2,
    );

    await page.getByTestId("dag-add-rule-btn").click();
    await modal.locator("#pattern").fill("plan-only-change.example.org");
    await modal.locator("#target").click();
    await page
      .locator(".ant-select-item-option-content:visible")
      .getByText("Device reject", { exact: true })
      .click();
    await modal.locator(".ant-modal-footer .ant-btn-primary").click();
    await closeActiveDrawer(page);

    await page.getByRole("button", { name: "Global diff & rollback" }).click();
    const changesPanel = page.getByTestId("policy-changes-workspace");
    await expect(
      changesPanel.getByTestId("policy-global-scope-notice"),
    ).toContainText("Instance-wide single versioned policy");
    await expect(
      changesPanel.getByTestId("policy-global-scope-notice"),
    ).toContainText("Shared Plan: plan-alpha");
    const semanticDiff = changesPanel.getByTestId("policy-semantic-diff");
    await expect(semanticDiff).toContainText("plan-alpha");
    await expect(semanticDiff).toContainText("unrelated-global-node");
    await expect(semanticDiff).toContainText("shared-global-set");
    await closeActiveDrawer(page);

    const nextRev = seededSnap.revision + 1;
    const rolledBackRev = nextRev + 1;
    await page
      .getByRole("button", { name: "Publish Global Policy", exact: true })
      .click();
    const publishDialog = page.getByRole("dialog");
    await expect(
      publishDialog.getByTestId("policy-global-scope-notice"),
    ).toContainText("Shared Plan: plan-alpha");
    await expect(publishDialog).toContainText("unrelated-global-node");
    await expect(publishDialog).toContainText("shared-global-set");
    await expect(publishDialog).toContainText("plan-alpha");
    await publishDialog
      .getByRole("button", { name: `Confirm Publish Global v${nextRev}` })
      .click();
    await expect(page.getByTestId("policy-revision-tag")).toContainText(
      `v${nextRev} · Published`,
    );

    const publishedSnap = await (
      await page.request.get(policyEndpoint)
    ).json();
    expect(publishedSnap.revision).toBe(nextRev);
    expect(
      publishedSnap.document.nodes.map((node: { id: string }) => node.id),
    ).toContain("unrelated-global-node");
    expect(
      publishedSnap.document.sets.find(
        (item: { id: string }) => item.id === "shared-global-set",
      )?.entries,
    ).toContain("unrelated-shared.example.org");
    expect(
      publishedSnap.document.plans
        .find((plan: { id: string }) => plan.id === "plan-alpha")
        ?.rules.map((rule: { pattern: string }) => rule.pattern),
    ).toContain("plan-only-change.example.org");

    await page.getByRole("button", { name: "Global diff & rollback" }).click();
    await expect(
      page.getByTestId(`policy-rollback-restore-v${seededSnap.revision}`),
    ).toContainText("Rollback Global");
    await page
      .getByTestId(`policy-rollback-restore-v${seededSnap.revision}`)
      .click();
    await page
      .getByRole("button", {
        name: `Confirm Global Rollback v${seededSnap.revision} → v${rolledBackRev}`,
      })
      .click();
    await expect(page.getByTestId("policy-revision-tag")).toContainText(
      `v${rolledBackRev} · Published`,
    );
    await closeActiveDrawer(page);

    const afterRollbackSnap = await (
      await page.request.get(policyEndpoint)
    ).json();
    expect(afterRollbackSnap.revision).toBe(rolledBackRev);
    expect(afterRollbackSnap.document).toEqual(seededSnap.document);

    await page.getByTestId("dag-open-evidence-btn").click();
    await expect(page.getByTestId("accounts-evidence-panel")).toBeVisible();
    await expect(
      page
        .getByTestId("accounts-evidence-panel")
        .locator("table")
        .first()
        .getByRole("row")
        .filter({ hasText: "anon-acct-no-device" }),
    ).toContainText("No verified physical terminal evidence");
  } finally {
    const current = await (await page.request.get(policyEndpoint)).json();
    const reset = await page.request.post(policyEndpoint, {
      data: {
        action: "publish",
        revision: current.revision,
        document: baseline.document,
      },
    });
    expect(reset.ok()).toBeTruthy();
  }
});

test("device QR modal auto-generates with detected LAN IP and switches candidates in light and dark themes", async ({
  page,
}) => {
  const exportedHosts: string[] = [];
  await page.route("**/api/policy/devices", async (route) => {
    if (route.request().method() === "POST") {
      const body = route.request().postDataJSON() as {
        action: string;
        host?: string;
      };
      if (body.action === "export") {
        exportedHosts.push(body.host ?? "");
        if (body.host === "bifrost.local") {
          return route.fulfill({
            status: 400,
            json: {
              error:
                "Server address cannot use .local, .invalid, or localhost; enter a reachable LAN/public IP or DNS hostname",
            },
          });
        }
        return route.fulfill({
          json: {
            config: { outbounds: [{ tag: "gateway", server: body.host }] },
            bpf: "AwH/",
            frames: ["frame-1", "frame-2"],
          },
        });
      }
    }
    return route.fulfill({
      json: {
        revision: 1,
        local_ips: ["192.168.8.48", "192.168.8.68"],
        listeners: [
          {
            protocol: "tuic",
            host: "192.168.8.48",
            port: 8446,
            supported: true,
          },
        ],
        rows: [
          {
            id: "device-iphone-1",
            protocol: "tuic",
            name: "iPhone",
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
        ],
      },
    });
  });

  await page.goto("/_bifrost/settings?tab=policy");
  const row = page.getByRole("row").filter({ hasText: "iPhone" });
  await row.getByRole("button", { name: /QR & files|扫码 \/ 下载/ }).click();

  const dialog = page.getByRole("dialog");
  await expect(dialog.getByLabel(/Server address|服务器地址/)).toHaveValue(
    "192.168.8.48",
  );
  await expect(dialog.getByText(/^1 \/ 2$|^2 \/ 2$/)).toBeVisible();
  await expect(
    dialog.getByTestId("device-export-host-option-192.168.8.68"),
  ).toBeVisible();

  await page.emulateMedia({ colorScheme: "dark" });
  await dialog.getByTestId("device-export-host-option-192.168.8.68").click();
  await expect(dialog.getByLabel(/Server address|服务器地址/)).toHaveValue(
    "192.168.8.68",
  );
  await expect(dialog.getByText(/^1 \/ 2$|^2 \/ 2$/)).toBeVisible();

  await dialog.getByLabel(/Server address|服务器地址/).fill("bifrost.local");
  await dialog
    .getByRole("button", { name: /Generate profile|生成配置/ })
    .click();
  await expect(
    dialog.getByText(/Server address cannot use \.local/),
  ).toBeVisible();
  expect(exportedHosts).toEqual([
    "192.168.8.48",
    "192.168.8.68",
    "bifrost.local",
  ]);
});
