// Driven by test_quic_web_health.py with a temporary Bifrost instance.
import { chromium, expect } from "@playwright/test";

const port = Number(process.argv[2]);
const mode = process.argv[3];
if (
  !Number.isInteger(port) ||
  port < 1 ||
  port > 65535 ||
  port === 9900 ||
  !["enabled", "missing", "blocked"].includes(mode)
)
  throw new Error("Use the isolated loopback fixture");
const base = "http://127.0.0.1:" + port;
const browser = await chromium.launch({
  executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH,
  args: ["--no-proxy-server", "--disable-background-networking"],
});
try {
  const zh = mode === "missing";
  const blocked = mode === "blocked";
  const locale = zh ? "zh-CN" : "en";
  const page = await browser.newPage({
    locale,
    viewport: { width: 1440, height: 940 },
    serviceWorkers: "block",
  });
  page.setDefaultTimeout(9000);
  await page.addInitScript((locale) => {
    localStorage.setItem(
      "bifrost-locale",
      JSON.stringify({ state: { locale }, version: 0 }),
    );
  }, locale);
  const dialog = page.getByRole("dialog", { name: /^Install Bifrost CA/ });
  await page.addLocatorHandler(dialog, async () => {
    await dialog.getByRole("button", { name: "Not now" }).click();
  });
  const requests = [];
  await page.route("**/*", (route) => {
    const req = route.request();
    const url = new URL(req.url());
    if (url.origin !== base) return route.abort();
    if (url.pathname.endsWith("/config/vpn/quic/diagnose"))
      requests.push([req.method(), req.postDataJSON()]);
    return route.continue();
  });
  await page.goto(base + "/_bifrost/settings?tab=proxy");
  const card = page.getByTestId("protocol-listeners");
  const button = { name: zh ? "运行诊断" : "Run check" };
  await expect(card.getByRole("button", button)).toHaveCount(2);
  const refresh = page.waitForResponse((r) =>
    r.url().endsWith("/config/vpn/listeners"),
  );
  await card.getByRole("button", { name: zh ? "刷新" : "Refresh" }).click();
  await refresh;
  expect(requests).toEqual([]);
  const panel = page.getByRole("dialog").getByTestId("quic-diagnostics");
  for (const [theme, label, protocol] of [
    ["light", "Hysteria 2", "hysteria2"],
    ["dark", "TUIC", "tuic"],
  ]) {
    if ((await page.locator("html").getAttribute("data-theme")) !== theme)
      await page.getByTestId("theme-toggle").click();
    await expect(page.locator("html")).toHaveAttribute("data-theme", theme);
    const row = card.getByRole("row").filter({ hasText: label });
    await row.getByRole("button", button).click();
    await expect(panel).toContainText(zh ? "诊断时间" : "Checked at", {
      timeout: 14000,
    });
    expect(requests.shift()).toEqual(["POST", { protocol }]);
    await expect(panel).toContainText(zh ? "其他设备" : "other devices");
    await expect(panel.getByRole("row")).toHaveCount(6);
    await expect(
      panel.getByText(zh ? "监听中" : "Listening", { exact: true }),
    ).toHaveCount(1);
    await expect(panel.getByText(zh ? /^通过 ·/ : /^Passed ·/)).toHaveCount(
      zh ? 2 : blocked ? 3 : 5,
    );
    if (blocked) {
      const tcp = panel.getByRole("row").filter({ hasText: "TCP echo" });
      const udp = panel.getByRole("row").filter({ hasText: "UDP echo" });
      await expect(tcp).toContainText("Failed");
      await expect(udp).toContainText("No reply · cause unknown");
    }
    await expect(
      panel.getByText(zh ? "未知" : "Unknown", { exact: true }),
    ).toHaveCount(zh ? 3 : 0);
    if (zh)
      await expect(panel).toContainText(
        "BIFROST_" + protocol.toUpperCase() + "_PROBE_USER",
      );
    if (process.env.BIFROST_QUIC_SHOTS)
      await page.screenshot({
        path:
          process.env.BIFROST_QUIC_SHOTS + "/" + mode + "-" + theme + ".png",
        animations: "disabled",
      });
    await page
      .getByRole("button", { name: zh ? "重新诊断" : "Check again" })
      .click();
    await expect(panel).toContainText(zh ? "请等待五秒" : "Wait five seconds");
    expect(requests.shift()).toEqual(["POST", { protocol }]);
    await expect(panel.getByText(zh ? /^通过 ·/ : /^Passed ·/)).toHaveCount(0);
    await expect(panel.getByText(/Failed|No reply/)).toHaveCount(0);
    await page.keyboard.press("Escape");
    await expect(panel).toBeHidden();
    console.log(
      "PASS",
      label,
      theme,
      mode,
      "manual diagnostics, scope, evidence and cooldown",
    );
  }
  expect(requests).toEqual([]);
} catch (e) {
  const page = browser.contexts()[0]?.pages()[0];
  if (page && process.env.BIFROST_QUIC_SHOTS)
    await page.screenshot({
      path: process.env.BIFROST_QUIC_SHOTS + "/failed.png",
    });
  throw e;
} finally {
  await browser.close();
}
