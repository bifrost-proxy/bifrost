import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router-dom";
import { App as AntApp, ConfigProvider, theme } from "antd";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Accounts, Profile } from "../../api/policy";

const devicesMock = vi.fn<() => Promise<Accounts>>();
const changeDeviceMock = vi.fn();
const exportDeviceMock = vi.fn();
const exportMixedDeviceMock = vi.fn();

vi.mock("../../api/policy", async () => {
  const actual = await vi.importActual<typeof import("../../api/policy")>(
    "../../api/policy",
  );
  return {
    ...actual,
    devices: () => devicesMock(),
    changeDevice: (...args: unknown[]) => changeDeviceMock(...args),
    exportDevice: (...args: unknown[]) => exportDeviceMock(...args),
    exportMixedDevice: (...args: unknown[]) => exportMixedDeviceMock(...args),
  };
});

vi.mock("../../i18n", () => ({
  useI18n: () => ({ locale: "en-US" }),
}));

import Devices from "./Devices";

const sampleProfile: Profile = {
  config: { outbounds: [{ tag: "gateway", server: "192.168.8.48" }] },
  bpf: "AwH/",
  frames: ["frame-one", "frame-two"],
};

const baseAccounts: Accounts = {
  revision: 1,
  local_ips: ["192.168.8.48", "192.168.8.68"],
  listeners: [
    {
      protocol: "tuic",
      host: "192.168.8.48",
      port: 8446,
      supported: true,
    },
  ],
  rows: [
    {
      id: "7ba1b05a-c376-46ff-83bb-0baea11514fc",
      protocol: "tuic",
      name: "iPhone",
      target: "auto",
      managed: true,
      export_blocked: null,
      enabled: true,
      available: true,
      online: false,
      last: null,
      ip: null,
      up: 0,
      down: 0,
    },
  ],
};

async function flush() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });
}

function setInputValue(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(
    HTMLInputElement.prototype,
    "value",
  )?.set;
  setter?.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

describe.each(["light", "dark"] as const)("Policy Devices (%s)", (appearance) => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    vi.clearAllMocks();
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    vi.stubGlobal("matchMedia", (query: string) => ({
      matches: appearance === "dark" && query.includes("dark"),
      media: query,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      addListener: vi.fn(),
      removeListener: vi.fn(),
      dispatchEvent: vi.fn(),
    }));
    vi.stubGlobal(
      "ResizeObserver",
      class {
        observe() {}
        unobserve() {}
        disconnect() {}
      },
    );
    container = document.createElement("div");
    document.body.append(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    document.body.innerHTML = "";
    vi.unstubAllGlobals();
  });

  async function renderDevices() {
    await act(async () => {
      root.render(
        <MemoryRouter>
          <ConfigProvider
            theme={{
              algorithm:
                appearance === "dark"
                  ? theme.darkAlgorithm
                  : theme.defaultAlgorithm,
            }}
          >
            <AntApp>
              <Devices nodes={[]} />
            </AntApp>
          </ConfigProvider>
        </MemoryRouter>,
      );
    });
    await flush();
  }

  it.each([undefined, false, true])(
    "only offers quick export when private networking is active (%s)",
    async (enabled) => {
      devicesMock.mockResolvedValue({
        ...baseAccounts,
        private_enabled: enabled,
        listeners: [
          {
            protocol: "hysteria2",
            supported: true,
            host: "vpn.example.org",
            port: 8445,
          },
          {
            protocol: "wireguard",
            supported: true,
            host: "127.0.0.1",
            port: 51820,
            private_network: true,
          },
        ],
      });
      await renderDevices();
      const button = Array.from(document.querySelectorAll("button")).find(
        (b) => b.textContent?.includes("New device"),
      );
      expect(!!button).toBe(!!enabled);
      if (!button) return;
      await act(async () => button.click());
      expect(
        document.querySelector<HTMLInputElement>("#quick_host")?.value,
      ).toBe("vpn.example.org");
      expect(document.body.textContent).toContain("Create and download .bpf");
    },
  );

  it("shows private-only export hint and keeps private-only scope immutable on edit", async () => {
    devicesMock.mockResolvedValue({
      ...baseAccounts,
      rows: [
        {
          id: "priv-wg-1",
          protocol: "wireguard",
          name: "LAN peer",
          target: "auto",
          managed: true,
          private_only: true,
          export_blocked: "private_only_export",
          enabled: true,
          available: false,
          private_endpoint_available: true,
          online: false,
          last: null,
          ip: null,
          up: 0,
          down: 0,
          private_ip: "10.77.0.4",
        },
      ],
    });
    await renderDevices();
    const qrButton = Array.from(document.querySelectorAll("button")).find(
      (b) => b.textContent?.includes("QR & files"),
    );
    expect(qrButton?.disabled).toBe(true);
    expect(qrButton?.getAttribute("title")).toContain("Private-only");
    const editButton = Array.from(document.querySelectorAll("button")).find(
      (b) => b.textContent?.trim() === "Edit",
    );
    expect(editButton).toBeTruthy();
    await act(async () => editButton!.click());
    expect(
      document.querySelector<HTMLInputElement>("#target")?.disabled,
    ).toBe(true);
  });

  it("auto-generates QR profile with default LAN IP and switches candidate IPs", async () => {
    devicesMock.mockResolvedValue(baseAccounts);
    exportDeviceMock.mockResolvedValue(sampleProfile);

    await renderDevices();

    const qrButton = Array.from(document.querySelectorAll("button")).find(
      (btn) => btn.textContent?.includes("QR & files"),
    );
    expect(qrButton).toBeTruthy();

    await act(async () => {
      qrButton!.click();
    });
    await flush();

    const input = document.querySelector<HTMLInputElement>(
      'input[aria-label="Server address"]',
    );
    expect(input?.value).toBe("192.168.8.48");
    expect(exportDeviceMock).toHaveBeenCalledTimes(1);
    expect(exportDeviceMock).toHaveBeenCalledWith(
      1,
      baseAccounts.rows[0],
      "192.168.8.48",
    );
    expect(document.body.textContent).toContain("1 / 2");
    expect(document.body.textContent).toContain("Download .bpf");

    const secondaryIpButton = document.querySelector<HTMLButtonElement>(
      '[data-testid="device-export-host-option-192.168.8.68"]',
    );
    expect(secondaryIpButton).toBeTruthy();
    await act(async () => {
      secondaryIpButton!.click();
    });
    await flush();

    expect(input?.value).toBe("192.168.8.68");
    expect(exportDeviceMock).toHaveBeenLastCalledWith(
      1,
      baseAccounts.rows[0],
      "192.168.8.68",
    );

    exportDeviceMock.mockRejectedValueOnce({
      isAxiosError: true,
      response: {
        status: 400,
        data: {
          error:
            "Server address cannot use .local, .invalid, or localhost; enter a reachable LAN/public IP or DNS hostname",
        },
      },
    });
    await act(async () => {
      setInputValue(input!, "bifrost.local");
    });
    const generateButton = Array.from(document.querySelectorAll("button")).find(
      (btn) => btn.textContent?.includes("Generate profile"),
    );
    await act(async () => {
      generateButton!.click();
    });
    await flush();

    expect(document.body.textContent).toContain(
      "Server address cannot use .local, .invalid, or localhost",
    );
    expect(document.body.textContent).not.toContain("Download .bpf");
  });

  it("offers a private WireGuard endpoint in a mixed HY2 profile without TUIC", async () => {
    const proxy = { ...baseAccounts.rows[0], protocol: "hysteria2" };
    const privateDevice = {
      ...baseAccounts.rows[0],
      id: "edef7dc7-8da7-446a-9a85-85c46c6fdcb1",
      protocol: "wireguard",
      name: "Private Mac",
      private_ip: "10.77.0.4",
      available: false,
      private_endpoint_available: true,
    };
    devicesMock.mockResolvedValue({
      ...baseAccounts,
      private_ha_mode: true,
      listeners: [
        { protocol: "hysteria2", host: "192.168.8.48", port: 8445, supported: true },
        { protocol: "wireguard", host: "192.168.8.48", port: 51820, supported: true, private_network: true },
      ],
      rows: [proxy, privateDevice],
    });
    exportDeviceMock.mockResolvedValue(sampleProfile);
    exportMixedDeviceMock.mockResolvedValue(sampleProfile);
    await renderDevices();
    const qrButtons = Array.from(document.querySelectorAll<HTMLButtonElement>("button")).filter(
      (button) => button.textContent?.includes("QR & files"),
    );
    expect(qrButtons).toHaveLength(2);
    expect(qrButtons[1].disabled).toBe(true);
    await act(async () => qrButtons[0].click());
    await flush();

    const input = document.querySelector<HTMLElement>('[aria-label="Private network account"]');
    expect(input).toBeTruthy();
    await act(async () => {
      input!.focus();
      input!.dispatchEvent(new KeyboardEvent("keydown", {
        key: "ArrowDown", code: "ArrowDown", keyCode: 40, bubbles: true,
      }));
    });
    await flush();
    const option = Array.from(document.querySelectorAll<HTMLElement>("[role=option], .ant-select-item-option-content")).find(
      (item) => item.textContent?.includes("Private Mac") && item.getAttribute("aria-hidden") !== "true",
    );
    expect(option).toBeTruthy();
    await act(async () => option!.click());
    await flush();
    const generate = Array.from(document.querySelectorAll<HTMLButtonElement>("button")).find(
      (button) => button.textContent?.includes("Generate profile"),
    );
    await act(async () => generate!.click());
    await flush();
    expect(exportMixedDeviceMock).toHaveBeenCalledWith(1, proxy.id, privateDevice.id, "192.168.8.48");
    expect(document.body.textContent).toContain("Download .bpf");
  });

  it("does not auto-export when no default host or LAN IP is available", async () => {
    devicesMock.mockResolvedValue({
      ...baseAccounts,
      local_ips: [],
      listeners: [{ protocol: "tuic", host: "", port: 8446, supported: true }],
    });

    await renderDevices();

    const qrButton = Array.from(document.querySelectorAll("button")).find(
      (btn) => btn.textContent?.includes("QR & files"),
    );
    await act(async () => {
      qrButton!.click();
    });
    await flush();

    const input = document.querySelector<HTMLInputElement>(
      'input[aria-label="Server address"]',
    );
    expect(input?.value).toBe("");
    expect(exportDeviceMock).not.toHaveBeenCalled();
    expect(
      document.querySelector('[data-testid="device-export-host-options"]'),
    ).toBeNull();
    expect(document.body.textContent).toContain(
      "Enter a reachable LAN/public IP or DNS domain",
    );
  });

  it("keeps the user-chosen address when background polling updates local_ips", async () => {
    vi.useFakeTimers();
    try {
      devicesMock
        .mockResolvedValueOnce(baseAccounts)
        .mockResolvedValue({
          ...baseAccounts,
          local_ips: ["192.168.8.68", "192.168.8.48"],
          listeners: [
            {
              protocol: "tuic",
              host: "192.168.8.68",
              port: 8446,
              supported: true,
            },
          ],
        });
      exportDeviceMock.mockResolvedValue(sampleProfile);

      await renderDevices();
      const qrButton = Array.from(document.querySelectorAll("button")).find(
        (btn) => btn.textContent?.includes("QR & files"),
      );
      await act(async () => {
        qrButton!.click();
      });
      await flush();
      expect(exportDeviceMock).toHaveBeenCalledTimes(1);

      const input = document.querySelector<HTMLInputElement>(
        'input[aria-label="Server address"]',
      );
      await act(async () => {
        setInputValue(input!, "vpn.example.org");
      });
      const generateButton = Array.from(
        document.querySelectorAll("button"),
      ).find((btn) => btn.textContent?.includes("Generate profile"));
      await act(async () => {
        generateButton!.click();
      });
      await flush();
      expect(exportDeviceMock).toHaveBeenCalledTimes(2);
      expect(exportDeviceMock).toHaveBeenLastCalledWith(
        1,
        baseAccounts.rows[0],
        "vpn.example.org",
      );

      await act(async () => {
        vi.advanceTimersByTime(5500);
      });
      await flush();

      expect(input?.value).toBe("vpn.example.org");
      expect(exportDeviceMock).toHaveBeenCalledTimes(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it("clears the previous QR profile while switching to another candidate IP", async () => {
    let resolveSecond!: (value: Profile) => void;
    const pendingSecond = new Promise<Profile>((resolve) => {
      resolveSecond = resolve;
    });
    const secondProfile: Profile = {
      config: { outbounds: [{ tag: "gateway", server: "192.168.8.68" }] },
      bpf: "AwH/",
      frames: ["frame-second-1", "frame-second-2", "frame-second-3"],
    };

    devicesMock.mockResolvedValue(baseAccounts);
    exportDeviceMock
      .mockResolvedValueOnce(sampleProfile)
      .mockReturnValueOnce(pendingSecond);

    await renderDevices();
    const qrButton = Array.from(document.querySelectorAll("button")).find(
      (btn) => btn.textContent?.includes("QR & files"),
    );
    await act(async () => {
      qrButton!.click();
    });
    await flush();

    expect(document.body.textContent).toContain("1 / 2");
    expect(document.body.textContent).toContain("Download .bpf");

    const secondaryIpButton = document.querySelector<HTMLButtonElement>(
      '[data-testid="device-export-host-option-192.168.8.68"]',
    );
    await act(async () => {
      secondaryIpButton!.click();
    });
    await flush();

    expect(document.body.textContent).not.toContain("Download .bpf");
    expect(document.body.textContent).not.toContain("1 / 2");
    expect(document.body.textContent).toContain("Generating QR code...");

    await act(async () => {
      resolveSecond(secondProfile);
    });
    await flush();

    expect(document.body.textContent).toContain("1 / 3");
    expect(document.body.textContent).toContain("Download .bpf");
  });
});
