// Driven by test_vpn_network_flows.py against a fresh, prebuilt local node.
import { chromium, expect } from "@playwright/test";

const port = Number(process.argv[2]);
if (!Number.isInteger(port) || port < 1 || port > 65535 || port === 9900)
  throw new Error("An isolated loopback instance is required");
const browser = await chromium.launch({
  executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH,
  channel: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH
    ? undefined
    : "msedge",
  args: ["--no-proxy-server"],
});
try {
  const page = await browser.newPage({
    locale: "zh-CN",
    viewport: { width: 2370, height: 970 },
  });
  page.setDefaultTimeout(9000);
  await page.addInitScript(() =>
    localStorage.setItem(
      "bifrost-locale",
      JSON.stringify({ state: { locale: "zh-CN" }, version: 0 }),
    ),
  );
  const dialog = page.getByRole("dialog", { name: /^Install Bifrost CA/ });
  await page.addLocatorHandler(dialog, async () => {
    await dialog.getByRole("button", { name: "Not now" }).click();
  });
  const table = page.getByTestId("traffic-table");
  const rows = page.getByTestId("traffic-row");
  const field = (row, key) => row.locator('[data-column-key="' + key + '"]');
  await page.goto("http://127.0.0.1:" + port + "/_bifrost/traffic");
  await expect(table).toBeVisible();
  await expect(rows).toHaveCount(0);
  console.log("ready");
  await expect(rows).toHaveCount(2, { timeout: 15000 });
  for (const [protocol, host, status] of [
    ["TCP", "localhost", "已关闭"],
    ["UDP", "127.0.0.1", "连接中"],
  ]) {
    const row = rows.filter({ hasText: protocol });
    for (const [key, text] of Object.entries({
      client: "127.0.0.1",
      account_name: "alice",
      device_name: "gateway-phone",
      host,
      status,
      upload_bytes: "40 B",
      download_bytes: "40 B",
    }))
      await expect(field(row, key)).toHaveText(text);
  }
  for (const theme of ["light", "dark"]) {
    if ((await page.locator("html").getAttribute("data-theme")) !== theme)
      await page.getByTestId("theme-toggle").click();
    await expect(page.locator("html")).toHaveAttribute("data-theme", theme);
    await page.mouse.move(1, 1);
    await page.evaluate(async () => {
      await Promise.allSettled(
        document
          .getAnimations()
          .filter((a) => a instanceof CSSTransition)
          .map((a) => a.finished),
      );
    });
    await expect(rows).toHaveCount(2);
    if (process.env.BIFROST_VPN_SCREENSHOTS)
      await page.screenshot({
        path: process.env.BIFROST_VPN_SCREENSHOTS + "/" + theme + ".png",
      });
  }
  // Use the shipped Settings route and backend. Only the interrupted refresh
  // below is synthetic. The identity and counts come from real relay traffic.
  await page.setViewportSize({ width: 1440, height: 940 });
  await page.goto(
    "http://127.0.0.1:" + port + "/_bifrost/settings?tab=metrics",
  );
  const usage = page.getByTestId("usage-panel");
  const totals = page.getByTestId("usage-totals");
  const tab = (name) => page.getByRole("tab", { name, exact: true });
  await expect(tab("流量分析")).toHaveAttribute("aria-selected", "true");
  await expect(usage.locator("tbody")).toContainText("gateway-phone");
  await expect(totals.getByText("80.0 B", { exact: true })).toHaveCount(2);
  await expect(totals.locator("strong").last()).toHaveText("2");
  for (const theme of ["light", "dark"]) {
    if ((await page.locator("html").getAttribute("data-theme")) !== theme)
      await page.getByTestId("theme-toggle").click();
    await expect(page.locator("html")).toHaveAttribute("data-theme", theme);
    await page.mouse.move(1, 1);
    await page.evaluate(async () => {
      await Promise.allSettled(
        document
          .getAnimations()
          .filter((a) => a instanceof CSSTransition)
          .map((a) => a.finished),
      );
    });
    await expect(usage.locator("canvas")).toBeVisible();
    if (process.env.BIFROST_VPN_SCREENSHOTS)
      await page.screenshot({
        path:
          process.env.BIFROST_VPN_SCREENSHOTS +
          "/observability-" +
          theme +
          ".png",
      });
  }
  const group = async (name) =>
    usage
      .locator(".ant-segmented-item")
      .filter({ hasText: name })
      .first()
      .click();
  for (const [name, text, count] of [
    ["账号", "trojan/alice", 2],
    ["客户端 IP", "127.0.0.1", 2],
    ["目标网站或 IP", "localhost", 1],
    ["设备", "gateway-phone", 2],
  ]) {
    await group(name);
    const filter = usage.getByPlaceholder("筛选统计项");
    await filter.fill(text);
    const button = usage.getByRole("button", { name: text, exact: true });
    await expect(button).toBeVisible();
    await button.click();
    await expect(page.getByTestId("observation-scope")).toContainText(text);
    expect(new URL(page.url()).search).not.toContain(encodeURIComponent(text));
    await expect(rows).toHaveCount(count);
    if (count === 1) await expect(rows).toContainText("TCP");
    await page.getByText("返回流量分析", { exact: false }).click();
    await expect(filter).toHaveValue(text);
  }
  // The name column stays accessible even when the table scrolls.
  await page.setViewportSize({ width: 390, height: 710 });
  const scroller = page.locator(".settings-tabs > .ant-tabs-content-holder");
  const horizontal = usage.locator(".ant-table-content");
  const phone = usage.getByRole("button", {
    name: "gateway-phone",
    exact: true,
  });
  await phone.scrollIntoViewIfNeeded();
  await horizontal.evaluate((el) => {
    el.scrollLeft = 180;
  });
  await expect
    .poll(() => scroller.evaluate((el) => el.scrollTop))
    .toBeGreaterThan(40);
  await phone.click();
  await expect(rows).toHaveCount(2);
  await expect(rows.first()).toBeInViewport();
  if (process.env.BIFROST_VPN_SCREENSHOTS)
    await page.screenshot({
      path: process.env.BIFROST_VPN_SCREENSHOTS + "/network-narrow.png",
    });
  await rows.first().dblclick({ position: { x: 42, y: 10 } });
  await expect(page.getByTestId("traffic-detail-pane")).toBeVisible();
  await page.getByRole("button", { name: "返回连接列表" }).click();
  await expect(rows.first()).toBeInViewport();
  await page.getByText("返回流量分析", { exact: false }).click();
  await expect(phone).toBeVisible();
  await expect.poll(() => horizontal.evaluate((el) => el.scrollLeft)).toBe(180);
  await expect
    .poll(() => scroller.evaluate((el) => el.scrollTop))
    .toBeGreaterThan(40);
  await page.setViewportSize({ width: 1280, height: 900 });
  await page.route("**/_bifrost/api/metrics/usage", (route) => route.abort(), {
    times: 1,
  });
  await expect(page.getByTestId("usage-failure")).toBeVisible();
  await expect(usage.locator("tbody")).toContainText("gateway-phone");
  await expect(page.getByTestId("usage-failure")).toBeHidden();
  await tab("协议与应用").click();
  const breakdown = page.getByTestId("metrics-breakdown");
  for (const name of ["HTTP", "HTTPS", "隧道", "WS", "WSS", "H3", "SOCKS5"])
    await expect(
      breakdown.locator("tbody").getByText(name, { exact: true }),
    ).toBeVisible();
  for (const [label, path] of [
    ["应用", "apps"],
    ["代理主机", "hosts"],
  ]) {
    const ready = page.waitForResponse(
      (r) => r.url().includes("/api/metrics/" + path) && r.status() === 200,
    );
    await breakdown.getByText(label, { exact: true }).first().click();
    await ready;
  }
  await tab("运行状况").click();
  await expect(
    page.getByTestId("metrics-health").locator("canvas"),
  ).toHaveCount(2);
  await expect(page.getByTestId("metrics-health")).toContainText("保留记录");
  await page.getByTestId("observation-performance").click();
  await expect(
    page.getByTestId("settings-performance-super-mode"),
  ).toHaveAttribute("aria-checked", "true");
  await page.setViewportSize({ width: 2370, height: 970 });
  await page.goto("http://127.0.0.1:" + port + "/_bifrost/traffic");
  await expect(rows).toHaveCount(2);
  console.error(
    "PASS Settings observability, four Network scopes, refresh recovery, protocol/app/host tables, health charts",
  );
  const udp = page
    .getByTestId("toolbar-quick-filters")
    .getByText("UDP", { exact: true });
  await udp.click();
  await expect(rows).toHaveCount(1);
  await expect(rows).toContainText("UDP");
  await udp.click();
  await expect(rows).toHaveCount(2);

  const add = page.getByRole("button", { name: "添加筛选条件" });
  const filters = page.getByTestId("traffic-filter-row");
  for (const [key, value, miss, count] of [
    ["客户端 IP", "127.0.0.1", "127.0.0.2", 2],
    ["账号", "alice", "bob", 2],
    ["设备", "gateway-phone", "exit-phone", 2],
    ["主机", "localhost", "unrelated.test", 1],
    ["上行字节", "40", "41", 1],
    ["下行字节", "40", "41", 1],
  ]) {
    if (await filters.count())
      await filters.last().getByRole("button").last().click();
    else await add.click();
    const filter = filters.last();
    const combo = filter.getByRole("combobox").first();
    await combo.click();
    const list = await combo.getAttribute("aria-controls");
    await page
      .locator(".ant-select-dropdown")
      .filter({ has: page.locator('[id="' + list + '"]') })
      .getByText(key, { exact: true })
      .click();
    const input = filter.locator("input").last();
    await input.fill(miss);
    await input.press("Escape");
    await expect(rows).toHaveCount(0);
    await input.fill(value);
    await input.press("Escape");
    await expect(rows).toHaveCount(count);
  }
  await expect(rows).toContainText("TCP");
  await page.reload();
  await expect(rows).toHaveCount(1);
  await expect(field(rows, "device_name")).toHaveText("gateway-phone");
  await field(rows, "host").click();
  const summary = page.getByTestId("vpn-flow-summary");
  await expect(page.getByTestId("traffic-detail-header")).toContainText(
    "已关闭",
  );
  for (const text of [
    "alice",
    "gateway-phone",
    "tcp://localhost:",
    "127.0.0.1:",
  ])
    await expect(summary).toContainText(text);
  await expect(summary.getByText("40 B", { exact: true })).toHaveCount(2);
  if (process.env.BIFROST_VPN_SCREENSHOTS)
    await page.screenshot({
      path: process.env.BIFROST_VPN_SCREENSHOTS + "/filters.png",
    });
  console.error(
    "PASS Edge",
    browser.version(),
    "live rows, themes, TCP/UDP, six combined filters, reload and VPN detail",
  );
} finally {
  await browser.close();
}
