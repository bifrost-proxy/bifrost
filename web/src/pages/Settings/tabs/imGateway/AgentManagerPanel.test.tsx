// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { ConfigProvider } from "antd";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import * as imGatewayApi from "../../../../api/imGateway";
import AgentManagerPanel from "./AgentManagerPanel";

vi.mock("../../../../api/imGateway", async () => {
  const actual = await vi.importActual<typeof import("../../../../api/imGateway")>(
    "../../../../api/imGateway",
  );
  return {
    ...actual,
    listManagerWorkspaces: vi.fn(),
    listManagerTasks: vi.fn(),
    listManagerDevices: vi.fn(),
    listManagerSchedules: vi.fn(),
    getExternalCliConfig: vi.fn(),
    updateProvider: vi.fn(),
    stopManagerTask: vi.fn(),
  };
});

async function flush() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
  });
}

describe("AgentManagerPanel", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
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

    vi.mocked(imGatewayApi.listManagerWorkspaces).mockResolvedValue([
      {
        providerId: "feishu-main",
        displayName: "Feishu Main",
        mode: "manager",
        workspacePath: "/tmp/bifrost/agent-manager/feishu-main",
        isCustomWorkspace: false,
        exists: true,
        maxConcurrency: 4,
        showWorkerProgressCard: true,
        defaultTargetWorkDir: "/tmp/repo",
        files: ["AGENTS.md", "MEMORY.md"],
        activeTaskCount: 1,
        totalTaskCount: 1,
      },
    ]);
    vi.mocked(imGatewayApi.listManagerTasks).mockResolvedValue([
      {
        taskId: "wt_demo1",
        providerId: "feishu-main",
        parentSessionKey: "feishu-main:ou_owner",
        workerSessionKey: "mgr-worker:feishu-main:wt_demo1",
        name: "Refactor QUIC socket",
        role: "worker",
        depth: 1,
        runnerId: "Codex",
        adapter: "codex",
        prompt: "Refactor QUIC socket",
        workDir: "/tmp/repo",
        worktreeBranch: "feat/quic-socket",
        status: "running",
        progressCardMessageId: "om_card_1",
        showProgressCard: true,
        notifyParent: true,
        createdAt: 1000,
        updatedAt: 2000,
      },
    ]);
    vi.mocked(imGatewayApi.listManagerDevices).mockResolvedValue([
      {
        id: "local",
        deviceName: "eden-macbook",
        platform: "macos",
        isLocal: true,
        expired: false,
      },
      {
        id: "client-sg-001",
        deviceName: "sg-server",
        platform: "linux",
        isLocal: false,
        grantMode: "permanent",
        expired: false,
      },
    ]);
    vi.mocked(imGatewayApi.listManagerSchedules).mockResolvedValue({
      schedules: [],
      summary: {
        total: 0,
        active: 0,
        paused: 0,
        autoPaused: 0,
        maxPerProvider: 30,
      },
    });
    vi.mocked(imGatewayApi.getExternalCliConfig).mockResolvedValue({
      version: 1,
      defaultRunnerId: "Codex",
      runners: {
        Codex: {
          enabled: true,
          adapter: "codex",
          adapterConfig: {},
          injectBifrostTools: false,
          skillPaths: [],
          deliveryMode: "progress_card",
        },
      },
      channels: {},
    });
    vi.mocked(imGatewayApi.updateProvider).mockResolvedValue({} as never);
    vi.mocked(imGatewayApi.stopManagerTask).mockResolvedValue({
      success: true,
      aborted: true,
      task: {} as never,
    });

    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => {
      root.unmount();
    });
    container.remove();
  });

  it("renders isolated workspaces, paired devices, workers, and toggles provider mode", async () => {
    await act(async () => {
      root.render(
        <ConfigProvider>
          <AgentManagerPanel />
        </ConfigProvider>,
      );
    });
    await flush();

    expect(
      container.querySelector('[data-testid="manager-workspace-card-feishu-main"]'),
    ).toBeTruthy();
    expect(container.textContent).toContain("Refactor QUIC socket");
    expect(container.textContent).toContain("feat/quic-socket");
    expect(
      container.querySelector('[data-testid="manager-device-tag-local"]'),
    ).toBeTruthy();
    expect(
      container.querySelector('[data-testid="manager-device-tag-client-sg-001"]'),
    ).toBeTruthy();

    const modeSwitch = container.querySelector<HTMLButtonElement>(
      '[data-testid="manager-workspace-mode-switch-feishu-main"]',
    );
    expect(modeSwitch).toBeTruthy();
    await act(async () => {
      modeSwitch?.click();
    });
    await flush();

    expect(imGatewayApi.updateProvider).toHaveBeenCalledWith("feishu-main", {
      agent_config: { mode: "direct" },
    });

    const stopBtn = container.querySelector<HTMLButtonElement>(
      '[data-testid="manager-task-stop-wt_demo1"]',
    );
    expect(stopBtn).toBeTruthy();
    await act(async () => {
      stopBtn?.click();
    });
    await flush();

    expect(imGatewayApi.stopManagerTask).toHaveBeenCalledWith("wt_demo1");
  });
});
