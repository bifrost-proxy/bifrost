import { describe, expect, it, vi } from "vitest";
import { diagnose, loadListeners } from "./listeners";
import { get, post } from "./client";

vi.mock("./client", () => ({ get: vi.fn(), post: vi.fn() }));

describe("QUIC listener checks", () => {
  const socket = { protocol: "tuic", address: "::", port: 8446 };
  const response = {
    ...socket,
    listening: true,
    scope: "loopback",
    layers: { client: { status: "unknown" } },
  };
  const signal = new AbortController().signal;
  it("refresh never probes and manual checks send only the protocol", async () => {
    vi.mocked(get).mockResolvedValueOnce([socket]);
    expect(await loadListeners()).toEqual([socket]);
    expect(post).not.toHaveBeenCalled();
    vi.mocked(post).mockResolvedValueOnce(response);
    expect(await diagnose(socket, signal)).toEqual(response.layers);
    expect(post).toHaveBeenCalledWith(
      "/config/vpn/quic/diagnose",
      { protocol: "tuic" },
      { signal, timeout: 13000 },
    );
  });
  it.each([
    { protocol: "hysteria2" },
    { address: "0.0.0.0" },
    { port: 8445 },
    { listening: false },
    { scope: "public" },
  ])(
    "discards a response for a different listener or scope %s",
    async (patch) => {
      vi.mocked(post).mockResolvedValueOnce({ ...response, ...patch });
      await expect(diagnose(socket, signal)).rejects.toThrow(
        "Listener changed",
      );
    },
  );
});
