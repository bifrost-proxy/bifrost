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
  } finally {
    await target.close();
  }
});
