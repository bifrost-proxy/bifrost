import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router-dom";
import { ConfigProvider, theme } from "antd";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AutomationStatusReport } from "../api/remoteInvoke";
import AutomationOnboardingModal from "./AutomationOnboardingModal";

const getStatusMock = vi.fn();
const getHelperMock = vi.fn();
const registerAgentsMock = vi.fn();

vi.mock("../api/remoteInvoke", async () => {
  const actual = await vi.importActual<typeof import("../api/remoteInvoke")>(
    "../api/remoteInvoke",
  );
  return {
    ...actual,
    getAutomationStatus: (...args: unknown[]) => getStatusMock(...args),
    getCuaHelperStatus: (...args: unknown[]) => getHelperMock(...args),
    registerAutomationAgents: (...args: unknown[]) => registerAgentsMock(...args),
  };
});

const onboardingReport: AutomationStatusReport = {
  permissions: {
    platform: "macos",
    carrier: {
      kind: "cli_terminal",
      display_name: "Terminal",
      executable_path: "/usr/local/bin/bifrost",
    },
    computer_use_supported: true,
    computer_use_ready: false,
    items: [
      {
        id: "accessibility",
        title: "Accessibility",
        state: "denied",
        required_for: "CUA",
        guidance: "Grant Accessibility",
      },
    ],
  },
  browser: {
    enabled: true,
    endpoint: "http://127.0.0.1:9222",
    connected: false,
    connection_mode: "disconnected",
    open_tabs: 0,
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
  local_agents: [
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
  should_prompt_onboarding: true,
};

describe.each(["light", "dark"])(
  "AutomationOnboardingModal (%s)",
  (appearance) => {
    let container: HTMLDivElement;
    let root: Root;

    beforeEach(() => {
      vi.useFakeTimers();
      vi.clearAllMocks();
      sessionStorage.clear();
      vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
      vi.stubGlobal("matchMedia", (query: string) => ({
        matches: false,
        media: query,
        addListener: vi.fn(),
        removeListener: vi.fn(),
        addEventListener: vi.fn(),
        removeEventListener: vi.fn(),
        dispatchEvent: vi.fn(),
      }));
      getStatusMock.mockResolvedValue(onboardingReport);
      getHelperMock.mockResolvedValue(null);
      registerAgentsMock.mockResolvedValue({
        success: true,
        data: {
          results: [{ id: "codex", name: "Codex", changed: true }],
          agents: onboardingReport.local_agents,
        },
      });
      container = document.createElement("div");
      document.body.append(container);
      root = createRoot(container);
    });

    afterEach(async () => {
      await act(async () => root.unmount());
      container.remove();
      vi.useRealTimers();
      vi.unstubAllGlobals();
    });

    it("shows Local Coding Agents MCP section and one-click registration inside onboarding modal", async () => {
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

      await act(async () => {
        vi.advanceTimersByTime(1300);
        await Promise.resolve();
      });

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
        await Promise.resolve();
      });

      expect(registerAgentsMock).toHaveBeenCalledWith({ mode: "repl" });
    });
  },
);
