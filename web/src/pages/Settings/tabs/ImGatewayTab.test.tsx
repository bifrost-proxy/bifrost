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
    getProvider: vi.fn(),
    getProviderStatus: vi.fn(),
    getExternalCliConfig: vi.fn(),
    createProvider: vi.fn(),
    updateProvider: vi.fn(),
    updateExternalCliConfig: vi.fn(),
    connectProvider: vi.fn(),
    startFeishuSetup: vi.fn(),
    getFeishuSetupStatus: vi.fn(),
    createFeishuSetupProvider: vi.fn(),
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

  it("defaults legacy provider without manager_session_scope to per_conversation in edit modal and saves it", async () => {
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

  it("displays security mode badge on provider cards and collapses advanced settings by default while preserving fields on save", async () => {
    vi.mocked(imGatewayApi.listProviders).mockResolvedValue([
      {
        id: "feishu-owner-mode",
        provider_type: "feishu",
        display_name: "Owner Bot",
        enabled: true,
        app_id: "cli_owner_1",
        owner_open_id: "ou_owner_1",
        event_connection_enabled: true,
        event_types: ["message.receive"],
        agent_config: {
          mode: "manager",
          security_mode: "owner_manager",
          manager_session_scope: "unified",
          manager_max_concurrency: 6,
          chat_max_concurrency: 8,
          work_dir: "/tmp/custom-work",
          base_instructions: "Keep concise",
        },
        created_at: 1,
        updated_at: 1,
      },
      {
        id: "feishu-strict-mode",
        provider_type: "feishu",
        display_name: "Strict Bot",
        enabled: true,
        app_id: "cli_strict_1",
        owner_open_id: "ou_owner_2",
        event_connection_enabled: true,
        event_types: ["message.receive"],
        agent_config: {
          mode: "manager",
          security_mode: "strict_application",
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

    // Card badges clearly distinguish owner_manager vs strict_application
    const ownerBadge = container.querySelector(
      '[data-testid="settings-im-provider-security-mode-tag-feishu-owner-mode"]',
    );
    const strictBadge = container.querySelector(
      '[data-testid="settings-im-provider-security-mode-tag-feishu-strict-mode"]',
    );
    expect(ownerBadge).not.toBeNull();
    expect(strictBadge).not.toBeNull();
    expect(ownerBadge?.textContent).not.toEqual(strictBadge?.textContent);

    // Open edit modal on the first provider
    const editBtn = container.querySelector<HTMLButtonElement>(
      '[data-testid="settings-im-provider-edit-feishu-owner-mode"]',
    );
    expect(editBtn).not.toBeNull();
    await act(async () => {
      editBtn?.click();
    });
    await flush();

    // Core section is rendered immediately; Advanced collapse is collapsed by default
    expect(
      document.body.querySelector('[data-testid="settings-im-provider-core-section"]'),
    ).not.toBeNull();
    const advancedCollapseHeader = document.body.querySelector<HTMLElement>(
      '[data-testid="settings-im-provider-advanced-collapse"] .ant-collapse-header',
    );
    expect(advancedCollapseHeader).not.toBeNull();
    expect(advancedCollapseHeader?.getAttribute("aria-expanded")).toBe("false");

    // Save WITHOUT expanding Advanced -> all advanced fields remain preserved
    const okButton = document.body.querySelector<HTMLButtonElement>(
      ".ant-modal-footer .ant-btn-primary",
    );
    await act(async () => {
      okButton?.click();
    });
    await flush();

    expect(imGatewayApi.updateProvider).toHaveBeenCalledWith(
      "feishu-owner-mode",
      expect.objectContaining({
        agent_config: expect.objectContaining({
          mode: "manager",
          security_mode: "owner_manager",
          manager_session_scope: "unified",
          manager_max_concurrency: 6,
          chat_max_concurrency: 8,
          work_dir: "/tmp/custom-work",
          base_instructions: "Keep concise",
        }),
      }),
    );
  });

  it("allows expanding advanced thematic groups and switching security_mode to strict_application in edit modal", async () => {
    vi.mocked(imGatewayApi.listProviders).mockResolvedValue([
      {
        id: "feishu-sec-edit",
        provider_type: "feishu",
        display_name: "Feishu Sec Edit",
        enabled: true,
        app_id: "cli_sec_edit",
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

    const editBtn = container.querySelector<HTMLButtonElement>(
      '[data-testid="settings-im-provider-edit-feishu-sec-edit"]',
    );
    await act(async () => {
      editBtn?.click();
    });
    await flush();

    // Initially owner_manager, so strict mode alert is not shown
    expect(
      document.body.querySelector('[data-testid="settings-im-provider-strict-mode-alert"]'),
    ).toBeNull();

    // Expand Advanced collapse and verify thematic sub-groups exist
    const advancedCollapseHeader = document.body.querySelector<HTMLElement>(
      '[data-testid="settings-im-provider-advanced-collapse"] .ant-collapse-header',
    );
    await act(async () => {
      advancedCollapseHeader?.click();
    });
    await flush();
    expect(advancedCollapseHeader?.getAttribute("aria-expanded")).toBe("true");
    expect(
      document.body.querySelector('[data-testid="settings-im-provider-advanced-session"]'),
    ).not.toBeNull();
    expect(
      document.body.querySelector('[data-testid="settings-im-provider-advanced-group"]'),
    ).not.toBeNull();
    expect(
      document.body.querySelector('[data-testid="settings-im-provider-advanced-runtime"]'),
    ).not.toBeNull();

    // Switch security_mode to strict_application via Ant Design Select
    const securitySelect = document.body.querySelector<HTMLElement>(
      '[data-testid="settings-im-provider-security-mode-select"] .ant-select-selector',
    ) ?? document.body.querySelector<HTMLElement>(
      '[data-testid="settings-im-provider-security-mode-select"]',
    );
    expect(securitySelect).not.toBeNull();
    await act(async () => {
      securitySelect?.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    });
    await flush();

    const options = Array.from(
      document.body.querySelectorAll<HTMLElement>(".ant-select-item-option"),
    );
    const strictOption = options.find((opt) =>
      opt.textContent?.toLowerCase().includes("strict") ||
      opt.textContent?.includes("严格"),
    );
    expect(strictOption).toBeDefined();
    await act(async () => {
      strictOption?.click();
    });
    await flush();

    expect(
      document.body.querySelector('[data-testid="settings-im-provider-strict-mode-alert"]'),
    ).not.toBeNull();

    const okButton = document.body.querySelector<HTMLButtonElement>(
      ".ant-modal-footer .ant-btn-primary",
    );
    await act(async () => {
      okButton?.click();
    });
    await flush();

    expect(imGatewayApi.updateProvider).toHaveBeenCalledWith(
      "feishu-sec-edit",
      expect.objectContaining({
        agent_config: expect.objectContaining({
          security_mode: "strict_application",
        }),
      }),
    );
  });

  it("allows selecting security_mode in the create-provider configure step with grouped core/advanced layout", async () => {
    vi.mocked(imGatewayApi.listProviders).mockResolvedValue([]);
    vi.mocked(imGatewayApi.startFeishuSetup).mockResolvedValue({
      success: true,
      session_id: "fas_test_1",
      verification_url: "https://open.feishu.cn/setup/test",
      expires_at: Date.now() + 600_000,
      expires_in_seconds: 600,
      interval_seconds: 2,
      brand: "feishu",
    });
    vi.mocked(imGatewayApi.getFeishuSetupStatus).mockResolvedValue({
      success: true,
      status: "confirmed",
      app_id: "cli_new_feishu",
      secret_configured: true,
      owner_open_id: "ou_new_owner",
      brand: "feishu",
      base_url: "https://open.feishu.cn/open-apis",
    });
    const created: imGatewayApi.ImProviderConfig = {
      id: "feishu-main",
      provider_type: "feishu",
      display_name: "New Feishu",
      enabled: true,
      app_id: "cli_new_feishu",
      secret_configured: true,
      owner_open_id: "ou_new_owner",
      owner_auth_enabled: true,
      non_owner_dm_policy: "deny",
      event_connection_enabled: true,
      event_types: ["message.receive"],
      agent_config: { mode: "manager" },
      created_at: 1,
      updated_at: 1,
    };
    vi.mocked(imGatewayApi.createFeishuSetupProvider).mockResolvedValue({
      success: true,
      provider: created,
    });
    vi.mocked(imGatewayApi.connectProvider).mockResolvedValue({ success: true });
    vi.mocked(imGatewayApi.getProvider).mockResolvedValue(created);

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

    // Open Add Provider modal
    const addBtn = Array.from(container.querySelectorAll<HTMLButtonElement>("button")).find((btn) =>
      btn.querySelector(".anticon-plus") !== null,
    );
    expect(addBtn).toBeDefined();
    await act(async () => {
      addBtn?.click();
    });
    await flush();

    // Step 0: select Feishu card and click Next
    const feishuCard = Array.from(document.body.querySelectorAll<HTMLElement>(".ant-card")).find(
      (card) => card.textContent?.includes("Feishu") || card.textContent?.includes("飞书"),
    );
    expect(feishuCard).toBeDefined();
    await act(async () => {
      feishuCard?.click();
    });
    await flush();

    const nextBtn = document.body.querySelector<HTMLButtonElement>(
      ".ant-modal-footer .ant-btn-primary",
    );
    await act(async () => {
      nextBtn?.click();
    });
    await flush();
    expect(imGatewayApi.startFeishuSetup).toHaveBeenCalledWith({ brand: "feishu" });

    // Wait for the 2s Feishu setup poll to confirm and auto-advance to Step 2 (Configure)
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 2200));
    });
    await flush();

    // Step 2: Core section is visible, Advanced section is collapsed by default
    expect(
      document.body.querySelector('[data-testid="settings-im-provider-core-section"]'),
    ).not.toBeNull();
    const advancedHeader = document.body.querySelector<HTMLElement>(
      '[data-testid="settings-im-provider-advanced-collapse"] .ant-collapse-header',
    );
    expect(advancedHeader?.getAttribute("aria-expanded")).toBe("false");

    // Select strict_application in Step 2 Configure
    const securitySelect =
      document.body.querySelector<HTMLElement>(
        '[data-testid="settings-im-provider-security-mode-select"] .ant-select-selector',
      ) ??
      document.body.querySelector<HTMLElement>(
        '[data-testid="settings-im-provider-security-mode-select"]',
      );
    expect(securitySelect).not.toBeNull();
    await act(async () => {
      securitySelect?.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    });
    await flush();

    const strictOption = Array.from(
      document.body.querySelectorAll<HTMLElement>(".ant-select-item-option"),
    ).find(
      (opt) => opt.textContent?.toLowerCase().includes("strict") || opt.textContent?.includes("严格"),
    );
    expect(strictOption).toBeDefined();
    await act(async () => {
      strictOption?.click();
    });
    await flush();

    // Click Save Configuration
    const saveBtn = document.body.querySelector<HTMLButtonElement>(
      ".ant-modal-footer .ant-btn-primary",
    );
    await act(async () => {
      saveBtn?.click();
    });
    await flush();

    expect(imGatewayApi.updateProvider).toHaveBeenCalledWith(
      "feishu-main",
      expect.objectContaining({
        agent_config: expect.objectContaining({
          security_mode: "strict_application",
        }),
      }),
    );
  });

  it("displays workspace_scoped badge on provider card and saves workspace_allowed_paths in edit modal", async () => {
    vi.mocked(imGatewayApi.listProviders).mockResolvedValue([
      {
        id: "feishu-ws-ui",
        provider_type: "feishu",
        display_name: "Workspace Scoped Bot",
        enabled: true,
        app_id: "cli_ws_ui",
        owner_open_id: "ou_owner",
        event_connection_enabled: true,
        event_types: ["message.receive"],
        agent_config: {
          mode: "manager",
          security_mode: "workspace_scoped",
          workspace_allowed_paths: ["/tmp/repo-a", "/tmp/repo-b"],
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

    // Card shows workspace_scoped badge
    const badge = container.querySelector(
      '[data-testid="settings-im-provider-security-mode-tag-feishu-ws-ui"]',
    );
    expect(badge).not.toBeNull();
    expect(
      badge?.textContent?.includes("Workspace Scoped") ||
        badge?.textContent?.includes("工作区受控"),
    ).toBe(true);

    // Open edit modal -> workspace_scoped alert & textarea prefilled
    const editBtn = container.querySelector<HTMLButtonElement>(
      '[data-testid="settings-im-provider-edit-feishu-ws-ui"]',
    );
    await act(async () => {
      editBtn?.click();
    });
    await flush();

    expect(
      document.body.querySelector('[data-testid="settings-im-provider-workspace-scoped-alert"]'),
    ).not.toBeNull();
    const textarea = document.body.querySelector<HTMLTextAreaElement>(
      '[data-testid="settings-im-provider-workspace-allowed-paths-input"]',
    );
    expect(textarea).not.toBeNull();
    expect(textarea?.value).toBe("/tmp/repo-a\n/tmp/repo-b");

    // Update textarea with duplicate + trailing slash + blank line
    const nativeSetter = Object.getOwnPropertyDescriptor(
      window.HTMLTextAreaElement.prototype,
      "value",
    )?.set;
    await act(async () => {
      nativeSetter?.call(textarea, "/tmp/repo-a/\n\n/tmp/repo-c\n/tmp/repo-a");
      textarea?.dispatchEvent(new Event("input", { bubbles: true }));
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
      "feishu-ws-ui",
      expect.objectContaining({
        agent_config: expect.objectContaining({
          security_mode: "workspace_scoped",
          workspace_allowed_paths: ["/tmp/repo-a", "/tmp/repo-c"],
        }),
      }),
    );
  });
});
