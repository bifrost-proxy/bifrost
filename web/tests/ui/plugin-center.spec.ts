import { expect, test } from "@playwright/test";
import { readFileSync } from "node:fs";

const example = (file: string) =>
  readFileSync(
    new URL("../../../examples/plugins/studio/" + file, import.meta.url),
    "utf8",
  );
const manifest = JSON.parse(example("manifest.json"));

test("both plugin views share revisions and revoke the sandbox", async ({
  page,
}) => {
  let active = true;
  const rows: { name: string; color: string }[] = [];
  await page.routeWebSocket("**/_bifrost/api/push**", () => {});
  await page.route("**/_bifrost/api/security/csrf", (route) =>
    route.fulfill({ json: { csrf_token: "fixture" } }),
  );
  await page.route("**/_bifrost/api/plugins", async (route) => {
    const req = route.request();
    expect(req.headers()["x-bifrost-plugin"]).toBe("a".repeat(64));
    const payload = req.postDataJSON();
    if (payload.op === "list") {
      return route.fulfill({
        json: {
          role: "member",
          instances: active
            ? [
                {
                  id: "lab",
                  space: "one",
                  plugin: "studio",
                  generation: "g1",
                  title: manifest.title,
                  enabled: true,
                  revision: rows.length,
                },
              ]
            : [],
        },
      });
    }
    expect(payload.instance).toBe("lab");
    if (payload.op === "describe")
      return route.fulfill({
        json: { ...manifest, react: example("view.js") },
      });
    expect(payload.generation).toBe("g1");
    if (payload.action === "paint") {
      expect(payload.key).toMatch(/^[a-f0-9]{32}$/);
      expect(payload.revision).toBe(rows.length);
      rows.push(payload.input);
    }
    await route.fulfill({
      json: {
        revision: rows.length,
        output: {
          total: rows.length,
          swatches: rows,
          names: rows.map((r) => r.name),
          series: rows.map((r) => ({ label: r.color, value: 1 })),
        },
      },
    });
  });
  await page.goto("/_bifrost/plugins/lab/desk");
  await page.locator("#token").fill("a".repeat(64));
  await page.locator("button[type=submit]").click();
  await page.getByRole("button", { name: /Add swatch/ }).click();
  await expect(page.locator(".ant-statistic-content")).toHaveText("1");
  await page.getByRole("tab", { name: /Gallery/ }).click();
  const frame = page.frameLocator("iframe[title*='Gallery']");
  await expect(frame.getByRole("heading")).toHaveText("Swatches · 1");
  expect(
    await page
      .locator("iframe[title*='Gallery']")
      .evaluate((el) => (el as HTMLIFrameElement).contentDocument === null),
  ).toBe(true);
  await page.evaluate(() =>
    window.postMessage(
      { action: "paint", instance: "forged", id: 1, input: {} },
      "*",
    ),
  );
  await frame.getByRole("button", { name: "+ Iris" }).click();
  await expect(frame.getByRole("heading")).toHaveText("Swatches · 2");
  expect(rows.map((r) => r.name)).toEqual(["Lagoon", "Iris"]);
  active = false;
  await page.evaluate(() =>
    window.dispatchEvent(new Event("bifrost-plugins-changed")),
  );
  await expect(page.locator("iframe[title*='Gallery']")).toHaveCount(0);
  await expect(page.getByText(/access revoked/)).toBeVisible();
});
