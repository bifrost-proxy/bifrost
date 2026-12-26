// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router-dom";
import { ConfigProvider } from "antd";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import * as imGatewayApi from "../../../api/imGateway";
import * as apiClient from "../../../api/client";
import ImGatewayTab from "./ImGatewayTab";

vi.mock("../../../api/imGateway", async () => {
  const actual = await vi.importActual<typeof import("../../../api/imGateway")>(
    "../../../api/imGateway",
  );
  return {
    ...actual,
    listProviders: vi.fn(),
    getProviderStatus: vi.fn(),
    getExternalCliConfig: vi.fn(),
    updateProvider: vi.fn(),
    updateExternalCliConfig: vi.fn(),
  };
});

vi.mock("../../../api/client", async () => {
  const actual = await vi.importActual<typeof import("../../../api/client")>(
    "../../../api/client",
  );
  return {
    ...actual,
    get: vi.fn(),
  };
});

async function flush() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    await new Promise((resolve) => setTimeout(resolve, 20));
  });
}

describe("ImGatewayTab group_reply_in_thread switch", () => {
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

    vi.mocked(apiClient.get).mockResolvedValue({
      enabled: true,
      runner: { custom: "Codex" },
      work_dir: "/tmp/workspace",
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
    vi.mocked(imGatewayApi.getProviderStatus).mockResolvedValue({
      state: "connected",
      reconnect_count: 0,
    });
    vi.mocked(imGatewayApi.updateProvider).mockResolvedValue({
      id: "feishu-main",
      provider_type: "feishu",
      display_name: "Feishu Bot",
      enabled: true,
      event_connection_enabled: true,
      event_types: [],
      created_at: 1,
      updated_at: 2,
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
    document.body.innerHTML = "";
  });

  it("defaults Feishu group_reply_in_thread switch to true, hides it for Weixin, and saves false on toggle", async () => {
    vi.mocked(imGatewayApi.listProviders).mockResolvedValue([
      {
        id: "feishu-main",
        provider_type: "feishu",
        display_name: "Feishu Bot",
        enabled: true,
        app_id: "cli_bot_1",
        owner_open_id: "ou_owner",
        event_connection_enabled: true,
        event_types: ["message.receive"],
        // Legacy provider without explicit group_reply_in_thread -> defaults to true
        agent_config: { mode: "manager" },
        created_at: 1,
        updated_at: 1,
      },
      {
        id: "weixin-main",
        provider_type: "weixin",
        display_name: "Weixin Bot",
        enabled: true,
        event_connection_enabled: true,
        event_types: ["message.receive"],
        created_at: 1,
        updated_at: 1,
      },
    ]);

    await act(async () => {
      root.render(
        <MemoryRouter>
          <ConfigProvider>
            <ImGatewayTab visibleSections={["connections"]} />
          </ConfigProvider>
        </MemoryRouter>,
      );
    });
    await flush();

    // Feishu card switch is visible and checked by default
    const feishuCardSwitch = container.querySelector<HTMLButtonElement>(
      '[data-testid="settings-im-provider-group-thread-switch-feishu-main"]',
    );
    expect(feishuCardSwitch).not.toBeNull();
    expect(feishuCardSwitch?.getAttribute("aria-checked")).toBe("true");

    // Weixin card does NOT show Feishu group thread switch
    expect(
      container.querySelector(
        '[data-testid="settings-im-provider-group-thread-switch-weixin-main"]',
      ),
    ).toBeNull();

    // Toggling card switch sends group_reply_in_thread: false
    await act(async () => {
      feishuCardSwitch?.click();
    });
    await flush();

    expect(imGatewayApi.updateProvider).toHaveBeenCalledWith("feishu-main", {
      agent_config: {
        mode: "manager",
        group_reply_in_thread: false,
      },
    });
  });

  it("exposes group_reply_in_thread switch inside Feishu provider edit modal and submits toggled payload", async () => {
    vi.mocked(imGatewayApi.listProviders).mockResolvedValue([
      {
        id: "feishu-main",
        provider_type: "feishu",
        display_name: "Feishu Bot",
        enabled: true,
        app_id: "cli_bot_1",
        owner_open_id: "ou_owner",
        event_connection_enabled: true,
        event_types: ["message.receive"],
        agent_config: { mode: "manager" },
        created_at: 1,
        updated_at: 1,
      },
    ]);

    await act(async () => {
      root.render(
        <MemoryRouter>
          <ConfigProvider>
            <ImGatewayTab visibleSections={["connections"]} />
          </ConfigProvider>
        </MemoryRouter>,
      );
    });
    await flush();

    // Click Edit button on the Feishu provider card
    const editButtons = Array.from(container.querySelectorAll<HTMLButtonElement>("button")).filter(
      (btn) => btn.querySelector(".anticon-edit") !== null,
    );
    expect(editButtons.length).toBeGreaterThan(0);

    await act(async () => {
      editButtons[0].click();
    });
    await flush();

    const modalSwitch = document.body.querySelector<HTMLButtonElement>(
      '[data-testid="settings-im-provider-group-reply-in-thread-switch"]',
    );
    expect(modalSwitch).not.toBeNull();
    expect(modalSwitch?.getAttribute("aria-checked")).toBe("true");

    // Toggle off -> pure group mode
    await act(async () => {
      modalSwitch?.click();
    });
    await flush();
    expect(modalSwitch?.getAttribute("aria-checked")).toBe("false");

    // Click Modal OK button to save
    const okButton = document.body.querySelector<HTMLButtonElement>(
      ".ant-modal-footer .ant-btn-primary",
    );
    expect(okButton).not.toBeNull();
    await act(async () => {
      okButton?.click();
    });
    await flush();

    expect(imGatewayApi.updateProvider).toHaveBeenCalledWith(
      "feishu-main",
      expect.objectContaining({
        agent_config: expect.objectContaining({
          group_reply_in_thread: false,
        }),
      }),
    );
  });
});
