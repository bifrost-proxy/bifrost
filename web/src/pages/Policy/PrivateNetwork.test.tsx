import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { ConfigProvider, theme } from "antd";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { PrivateNetworkSnapshot } from "../../api/policy";

const load = vi.fn<() => Promise<PrivateNetworkSnapshot>>();
const apply = vi.fn();
vi.mock("../../api/policy", () => ({
  loadPrivateNetwork: () => load(),
  applyPrivateNetwork: (...args: unknown[]) => apply(...args),
}));
vi.mock("../../api/client", () => ({
  getApiErrorPayload: (error: { status: number; message: string }) => error,
}));
vi.mock("../../i18n", () => ({
  useI18n: () => ({ t: (key: string) => key }),
}));
import PrivateNetwork from "./PrivateNetwork";

const snapshot: PrivateNetworkSnapshot = {
  revision: 4,
  enabled: false,
  effective: false,
  rules: [],
  groups: [],
  supported: true,
  hot_update: true,
  initialization_required: false,
  reserved: true,
  ha_mode: false,
  listener_available: true,
};
describe.each(["light", "dark"] as const)("private-network policy (%s)", (appearance) => {
  let root: Root;
  let container: HTMLDivElement;
  const find = (id: string) => container.querySelector<HTMLButtonElement>(`[data-testid="${id}"]`)!;
  const click = async (el: HTMLElement) => act(async () => { el.click(); });
  async function mount(value = snapshot) {
    load.mockResolvedValue(value);
    await act(async () => {
      root.render(
        <ConfigProvider theme={{ algorithm: appearance === "dark" ? theme.darkAlgorithm : theme.defaultAlgorithm }}>
          <PrivateNetwork devices={[]} />
        </ConfigProvider>,
      );
      await Promise.resolve();
    });
  }
  beforeEach(() => {
    vi.clearAllMocks();
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    vi.stubGlobal("matchMedia", (query: string) => ({
      matches: false, media: query, addEventListener: vi.fn(), removeEventListener: vi.fn(),
      addListener: vi.fn(), removeListener: vi.fn(), dispatchEvent: vi.fn(),
    }));
    vi.stubGlobal("ResizeObserver", class { observe() {} unobserve() {} disconnect() {} });
    container = document.createElement("div");
    document.body.append(container);
    root = createRoot(container);
  });
  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
  });

  it("explicitly applies the draft with its loaded revision and no implicit grants", async () => {
    apply.mockResolvedValue({ ...snapshot, revision: 5, enabled: true, effective: true });
    await mount();
    expect(find("private-network-enable").getAttribute("aria-checked")).toBe("false");
    expect(find("private-network-save").disabled).toBe(true);
    await click(find("private-network-enable"));
    expect(apply).not.toHaveBeenCalled();
    expect(find("private-network-save").disabled).toBe(false);
    await click(find("private-network-save"));
    expect(apply).toHaveBeenCalledExactlyOnceWith(4, { enabled: true, rules: [], groups: [] });
    expect(container.textContent).toContain("policy.privateNetwork.active");
    expect(find("private-network-save").disabled).toBe(true);
  });

  it("keeps unsupported HA policies read-only", async () => {
    await mount({ ...snapshot, enabled: true, effective: true, ha_mode: true, hot_update: false, supported: false });
    expect(find("private-network-enable").disabled).toBe(true);
    expect(find("private-network-save").disabled).toBe(true);
    expect(container.textContent).toContain("policy.privateNetwork.haReadOnly");
    expect(apply).not.toHaveBeenCalled();
  });

  it("explains first-time initialization without claiming a live enable", async () => {
    await mount({ ...snapshot, reserved: false, hot_update: false, supported: false, initialization_required: true });
    expect(find("private-network-enable").disabled).toBe(true);
    expect(find("private-network-save").disabled).toBe(true);
    expect(container.textContent).toContain("policy.privateNetwork.initializeFirst");
    expect(apply).not.toHaveBeenCalled();
  });

  it("never silently overwrites a conflicting revision", async () => {
    apply.mockRejectedValue({ status: 409, message: "stale revision" });
    await mount();
    await click(find("private-network-enable"));
    await click(find("private-network-save"));
    expect(container.textContent).toContain("stale revision");
    expect(container.textContent).toContain("policy.privateNetwork.conflict");
    expect(find("private-network-save").disabled).toBe(true);
    expect(find("private-network-enable").getAttribute("aria-checked")).toBe("true");
    expect(apply).toHaveBeenCalledTimes(1);
  });
});
