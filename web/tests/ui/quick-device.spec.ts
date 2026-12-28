import fs from "node:fs/promises";
import { gunzipSync } from "node:zlib";
import { test, expect } from "@playwright/test";
import { openBuiltFrontendVpnOrigin } from "./helpers/policy-vpn-origin";

test("create and download a private device without manual pairing", async ({
  page,
}) => {
  test.skip(
    process.env.BIFROST_UI_TEST_SERVE_BUILT_FRONTEND !== "1",
    "Requires isolated built VPN backend",
  );
  const target = await openBuiltFrontendVpnOrigin(page, true);
  try {
    await page.goto(target.origin + "/_bifrost/policy");
    await page.getByRole("tab", { name: /Devices & Accounts/ }).click();
    const dialog = page.getByRole("dialog");
    const submit = dialog.getByRole("button", {
      name: "Create and download .bpf",
    });
    const button = page.getByRole("button", {
      name: /New device$/,
    });
    await button.click();
    await dialog.getByLabel("Device name").fill("Travel tablet");
    await dialog.getByLabel("Gateway address").fill("vpn.example.org:443");
    await submit.click();
    await expect(dialog).toContainText("Enter an IP or hostname only");
    await dialog.getByLabel("Gateway address").fill("127.0.0.1");
    const ready = page.waitForEvent("download");
    await submit.click();
    const file = await ready;
    expect(file.suggestedFilename()).toMatch(
      /^Bifrost-Travel_tablet-hysteria2-.*\.bpf$/,
    );
    const raw = await fs.readFile(await file.path());
    await file.delete();
    expect(raw.subarray(0, 2)).toEqual(Buffer.from([3, 1]));
    const data = gunzipSync(raw.subarray(2));
    const config = JSON.parse(data.subarray(data.indexOf(123)).toString());
    expect(config.endpoints[0].detour).toBe("gateway");
    expect(config.endpoints[0].peers[0].address).toBe("127.0.0.1");
    expect(
      config.outbounds.find((o: { tag: string }) => o.tag === "gateway").server,
    ).toBe("127.0.0.1");
    expect(config.route.rules[0].action).toBe("reject");
    await expect(
      page.getByRole("row").filter({ hasText: "Travel tablet" }),
    ).toHaveCount(1);
    await page.emulateMedia({ colorScheme: "dark" });
    let attempts = 0;
    await page.route("**/api/policy/devices", async (route) => {
      if (
        route.request().method() === "POST" &&
        route.request().postDataJSON().action === "export" &&
        ++attempts === 1
      )
        return route.fulfill({
          status: 503,
          json: { error: "temporary failure" },
        });
      await route.continue();
    });
    await button.click();
    await dialog.getByLabel("Device name").fill("Backup tablet");
    await dialog.getByLabel("Gateway address").fill("vpn.example.org");
    await submit.click();
    await expect(dialog.getByLabel("Server address")).toHaveValue(
      "vpn.example.org",
    );
    await dialog.getByRole("button", { name: "Generate profile" }).click();
    await expect(
      dialog.getByRole("button", { name: "Download .bpf" }),
    ).toBeVisible();
    expect(attempts).toBe(2);
    await expect(
      page.getByRole("row").filter({ hasText: "Backup tablet" }),
    ).toHaveCount(1);
  } finally {
    await target.close();
  }
});
