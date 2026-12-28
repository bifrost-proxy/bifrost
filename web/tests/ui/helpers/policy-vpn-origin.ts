import { spawn } from "node:child_process";
import { createWriteStream } from "node:fs";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { expect, type Page } from "@playwright/test";
import { findFreePort } from "./test-env";

export async function closeActiveDrawer(page: Page) {
  await page.locator(".ant-drawer-close").last().click();
  await expect(page.locator(".ant-drawer-body:visible")).toHaveCount(0);
}

export async function openBuiltFrontendVpnOrigin(
  page: Page,
  privateNetwork = false,
): Promise<{
  origin: string;
  close: () => Promise<void>;
}> {
  if (!privateNetwork && process.env.BIFROST_UI_TEST_VPN === "1") {
    return { origin: "", close: async () => {} };
  }

  const currentFile = fileURLToPath(import.meta.url);
  const repoRoot = path.resolve(path.dirname(currentFile), "../../../..");
  const binName = process.platform === "win32" ? "bifrost.exe" : "bifrost";
  const binPath = process.env.BIFROST_UI_TEST_PREBUILT_BINARY
    ? path.resolve(repoRoot, process.env.BIFROST_UI_TEST_PREBUILT_BINARY)
    : path.join(
        process.env.BIFROST_UI_TEST_TARGET_DIR ||
          path.join(repoRoot, ".bifrost-ui-target"),
        "debug",
        binName,
      );

  const used = new Set<number>([
    9900,
    Number(process.env.BIFROST_UI_TEST_PORT || 0),
    Number(process.env.WEB_PORT || 0),
  ]);
  const nextPort = async () => {
    let port = await findFreePort();
    while (used.has(port)) {
      port = await findFreePort();
    }
    used.add(port);
    return port;
  };

  const adminPort = await nextPort();
  const listenerArgs = ["--vpn", "--vpn-bind", "127.0.0.1"];
  for (const option of [
    "--https",
    "--ss-port",
    "--trojan-port",
    "--hysteria2-port",
    "--tuic-port",
    "--wireguard-port",
  ]) {
    listenerArgs.push(option, String(await nextPort()));
  }

  const runtimeDir = await fs.mkdtemp(
    path.join(os.tmpdir(), "bifrost-ui-policy-vpn-"),
  );
  const dataDir = path.join(runtimeDir, "data");
  const logPath = path.join(runtimeDir, "backend.log");
  await fs.mkdir(dataDir, { recursive: true });
  const logStream = createWriteStream(logPath, { flags: "a" });

  const child = spawn(
    binPath,
    [
      "start",
      "--host",
      "127.0.0.1",
      "-p",
      String(adminPort),
      "--unsafe-ssl",
      "--no-system-proxy",
      "--skip-cert-check",
      "--access-mode",
      "allow_all",
      ...listenerArgs,
    ],
    {
      cwd: repoRoot,
      env: {
        ...process.env,
        ...(privateNetwork
          ? {
              BIFROST_WIREGUARD_PRIVATE_NETWORK_ACL: JSON.stringify({
                rules: [],
              }),
            }
          : {}),
        BIFROST_DATA_DIR: dataDir,
        BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT: "1",
        BIFROST_DISABLE_TRAY: "1",
      },
      stdio: ["ignore", "pipe", "pipe"],
    },
  );
  child.stdout?.pipe(logStream);
  child.stderr?.pipe(logStream);

  const close = async () => {
    if (child.exitCode === null) {
      await new Promise<void>((resolve) => {
        const timer = setTimeout(() => {
          if (child.exitCode === null) child.kill("SIGKILL");
        }, 5000);
        child.once("close", () => {
          clearTimeout(timer);
          resolve();
        });
        child.kill("SIGTERM");
      });
    }
    child.stdout?.unpipe(logStream);
    child.stderr?.unpipe(logStream);
    await new Promise<void>((resolve) => logStream.end(resolve));
    await fs.rm(runtimeDir, { recursive: true, force: true });
  };

  const origin = `http://127.0.0.1:${adminPort}`;
  let ready = false;
  for (let attempt = 0; attempt < 120; attempt += 1) {
    if (child.exitCode !== null) break;
    try {
      const statusRes = await fetch(`${origin}/_bifrost/api/proxy/address`);
      const devicesRes = await fetch(`${origin}/_bifrost/api/policy/devices`);
      if (statusRes.ok && devicesRes.ok) {
        ready = true;
        break;
      }
    } catch {
      void 0;
    }
    await new Promise((resolve) => setTimeout(resolve, 250));
  }

  if (!ready) {
    const logTail = await fs
      .readFile(logPath, "utf-8")
      .then((text) => text.slice(-2000))
      .catch(() => "");
    await close();
    throw new Error(
      `Isolated VPN backend failed to start for policy-center UI test on ${origin}\n${logTail}`,
    );
  }

  await page.addInitScript((targetOrigin) => {
    if (
      window.location.origin === targetOrigin &&
      localStorage.getItem("bifrost-locale") === null
    ) {
      localStorage.setItem(
        "bifrost-locale",
        JSON.stringify({ state: { locale: "en" }, version: 0 }),
      );
    }
  }, origin);

  return { origin, close };
}

export async function installRollbackEvidenceRoutes(
  page: Page,
  currentRev: number,
  olderRev: number,
) {
  const sharedRoles = [
    "shared:gateway",
    "shared:local",
    "shared:tcp",
    "shared:fakeip",
    "shared:ipv4",
  ];
  const allRoles = [
    ...sharedRoles,
    "policy:local",
    "policy:gateway",
    "policy:reject",
    "policy:cn",
    "policy:global",
    "policy:system",
    "policy:fakeip",
    "policy:ipv4",
    "policy:tcp",
    "policy:allow-quic",
  ];
  const roleEntries = (roles: string[], revision: number) =>
    Object.fromEntries(
      roles.map((role) => [role, { revision, time: 1735000000 }]),
    );

  await page.route("**/api/policy/devices", (route) =>
    route.fulfill({
      json: {
        revision: 1,
        listeners: [
          { protocol: "tuic", host: "127.0.0.1", port: 8446, supported: true },
        ],
        rows: [
          {
            id: "full-auto",
            protocol: "tuic",
            name: "Full Auto",
            target: "auto",
            managed: true,
            export_blocked: null,
            enabled: true,
            available: true,
            online: true,
            last: 1735000000,
            ip: "127.0.0.1",
            up: 0,
            down: 0,
          },
          {
            id: "partial-auto",
            protocol: "tuic",
            name: "Partial Auto",
            target: "auto",
            managed: true,
            export_blocked: null,
            enabled: true,
            available: true,
            online: true,
            last: 1735000000,
            ip: "127.0.0.1",
            up: 0,
            down: 0,
          },
          {
            id: "older-auto",
            protocol: "tuic",
            name: "Older Auto",
            target: "auto",
            managed: true,
            export_blocked: null,
            enabled: true,
            available: true,
            online: false,
            last: null,
            ip: null,
            up: 0,
            down: 0,
          },
        ],
      },
    }),
  );
  await page.route("**/api/policy/stats", (route) =>
    route.fulfill({
      json: {
        revision: currentRev,
        accounts: {},
        fetches: {
          "tuic/full-auto": roleEntries(allRoles, currentRev),
          "tuic/partial-auto": roleEntries(sharedRoles, currentRev),
          "tuic/older-auto": roleEntries(allRoles, olderRev),
        },
      },
    }),
  );
}
