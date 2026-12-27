import { test, expect, type Page } from "@playwright/test";
import {
  sendProxyRequest,
  startMockServer,
} from "./helpers/traffic-fixtures";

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
        const probe = document.querySelector<HTMLElement>(
          "[data-viewport-safe-area-probe]",
        );
        const safeTop = probe
          ? Number.parseFloat(getComputedStyle(probe).paddingTop) || 0
          : 0;
        const firstButton = el.querySelector("button");
        const buttonRect = firstButton?.getBoundingClientRect();
        const overlayActive = Boolean(
          document.querySelector(
            ".ant-modal-wrap:not([style*='display: none']), .ant-drawer-open",
          ),
        );
        const hitOk =
          overlayActive ||
          !buttonRect ||
          el.contains(
            document.elementFromPoint(
              buttonRect.left + buttonRect.width / 2,
              buttonRect.top + buttonRect.height / 2,
            ),
          );
        return Math.round(
          Math.max(
            Math.abs(rect.bottom - vp.offsetTop - vp.height),
            content.bottom - rect.top,
            vp.offsetTop + safeTop - content.top,
            document.documentElement.scrollWidth - window.innerWidth,
            hitOk ? 0 : 999,
          ),
        );
      }),
    )
    .toBeLessThanOrEqual(1);
  await expect(nav.locator("button")).toHaveCount(5);
}

async function simulateVisualViewport(
  page: Page,
  next: { top: number; height: number; scale?: number; event?: string },
) {
  await page.evaluate(({ top, height, scale, event }) => {
    const vv = window.visualViewport!;
    Object.defineProperties(vv, {
      height: { value: height, configurable: true },
      offsetTop: { value: top, configurable: true },
      scale: { value: scale ?? 1, configurable: true },
    });
    const eventName = event ?? "resize";
    (eventName === "pageshow" ? window : vv).dispatchEvent(
      new Event(eventName),
    );
  }, next);
}

async function clearVisualViewportOverride(page: Page) {
  await page.evaluate(() => {
    const vv = window.visualViewport!;
    Reflect.deleteProperty(vv, "height");
    Reflect.deleteProperty(vv, "offsetTop");
    Reflect.deleteProperty(vv, "scale");
    vv.dispatchEvent(new Event("resize"));
  });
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
    page.getByRole("tab", { name: /\bProxy/, selected: true }),
  ).toBeVisible();
  await expect.poll(() => content.evaluate((el) => el.scrollTop)).toBe(0);
  await checkBottom(page);
  await page.goto("/_bifrost/settings?tab=metrics");
  await expect(page).toHaveURL(/\/_bifrost\/observe$/);
  const usage = page.getByTestId("usage-panel");
  await expect(usage).toBeVisible();
  const holder = page.locator(".observe-scroll-container");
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
  await page.goto("/_bifrost/settings?tab=proxy");
  const content = page.locator(".app-content");
  const tabs = page.locator(".settings-tabs > .ant-tabs-nav");
  const trigger = page.getByTestId("rules-dynamic-island-trigger");
  const panel = page.getByTestId("rules-dynamic-island-panel");
  await expect(tabs).toBeVisible();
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
  for (const route of ["observe", "toolbox", "notifications"])
    await expect(
      sheet.locator('[data-nav-key="/' + route + '"]'),
    ).toBeVisible();
  await sheet.locator('[data-nav-key="/toolbox"]').tap();
  await expect(sheet).not.toBeVisible();
  await expect(page.getByTestId("toolbox-page")).toBeVisible();
  await page.getByTestId("toolbox-card-replay").tap();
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
  await expect(page).toHaveURL(/\/_bifrost\/rules\?rule=/);
  await panes.getByText("List", { exact: true }).tap();
  await expect(panes.getByRole("radio", { name: "List" })).toBeChecked();
  await expect(page.getByTestId("rules-list")).toBeVisible();
  await expect(page.getByTestId("rules-page").locator(".mobile-editor")).toBeHidden();
  await panes.getByText("Editor", { exact: true }).tap();
  await expect(panes.getByRole("radio", { name: "Editor" })).toBeChecked();
  await expect(page.getByTestId("rules-list")).toBeHidden();
  await expect(page.getByTestId("rules-page").locator(".mobile-editor")).toBeVisible();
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
  await page.goto("/_bifrost/settings?tab=proxy");
  const tabs = page.locator(".settings-tabs > .ant-tabs-content-holder");
  await page.setViewportSize({ width: 390, height: 460 });
  await tabs.evaluate((el) => {
    el.scrollTop = el.scrollHeight;
  });
  await expect
    .poll(() => tabs.evaluate((el) => el.scrollTop))
    .toBeGreaterThan(0);
  await page
    .getByRole("tab", { name: /\bCertificates?$/ })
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
    "observe",
    "toolbox",
    "values",
    "scripts",
    "replay",
    "policy",
    "remote-invoke",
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
      "certificate",
      "performance",
      "security",
      "general",
      "policy",
      "metrics",
      "access",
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
      const resolvedPath = new URL(page.url()).pathname.replace(/^\/_bifrost\//, "");
      const group = resolvedPath.split(/[/?]/)[0];
      if (["activity", "traffic", "rules", "settings"].includes(group)) {
        await expect(
          page.getByTestId("mobile-nav").locator("[aria-current=page]"),
        ).toHaveAttribute("data-nav-key", "/" + group);
      } else if (group === "groups") {
        await expect(
          page.getByTestId("mobile-nav").locator("[aria-current=page]"),
        ).toHaveAttribute("data-nav-key", "/rules");
      } else {
        await expect(page.getByTestId("mobile-more")).toHaveAttribute(
          "data-selected",
          "true",
        );
      }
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

test("mobile Safari compatibility: effective safe area drops bottom padding on keyboard and pinch zoom clears stale insets", async ({
  page,
}) => {
  await page.goto("/_bifrost/settings?tab=metrics");
  await expect(page.getByTestId("usage-panel")).toBeVisible();
  await page.evaluate(() => {
    const root = document.documentElement;
    root.style.setProperty("--safe-area-top", "47px");
    root.style.setProperty("--safe-area-bottom", "34px");
    root.style.setProperty("--safe-area-left", "12px");
    root.style.setProperty("--safe-area-right", "12px");
    window.__BIFROST_VIEWPORT__?.sync("test:safe-area");
  });
  await checkBottom(page);

  const nav = page.getByTestId("mobile-nav");
  const closedBox = (await nav.boundingBox())!;
  expect(Math.round(closedBox.height)).toBe(94);
  const contentTop = await page
    .locator(".app-content")
    .evaluate((el) => el.getBoundingClientRect().top);
  expect(contentTop).toBeGreaterThanOrEqual(46);

  await simulateVisualViewport(page, {
    top: 68,
    height: 461,
    scale: 1.005,
    event: "resize",
  });
  await expect(page.locator("html")).toHaveAttribute(
    "data-keyboard-open",
    "true",
  );
  await expect
    .poll(async () => Math.round((await nav.boundingBox())!.height))
    .toBe(60);
  await checkBottom(page);

  const trigger = page.getByTestId("rules-dynamic-island-trigger");
  await expect(trigger).toBeVisible();
  await expect
    .poll(async () => (await trigger.boundingBox())!.y)
    .toBeGreaterThanOrEqual(115);

  await simulateVisualViewport(page, {
    top: 90,
    height: 320,
    scale: 1.8,
    event: "resize",
  });
  await expect(page.locator("html")).toHaveAttribute(
    "data-viewport-zoomed",
    "true",
  );
  await expect(page.locator("html")).toHaveAttribute(
    "data-keyboard-open",
    "false",
  );
  await expect
    .poll(() =>
      page.evaluate(() => ({
        bottom:
          document.documentElement.style.getPropertyValue("--viewport-bottom"),
        top: document.documentElement.style.getPropertyValue("--viewport-top"),
      })),
    )
    .toEqual({ bottom: "0px", top: "0px" });

  await simulateVisualViewport(page, {
    top: 0,
    height: 844,
    scale: 1.002,
    event: "resize",
  });
  await expect(page.locator("html")).toHaveAttribute(
    "data-viewport-zoomed",
    "false",
  );
  await checkBottom(page);
  await clearVisualViewportOverride(page);
});

test("mobile Safari compatibility: touch pointer drag, pointercancel recovery, and keyboard-clamped capsule expansion", async ({
  page,
}) => {
  await page.goto("/_bifrost/traffic");
  const trigger = page.getByTestId("rules-dynamic-island-trigger");
  const panel = page.getByTestId("rules-dynamic-island-panel");
  const island = trigger.locator("..");
  await expect(trigger).toBeVisible();

  const initialBox = (await trigger.boundingBox())!;
  await trigger.evaluate(
    (el, { startX, startY }) => {
      el.dispatchEvent(
        new PointerEvent("pointerdown", {
          bubbles: true,
          isPrimary: true,
          pointerId: 7,
          pointerType: "touch",
          clientX: startX,
          clientY: startY,
        }),
      );
      el.dispatchEvent(
        new PointerEvent("pointermove", {
          bubbles: true,
          isPrimary: true,
          pointerId: 7,
          pointerType: "touch",
          clientX: startX - 90,
          clientY: startY + 220,
        }),
      );
      el.dispatchEvent(
        new PointerEvent("pointercancel", {
          bubbles: true,
          isPrimary: true,
          pointerId: 7,
          pointerType: "touch",
          clientX: startX - 90,
          clientY: startY + 220,
        }),
      );
    },
    { startX: initialBox.x + 12, startY: initialBox.y + 12 },
  );
  await expect(island).toHaveAttribute("data-dragging", "false");

  const afterCancel = (await trigger.boundingBox())!;
  await trigger.evaluate(
    (el, { startX, startY }) => {
      el.dispatchEvent(
        new PointerEvent("pointerdown", {
          bubbles: true,
          isPrimary: true,
          pointerId: 8,
          pointerType: "touch",
          clientX: startX,
          clientY: startY,
        }),
      );
      el.dispatchEvent(
        new PointerEvent("pointermove", {
          bubbles: true,
          isPrimary: true,
          pointerId: 8,
          pointerType: "touch",
          clientX: 110,
          clientY: 660,
        }),
      );
      el.dispatchEvent(
        new PointerEvent("pointerup", {
          bubbles: true,
          isPrimary: true,
          pointerId: 8,
          pointerType: "touch",
          clientX: 110,
          clientY: 660,
        }),
      );
    },
    { startX: afterCancel.x + 12, startY: afterCancel.y + 12 },
  );
  await expect
    .poll(async () => (await trigger.boundingBox())!.y)
    .toBeGreaterThan(550);

  await simulateVisualViewport(page, {
    top: 40,
    height: 430,
    event: "resize",
  });
  const nav = page.getByTestId("mobile-nav");
  await expect
    .poll(async () => {
      const tBox = (await trigger.boundingBox())!;
      const nBox = (await nav.boundingBox())!;
      return tBox.y + tBox.height <= nBox.y + 1;
    })
    .toBe(true);

  await trigger.tap();
  await expect(panel).toBeVisible();
  await expect(panel).toHaveAttribute("data-up", "true");
  const triggerWhileKeyboard = (await trigger.boundingBox())!;
  const panelWhileKeyboard = (await panel.boundingBox())!;
  expect(panelWhileKeyboard.y).toBeGreaterThanOrEqual(40);
  expect(
    panelWhileKeyboard.y + panelWhileKeyboard.height,
  ).toBeLessThanOrEqual(triggerWhileKeyboard.y + 1);
  await trigger.tap();
  await expect(panel).toBeHidden();

  await simulateVisualViewport(page, { top: 0, height: 844, event: "resize" });
  await expect
    .poll(async () => (await trigger.boundingBox())!.y)
    .toBeGreaterThan(550);
  await clearVisualViewportOverride(page);
});

test("mobile Safari compatibility: iPad sidebar safe area, Split View state preservation, and Portal/standalone keyboard avoidance", async ({
  page,
}) => {
  await page.goto("/_bifrost/activity");
  const content = page.locator(".app-content");
  await expect(page.getByTestId("activity-page")).toBeVisible();
  await content.evaluate((el) => {
    el.scrollTop = 140;
  });
  const scrolledTop = await content.evaluate((el) => el.scrollTop);
  expect(scrolledTop).toBeGreaterThan(0);

  // Crossing 767px breakpoint into iPad portrait sidebar mode preserves scrollTop
  await page.setViewportSize({ width: 820, height: 1180 });
  await expect(page.getByTestId("app-sidebar-nav-scroll")).toBeVisible();
  await expect(page.getByTestId("mobile-nav")).toHaveCount(0);
  await expect
    .poll(() => content.evaluate((el) => el.scrollTop))
    .toBeGreaterThan(0);

  // iPad sidebar layout shares safe areas and shrinks on soft keyboard
  await page.evaluate(() => {
    const root = document.documentElement;
    root.style.setProperty("--safe-area-top", "24px");
    root.style.setProperty("--safe-area-left", "20px");
    root.style.setProperty("--safe-area-right", "20px");
    root.style.setProperty("--safe-area-bottom", "20px");
    window.__BIFROST_VIEWPORT__?.sync("test:ipad-safe-area");
  });
  await simulateVisualViewport(page, { top: 0, height: 700, event: "resize" });
  await expect
    .poll(() =>
      page.locator(".web-layout").evaluate((el) => {
        const rect = el.getBoundingClientRect();
        const style = getComputedStyle(el);
        return {
          height: Math.round(rect.height),
          paddingLeft: Math.round(Number.parseFloat(style.paddingLeft)),
          paddingRight: Math.round(Number.parseFloat(style.paddingRight)),
          paddingTop: Math.round(Number.parseFloat(style.paddingTop)),
          paddingBottom: Math.round(Number.parseFloat(style.paddingBottom)),
        };
      }),
    )
    .toEqual({
      height: 700,
      paddingLeft: 20,
      paddingRight: 20,
      paddingTop: 24,
      paddingBottom: 0,
    });
  await clearVisualViewportOverride(page);
  await page.evaluate(() => {
    const root = document.documentElement;
    for (const prop of [
      "--safe-area-top",
      "--safe-area-left",
      "--safe-area-right",
      "--safe-area-bottom",
    ]) {
      root.style.removeProperty(prop);
    }
    window.__BIFROST_VIEWPORT__?.sync("test:clear-safe-area");
  });

  // Split View crossing breakpoint preserves Traffic detail pane and business anchor across live growth
  const server = await startMockServer();
  const token = `${Date.now()}-${Math.random().toString(16).slice(2, 6)}`;
  try {
    for (let idx = 1; idx <= 25; idx += 1) {
      await sendProxyRequest(`http://127.0.0.1:${server.port}/mob-r05-${token}-${idx}`);
    }
    await page.setViewportSize({ width: 390, height: 844 });
    await page.goto("/_bifrost/traffic");
    const tableScroll = page.getByTestId("traffic-table-scroll");
    await expect(tableScroll).toBeVisible();
    const targetRow = page
      .locator('[data-testid="traffic-row"]')
      .filter({ hasText: `/mob-r05-${token}-5` })
      .first();
    await expect
      .poll(async () => {
        await tableScroll.evaluate((el) => {
          el.scrollTop = 120;
        });
        return targetRow.isVisible();
      })
      .toBe(true);
    await targetRow.tap();
    await expect(page.getByTestId("traffic-detail-pane")).toBeVisible();
    await page.setViewportSize({ width: 820, height: 1180 });
    await expect(page.getByTestId("traffic-detail-pane")).toBeVisible();
    await page.setViewportSize({ width: 390, height: 844 });
    await expect(page.getByTestId("traffic-detail-pane")).toBeVisible();

    // Live traffic arrives while inspecting detail + rotate before returning to rows
    for (let idx = 26; idx <= 30; idx += 1) {
      await sendProxyRequest(`http://127.0.0.1:${server.port}/mob-r05-${token}-${idx}`);
    }
    await page.setViewportSize({ width: 844, height: 390 });
    await expect(page.getByTestId("traffic-detail-pane")).toBeVisible();
    await page.getByRole("button", { name: /Back to connections/i }).first().tap();
    await expect(page.getByTestId("traffic-table")).toBeVisible();
    await expect(targetRow).toBeVisible();
  } finally {
    await server.close();
  }
  await page.setViewportSize({ width: 390, height: 844 });

  // Modal Portal shrinks to visual viewport above keyboard so footer actions stay reachable
  await page.goto("/_bifrost/settings?tab=sync");
  const syncModal = page.locator(".ant-modal-wrap:visible .ant-modal").first();
  await expect(syncModal).toBeVisible();
  await simulateVisualViewport(page, { top: 0, height: 440, event: "resize" });
  await expect
    .poll(() =>
      page
        .locator(".ant-modal-wrap:visible")
        .first()
        .evaluate((el) => Math.round(el.getBoundingClientRect().bottom)),
    )
    .toBeLessThanOrEqual(441);
  const notNowBtn = page.getByRole("button", { name: "Not now" });
  await notNowBtn.scrollIntoViewIfNeeded();
  const notNowBox = (await notNowBtn.boundingBox())!;
  expect(notNowBox.y + notNowBox.height).toBeLessThanOrEqual(441);
  await notNowBtn.tap();
  await expect(syncModal).toBeHidden();
  await clearVisualViewportOverride(page);

  // More Drawer stays above soft keyboard
  await page.goto("/_bifrost/traffic");
  await simulateVisualViewport(page, { top: 0, height: 460, event: "resize" });
  await page.getByTestId("mobile-more").tap();
  const sheet = page.getByTestId("mobile-sheet");
  await expect(sheet).toBeVisible();
  await expect
    .poll(async () => {
      const box = await page
        .locator(".mobile-more-drawer .ant-drawer-content-wrapper")
        .boundingBox();
      return box ? Math.round(box.y + box.height) : 9999;
    })
    .toBeLessThanOrEqual(461);
  await sheet.getByTestId("theme-toggle").tap();
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  await clearVisualViewportOverride(page);

  // Standalone /login and /traffic/detail shrink cleanly above keyboard in dark & light themes
  await page.goto("/_bifrost/login");
  await simulateVisualViewport(page, { top: 0, height: 420, event: "resize" });
  await expect
    .poll(() =>
      page
        .locator(".bifrost-login")
        .evaluate((el) => Math.round(el.getBoundingClientRect().height)),
    )
    .toBeLessThanOrEqual(421);
  const submitButton = page.locator('.bifrost-login button[type="submit"]');
  await submitButton.scrollIntoViewIfNeeded();
  const submitBox = (await submitButton.boundingBox())!;
  expect(submitBox.y + submitBox.height).toBeLessThanOrEqual(421);
  await clearVisualViewportOverride(page);

  await page.goto("/_bifrost/traffic/detail");
  await simulateVisualViewport(page, { top: 0, height: 420, event: "resize" });
  await expect
    .poll(() =>
      page
        .locator(".standalone-page")
        .evaluate((el) => Math.round(el.getBoundingClientRect().height)),
    )
    .toBeLessThanOrEqual(421);
  await clearVisualViewportOverride(page);
});

test("mobile Safari compatibility: Chinese UI, 16px coarse inputs, and adaptive Replay composer", async ({
  page,
}) => {
  await page.addInitScript(() => {
    localStorage.setItem(
      "bifrost-locale",
      JSON.stringify({ state: { locale: "zh-CN" }, version: 0 }),
    );
  });
  await page.goto("/_bifrost/replay");
  await checkBottom(page);
  await expect(page.getByTestId("mobile-nav")).toContainText("活动");
  await expect(page.getByTestId("mobile-nav")).toContainText("设置");

  const urlInput = page.getByTestId("replay-url-input");
  await expect(urlInput).toBeVisible();
  const fontSize = await urlInput.evaluate((el) =>
    Number.parseFloat(getComputedStyle(el).fontSize),
  );
  expect(fontSize).toBeGreaterThanOrEqual(16);

  await simulateVisualViewport(page, { top: 0, height: 420, event: "resize" });
  await expect(page.locator("html")).toHaveAttribute(
    "data-keyboard-open",
    "true",
  );
  const composerMinHeight = await page
    .locator(".replay-composer")
    .evaluate((el) => Number.parseFloat(getComputedStyle(el).minHeight));
  expect(composerMinHeight).toBeLessThanOrEqual(440);
  await expect(page.getByTestId("replay-send-button")).toBeInViewport();
  await clearVisualViewportOverride(page);
});
