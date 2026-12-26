// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { ConfigProvider, message, theme } from "antd";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import * as imGatewayApi from "../../../../api/imGateway";
import { OwnerGrantsSection } from "./OwnerGrantsSection";

vi.mock("../../../../api/imGateway", async () => {
  const actual = await vi.importActual<typeof import("../../../../api/imGateway")>(
    "../../../../api/imGateway",
  );
  return {
    ...actual,
    listOwnerGrants: vi.fn(),
    revokeOwnerGrant: vi.fn(),
    clearOwnerGrants: vi.fn(),
  };
});

async function flush() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
  });
}

describe("OwnerGrantsSection", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    vi.clearAllMocks();
    vi.spyOn(message, "success").mockImplementation((() => {}) as never);
    vi.spyOn(message, "error").mockImplementation((() => {}) as never);
    (globalThis as unknown as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    if (!globalThis.ResizeObserver) {
      globalThis.ResizeObserver = class ResizeObserver {
        observe() {}
        unobserve() {}
        disconnect() {}
      };
    }
    if (!window.matchMedia) {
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
    }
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

  it("renders empty state when provider has no active grants", async () => {
    vi.mocked(imGatewayApi.listOwnerGrants).mockResolvedValue([]);
    await act(async () => {
      root.render(
        <ConfigProvider theme={{ algorithm: theme.defaultAlgorithm }}>
          <OwnerGrantsSection providerId="feishu-main" />
        </ConfigProvider>,
      );
    });
    await flush();

    expect(imGatewayApi.listOwnerGrants).toHaveBeenCalledWith("feishu-main");
    expect(
      container.querySelector('[data-testid="owner-grants-section-feishu-main"]'),
    ).not.toBeNull();
    const clearBtn = container.querySelector(
      '[data-testid="owner-grants-clear-all-feishu-main"]',
    ) as HTMLButtonElement | null;
    expect(clearBtn?.disabled).toBe(true);
  });

  it("renders active grants, revokes a single grant, and clears all grants", async () => {
    const sampleGrants: imGatewayApi.ImOwnerGrant[] = [
      {
        grant_id: "og_multi_1",
        provider_id: "feishu-main",
        chat_id: "oc_group_a",
        requester_open_id: "ou_guest_1",
        granted_by_open_id: "ou_owner_1",
        scope: "multi_use",
        max_uses: 5,
        use_count: 2,
        risk_tier: "write",
        action_pattern: "cmd:cargo test",
        summary: "cargo test",
        created_at: 1_710_000_000_000,
      },
      {
        grant_id: "og_session_2",
        provider_id: "feishu-main",
        chat_id: "oc_group_b",
        requester_open_id: "ou_guest_2",
        granted_by_open_id: "ou_owner_1",
        scope: "session_always",
        session_key: "im:feishu-main:group:oc_group_b",
        thread_scope_key: "feishu:feishu-main:oc_group_b:session:im:feishu-main:group:oc_group_b",
        risk_tier: "sensitive_read",
        action_pattern: "sensitive_path:~/.config/",
        summary: "read config",
        created_at: 1_710_000_100_000,
      },
    ];
    vi.mocked(imGatewayApi.listOwnerGrants)
      .mockResolvedValueOnce(sampleGrants)
      .mockResolvedValueOnce([sampleGrants[1]])
      .mockResolvedValueOnce([]);
    vi.mocked(imGatewayApi.revokeOwnerGrant).mockResolvedValue({ success: true });
    vi.mocked(imGatewayApi.clearOwnerGrants).mockResolvedValue({
      success: true,
      removed: 1,
    });

    await act(async () => {
      root.render(
        <ConfigProvider theme={{ algorithm: theme.defaultAlgorithm }}>
          <OwnerGrantsSection providerId="feishu-main" />
        </ConfigProvider>,
      );
    });
    await flush();

    expect(container.textContent).toContain("oc_group_a");
    expect(container.textContent).toContain("ou_guest_1");
    expect(container.textContent).toContain("2/5");
    expect(container.textContent).toContain("cmd:cargo test");
    expect(container.textContent).toContain("sensitive_path:~/.config/");

    const revokeBtn = container.querySelector(
      '[data-testid="owner-grant-revoke-og_multi_1"]',
    ) as HTMLButtonElement;
    expect(revokeBtn).not.toBeNull();
    await act(async () => {
      revokeBtn.click();
    });
    await flush();

    const confirmBtn = Array.from(document.querySelectorAll(".ant-popconfirm-buttons button"))
      .find((btn) => btn.classList.contains("ant-btn-primary")) as HTMLButtonElement | undefined;
    expect(confirmBtn).toBeDefined();
    await act(async () => {
      confirmBtn?.click();
    });
    await flush();

    expect(imGatewayApi.revokeOwnerGrant).toHaveBeenCalledWith(
      "feishu-main",
      "og_multi_1",
    );

    const clearBtn = container.querySelector(
      '[data-testid="owner-grants-clear-all-feishu-main"]',
    ) as HTMLButtonElement;
    await act(async () => {
      clearBtn.click();
    });
    await flush();

    const confirmButtons = Array.from(
      document.querySelectorAll(".ant-popconfirm-buttons button.ant-btn-primary"),
    ) as HTMLButtonElement[];
    await act(async () => {
      confirmButtons[confirmButtons.length - 1]?.click();
    });
    await flush();

    expect(imGatewayApi.clearOwnerGrants).toHaveBeenCalledWith("feishu-main");
  });
});
