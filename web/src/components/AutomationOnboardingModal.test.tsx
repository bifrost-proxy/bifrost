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

    it("polls permission state after Authorize and supports helper TCC forwarding", async () => {
      const initialHelper = buildHelper({ automation_permission: "unknown" });
      const grantedHelper = buildHelper({ automation_permission: "granted" });

      vi.mocked(remoteInvokeApi.getAutomationStatus)
        .mockResolvedValueOnce(buildReport("unknown", initialHelper))
        .mockResolvedValueOnce(buildReport("unknown", initialHelper))
        .mockResolvedValueOnce(buildReport("granted", initialHelper))
        .mockResolvedValueOnce(buildReport("granted", grantedHelper));
      vi.mocked(remoteInvokeApi.getCuaHelperStatus)
        .mockResolvedValueOnce(initialHelper)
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
        "local",
      );

      await act(async () => {
        vi.advanceTimersByTime(PERMISSION_REFRESH_POLL_INTERVAL_MS);
      });
      await flushMicrotasks();

      expect(autoRow.textContent).toContain("Granted");

      // Helper TCC card displays all 3 states and forwards helper Authorize clicks.
      const helperAutoRow = document.body.querySelector(
        '[data-testid="onboarding-helper-tcc-automation"]',
      )!;
      expect(helperAutoRow.textContent).toContain("Check");

      const helperAuthBtn = document.body.querySelector<HTMLButtonElement>(
        '[data-testid="onboarding-helper-authorize-automation"]',
      )!;
      await act(async () => {
        helperAuthBtn.click();
      });
      await flushMicrotasks();

      expect(remoteInvokeApi.openAutomationPermission).toHaveBeenLastCalledWith(
        "automation",
        "helper",
      );
      expect(helperAutoRow.textContent).toContain("Granted");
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
  },
);
