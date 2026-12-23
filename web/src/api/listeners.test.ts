import { describe, expect, it, vi } from "vitest";
import {
  diagnose,
  loadListeners,
  loadQuicConnectionDetail,
  loadQuicConnections,
  releaseQuicConnectionSampling,
} from "./listeners";
import { del, get, post } from "./client";

vi.mock("./client", () => ({ del: vi.fn(), get: vi.fn(), post: vi.fn(), put: vi.fn() }));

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
  it("loads paginated QUIC connection telemetry, detail, and releases sampling", async () => {
    const page = {
      page: 1,
      page_size: 20,
      total: 1,
      active_count: 1,
      sampling_interval_secs: 2,
      retention_secs: 300,
      items: [],
    };
    vi.mocked(get).mockResolvedValueOnce(page);
    expect(
      await loadQuicConnections({
        role: "inbound",
        protocol: "tuic",
        include_closed: false,
        page: 1,
        page_size: 20,
      }),
    ).toEqual(page);
    expect(get).toHaveBeenLastCalledWith(
      "/config/vpn/quic/connections?role=inbound&protocol=tuic&include_closed=false&page=1&page_size=20",
      { signal: undefined },
    );

    const detail = { summary: { id: "qc-000001" }, samples: [] };
    vi.mocked(get).mockResolvedValueOnce(detail);
    expect(await loadQuicConnectionDetail("qc-000001", signal)).toEqual(detail);
    expect(get).toHaveBeenLastCalledWith("/config/vpn/quic/connections/qc-000001", {
      signal,
    });

    vi.mocked(del).mockResolvedValueOnce({ id: "qc-000001", released: true });
    expect(await releaseQuicConnectionSampling("qc-000001")).toEqual({
      id: "qc-000001",
      released: true,
    });
    expect(del).toHaveBeenCalledWith(
      "/config/vpn/quic/connections/qc-000001/sampling",
    );
  });
});
