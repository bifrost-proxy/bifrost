// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { ConfigProvider, theme } from "antd";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import * as remoteInvokeApi from "../../api/remoteInvoke";
import { PERMISSION_REFRESH_POLL_INTERVAL_MS } from "../../utils/automationPermissions";
import AutomationPanel from "./index";

vi.mock("../../api/remoteInvoke", async () => {
  const actual = await vi.importActual<typeof import("../../api/remoteInvoke")>(
    "../../api/remoteInvoke",
  );
  return {
    ...actual,
    getAutomationStatus: vi.fn(),
    getCuaHelperStatus: vi.fn(),
    openAutomationPermission: vi.fn(),
    installCuaHelperApp: vi.fn(),
    launchCuaHelperApp: vi.fn(),
    updateAutomationConfig: vi.fn(),
    installLocalBrowserExtension: vi.fn(),
    openBrowserExtensionDir: vi.fn(),
    setCodexCompatBridge: vi.fn(),
    runLocalBrowserCommand: vi.fn(),
    setAutomationAbort: vi.fn(),
    setAutomationAppApproval: vi.fn(),
    registerAutomationAgents: vi.fn(),
    uninstallAutomationAgents: vi.fn(),
  };
});

function buildHelperStatus(
  overrides: Partial<remoteInvokeApi.CuaHelperStatus> = {},
): remoteInvokeApi.CuaHelperStatus {
  return {
    installed: true,
    app_path: "~/.bifrost/helpers/Bifrost Computer Use.app",
    bundle_id: "com.bifrost.computer-use",
    signed: true,
    running: true,
    pid: 4242,
    accessibility_trusted: true,
    screen_recording_granted: true,
    automation_permission: "unknown",
    overlay_available: true,
    ...overrides,
  };
}

function buildStatusReport(
  automationState: remoteInvokeApi.PermissionState,
  helper: remoteInvokeApi.CuaHelperStatus,
  localAgents: remoteInvokeApi.AgentMcpStatus[] = [
    {
      id: "traex",
      name: "TraeX",
      config_path: "~/.trae/traecli.toml",
      config_format: "toml",
      detected: true,
      config_exists: true,
      registered: false,
    },
  ],
): remoteInvokeApi.AutomationStatusReport {
  return {
    permissions: {
      platform: "macos",
      carrier: {
        kind: "desktop_app",
        display_name: "Bifrost.app",
        executable_path: "/Applications/Bifrost.app/Contents/MacOS/bifrost",
      },
      computer_use_supported: true,
      computer_use_ready: true,
      items: [
        {
          id: "accessibility",
          title: "Accessibility (辅助功能)",
          state: "granted",
          required_for: "Reading AX trees",
          settings_url:
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
          guidance: "Enable Accessibility",
        },
        {
          id: "screen_recording",
          title: "Screen Recording (屏幕录制)",
          state: "granted",
          required_for: "Capturing screenshots",
          settings_url:
            "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
          guidance: "Enable Screen Recording",
        },
        {
          id: "automation",
          title: "Automation (自动化)",
          state: automationState,
          required_for: "Activating applications",
          settings_url:
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation",
          guidance: "Approve Automation",
        },
      ],
    },
    browser: {
      enabled: true,
      endpoint: "http://127.0.0.1:9222",
      connected: true,
      open_tabs: 1,
      installed_browsers: [],
      managed_profile_dir: "~/.bifrost/browser-profile",
    },
    config: {
      computer_use: {
        enabled: true,
        allowed_apps: ["Safari"],
        blocked_apps: ["1Password"],
        max_screenshot_width: 1920,
      },
      browser_use: {
        enabled: true,
        managed_cdp_port: 9222,
        preferred_browser: "auto",
        use_bifrost_proxy: false,
        allowed_origins: [],
        headless: false,
      },
      onboarding: { dismissed: false },
    },
    abort: { aborted: false },
    approvals: { always: [], session: [], denied: [], pending: [] },
    cua_helper: helper,
    local_agents: localAgents,
    should_prompt_onboarding: false,
  };
}

async function flushMicrotasks() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
  });
}

const appearances = ["light", "dark"] as const;
describe.each(appearances)("AutomationPanel (%s)", (appearance) => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    vi.useFakeTimers();
    vi.clearAllMocks();
    (globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
    Object.defineProperty(window, "matchMedia", {
      writable: true,
      value: vi.fn().mockImplementation((query: string) => ({
        matches: false,
        media: query,
        onchange: null,
        addListener: vi.fn(),
        removeListener: vi.fn(),
        addEventListener: vi.fn(),
        removeEventListener: vi.fn(),
        dispatchEvent: vi.fn(),
      })),
    });
    if (typeof ResizeObserver === "undefined") {
      (globalThis as Record<string, unknown>).ResizeObserver = class {
        observe() {}
        unobserve() {}
        disconnect() {}
      };
    }

    container = document.createElement("div");
    document.body.append(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    vi.useRealTimers();
  });

  async function renderPanel() {
    await act(async () => {
      root.render(
        <ConfigProvider
          theme={{
            algorithm:
              appearance === "dark"
                ? theme.darkAlgorithm
                : theme.defaultAlgorithm,
          }}
        >
          <AutomationPanel />
        </ConfigProvider>,
      );
    });
    await flushMicrotasks();
  }

  it("refreshes immediately and polls briefly after Authorize until Automation becomes Granted", async () => {
    const initialHelper = buildHelperStatus({
      automation_permission: "unknown",
    });
    const grantedHelper = buildHelperStatus({
      automation_permission: "granted",
    });

    vi.mocked(remoteInvokeApi.getAutomationStatus)
      .mockResolvedValueOnce(buildStatusReport("unknown", initialHelper))
      .mockResolvedValueOnce(buildStatusReport("unknown", initialHelper))
      .mockResolvedValueOnce(buildStatusReport("granted", grantedHelper));
    vi.mocked(remoteInvokeApi.getCuaHelperStatus)
      .mockResolvedValueOnce(initialHelper)
      .mockResolvedValueOnce(initialHelper)
      .mockResolvedValueOnce(grantedHelper);
    vi.mocked(remoteInvokeApi.openAutomationPermission).mockResolvedValue({
      success: true,
      permission_id: "automation",
      target: "helper",
      opened_url:
        "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation",
    });

    await renderPanel();

    const automationRow = container.querySelector(
      '[data-testid="automation-permission-item-automation"]',
    )!;
    expect(automationRow.textContent).toContain("Check");

    const authBtn = container.querySelector<HTMLButtonElement>(
      '[data-testid="automation-authorize-automation"]',
    )!;
    await act(async () => {
      authBtn.click();
    });
    await flushMicrotasks();

    expect(remoteInvokeApi.openAutomationPermission).toHaveBeenCalledWith(
      "automation",
      "helper",
    );
    // Initial load + immediate post-Authorize refresh.
    expect(remoteInvokeApi.getAutomationStatus).toHaveBeenCalledTimes(2);
    expect(automationRow.textContent).toContain("Check");

    // Advance one poll interval -> status transitions automatically to Granted.
    await act(async () => {
      vi.advanceTimersByTime(PERMISSION_REFRESH_POLL_INTERVAL_MS);
    });
    await flushMicrotasks();

    expect(remoteInvokeApi.getAutomationStatus).toHaveBeenCalledTimes(3);
    expect(automationRow.textContent).toContain("Granted");

    // Polling stops early once granted (no further calls on subsequent ticks).
    await act(async () => {
      vi.advanceTimersByTime(PERMISSION_REFRESH_POLL_INTERVAL_MS * 4);
    });
    await flushMicrotasks();
    expect(remoteInvokeApi.getAutomationStatus).toHaveBeenCalledTimes(3);
  });

  it("displays helper TCC states and forwards helper permission requests", async () => {
    const initialHelper = buildHelperStatus({
      accessibility_trusted: true,
      screen_recording_granted: false,
      automation_permission: "denied",
    });
    const grantedHelper = buildHelperStatus({
      accessibility_trusted: true,
      screen_recording_granted: false,
      automation_permission: "granted",
    });

    vi.mocked(remoteInvokeApi.getAutomationStatus)
      .mockResolvedValueOnce(buildStatusReport("granted", initialHelper))
      .mockResolvedValueOnce(buildStatusReport("granted", grantedHelper));
    vi.mocked(remoteInvokeApi.getCuaHelperStatus)
      .mockResolvedValueOnce(initialHelper)
      .mockResolvedValueOnce(grantedHelper);
    vi.mocked(remoteInvokeApi.openAutomationPermission).mockResolvedValue({
      success: true,
      permission_id: "automation",
      target: "helper",
      opened_url:
        "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation",
    });

    await renderPanel();

    const helperAx = container.querySelector(
      '[data-testid="automation-permission-item-accessibility"]',
    )!;
    const helperSr = container.querySelector(
      '[data-testid="automation-permission-item-screen_recording"]',
    )!;
    const helperAuto = container.querySelector(
      '[data-testid="automation-permission-item-automation"]',
    )!;
    expect(helperAx.textContent).toContain("Granted");
    expect(helperSr.textContent).toContain("Missing");
    expect(helperAuto.textContent).toContain("Missing");

    const helperAuthBtn = container.querySelector<HTMLButtonElement>(
      '[data-testid="automation-authorize-automation"]',
    )!;
    await act(async () => {
      helperAuthBtn.click();
    });
    await flushMicrotasks();

    expect(remoteInvokeApi.openAutomationPermission).toHaveBeenCalledWith(
      "automation",
      "helper",
    );
    expect(helperAuto.textContent).toContain("Granted");

    // Immediate grant stops polling right away without scheduling extra fetches.
    await act(async () => {
      vi.advanceTimersByTime(PERMISSION_REFRESH_POLL_INTERVAL_MS * 3);
    });
    await flushMicrotasks();
    expect(remoteInvokeApi.getAutomationStatus).toHaveBeenCalledTimes(2);
  });

  it.each(["accessibility", "screen_recording"] as const)(
    "authorizes the active helper for %s and rechecks after a long visit to Settings",
    async (id) => {
      const snapshot = (granted: boolean) => {
        const data = buildStatusReport(
          "unknown",
          buildHelperStatus({
            accessibility_trusted: id !== "accessibility" || granted,
            screen_recording_granted: id !== "screen_recording" || granted,
          }),
        );
        data.permissions.carrier.display_name = "Bifrost Computer Use.app";
        data.permissions.items.find((item) => item.id === id)!.state = granted
          ? "granted"
          : "denied";
        data.permissions.computer_use_ready = granted;
        return data;
      };
      vi.mocked(remoteInvokeApi.getAutomationStatus).mockResolvedValue(
        snapshot(false),
      );
      let complete!: () => void;
      vi.mocked(remoteInvokeApi.openAutomationPermission).mockImplementation(
        () =>
          new Promise((resolve) => {
            complete = () =>
              resolve({
                success: true,
                permission_id: id,
                target: "helper",
                opened_url: "x-apple.systempreferences:",
              });
          }),
      );
      await renderPanel();
      const button = container.querySelector<HTMLButtonElement>(
        `[data-testid="automation-authorize-${id}"]`,
      )!;
      expect(button.textContent).toContain("Authorize");
      await act(async () => {
        button.click();
      });
      const other = container.querySelector<HTMLButtonElement>(
        '[data-testid="automation-authorize-automation"]',
      )!;
      expect(other.disabled).toBe(true);
      await act(async () => complete());
      expect(other.disabled).toBe(false);
      expect(remoteInvokeApi.openAutomationPermission).toHaveBeenCalledWith(
        id,
        "helper",
      );
      expect(container.textContent).toContain("Waiting for");
      expect(container.textContent).toContain("Needs Permissions");
      await act(async () => {
        await vi.advanceTimersByTimeAsync(15000);
      });
      expect(container.textContent).toContain("Waiting for");
      vi.mocked(remoteInvokeApi.getAutomationStatus).mockResolvedValue(
        snapshot(true),
      );
      await act(async () => {
        window.dispatchEvent(new Event("focus"));
      });
      expect(container.textContent).not.toContain("Waiting for");
      expect(container.textContent).toContain("Permissions Ready");
      expect(button.textContent).toContain("Open Settings");
      expect(remoteInvokeApi.getCuaHelperStatus).not.toHaveBeenCalled();
      const stopped = buildStatusReport(
        "unknown",
        buildHelperStatus({ running: false }),
      );
      stopped.permissions.computer_use_ready = false;
      stopped.permissions.items.find((item) => item.id === id)!.state =
        "denied";
      vi.mocked(remoteInvokeApi.getAutomationStatus).mockResolvedValue(stopped);
      await act(async () => {
        document.dispatchEvent(new Event("visibilitychange"));
      });
      expect(container.textContent).toContain("Launch Helper");
      expect(container.textContent).not.toContain("Terminal");
      expect(container.textContent).not.toContain("Bifrost.app");
      expect(
        container.querySelector('[data-testid^="automation-authorize-"]'),
      ).toBeNull();
      expect(container.textContent).not.toContain("Permissions Ready");
    },
  );

  it.each([true, false])(
    "starts a stopped helper without a second grant path (installed=%s)",
    async (installed) => {
      const stopped = buildHelperStatus({ installed, running: false });
      const live = buildHelperStatus();
      const mismatch = buildStatusReport("unknown", live);
      mismatch.permissions.computer_use_ready = false;
      mismatch.permissions.items[0].state = "denied";
      vi.mocked(remoteInvokeApi.getAutomationStatus)
        .mockResolvedValueOnce(buildStatusReport("unknown", stopped))
        .mockResolvedValueOnce(mismatch);
      vi.mocked(remoteInvokeApi.installCuaHelperApp).mockResolvedValue({
        success: true,
        data: stopped,
      });
      vi.mocked(remoteInvokeApi.launchCuaHelperApp).mockResolvedValue({
        success: true,
        data: live,
      });
      await renderPanel();
      expect(
        container.querySelector('[data-testid^="automation-authorize-"]'),
      ).toBeNull();
      const button = container.querySelector<HTMLButtonElement>(
        '[data-testid="automation-cua-helper-card"] button',
      )!;
      await act(async () => {
        button.click();
      });
      await flushMicrotasks();
      expect(remoteInvokeApi.installCuaHelperApp).toHaveBeenCalledTimes(
        installed ? 0 : 1,
      );
      expect(remoteInvokeApi.launchCuaHelperApp).toHaveBeenCalledTimes(1);
      expect(container.textContent).toContain("Permissions Ready");
      expect(container.textContent).not.toContain("Bifrost.app");
      expect(
        container.querySelectorAll('[data-testid^="automation-authorize-"]'),
      ).toHaveLength(3);
      expect(remoteInvokeApi.openAutomationPermission).not.toHaveBeenCalled();
    },
  );

  it("preserves unsaved form edits during post-Authorize refresh and refreshes on window focus", async () => {
    const initialHelper = buildHelperStatus({
      automation_permission: "unknown",
    });
    const grantedHelper = buildHelperStatus({
      automation_permission: "granted",
    });

    vi.mocked(remoteInvokeApi.getAutomationStatus)
      .mockResolvedValueOnce(buildStatusReport("unknown", initialHelper))
      .mockResolvedValueOnce(buildStatusReport("unknown", initialHelper))
      .mockResolvedValueOnce(buildStatusReport("granted", grantedHelper));
    vi.mocked(remoteInvokeApi.getCuaHelperStatus)
      .mockResolvedValueOnce(initialHelper)
      .mockResolvedValueOnce(initialHelper)
      .mockResolvedValueOnce(grantedHelper);
    vi.mocked(remoteInvokeApi.openAutomationPermission).mockResolvedValue({
      success: true,
      permission_id: "automation",
      target: "helper",
      opened_url:
        "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation",
    });

    await renderPanel();

    const allowedInput = container.querySelector<HTMLInputElement>(
      'input[placeholder="e.g. Safari, com.google.*"]',
    )!;
    const setter = Object.getOwnPropertyDescriptor(
      HTMLInputElement.prototype,
      "value",
    )!.set!;
    await act(async () => {
      setter.call(allowedInput, "Safari, Notes");
      allowedInput.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(allowedInput.value).toBe("Safari, Notes");

    const authBtn = container.querySelector<HTMLButtonElement>(
      '[data-testid="automation-authorize-automation"]',
    )!;
    await act(async () => {
      authBtn.click();
    });
    await flushMicrotasks();

    // Returning focus from macOS System Settings triggers an immediate refresh.
    await act(async () => {
      window.dispatchEvent(new Event("focus"));
    });
    await flushMicrotasks();

    const automationRow = container.querySelector(
      '[data-testid="automation-permission-item-automation"]',
    )!;
    expect(automationRow.textContent).toContain("Granted");
    // Unsaved draft input must still be preserved.
    expect(allowedInput.value).toBe("Safari, Notes");
  });

  it("displays Local Coding Agents MCP section and registers agents cleanly", async () => {
    const helper = buildHelperStatus({ automation_permission: "granted" });
    const report = buildStatusReport("granted", helper);

    vi.mocked(remoteInvokeApi.getAutomationStatus).mockResolvedValue(report);
    vi.mocked(remoteInvokeApi.getCuaHelperStatus).mockResolvedValue(helper);
    vi.mocked(remoteInvokeApi.registerAutomationAgents).mockResolvedValue({
      success: true,
      data: {
        mode: "repl",
        command: "bifrost",
        args: ["mcp", "--mode", "repl"],
        uninstall: false,
        dry_run: false,
        results: [
          {
            id: "traex",
            name: "TraeX",
            config_path: "~/.trae/traecli.toml",
            action: "installed",
            changed: true,
            detected: true,
            registered: true,
          },
        ],
        agents: report.local_agents ?? [],
      },
    });

    await renderPanel();

    expect(
      container.querySelector('[data-testid="automation-local-agents-mcp"]'),
    ).not.toBeNull();
    expect(container.textContent).toContain("TraeX");
    expect(container.textContent).toContain("0/1 Registered");

    const regBtn = container.querySelector<HTMLButtonElement>(
      '[data-testid="register-local-agents-mcp-btn"]',
    )!;
    await act(async () => {
      regBtn.click();
    });
    await flushMicrotasks();

    expect(remoteInvokeApi.registerAutomationAgents).toHaveBeenCalledWith({
      mode: "repl",
    });
  });

  it("shows an Update Helper button when a running helper has a protocol mismatch and upgrades it on click", async () => {
    const outdated = buildHelperStatus({
      running: true,
      bundle_version: "0.0.229",
      protocol_version: 2,
      required_protocol_version: 3,
      upgrade_required: true,
    });
    const upgraded = buildHelperStatus({
      running: true,
      bundle_version: "0.0.233",
      protocol_version: 3,
      required_protocol_version: 3,
      upgrade_required: false,
    });
    const outdatedReport = buildStatusReport("granted", outdated);
    outdatedReport.permissions.carrier.warning =
      "Bifrost Computer Use.app helper protocol v2 is older than required v3.";
    const upgradedReport = buildStatusReport("granted", upgraded);

    vi.mocked(remoteInvokeApi.getAutomationStatus)
      .mockResolvedValueOnce(outdatedReport)
      .mockResolvedValueOnce(upgradedReport);
    vi.mocked(remoteInvokeApi.launchCuaHelperApp).mockResolvedValue({
      success: true,
      data: upgraded,
    });

    await renderPanel();

    expect(container.textContent).toContain("Update Required");
    expect(container.textContent).not.toContain("Permissions Ready");
    expect(container.textContent).not.toContain("Carrier: Bifrost Computer Use.app");
    const upgradeAlert = container.querySelector(
      '[data-testid="automation-cua-helper-upgrade-alert"]',
    );
    expect(upgradeAlert).not.toBeNull();
    expect(upgradeAlert?.textContent).toContain("protocol v2, requires v3");

    const upgradeBtn = container.querySelector<HTMLButtonElement>(
      '[data-testid="automation-cua-helper-upgrade-btn"]',
    )!;
    expect(upgradeBtn.textContent).toContain("Update Helper");

    await act(async () => {
      upgradeBtn.click();
    });
    await flushMicrotasks();

    expect(remoteInvokeApi.installCuaHelperApp).not.toHaveBeenCalled();
    expect(remoteInvokeApi.launchCuaHelperApp).toHaveBeenCalledTimes(1);
    expect(
      container.querySelector('[data-testid="automation-cua-helper-upgrade-alert"]'),
    ).toBeNull();
    expect(container.textContent).toContain("Permissions Ready");
  });

  it("shows Update & Launch Helper when a stopped installed helper requires an upgrade", async () => {
    const stoppedOutdated = buildHelperStatus({
      installed: true,
      running: false,
      protocol_version: 2,
      required_protocol_version: 3,
      upgrade_required: true,
    });
    const upgraded = buildHelperStatus({
      installed: true,
      running: true,
      protocol_version: 3,
      required_protocol_version: 3,
      upgrade_required: false,
    });

    vi.mocked(remoteInvokeApi.getAutomationStatus)
      .mockResolvedValueOnce(buildStatusReport("unknown", stoppedOutdated))
      .mockResolvedValueOnce(buildStatusReport("granted", upgraded));
    vi.mocked(remoteInvokeApi.launchCuaHelperApp).mockResolvedValue({
      success: true,
      data: upgraded,
    });

    await renderPanel();

    expect(container.textContent).toContain("Update Required");
    const upgradeBtn = container.querySelector<HTMLButtonElement>(
      '[data-testid="automation-cua-helper-upgrade-btn"]',
    )!;
    expect(upgradeBtn.textContent).toContain("Update & Launch Helper");

    await act(async () => {
      upgradeBtn.click();
    });
    await flushMicrotasks();

    expect(remoteInvokeApi.installCuaHelperApp).not.toHaveBeenCalled();
    expect(remoteInvokeApi.launchCuaHelperApp).toHaveBeenCalledTimes(1);
    expect(container.textContent).toContain("Permissions Ready");
  });

  it("refreshes helper status when Update Helper fails so stopped state stays recoverable", async () => {
    const outdatedRunning = buildHelperStatus({
      installed: true,
      running: true,
      protocol_version: 2,
      required_protocol_version: 3,
      upgrade_required: true,
    });
    const outdatedStopped = buildHelperStatus({
      installed: true,
      running: false,
      protocol_version: 2,
      required_protocol_version: 3,
      upgrade_required: true,
    });

    vi.mocked(remoteInvokeApi.getAutomationStatus)
      .mockResolvedValueOnce(buildStatusReport("granted", outdatedRunning))
      .mockResolvedValueOnce(buildStatusReport("unknown", outdatedStopped));
    vi.mocked(remoteInvokeApi.launchCuaHelperApp).mockRejectedValueOnce(
      new Error("Previous helper did not exit."),
    );

    await renderPanel();

    const upgradeBtn = container.querySelector<HTMLButtonElement>(
      '[data-testid="automation-cua-helper-upgrade-btn"]',
    )!;
    await act(async () => {
      upgradeBtn.click();
    });
    await flushMicrotasks();

    expect(remoteInvokeApi.launchCuaHelperApp).toHaveBeenCalledTimes(1);
    expect(remoteInvokeApi.getAutomationStatus).toHaveBeenCalledTimes(2);
    const retryBtn = container.querySelector<HTMLButtonElement>(
      '[data-testid="automation-cua-helper-upgrade-btn"]',
    )!;
    expect(retryBtn.textContent).toContain("Update & Launch Helper");
  });

  it("recommends both the ChatGPT browser extension and the built-in Bifrost extension on the BUA panel", async () => {
    const helper = buildHelperStatus({ automation_permission: "granted" });
    const initial = buildStatusReport("granted", helper);
    initial.browser = {
      ...initial.browser,
      connected: false,
      open_tabs: 0,
      extension: {
        bifrost_extension_id: "cblkmjdalimhfdnhdlcgglookeejlflo",
        bifrost_extension_dir: "~/.bifrost/browser-extension",
        bifrost_extension_extracted: false,
        bifrost_native_host_registered: false,
        codex_extension_installed: false,
        codex_compat_enabled: false,
        codex_backup_exists: false,
        bridge_connected: false,
        recommended_action: "Install an extension.",
        chrome_store_codex_url:
          "https://chromewebstore.google.com/detail/chatgpt/hehggadaopoacecdllhhajmbjkdcmajg",
        edge_addons_codex_url:
          "https://microsoftedge.microsoft.com/addons/detail/odlomjlbamekndcpllcnffbgeohgkmjh",
      },
    };
    const extracted = buildStatusReport("granted", helper);
    extracted.browser = {
      ...initial.browser,
      extension: {
        ...initial.browser.extension!,
        bifrost_extension_extracted: true,
        bifrost_native_host_registered: true,
      },
    };

    vi.mocked(remoteInvokeApi.getAutomationStatus)
      .mockResolvedValueOnce(initial)
      .mockResolvedValueOnce(extracted);
    vi.mocked(remoteInvokeApi.installLocalBrowserExtension).mockResolvedValue({
      success: true,
      data: {
        extension_id: "cblkmjdalimhfdnhdlcgglookeejlflo",
        extension_dir: "~/.bifrost/browser-extension",
        registered_manifests: [],
      },
    });
    vi.mocked(remoteInvokeApi.openBrowserExtensionDir).mockResolvedValue({
      success: true,
      opened_path: "~/.bifrost/browser-extension",
    });

    await renderPanel();

    const section = container.querySelector(
      '[data-testid="automation-browser-extensions"]',
    );
    expect(section).not.toBeNull();

    const chromeLink = container.querySelector<HTMLAnchorElement>(
      '[data-testid="automation-chatgpt-chrome-store-link"]',
    );
    expect(chromeLink?.getAttribute("href")).toBe(
      "https://chromewebstore.google.com/detail/chatgpt/hehggadaopoacecdllhhajmbjkdcmajg",
    );
    const edgeLink = container.querySelector<HTMLAnchorElement>(
      '[data-testid="automation-chatgpt-edge-addons-link"]',
    );
    expect(edgeLink?.getAttribute("href")).toBe(
      "https://microsoftedge.microsoft.com/addons/detail/odlomjlbamekndcpllcnffbgeohgkmjh",
    );

    const bifrostCard = container.querySelector(
      '[data-testid="automation-bifrost-extension-card"]',
    );
    expect(bifrostCard?.textContent).toContain("Bifrost Browser Extension");
    expect(bifrostCard?.textContent).toContain("~/.bifrost/browser-extension");

    const installBtn = container.querySelector<HTMLButtonElement>(
      '[data-testid="automation-install-bifrost-extension-btn"]',
    )!;
    expect(installBtn.textContent).toContain("Extract & Register");
    await act(async () => {
      installBtn.click();
    });
    await flushMicrotasks();

    expect(remoteInvokeApi.installLocalBrowserExtension).toHaveBeenCalledTimes(
      1,
    );
    expect(
      container.querySelector('[data-testid="automation-bifrost-extension-card"]')
        ?.textContent,
    ).toContain("Ready to Load");

    const openDirBtn = container.querySelector<HTMLButtonElement>(
      '[data-testid="automation-open-bifrost-extension-dir-btn"]',
    )!;
    await act(async () => {
      openDirBtn.click();
    });
    await flushMicrotasks();
    expect(remoteInvokeApi.openBrowserExtensionDir).toHaveBeenCalledTimes(1);
  });

  it("enables and restores the ChatGPT extension bridge when detected on the BUA panel", async () => {
    const helper = buildHelperStatus({ automation_permission: "granted" });
    const detected = buildStatusReport("granted", helper);
    detected.browser = {
      ...detected.browser,
      connected: false,
      open_tabs: 0,
      codex_extension_detected: true,
      extension: {
        bifrost_extension_id: "cblkmjdalimhfdnhdlcgglookeejlflo",
        bifrost_extension_dir: "~/.bifrost/browser-extension",
        bifrost_extension_extracted: false,
        bifrost_native_host_registered: false,
        codex_extension_installed: true,
        codex_compat_enabled: false,
        codex_backup_exists: false,
        bridge_connected: false,
        recommended_action: "Enable bridge.",
        chrome_store_codex_url:
          "https://chromewebstore.google.com/detail/chatgpt/hehggadaopoacecdllhhajmbjkdcmajg",
        edge_addons_codex_url:
          "https://microsoftedge.microsoft.com/addons/detail/odlomjlbamekndcpllcnffbgeohgkmjh",
      },
    };
    const enabled = buildStatusReport("granted", helper);
    enabled.browser = {
      ...detected.browser,
      extension: {
        ...detected.browser.extension!,
        codex_compat_enabled: true,
        codex_backup_exists: true,
      },
    };

    vi.mocked(remoteInvokeApi.getAutomationStatus)
      .mockResolvedValueOnce(detected)
      .mockResolvedValueOnce(enabled)
      .mockResolvedValueOnce(detected);
    vi.mocked(remoteInvokeApi.setCodexCompatBridge).mockResolvedValue({
      success: true,
      data: {},
    });

    await renderPanel();

    const enableBtn = container.querySelector<HTMLButtonElement>(
      '[data-testid="automation-enable-chatgpt-bridge-btn"]',
    )!;
    expect(enableBtn).not.toBeNull();
    await act(async () => {
      enableBtn.click();
    });
    await flushMicrotasks();

    expect(remoteInvokeApi.setCodexCompatBridge).toHaveBeenCalledWith(true);

    const restoreBtn = container.querySelector<HTMLButtonElement>(
      '[data-testid="automation-restore-chatgpt-bridge-btn"]',
    )!;
    expect(restoreBtn).not.toBeNull();
    await act(async () => {
      restoreBtn.click();
    });
    await flushMicrotasks();

    expect(remoteInvokeApi.setCodexCompatBridge).toHaveBeenLastCalledWith(false);
  });
});
