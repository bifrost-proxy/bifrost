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
    listOwnerGrants: vi.fn().mockResolvedValue([]),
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
    vi.mocked(imGatewayApi.listOwnerGrants).mockResolvedValue([]);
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
        secret_configured: true,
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


  it("defaults Feishu group_thread_auto_follow switch to mention_only, hides it for Weixin, and toggles to auto_selective", async () => {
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
      {
        id: "weixin-main",
        provider_type: "weixin",
        display_name: "Weixin Bot",
        enabled: true,
        secret_configured: true,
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

    const feishuAutoSwitch = container.querySelector<HTMLButtonElement>(
      '[data-testid="settings-im-provider-group-auto-follow-switch-feishu-main"]',
    );
    expect(feishuAutoSwitch).not.toBeNull();
    expect(feishuAutoSwitch?.getAttribute("aria-checked")).toBe("false");

    expect(
      container.querySelector(
        '[data-testid="settings-im-provider-group-auto-follow-switch-weixin-main"]',
      ),
    ).toBeNull();

    await act(async () => {
      feishuAutoSwitch?.click();
    });
    await flush();

    expect(imGatewayApi.updateProvider).toHaveBeenCalledWith("feishu-main", {
      group_thread_auto_follow: {
        policy: "auto_selective",
        triage_mode: "lightweight",
        debounce_ms: 2000,
        confidence_threshold: 0.7,
        idle_ttl_hours: 24,
        allow_non_owner_worker_relay: false,
      },
    });
  });

  it("shows group_thread_auto_follow tuning controls in Feishu edit modal when auto_selective is active", async () => {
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
        group_thread_auto_follow: {
          policy: "auto_selective",
          triage_mode: "lightweight",
          debounce_ms: 2500,
          confidence_threshold: 0.75,
          idle_ttl_hours: 12,
          allow_non_owner_worker_relay: false,
        },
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

    const editButtons = Array.from(container.querySelectorAll<HTMLButtonElement>("button")).filter(
      (btn) => btn.querySelector(".anticon-edit") !== null,
    );
    await act(async () => {
      editButtons[0].click();
    });
    await flush();

    const relaySwitch = document.body.querySelector<HTMLButtonElement>(
      '[data-testid="settings-im-provider-allow-non-owner-relay-switch"]',
    );
    expect(relaySwitch).not.toBeNull();
    expect(relaySwitch?.getAttribute("aria-checked")).toBe("false");

    await act(async () => {
      relaySwitch?.click();
    });
    await flush();

    const okButton = document.body.querySelector<HTMLButtonElement>(
      ".ant-modal-footer .ant-btn-primary",
    );
    await act(async () => {
      okButton?.click();
    });
    await flush();

    expect(imGatewayApi.updateProvider).toHaveBeenCalledWith(
      "feishu-main",
      expect.objectContaining({
        group_thread_auto_follow: {
          policy: "auto_selective",
          triage_mode: "lightweight",
          debounce_ms: 2500,
          confidence_threshold: 0.75,
          idle_ttl_hours: 12,
          allow_non_owner_worker_relay: true,
        },
      }),
    );
  });

  it("defaults Feishu non-owner DM policy to deny and saves create_group with scope and missing-owner hints", async () => {
    vi.mocked(imGatewayApi.listProviders).mockResolvedValue([
      {
        id: "feishu-dm-ui",
        provider_type: "feishu",
        display_name: "Feishu DM UI",
        enabled: true,
        app_id: "cli_dm_ui",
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

    // Open edit modal for the Feishu provider
    const editButtons = Array.from(container.querySelectorAll<HTMLButtonElement>("button")).filter(
      (btn) => btn.querySelector(".anticon-edit") !== null,
    );
    await act(async () => {
      editButtons[0].click();
    });
    await flush();

    // Default policy is `deny`
    const denyRadio = document.body.querySelector<HTMLInputElement>(
      '[data-testid="settings-im-provider-non-owner-dm-policy-deny"] input[type="radio"]',
    ) ?? document.body.querySelector<HTMLInputElement>(
      'input[type="radio"][value="deny"]',
    );
    expect(denyRadio).not.toBeNull();
    expect(denyRadio?.checked).toBe(true);

    // Switch to `create_group`
    const createGroupRadio = document.body.querySelector<HTMLInputElement>(
      '[data-testid="settings-im-provider-non-owner-dm-policy-create-group"] input[type="radio"]',
    ) ?? document.body.querySelector<HTMLInputElement>(
      'input[type="radio"][value="create_group"]',
    );
    expect(createGroupRadio).not.toBeNull();
    await act(async () => {
      createGroupRadio?.click();
    });
    await flush();

    // Scope hint and missing-owner warning are shown when owner_open_id is unset
    expect(
      document.body.querySelector('[data-testid="settings-im-provider-create-group-scope-hint"]'),
    ).not.toBeNull();
    expect(
      document.body.querySelector(
        '[data-testid="settings-im-provider-create-group-missing-owner-warning"]',
      ),
    ).not.toBeNull();

    // Save modal -> sends non_owner_dm_policy: "create_group"
    const okButton = document.body.querySelector<HTMLButtonElement>(
      ".ant-modal-footer .ant-btn-primary",
    );
    await act(async () => {
      okButton?.click();
    });
    await flush();

    expect(imGatewayApi.updateProvider).toHaveBeenCalledWith(
      "feishu-dm-ui",
      expect.objectContaining({
        non_owner_dm_policy: "create_group",
      }),
    );
  });

  it("renders manager_session_scope select in provider edit modal and preserves per_conversation on save", async () => {
    vi.mocked(imGatewayApi.listProviders).mockResolvedValue([
      {
        id: "feishu-scope-ui",
        provider_type: "feishu",
        display_name: "Feishu Scope UI",
        enabled: true,
        app_id: "cli_scope_ui",
        event_connection_enabled: true,
        event_types: ["message.receive"],
        agent_config: {
          mode: "manager",
          manager_session_scope: "per_conversation",
        },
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

    const editButtons = Array.from(container.querySelectorAll<HTMLButtonElement>("button")).filter(
      (btn) => btn.querySelector(".anticon-edit") !== null,
    );
    await act(async () => {
      editButtons[0].click();
    });
    await flush();

    const scopeSelect = document.body.querySelector(
      '[data-testid="settings-im-provider-manager-session-scope-select"]',
    );
    expect(scopeSelect).not.toBeNull();

    const okButton = document.body.querySelector<HTMLButtonElement>(
      ".ant-modal-footer .ant-btn-primary",
    );
    await act(async () => {
      okButton?.click();
    });
    await flush();

    expect(imGatewayApi.updateProvider).toHaveBeenCalledWith(
      "feishu-scope-ui",
      expect.objectContaining({
        agent_config: expect.objectContaining({
          manager_session_scope: "per_conversation",
        }),
      }),
    );
  });
});
