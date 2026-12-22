import { spawn } from "node:child_process";
import { createWriteStream } from "node:fs";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { test, expect, type Page } from "@playwright/test";
import { findFreePort } from "./helpers/test-env";

async function openBuiltFrontendVpnOrigin(page: Page): Promise<{
  origin: string;
  close: () => Promise<void>;
}> {
  if (process.env.BIFROST_UI_TEST_VPN === "1") {
    return { origin: "", close: async () => {} };
  }

  const currentFile = fileURLToPath(import.meta.url);
  const repoRoot = path.resolve(path.dirname(currentFile), "../../..");
  const binName = process.platform === "win32" ? "bifrost.exe" : "bifrost";
  const binPath = process.env.BIFROST_UI_TEST_PREBUILT_BINARY
    ? path.resolve(repoRoot, process.env.BIFROST_UI_TEST_PREBUILT_BINARY)
    : path.join(
        process.env.BIFROST_UI_TEST_TARGET_DIR ||
          path.join(repoRoot, ".bifrost-ui-target"),
        "debug",
        binName,
      );

  const used = new Set<number>([
    9900,
    Number(process.env.BIFROST_UI_TEST_PORT || 0),
    Number(process.env.WEB_PORT || 0),
  ]);
  const nextPort = async () => {
    let port = await findFreePort();
    while (used.has(port)) {
      port = await findFreePort();
    }
    used.add(port);
    return port;
  };

  const adminPort = await nextPort();
  const listenerArgs = ["--vpn", "--vpn-bind", "127.0.0.1"];
  for (const option of [
    "--https",
    "--ss-port",
    "--trojan-port",
    "--hysteria2-port",
    "--tuic-port",
    "--wireguard-port",
  ]) {
    listenerArgs.push(option, String(await nextPort()));
  }

  const runtimeDir = await fs.mkdtemp(
    path.join(os.tmpdir(), "bifrost-ui-policy-vpn-"),
  );
  const dataDir = path.join(runtimeDir, "data");
  const logPath = path.join(runtimeDir, "backend.log");
  await fs.mkdir(dataDir, { recursive: true });
  const logStream = createWriteStream(logPath, { flags: "a" });

  const child = spawn(
    binPath,
    [
      "start",
      "--host",
      "127.0.0.1",
      "-p",
      String(adminPort),
      "--unsafe-ssl",
      "--no-system-proxy",
      "--skip-cert-check",
      "--access-mode",
      "allow_all",
      ...listenerArgs,
    ],
    {
      cwd: repoRoot,
      env: {
        ...process.env,
        BIFROST_DATA_DIR: dataDir,
        BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT: "1",
        BIFROST_DISABLE_TRAY: "1",
      },
      stdio: ["ignore", "pipe", "pipe"],
    },
  );
  child.stdout?.pipe(logStream);
  child.stderr?.pipe(logStream);

  const close = async () => {
    if (child.exitCode === null) {
      await new Promise<void>((resolve) => {
        const timer = setTimeout(() => {
          if (child.exitCode === null) child.kill("SIGKILL");
        }, 5000);
        child.once("close", () => {
          clearTimeout(timer);
          resolve();
        });
        child.kill("SIGTERM");
      });
    }
    child.stdout?.unpipe(logStream);
    child.stderr?.unpipe(logStream);
    await new Promise<void>((resolve) => logStream.end(resolve));
    await fs.rm(runtimeDir, { recursive: true, force: true });
  };

  const origin = `http://127.0.0.1:${adminPort}`;
  let ready = false;
  for (let attempt = 0; attempt < 120; attempt += 1) {
    if (child.exitCode !== null) break;
    try {
      const statusRes = await fetch(`${origin}/_bifrost/api/proxy/address`);
      const devicesRes = await fetch(`${origin}/_bifrost/api/policy/devices`);
      if (statusRes.ok && devicesRes.ok) {
        ready = true;
        break;
      }
    } catch {
      void 0;
    }
    await new Promise((resolve) => setTimeout(resolve, 250));
  }

  if (!ready) {
    const logTail = await fs
      .readFile(logPath, "utf-8")
      .then((text) => text.slice(-2000))
      .catch(() => "");
    await close();
    throw new Error(
      `Isolated VPN backend failed to start for policy-center UI test on ${origin}\n${logTail}`,
    );
  }

  await page.addInitScript((targetOrigin) => {
    if (
      window.location.origin === targetOrigin &&
      localStorage.getItem("bifrost-locale") === null
    ) {
      localStorage.setItem(
        "bifrost-locale",
        JSON.stringify({ state: { locale: "en" }, version: 0 }),
      );
    }
  }, origin);

  return { origin, close };
}

test("edit a node, validate, publish and restore", async ({ page }) => {
  page.setDefaultTimeout(15000);
  const beforeSnap = await (
    await page.request.get("/_bifrost/api/policy")
  ).json();
  await page.goto("/_bifrost/policy");
  await page.getByRole("tab", { name: /Config & Accounts/ }).click();
  await page.getByRole("tab", { name: /Nodes/ }).click();
  const add = page.getByRole("button", { name: /Add$/ });
  await expect(add).toBeVisible();
  await add.click();
  const dialog = page.getByRole("dialog");
  await dialog.locator("#id").fill("sg-e2e");
  await dialog.locator("#endpoint").fill("trojan://sg.example.org:8443");
  await dialog.locator("#credential").fill("SG");
  await dialog.locator(".ant-btn-primary").click();
  await expect(page.getByText("sg-e2e", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Validate" }).click();
  await expect(page.getByText("Valid policy")).toBeVisible();
  await page.getByRole("button", { name: "Publish", exact: true }).click();
  await page
    .getByRole("dialog")
    .getByRole("button", { name: /Confirm Publish/ })
    .click();
  const publishedRev = beforeSnap.revision + 1;
  const restoredRev = publishedRev + 1;
  await expect(page.getByTestId("policy-revision-tag")).toContainText(
    `v${publishedRev} · Published`,
  );
  await page.reload();
  await page.getByRole("tab", { name: /Config & Accounts/ }).click();
  await page.getByRole("tab", { name: /Nodes/ }).click();
  await expect(page.getByText("sg-e2e", { exact: true })).toBeVisible();
  await page.emulateMedia({ colorScheme: "dark" });
  await page.getByRole("tab", { name: /Changes & Rollback/ }).click();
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
      name: `Confirm Restore v${beforeSnap.revision} → v${restoredRev}`,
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
  await page.getByRole("tab", { name: /Config & Accounts/ }).click();
  await page.getByRole("tab", { name: /Nodes/ }).click();
  await expect(page.getByText("sg-e2e", { exact: true })).toHaveCount(0);
});

test("select a UDP listener for device bindings", async ({ page }) => {
  await page.emulateMedia({ colorScheme: "dark" });
  await page.goto("/_bifrost/policy");
  await page.getByRole("tab", { name: /Config & Accounts/ }).click();
  await page.getByRole("tab", { name: /Bindings/ }).click();
  await page.getByRole("button", { name: /Add$/ }).click();
  const dialog = page.getByRole("dialog");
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
    await page.getByRole("tab", { name: /Config & Accounts/ }).click();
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
    const row = page.getByRole("row").filter({ hasText: "Guest tablet" });
    await expect(row).toBeVisible();
    await page.reload();
    await page.getByRole("tab", { name: /Config & Accounts/ }).click();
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
    await page.getByRole("tab", { name: /Config & Accounts/ }).click();
    await expect(row).toContainText("Guest tablet 2");
    await row.getByRole("button", { name: "Delete" }).click();
    await confirm();
    await expect(row).toHaveCount(0);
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
  await tab(/Config & Accounts/).click();
  const plans = tab(/Shared plans/);
  await plans.click();
  const box = await plans.boundingBox();
  const status = await tab(/Rule delivery/).boundingBox();
  expect(status!.y).toBeGreaterThan(box!.y);
  await page.getByRole("button", { name: /Add$/ }).click();
  const dialog = page.getByRole("dialog");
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
  await page.getByRole("button", { name: "Validate" }).click();
  await expect(page.getByText("Valid policy")).toBeVisible();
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
  await page.getByRole("button", { name: "Publish", exact: true }).click();
  await page
    .getByRole("dialog")
    .getByRole("button", { name: /Confirm Publish/ })
    .click();
  const publishedRev = beforeSnap.revision + 1;
  const restoredRev = publishedRev + 1;
  await expect(page.getByTestId("policy-revision-tag")).toContainText(
    `v${publishedRev} · Published`,
  );
  await page.reload();
  await tab(/Config & Accounts/).click();
  await tab(/Account policies/).click();
  await expect(
    page.getByRole("cell", { name: /^family-test\b/ }),
  ).toBeVisible();
  await page.emulateMedia({ colorScheme: "dark" });
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  await tab(/Rule delivery/).click();
  await expect(tab(/Rule delivery/)).toHaveAttribute("aria-selected", "true");
  await expect(page.getByText(/Fetches since restart/)).toBeVisible();
  await tab(/Changes & Rollback/).click();
  await expect(page.getByTestId("policy-changes-workspace")).toContainText(
    `Current v${publishedRev} → Target v${beforeSnap.revision} (published as v${restoredRev})`,
  );
  await page
    .getByTestId(`policy-rollback-restore-v${beforeSnap.revision}`)
    .click();
  await page
    .getByRole("button", {
      name: `Confirm Restore v${beforeSnap.revision} → v${restoredRev}`,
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
  await tab(/Config & Accounts/).click();
  await tab(/Shared plans/).click();
  await expect(page.getByRole("cell", { name: /^family-test\b/ })).toHaveCount(
    0,
  );
  await page.setViewportSize({ width: 390, height: 800 });
  await expect(page.getByRole("combobox", { name: "Policies" })).toBeVisible();
  await expect(
    page.getByRole("combobox", { name: "Configuration sections" }),
  ).toBeVisible();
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
    const sharedRoles = [
      "shared:gateway",
      "shared:local",
      "shared:tcp",
      "shared:fakeip",
      "shared:ipv4",
    ];
    const allRoles = [
      ...sharedRoles,
      "policy:local",
      "policy:gateway",
      "policy:reject",
      "policy:cn",
      "policy:global",
      "policy:system",
      "policy:fakeip",
      "policy:ipv4",
      "policy:tcp",
      "policy:allow-quic",
    ];
    const roleEntries = (roles: string[], revision: number) =>
      Object.fromEntries(
        roles.map((role) => [role, { revision, time: 1735000000 }]),
      );

    await page.route("**/api/policy/devices", (route) =>
      route.fulfill({
        json: {
          revision: 1,
          listeners: [
            { protocol: "tuic", host: "127.0.0.1", port: 8446, supported: true },
          ],
          rows: [
            {
              id: "full-auto",
              protocol: "tuic",
              name: "Full Auto",
              target: "auto",
              managed: true,
              export_blocked: null,
              enabled: true,
              available: true,
              online: true,
              last: 1735000000,
              ip: "127.0.0.1",
              up: 0,
              down: 0,
            },
            {
              id: "partial-auto",
              protocol: "tuic",
              name: "Partial Auto",
              target: "auto",
              managed: true,
              export_blocked: null,
              enabled: true,
              available: true,
              online: true,
              last: 1735000000,
              ip: "127.0.0.1",
              up: 0,
              down: 0,
            },
            {
              id: "older-auto",
              protocol: "tuic",
              name: "Older Auto",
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
      }),
    );
    await page.route("**/api/policy/stats", (route) =>
      route.fulfill({
        json: {
          revision: snapC.revision,
          accounts: {},
          fetches: {
            "tuic/full-auto": roleEntries(allRoles, snapC.revision),
            "tuic/partial-auto": roleEntries(sharedRoles, snapC.revision),
            "tuic/older-auto": roleEntries(allRoles, snapB.revision),
          },
        },
      }),
    );

    await page.goto("/_bifrost/policy");
    await page.getByRole("tab", { name: /Changes & Rollback/ }).click();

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
        name: `Confirm Restore v${snapB.revision} → v${nextRev}`,
      }),
    ).toBeVisible();
    await page
      .getByTestId(`policy-rollback-preview-v${snapA.revision}`)
      .click();
    await expect(
      page.getByRole("button", {
        name: `Confirm Restore v${snapB.revision} → v${nextRev}`,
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
        name: `Confirm Restore v${snapA.revision} → v${nextRev}`,
      }),
    ).toBeVisible();
    await page.getByRole("button", { name: "Refresh" }).click();
    await expect(
      page.getByRole("button", {
        name: `Confirm Restore v${snapA.revision} → v${nextRev}`,
      }),
    ).toHaveCount(0);

    await page.getByRole("tab", { name: /Config & Accounts/ }).click();
    await page.getByRole("tab", { name: /Nodes/ }).click();
    await page.getByRole("button", { name: /Add$/ }).click();
    const dialog = page.getByRole("dialog");
    await dialog.locator("#id").fill("dirty-unsaved");
    await dialog.locator("#endpoint").fill("trojan://dirty.example.org:8443");
    await dialog.locator("#credential").fill("DIRTY");
    await dialog.locator(".ant-btn-primary").click();
    await page.getByRole("tab", { name: /Changes & Rollback/ }).click();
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
    await page.getByRole("button", { name: "Discard" }).click();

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
        name: `Confirm Restore v${snapA.revision} → v${nextRev}`,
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
      await page.getByRole("tab", { name: /Config & Accounts/ }).click();
      const row = page.getByRole("row").filter({ hasText: "iphone" });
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
    await page.getByRole("tab", { name: /Config & Accounts/ }).click();
    await expect(
      page
        .getByRole("row")
        .filter({ hasText: "TUIC" })
        .getByRole("button", { name: /QR & files$/ }),
    ).toBeDisabled();
  } finally {
    await target.close();
  }
});
