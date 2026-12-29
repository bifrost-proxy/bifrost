// Used by test_vpn_chains.py with a real foreground client on an in-memory link.
const { chromium, expect } = require("../../web/node_modules/@playwright/test");

async function verify() {
  const [, , port, index] = process.argv;
  const browser = await chromium.launch();
  try {
    const page = await browser.newPage({ locale: "zh-CN" });
    page.setDefaultTimeout(10000);
    await page.addLocatorHandler(
      page.getByRole("dialog").filter({ hasText: /Bifrost CA/ }),
      (dialog) =>
        dialog.getByRole("button", { name: /暂\s*不|Not now/ }).click(),
    );
    await page.goto("http://127.0.0.1:" + port + "/_bifrost/toolbox");
    await page.getByTestId("toolbox-card-vpn-client").click();
    const panel = page.getByTestId("vpn-client-page");
    const revision = (version) =>
      expect(panel).toContainText("v" + version + " ·", { timeout: 10000 });
    await revision(5);
    await expect(panel).toContainText("命令行启动");
    await expect(page.getByTestId("vpn-profile")).toHaveCount(0);
    await panel.getByRole("button", { name: "立即刷新" }).click();
    await revision(6);
    await panel
      .locator(".ant-collapse-header")
      .filter({ hasText: /^规则\s*·/ })
      .click();
    const toggle = panel.getByRole("switch", {
      name: "set_rule " + index,
      exact: true,
    });
    for (const version of [7, 8]) {
      await toggle.click();
      await page.locator(".ant-popconfirm:visible .ant-btn-primary").click();
      await revision(version);
      await expect(toggle).toHaveAttribute(
        "aria-checked",
        String(version === 8),
      );
    }
    console.log("PASS CLI foreground policy, browser refresh and rule toggles");
  } finally {
    await browser.close();
  }
}

verify().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
