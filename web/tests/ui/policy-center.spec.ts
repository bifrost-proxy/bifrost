import { test, expect } from "@playwright/test";
test("edit a node, validate, publish and restore", async ({ page }) => {
  page.setDefaultTimeout(15000);
  await page.goto("/_bifrost/policy");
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
  await page.locator(".ant-popconfirm .ant-btn-primary").click();
  await expect(page.getByText(/v\d+ · Published/)).toBeVisible();
  await page.reload();
  await page.getByRole("tab", { name: /Nodes/ }).click();
  await expect(page.getByText("sg-e2e", { exact: true })).toBeVisible();
  await page.emulateMedia({ colorScheme: "dark" });
  await page.getByRole("tab", { name: "History" }).click();
  await page.getByRole("button", { name: "Restore" }).first().click();
  await page.locator(".ant-popconfirm .ant-btn-primary").click();
  await page.getByRole("tab", { name: /Nodes/ }).click();
  await expect(page.getByText("sg-e2e", { exact: true })).toHaveCount(0);
});

test("select a UDP listener for device bindings", async ({ page }) => {
  await page.emulateMedia({ colorScheme: "dark" });
  await page.goto("/_bifrost/policy");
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
    process.env.BIFROST_UI_TEST_VPN !== "1" ||
      process.env.BIFROST_UI_TEST_SERVE_BUILT_FRONTEND !== "1",
    "Requires the loopback admin origin with real VPN listeners",
  );
  await page.goto("/_bifrost/policy");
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
  await expect(row.getByRole("button", { name: /QR & files$/ })).toBeDisabled();
  await row.getByRole("button", { name: "Enable" }).click();
  await confirm();
  await row.getByRole("button", { name: /Reset|Rotate/ }).click();
  await confirm();
  await page.emulateMedia({ colorScheme: "dark" });
  await page.reload();
  await expect(row).toContainText("Guest tablet 2");
  await row.getByRole("button", { name: "Delete" }).click();
  await confirm();
  await expect(row).toHaveCount(0);
});

test("settings redirects, vertical menu and account policy drafts", async ({
  page,
}) => {
  await page.goto("/_bifrost/policy");
  await expect(page).toHaveURL(/settings\?tab=policy/);
  const tab = (name: string) => page.getByRole("tab", { name, exact: true });
  await expect(page.getByRole("tab", { name: /Policies$/ })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  const plans = tab("Shared plans");
  await plans.click();
  const box = await plans.boundingBox();
  const status = await tab("Rule delivery").boundingBox();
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
  await tab("Account policies").click();
  await expect(tab("Account policies")).toHaveAttribute(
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
  await page.locator(".ant-popconfirm .ant-btn-primary").click();
  await expect(page.getByText(/v\d+ · Published/)).toBeVisible();
  await page.reload();
  await tab("Account policies").click();
  await expect(
    page.getByRole("cell", { name: /^family-test\b/ }),
  ).toBeVisible();
  await page.emulateMedia({ colorScheme: "dark" });
  await tab("Rule delivery").click();
  await expect(page.getByText(/Fetches since restart/)).toBeVisible();
  await tab("History").click();
  await page.getByRole("button", { name: "Restore" }).first().click();
  await page.locator(".ant-popconfirm .ant-btn-primary").click();
  await tab("Shared plans").click();
  await expect(page.getByRole("cell", { name: /^family-test\b/ })).toHaveCount(
    0,
  );
  await page.setViewportSize({ width: 390, height: 800 });
  await expect(page.getByRole("combobox", { name: "Policies" })).toBeVisible();
});

test("protocol status separates live sockets, inactive ports and refresh errors", async ({
  page,
}) => {
  const path = "**/api/config/vpn/listeners";
  await page.goto("/_bifrost/settings?tab=proxy");
  const card = page.getByTestId("protocol-listeners");
  await expect(card).toBeVisible();
  const row = card.getByRole("row").filter({ hasText: "TUIC" });
  await expect(row).toContainText("QUIC / UDP");
  if (process.env.BIFROST_UI_TEST_VPN === "1") {
    await expect(card.getByText("Listening", { exact: true })).toHaveCount(6);
    const settings = await (
      await page.request.get("/_bifrost/api/config/vpn")
    ).json();
    await expect(row).toContainText(String(settings.ports.tuic_port));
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
  await refresh();
  await expect(row).toContainText("18446");
  await expect(card.getByText("Inactive", { exact: true })).toHaveCount(5);
  await expect(card.getByText("Listening", { exact: true })).toHaveCount(1);
});

test("existing startup account keeps read-only controls and re-exports after publishing", async ({
  page,
}) => {
  test.skip(
    process.env.BIFROST_UI_TEST_VPN !== "1" ||
      process.env.BIFROST_UI_TEST_SERVE_BUILT_FRONTEND !== "1",
    "Needs isolated VPN admin",
  );
  const policy = "/_bifrost/api/policy";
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
    await page.goto("/_bifrost/policy");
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
  await expect(
    page
      .getByRole("row")
      .filter({ hasText: "TUIC" })
      .getByRole("button", { name: /QR & files$/ }),
  ).toBeDisabled();
});
