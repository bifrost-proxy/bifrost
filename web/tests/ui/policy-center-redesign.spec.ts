import fs from "node:fs";
import path from "node:path";
import { expect, test, type Page } from "@playwright/test";
import type { Accounts, Observed, Policy, Snapshot } from "../../src/api/policy";

const SHARED_ROLES = [
  "shared:gateway",
  "shared:local",
  "shared:tcp",
  "shared:fakeip",
  "shared:ipv4",
];

const ACCOUNT_ROLES = [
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

const ALL_ROLES = [...SHARED_ROLES, ...ACCOUNT_ROLES];

function makeRoleEntries(roles: string[], revision: number, time = 1735000000) {
  const result: Record<string, { revision: number; time: number }> = {};
  for (const role of roles) {
    result[role] = { revision, time };
  }
  return result;
}

function createFixtureState() {
  const v11Doc: Policy = {
    nodes: [
      {
        id: "sg-edge",
        endpoint: "trojan://sg-edge.example:8443",
        credential: "DEMO_SG_REF",
      },
      {
        id: "jp-relay",
        endpoint: "trojan://jp-relay.example:8443",
        credential: "DEMO_JP_REF",
      },
    ],
    sets: [
      {
        id: "cn-direct",
        entries: ["cn.portal.example"],
        srs: "https://raw.githubusercontent.com/demo/rules/geosite-cn.srs",
      },
      {
        id: "media-ai",
        entries: [
          "chat.ai.example",
          "video.media.example",
          "docs.dev.example",
          "192.0.2.0/24",
        ],
        srs: null,
      },
      {
        id: "shop-global",
        entries: ["api.shop.example"],
        srs: null,
      },
    ],
    groups: [
      { id: "g-local", mode: "fixed", options: ["local"], default: "local" },
      {
        id: "g-asia",
        mode: "urltest",
        options: ["sg-edge", "jp-relay", "direct"],
        default: "sg-edge",
      },
      {
        id: "g-jp",
        mode: "select",
        options: ["jp-relay", "sg-edge"],
        default: "jp-relay",
      },
    ],
    routes: [
      { set: "cn-direct", group: "g-local", transport: "standard" },
      { set: "media-ai", group: "g-asia", transport: "standard" },
      { set: "shop-global", group: "g-jp", transport: "standard" },
    ],
    bindings: [
      {
        protocol: "ss",
        user: "demo-ss-05",
        target: "sg-edge",
        device: "Demo-AppleTV-LivingRoom",
      },
    ],
    plans: [
      {
        id: "work-default",
        rules: [
          { pattern: "ads.tracker.example", target: "reject" },
          {
            pattern: "video.media.example",
            target: "sg-edge",
            dns: "global",
            ipv4_only: true,
            no_quic: true,
          },
          { pattern: "192.0.2.0/24", target: "direct" },
        ],
      },
    ],
    assignments: [
      {
        protocol: "tuic",
        user: "demo-tuic-01",
        plan: "work-default",
        rules: [{ pattern: "video.media.example", no_quic: false }],
      },
    ],
  };

  const v12Doc: Policy = structuredClone(v11Doc);
  v12Doc.routes[2] = {
    set: "shop-global",
    group: "g-jp",
    transport: "fakeip-tcp",
  };
  v12Doc.sets.push({
    id: "dev-ipv4",
    entries: ["git.dev.example"],
    srs: null,
  });
  v12Doc.routes.push({
    set: "dev-ipv4",
    group: "g-asia",
    transport: "tcp",
  });
  v12Doc.assignments = [
    {
      protocol: "tuic",
      user: "demo-tuic-01",
      plan: "work-default",
      rules: [
        { pattern: "video.media.example", no_quic: false },
        { pattern: "192.0.2.42", target: "local" },
      ],
    },
    {
      protocol: "trojan",
      user: "demo-trojan-02",
      plan: "work-default",
      rules: [
        { pattern: "internal.corp.example", target: "local", dns: "system" },
      ],
    },
    {
      protocol: "hysteria2",
      user: "demo-hy2-03",
      plan: "work-default",
      rules: [],
    },
    {
      protocol: "wireguard",
      user: "demo-wg-04",
      plan: null,
      rules: [
        {
          pattern: "docs.dev.example",
          target: "jp-relay",
          dns: "global",
          ipv4_only: true,
        },
      ],
    },
    {
      protocol: "tuic",
      user: "demo-tuic-06",
      plan: "work-default",
      rules: [],
    },
  ];

  const snapshot: Snapshot = {
    revision: 12,
    document: v12Doc,
    history: [[11, v11Doc]],
  };

  const accounts: Accounts = {
    revision: 5,
    listeners: [
      { protocol: "tuic", host: "198.51.100.1", port: 8446, supported: true },
      { protocol: "trojan", host: "198.51.100.1", port: 8444, supported: true },
      {
        protocol: "hysteria2",
        host: "198.51.100.1",
        port: 8445,
        supported: true,
      },
      { protocol: "ss", host: "198.51.100.1", port: 8388, supported: true },
    ],
    rows: [
      {
        id: "demo-tuic-01",
        protocol: "tuic",
        name: "Demo-iPhone-Daily",
        target: "auto",
        managed: true,
        export_blocked: null,
        enabled: true,
        available: true,
        online: true,
        last: 1735000100,
        ip: "198.51.100.14",
        up: 134217728,
        down: 1503238553,
      },
      {
        id: "demo-trojan-02",
        protocol: "trojan",
        name: "Demo-MacBook-Work",
        target: "auto",
        managed: true,
        export_blocked: null,
        enabled: true,
        available: true,
        online: true,
        last: 1735000120,
        ip: "198.51.100.28",
        up: 327155712,
        down: 3006477107,
      },
      {
        id: "demo-hy2-03",
        protocol: "hysteria2",
        name: "Demo-iPad-SharedOnly",
        target: "auto",
        managed: true,
        export_blocked: null,
        enabled: true,
        available: true,
        online: true,
        last: 1735000050,
        ip: "203.0.113.19",
        up: 48234496,
        down: 671088640,
      },
      {
        id: "demo-tuic-partial",
        protocol: "tuic",
        name: "Demo-Phone-Partial",
        target: "auto",
        managed: true,
        export_blocked: null,
        enabled: true,
        available: true,
        online: true,
        last: 1735000040,
        ip: "203.0.113.31",
        up: 102400,
        down: 512000,
      },
      {
        id: "demo-trojan-idle",
        protocol: "trojan",
        name: "Demo-Laptop-NoRecord",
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
      {
        id: "demo-wg-04",
        protocol: "wireguard",
        name: "Demo-Linux-WG",
        target: "auto",
        managed: true,
        export_blocked: null,
        enabled: true,
        available: false,
        online: true,
        last: 1735000090,
        ip: "198.51.100.45",
        up: 19922944,
        down: 214958080,
      },
      {
        id: "demo-tuic-06",
        protocol: "tuic",
        name: "Demo-TestPad-Behind",
        target: "auto",
        managed: true,
        export_blocked: null,
        enabled: true,
        available: true,
        online: false,
        last: 1734998000,
        ip: "203.0.113.64",
        up: 8388608,
        down: 96468992,
      },
      {
        id: "demo-ss-05",
        protocol: "ss",
        name: "Demo-AppleTV-LivingRoom",
        target: "sg-edge",
        managed: false,
        export_blocked: "requires_auto",
        enabled: true,
        available: true,
        online: true,
        last: 1735000110,
        ip: "203.0.113.88",
        up: 56623104,
        down: 4509715660,
      },
    ],
  };

  const observed: Observed = {
    revision: 12,
    accounts: {
      "tuic/demo-tuic-01": {
        decisions: 142,
        last_target: "sg-edge",
        last_set: "media-ai",
      },
      "trojan/demo-trojan-02": {
        decisions: 89,
        last_target: "jp-relay",
        last_set: "shop-global",
      },
      "ss/demo-ss-05": {
        decisions: 518,
        last_target: "sg-edge",
      },
    },
    fetches: {
      "tuic/demo-tuic-01": makeRoleEntries(ALL_ROLES, 12, 1735000108),
      "trojan/demo-trojan-02": {
        ...makeRoleEntries(ALL_ROLES, 12, 1735000092),
        "shared:gateway": { revision: 11, time: 1734999100 },
        "policy:fakeip": { revision: 11, time: 1734999100 },
        "policy:global": { revision: 11, time: 1734999100 },
        "policy:tcp": { revision: 11, time: 1734999100 },
      },
      "hysteria2/demo-hy2-03": makeRoleEntries(SHARED_ROLES, 12, 1735000003),
      "tuic/demo-tuic-partial": makeRoleEntries(
        SHARED_ROLES.slice(0, 3),
        12,
        1735000020,
      ),
      "tuic/demo-tuic-06": makeRoleEntries(ALL_ROLES, 11, 1734998500),
    },
  };

  return { snapshot, accounts, observed };
}

async function installPolicyMocks(page: Page) {
  const state = createFixtureState();
  const explainCalls: Array<{ protocol: string; user: string; host: string }> =
    [];
  const rollbackCalls: Array<{ revision: number; to: number }> = [];
  const deviceActions: Array<{
    action: string;
    host?: string;
    id?: string;
    name?: string;
    enabled?: boolean;
  }> = [];
  const pageErrors: string[] = [];
  page.on("pageerror", (error) => {
    pageErrors.push(error.message);
  });

  await page.route("**/_bifrost/api/**", async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    const pathname = url.pathname;

    if (pathname.endsWith("/api/auth/status")) {
      return route.fulfill({
        json: {
          auth_required: false,
          authenticated: true,
          remote_access_enabled: false,
          password_configured: false,
        },
      });
    }
    if (pathname.endsWith("/api/security/csrf")) {
      return route.fulfill({
        json: { csrf_token: "demo-test-csrf-token" },
      });
    }
    if (
      pathname.endsWith("/api/system/overview") ||
      pathname.endsWith("/api/metrics/overview")
    ) {
      return route.fulfill({
        json: {
          system: {
            version: "0.0.209",
            rust_version: "1.88.0",
            uptime_secs: 3600,
            pid: 12345,
            os: "macos",
            arch: "aarch64",
          },
          metrics: {
            timestamp: 1735000100,
            memory_used: 128 * 1024 * 1024,
            memory_total: 16 * 1024 * 1024 * 1024,
            memory_usage_percent: 12,
            cpu_usage: 3,
            qps: 1.5,
            max_qps: 5,
            active_connections: 4,
            total_requests: 120,
            bytes_sent: 1024,
            bytes_received: 2048,
            bytes_sent_rate: 128,
            bytes_received_rate: 256,
            http_requests: 80,
            https_requests: 40,
            tunnel_requests: 10,
            ws_requests: 0,
            wss_requests: 0,
            h3_requests: 0,
            socks5_requests: 0,
          },
          rules: { total: 1, enabled: 1 },
          traffic: { recorded: 10 },
          server: { port: 8800, admin_url: "http://127.0.0.1:8800/_bifrost" },
          pending_authorizations: 0,
        },
      });
    }
    if (pathname.endsWith("/api/metrics/history")) {
      return route.fulfill({ json: [] });
    }
    if (
      pathname.endsWith("/api/metrics/apps") ||
      pathname.endsWith("/api/metrics/hosts")
    ) {
      return route.fulfill({
        json: {
          items: [],
          summary: {
            total: 0,
            requests: 0,
            bytes_sent: 0,
            bytes_received: 0,
            total_traffic_bytes: 0,
          },
        },
      });
    }
    if (pathname.endsWith("/api/rules") || pathname.endsWith("/api/values")) {
      return route.fulfill({
        json: pathname.endsWith("/api/values") ? { values: [] } : [],
      });
    }
    if (pathname.endsWith("/api/rules/active-summary")) {
      return route.fulfill({
        json: {
          total: 0,
          rules: [],
          variable_conflicts: [],
          merged_content: "",
        },
      });
    }
    if (pathname.endsWith("/api/config/performance")) {
      return route.fulfill({
        json: {
          traffic: {
            max_records: 10000,
            max_db_size_bytes: 1073741824,
            max_body_memory_size: 524288,
            max_body_buffer_size: 10485760,
            max_body_probe_size: 65536,
            binary_traffic_performance_mode: false,
            inject_bifrost_badge: false,
            file_retention_days: 3,
          },
          breakpoint: {
            timeout_ms: 30000,
            timeout_min_ms: 5000,
            timeout_max_ms: 120000,
          },
        },
      });
    }
    if (pathname.endsWith("/api/proxy/cli")) {
      return route.fulfill({ json: { enabled: false, supported: true } });
    }
    if (pathname.endsWith("/api/config/ip-tls/pending")) {
      return route.fulfill({ json: [] });
    }
    if (pathname.endsWith("/api/system/upgrade/progress")) {
      return route.fulfill({ json: { status: "idle" } });
    }
    if (pathname.endsWith("/api/scripts")) {
      return route.fulfill({ json: { request: [], response: [], decode: [] } });
    }
    if (pathname.endsWith("/api/syntax")) {
      return route.fulfill({
        json: {
          protocols: [],
          filter_specs: [],
          template_variables: [],
          value_specs: {},
          protocol_aliases: {},
        },
      });
    }
    if (pathname.endsWith("/api/config/tls")) {
      return route.fulfill({
        json: {
          enable_tls_interception: false,
          intercept_exclude: [],
          intercept_include: [],
          app_intercept_exclude: [],
          app_intercept_include: [],
          ip_intercept_exclude: [],
          ip_intercept_include: [],
          unsafe_ssl: false,
          disconnect_on_config_change: true,
        },
      });
    }
    if (pathname.endsWith("/api/proxy/system")) {
      return route.fulfill({
        json: {
          enabled: false,
          supported: true,
          host: "127.0.0.1",
          port: 8800,
          bypass: "",
        },
      });
    }
    if (pathname.endsWith("/api/proxy/address")) {
      return route.fulfill({
        json: { port: 8800, local_ips: ["127.0.0.1"], addresses: [] },
      });
    }
    if (pathname.endsWith("/api/system/version-check")) {
      return route.fulfill({
        json: {
          has_update: false,
          current_version: "0.0.209",
          latest_version: "0.0.209",
          release_highlights: [],
          release_url: null,
          checked_at: "2026-12-22T00:00:00Z",
        },
      });
    }
    if (pathname.includes("/stream") || pathname.includes("/events") || pathname.includes("/push")) {
      return route.abort();
    }
    if (pathname.endsWith("/api/policy/devices")) {
      if (request.method() === "GET") {
        return route.fulfill({ json: state.accounts });
      }
      const body = request.postDataJSON() as Record<string, unknown>;
      const action = String(body.action ?? "");
      deviceActions.push({
        action,
        host: typeof body.host === "string" ? body.host : undefined,
        id: typeof body.id === "string" ? body.id : undefined,
        name: typeof body.name === "string" ? body.name : undefined,
        enabled: typeof body.enabled === "boolean" ? body.enabled : undefined,
      });
      if (action === "export" || action === "export_startup") {
        return route.fulfill({
          json: {
            config: {
              log: { level: "info" },
              outbounds: [
                {
                  type: String(body.protocol ?? "tuic"),
                  tag: "proxy",
                  server: String(body.host ?? "127.0.0.1"),
                },
              ],
            },
            bpf: Buffer.from("bifrost-demo-bpf-payload").toString("base64"),
            frames: ["QRS1:demo-frame-1", "QRS1:demo-frame-2"],
          },
        });
      }
      if (action === "create") {
        state.accounts = {
          ...state.accounts,
          revision: state.accounts.revision + 1,
          rows: [
            ...state.accounts.rows,
            {
              id: "demo-new-01",
              protocol: String(body.protocol ?? "tuic"),
              name: String(body.name ?? "New Device"),
              target: String(body.target ?? "auto"),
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
        };
      } else if (action === "edit") {
        state.accounts = {
          ...state.accounts,
          revision: state.accounts.revision + 1,
          rows: state.accounts.rows.map((row) =>
            row.id === body.id
              ? {
                  ...row,
                  name: String(body.name ?? row.name),
                  target: String(body.target ?? row.target),
                }
              : row,
          ),
        };
      } else if (action === "enable") {
        state.accounts = {
          ...state.accounts,
          revision: state.accounts.revision + 1,
          rows: state.accounts.rows.map((row) =>
            row.id === body.id
              ? { ...row, enabled: Boolean(body.enabled) }
              : row,
          ),
        };
      } else if (action === "rotate") {
        state.accounts = {
          ...state.accounts,
          revision: state.accounts.revision + 1,
        };
      } else if (action === "delete") {
        state.accounts = {
          ...state.accounts,
          revision: state.accounts.revision + 1,
          rows: state.accounts.rows.filter((row) => row.id !== body.id),
        };
      }
      return route.fulfill({ json: state.accounts });
    }
    if (pathname.endsWith("/api/policy/stats")) {
      return route.fulfill({ json: state.observed });
    }
    if (pathname.endsWith("/api/config/vpn/listeners")) {
      return route.fulfill({
        json: state.accounts.listeners.map((listener) => ({
          protocol: listener.protocol,
          address: listener.host,
          port: listener.port,
        })),
      });
    }
    if (pathname.endsWith("/api/policy")) {
      if (request.method() === "GET") {
        return route.fulfill({ json: state.snapshot });
      }
      const body = request.postDataJSON() as {
        action: string;
        revision?: number;
        document?: Policy;
        to?: number;
        protocol?: string;
        user?: string;
        host?: string;
      };
      if (body.action === "validate") {
        return route.fulfill({ json: { valid: true } });
      }
      if (body.action === "explain") {
        explainCalls.push({
          protocol: body.protocol ?? "",
          user: body.user ?? "",
          host: body.host ?? "",
        });
        return route.fulfill({
          json: {
            target:
              body.host === "video.media.example" ? "sg-edge" : "inherit",
            matched:
              body.host === "video.media.example"
                ? "video.media.example"
                : undefined,
          },
        });
      }
      if (body.action === "publish" && body.document) {
        state.snapshot = {
          revision: state.snapshot.revision + 1,
          document: structuredClone(body.document),
          history: [
            ...state.snapshot.history,
            [state.snapshot.revision, structuredClone(state.snapshot.document)],
          ],
        };
        state.observed = {
          ...state.observed,
          revision: state.snapshot.revision,
          accounts: {},
        };
        return route.fulfill({ json: state.snapshot });
      }
      if (body.action === "rollback" && body.to !== undefined) {
        const entry = state.snapshot.history.find(
          (item) => item[0] === body.to,
        );
        if (!entry) {
          return route.fulfill({
            status: 400,
            json: { error: "Revision not found" },
          });
        }
        rollbackCalls.push({
          revision: body.revision ?? -1,
          to: body.to,
        });
        state.snapshot = {
          revision: state.snapshot.revision + 1,
          document: structuredClone(entry[1]),
          history: [
            ...state.snapshot.history,
            [state.snapshot.revision, structuredClone(state.snapshot.document)],
          ],
        };
        state.observed = {
          ...state.observed,
          revision: state.snapshot.revision,
          accounts: {},
        };
        return route.fulfill({ json: state.snapshot });
      }
    }
    if (pathname.endsWith("/api/notifications/unread-count")) {
      return route.fulfill({ json: { unread_count: 0 } });
    }
    if (pathname.endsWith("/api/sync/status")) {
      return route.fulfill({ json: { enabled: false, signed_in: false } });
    }
    if (
      pathname.endsWith("/api/whitelist/pending") ||
      pathname.endsWith("/api/whitelist/pending-ip-tls") ||
      pathname.endsWith("/api/remote-invoke/pairings/pending")
    ) {
      return route.fulfill({ json: [] });
    }
    if (pathname.endsWith("/api/version")) {
      return route.fulfill({
        json: { current: "0.0.209", latest: "0.0.209", has_update: false },
      });
    }
    return route.fulfill({ json: {} });
  });

  await page.route("**/_bifrost/api/push**", (route) => route.abort());
  // HTTP routing does not intercept live device notifications over WebSocket.
  await page.routeWebSocket("**/_bifrost/api/push**", () => {});

  return { state, explainCalls, rollbackCalls, deviceActions, pageErrors };
}

async function maybeCapture(page: Page, filename: string) {
  const dir = process.env.POLICY_CAPTURE_SCREENSHOTS_DIR;
  if (!dir) return;
  fs.mkdirSync(dir, { recursive: true });
  await page.screenshot({ path: path.join(dir, filename), fullPage: false });
}

async function measureElementContrast(
  page: Page,
  selector: string,
  fallbackSurfaceRgb: [number, number, number] = [255, 255, 255],
): Promise<{ color: string; backgroundColor: string; ratio: number }> {
  return await page.locator(selector).first().evaluate(
    (el, surface) => {
      const parseRgba = (
        cssColor: string,
      ): [number, number, number, number] => {
        const match = cssColor.match(
          /rgba?\(\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)(?:\s*,\s*([\d.]+))?\s*\)/,
        );
        if (!match) {
          throw new Error(`Unsupported color format: ${cssColor}`);
        }
        return [
          Number(match[1]),
          Number(match[2]),
          Number(match[3]),
          match[4] === undefined ? 1 : Number(match[4]),
        ];
      };
      const composite = (
        fg: [number, number, number, number],
        bg: [number, number, number],
      ): [number, number, number] => {
        const alpha = fg[3];
        return [
          fg[0] * alpha + bg[0] * (1 - alpha),
          fg[1] * alpha + bg[1] * (1 - alpha),
          fg[2] * alpha + bg[2] * (1 - alpha),
        ];
      };
      const luminance = ([r, g, b]: [number, number, number]) => {
        const [rl, gl, bl] = [r, g, b].map((channel) => {
          const srgb = channel / 255;
          return srgb <= 0.03928
            ? srgb / 12.92
            : Math.pow((srgb + 0.055) / 1.055, 2.4);
        });
        return 0.2126 * rl + 0.7152 * gl + 0.0722 * bl;
      };
      const style = getComputedStyle(el);
      const bgRgb = composite(parseRgba(style.backgroundColor), surface);
      const fgRgb = composite(parseRgba(style.color), bgRgb);
      const l1 = luminance(fgRgb);
      const l2 = luminance(bgRgb);
      const ratio = (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
      return {
        color: style.color,
        backgroundColor: style.backgroundColor,
        ratio,
      };
    },
    fallbackSurfaceRgb,
  );
}

test("VPN private network entry opens the shared access policy workspace", async ({ page }) => {
  const { pageErrors } = await installPolicyMocks(page);
  await page.route("**/_bifrost/api/policy/private-network", (route) =>
    route.fulfill({
      json: {
        revision: 7, enabled: true, effective: true, rules: [], groups: [],
        supported: true, hot_update: true, reserved: true,
        ha_mode: false, listener_available: true, initialization_required: false,
      },
    }),
  );
  await page.goto("/_bifrost/policy?view=private-network");
  await expect(page.getByTestId("accounts-workspace")).toBeVisible();
  await expect(page.getByTestId("private-network-panel")).toBeVisible();
  await expect(page.getByTestId("private-network-enable")).toHaveAttribute("aria-checked", "true");
  await expect(page.getByTestId("private-network-save")).toBeDisabled();
  expect(pageErrors).toEqual([]);
});

test("new credential appears in private network grants and groups without a workspace refresh", async ({ page }) => {
  const { state, pageErrors } = await installPolicyMocks(page);
  state.accounts.listeners.push({
    protocol: "wireguard", host: "198.51.100.1", port: 51820, supported: true, private_network: true,
  });
  await page.route("**/_bifrost/api/policy/private-network", (route) =>
    route.fulfill({
      json: {
        revision: 7, enabled: true, effective: true, rules: [], groups: [],
        supported: true, hot_update: true, reserved: true,
        ha_mode: false, listener_available: true, initialization_required: false,
      },
    }),
  );
  await page.goto("/_bifrost/policy");
  await page.getByRole("tab", { name: /Devices & Accounts/ }).click();
  await page.getByRole("button", { name: /New account$/ }).click();
  const dialog = page.getByRole("dialog");
  await dialog.locator("#name").fill("New WG tablet");
  await dialog.locator("#protocol").click();
  await page.locator(".ant-select-item-option-content").filter({ hasText: /^WireGuard/i }).click();
  await dialog.locator(".ant-modal-footer .ant-btn-primary").click();
  await expect(page.getByTestId("accounts-credentials-panel").getByText("New WG tablet", { exact: true })).toBeVisible();
  await page.getByTestId("accounts-subtab-switch").getByText("Private Network", { exact: true }).click();
  const panel = page.getByTestId("private-network-panel");
  const expectNewAccountOption = async (label: string) => {
    const combo = panel.getByRole("combobox", { name: label });
    await combo.click();
    await expect(combo).toHaveAttribute("aria-expanded", "true");
    // The previous popup can still be visible during its exit transition.
    // Only inspect the popup controlled by the combobox we just opened.
    await expect(combo).toHaveAttribute("aria-controls", /.+/);
    const listId = await combo.getAttribute("aria-controls");
    const option = page
      .locator(".ant-select-dropdown:not(.ant-select-dropdown-hidden)")
      .filter({ has: page.locator(`[id="${listId}"]`) })
      .locator(".ant-select-item-option-content:visible")
      .filter({ hasText: /^New WG tablet$/ });
    await expect(option).toHaveCount(1);
    await expect(option).toBeVisible();
    await combo.press("Escape");
    await expect(combo).toHaveAttribute("aria-expanded", "false");
  };
  await panel.getByRole("button", { name: "Add group" }).click();
  await expectNewAccountOption("Choose member devices");
  await panel.getByRole("button", { name: "Add grant" }).click();
  await expectNewAccountOption("Source device");
  await expectNewAccountOption("Destination device");
  expect(pageErrors).toEqual([]);
});

test("two-tab architecture, policy list 1:1 with JSON, left-to-right DAG, independent DNS branch, perspective divergence, empty policy, broken ref repair, and live JSON edits", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  const { pageErrors } = await installPolicyMocks(page);

  await page.goto("/_bifrost/policy");
  await expect(page).toHaveURL(/\/_bifrost\/policy$/);
  await expect(page.getByTestId("toolbox-breadcrumb")).toBeVisible();
  await expect(page.getByTestId("policy-revision-tag")).toContainText(
    "v12 · Published",
  );

  const topNavTabs = page.locator(".policy-workspace-nav [role='tab']");
  await expect(topNavTabs).toHaveCount(2);
  await expect(topNavTabs.nth(0)).toContainText("Policy Management");
  await expect(topNavTabs.nth(1)).toContainText("Devices & Accounts");

  await expect(page.getByTestId("policy-list-view")).toBeVisible();
  await expect(page.getByTestId("policy-row-global")).toBeVisible();
  await expect(page.getByTestId("policy-row-plan:work-default")).toBeVisible();
  await expect(
    page.getByTestId("policy-row-assignment:tuic/demo-tuic-01"),
  ).toBeVisible();

  await page.getByTestId("policy-row-global").click();
  await expect(page.getByTestId("policy-detail-view")).toBeVisible();
  await expect(page.getByTestId("dag-derivation-notice")).toContainText(
    "Static derivation from Policy JSON",
  );
  await expect(page.getByTestId("dag-semantic-legend")).toContainText(
    "Derived flow",
  );
  await expect(page.getByTestId("dag-semantic-legend")).toContainText(
    "Config ref / fallback",
  );
  await expect(page.getByTestId("dag-semantic-legend")).toContainText(
    "Optional DNS (non-serial)",
  );
  await expect(page.getByTestId("dag-semantic-legend")).toContainText(
    "Static derivation · not runtime telemetry",
  );
  await expect(page.getByTestId("policy-dag-dns-branch")).toBeVisible();
  await expect(page.getByTestId("policy-dag-dns-branch")).toHaveAttribute(
    "data-dns-serial",
    "false",
  );
  await expect(page.getByTestId("dag-ip-bypass-badge")).toContainText(
    "1 IP/CIDR rule(s) bypass DNS",
  );
  await expect(page.getByTestId("dag-node-dns:cn")).toBeVisible();
  await expect(page.getByTestId("dag-node-dns:global")).toBeVisible();
  await expect(page.getByTestId("dag-node-dns:fakeip")).toBeVisible();
  await expect(page.getByTestId("dag-node-dns:ipv4")).toBeVisible();
  await expect
    .poll(async () => page.locator(".policy-dag-svg path.policy-dag-edge").count())
    .toBeGreaterThan(5);
  const edgeStyles = await page.evaluate(() => {
    const read = (sel: string) => {
      const el = document.querySelector(sel);
      if (!el) return null;
      const st = getComputedStyle(el);
      return {
        stroke: st.stroke,
        width: st.strokeWidth,
        dash: st.strokeDasharray,
      };
    };
    return {
      main: read(".policy-dag-svg path.policy-dag-edge.is-main"),
      ref: read(".policy-dag-svg path.policy-dag-edge.is-ref"),
      dns: read(".policy-dag-svg path.policy-dag-edge.is-dns"),
    };
  });
  expect(edgeStyles.main?.stroke).toBe("rgb(51, 65, 85)");
  expect(edgeStyles.main?.dash).toBe("none");
  expect(edgeStyles.ref?.stroke).toBe("rgb(100, 116, 139)");
  expect(edgeStyles.ref?.dash).not.toBe("none");
  expect(edgeStyles.dns?.stroke).toBe("rgb(22, 119, 255)");
  expect(edgeStyles.dns?.dash).not.toBe("none");
  expect(edgeStyles.main?.stroke).not.toBe(edgeStyles.ref?.stroke);
  expect(edgeStyles.main?.stroke).not.toBe(edgeStyles.dns?.stroke);
  await expect(
    page.locator('.policy-dag-svg path[data-edge-from^="dns:"]'),
  ).toHaveCount(0);
  const spineBox = await page
    .getByTestId("policy-dag-main-spine")
    .boundingBox();
  const dnsBox = await page
    .getByTestId("policy-dag-dns-branch")
    .boundingBox();
  expect(spineBox).toBeTruthy();
  expect(dnsBox).toBeTruthy();
  expect(dnsBox!.y).toBeGreaterThanOrEqual(
    spineBox!.y + spineBox!.height - 2,
  );

  await page.getByText("Gateway view (Bifrost)", { exact: true }).click();
  await page.getByText("Client view (sing-box)", { exact: true }).click();

  await page.getByTestId("dag-node-dns:fakeip").click();
  const inspector = page.getByTestId("policy-node-inspector");
  await expect(inspector).toBeVisible();
  await expect(inspector).toContainText("FakeIP DNS");
  await expect(inspector).toContainText("shop-global");
  await inspector.getByRole("button", { name: "Inspect rule" }).first().click();
  await expect(inspector).toContainText("Shared Route #3");
  await inspector.locator("#transport").click();
  await page
    .locator(".ant-select-item-option-content:visible")
    .filter({ hasText: /^standard/ })
    .click();
  await inspector.getByRole("button", { name: "Apply to draft" }).first().click();
  await expect(page.getByTestId("policy-revision-tag")).toContainText(
    "v12 · Draft",
  );
  await page.locator(".ant-drawer-close").last().click();
  await expect(inspector).toHaveCount(0);
  await expect(page.getByTestId("dag-node-dns:fakeip")).toHaveCount(0);

  await page.getByRole("button", { name: "Discard" }).click();
  await expect(page.getByTestId("dag-node-dns:fakeip")).toBeVisible();

  await page.getByTestId("policy-back-to-list").click();
  await page.getByRole("button", { name: "New shared plan" }).click();
  const planModal = page.getByRole("dialog");
  await planModal.locator("#id").fill("empty-qa-plan");
  await planModal.locator(".ant-modal-footer .ant-btn-primary").click();
  await expect(page.getByTestId("dag-empty-alert")).toBeVisible();
  await page.getByTestId("dag-add-rule-btn").click();
  const addRuleModal = page.getByRole("dialog");
  await addRuleModal.locator("#pattern").fill("blocked.qa.example");
  await addRuleModal.locator("#target").click();
  await page
    .locator(".ant-select-item-option-content:visible")
    .getByText("Device reject", { exact: true })
    .click();
  await addRuleModal.locator(".ant-modal-footer .ant-btn-primary").click();
  await expect(page.getByTestId("dag-empty-alert")).toHaveCount(0);
  await expect(page.getByTestId("policy-dag-view")).toContainText(
    "blocked.qa.example",
  );
  await page.locator(".ant-drawer-close").last().click();
  await expect(page.getByTestId("policy-node-inspector")).toHaveCount(0);

  await page.getByTestId("policy-back-to-list").click();
  await page.getByRole("button", { name: "JSON" }).click();
  const jsonModal = page.getByRole("dialog");
  const rawText = await jsonModal.locator("textarea").inputValue();
  const mutated = JSON.parse(rawText) as Policy;
  mutated.sets.push({
    id: "overlap-cn",
    entries: ["chat.ai.example"],
    srs: null,
  });
  mutated.routes.push(
    { set: "overlap-cn", group: "g-local", transport: "standard" },
    { set: "shop-global", group: "missing-group-e2e", transport: "standard" },
  );
  await jsonModal.locator("textarea").fill(JSON.stringify(mutated, null, 2));
  await jsonModal.getByRole("button", { name: "Apply to draft" }).click();

  await page.getByTestId("policy-row-global").click();
  await expect(page.getByTestId("dag-overlap-alert")).toContainText(
    "chat.ai.example",
  );
  await expect(page.getByTestId("dag-broken-alert")).toContainText(
    "1 broken reference(s)",
  );
  await page
    .getByTestId("dag-node-group:broken:missing-group-e2e")
    .click();
  await expect(page.getByTestId("inspector-broken-panel")).toBeVisible();
  await page.getByTestId("inspector-repair-broken-btn").click();
  await expect(page.getByTestId("dag-broken-alert")).toHaveCount(0);
  await expect(page.getByTestId("dag-node-group:missing-group-e2e")).toBeVisible();
  expect(pageErrors).toEqual([]);
});

test("in-policy impact lookup, pre-publish diff with fallback warning, preview-bound rollback confirmation, and route simulation drawer", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  const { state, explainCalls, rollbackCalls, pageErrors } =
    await installPolicyMocks(page);
  const expectedV11Doc = structuredClone(state.snapshot.history[0][1]);

  await page.goto("/_bifrost/policy");
  await page.getByRole("button", { name: "Impact lookup" }).click();
  await expect(page.getByTestId("policy-impact-workspace")).toBeVisible();
  await page.getByTestId("policy-impact-item-plan:work-default").click();
  await expect(page.getByTestId("policy-impact-detail")).toContainText(
    "Priority step 3",
  );
  await page
    .getByTestId("policy-impact-detail")
    .getByRole("row")
    .filter({ hasText: "Demo-iPhone-Daily" })
    .getByRole("button", { name: /Trace device/ })
    .click();
  await expect(page.getByTestId("accounts-workspace")).toBeVisible();

  await page.getByRole("tab", { name: /Policy Management/ }).click();
  await page.getByTestId("policy-row-global").click();
  await page.getByRole("button", { name: "Route test" }).click();
  await page.getByTestId("policy-simulate-account-select").click();
  await page
    .locator(".ant-select-item-option-content:visible")
    .filter({ hasText: "Demo-iPhone-Daily" })
    .click();
  const simBox = page.getByTestId("policy-simulated-track");
  await simBox
    .getByLabel("Test domain or IP address")
    .fill("video.media.example");
  await simBox.getByRole("button", { name: "Simulate" }).click();
  await expect(page.getByTestId("policy-explain-api-result")).toContainText(
    "sg-edge",
  );
  expect(explainCalls).toContainEqual({
    protocol: "tuic",
    user: "demo-tuic-01",
    host: "video.media.example",
  });
  await page.locator(".ant-drawer-close").last().click();
  await expect(page.getByTestId("policy-simulated-track")).toHaveCount(0);

  await page.getByTestId("dag-node-match:route:1:media-ai").click();
  const inspector = page.getByTestId("policy-node-inspector");
  await inspector
    .locator("#entries")
    .fill("chat.ai.example\nvideo.media.example\n192.0.2.0/24");
  await inspector.getByRole("button", { name: "Apply to draft" }).nth(1).click();
  await page.locator(".ant-drawer-close").last().click();
  await expect(inspector).toHaveCount(0);

  await expect(page.getByTestId("policy-revision-tag")).toContainText(
    "v12 · Draft",
  );
  await page.getByTestId("policy-draft-preview-btn").click();
  await expect(page.getByTestId("policy-changes-workspace")).toBeVisible();
  await expect(page.getByTestId("policy-global-scope-notice")).toContainText(
    "Instance-wide single versioned policy",
  );
  await expect(page.getByTestId("policy-default-exit-warning")).toContainText(
    "docs.dev.example",
  );
  await expect(page.getByTestId("policy-default-exit-warning")).toContainText(
    "final: DIRECT",
  );
  await page
    .getByTestId("policy-changes-workspace")
    .getByText(/History & Rollback/)
    .click();
  await expect(page.getByTestId("policy-rollback-evidence")).toContainText(
    "v12 pull evidence across 7 auto-routed device(s): 1 complete (15/15) · 3 partial/mixed · 3 without v12 pull evidence",
  );
  await expect(page.getByTestId("policy-rollback-evidence")).toContainText(
    "do not confirm client application",
  );
  await expect(page.getByTestId("policy-rollback-evidence")).toContainText(
    "no guarantee",
  );
  await expect(page.getByTestId("policy-rollback-restore-v11")).toBeDisabled();
  await page.locator(".ant-drawer-close").last().click();
  await expect(page.getByTestId("policy-changes-workspace")).toHaveCount(0);

  await page
    .getByRole("button", { name: "Publish Global Policy", exact: true })
    .click();
  const publishDialog = page.getByRole("dialog");
  await expect(
    publishDialog.getByTestId("policy-global-scope-notice"),
  ).toContainText("Instance-wide single versioned policy");
  await expect(publishDialog).toContainText("docs.dev.example");
  await publishDialog
    .getByRole("button", { name: /Confirm Publish Global v13/ })
    .click();
  await expect(page.getByTestId("policy-revision-tag")).toContainText(
    "v13 · Published",
  );

  await page.getByRole("button", { name: "Global diff & rollback" }).click();
  await expect(page.getByTestId("policy-rollback-restore-v12")).toBeEnabled();
  await expect(page.getByTestId("policy-rollback-restore-v11")).toBeDisabled();
  await page.getByTestId("policy-rollback-restore-v12").click();
  await expect(
    page.getByRole("button", { name: "Confirm Global Rollback v12 → v14" }),
  ).toBeVisible();
  await page.getByTestId("policy-rollback-preview-v11").click();
  await expect(
    page.getByRole("button", { name: "Confirm Global Rollback v12 → v14" }),
  ).toHaveCount(0);
  expect(rollbackCalls).toEqual([]);
  await expect(page.getByTestId("policy-rollback-restore-v11")).toBeEnabled();
  await page.getByTestId("policy-rollback-restore-v11").click();
  await page
    .getByRole("button", { name: "Confirm Global Rollback v11 → v14" })
    .click();
  await expect(page.getByTestId("policy-revision-tag")).toContainText(
    "v14 · Published",
  );
  expect(rollbackCalls).toEqual([{ revision: 13, to: 11 }]);
  expect(state.snapshot.revision).toBe(14);
  expect(state.snapshot.document).toEqual(expectedV11Doc);
  await page.locator(".ant-drawer-close").last().click();
  await page.getByTestId("dag-open-evidence-btn").click();
  await expect(page.getByTestId("accounts-evidence-panel")).toBeVisible();
  expect(pageErrors).toEqual([]);
});

test("chinese light & dark themes, WCAG AA contrast, reduced motion, 390px narrow mobile grouped DAG list, and real screenshot capture", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  const { pageErrors } = await installPolicyMocks(page);

  await page.addInitScript(() => {
    window.localStorage.setItem(
      "bifrost-locale",
      JSON.stringify({ state: { locale: "zh-CN" }, version: 0 }),
    );
    window.localStorage.setItem(
      "bifrost-theme",
      JSON.stringify({ state: { mode: "system" }, version: 0 }),
    );
  });
  await page.emulateMedia({ colorScheme: "light" });

  await page.goto("/_bifrost/policy");
  await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
  await expect(page.locator(".policy-workspace-nav [role='tab']")).toHaveCount(
    2,
  );
  await expect(page.getByTestId("policy-center-root")).toContainText(
    "策略管理",
  );
  await expect(page.getByTestId("policy-center-root")).toContainText(
    "设备与账号",
  );
  await expect(page.getByTestId("policy-center-root")).not.toContainText(
    "policy.",
  );
  await maybeCapture(page, "01-策略列表-桌面.png");

  await page.getByTestId("policy-row-global").click();
  await expect(page.getByTestId("policy-dag-view")).toBeVisible();
  await expect(page.getByTestId("policy-dag-dns-branch")).toContainText(
    "独立 DNS 解析支路",
  );
  await expect
    .poll(
      async () =>
        (await measureElementContrast(page, '[data-testid="dag-node-dns:cn"]'))
          .ratio,
    )
    .toBeGreaterThanOrEqual(4.5);
  await maybeCapture(page, "02-选中策略-DAG.png");

  await page.getByTestId("dag-node-dns:global").click();
  await expect(page.getByTestId("inspector-dns-panel")).toBeVisible();
  await expect
    .poll(async () => {
      const box = await page.getByTestId("inspector-dns-panel").boundingBox();
      return box ? box.x + box.width : 9999;
    })
    .toBeLessThanOrEqual(1442);
  await page.waitForTimeout(250);
  await maybeCapture(page, "03-点开DNS侧边面板.png");

  await page
    .getByTestId("inspector-dns-panel")
    .getByRole("button", { name: "查看对应规则" })
    .first()
    .click();
  await expect(page.getByTestId("policy-node-inspector")).toContainText(
    "全局共享路由",
  );
  await page.waitForTimeout(150);
  await maybeCapture(page, "04-点开规则侧边编辑.png");
  await page.locator(".ant-drawer-close").last().click();
  await expect(page.getByTestId("policy-node-inspector")).toHaveCount(0);

  await page.getByRole("tab", { name: /设备与账号/ }).click();
  await expect(page.getByTestId("accounts-workspace")).toBeVisible();
  await expect(
    page.getByRole("button", { name: /新建账号$/ }),
  ).toBeEnabled();
  await expect(page.locator(".ant-spin-blur")).toHaveCount(0);
  await page.waitForTimeout(350);
  await expect(page.getByTestId("accounts-workspace")).toContainText(
    "暂无可靠物理终端证据",
  );
  await maybeCapture(page, "05-账号管理页.png");

  await page.getByRole("tab", { name: /策略管理/ }).click();
  await page.getByTestId("policy-back-to-list").click();
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(page.getByTestId("policy-list-mobile")).toBeVisible();
  const listMoreBtn = page.getByTestId("policy-list-more-actions-btn");
  await expect(listMoreBtn).toBeVisible();
  const listToolbarBox = await page
    .getByTestId("policy-list-toolbar")
    .boundingBox();
  expect(listToolbarBox!.height).toBeLessThanOrEqual(130);
  await listMoreBtn.focus();
  await page.keyboard.press("Enter");
  const listMenu = page.locator(".ant-dropdown-menu:visible");
  await expect(listMenu).toContainText("按策略反查");
  await expect(listMenu).toContainText("全局变更与回滚");
  await expect(listMenu).toContainText("规则集与出口库");
  await page.keyboard.press("Escape");
  await expect(listMenu).toHaveCount(0);
  const mobileListOverflow = await page.evaluate(
    () =>
      document.documentElement.scrollWidth -
      document.documentElement.clientWidth,
  );
  expect(mobileListOverflow).toBeLessThanOrEqual(2);
  await maybeCapture(page, "06-移动端-390-策略列表.png");

  await page.getByTestId("policy-row-global").click();
  await expect(page.getByTestId("policy-dag-mobile-list")).toBeVisible();
  const detailToolbarBox = await page
    .getByTestId("policy-detail-toolbar")
    .boundingBox();
  expect(detailToolbarBox!.height).toBeLessThanOrEqual(100);
  const detailMoreBtn = page.getByTestId("policy-detail-more-actions-btn");
  await expect(detailMoreBtn).toBeVisible();
  const mobileDagOverflow = await page.evaluate(
    () =>
      document.documentElement.scrollWidth -
      document.documentElement.clientWidth,
  );
  expect(mobileDagOverflow).toBeLessThanOrEqual(2);
  await maybeCapture(page, "07-移动端-390-策略DAG分组视图.png");
  await detailMoreBtn.focus();
  await page.keyboard.press("Enter");
  const detailMenu = page.locator(".ant-dropdown-menu:visible");
  await expect(detailMenu).toContainText("按策略反查");
  await expect(detailMenu).toContainText("全局变更与回滚");
  await expect(detailMenu).toContainText("规则集与出口库");
  await expect(detailMenu).toContainText("选路验证");
  await expect(detailMenu).toContainText("实测与拉取证据");
  await detailMenu.getByText("按策略反查").click();
  await expect(page.getByTestId("policy-impact-workspace")).toBeVisible();
  await page.locator(".ant-drawer-close").last().click();
  await expect(page.getByTestId("policy-impact-workspace")).toHaveCount(0);

  await page.setViewportSize({ width: 1440, height: 900 });
  await page.emulateMedia({ colorScheme: "dark", reducedMotion: "reduce" });
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  await expect(page.getByTestId("policy-dag-view")).toBeVisible();

  const darkSurfaceBg = await page
    .locator(".policy-topbar")
    .evaluate((el) => getComputedStyle(el).backgroundColor);
  expect(darkSurfaceBg).toBe("rgb(20, 20, 20)");

  await expect
    .poll(
      async () =>
        (
          await measureElementContrast(
            page,
            '[data-testid="dag-node-dns:cn"]',
            [20, 20, 20],
          )
        ).ratio,
    )
    .toBeGreaterThanOrEqual(4.5);

  const reducedMotionMetrics = await page
    .getByTestId("dag-node-dns:cn")
    .evaluate((el) => {
      const style = getComputedStyle(el);
      return {
        animationName: style.animationName,
        transitionDuration: style.transitionDuration,
      };
    });
  expect(reducedMotionMetrics.animationName).toBe("none");
  expect(reducedMotionMetrics.transitionDuration).toBe("0s");
  await maybeCapture(page, "08-暗色主题-DAG.png");
  expect(pageErrors).toEqual([]);
});

test("account management preserves credential issuance, profile download, edit, disable, rotate, revoke and jump-to-policy", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  const { deviceActions, pageErrors } = await installPolicyMocks(page);

  await page.goto("/_bifrost/policy");
  await page.getByRole("tab", { name: /Devices & Accounts/ }).click();
  await expect(page.getByTestId("accounts-credentials-panel")).toBeVisible();
  const noRecordPolicyRow = page
    .getByTestId("accounts-credentials-panel")
    .locator("table")
    .nth(1)
    .getByRole("row")
    .filter({ hasText: "Demo-Laptop-NoRecord" });
  await expect(noRecordPolicyRow).toContainText(
    "No verified physical terminal evidence",
  );

  await page.getByTestId("account-jump-policy-tuic/demo-tuic-01").click();
  await expect(page.getByTestId("policy-detail-view")).toBeVisible();
  await expect(page.getByTestId("policy-dag-view")).toContainText(
    "tuic/demo-tuic-01",
  );

  await page.getByRole("tab", { name: /Devices & Accounts/ }).click();
  await page.getByRole("button", { name: /New account$/ }).click();
  const dialog = page.getByRole("dialog");
  await dialog.locator("#name").fill("Guest tablet");
  await dialog.locator("#protocol").click();
  await page
    .locator(".ant-select-item-option-content")
    .filter({ hasText: /^TUIC/ })
    .click();
  await dialog.locator(".ant-modal-footer .ant-btn-primary").click();

  const row = page
    .getByTestId("accounts-credentials-panel")
    .locator("table")
    .first()
    .getByRole("row")
    .filter({ hasText: "Guest tablet" });
  await expect(row).toBeVisible();

  await row.getByRole("button", { name: /QR & files$/ }).click();
  // The fixture has a default gateway, so opening the dialog exports once.
  await expect(dialog.getByRole("button", { name: "Pause" })).toBeVisible();
  expect(deviceActions.map(({ action }) => action)).toEqual(["create", "export"]);
  expect(deviceActions[1].host).toBe("198.51.100.1");
  const address = dialog.getByRole("textbox", { name: "Server address" });
  await address.fill("vpn.example.test");
  await expect(dialog.getByRole("button", { name: "Pause" })).toHaveCount(0);
  await dialog.getByRole("button", { name: "Generate profile" }).click();
  await expect(dialog.getByText(/^1 \/ 2$/)).toBeVisible();
  await expect(dialog.getByText(/^2 \/ 2$/)).toBeVisible();
  await dialog.getByRole("button", { name: "Pause" }).click();
  await expect(dialog.getByRole("button", { name: "Resume" })).toBeVisible();

  for (const extension of ["json", "bpf"]) {
    const ready = page.waitForEvent("download");
    await dialog
      .getByRole("button", { name: new RegExp("Download ." + extension) })
      .click();
    const file = await ready;
    expect(file.suggestedFilename()).toMatch(
      new RegExp("^Bifrost-Guest_tablet-tuic-.+\\." + extension + "$"),
    );
    expect(await file.failure()).toBeNull();
    const downloadPath = await file.path();
    expect(downloadPath).toBeTruthy();
    const content = fs.readFileSync(downloadPath!);
    expect(content.byteLength).toBeGreaterThan(0);
    if (extension === "json") {
      const parsed = JSON.parse(content.toString("utf-8")) as {
        outbounds?: Array<{ type?: string; server?: string }>;
      };
      expect(parsed.outbounds?.[0]?.type).toBe("tuic");
      expect(parsed.outbounds?.[0]?.server).toBe("vpn.example.test");
    }
    await file.delete();
  }
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);

  const confirmPop = async () => {
    const popover = page.locator(".ant-popconfirm:visible");
    await popover.locator(".ant-btn-primary").click();
    await expect(popover).toHaveCount(0);
  };

  await row.getByRole("button", { name: "Edit" }).click();
  await dialog.locator("#name").fill("Guest tablet 2");
  await dialog.locator(".ant-modal-footer .ant-btn-primary").click();
  await expect(row).toContainText("Guest tablet 2");

  await row.getByRole("button", { name: "Disable" }).click();
  await confirmPop();
  await expect(row.getByRole("button", { name: /QR & files$/ })).toBeDisabled();

  await row.getByRole("button", { name: "Enable" }).click();
  await confirmPop();
  await expect(row.getByRole("button", { name: /QR & files$/ })).toBeEnabled();

  await row.getByRole("button", { name: /Reset|Rotate/ }).click();
  await confirmPop();

  await page.emulateMedia({ colorScheme: "dark" });
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  await row.getByRole("button", { name: "Delete" }).click();
  await confirmPop();
  await expect(row).toHaveCount(0);

  expect(deviceActions.map((entry) => entry.action)).toEqual([
    "create",
    "export",
    "export",
    "edit",
    "enable",
    "enable",
    "rotate",
    "delete",
  ]);
  expect(pageErrors).toEqual([]);
});
