// Called by test_process_attribution.py, using a fresh Edge profile on macOS.
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const assert = require("node:assert/strict");
const { chromium } = require("../../web/node_modules/playwright");

async function verify(profile, port, out) {
  const proxy = "http://127.0.0.1:" + port;
  const root = proxy + "/_bifrost";
  const ctx = await chromium.launchPersistentContext(profile, {
    channel: "msedge",
    headless: false,
    chromiumSandbox: true,
    viewport: { width: 1340, height: 900 },
    locale: "en-US",
    proxy: { server: proxy, bypass: "127.0.0.1,localhost" },
    args: [
      "--no-first-run",
      "--disable-background-networking",
      "--disable-sync",
      "--no-default-browser-check",
    ],
  });
  const page = ctx.pages()[0] || (await ctx.newPage());
  page.setDefaultTimeout(10000);
  try {
    await ctx.route("**/*", (route) =>
      new URL(route.request().url()).origin === proxy
        ? route.continue()
        : route.abort(),
    );
    const ua = await page.evaluate(() => navigator.userAgent);
    assert.match(ua, /Edg\//);
    console.log("PASS Edge", ctx.browser().version());
    const capture = (name) =>
      page.screenshot({ path: path.join(out, name + ".png") });
    const state = async (saved, effective, source) => {
      let last;
      for (let i = 0; i < 50; i++) {
        const response = await ctx.request.get(
          root + "/api/config/performance",
        );
        const t = (await response.json()).traffic;
        last = [
          t.process_attribution,
          t.process_attribution_effective,
          t.process_attribution_source,
        ];
        if (last.join() === [saved, effective, source].join()) {
          console.log("PASS Edge settings", ...last);
          return;
        }
        await page.waitForTimeout(100);
      }
      assert.deepEqual(last, [saved, effective, source]);
    };
    const toggle = page.getByTestId("settings-process-attribution");
    const actual = page.getByTestId("settings-process-effective");
    async function preferences(saved, effective, source, name) {
      await page.goto(root + "/settings?tab=performance", {
        waitUntil: "domcontentloaded",
      });
      await toggle.waitFor();
      assert.equal(
        await toggle.getAttribute("aria-checked"),
        String(saved === "full"),
      );
      await state(saved, effective, source);
      const status = await actual.innerText();
      assert.match(status, source === "rule" ? /Rule|规则/ : /Settings|设置/);
      assert.match(status, effective === "full" ? /Full|记录进程/ : /TLS/);
      await capture(name);
    }
    async function change(saved, effective, source) {
      const response = page.waitForResponse(
        (r) =>
          r.url().endsWith("/api/config/performance") &&
          r.request().method() === "PUT",
      );
      await toggle.click();
      assert.equal((await response).status(), 200);
      await state(saved, effective, source);
    }
    const editor = page
      .getByTestId("rule-editor-container")
      .locator(".monaco-editor")
      .last();
    const openRules = async () => {
      await page.goto(root + "/rules?rule=Default", {
        waitUntil: "domcontentloaded",
      });
      await editor.waitFor();
      await editor
        .locator(".view-lines")
        .click({ position: { x: 18, y: 12 }, force: true });
    };
    const clear = async () => {
      await page.keyboard.press("Escape");
      await page.keyboard.press("Meta+a");
      await page.keyboard.press("Backspace");
    };
    const validation = (text) =>
      page.waitForResponse(
        (r) =>
          r.url().endsWith("/api/rules/validate") &&
          r.request().method() === "POST" &&
          r.request().postDataJSON().content.trim() === text,
      );
    async function input(text, valid) {
      await clear();
      const result = validation(text);
      await page.keyboard.insertText(text);
      const data = await (await result).json();
      assert.equal(data.errors.length === 0, valid, text);
      console.log("PASS Edge validation", text);
    }
    async function save(text) {
      await page.keyboard.press("Escape");
      await page.getByTestId("rule-save-button").click();
      for (let i = 0; i < 40; i++) {
        const current = await (
          await ctx.request.get(root + "/api/rules/Default")
        ).json();
        if (current.enabled && current.content.trim() === text) return;
        await page.waitForTimeout(100);
      }
      throw Error("Saved rule mismatch");
    }
    await page.emulateMedia({ colorScheme: "light" });
    await preferences("full", "full", "settings", "initial");
    await change("policy-only", "policy-only", "settings");
    for (const [theme, op, saved, mode] of [
      ["light", "enable", "policy-only", "full"],
      ["dark", "disable", "full", "policy-only"],
    ]) {
      await page.emulateMedia({ colorScheme: theme });
      await openRules();
      await input(op + "://", false);
      const rule = op + "://processInfo";
      await input("* " + rule, false);
      const savedRule = async () =>
        (await (await ctx.request.get(root + "/api/rules/Default")).json())
          .content;
      const prior = await savedRule();
      const rejected = page.waitForResponse(
        (r) =>
          r.url().endsWith("/api/rules/Default") &&
          r.request().method() === "PUT",
      );
      await page.getByTestId("rule-save-button").click();
      assert.equal((await rejected).status(), 422);
      assert.equal(await savedRule(), prior);
      const notice = page
        .locator(".ant-message-notice")
        .filter({ hasText: "E022" })
        .first();
      await notice.waitFor();
      assert.doesNotMatch(await notice.innerText(), /<pattern>/);
      await capture(theme + "-rejected");
      await page.mouse.move(200, 400);
      await notice.waitFor({ state: "hidden", timeout: 18000 });
      await state(saved, saved, "settings");
      console.log(
        "PASS Edge invalid save rejected without altering active rule",
      );
      await editor
        .locator(".view-lines")
        .click({ position: { x: 18, y: 12 }, force: true });
      await clear();
      await page.keyboard.type(op + "://pro", { delay: 70 });
      const option = page
        .locator(".suggest-widget .monaco-list-row:visible")
        .filter({ hasText: "processInfo" })
        .first();
      await option.waitFor();
      await capture(theme + "-completion");
      const checked = validation(rule);

      await page.keyboard.press("Enter");
      assert.deepEqual((await (await checked).json()).errors, []);
      await page.keyboard.press("Escape");
      await editor
        .locator(".view-line span")
        .filter({ hasText: "processInfo" })
        .last()
        .hover();
      await page
        .locator(".monaco-hover:visible")
        .filter({ hasText: "without a domain" })
        .first()
        .waitFor();
      await capture(theme + "-hover");
      await save(rule);
      await state(saved, mode, "rule");
      await preferences(saved, mode, "rule", theme + "-override");
      await change(mode, mode, "rule");
      await openRules();
      await editor
        .locator(".view-line")
        .filter({ hasText: "processInfo" })
        .first()
        .waitFor();
      const ordinary = "echo.test host://127.0.0.1";
      await input(ordinary, true);
      await save(ordinary);
      await state(mode, mode, "settings");
      await preferences(mode, mode, "settings", theme + "-restored");
    }
  } catch (error) {
    await page
      .screenshot({ path: path.join(out, "failure.png") })
      .catch(() => {});
    throw error;
  } finally {
    await ctx.close();
  }
}

const profile = fs.mkdtempSync(
  path.join(os.tmpdir(), "bifrost-e2e-attribution-"),
);
const out = process.argv[3];
fs.mkdirSync(out, { recursive: true });
verify(profile, process.argv[2], out)
  .catch((e) => {
    console.error(e);
    process.exitCode = 1;
  })
  .finally(() => fs.rmSync(profile, { recursive: true, force: true }));
