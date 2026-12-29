import { act } from "react";
import { createRoot } from "react-dom/client";
import { MemoryRouter } from "react-router-dom";
import { expect, it, vi } from "vitest";
import type { Settings } from "../../../api/vpn";
const loadPorts = vi.fn<(signal: AbortSignal) => Promise<Settings>>();
vi.mock("../../../api/vpn", async () => {
  const actual =
    await vi.importActual<typeof import("../../../api/vpn")>(
      "../../../api/vpn",
    );
  return { ...actual, loadPorts: (signal: AbortSignal) => loadPorts(signal) };
});
vi.mock("../../../i18n", () => ({
  useI18n: () => ({ t: (key: string) => key }),
}));
import VpnPorts from "./VpnPorts";

it.each(["vpn", "https"] as const)(
  "exposes the canonical private-network entry only in VPN mode (%s)",
  async (mode) => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    vi.stubGlobal("matchMedia", () => ({
      matches: false,
      addListener: vi.fn(),
      removeListener: vi.fn(),
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    }));
    vi.stubGlobal(
      "ResizeObserver",
      class {
        observe() {}
        unobserve() {}
        disconnect() {}
      },
    );
    const node = document.createElement("div");
    document.body.append(node);
    const root = createRoot(node);
    try {
      loadPorts.mockResolvedValue({
        mode,
        ports: {
          https_port: 8101,
          ss_port: 8102,
          trojan_port: 8103,
          hysteria2_port: 8104,
          tuic_port: 8105,
          wireguard_port: 8106,
        },
      });
      await act(async () => {
        root.render(
          <MemoryRouter>
            <VpnPorts onApplied={() => {}} />
          </MemoryRouter>,
        );
        await Promise.resolve();
      });
      const client = node.querySelector('[data-testid="vpn-client"]');
      expect(client?.querySelector("a")?.getAttribute("href")).toBe("/vpn-client");
      expect(client?.textContent).toContain("bifrost vpn open");
      expect(client?.textContent).toContain("bifrost vpn manage");
      expect(client?.textContent).toContain("bifrost vpn service dashboard");
      const link = node.querySelector<HTMLAnchorElement>(
        '[data-testid="vpn-private-network-link"]',
      );
      if (mode === "vpn")
        expect(link?.getAttribute("href")).toBe("/policy?view=private-network");
      else expect(link).toBeNull();
    } finally {
      await act(async () => root.unmount());
      node.remove();
      vi.unstubAllGlobals();
    }
  },
);
