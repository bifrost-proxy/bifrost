// Exercise the embedded desktop panel through an authenticated loopback fixture.
import { createRequire } from "node:module";
import { spawn } from "node:child_process";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import assert from "node:assert/strict";
import { once } from "node:events";
import { setTimeout as delay } from "node:timers/promises";

const { chromium } = createRequire(
  new URL("../../web/package.json", import.meta.url),
)("@playwright/test");
const dir = await mkdtemp(join(tmpdir(), "bf-native-ui-"));
const browser = await chromium.launch();
const fixture = spawn(
  "cargo",
  ["test", "-p", "bifrost-vpn", "--lib", "browser_fixture", "--", "--ignored"],
  {
    env: { ...process.env, BIFROST_VPN_UI_FIXTURE: dir },
    stdio: "inherit",
  },
);
const exit = once(fixture, "exit");
try {
  const filename = join(dir, "vpn", "session.json");
  let state;
  for (let i = 0; i < 600 && fixture.exitCode === null; i++) {
    try {
      state = JSON.parse(await readFile(filename, "utf8"));
      break;
    } catch {
      await delay(200);
    }
  }
  assert.ok(state, "Private VPN control socket did not start");
  const local = "http://127.0.0.1:" + state.port;
  const headers = { Authorization: "Bearer " + state.token };
  assert.equal((await fetch(local + "/status")).status, 403);
  assert.equal(
    (
      await fetch(local + "/disconnect", {
        method: "POST",
        headers: { ...headers, Origin: "https://invalid.example" },
      })
    ).status,
    403,
  );
  const status = async () =>
    await (await fetch(local + "/status", { headers })).json();
  for (const [colorScheme, locale, width] of [
    ["light", "en-US", 1152],
    ["dark", "zh-CN", 390],
  ]) {
    const page = await browser.newPage({
      colorScheme,
      locale,
      viewport: { width, height: 800 },
    });
    page.setDefaultTimeout(9500);
    const errors = [];
    page.on("pageerror", (e) => errors.push(e.message));
    await page.goto(local + "/#" + state.token);
    await page.getByText("10.77.0.212:7455", { exact: true }).waitFor();
    assert.match(await page.locator("#peers").innerText(), /10\.77\.0\.213/);
    assert.match(await page.locator("#full").innerText(), /10\.77\.0\.212$/);
    assert.equal(new URL(page.url()).hash, "");
    assert.equal(await page.locator("#ip").innerText(), "10.77.0.211");
    assert.equal(
      await page.locator("#state").innerText(),
      locale === "zh-CN" ? "已连接" : "Connected",
    );
    assert.ok(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth,
      ),
    );
    if (process.env.BIFROST_VPN_SCREENSHOTS)
      await page.screenshot({
        path: join(process.env.BIFROST_VPN_SCREENSHOTS, colorScheme + ".png"),
      });
    if (locale === "en-US") {
      await page.locator("#refresh").click();
      for (let i = 0; i < 50 && (await status()).reconnects === 0; i++)
        await delay(100);
      assert.equal((await status()).reconnects, 1);
    } else {
      page.once("dialog", (dialog) => dialog.accept());
      await page.locator("#stop").click();
      await page.getByText("连接已断开 · 请从命令行重新打开").waitFor();
    }
    assert.deepEqual(errors, []);
    await page.close();
  }
  assert.equal((await exit)[0], 0);
  await assert.rejects(readFile(filename), { code: "ENOENT" });
  console.log("PASS authenticated local panel, light/dark, controls, cleanup");
} finally {
  if (fixture.exitCode === null) fixture.kill();
  await browser.close();
  await rm(dir, { recursive: true, force: true });
}
