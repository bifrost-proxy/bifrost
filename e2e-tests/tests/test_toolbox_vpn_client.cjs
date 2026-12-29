// Real embedded WebUI, personal store and CLI. Closed loopback gateway only.
// Never authorize a system service or connect an actual adapter on the host.
const { chromium, expect } = require("../../web/node_modules/@playwright/test");
const { spawn, execFileSync } = require("node:child_process");
const { once } = require("node:events");
const fs = require("node:fs"),
  net = require("node:net"),
  path = require("node:path"),
  assert = require("node:assert/strict");
const { gzipSync } = require("node:zlib");
const root = fs.mkdtempSync(path.resolve(".bifrost-e2e-toolbox-vpn-"));
const exe = path.resolve(process.env.BIFROST_BIN || "target/debug/bifrost");
const env = {
  ...process.env,
  BIFROST_DATA_DIR: root,
  BIFROST_DISABLE_TRAY: "1",
  BIFROST_SYSTEM_PROXY_DISABLE_LAUNCHD_INSTALL: "1",
  BIFROST_SYSTEM_PROXY_DISABLE_LIFECYCLE_HELPER: "1",
  BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT: "1",
};
const cli = (...args) =>
  execFileSync(exe, ["vpn", ...args], {
    env,
    timeout: 20000,
    encoding: "utf8",
  });
const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
// Serve only the privileged manager boundary. Core, both pages and the
// background polling loop are real. No proxy settings or routes are changed.
async function verifyVpnFlows(page, base) {
  const token = require("node:crypto").randomUUID();
  const row = {
    id: "fixture-flow",
    source: "10.77.0.2:30100",
    target: "192.0.2.42:443",
    host: "vpn-observe.example",
    network: "TCP",
    route: "hysteria2",
    up: 1024,
    down: 2048,
    open: true,
    elapsed_ms: 500,
  };
  let polls = 0;
  const server = require("node:http")
    .createServer((req, res) => {
      if (
        req.method !== "POST" ||
        req.url !== "/flows" ||
        req.headers.authorization !== "Bearer " + token
      ) {
        res.writeHead(403).end();
        return;
      }
      polls++;
      res.setHeader("Content-Type", "application/json");
      res.end(
        JSON.stringify(
          polls > 3
            ? []
            : [{ ...row, open: polls < 3, down: polls === 3 ? 4096 : 2048 }],
        ),
      );
    })
    .listen(0, "127.0.0.1");
  await once(server, "listening");
  const dir = path.join(root, "vpn");
  const endpoint = path.join(dir, "manager.json");
  try {
    fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
    fs.writeFileSync(
      endpoint,
      JSON.stringify({ port: server.address().port, token }),
      { flag: "wx", mode: 0o600 },
    );
    await expect
      .poll(() => polls, { timeout: 12000 })
      .toBeGreaterThanOrEqual(4);
    const items = async () =>
      (
        await (
          await fetch(base + "api/metrics/hosts?include_summary=true")
        ).json()
      ).items;
    const hosts = (await items()).filter((x) => x.host === row.host);
    assert.equal(hosts.length, 1);
    assert.deepEqual(
      [
        hosts[0].requests,
        hosts[0].bytes_sent,
        hosts[0].bytes_received,
        hosts[0].hysteria2_requests,
      ],
      [1, 1024, 4096, 1],
    );
    await page.goto(base + "traffic");
    await page.getByText(row.host, { exact: false }).first().waitFor();
    if (process.env.BIFROST_TOOLBOX_SHOTS)
      await page.screenshot({
        path: path.join(process.env.BIFROST_TOOLBOX_SHOTS, "vpn-network.png"),
      });
    await page.goto(base + "observe?view=breakdown");
    const panel = page.getByTestId("metrics-breakdown");
    await panel.getByText(/^(Applications|应用)$/).click();
    await expect(panel).toContainText("Bifrost VPN · hysteria2");
    await panel.getByText(/^(Proxy hosts|代理主机)$/).click();
    await expect(panel).toContainText(row.host);
    if (process.env.BIFROST_TOOLBOX_SHOTS)
      await page.screenshot({
        path: path.join(process.env.BIFROST_TOOLBOX_SHOTS, "vpn-observe.png"),
      });
    console.log(
      "PASS VPN flow visible outside Toolbox, cumulative bytes counted once",
    );
  } finally {
    fs.rmSync(endpoint, { force: true });
    server.close();
  }
}
async function main() {
  let browser, child, page;
  try {
    const socket = net.createServer().listen(0, "127.0.0.1");
    await once(socket, "listening");
    const port = String(socket.address().port);
    await new Promise((resolve) => socket.close(resolve));
    const base = "http://127.0.0.1:" + port + "/_bifrost/";
    child = spawn(
      exe,
      [
        "-H",
        "127.0.0.1",
        "-p",
        port,
        "start",
        "--access-mode",
        "local_only",
        "--no-system-proxy",
        "--skip-cert-check",
        "--no-intercept",
      ],
      { env, stdio: "ignore" },
    );
    for (let i = 0; i < 160; i++) {
      if (child.exitCode !== null) throw Error("Core stopped");
      if (
        await fetch(base + "api/auth/status")
          .then((r) => r.ok)
          .catch(() => false)
      )
        break;
      await wait(250);
    }
    assert.equal(
      (await fetch(base + "api/config/vpn").then((r) => r.json())).mode,
      null,
    );
    browser = await chromium.launch();
    page = await browser.newPage({ viewport: { width: 1240, height: 850 } });
    page.setDefaultTimeout(12000);
    const id = (name) => page.getByTestId(name);
    const errors = [];
    page.on("pageerror", (err) => errors.push(err.message));
    await page.addLocatorHandler(
      page.getByRole("dialog").filter({ hasText: /Bifrost CA/ }),
      async (dialog) => {
        await dialog.getByRole("button", { name: /暂\s*不|Not now/ }).click();
      },
    );
    await verifyVpnFlows(page, base);
    await page.goto(base + "toolbox");
    await id("toolbox-card-vpn-client").waitFor();
    await expect(id("toolbox-card-policy")).toHaveAttribute(
      "href",
      /\/policy$/,
    );
    if (process.env.BIFROST_TOOLBOX_SHOTS) {
      await id("toolbox-card-vpn-client").hover();
      await wait(400);
      await page.screenshot({
        path: path.join(process.env.BIFROST_TOOLBOX_SHOTS, "toolbox.png"),
      });
    }
    await id("toolbox-card-vpn-client").click();
    await id("vpn-drop").waitFor();
    await expect(page).toHaveURL(/\/vpn-client$/);
    assert.equal(fs.existsSync(path.join(root, "vpn", "manager.json")), false);
    const config = {
      outbounds: [
        {
          type: "trojan",
          tag: "gateway",
          server: "127.0.0.1",
          server_port: 1,
          password: "fixture-only",
          tls: { enabled: true, server_name: "localhost" },
        },
      ],
    };
    const raw = Buffer.from(JSON.stringify(config));
    const bpf = Buffer.concat([
      Buffer.from([3, 1]),
      gzipSync(
        Buffer.concat([
          Buffer.from([
            1,
            88,
            0,
            0,
            0,
            0,
            128 | (raw.length & 127),
            raw.length >> 7,
          ]),
          raw,
        ]),
      ),
    ]);
    const upload = (buffer) =>
      id("vpn-file").setInputFiles({
        name: "studio.json",
        mimeType: "application/json",
        buffer,
      });
    await upload(Buffer.from("{}"));
    await id("vpn-retry").waitFor();
    assert.deepEqual(JSON.parse(cli("list")), []);
    await upload(raw);
    await id("vpn-save").waitFor();
    await id("vpn-drop").evaluate((el, data) => {
      const transfer = new DataTransfer();
      transfer.items.add(new File([Uint8Array.from(data)], "studio.bpf"));
      el.dispatchEvent(
        new DragEvent("drop", {
          dataTransfer: transfer,
          bubbles: true,
          cancelable: true,
        }),
      );
    }, Array.from(bpf));
    await id("vpn-name").fill("travel");
    await id("vpn-retry").click();
    await expect(id("vpn-profile")).toContainText("travel");
    assert.deepEqual(
      fs.readFileSync(path.join(root, "vpn", "profile-travel.bpf")),
      bpf,
    );
    assert.deepEqual(
      fs.readFileSync(path.join(root, "vpn", "profile-studio.bpf")),
      raw,
    );
    await id("vpn-save").click();
    await expect
      .poll(() => JSON.parse(cli("state")).selection?.profile)
      .toBe("travel");
    cli("save", "studio", "--mode", "smart", "--direct", "192.0.2.0/24");
    await expect(page.locator("#vpn-direct")).toHaveValue("192.0.2.0/24", {
      timeout: 8000,
    });
    assert(!JSON.stringify(JSON.parse(cli("state"))).includes("fixture-only"));
    await page.locator("#vpn-direct").fill("198.51.100.0/24");
    await id("vpn-save").click();
    await expect
      .poll(() => JSON.parse(cli("state")).selection?.direct)
      .toEqual(["198.51.100.0/24"]);
    await page.reload();
    await expect(page.locator("#vpn-direct")).toHaveValue("198.51.100.0/24", {
      timeout: 12000,
    });
    await id("vpn-setup").click();
    await page.locator(".ant-popconfirm:visible .ant-btn").first().click();
    await page.locator(".ant-popconfirm:visible").waitFor({ state: "hidden" });
    assert.equal(fs.existsSync(path.join(root, "vpn", "manager.json")), false);
    await id("vpn-connect").click();
    await page.locator(".ant-popconfirm:visible .ant-btn-primary").click();
    await page.locator(".ant-popconfirm:visible").waitFor({ state: "hidden" });
    await expect
      .poll(() => Boolean(JSON.parse(cli("state")).error), { timeout: 16000 })
      .toBe(true);
    assert.equal(JSON.parse(cli("state")).running, false);
    await id("vpn-connection-error").waitFor();
    await id("vpn-remove").click();
    await page.locator(".ant-popconfirm:visible .ant-btn-primary").click();
    await page.locator(".ant-popconfirm:visible").waitFor({ state: "hidden" });
    await expect(id("vpn-profile")).toContainText("travel");
    await expect(id("vpn-connection-error")).toHaveCount(0);
    const screenshots = process.env.BIFROST_TOOLBOX_SHOTS;
    for (const [width, colorScheme] of [
      [1240, "light"],
      [390, "dark"],
    ]) {
      await page.emulateMedia({ colorScheme });
      await page.setViewportSize({ width, height: 850 });
      await wait(500);
      assert(
        await page.evaluate(
          () => document.documentElement.scrollWidth <= innerWidth,
        ),
      );
      if (screenshots)
        await page.screenshot({
          path: path.join(screenshots, "vpn-" + width + ".png"),
        });
    }
    // Model the OS boundary only. Never elevate the host running this test.
    await page.setViewportSize({ width: 1240, height: 850 });
    const personal = JSON.parse(cli("state"));
    assert.equal(personal.profiles[0].name, "travel");
    const settings = {
      profile: "travel",
      mode: "global",
      auto: false,
      outbound_only: false,
      direct: [],
      listen_tcp: [],
      listen_udp: [],
    };
    const writes = [];
    let state = {
      ...personal,
      system: false,
      selection: settings,
      profiles: [{ ...personal.profiles[0], settings }],
      error: "VPN service required",
    };
    await page.route("**/api/vpn-client", async (route) => {
      const op = route.request().postDataJSON();
      if (op.action === "state") return route.fulfill({ json: state });
      writes.push(op);
      if (op.action === "setup") {
        state = {
          ...state,
          system: true,
          error: null,
          running: true,
          selection: op.settings,
          status: {
            state: "connected",
            interface: "utun42",
            ip: "10.77.0.2",
            handshake_age_seconds: 1,
            private_dns: true,
            tx_bytes: 2048,
            rx_bytes: 4096,
          },
        };
      }
      return route.fulfill({ json: { ok: true } });
    });
    await page.reload();
    await id("vpn-connection-error").waitFor();
    await expect(id("vpn-setup")).toHaveCount(0);
    await page.locator("form input[type=checkbox]").check();
    await id("vpn-connect").click();
    await expect(page.locator(".ant-popconfirm:visible")).toContainText(
      "travel",
    );
    await page.locator(".ant-popconfirm:visible .ant-btn-primary").click();
    await expect(id("vpn-client-page")).toContainText("utun42");
    await expect(id("vpn-personal")).toBeDisabled();
    await page.reload();
    await expect(id("vpn-client-page")).toContainText("utun42");
    await expect(id("vpn-setup")).toHaveCount(0);
    await expect(page).toHaveURL(/\/vpn-client$/);
    assert.equal(page.context().pages().length, 1);
    assert.deepEqual(writes, [
      {
        action: "setup",
        system: false,
        connect: true,
        settings: { ...settings, auto: true },
      },
    ]);
    state = { system: true, offline: true, running: false, profiles: [] };
    await page.reload();
    await id("vpn-setup").waitFor();
    await expect(id("vpn-drop")).toHaveCount(0);
    await expect(id("vpn-save")).toHaveCount(0);
    assert.equal(writes.length, 1);
    await id("toolbox-back-link").click();
    await id("toolbox-card-vpn-client").waitFor();
    await id("toolbox-card-policy").click();
    await expect(page).toHaveURL(/\/policy$/);
    await page.setViewportSize({ width: 1400, height: 900 });
    await page
      .getByText(/^(Devices & Accounts|设备与账号)$/)
      .first()
      .click();
    await id("accounts-subtab-switch")
      .getByText(/Fetch & Gateway Evidence|拉取与观测证据/)
      .click();
    const sync = id("profile-sync-default");
    await sync.locator(".ant-select").first().click();
    await page
      .locator(".ant-select-item-option")
      .filter({ hasText: /Full profile|全量配置/ })
      .click();
    const period = sync.getByRole("spinbutton").first();
    await period.fill("120");
    await period.press("Tab");
    for (const [width, colorScheme] of [
      [1400, "light"],
      [390, "dark"],
    ]) {
      await page.emulateMedia({ colorScheme });
      await page.setViewportSize({ width, height: 900 });
      await sync.scrollIntoViewIfNeeded();
      await wait(350);
      assert(await sync.evaluate((el) => el.scrollWidth <= el.clientWidth + 1));
      if (screenshots)
        await sync.screenshot({
          path: path.join(screenshots, "sync-" + width + ".png"),
        });
    }
    await page.setViewportSize({ width: 1400, height: 900 });
    await page
      .getByRole("button", { name: /^(Publish Global Policy|发布全局策略)$/ })
      .click();
    await page
      .getByRole("button", { name: /Confirm Publish Global|确认发布全局策略/ })
      .click();
    await expect
      .poll(
        async () =>
          (await fetch(base + "api/policy").then((r) => r.json())).document
            .profile_sync,
      )
      .toMatchObject({ mode: "full", interval_seconds: 120 });
    console.log("PASS VPN profile sync publication and light/dark layouts");
    assert.deepEqual(errors, []);
    console.log(
      "PASS regular proxy, separate Toolbox route, pick/drop, duplicate retry, CLI sync, save/reload, canceled setup, gateway failure, removal, light and dark/mobile, inline service continuation and offline state",
    );
  } catch (error) {
    if (page && process.env.BIFROST_TOOLBOX_SHOTS)
      await page.screenshot({
        path: path.join(process.env.BIFROST_TOOLBOX_SHOTS, "vpn-failure.png"),
      });
    throw error;
  } finally {
    if (browser) await browser.close();
    if (child && child.exitCode === null) {
      child.kill("SIGTERM");
      await Promise.race([once(child, "exit"), wait(4000)]);
      if (child.exitCode === null && child.signalCode === null)
        child.kill("SIGKILL");
    }
    fs.rmSync(root, { recursive: true, force: true });
  }
}
main().catch((error) => {
  console.error(error.stack);
  process.exitCode = 1;
});
