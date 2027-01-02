// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { ConfigProvider } from "antd";
import { afterEach, beforeEach, describe, it, expect, vi } from "vitest";
import { get, post } from "../../../../api/client";
import {
  readSecurity,
  type SecuritySnapshot,
} from "../../../../api/managerSecurity";
import type { ManagerWorkspaceInfo } from "../../../../api/imGateway";
import ManagerSecurity from "./ManagerSecurity";

vi.mock("../../../../api/client", () => ({
  get: vi.fn(),
  post: vi.fn(),
  getApiErrorPayload: (error: unknown) => error,
}));

const endpoint = "/im-gateway/manager/security";
const now = Date.UTC(2032, 0, 1);
const standard: SecuritySnapshot = {
  providerId: "example",
  version: "v1",
  channel: "feishu",
  verified: false,
  effective: false,
  pairing: null,
  serverTime: now,
  mode: "application",
  owner: "o***42",
  expiresAt: null,
  project: null,
  sandbox: { engine: "host", detail: "Host actions only", available: false },
  pending: [],
  audit: [
    {
      at: now,
      subject: "masked",
      resource: "wt_one",
      action: "stop_task",
      outcome: "denied",
    },
  ],
};
const admin: SecuritySnapshot = {
  ...standard,
  version: "v2",
  mode: "management",
  expiresAt: now + 900000,
  pending: [
    {
      id: "opaque-id",
      subject: "o***42",
      action: "stop_task",
      resource: "wt_demo",
      parameters: "taskId=wt_demo",
      expiresAt: now + 60000,
      risk: "May discard changes",
    },
  ],
};
const providers = [
  { providerId: "example", displayName: "Demo" },
  { providerId: "other", displayName: "Other" },
] as ManagerWorkspaceInfo[];
const query = (selector: string) =>
  document.querySelector<HTMLElement>(selector)!;
const button = (title: string, scope = "") =>
  Array.from(
    document.querySelectorAll<HTMLButtonElement>(scope + " button"),
  ).find((b) => b.textContent === title)!;
const tab = (name: string) =>
  Array.from(document.querySelectorAll<HTMLElement>('[role="tab"]')).find(
    (el) => el.textContent?.startsWith(name),
  )!;
const click = async (el: HTMLElement) => {
  await act(async () => el.click());
};
const modalOk = () => query(".ant-modal .ant-btn-primary");
let root: Root;
async function open() {
  await act(async () =>
    root.render(
      <ConfigProvider theme={{ token: { motion: false } }}>
        <ManagerSecurity workspaces={providers} />
      </ConfigProvider>,
    ),
  );
  expect(get).not.toHaveBeenCalled();
  await click(query('[data-testid="manager-security"]'));
}
beforeEach(() => {
  vi.resetAllMocks();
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
  root = createRoot(document.body.appendChild(document.createElement("div")));
  vi.mocked(get).mockResolvedValue(standard);
  vi.mocked(post).mockResolvedValue(standard);
});
afterEach(async () => {
  await act(async () => root.unmount());
  document.body.replaceChildren();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("Manager permissions", () => {
  it("confirms one specific provider and pairing version, never an identity supplied by the browser", async () => {
    vi.mocked(get).mockResolvedValue({
      ...admin,
      pairing: { id: "p1", expiresAt: now + 120000 },
    });
    await open();
    expect(document.body.textContent).toContain("feishu · example");
    await click(query('[data-testid="bind-owner"]'));
    expect(document.body.textContent).toContain("L0");
    await click(modalOk());
    expect(vi.mocked(post).mock.calls[0][1]).toEqual({
      providerId: "example",
      version: "v2",
      op: "bind",
      id: "p1",
    });
  });
  it("reads only on open, blocks unsupported development and confirms a scoped timed grant", async () => {
    await open();
    expect(get).toHaveBeenCalledWith(
      endpoint,
      expect.objectContaining({ params: { providerId: "example" } }),
    );
    expect(document.body.textContent).toContain("Host actions only");
    expect(query('input[value="development"]').hasAttribute("disabled")).toBe(
      true,
    );
    await click(query('input[value="management"]'));
    await click(button("Review changes"));
    expect(post).not.toHaveBeenCalled();
    expect(query(".ant-modal").textContent).toContain("15 min");
    await click(modalOk());
    expect(post).toHaveBeenCalledExactlyOnceWith(
      endpoint,
      {
        providerId: "example",
        version: "v1",
        op: "configure",
        mode: "management",
        ttlSeconds: 900,
      },
      expect.anything(),
    );
    expect(get).toHaveBeenCalledTimes(2);
  });
  it("accepts only a project name and never a filesystem path", async () => {
    vi.mocked(get).mockResolvedValue({
      ...standard,
      sandbox: { available: true, engine: "codex", detail: "Restricted" },
    });
    await open();
    await click(query('input[value="development"]'));
    const input = query('input[placeholder="reading"]');
    const set = async (value: string) =>
      act(async () => {
        Object.getOwnPropertyDescriptor(
          HTMLInputElement.prototype,
          "value",
        )!.set!.call(input, value);
        input.dispatchEvent(new Event("input", { bubbles: true }));
      });
    for (const name of ["../test", "/tmp", "A", "not valid"]) {
      await set(name);
      expect(button("Review changes").disabled).toBe(true);
    }
    await set("reading-3");
    await click(button("Review changes"));
    await click(modalOk());
    expect(post).toHaveBeenCalledWith(
      endpoint,
      {
        providerId: "example",
        version: "v1",
        op: "configure",
        mode: "development",
        project: "reading-3",
        ttlSeconds: 900,
      },
      expect.anything(),
    );
  });
  it("does not enable elevation without an owner and shows only audit projections", async () => {
    vi.mocked(get).mockResolvedValue({
      ...standard,
      owner: null,
      audit: [{ ...standard.audit[0], secret: "hidden-value" }],
    });
    await open();
    expect(query('input[value="management"]').hasAttribute("disabled")).toBe(
      true,
    );
    await click(tab("Audit log"));
    expect(document.body.textContent).toContain("masked");
    expect(document.body.textContent).toContain("Denied");
    expect(document.body.textContent).not.toContain("hidden-value");
  });
  it.each([
    ["Approve and execute", "approve"],
    ["Reject request", "reject"],
  ])("binds %s to the displayed request and version", async (title, op) => {
    vi.mocked(get).mockResolvedValueOnce(admin);
    await open();
    await click(tab("Pending"));
    await click(button(title));
    for (const field of [
      "example",
      "o***42",
      "taskId=wt_demo",
      "May discard changes",
    ])
      expect(query(".ant-modal").textContent).toContain(field);
    expect(document.body.textContent).not.toContain("opaque-id");
    expect(post).not.toHaveBeenCalled();
    await act(async () => {
      const ok = modalOk();
      ok.click();
      ok.click();
    });
    expect(post).toHaveBeenCalledExactlyOnceWith(
      endpoint,
      { op, id: "opaque-id", providerId: "example", version: "v2" },
      expect.anything(),
    );
    expect(document.body.textContent).not.toContain("taskId=wt_demo");
  });
  it("prevents approval when parameters differ and permits revocation", async () => {
    vi.mocked(get).mockResolvedValueOnce({
      ...admin,
      pending: [{ ...admin.pending[0], parameters: "taskId=wt_other" }],
    });
    await open();
    await click(tab("Pending"));
    expect(button("Approve and execute").disabled).toBe(true);
    await click(button("Revoke access"));
    await click(modalOk());
    expect(post).toHaveBeenCalledExactlyOnceWith(
      endpoint,
      { op: "revoke", providerId: "example", version: "v2" },
      expect.anything(),
    );
  });
  it("expires an open confirmation on the server timeline", async () => {
    vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval"] });
    vi.mocked(get).mockResolvedValueOnce({ ...admin, expiresAt: now + 800 });
    await open();
    await click(tab("Pending"));
    await click(button("Approve and execute"));
    await act(async () => vi.advanceTimersByTimeAsync(1000));
    expect(modalOk().hasAttribute("disabled")).toBe(true);
    expect(document.body.textContent).toContain("Expired");
    expect(post).not.toHaveBeenCalled();
  });
  it.each([
    [403, "Access denied"],
    [409, "Permissions or approvals changed"],
    [503, "Current status is unavailable"],
  ])(
    "hides the old snapshot on HTTP %s without retrying or exposing errors",
    async (status, expected) => {
      vi.mocked(get).mockResolvedValueOnce(admin);
      vi.mocked(post).mockRejectedValueOnce({ status, message: "secret-body" });
      await open();
      await click(button("Revoke access"));
      await click(modalOk());
      expect(document.body.textContent).toContain(expected);
      expect(document.body.textContent).not.toMatch(/o\*\*\*42|secret-body/);
      expect(post).toHaveBeenCalledTimes(1);
      expect(get).toHaveBeenCalledTimes(1);
      await click(button("Refresh permissions"));
      expect(get).toHaveBeenCalledTimes(2);
    },
  );
  it("replaces a temporary grant with application mode without stale project or duration fields", async () => {
    vi.mocked(get).mockResolvedValueOnce({
      ...admin,
      mode: "development",
      project: "reading",
      sandbox: { available: true, engine: "codex", detail: "Restricted" },
      pending: [],
    });
    await open();
    await click(query('input[value="application"]'));
    await click(button("Review changes"));
    await click(modalOk());
    expect(post).toHaveBeenCalledExactlyOnceWith(
      endpoint,
      {
        providerId: "example",
        version: "v2",
        op: "configure",
        mode: "application",
      },
      expect.anything(),
    );
  });
  it("closes the confirmation if the grant changes on refresh", async () => {
    vi.mocked(get).mockResolvedValueOnce(admin);
    await open();
    await click(tab("Pending"));
    await click(button("Approve and execute"));
    await act(async () => {
      document.dispatchEvent(new Event("visibilitychange"));
    });
    expect(modalOk()).toBeNull();
    expect(document.body.textContent).not.toContain("wt_demo");
    expect(post).not.toHaveBeenCalled();
  });
  it("does not lose a confirmed request to a pending background read", async () => {
    vi.mocked(get)
      .mockResolvedValueOnce(admin)
      .mockReturnValueOnce(new Promise(() => {}));
    await open();
    await click(button("Revoke access"));
    await act(async () => {
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await click(modalOk());
    expect(vi.mocked(get).mock.calls[1][1]?.signal?.aborted).toBe(true);
    expect(post).toHaveBeenCalledTimes(1);
    expect(get).toHaveBeenCalledTimes(3);
  });
  it("drops a late response after switching providers", async () => {
    let resolveFirst!: (s: SecuritySnapshot) => void;
    vi.mocked(get)
      .mockReturnValueOnce(
        new Promise<SecuritySnapshot>((resolve) => {
          resolveFirst = resolve;
        }),
      )
      .mockResolvedValueOnce({
        ...standard,
        providerId: "other",
        owner: "second-owner",
      });
    await open();
    await act(async () => {
      query(".ant-select").dispatchEvent(
        new MouseEvent("mousedown", { bubbles: true }),
      );
    });
    const option = Array.from(
      document.querySelectorAll<HTMLElement>(".ant-select-item-option"),
    ).find((el) => el.textContent?.includes("Other"));
    await click(option!);
    await act(async () => resolveFirst(admin));
    expect(document.body.textContent).toContain("second-owner");
    expect(document.body.textContent).not.toContain("o***42");
    expect(vi.mocked(get).mock.calls[0][1]?.signal?.aborted).toBe(true);
  });
  it("rejects wrong-provider, legacy and ambiguous snapshots", async () => {
    for (const invalid of [
      { ...admin, providerId: "other" },
      { ...admin, version: null },
      { ...admin, pending: [...admin.pending, ...admin.pending] },
      { ...admin, sandbox: { available: "false" } },
    ]) {
      vi.mocked(get).mockResolvedValueOnce(invalid);
      await expect(
        readSecurity("example", new AbortController().signal),
      ).rejects.toThrow();
    }
    const transform = vi.mocked(get).mock.calls[0][1]?.transformResponse;
    if (typeof transform !== "function") throw Error("missing redaction");
    expect(
      Reflect.apply(
        transform as (body: string, headers: object, status: number) => string,
        {},
        ['{"error":"sensitive"}', {}, 403],
      ),
    ).not.toContain("sensitive");
  });
});
