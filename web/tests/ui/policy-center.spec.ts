import { test, expect } from "@playwright/test";
test("edit a node, validate, publish and restore", async ({ page }) => {
  page.setDefaultTimeout(15000);
  await page.goto("/_bifrost/policy");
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
  await page.getByRole("tab", { name: /Devices/ }).click();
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
