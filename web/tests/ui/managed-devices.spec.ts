import fs from "node:fs/promises";
import { test, expect } from "@playwright/test";
import { openBuiltFrontendVpnOrigin } from "./helpers/policy-vpn-origin";

test("create one paired device, download and edit its private services", async ({
  page,
}) => {
  test.skip(
    process.env.BIFROST_UI_TEST_SERVE_BUILT_FRONTEND !== "1",
    "Requires isolated built VPN backend",
  );
  const target = await openBuiltFrontendVpnOrigin(page, true);
  try {
    await page.goto(`${target.origin}/_bifrost/policy`);
    await page.getByRole("tab", { name: /Devices & Accounts/ }).click();
    await page.getByRole("button", { name: /New account$/ }).click();
    const dialog = page.getByRole("dialog");
    await dialog.locator("#name").fill("Studio desk");
    await dialog.getByTestId("device-private").click();
    await dialog.locator("#ip").fill("10.77.0.19");
    await dialog.locator("#via_proxy").click();
    await dialog.locator("#tcp").fill("7455, 8080");
    await dialog.locator(".ant-modal-footer .ant-btn-primary").click();
    const ready = page.waitForEvent("download");
    await dialog.getByRole("button", { name: /Download .bpf/ }).click();
    const file = await ready;
    expect((await fs.readFile(await file.path())).subarray(0, 2)).toEqual(
      Buffer.from([3, 1]),
    );
    await file.delete();
    await page.keyboard.press("Escape");
    await expect(dialog).toHaveCount(0);
    const row = page.getByRole("row").filter({ hasText: "Studio desk" });
    await expect(row).toHaveCount(1);
    await expect(row).toContainText("10.77.0.19");
    await expect(row).toContainText("via proxy");
    await page.emulateMedia({ colorScheme: "dark" });
    await row.getByRole("button", { name: "Edit" }).click();
    await expect(dialog.locator("#ip")).toBeDisabled();
    await expect(dialog.locator("#tcp")).toHaveValue("7455, 8080");
    await dialog.locator("#tcp").fill("0");
    await dialog.locator(".ant-modal-footer .ant-btn-primary").click();
    await expect(dialog).toContainText("Enter unique ports");
    await dialog.locator("#tcp").fill("443");
    await dialog.locator(".ant-modal-footer .ant-btn-primary").click();
    await expect(dialog).toHaveCount(0);
    const snapshot = await (
      await page.request.get(`${target.origin}/_bifrost/api/policy/devices`)
    ).json();
    expect(
      snapshot.rows.find((r: { pair?: object }) => r.pair).pair.network.tcp,
    ).toEqual([443]);
    await page.getByRole("button", { name: "Service discovery" }).click();
    const directory = page
      .getByRole("dialog")
      .filter({ hasText: "Service discovery" });
    const device = directory
      .getByRole("row")
      .filter({ hasText: "Studio desk" });
    await expect(device).toContainText("Offline");
    await device.getByRole("button", { name: "Configure" }).click();
    const editor = page
      .getByRole("dialog")
      .filter({ hasText: "Automatic services" });
    const entries = editor.getByLabel("Service entries");
    await entries.fill("https:tcp:443 https:tcp:444");
    await expect(editor.locator(".ant-btn-primary")).toBeDisabled();
    await entries.fill("https:tcp:443");
    await editor.locator(".ant-btn-primary").click();
    await expect(device).toContainText("https · TCP 443");
    await expect(device).toContainText("Pending");
    await expect(device).toContainText("No grants");
    await device.getByRole("button", { name: "Configure" }).click();
    await entries.fill("");
    await editor.locator(".ant-btn-primary").click();
    await expect(editor).toHaveCount(0);
    await expect(device).not.toContainText("TCP 443");
    await page.keyboard.press("Escape");
    await row.getByRole("button", { name: "Edit" }).click();
    await dialog.locator("#system_interface").click();
    await expect(dialog).toContainText("host firewall");
    await dialog.locator(".ant-modal-footer .ant-btn-primary").click();
    await expect(dialog).toContainText("Clear loopback ports first");
    await dialog.locator("#tcp").fill("");
    await dialog.locator(".ant-modal-footer .ant-btn-primary").click();
    await expect(dialog).toHaveCount(0);
    await expect(row).toContainText("OS interface");
  } finally {
    await target.close();
  }
});
