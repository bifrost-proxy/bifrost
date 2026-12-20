import { test, expect, type Page } from "@playwright/test";

test.use({
  viewport: { width: 390, height: 844 },
  isMobile: true,
  hasTouch: true,
});
async function checkBottom(page: Page) {
  const nav = page.getByTestId("mobile-nav");
  await expect(nav).toBeVisible();
  await expect
    .poll(() =>
      nav.evaluate((el) => {
        const rect = el.getBoundingClientRect();
        const vp = window.visualViewport!;
        const content = document
          .querySelector(".app-content")!
          .getBoundingClientRect();
        return Math.round(
          Math.max(
            Math.abs(rect.bottom - vp.offsetTop - vp.height),
            content.bottom - rect.top,
            vp.offsetTop - content.top,
            document.documentElement.scrollWidth - window.innerWidth,
          ),
        );
      }),
    )
    .toBeLessThanOrEqual(1);
  await expect(nav.locator("button")).toHaveCount(5);
}

test("mobile navigation stays fixed on first paint, scroll, focus, rotation and back", async ({
  page,
}) => {
  await page.goto("/_bifrost/activity");
  const content = page.locator(".app-content");
  const nav = page.getByTestId("mobile-nav");
  await expect(page.getByTestId("activity-page")).toBeVisible();
  await checkBottom(page);
  await expect(page.getByTestId("app-sidebar-nav-scroll")).toHaveCount(0);
  await expect(
    page.getByRole("heading", { name: "Activity", exact: true }),
  ).toBeInViewport();
  await content.evaluate((el) => {
    el.scrollTop = el.scrollHeight;
  });
  await expect
    .poll(() => content.evaluate((el) => el.scrollTop))
    .toBeGreaterThan(0);
  await checkBottom(page);
  await nav.locator('[data-nav-key="/settings"]').tap();
  await expect(
    page.getByRole("tab", { name: /\bProxy$/, selected: true }),
  ).toBeVisible();
  await expect.poll(() => content.evaluate((el) => el.scrollTop)).toBe(0);
  await checkBottom(page);
  await page.goto("/_bifrost/settings?tab=metrics");
  const usage = page.getByTestId("usage-panel");
  await expect(usage).toBeVisible();
  const holder = page.locator(".settings-tabs > .ant-tabs-content-holder");
  await expect.poll(() => holder.evaluate((el) => el.scrollTop)).toBe(0);
  await expect(
    page.getByRole("heading", { name: "Observability", exact: true }),
  ).toBeInViewport();
  await checkBottom(page);
  await usage.getByPlaceholder("Filter rows").fill("mobile");
  await page.setViewportSize({ width: 390, height: 520 });
  await checkBottom(page);
  await page.setViewportSize({ width: 844, height: 390 });
  await checkBottom(page);
  await expect(usage.getByPlaceholder("Filter rows")).toHaveValue("mobile");
  await holder.evaluate((el) => {
    el.scrollTop = el.scrollHeight;
  });
  await expect
    .poll(() => holder.evaluate((el) => el.scrollTop))
    .toBeGreaterThan(0);
  await page.getByTestId("mobile-more").tap();
  const sheet = page.getByTestId("mobile-sheet");
  await expect(sheet).toBeVisible();
  await sheet.getByTestId("theme-toggle").tap();
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  await sheet.locator('[data-nav-key="/notifications"]').tap();
  await expect(sheet).not.toBeVisible();
  await expect(page).toHaveURL(/notifications/);
  await checkBottom(page);
  await page.goBack();
  await expect(usage).toBeVisible();
  await expect.poll(() => holder.evaluate((el) => el.scrollTop)).toBe(0);
  await page.setViewportSize({ width: 1280, height: 760 });
  await expect(nav).toHaveCount(0);
  await expect(page.getByTestId("app-sidebar-nav-scroll")).toBeVisible();
});

test("mobile rules capsule floats without moving content or blocking the toolbar", async ({
  page,
}) => {
  let release!: () => void;
  const ready = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route("**/rules/active-summary", async (route) => {
    await ready;
    await route.continue();
  });
  await page.goto("/_bifrost/settings?tab=metrics");
  const content = page.locator(".app-content");
  const tabs = page.locator(".settings-tabs > .ant-tabs-nav");
  const trigger = page.getByTestId("rules-dynamic-island-trigger");
  const panel = page.getByTestId("rules-dynamic-island-panel");
  await expect(page.getByTestId("usage-panel")).toBeVisible();
  const top = async () => [
    (await content.boundingBox())!.y,
    (await tabs.boundingBox())!.y,
  ];
  const before = await top();
  await expect(trigger).toHaveCount(0);
  release();
  await expect(trigger).toBeInViewport();
  await expect(trigger.locator("..")).toHaveCSS("position", "fixed");
  expect(await top()).toEqual(before);
  const original = (await trigger.boundingBox())!;
  const holder = page.locator(".settings-tabs > .ant-tabs-content-holder");
  await holder.evaluate((el) => {
    el.scrollTop = el.scrollHeight;
  });
  await expect
    .poll(() => holder.evaluate((el) => el.scrollTop))
    .toBeGreaterThan(0);
  expect(await trigger.boundingBox()).toEqual(original);
  await trigger.tap();
  await expect(panel).toBeInViewport({ ratio: 0.99 });
  expect(await top()).toEqual(before);
  await trigger.tap();
  await expect(panel).toBeHidden();
  await tabs.locator(".ant-tabs-nav-more").tap();
  await expect(page.locator(".ant-tabs-dropdown:visible")).toBeVisible();
  await page.goto("/_bifrost/traffic");
  const toolbar = page.locator(".traffic-toolbar");
  await expect(toolbar).toBeInViewport();
  await expect(trigger).toBeVisible();
  await toolbar.locator("button").first().tap();
  await expect(panel).toBeHidden();
  const start = (await trigger.boundingBox())!;
  await page.mouse.move(start.x + 12, start.y + 12);
  await page.mouse.down();
  await page.mouse.move(106, 665, { steps: 8 });
  await page.mouse.up();
  await expect
    .poll(async () => (await trigger.boundingBox())!.y)
    .toBeGreaterThan(500);
  await expect(panel).toBeHidden();
  await page.setViewportSize({ width: 844, height: 390 });
  await checkBottom(page);
  const nav = page.getByTestId("mobile-nav");
  await expect
    .poll(async () => (await trigger.boundingBox())!.y + 30)
    .toBeLessThanOrEqual((await nav.boundingBox())!.y);
  await trigger.tap();
  await expect(panel).toBeInViewport({ ratio: 0.99 });
  const box = (await panel.boundingBox())!;
  expect(box.y + box.height).toBeLessThanOrEqual((await nav.boundingBox())!.y);
});

test("mobile More exposes every workspace and keeps both editor panes usable", async ({
  page,
}) => {
  await page.goto("/_bifrost/traffic");
  await checkBottom(page);
  await page.getByTestId("mobile-more").tap();
  const sheet = page.getByTestId("mobile-sheet");
  for (const route of [
    "replay",
    "values",
    "scripts",
    "ai",
    "devtools",
    "notifications",
  ])
    await expect(
      sheet.locator('[data-nav-key="/' + route + '"]'),
    ).toBeVisible();
  await sheet.locator('[data-nav-key="/replay"]').tap();
  await expect(sheet).not.toBeVisible();
  await expect(page.getByTestId("replay-url-input")).toBeInViewport();
  await expect(page.getByTestId("replay-send-button")).toBeInViewport();
  await page.getByTestId("replay-mode-history").tap();
  await expect(page.getByTestId("replay-url-input")).toBeHidden();
  await page.getByTestId("replay-mode-composer").tap();
  const panes = page.getByTestId("mobile-panes");
  await page
    .getByTestId("replay-url-input")
    .fill("http://localhost/mobile-test");
  await panes.getByText("Collections", { exact: true }).tap();
  await expect(page.getByTestId("replay-url-input")).toBeHidden();
  await panes.getByText("Request", { exact: true }).tap();
  await expect(page.getByTestId("replay-url-input")).toHaveValue(
    "http://localhost/mobile-test",
  );
  await page.setViewportSize({ width: 320, height: 568 });
  await checkBottom(page);
  await page.getByTestId("mobile-nav").locator('[data-nav-key="/rules"]').tap();
  await expect(panes).toBeVisible();
  await panes.getByText("List", { exact: true }).tap();
  await expect(panes.locator(".ant-segmented-item-selected")).toContainText(
    "List",
  );
  await panes.getByText("Editor", { exact: true }).tap();
  await expect(panes.locator(".ant-segmented-item-selected")).toContainText(
    "Editor",
  );
  await checkBottom(page);
});

test("mobile viewport accounts for Safari focus pan and restores insets on pageshow", async ({
  page,
}) => {
  await page.goto("/_bifrost/settings?tab=metrics");
  const title = page.getByRole("heading", {
    name: "Observability",
    exact: true,
  });
  await expect(title).toBeInViewport();
  const simulate = async (top: number, height: number, event: string) => {
    await page.evaluate(
      ({ top, height, event }) => {
        const vv = window.visualViewport!;
        Object.defineProperties(vv, {
          height: { value: height, configurable: true },
          offsetTop: { value: top, configurable: true },
        });
        (event === "pageshow" ? window : vv).dispatchEvent(new Event(event));
      },
      { top, height, event },
    );
  };
  await simulate(68, 461, "resize");
  await checkBottom(page);
  await simulate(105, 461, "scroll");
  await checkBottom(page);
  const trigger = page.getByTestId("rules-dynamic-island-trigger");
  await expect(trigger).toBeVisible();
  await expect
    .poll(async () => (await trigger.boundingBox())!.y)
    .toBeGreaterThanOrEqual(105);
  await simulate(0, 844, "pageshow");
  await checkBottom(page);
  await expect(title).toBeInViewport();
  await page.evaluate(() => {
    Reflect.deleteProperty(window.visualViewport!, "height");
    Reflect.deleteProperty(window.visualViewport!, "offsetTop");
  });
  const tabs = page.locator(".settings-tabs > .ant-tabs-content-holder");
  await page.setViewportSize({ width: 390, height: 460 });
  await tabs.evaluate((el) => {
    el.scrollTop = el.scrollHeight;
  });
  await expect
    .poll(() => tabs.evaluate((el) => el.scrollTop))
    .toBeGreaterThan(0);
  await page
    .getByRole("tab", { name: /\bCertificate$/ })
    .first()
    .tap({ timeout: 5000 });
  await expect.poll(() => tabs.evaluate((el) => el.scrollTop)).toBe(0);
});

test("mobile route sweep keeps shared navigation above the safe area and standalone pages independent", async ({
  page,
  baseURL,
}) => {
  test.setTimeout(210000);
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(error.message));
  const routes = [
    "activity",
    "traffic",
    "rules",
    "values",
    "scripts",
    "replay",
    "ai",
    "ai/asr",
    "ai/channels",
    "ai/agents",
    "ai/runs",
    "devtools",
    "groups",
    "notifications",
    ...[
      "proxy",
      "policy",
      "certificate",
      "metrics",
      "access",
      "performance",
      "tray",
      "sync",
      "remote",
      "remote-invoke",
      "language",
    ].map((key) => "settings?tab=" + key),
  ];
  // Standalone sign-in callbacks must never contact a real identity provider.
  const origin = new URL(baseURL!).origin;
  await page.route("**/*", (route) => {
    const url = new URL(route.request().url());
    if (url.origin !== origin || url.pathname.endsWith("/sso/check"))
      return route.abort();
    return route.continue();
  });
  for (const path of routes) {
    await test.step(path, async () => {
      await page.goto("/_bifrost/" + path);
      await checkBottom(page);
      const content = page.locator(".app-content");
      await expect(content).not.toBeEmpty();
      await expect.poll(() => content.evaluate((el) => el.scrollTop)).toBe(0);
      const group = path.split(/[/?]/)[0];
      if (["activity", "traffic", "rules", "settings"].includes(group)) {
        await expect(
          page.getByTestId("mobile-nav").locator("[aria-current=page]"),
        ).toHaveAttribute("data-nav-key", "/" + group);
      } else if (group !== "groups")
        await expect(page.getByTestId("mobile-more")).toHaveAttribute(
          "data-selected",
          "true",
        );
      if (group === "settings")
        await expect(
          page.locator(".settings-tabs > .ant-tabs-nav"),
        ).toBeInViewport();
    });
  }
  for (const path of ["login", "sync-login", "traffic/detail"]) {
    await page.goto("/_bifrost/" + path);
    await expect(page.locator("#root")).not.toBeEmpty();
    await expect(page.getByTestId("mobile-nav")).toHaveCount(0);
    await expect
      .poll(() => page.evaluate(() => document.documentElement.scrollWidth))
      .toBeLessThanOrEqual(390);
  }
  expect(errors).toEqual([]);
});
