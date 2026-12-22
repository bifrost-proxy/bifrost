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

  return { state, explainCalls, rollbackCalls, deviceActions, pageErrors };
}

async function maybeCapture(page: Page, filename: string) {
  const dir = process.env.POLICY_CAPTURE_SCREENSHOTS_DIR;
  if (!dir) return;
  fs.mkdirSync(dir, { recursive: true });
  await page.screenshot({ path: path.join(dir, filename), fullPage: false });
}

test("overview tri-state separation, semantic guardrails, anomaly filters, 4-stage interactive graph, keyboard nav, accessible list and dual-track explain", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 920 });
  const { explainCalls, pageErrors } = await installPolicyMocks(page);

  await page.goto("/_bifrost/policy");
  await expect(page).toHaveURL(/settings\?tab=policy/);
  await expect(page.getByTestId("policy-overview-workspace")).toBeVisible();
  await expect(page.getByTestId("policy-revision-tag")).toContainText(
    "v12 · Published",
  );

  const kpiGrid = page.getByTestId("policy-kpi-grid");
  await expect(kpiGrid).toContainText("v12");
  await expect(kpiGrid).toContainText("1 / 7");
  await expect(kpiGrid).toContainText("Unconfirmed");
  await expect(kpiGrid).toContainText("3 / 8");

  await expect(
    page
      .getByText("missing records do not prove fetch failure", {
        exact: false,
      })
      .first(),
  ).toBeVisible();
  await expect(
    page
      .getByText("partial fetch does not prove a legacy template", {
        exact: false,
      })
      .first(),
  ).toBeVisible();
  await expect(
    page.getByText("Device activation unconfirmed (no SFM receipt)").first(),
  ).toBeVisible();

  await maybeCapture(page, "01-overview-light-en.png");

  await page.getByTestId("policy-filter-version_mixed").click();
  await expect(
    page.getByRole("row").filter({ hasText: "Demo-MacBook-Work" }),
  ).toBeVisible();
  await expect(
    page.getByRole("row").filter({ hasText: "Demo-iPhone-Daily" }),
  ).toHaveCount(0);

  await page.getByTestId("policy-filter-no_fetch_recorded").click();
  await expect(
    page.getByRole("row").filter({ hasText: "Demo-Laptop-NoRecord" }),
  ).toBeVisible();

  await page.getByTestId("policy-filter-partial_fetch").click();
  await expect(
    page.getByRole("row").filter({ hasText: "Demo-Phone-Partial" }),
  ).toBeVisible();

  await page.getByTestId("policy-filter-all").click();
  await page
    .getByRole("row")
    .filter({ hasText: "Demo-iPhone-Daily" })
    .click();
  await expect(page.getByTestId("policy-device-trace")).toContainText(
    "Demo-iPhone-Daily",
  );

  const stage1 = page.getByTestId("policy-stage-node-1");
  const stage2 = page.getByTestId("policy-stage-node-2");
  const stage4 = page.getByTestId("policy-stage-node-4");
  await stage1.click();
  await expect(stage1).toHaveAttribute("aria-pressed", "true");
  await expect(page.getByTestId("policy-stage-inspector")).toContainText(
    "Stage 1 · Policy Sources",
  );
  await expect(
    page.locator(".policy-connector-slot.is-highlighted"),
  ).toHaveCount(1);

  await stage1.focus();
  await page.keyboard.press("ArrowRight");
  await expect(stage2).toHaveAttribute("aria-pressed", "true");
  await expect(page.getByTestId("policy-stage-inspector")).toContainText(
    "Stage 2 · Rule Overrides",
  );
  await expect(
    page.locator(".policy-connector-slot.is-highlighted"),
  ).toHaveCount(2);

  await page.keyboard.press("End");
  await expect(stage4).toHaveAttribute("aria-pressed", "true");
  await expect(page.getByTestId("policy-feeds-ledger")).toBeVisible();
  await page.getByTestId("policy-device-trace").scrollIntoViewIfNeeded();
  await maybeCapture(page, "06-trace-graph-light-en.png");

  await page.getByText("Accessible List", { exact: true }).click();
  await expect(
    page.getByTestId("policy-accessible-stage-list"),
  ).toBeVisible();
  await page
    .getByTestId("policy-accessible-stage-list")
    .getByRole("row")
    .filter({ hasText: "Rule Overrides" })
    .click();
  await expect(page.getByTestId("policy-stage-inspector")).toContainText(
    "Stage 2 · Rule Overrides",
  );

  await page.getByText("With raw keys", { exact: true }).click();
  const firstRawCode = page.locator(".policy-raw-code").first();
  await expect(firstRawCode).toBeVisible();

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
  await expect(page.getByTestId("policy-observed-track")).toContainText("142");
  await expect(page.getByTestId("policy-observed-track")).toContainText(
    "never pass through Bifrost gateway",
  );

  await page.getByRole("button", { name: /Why "Unconfirmed"\?/ }).click();
  await expect(page.getByRole("dialog")).toContainText(
    "Downloaded ≠ Applied by the client.",
  );
  await page.keyboard.press("Escape");
  expect(explainCalls.length).toBeGreaterThan(0);
  expect(pageErrors).toEqual([]);
});

test("policy reverse impact lookup, draft semantic diff with unmatched default exit warning, publish, rollback and existing config/JSON/accounts", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 920 });
  const { state, rollbackCalls, pageErrors } = await installPolicyMocks(page);
  const expectedV11Doc = structuredClone(state.snapshot.history[0][1]);

  await page.goto("/_bifrost/policy");
  await page.getByRole("tab", { name: /Policy Impact/ }).click();
  await expect(page.getByTestId("policy-impact-workspace")).toBeVisible();
  await page.getByTestId("policy-impact-item-plan:work-default").click();
  await expect(page.getByTestId("policy-impact-detail")).toContainText(
    "Priority step 3",
  );
  await expect(page.getByTestId("policy-impact-detail")).toContainText(
    "Partially overridden",
  );
  await expect(page.getByTestId("policy-impact-detail")).toContainText(
    "Bypassed by fixed exit",
  );
  await maybeCapture(page, "02-impact-light-en.png");

  await page.getByTestId("policy-impact-item-node:sg-edge").click();
  await expect(page.getByTestId("policy-impact-detail")).toContainText(
    "Pinned fixed exit",
  );

  await page
    .getByTestId("policy-impact-detail")
    .getByRole("row")
    .filter({ hasText: "Demo-iPhone-Daily" })
    .getByRole("button", { name: /Trace device/ })
    .click();
  await expect(page.getByTestId("policy-overview-workspace")).toBeVisible();

  await page.getByRole("tab", { name: /Config & Accounts/ }).click();
  await expect(page.getByRole("button", { name: /New account$/ })).toBeVisible();
  await expect(
    page.getByRole("button", { name: /QR & files$/ }).first(),
  ).toBeVisible();

  await page.getByRole("tab", { name: /Rule sets/ }).click();
  await page
    .getByRole("row")
    .filter({ hasText: "media-ai" })
    .getByRole("button", { name: "Edit" })
    .click();
  const editDialog = page.getByRole("dialog");
  await editDialog
    .locator("#entries")
    .fill("chat.ai.example\nvideo.media.example\n192.0.2.0/24");
  await editDialog.locator(".ant-btn-primary").click();

  await expect(page.getByTestId("policy-revision-tag")).toContainText(
    "v12 · Draft",
  );
  await page.getByTestId("policy-draft-preview-btn").click();
  await expect(page.getByTestId("policy-changes-workspace")).toBeVisible();
  await expect(
    page.getByRole("tab", { name: /Changes & Rollback/ }),
  ).toHaveAttribute("aria-selected", "true");
  await expect(page.getByTestId("policy-default-exit-warning")).toContainText(
    "docs.dev.example",
  );
  await expect(page.getByTestId("policy-default-exit-warning")).toContainText(
    "final: DIRECT",
  );
  await expect(page.getByTestId("policy-default-exit-warning")).toContainText(
    "inherit",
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
  await expect(page.getByTestId("policy-rollback-evidence")).not.toContainText(
    "currently on v12",
  );
  await expect(page.getByTestId("policy-changes-workspace")).toContainText(
    "Discard or publish draft edits before rolling back.",
  );
  await expect(page.getByTestId("policy-rollback-restore-v11")).toBeDisabled();
  await page
    .getByTestId("policy-changes-workspace")
    .getByText(/Draft Publish/)
    .click();
  await maybeCapture(page, "03-changes-diff-light-en.png");

  await page.getByRole("button", { name: "Publish", exact: true }).click();
  const publishDialog = page.getByRole("dialog");
  await expect(publishDialog).toContainText("docs.dev.example");
  await publishDialog
    .getByRole("button", { name: /Confirm Publish v13/ })
    .click();
  await expect(page.getByTestId("policy-revision-tag")).toContainText(
    "v13 · Published",
  );

  await page.getByRole("tab", { name: /Changes & Rollback/ }).click();
  await expect(page.getByTestId("policy-changes-workspace")).toContainText(
    "Shared plans 1",
  );
  await expect(page.getByTestId("policy-changes-workspace")).toContainText(
    "Account policies",
  );
  await expect(page.getByTestId("policy-changes-workspace")).toContainText(
    "Credentials never roll back",
  );
  await expect(page.getByTestId("policy-rollback-evidence")).toContainText(
    "v13 pull evidence across 7 auto-routed device(s): 0 complete (15/15) · 0 partial/mixed · 7 without v13 pull evidence",
  );
  await expect(page.getByTestId("policy-rollback-restore-v12")).toBeEnabled();
  await expect(page.getByTestId("policy-rollback-restore-v11")).toBeDisabled();

  await page.getByTestId("policy-rollback-restore-v12").click();
  await expect(
    page.getByRole("button", { name: "Confirm Restore v12 → v14" }),
  ).toBeVisible();
  await page.getByTestId("policy-rollback-preview-v11").click();
  await expect(
    page.getByRole("button", { name: "Confirm Restore v12 → v14" }),
  ).toHaveCount(0);
  expect(rollbackCalls).toEqual([]);
  await expect(page.getByTestId("policy-rollback-restore-v12")).toBeDisabled();
  await expect(page.getByTestId("policy-rollback-restore-v11")).toBeEnabled();
  await expect(page.getByTestId("policy-changes-workspace")).toContainText(
    "Current v13 → Target v11 (published as v14)",
  );

  await page.getByTestId("policy-rollback-restore-v11").click();
  await page.getByRole("button", { name: "Confirm Restore v11 → v14" }).click();
  await expect(page.getByTestId("policy-revision-tag")).toContainText(
    "v14 · Published",
  );
  expect(rollbackCalls).toEqual([{ revision: 13, to: 11 }]);
  expect(state.snapshot.revision).toBe(14);
  expect(state.snapshot.document).toEqual(expectedV11Doc);

  await page.getByRole("tab", { name: /Config & Accounts/ }).click();
  await page.getByRole("tab", { name: /Shared plans/ }).click();
  await page.getByRole("button", { name: /Add$/ }).click();
  const planDialog = page.getByRole("dialog");
  await planDialog.locator("#id").fill("qa-plan");
  await planDialog.getByText("Add rule").click();
  await planDialog
    .getByPlaceholder(/example.org \/ 192/)
    .fill("qa.test.example");
  await planDialog.locator("#rules_0_target").click();
  await page
    .locator(".ant-select-item-option-content:visible")
    .getByText("Device direct", { exact: true })
    .click();
  await planDialog.getByText("Save to draft").click();
  await expect(planDialog).toBeHidden();
  await expect(page.getByRole("cell", { name: /^qa-plan\b/ })).toBeVisible();
  await page.getByRole("button", { name: "Discard" }).click();
  await expect(page.getByRole("cell", { name: /^qa-plan\b/ })).toHaveCount(0);

  await page.getByRole("button", { name: "JSON" }).click();
  const jsonDialog = page.getByRole("dialog");
  await expect(
    jsonDialog.getByRole("button", { name: /Download \.json/ }),
  ).toBeVisible();
  await expect(
    jsonDialog.getByRole("button", { name: /Import \.json/ }),
  ).toBeVisible();
  await page.keyboard.press("Escape");
  expect(pageErrors).toEqual([]);
});

test("dark theme, zh-CN locale, 390px narrow mobile layout and prefers-reduced-motion", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 920 });
  const { pageErrors } = await installPolicyMocks(page);

  await page.addInitScript(() => {
    window.localStorage.setItem(
      "bifrost-locale",
      JSON.stringify({ state: { locale: "zh-CN" }, version: 0 }),
    );
    window.localStorage.setItem(
      "bifrost-theme",
      JSON.stringify({ state: { mode: "dark" }, version: 0 }),
    );
  });
  await page.emulateMedia({ colorScheme: "dark", reducedMotion: "reduce" });

  await page.goto("/_bifrost/policy");
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  await expect(page.getByTestId("policy-overview-workspace")).toBeVisible();
  await expect(page.getByTestId("policy-center-root")).toContainText(
    "总览与设备追踪",
  );
  await expect(page.getByTestId("policy-center-root")).toContainText(
    "设备生效未确认",
  );
  await expect(page.getByTestId("policy-center-root")).not.toContainText(
    "policy.",
  );

  await page.getByRole("tab", { name: /变更预览与回滚/ }).click();
  await expect(page.getByTestId("policy-rollback-evidence")).toContainText(
    "v12 拉取证据（7 台自动分流设备）：完整拉取 (15/15) 1 台 · 部分/混版拉取 3 台 · 无 v12 拉取证据 3 台",
  );
  await expect(page.getByTestId("policy-rollback-evidence")).toContainText(
    "无法确认客户端已应用",
  );
  await expect(page.getByTestId("policy-rollback-evidence")).toContainText(
    "不保证",
  );
  await expect(page.getByTestId("policy-center-root")).not.toContainText(
    "policy.",
  );
  await page.getByRole("tab", { name: /总览与设备追踪/ }).click();

  const darkSurfaceBg = await page
    .locator(".policy-topbar")
    .evaluate((el) => getComputedStyle(el).backgroundColor);
  expect(darkSurfaceBg).toBe("rgb(21, 29, 26)");

  const reducedMotionMetrics = await page
    .getByTestId("policy-stage-node-1")
    .evaluate((el) => {
      const style = getComputedStyle(el);
      return {
        animationName: style.animationName,
        transitionDuration: style.transitionDuration,
      };
    });
  expect(reducedMotionMetrics.animationName).toBe("none");
  expect(reducedMotionMetrics.transitionDuration).toBe("0s");

  await maybeCapture(page, "04-overview-dark-zh.png");

  await page.setViewportSize({ width: 390, height: 844 });
  await expect(
    page.getByRole("combobox", { name: "策略中心" }),
  ).toBeVisible();
  const overflowPx = await page.evaluate(
    () =>
      document.documentElement.scrollWidth -
      document.documentElement.clientWidth,
  );
  expect(overflowPx).toBeLessThanOrEqual(2);
  await maybeCapture(page, "05-mobile-390-dark-zh.png");
  expect(pageErrors).toEqual([]);
});

test("device issuance, profile download, edit, disable, rotate and revoke under redesigned Config & Accounts", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 920 });
  const { deviceActions, pageErrors } = await installPolicyMocks(page);

  await page.goto("/_bifrost/policy");
  await page.getByRole("tab", { name: /Config & Accounts/ }).click();
  await page.getByRole("button", { name: /New account$/ }).click();
  const dialog = page.getByRole("dialog");
  await dialog.locator("#name").fill("Guest tablet");
  await dialog.locator("#protocol").click();
  await page
    .locator(".ant-select-item-option-content")
    .filter({ hasText: /^TUIC/ })
    .click();
  await dialog.locator(".ant-modal-footer .ant-btn-primary").click();

  const row = page.getByRole("row").filter({ hasText: "Guest tablet" });
  await expect(row).toBeVisible();

  await row.getByRole("button", { name: /QR & files$/ }).click();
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
        outbounds?: Array<{ type?: string }>;
      };
      expect(parsed.outbounds?.[0]?.type).toBe("tuic");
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
    "edit",
    "enable",
    "enable",
    "rotate",
    "delete",
  ]);
  expect(pageErrors).toEqual([]);
});
