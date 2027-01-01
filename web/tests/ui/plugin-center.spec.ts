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
  let spent = 0;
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
                  revision: rows.length + spent,
                },
              ]
            : [],
        },
      });
    }
    expect(payload.instance).toBe("lab");
    if (payload.op === "describe")
      return route.fulfill({
        json: {
          ...manifest,
          member: "b".repeat(64),
          record_access: {
            ledger: {
              own: {
                read: ["points", "note"],
                write: ["points"],
                remove: false,
              },
              all: { read: [], write: [], remove: false },
            },
          },
          react: example("view.js"),
        },
      });
    expect(payload.generation).toBe("g1");
    if (payload.action === "paint") {
      expect(payload.key).toMatch(/^[a-f0-9]{32}$/);
      expect(payload.revision).toBe(rows.length + spent);
      rows.push(payload.input);
    }
    if (payload.action === "redeem") {
      expect(payload.revision).toBe(rows.length + spent);
      expect(payload.input.units).toBe(1);
      spent++;
    }
    await route.fulfill({
      json: {
        revision: rows.length + spent,
        output: {
          total: rows.length,
          balance: rows.length - spent,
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
  await expect(page.locator(".ant-statistic-content")).toHaveText(["1", "1"]);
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
  await expect(frame.getByText("Credits · 2")).toBeVisible();
  await page.waitForTimeout(175); // match the bridge rate limit
  await frame.getByRole("button", { name: "Redeem 1 credit" }).click();
  await expect(frame.getByText("Credits · 1")).toBeVisible();
  await page.getByRole("tab", { name: /Palette/ }).click();
  await expect(page.locator(".ant-statistic-content")).toHaveText(["2", "1"]);
  await page.getByRole("button", { name: /Redeem/ }).click();
  await expect(page.locator(".ant-statistic-content")).toHaveText(["2", "0"]);
  await page.getByRole("tab", { name: /Gallery/ }).click();
  await expect(
    frame.getByRole("button", { name: "Redeem 1 credit" }),
  ).toBeDisabled();
  await page.getByRole("button", { name: "My access" }).click();
  const access = page.getByRole("dialog", { name: "My access" });
  await expect(access.getByText("b".repeat(64))).toBeVisible();
  await expect(
    access.getByText("paint", { exact: true }).first(),
  ).toBeVisible();
  await expect(access).toContainText("Read fields · points, note");
  await expect(access).toContainText("Write fields · None");
  await expect(access).not.toContainText("a".repeat(64));
  active = false;
  await page.evaluate(() =>
    window.dispatchEvent(new Event("bifrost-plugins-changed")),
  );
  await expect(page.locator("iframe[title*='Gallery']")).toHaveCount(0);
  await expect(access).toHaveCount(0);
  await expect(page.getByText(/access revoked/)).toBeVisible();
});

test("owner inspects collection schemas without exposing records", async ({
  page,
}) => {
  await page.routeWebSocket("**/_bifrost/api/push**", () => {});
  await page.route("**/_bifrost/api/security/csrf", (route) =>
    route.fulfill({ json: { csrf_token: "fixture" } }),
  );
  await page.route("**/_bifrost/api/plugins", async (route) => {
    const request = route.request().postDataJSON();
    if (request.op === "list")
      return route.fulfill({
        json: {
          role: "owner",
          instances: [
            {
              id: "lab",
              plugin: "studio",
              generation: "g1",
              enabled: true,
              title: manifest.title,
              space: "one",
              revision: 1,
            },
          ],
          plugins: [{ ...manifest, enabled: true }],
          mounts: [],
        },
      });
    expect(request).toEqual({ op: "records", instance: "lab" });
    return route.fulfill({ json: manifest.collections });
  });
  await page.goto("/_bifrost/plugins");
  await page.locator("#token").fill("a".repeat(64));
  await page.locator("button[type=submit]").click();
  await page.getByRole("button", { name: "Manage", exact: true }).click();
  await page.getByRole("tab", { name: "Collections" }).click();
  await expect(page.getByText("ledger", { exact: true })).toBeVisible();
  await expect(page.getByText("Indexed", { exact: true })).toHaveCount(2);
  await expect(page.getByText("units", { exact: true })).toBeVisible();
});
