// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router-dom";
import { ConfigProvider, theme } from "antd";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import * as remoteInvokeApi from "../api/remoteInvoke";
import { PERMISSION_REFRESH_POLL_INTERVAL_MS } from "../utils/automationPermissions";
import AutomationOnboardingModal from "./AutomationOnboardingModal";

vi.mock("../api/remoteInvoke", async () => {
  const actual = await vi.importActual<typeof import("../api/remoteInvoke")>(
    "../api/remoteInvoke",
  );
  return {
    ...actual,
    getAutomationStatus: vi.fn(),
    getCuaHelperStatus: vi.fn(),
    openAutomationPermission: vi.fn(),
    installCuaHelperApp: vi.fn(),
    launchCuaHelperApp: vi.fn(),
    installLocalBrowserExtension: vi.fn(),
    openBrowserExtensionDir: vi.fn(),
    runLocalBrowserCommand: vi.fn(),
    setCodexCompatBridge: vi.fn(),
    updateAutomationConfig: vi.fn(),
    registerAutomationAgents: vi.fn(),
    uninstallAutomationAgents: vi.fn(),
  };
});

function buildHelper(
  overrides: Partial<remoteInvokeApi.CuaHelperStatus> = {},
): remoteInvokeApi.CuaHelperStatus {
  return {
    installed: true,
    app_path: "~/.bifrost/helpers/Bifrost Computer Use.app",
    bundle_id: "com.bifrost.computer-use",
    signed: true,
    running: true,
    pid: 5150,
    accessibility_trusted: true,
    screen_recording_granted: true,
    automation_permission: "unknown",
    overlay_available: true,
    ...overrides,
  };
}

function buildReport(
  automationState: remoteInvokeApi.PermissionState,
  helper: remoteInvokeApi.CuaHelperStatus,
  localAgents: remoteInvokeApi.AgentMcpStatus[] = [
    {
      id: "codex",
      name: "Codex",
      config_path: "~/.codex/config.toml",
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
        kind: "cli_terminal",
        display_name: "iTerm.app",
        executable_path: "/usr/local/bin/bifrost",
      },
      computer_use_supported: true,
      computer_use_ready: false,
      items: [
        {
          id: "accessibility",
          title: "Accessibility (辅助功能)",
          state: "denied",
          required_for: "AX tree",
          settings_url:
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
          guidance: "Enable Accessibility",
        },
        {
          id: "screen_recording",
          title: "Screen Recording (屏幕录制)",
          state: "granted",
          required_for: "Screenshots",
          settings_url:
            "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
          guidance: "Enable Screen Recording",
        },
        {
          id: "automation",
          title: "Automation (自动化)",
          state: automationState,
          required_for: "Activate apps",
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
        allowed_apps: [],
        blocked_apps: [],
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
    cua_helper: helper,
    local_agents: localAgents,
    should_prompt_onboarding: true,
  };
}

async function flushMicrotasks() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
  });
}

describe.each(["light", "dark"] as const)(
  "AutomationOnboardingModal (%s)",
  (appearance) => {
    let container: HTMLDivElement;
    let root: Root;

    beforeEach(() => {
      vi.useFakeTimers();
      vi.clearAllMocks();
      sessionStorage.clear();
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

    async function renderModal() {
      await act(async () => {
        root.render(
          <MemoryRouter initialEntries={["/settings"]}>
            <ConfigProvider
              theme={{
                algorithm:
                  appearance === "dark"
                    ? theme.darkAlgorithm
                    : theme.defaultAlgorithm,
              }}
            >
              <AutomationOnboardingModal />
            </ConfigProvider>
          </MemoryRouter>,
        );
      });
      // Advance past initial 1200ms startup debounce timer.
      await act(async () => {
        vi.advanceTimersByTime(1300);
      });
      await flushMicrotasks();
    }

    it("targets the helper from the primary Accessibility row", async () => {
      const data = buildReport(
        "unknown",
        buildHelper({ accessibility_trusted: false }),
      );
      data.permissions.carrier.display_name = "Bifrost Computer Use.app";
      vi.mocked(remoteInvokeApi.getAutomationStatus).mockResolvedValue(data);
      vi.mocked(remoteInvokeApi.openAutomationPermission).mockResolvedValue({
        success: true,
        permission_id: "accessibility",
        target: "helper",
        opened_url: "x-apple.systempreferences:",
      });
      await renderModal();
      const button = document.body.querySelector<HTMLButtonElement>(
        '[data-testid="onboarding-authorize-accessibility"]',
      )!;
      await act(async () => {
        button.click();
      });
      expect(remoteInvokeApi.openAutomationPermission).toHaveBeenCalledWith(
        "accessibility",
        "helper",
      );
      expect(button.title).toContain("Accessibility");
      expect(button.textContent).toContain("Open Settings");
      await act(async () => {
        button.click();
      });
      expect(remoteInvokeApi.openAutomationPermission).toHaveBeenLastCalledWith(
        "accessibility",
        "helper",
        true,
      );
      expect(remoteInvokeApi.installCuaHelperApp).not.toHaveBeenCalled();
      expect(document.body.textContent).toContain("Waiting for Accessibility");
      const details = document.body.querySelector<HTMLDetailsElement>(
        '[data-testid="onboarding-cua-helper-card"] details',
      );
      expect(details?.open).toBe(false);
      expect(details?.textContent).toContain(data.cua_helper?.app_path);
    });

    it.each(["resume", "failure", "expired", "already-granted"])(
      "handles a Helper exit after Screen Recording without reinstalling (%s)",
      async (scenario) => {
        const helper = buildHelper({
          screen_recording_granted: scenario === "already-granted",
        });
        const stopped = buildHelper({
          running: false,
          screen_recording_granted: false,
        });
        const status = vi.mocked(remoteInvokeApi.getAutomationStatus);
        status.mockResolvedValue(buildReport("unknown", helper));
        const launch = vi.mocked(remoteInvokeApi.launchCuaHelperApp);
        if (scenario === "failure")
          launch.mockRejectedValueOnce(new Error("start failed"));
        else
          launch.mockImplementation(async () => {
            const fresh = buildHelper();
            status.mockResolvedValue(buildReport("unknown", fresh));
            return { success: true, data: fresh };
          });
        vi.mocked(remoteInvokeApi.openAutomationPermission).mockResolvedValue({
          success: true,
          permission_id: "screen_recording",
          target: "helper",
          opened_url: "x-apple.systempreferences:",
        });
        await renderModal();
        const button = () =>
          document.body.querySelector<HTMLButtonElement>(
            '[data-testid="onboarding-authorize-screen_recording"]',
          );
        await act(async () => {
          button()!.click();
        });
        await flushMicrotasks();
        if (scenario === "expired") vi.setSystemTime(Date.now() + 125_000);
        if (scenario === "resume") {
          await act(async () => {
            await vi.advanceTimersByTimeAsync(15_000);
          });
        }
        status.mockResolvedValue(buildReport("unknown", stopped));
        if (scenario === "resume") {
          await act(async () => {
            await vi.advanceTimersByTimeAsync(
              PERMISSION_REFRESH_POLL_INTERVAL_MS,
            );
          });
          expect(launch).toHaveBeenCalledTimes(1);
        }
        for (let i = 0; i < 2; i++) {
          await act(async () => {
            window.dispatchEvent(new Event("focus"));
          });
          await flushMicrotasks();
        }
        expect(launch).toHaveBeenCalledTimes(
          ["resume", "failure"].includes(scenario) ? 1 : 0,
        );
        expect(remoteInvokeApi.installCuaHelperApp).not.toHaveBeenCalled();
        expect(remoteInvokeApi.openAutomationPermission).toHaveBeenCalledTimes(
          1,
        );
        if (scenario === "resume")
          expect(button()?.textContent).toContain("Open Settings");
        else expect(document.body.textContent).toContain("Launch Helper");
      },
    );

    it("polls permission state after Authorize and supports helper TCC forwarding", async () => {
      const initialHelper = buildHelper({ automation_permission: "unknown" });
      const grantedHelper = buildHelper({ automation_permission: "granted" });

      vi.mocked(remoteInvokeApi.getAutomationStatus)
        .mockResolvedValueOnce(buildReport("unknown", initialHelper))
        .mockResolvedValueOnce(buildReport("unknown", initialHelper))
        .mockResolvedValueOnce(buildReport("granted", grantedHelper));
      vi.mocked(remoteInvokeApi.getCuaHelperStatus)
        .mockResolvedValueOnce(initialHelper)
        .mockResolvedValueOnce(initialHelper)
        .mockResolvedValueOnce(grantedHelper);
      vi.mocked(remoteInvokeApi.openAutomationPermission).mockResolvedValue({
        success: true,
        permission_id: "automation",
        opened_url:
          "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation",
      });

      await renderModal();

      const autoRow = document.body.querySelector(
        '[data-testid="onboarding-permission-item-automation"]',
      )!;
      expect(autoRow.textContent).toContain("Check");

      const authBtn = document.body.querySelector<HTMLButtonElement>(
        '[data-testid="onboarding-authorize-automation"]',
      )!;
      await act(async () => {
        authBtn.click();
      });
      await flushMicrotasks();

      expect(remoteInvokeApi.openAutomationPermission).toHaveBeenCalledWith(
        "automation",
        "helper",
      );

      await act(async () => {
        vi.advanceTimersByTime(PERMISSION_REFRESH_POLL_INTERVAL_MS);
      });
      await flushMicrotasks();

      expect(autoRow.textContent).toContain("Granted");

      expect(
        document.body.querySelectorAll(
          '[data-testid^="onboarding-permission-item-"]',
        ),
      ).toHaveLength(3);
      expect(document.body.textContent).not.toContain("iTerm.app");
      expect(remoteInvokeApi.openAutomationPermission).toHaveBeenCalledTimes(1);
    });

    it("shows Local Coding Agents MCP section and one-click registration inside onboarding modal", async () => {
      const helper = buildHelper({ automation_permission: "unknown" });
      const report = buildReport("unknown", helper);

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
              id: "codex",
              name: "Codex",
              config_path: "~/.codex/config.toml",
              action: "installed",
              changed: true,
              detected: true,
              registered: true,
            },
          ],
          agents: report.local_agents ?? [],
        },
      });

      await renderModal();

      const section = document.body.querySelector(
        '[data-testid="automation-local-agents-mcp"]',
      );
      expect(section).not.toBeNull();
      expect(document.body.textContent).toContain("Codex");

      const regBtn = document.body.querySelector<HTMLButtonElement>(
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

    it("surfaces Update Helper inside onboarding when the running helper is outdated", async () => {
      const outdated = buildHelper({
        running: true,
        protocol_version: 2,
        required_protocol_version: 3,
        upgrade_required: true,
      });
      const upgraded = buildHelper({
        running: true,
        protocol_version: 3,
        required_protocol_version: 3,
        upgrade_required: false,
      });

      vi.mocked(remoteInvokeApi.getAutomationStatus)
        .mockResolvedValueOnce(buildReport("granted", outdated))
        .mockResolvedValueOnce(buildReport("granted", upgraded));
      vi.mocked(remoteInvokeApi.launchCuaHelperApp).mockResolvedValue({
        success: true,
        data: upgraded,
      });

      await renderModal();

      expect(document.body.textContent).toContain("Update Required");
      const upgradeBtn = document.body.querySelector<HTMLButtonElement>(
        '[data-testid="onboarding-cua-helper-upgrade-btn"]',
      )!;
      expect(upgradeBtn).not.toBeNull();
      expect(upgradeBtn.textContent).toContain("Update Helper");

      await act(async () => {
        upgradeBtn.click();
      });
      await flushMicrotasks();

      expect(remoteInvokeApi.launchCuaHelperApp).toHaveBeenCalledTimes(1);
      expect(
        document.body.querySelector(
          '[data-testid="onboarding-cua-helper-upgrade-alert"]',
        ),
      ).toBeNull();
      expect(document.body.textContent).toContain("Ready");
    });

    it("recommends both the ChatGPT and Bifrost browser extensions when browser is disconnected", async () => {
      const helper = buildHelper({ automation_permission: "granted" });
      const report = buildReport("granted", helper);
      report.browser = {
        ...report.browser,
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

      vi.mocked(remoteInvokeApi.getAutomationStatus).mockResolvedValue(report);

      await renderModal();

      const chromeLink = document.body.querySelector<HTMLAnchorElement>(
        '[data-testid="onboarding-chatgpt-chrome-store-link"]',
      );
      expect(chromeLink?.getAttribute("href")).toBe(
        "https://chromewebstore.google.com/detail/chatgpt/hehggadaopoacecdllhhajmbjkdcmajg",
      );
      expect(
        document.body.querySelector(
          '[data-testid="onboarding-bifrost-extension-card"]',
        )?.textContent,
      ).toContain("Bifrost Browser Extension");
    });
  },
);
