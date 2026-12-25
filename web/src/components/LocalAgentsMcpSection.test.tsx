import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { ConfigProvider, theme } from "antd";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AgentMcpStatus } from "../api/remoteInvoke";
import LocalAgentsMcpSection from "./LocalAgentsMcpSection";

const registerMock = vi.fn();
const uninstallMock = vi.fn();

vi.mock("../api/remoteInvoke", async () => {
  const actual = await vi.importActual<typeof import("../api/remoteInvoke")>(
    "../api/remoteInvoke",
  );
  return {
    ...actual,
    registerAutomationAgents: (...args: unknown[]) => registerMock(...args),
    uninstallAutomationAgents: (...args: unknown[]) => uninstallMock(...args),
  };
});

const sampleAgents: AgentMcpStatus[] = [
  {
    id: "codex",
    name: "Codex",
    config_path: "~/.codex/config.toml",
    config_format: "toml",
    detected: true,
    config_exists: true,
    registered: true,
    command: "/usr/local/bin/bifrost",
    args: ["mcp", "--mode", "repl"],
    mode: "repl",
  },
  {
    id: "claude-code",
    name: "Claude Code",
    config_path: "~/.claude.json",
    config_format: "json",
    detected: true,
    config_exists: true,
    registered: false,
  },
  {
    id: "cursor",
    name: "Cursor",
    config_path: "~/.cursor/mcp.json",
    config_format: "json",
    detected: false,
    config_exists: false,
    registered: false,
  },
];

describe.each(["light", "dark"])("LocalAgentsMcpSection (%s)", (appearance) => {
  let container: HTMLDivElement;
  let root: Root;
  const onRefresh = vi.fn().mockResolvedValue(undefined);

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
    container = document.createElement("div");
    document.body.append(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
  });

  async function render(agents: AgentMcpStatus[], compact = false) {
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
          <LocalAgentsMcpSection
            agents={agents}
            onRefresh={onRefresh}
            compact={compact}
          />
        </ConfigProvider>,
      );
    });
  }

  it("renders detected agents status and triggers one-click Register to Local Agents", async () => {
    registerMock.mockResolvedValue({
      success: true,
      data: {
        mode: "repl",
        command: "/usr/local/bin/bifrost",
        args: ["mcp", "--mode", "repl"],
        uninstall: false,
        dry_run: false,
        results: [
          {
            id: "claude-code",
            name: "Claude Code",
            config_path: "~/.claude.json",
            action: "installed",
            changed: true,
            detected: true,
            registered: true,
          },
        ],
        agents: sampleAgents,
      },
    });

    await render(sampleAgents);

    expect(container.textContent).toContain("Local Coding Agents (MCP)");
    expect(container.textContent).toContain("1/2 Registered");
    expect(container.textContent).toContain("Codex");
    expect(container.textContent).toContain("Registered (repl)");
    expect(container.textContent).toContain("Claude Code");
    expect(container.textContent).toContain("Not Registered");
    expect(container.querySelector('[data-testid="local-agent-mcp-row-cursor"]')).toBeNull();

    const btn = container.querySelector<HTMLButtonElement>(
      '[data-testid="register-local-agents-mcp-btn"]',
    )!;
    expect(btn.disabled).toBe(false);
    expect(btn.textContent).toContain("Register to Local Agents");

    await act(async () => {
      btn.click();
    });

    expect(registerMock).toHaveBeenCalledWith({ mode: "repl" });
    expect(onRefresh).toHaveBeenCalledTimes(1);
  });

  it("supports per-agent register and remove actions in full mode", async () => {
    registerMock.mockResolvedValue({
      success: true,
      data: { results: [{ id: "claude-code", name: "Claude Code", changed: true }] },
    });
    uninstallMock.mockResolvedValue({
      success: true,
      data: { results: [{ id: "codex", name: "Codex", changed: true }] },
    });

    await render(sampleAgents, false);

    const singleReg = container.querySelector<HTMLButtonElement>(
      '[data-testid="local-agent-mcp-register-claude-code"]',
    )!;
    await act(async () => {
      singleReg.click();
    });
    expect(registerMock).toHaveBeenCalledWith({
      agents: ["claude-code"],
      mode: "repl",
    });

    const singleRemove = container.querySelector<HTMLButtonElement>(
      '[data-testid="local-agent-mcp-remove-codex"]',
    )!;
    await act(async () => {
      singleRemove.click();
    });
    expect(uninstallMock).toHaveBeenCalledWith({ agents: ["codex"] });
    expect(onRefresh).toHaveBeenCalledTimes(2);
  });

  it("renders empty state with disabled register button when no agents are detected", async () => {
    await render(
      sampleAgents.map((a) => ({ ...a, detected: false, registered: false })),
      true,
    );

    expect(container.textContent).toContain("None Detected");
    expect(container.textContent).toContain(
      "No supported local coding agents detected on this machine",
    );
    const btn = container.querySelector<HTMLButtonElement>(
      '[data-testid="register-local-agents-mcp-btn"]',
    )!;
    expect(btn.disabled).toBe(true);
  });
});
