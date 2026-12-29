// Real manager + browser. All connection attempts use a closed loopback
// gateway and must fail before the adapter or host routes are touched.
const { chromium } = require("../../web/node_modules/@playwright/test");
const { spawn, execFileSync } = require("node:child_process");
const { gzipSync } = require("node:zlib");
const assert = require("node:assert/strict");
const { once } = require("node:events");
const fs = require("node:fs"),
  path = require("node:path");
const root = fs.mkdtempSync(path.resolve(".bifrost-e2e-manager-"));
// A previously elevated command may have left the proxy log directory unwritable.
fs.writeFileSync(path.join(root, "logs"), "unavailable");
const child = spawn(
  path.resolve(process.env.BIFROST_BIN || "target/debug/bifrost"),
  ["vpn", "manage"],
  {
    env: { ...process.env, BIFROST_DATA_DIR: root, BIFROST_DISABLE_TRAY: "1" },
  },
);
const config = {
  outbounds: [
    {
      type: "trojan",
      server: "127.0.0.1",
      server_port: 1,
      password: "test-only",
      tag: "gateway",
      tls: { enabled: true, server_name: "localhost" },
    },
  ],
};
async function main() {
  let browser;
  try {
    const [data] = await once(child.stdout, "data");
    const url = data.toString().trim();
    assert.match(url, /^http:\/\/127\.0\.0\.1:\d+\/#/);
    browser = await chromium.launch();
    const page = await browser.newPage();
    page.setDefaultTimeout(8000);
    const errors = [];
    page.on("pageerror", (e) => errors.push(e.message));
    await page.goto(url);
    const $ = (s) => page.locator("#" + s);
    await page.waitForFunction(
      () => document.querySelector("#badge").textContent === "未连接",
    );
    assert.equal(
      (await page.request.post(new URL("/state", url).href)).status(),
      403,
    );
    const upload = async (name, c) => {
      await $("file").setInputFiles({
        name: name + ".json",
        mimeType: "application/json",
        buffer: Buffer.from(JSON.stringify(c)),
      });
    };
    await upload("unsafe", { ...config, script: "unsupported" });
    await $("error").waitFor({ state: "visible" });
    assert.equal(
      (await page.request.post(new URL("/setup", url).href)).status(),
      403,
    );
    page.once("dialog", (d) => d.dismiss());
    await $("setup").click();
    await $("cancel").click();
    const drop = async (files) => {
      await page.evaluate((files) => {
        const dt = new DataTransfer();
        for (const [name, bytes] of files)
          dt.items.add(
            new File(
              [Uint8Array.from(atob(bytes), (c) => c.charCodeAt(0))],
              name,
            ),
          );
        const area = document.getElementById("drop");
        for (const type of ["dragover", "drop"])
          area.dispatchEvent(
            new DragEvent(type, {
              bubbles: true,
              cancelable: true,
              dataTransfer: dt,
            }),
          );
      }, files);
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
    ]).toString("base64");
    await drop([["bad.txt", bpf]]);
    assert.match(await $("error").textContent(), /json/);
    await drop([
      ["a.bpf", bpf],
      ["b.bpf", bpf],
    ]);
    assert.match(await $("error").textContent(), /一个/);
    await upload("studio", config);
    await page.waitForFunction(
      () => document.querySelector("#profile").value === "studio",
    );
    await drop([["studio.bpf", bpf]]);
    await $("retry").waitFor({ state: "visible" });
    assert.match(await $("error").textContent(), /同名/);
    assert.deepEqual(
      fs.readFileSync(path.join(root, "vpn", "profile-studio.bpf")),
      raw,
    );
    await $("name").fill("second");
    await $("import").click();
    await page.waitForFunction(
      () => document.querySelector("#profile").value === "second",
    );
    assert.deepEqual(
      fs.readFileSync(path.join(root, "vpn", "profile-second.bpf")),
      Buffer.from(bpf, "base64"),
    );
    const cli = (...args) =>
      execFileSync(child.spawnfile, ["vpn", ...args], {
        env: {
          ...process.env,
          BIFROST_DATA_DIR: root,
          BIFROST_DISABLE_TRAY: "1",
        },
        encoding: "utf8",
        timeout: 15000,
      });
    assert.equal(JSON.parse(cli("list")).length, 2);
    cli("remove", "second");
    await page.waitForFunction(
      () => document.querySelector("#profile").options.length === 1,
    );
    await $("mode").selectOption("smart");
    await $("direct").fill("192.0.2.0/24");
    await $("save").click();
    await page.waitForFunction(
      () => document.querySelector("#notice").textContent === "设置已保存",
    );
    await page.reload();
    await page.waitForFunction(
      () => document.querySelector("#direct").value === "192.0.2.0/24",
    );
    assert.equal(await $("mode").inputValue(), "smart");
    assert(!(await page.content()).includes("test-only"));
    assert.equal(JSON.parse(cli("state")).selection.mode, "smart");
    for (const theme of ["light", "dark"]) {
      await page.emulateMedia({ colorScheme: theme });
      await page.setViewportSize({
        width: theme === "dark" ? 390 : 1170,
        height: 860,
      });
      assert(
        await page.evaluate(() => document.body.scrollWidth <= innerWidth),
      );
    }
    await $("connect").click();
    await $("failure").waitFor({ state: "visible" });
    await $("remove").waitFor({ state: "visible" });
    page.once("dialog", (d) => d.accept());
    await $("remove").click();
    await page.waitForFunction(
      () => document.querySelector("#profile").options.length === 0,
    );
    assert.equal(
      fs.existsSync(path.join(root, "vpn", "profile-studio.bpf")),
      false,
    );
    await $("immediate").check();
    await drop([["autostart.bpf", bpf]]);
    await page.waitForFunction(() =>
      document.querySelector("#notice").textContent.includes("连接请求"),
    );
    await $("failure").waitFor({ state: "visible" });
    assert.equal(JSON.parse(cli("state")).selection.profile, "autostart");
    assert.equal(JSON.parse(cli("state")).selection.mode, "profile");
    cli("remove", "autostart");
    const file = path.join(root, "file.json");
    fs.writeFileSync(file, raw);
    cli("import", file, "--name", "new");
    cli("save", "new", "--auto", "--mode", "smart", "--direct", "192.0.2.0/24");
    assert.equal(JSON.parse(cli("state")).selection.auto, true);
    cli("save", "new", "--mode", "profile");
    cli("start");
    await page.waitForFunction(
      () => document.querySelector("#profile").value === "new",
    );
    await $("failure").waitFor({ state: "visible" });
    cli("remove", "new");
    assert.equal(JSON.parse(cli("list")).length, 0);
    assert.deepEqual(errors, []);
    console.log(
      "PASS manager auth, unsupported input, upload, routing, persistent save, light/dark layouts, gateway failure, removal",
    );
  } finally {
    await browser?.close();
    if (child.exitCode === null) {
      child.kill("SIGINT");
      await once(child, "exit");
    }
    fs.rmSync(root, { recursive: true, force: true });
  }
}
main().catch((e) => {
  console.error(e.message.replace(/#[a-f0-9-]{36}/g, "#..."));
  process.exitCode = 1;
});
