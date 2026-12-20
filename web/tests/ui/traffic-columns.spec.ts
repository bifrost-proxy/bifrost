import { expect, test, type Locator, type Page } from "@playwright/test";
import {
  clearTraffic,
  sendProxyRequest,
  startMockServer,
  waitForRecordedTraffic,
} from "./helpers/traffic-fixtures";

test.beforeEach(async ({ page }) => {
  // A connected phone can prompt for CA installation on every reload.
  const trust = page.getByRole("dialog", { name: /^Install Bifrost CA/ });
  await page.addLocatorHandler(trust, async () => {
    const toggle = page.getByTestId("traffic-column-settings");
    const wasOpen =
      (await toggle.isVisible()) &&
      (await toggle.getAttribute("aria-expanded")) === "true";
    await trust.getByRole("button", { name: "Not now" }).click();
    await expect(trust).toBeHidden();
    // Clicking outside the popover to dismiss a late prompt also closes it.
    if (wasOpen && (await toggle.getAttribute("aria-expanded")) === "false") {
      await toggle.click();
    }
  });
});

const initialKeys = [
  "sequence",
  "status_dot",
  "protocol",
  "method",
  "status",
  "client",
  "account_name",
  "device_name",
  "listener_port",
  "rules",
  "host",
  "upload_bytes",
  "download_bytes",
  "path",
  "content_type",
  "response_size",
  "duration_ms",
  "start_time",
  "end_time",
];

const column = (parent: Locator, key: string) =>
  parent.locator(`[data-column-key="${key}"]`);

const tracks = (parent: Locator) =>
  parent.locator("[data-column-key]").evaluateAll((nodes) =>
    nodes.map((node) => {
      const { x, width } = node.getBoundingClientRect();
      return { key: node.getAttribute("data-column-key"), x, width };
    }),
  );

async function resize(page: Page, key: string, delta: number) {
  const handle = page.getByTestId(`traffic-resize-${key}`);
  await handle.scrollIntoViewIfNeeded();
  const box = await handle.boundingBox();
  if (!box) throw new Error("Missing resize handle");
  const x = box.x + box.width / 2;
  const y = box.y + box.height / 2;
  await page.mouse.move(x, y);
  await page.mouse.down();
  await page.mouse.move(x + delta, y, { steps: 5 });
  await page.mouse.up();
}

test("Network columns follow the same layout across rows, reload, and reset", async ({
  page,
  request,
}) => {
  await page.setViewportSize({ width: 1720, height: 960 });
  await clearTraffic(request);
  const server = await startMockServer();
  const path = `/traffic-columns-${Date.now()}`;
  try {
    await sendProxyRequest(`http://127.0.0.1:${server.port}${path}`);
    await waitForRecordedTraffic(request, path);
    await page.goto("/_bifrost/traffic");
    const header = page.getByTestId("traffic-header");
    const row = page
      .getByTestId("traffic-row")
      .filter({ hasText: path })
      .first();
    const menu = page.getByTestId("traffic-column-list");
    const toggle = page.getByTestId("traffic-column-settings");
    await expect(row).toBeVisible();
    const initial = await tracks(header);
    expect(initial.map((c) => c.key)).toEqual(initialKeys);
    expect(await tracks(row)).toEqual(initial);
    await column(row, "method").click();
    const details = page.getByTestId("traffic-detail-header");
    await expect(details).toContainText(path);

    await column(header, "protocol").click({ button: "right" });
    await expect(menu).toBeVisible();
    await menu
      .getByRole("checkbox", { name: "Account", exact: true })
      .uncheck();
    await expect(column(row, "account_name")).toHaveCount(0);
    await column(menu, "host")
      .getByRole("button")
      .dragTo(column(menu, "method"), {
        targetPosition: { x: 30, y: 4 },
      });
    await expect.poll(async () => (await tracks(header))[3]?.key).toBe("host");
    await toggle.click();
    await expect(menu).toBeHidden();
    await column(header, "method").dragTo(column(header, "protocol"), {
      targetPosition: { x: 6, y: 16 },
    });
    await expect
      .poll(async () => (await tracks(header))[2]?.key)
      .toBe("method");
    await resize(page, "host", 50);
    await expect(column(header, "host")).toHaveCSS("width", "210px");
    const changed = await tracks(header);
    expect(await tracks(row)).toEqual(changed);
    expect(changed.map((c) => c.key)).not.toContain("account_name");
    await expect(details).toContainText(path);
    await page.reload();
    await expect(row).toBeVisible();
    expect(await tracks(header)).toEqual(changed);
    expect(await tracks(row)).toEqual(changed);
    await page.getByTestId("theme-toggle").click();
    await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
    await page.getByTestId("traffic-resize-host").dblclick();
    await expect(column(row, "host")).toHaveCSS("width", "160px");
    await resize(page, "host", -140);
    await expect(column(row, "host")).toHaveCSS("width", "48px");
    await toggle.click();
    await menu.getByRole("checkbox", { name: "Account", exact: true }).check();
    await expect(column(row, "account_name")).toHaveCount(1);
    await page.getByTestId("traffic-columns-reset").click();
    expect(await tracks(header)).toEqual(initial);
    expect(await tracks(row)).toEqual(initial);
    await page.reload();
    await expect(row).toBeVisible();
    expect(await tracks(header)).toEqual(initial);
  } finally {
    await server.close();
  }
});

test("One remaining column stays usable, including a manually sized Path", async ({
  page,
}) => {
  await page.goto("/_bifrost/traffic");
  await page.getByTestId("traffic-column-settings").click();
  const menu = page.getByTestId("traffic-column-list");
  for (const key of initialKeys.filter((key) => key !== "path")) {
    await column(menu, key).getByRole("checkbox").uncheck();
  }
  await expect(column(menu, "path").getByRole("checkbox")).toBeDisabled();
  await page.getByTestId("traffic-column-settings").click();
  const header = page.getByTestId("traffic-header");
  const scroll = page.getByTestId("traffic-table-scroll");
  await expect
    .poll(() => scroll.evaluate((el) => el.scrollWidth - el.clientWidth))
    .toBe(0);
  const size = (await tracks(header))[0].width;
  // A flex pane can be fractional. Manual widths are saved in whole CSS pixels.
  const resizedWidth = Math.round(size - 60);
  await resize(page, "path", -60);
  await expect
    .poll(async () => (await tracks(header))[0].width)
    .toBe(resizedWidth);
  await page.reload();
  await expect(column(header, "path")).toBeVisible();
  expect(await tracks(header)).toHaveLength(1);
  expect((await tracks(header))[0].width).toBe(resizedWidth);
  await page.getByTestId("traffic-resize-path").dblclick();
  await expect.poll(async () => (await tracks(header))[0].width).toBe(size);
});
