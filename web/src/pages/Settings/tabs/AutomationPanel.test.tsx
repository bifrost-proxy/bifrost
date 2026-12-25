import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { ConfigProvider, theme } from "antd";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AutomationStatusReport } from "../../../api/remoteInvoke";
import AutomationPanel from "./AutomationPanel";

const getStatusMock = vi.fn();
const getHelperMock = vi.fn();
const registerAgentsMock = vi.fn();

vi.mock("../../../api/remoteInvoke", async () => {
  const actual = await vi.importActual<typeof import("../../../api/remoteInvoke")>(
    "../../../api/remoteInvoke",
  );
  return {
    ...actual,
    getAutomationStatus: (...args: unknown[]) => getStatusMock(...args),
    getCuaHelperStatus: (...args: unknown[]) => getHelperMock(...args),
    registerAutomationAgents: (...args: unknown[]) => registerAgentsMock(...args),
  };
});

const mockReport: AutomationStatusReport = {
  permissions: {
    platform: "macos",
    carrier: {
      kind: "desktop_app",
      display_name: "Bifrost Computer Use.app",
      executable_path: "/Applications/Bifrost.app",
    },
    computer_use_supported: true,
    computer_use_ready: true,
    items: [
      {
        id: "accessibility",
        title: "Accessibility",
        state: "granted",
        required_for: "CUA",
        guidance: "Granted",
      },
    ],
  },
  browser: {
    enabled: true,
    endpoint: "http://127.0.0.1:9222",
    connected: true,
    connection_mode: "extension_bridge",
    open_tabs: 2,
    installed_browsers: [],
    managed_profile_dir: "~/.bifrost/browser-profile",
  },
  config: {
    computer_use: {
      enabled: true,
      allowed_apps: [],
      blocked_apps: ["1Password"],
      max_screenshot_width: 1920,
      max_actions_per_minute: 120,
      settle_ms: 250,
      block_high_risk_shortcuts: true,
      require_app_approval: false,
      enable_escape_abort: true,
    },
    browser_use: {
      enabled: true,
      cdp_endpoint: null,
      managed_cdp_port: 9222,
      preferred_browser: "auto",
      profile_dir: null,
      use_bifrost_proxy: false,
      allowed_origins: [],
      headless: false,
    },
    onboarding: { dismissed: false },
  },
  abort: {
    aborted: false,
    takeover_active: false,
    escape_listener_active: true,
  },
  approvals: { always: [], session: [], denied: [], pending: [] },
  local_agents: [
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
  should_prompt_onboarding: false,
};

describe.each(["light", "dark"])("AutomationPanel (%s)", (appearance) => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    vi.clearAllMocks();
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
    getStatusMock.mockResolvedValue(mockReport);
    getHelperMock.mockResolvedValue(null);
    registerAgentsMock.mockResolvedValue({
      success: true,
      data: {
        results: [{ id: "traex", name: "TraeX", changed: true }],
        agents: mockReport.local_agents,
      },
    });
    container = document.createElement("div");
    document.body.append(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
  });

  it("displays Local Coding Agents MCP section and registers agents cleanly", async () => {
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

    await act(async () => {
      await Promise.resolve();
    });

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

    expect(registerAgentsMock).toHaveBeenCalledWith({ mode: "repl" });
  });
});
