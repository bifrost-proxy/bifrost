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
  await page.goto("/_bifrost/plugins");
  await page.locator("#token").fill("a".repeat(64));
  await page.locator("button[type=submit]").click();
  await page.getByRole("button", { name: /打开实例|Open instance/ }).click();
  await expect(page).toHaveURL(/\/_bifrost\/plugins$/);
  await expect(page.getByLabel("name", { exact: true })).toBeVisible();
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

test("family requests leave both views through the trusted preview and disappear on downgrade", async ({
  page,
}) => {
  const family = (file: string) =>
    readFileSync(
      new URL("../../../examples/plugins/family/" + file, import.meta.url),
      "utf8",
    );
  const pack = JSON.parse(family("manifest.json"));
  const requests: string[] = [];
  let granted = true;
  let key = "";
  await page.routeWebSocket("**/_bifrost/api/push**", () => {});
  await page.route("**/_bifrost/api/security/csrf", (r) =>
    r.fulfill({ json: { csrf_token: "fixture" } }),
  );
  await page.route("**/_bifrost/api/plugins", async (route) => {
    const body = route.request().postDataJSON();
    const reply = (json: unknown) => route.fulfill({ json });
    const instance = {
      id: "home",
      plugin: "family",
      title: pack.title,
      space: "demo",
      enabled: true,
      generation: "g",
      revision: 1,
      accessVersion: granted ? "spend" : "browse",
    };
    if (body.op === "list")
      return reply({ role: "space", instances: [instance] });
    expect(body.instance).toBe("home");
    if (body.op === "describe") {
      const allowed = (id: string) =>
        id === "summary" || (granted && ["award", "debit"].includes(id));
      return reply({
        ...pack,
        actions: pack.actions.filter((a: { id: string }) => allowed(a.id)),
        approvals: granted ? [{ ...pack.approvals[0], can_request: true }] : [],
        views: pack.views.map(
          (v: { actions: string[]; components?: { action?: string }[] }) => ({
            ...v,
            actions: v.actions.filter(allowed),
            components: v.components?.filter(
              (c) => !c.action || allowed(c.action),
            ),
          }),
        ),
        react: family("view.js"),
      });
    }
    if (body.op === "view") {
      expect(body.view).toBe("report");
      return reply({
        revision: 1,
        output: {
          tree: {
            title: "My points",
            children: [{ type: "Text", style: "body", text: "Balance 5" }],
          },
        },
      });
    }
    if (body.op === "run") {
      expect(body.action).toBe("summary");
      return reply({
        revision: 1,
        output: { mine: 5, total: 1, balance: 5, reminders: 0, rows: [] },
      });
    }
    expect(body.op).toBe("approval");
    expect(granted).toBe(true);
    if (body.command === "list") return reply([]);
    requests.push(body.command);
    expect(body.input).toEqual({ note: "Story time", units: 2 });
    expect(body.action).toBe("debit");
    if (body.command === "preview") {
      key = body.key;
      return reply({
        action: "debit",
        status: "preview",
        revision: 1,
        digest: "quote",
        output: { balance: 3 },
      });
    }
    expect(body.key).toBe(key);
    expect(body.digest).toBe("quote");
    return reply({ id: "one", status: "pending", revision: 1 });
  });
  await page.goto("/_bifrost/plugins");
  await page.locator("#token").fill("a".repeat(64));
  await page.locator("button[type=submit]").click();
  await page.getByRole("button", { name: /打开实例|Open instance/ }).click();
  await expect(page).toHaveURL(/\/_bifrost\/plugins$/);
  await expect(page.getByText("Balance 5")).toBeVisible();
  await page.getByRole("tab", { name: /Ledger/ }).click();
  const notes = page.getByLabel("note", { exact: true });
  await expect(notes).toHaveCount(2);
  await expect(notes.nth(0)).toHaveValue("Reading");
  await expect(notes.nth(1)).toHaveValue("Story time");
  await page.getByRole("button", { name: /申请兑换/ }).click();
  const submit = page.getByRole("button", { name: "Submit request" });
  await expect(submit).toBeVisible();
  await page.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect(submit).toBeHidden();
  await page.getByRole("tab", { name: /Cards/ }).click();
  const frame = page.frameLocator("iframe[title*='Cards']");
  await frame.getByRole("button", { name: "Request 2 points" }).click();
  await submit.click();
  await expect(page.getByRole("dialog", { name: "Approvals" })).toBeVisible();
  expect(requests).toEqual(["preview", "preview", "request"]);
  granted = false;
  await page.evaluate(() =>
    window.dispatchEvent(new Event("bifrost-plugins-changed")),
  );
  await expect(page.getByRole("dialog", { name: "Approvals" })).toHaveCount(0);
  await expect(frame.getByRole("heading")).toHaveText("5");
  await expect(frame.getByRole("button")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Approvals" })).toHaveCount(0);
});

test("the reading starter writes via the sandbox bridge and opens the matching Tree", async ({
  page,
}) => {
  const source = (name: string) =>
    readFileSync(
      new URL("../../../examples/plugins/reading/" + name, import.meta.url),
      "utf8",
    );
  const pkg = JSON.parse(source("manifest.json"));
  const cases = JSON.parse(source("tests.json"));
  let revision = 0;
  await page.routeWebSocket("**/_bifrost/api/push**", () => {});
  await page.route("**/_bifrost/api/security/csrf", (route) =>
    route.fulfill({ json: { csrf_token: "fixture" } }),
  );
  await page.route("**/_bifrost/api/plugins", async (route) => {
    const req = route.request().postDataJSON();
    if (req.op === "list")
      return route.fulfill({
        json: {
          role: "member",
          instances: [
            {
              id: "desk",
              space: "demo",
              plugin: "reading",
              title: pkg.title,
              generation: "g1",
              enabled: true,
              revision,
            },
          ],
        },
      });
    expect(req.instance).toBe("desk");
    if (req.op === "describe")
      return route.fulfill({ json: { ...pkg, react: source("view.js") } });
    expect(req.generation).toBe("g1");
    if (req.action === "record") {
      expect(req.input).toEqual(cases[1].input);
      expect(req.key).toMatch(/^[a-f0-9]{32}$/);
      expect(req.revision).toBe(0);
      revision++;
      return route.fulfill({ json: { revision, output: cases[1].expect } });
    }
    if (req.op === "view") expect(req.view).toBe(pkg.views[0].pairedTree);
    else expect(req.action).toBe("summary");
    return route.fulfill({
      json: { revision, output: cases[revision ? 2 : 0].expect },
    });
  });
  await page.goto("/_bifrost/plugins");
  await page.locator("#token").fill("a".repeat(64));
  await page.locator("button[type=submit]").click();
  await page.getByRole("button", { name: /打开实例|Open instance/ }).click();
  await expect(page).toHaveURL(/\/_bifrost\/plugins$/);
  const frame = page.frameLocator("iframe[title*='阅读手记']");
  await frame.getByLabel("Book").fill("North Star");
  await frame.getByRole("button", { name: "Log reading" }).click();
  await expect(frame.getByText("North Star · 15 min")).toBeVisible();
  await page.getByRole("tab", { name: /阅读报表/ }).click();
  await expect(page.getByText("North Star", { exact: true })).toBeVisible();
  expect(revision).toBe(1);
});

test("component guide exposes registry restrictions without requesting a plugin", async ({
  page,
}) => {
  await page.goto("/_bifrost/view-preview");
  await page.getByRole("button", { name: "Components", exact: true }).click();
  const panel = page.getByRole("dialog", { name: /Components/ });
  await expect(panel).toContainText("SVG <=3 columns");
  await panel.locator(".ant-select").click();
  await page.getByText("tree / Plot", { exact: true }).last().click();
  await expect(panel).toContainText("SVG no axis titles");
});
