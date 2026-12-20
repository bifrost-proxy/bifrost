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
  await row.getByRole("button", { name: "Disable" }).click();
  await confirm();
  await expect(row.getByRole("button", { name: /QR & files$/ })).toBeDisabled();
  await row.getByRole("button", { name: "Delete" }).click();
  await confirm();
  await expect(row).toHaveCount(0);
});
