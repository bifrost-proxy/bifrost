import { expect, test, type Page, type Route } from "@playwright/test";

async function fulfillJson(route: Route, body: unknown) {
  await route.fulfill({
    status: 200,
    contentType: "application/json",
    body: JSON.stringify(body),
  });
}

async function mockRedesignApis(page: Page, options?: { syncEnabled?: boolean }) {
  const syncEnabled = options?.syncEnabled ?? false;
  let helperAccessibility = false;
  await page.route("**/_bifrost/api/**", async (route) => {
    const url = new URL(route.request().url());
    const apiPath = url.pathname.replace(/^\/_bifrost\/api/, "");

    if (apiPath === "/security/csrf") {
      await fulfillJson(route, { csrf_token: "test-csrf-token" });
      return;
    }
    if (apiPath === "/auth/status") {
      await fulfillJson(route, { auth_required: false });
      return;
    }
    if (apiPath === "/sync/status") {
      await fulfillJson(route, {
        enabled: syncEnabled,
        auto_sync: false,
        remote_base_url: "https://sync.example.test",
        has_session: syncEnabled,
        reachable: syncEnabled,
        authorized: syncEnabled,
        syncing: false,
        reason: syncEnabled ? "ready" : "disabled",
        first_run_prompt_required: false,
        providers: [],
      });
      return;
    }
    if (apiPath === "/notifications/unread-count") {
      await fulfillJson(route, { unread_count: 3 });
      return;
    }
    if (apiPath === "/notifications/client-trust") {
      await fulfillJson(route, { items: [], untrusted_count: 0 });
      return;
    }
    if (apiPath === "/notifications") {
      await fulfillJson(route, { items: [], total: 0 });
      return;
    }
    if (apiPath === "/im-gateway/view-preview") {
      await fulfillJson(route, {
        web: { summary: { title: "Preview", body: "Sample" }, components: [], choices: [] },
        images: [], feishu: null, ticks: null, text: "Sample",
      });
      return;
    }
    if (apiPath === "/system/overview") {
      await fulfillJson(route, {
        server: { port: 9900, host: "127.0.0.1", version: "0.0.216", os: "macos", uptime_secs: 3600 },
        system: { version: "0.0.216", os: "macos", arch: "aarch64", uptime_secs: 3600 },
        rules: { total: 4, enabled: 2 },
        traffic: { recorded: 120 },
        metrics: {
          timestamp: Date.now(),
          active_connections: 6,
          total_requests: 320,
          total_flows: 14,
          qps: 4,
          max_qps: 18,
          bytes_sent: 102400,
          bytes_received: 512000,
          total_traffic_bytes: 614400,
          bytes_sent_rate: 1200,
          bytes_received_rate: 4800,
          max_bytes_sent_rate: 8000,
          max_bytes_received_rate: 24000,
          cpu_usage: 12.4,
          memory_used: 256 * 1024 * 1024,
          memory_total: 16 * 1024 * 1024 * 1024,
          memory_usage_percent: 1.6,
        },
        pending_authorizations: 0,
      });
      return;
    }
    if (apiPath === "/metrics/usage") {
      await fulfillJson(route, {
        accounts: [],
        devices: [],
        hosts: [],
        client_ips: [],
        total: {
          requests: 320,
          flows: 14,
          upload_bytes: 102400,
          download_bytes: 512000,
          upload_bps: 1200,
          download_bps: 4800,
        },
        window_seconds: 5,
      });
      return;
    }
    if (apiPath === "/metrics/history") {
      await fulfillJson(route, []);
      return;
    }
    if (apiPath === "/metrics/apps" || apiPath === "/metrics/hosts") {
      await fulfillJson(route, {
        items: [],
        summary: {
          total: 0,
          requests: 0,
          bytes_sent: 0,
          bytes_received: 0,
          total_traffic_bytes: 0,
        },
      });
      return;
    }
    if (apiPath === "/im-gateway/agent/session-summaries") {
      await fulfillJson(route, {
        items: [],
        summary: { running_count: 0, total_count: 0, active_runners: [] },
        next_cursor: null,
        updated_at: Math.floor(Date.now() / 1000),
      });
      return;
    }
    if (apiPath === "/config/performance") {
      await fulfillJson(route, {
        traffic: {
          max_records: 5000,
          max_db_size_bytes: 1024 * 1024 * 1024,
          max_body_memory_size: 512 * 1024,
          max_body_buffer_size: 10 * 1024 * 1024,
          max_body_probe_size: 64 * 1024,
          binary_traffic_performance_mode: true,
          file_retention_days: 7,
          super_performance_mode: false,
          inject_bifrost_badge: true,
          process_attribution: "full",
        },
        breakpoint: {
          timeout_ms: 30000,
          timeout_min_ms: 5000,
          timeout_max_ms: 120000,
        },
        storage: {
          body_cache_bytes: 0,
          body_cache_files: 0,
          ws_frames_bytes: 0,
          ws_frames_connections: 0,
          ws_payload_bytes: 0,
          total_bytes: 0,
        },
      });
      return;
    }
    if (apiPath === "/config") {
      await fulfillJson(route, {
        port: 9900,
        host: "127.0.0.1",
        tray: {
          enabled: true,
          supported: true,
          system_stats_supported: true,
          show_system_stats: false,
          system_stats_items: {
            cpu: true,
            memory: true,
            disk: false,
            upload: true,
            download: true,
          },
        },
      });
      return;
    }
    if (apiPath === "/config/tls") {
      await fulfillJson(route, {
        enable_tls_interception: false,
        intercept_exclude: [],
        intercept_include: [],
        app_intercept_exclude: [],
        app_intercept_include: [],
        ip_intercept_exclude: [],
        ip_intercept_include: [],
        unsafe_ssl: false,
        disconnect_on_config_change: true,
      });
      return;
    }
    if (apiPath === "/whitelist") {
      await fulfillJson(route, {
        mode: "local_only",
        allow_lan: false,
        whitelist: [],
        temporary_whitelist: [],
        session_denied: [],
        userpass: { enabled: false, loopback_requires_auth: false, accounts: [] },
      });
      return;
    }
    if (apiPath === "/auth/remote-access") {
      await fulfillJson(route, {
        enabled: false,
        username: "admin",
        password_set: false,
        failed_attempts: 0,
        locked_out: false,
      });
      return;
    }
    if (apiPath === "/auth/login-audit") {
      await fulfillJson(route, { items: [], total: 0 });
      return;
    }
    if (apiPath === "/groups") {
      await fulfillJson(route, { list: [], total: 0 });
      return;
    }
    if (apiPath === "/rules") {
      await fulfillJson(route, []);
      return;
    }
    if (apiPath === "/replay/groups") {
      return fulfillJson(route, { groups: [] });
    }
    if (apiPath === "/replay/requests") {
      return fulfillJson(route, { requests: [], total: 0, max_requests: 100 });
    }
    if (apiPath === "/devtools/pages") {
      return fulfillJson(route, { pages: [] });
    }
    if (apiPath === "/vpn-client") {
      return fulfillJson(route, {
        system: false,
        running: false,
        selection: null,
        profiles: [],
        error: null,
        status: null,
      });
    }
    if (apiPath === "/values") {
      await fulfillJson(route, { values: [] });
      return;
    }
    if (apiPath === "/rules/active-summary") {
      await fulfillJson(route, {
        total: 0,
        rules: [],
        variable_conflicts: [],
        merged_content: "",
      });
      return;
    }
    if (apiPath === "/remote-invoke/pairings/pending") {
      await fulfillJson(route, { pairings: [] });
      return;
    }
    if (apiPath === "/whitelist/pending" || apiPath === "/config/ip-tls/pending") {
      await fulfillJson(route, []);
      return;
    }
    if (apiPath === "/ports") {
      await fulfillJson(route, []);
      return;
    }
    if (apiPath === "/scripts") {
      await fulfillJson(route, { request: [], response: [], decode: [] });
      return;
    }
    if (apiPath === "/syntax") {
      await fulfillJson(route, {
        protocols: [],
        protocol_aliases: {},
        filter_specs: [],
        template_variables: [],
      });
      return;
    }
    if (apiPath === "/proxy/address") {
      await fulfillJson(route, { port: 9900, local_ips: [], addresses: [] });
      return;
    }
    if (apiPath === "/proxy/system") {
      await fulfillJson(route, {
        supported: true,
        enabled: false,
        host: "127.0.0.1",
        port: 9900,
        bypass: "",
        managed_by_bifrost: false,
        configured_enabled: false,
      });
      return;
    }
    if (apiPath === "/proxy/cli") {
      await fulfillJson(route, { enabled: false, shell: "", config_files: [], proxy_url: "127.0.0.1:9900" });
      return;
    }
    if (apiPath === "/system/version-check") {
      await fulfillJson(route, {
        has_update: false,
        current_version: "0.0.216",
        latest_version: null,
        release_highlights: [],
        release_url: null,
        checked_at: "2026-12-25T00:00:00Z",
      });
      return;
    }
    if (apiPath === "/remote-invoke/automation/permissions/open") {
      const request = route.request().postDataJSON();
      helperAccessibility =
        request.target === "helper" && request.permission_id === "accessibility";
      await fulfillJson(route, {
        ...request,
        success: helperAccessibility,
        opened_url: "x-apple.systempreferences:",
      });
      return;
    }
    if (apiPath === "/remote-invoke/automation/status") {
      await fulfillJson(route, {
        permissions: {
          platform: "macos",
          carrier: { kind: "desktop_app", display_name: "Bifrost.app", executable_path: "/usr/local/bin/bifrost" },
          computer_use_supported: true,
          computer_use_ready: false,
          items: [],
        },
        browser: { enabled: false, endpoint: "", connected: false, open_tabs: 0, installed_browsers: [], managed_profile_dir: "" },
        config: {
          computer_use: { enabled: false, allowed_apps: [], blocked_apps: [], max_screenshot_width: 1920 },
          browser_use: { enabled: false, managed_cdp_port: 9222, preferred_browser: "auto", use_bifrost_proxy: false, allowed_origins: [], headless: false },
          onboarding: { dismissed: true },
        },
        abort: { aborted: false },
        approvals: { always: [], session: [], denied: [], pending: [] },
        cua_helper: {
          installed: true,
          app_path: "Bifrost Computer Use.app",
          bundle_id: "com.bifrost.computer-use",
          signed: true,
          running: true,
          pid: helperAccessibility ? 102 : 101,
          accessibility_trusted: helperAccessibility,
          screen_recording_granted: true,
          automation_permission: "unknown",
          overlay_available: true,
        },
        local_agents: [],
        should_prompt_onboarding: false,
      });
      return;
    }
    if (apiPath === "/remote-invoke/automation/helper/status") {
      await fulfillJson(route, { available: false, running: false });
      return;
    }
    if (apiPath === "/power/status") {
      await fulfillJson(route, { supported: false, enabled: false, mode: "off", active: false });
      return;
    }
    if (apiPath === "/config/vpn/listeners") {
      await fulfillJson(route, []);
      return;
    }
    if (apiPath === "/config/vpn/listeners/manage") {
      await fulfillJson(route, { listeners: [] });
      return;
    }
    if (apiPath === "/config/vpn/quic/connections") {
      await fulfillJson(route, { items: [], total: 0, page: 1, page_size: 20 });
      return;
    }
    if (apiPath === "/policy/devices") {
      await fulfillJson(route, { revision: 0, listeners: [], rows: [] });
      return;
    }
    if (apiPath === "/policy/stats") {
      await fulfillJson(route, { exits: [], rules: [] });
      return;
    }
    if (apiPath === "/cert/proxy") {
      await fulfillJson(route, []);
      return;
    }
    if (apiPath === "/remote-invoke/status") {
      await fulfillJson(route, { state: "disconnected", connected: false, discovery: { active: false } });
      return;
    }
    if (apiPath === "/remote-invoke/grants") {
      await fulfillJson(route, { grants: [] });
      return;
    }
    if (apiPath === "/remote-invoke/calls") {
      await fulfillJson(route, { calls: [] });
      return;
    }
    if (apiPath === "/remote-invoke/ssh-key") {
      await fulfillJson(route, { configured: false });
      return;
    }
    if (apiPath === "/remote-invoke/shell-config") {
      await fulfillJson(route, { enabled: false, mode: "policy", profiles: [], policies: [], version: 1 });
      return;
    }
    if (apiPath === "/remote-invoke/file-access-config") {
      await fulfillJson(route, { enabled: false, default_access: "none", roots: [], grants: [] });
      return;
    }
    if (apiPath === "/policy") {
      await fulfillJson(route, {
        revision: 1,
        document: {
          nodes: [],
          sets: [],
          groups: [],
          routes: [],
          bindings: [],
          plans: [],
          assignments: [],
        },
        history: [],
      });
      return;
    }
    await fulfillJson(route, {});
  });
}

test("6-tab sidebar, Toolbox hub with ion hover, Observe views, and slim 5-tab Settings", async ({
  page,
}) => {
  await page.addLocatorHandler(
    page.getByRole("dialog").filter({ hasText: /Install Bifrost CA/ }),
    async (dialog) => {
      await dialog.getByRole("button", { name: "Not now" }).click();
    },
  );
  await mockRedesignApis(page, { syncEnabled: true });
  await page.setViewportSize({ width: 1400, height: 900 });

  await page.goto("/_bifrost/toolbox");
  await expect(page.getByTestId("toolbox-page")).toBeVisible();

  await expect(page.locator("[data-tauri-drag-region]")).toHaveCount(0);
  await expect(page.getByTestId("desktop-window-control-spacer")).toHaveCount(0);

  // Verify exact 6 primary sidebar tabs
  const navLabels = await page
    .getByTestId("app-sidebar-nav-item")
    .evaluateAll((nodes) =>
      nodes.map((node) => node.getAttribute("data-nav-label")),
    );
  expect(navLabels).toEqual([
    "Activity",
    "Network",
    "Rules",
    "Observe",
    "Toolbox",
    "Settings",
  ]);

  // Bottom sidebar notification bell shows unread badge and navigates to /notifications
  const notifyBtn = page.getByTestId("app-sidebar-notifications");
  await expect(notifyBtn).toBeVisible();
  await expect(notifyBtn).toContainText("3");

  // Toolbox groups and 11 cards
  await expect(page.getByTestId("toolbox-group-proxy-debug")).toBeVisible();
  await expect(page.getByTestId("toolbox-group-remote-ai")).toBeVisible();
  for (const id of [
    "values",
    "scripts",
    "replay",
    "devtools",
    "vpn-client",
    "policy",
    "remote-invoke",
    "automation",
    "ai",
    "view-preview",
    "plugins",
  ]) {
    await expect(page.getByTestId(`toolbox-card-${id}`)).toBeVisible();
  }

  // Hover activates cursor spotlight/tilt state on card with homepage prism backdrop (zero particle canvases)
  const replayCard = page.getByTestId("toolbox-card-replay");
  await replayCard.hover();
  await expect(replayCard).toHaveAttribute("data-hovered", "true");
  await expect(page.getByTestId("toolbox-prism-canvas")).toBeVisible();
  await expect(page.getByTestId("toolbox-ion-bg-canvas")).toHaveCount(0);
  await expect(page.getByTestId("toolbox-ion-fg-canvas")).toHaveCount(0);

  // Entering a tool renders unified breadcrumb and keeps Toolbox highlighted
  await page.getByTestId("toolbox-card-values").click();
  await expect(page).toHaveURL(/\/_bifrost\/values$/);
  await expect(page.getByTestId("toolbox-breadcrumb")).toBeVisible();
  await expect(page.getByTestId("toolbox-prism-canvas")).toHaveCount(0);
  await expect(
    page.locator('[data-testid="app-sidebar-nav-item"][data-nav-label="Toolbox"]'),
  ).toHaveAttribute("aria-current", "page");
  await page.getByTestId("toolbox-back-link").click();
  await expect(page).toHaveURL(/\/_bifrost\/toolbox$/);

  // Legacy redirects
  await page.goto("/_bifrost/settings?tab=metrics&view=health");
  await expect(page).toHaveURL(/\/_bifrost\/observe\?view=health$/);
  await expect(page.getByTestId("observe-page")).toBeVisible();
  await expect(page.getByTestId("metrics-health")).toBeVisible();

  await page.goto("/_bifrost/settings?tab=policy");
  await expect(page).toHaveURL(/\/_bifrost\/policy$/);
  await expect(page.getByTestId("toolbox-breadcrumb")).toBeVisible();

  await page.goto("/_bifrost/settings?tab=remote-invoke");
  await expect(page).toHaveURL(/\/_bifrost\/remote-invoke$/);
  await expect(page.getByTestId("toolbox-breadcrumb")).toBeVisible();

  // Slim 5-tab Settings
  await page.goto("/_bifrost/settings");
  const settingsTabs = page.locator(".settings-tabs > .ant-tabs-nav [role='tab']");
  await expect(settingsTabs).toHaveCount(5);

  // Legacy mapped tabs
  await page.goto("/_bifrost/settings?tab=remote");
  await expect(page.getByTestId("settings-security-tab")).toBeVisible();

  await page.goto("/_bifrost/settings?tab=language");
  await expect(page.getByTestId("settings-general-tab")).toBeVisible();
  await expect(page.getByTestId("settings-language-select")).toBeVisible();
  await expect(page.getByTestId("settings-theme-select")).toBeVisible();

  // Cloud Groups switcher inside Rules when sync is enabled
  await page.goto("/_bifrost/rules");
  await expect(page.getByTestId("rules-view-switcher")).toBeVisible();
});

test("toolbox routes have one return link and an explicit scroll container", async ({
  page,
}) => {
  await page.routeWebSocket("**/_bifrost/api/push**", () => {});
  await mockRedesignApis(page);
  await page.setViewportSize({ width: 1180, height: 540 });
  await page.goto("/_bifrost/toolbox");
  const cards = page.locator('[data-testid^="toolbox-card-"]');
  await expect(cards).toHaveCount(11);
  const pageScroll = new Set(["vpn-client", "automation", "remote-invoke", "view-preview"]);
  for (const card of await cards.all()) {
    const id = (await card.getAttribute("data-testid"))!.slice(
      "toolbox-card-".length,
    );
    await card.click();
    const breadcrumb = page.getByTestId("toolbox-breadcrumb");
    await expect(breadcrumb).toHaveCount(1);
    await expect(breadcrumb.getByRole("link")).toHaveCount(1);
    if (id === "plugins") {
      const login = page.locator("#token");
      await expect(login).toBeVisible();
      await expect(login.locator("xpath=ancestor::main[1]")).toHaveCSS(
        "overflow-y",
        "auto",
      );
    } else if (id === "ai") {
      await expect(page.getByTestId("ai-module-hub")).toHaveCSS(
        "overflow-y",
        "auto",
      );
    } else {
      await expect(page.getByTestId("toolbox-tool-body")).toHaveCSS(
        "overflow-y",
        pageScroll.has(id) ? "auto" : "hidden",
      );
    }
    if (id === "policy") {
      const center = page.getByTestId("policy-center-root");
      await expect(
        center.getByRole("heading", { name: "Policies", exact: true }),
      ).toHaveCount(1);
      await expect(center).toHaveCSS("overflow-y", "auto");
      await center.getByRole("tab", { name: /Devices & Accounts/ }).click();
      await expect(center.getByTestId("accounts-workspace")).toBeVisible();
      await expect(
        center.getByRole("heading", {
          name: "Devices & Accounts",
          exact: true,
        }),
      ).toHaveCount(0);
    }
    await breadcrumb.getByTestId("toolbox-back-link").click();
    await expect(page.getByTestId("toolbox-page")).toBeVisible();
  }
});

for (const colorScheme of ["light", "dark"] as const) {
  test(`local automation is independent of Remote Invoke (${colorScheme})`, async ({
    page,
  }) => {
    // Keep physical device discovery from opening a certificate prompt over the test.
    await page.routeWebSocket("**/_bifrost/api/push**", () => {});
    await mockRedesignApis(page, { syncEnabled: false });
    await page.emulateMedia({ colorScheme });
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto("/_bifrost/toolbox");
    const group = page.getByTestId("toolbox-group-remote-ai");
    const card = group.getByTestId("toolbox-card-automation");
    await expect(card).toContainText("Computer Use & Browser Use");
    await card.click();
    await expect(page).toHaveURL(/\/_bifrost\/automation$/);
    await expect(page.getByTestId("toolbox-breadcrumb-current")).toHaveText(
      "Computer Use & Browser Use",
    );
    await expect(
      page.locator(
        '[data-testid="app-sidebar-nav-item"][data-nav-label="Toolbox"]',
      ),
    ).toHaveAttribute("aria-current", "page");
    const panel = page.getByTestId("automation-panel");
    await expect(
      panel.getByText("Computer Use", { exact: true }),
    ).toBeVisible();
    await expect(panel.getByText("Browser Use (Extension / CDP)", { exact: true })).toBeVisible();
    await expect(
      panel.getByRole("button", { name: "Emergency Stop" }),
    ).toBeVisible();
    await expect(
      panel.getByRole("button", { name: "Save Automation Policy" }),
    ).toBeVisible();
    await expect(page.getByTestId("settings-remote-invoke-tab")).toHaveCount(0);
    await panel.getByPlaceholder("e.g. Safari, com.google.*").fill("Safari");
    await expect(panel).not.toContainText("Bifrost.app");
    await expect(panel.getByText("Bifrost Computer Use.app")).toHaveCount(1);
    await expect(panel.getByTestId(/^automation-permission-item-/)).toHaveCount(3);
    await expect(panel.getByTestId("automation-authorize-screen_recording")).toHaveText(
      "Open Settings",
    );
    const access = panel.getByTestId("automation-authorize-accessibility");
    await expect(access).toHaveText("Authorize");
    await access.click();
    await expect(access).toHaveText("Open Settings");
    await expect(panel).toContainText("Permissions Ready");
    await panel
      .getByPlaceholder("http://127.0.0.1:9222")
      .fill("http://localhost:9223");
    const saved = page.waitForRequest(
      (req) =>
        new URL(req.url()).pathname.endsWith("/automation/config") &&
        req.method() === "PUT",
    );
    await panel.getByRole("button", { name: "Save Automation Policy" }).click();
    expect((await saved).postDataJSON()).toMatchObject({
      computer_use: { allowed_apps: ["Safari"] },
      browser_use: { cdp_endpoint: "http://localhost:9223" },
    });

    await page.getByTestId("toolbox-back-link").click();
    await group.getByTestId("toolbox-card-remote-invoke").click();
    await expect(
      page.getByTestId("settings-remote-invoke-grants-card"),
    ).toBeVisible();
    await expect(panel).toHaveCount(0);
    await page
      .getByRole("link", { name: "Configure Computer Use & Browser Use" })
      .click();
    await expect(panel).toBeVisible();
    await page.setViewportSize({ width: 390, height: 844 });
    await page.reload();
    await expect(panel).toBeVisible();
    await expect(
      panel.getByRole("button", { name: "Emergency Stop" }),
    ).toBeInViewport({ ratio: 1 });
  });
}
