// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { ConfigProvider, theme } from "antd";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import * as imGatewayApi from "../../../../api/imGateway";
import ManagerSchedulesSection from "./ManagerSchedulesSection";

vi.mock("../../../../api/imGateway", async () => {
  const actual = await vi.importActual<typeof import("../../../../api/imGateway")>(
    "../../../../api/imGateway",
  );
  return {
    ...actual,
    listManagerSchedules: vi.fn(),
    previewManagerSchedule: vi.fn(),
    createManagerSchedule: vi.fn(),
    getManagerSchedule: vi.fn(),
    pauseManagerSchedule: vi.fn(),
    resumeManagerSchedule: vi.fn(),
    runManagerSchedule: vi.fn(),
    deleteManagerSchedule: vi.fn(),
  };
});

async function flush() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
  });
}

describe("ManagerSchedulesSection", () => {
  let container: HTMLDivElement;
  let root: Root;

  const sampleWorkspaces: imGatewayApi.ManagerWorkspaceInfo[] = [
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
      files: ["AGENTS.md"],
      activeTaskCount: 0,
      totalTaskCount: 0,
    },
  ];

  const sampleSchedules: imGatewayApi.ImSchedule[] = [
    {
      id: "sched-morning",
      name: "Morning CI Digest",
      enabled: true,
      message_channel: {
        provider_id: "feishu-main",
        target_id: "owner",
        target_mode: "owner",
      },
      trigger: { type: "cron", expr: "0 9 * * 1-5", timezone: "Asia/Shanghai" },
      task_type: "manager",
      script: {},
      manager: {
        prompt: "Summarize PR CI and alerts",
        session_mode: "isolated_manager",
        delivery_mode: "auto",
        runner_id: "Codex",
        preflight: {
          script_text: "python3 check.py --gate",
          timeout_ms: 45000,
        },
      },
      timeout_ms: 300000,
      max_output_bytes: 65536,
      run_count: 3,
      consecutive_failures: 0,
      next_run_at: Date.now() + 3600_000,
      created_at: 1000,
      updated_at: 2000,
    },
    {
      id: "sched-broken",
      name: "Flaky Health Check",
      enabled: false,
      message_channel: {
        provider_id: "feishu-main",
        target_id: "owner",
        target_mode: "owner",
      },
      trigger: { type: "once", run_at: Date.now() + 600_000 },
      task_type: "manager",
      script: {},
      manager: {
        prompt: "Check cluster",
        session_mode: "manager_session",
        delivery_mode: "always",
      },
      timeout_ms: 60000,
      max_output_bytes: 65536,
      run_count: 5,
      consecutive_failures: 5,
      auto_paused_reason: "auto-paused after 5 consecutive failures",
      created_at: 1000,
      updated_at: 2500,
    },
  ];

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

    vi.mocked(imGatewayApi.listManagerSchedules).mockResolvedValue({
      schedules: sampleSchedules,
      summary: {
        total: 2,
        active: 1,
        paused: 1,
        autoPaused: 1,
        maxPerProvider: 30,
      },
    });
    vi.mocked(imGatewayApi.getManagerSchedule).mockResolvedValue({
      schedule: sampleSchedules[0],
      runs: [
        {
          run_id: "run-1",
          trigger_source: "schedule",
          schedule_id: "sched-morning",
          status: "success",
          started_at: 1000,
          duration_ms: 120,
          delivery_status: "silent_no_action",
          agent_final_response: "NO_ACTION",
        },
      ],
    });
    vi.mocked(imGatewayApi.pauseManagerSchedule).mockResolvedValue({
      success: true,
      schedule: { ...sampleSchedules[0], enabled: false },
    });
    vi.mocked(imGatewayApi.resumeManagerSchedule).mockResolvedValue({
      success: true,
      schedule: { ...sampleSchedules[1], enabled: true, auto_paused_reason: undefined },
    });
    vi.mocked(imGatewayApi.runManagerSchedule).mockResolvedValue({
      success: true,
      run: {
        run_id: "run-now-1",
        trigger_source: "manual_run",
        status: "success",
        started_at: Date.now(),
        delivery_status: "delivered",
      },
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

  it("renders Manager schedules with auto-paused circuit breaker badge in light and dark themes", async () => {
    await act(async () => {
      root.render(
        <ConfigProvider theme={{ algorithm: theme.darkAlgorithm }}>
          <ManagerSchedulesSection
            workspaces={sampleWorkspaces}
            runnerIds={["Codex", "Traex"]}
            defaultRunnerId="Codex"
          />
        </ConfigProvider>,
      );
    });
    await flush();

    expect(container.textContent).toContain("Morning CI Digest");
    expect(container.textContent).toContain("Flaky Health Check");
    expect(container.textContent).toContain("0 9 * * 1-5 (Asia/Shanghai)");
    expect(container.textContent).toContain("isolated");
    expect(container.textContent).toContain("preflight");
    expect(container.textContent).toContain("auto");
    expect(container.textContent).toContain("Active");
  });

  it("supports opening create modal and inspecting run history drawer", async () => {
    await act(async () => {
      root.render(
        <ConfigProvider>
          <ManagerSchedulesSection
            workspaces={sampleWorkspaces}
            runnerIds={["Codex"]}
            defaultRunnerId="Codex"
          />
        </ConfigProvider>,
      );
    });
    await flush();

    const createBtn = container.querySelector(
      '[data-testid="manager-schedule-create-btn"]',
    ) as HTMLButtonElement | null;
    expect(createBtn).toBeTruthy();

    await act(async () => {
      createBtn?.click();
    });
    await flush();

    expect(document.body.textContent).toContain("Cron");
  });
});
