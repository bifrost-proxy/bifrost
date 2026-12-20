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
    await expect(rows).toHaveCount(2);
    if (process.env.BIFROST_VPN_SCREENSHOTS)
      await page.screenshot({
        path: process.env.BIFROST_VPN_SCREENSHOTS + "/" + theme + ".png",
      });
  }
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
