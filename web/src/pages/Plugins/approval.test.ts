import { describe, expect, it, vi } from "vitest";
import { requestApproval } from "./approval";
import type { Api, Instance } from "./model";

describe("protected actions", () => {
  const item = { id: "home", revision: 7, generation: "new" } as Instance;
  const input = { units: 2, command: "approve", instance: "other" };
  it("binds confirmation to the host preview and returns only pending metadata", async () => {
    const api = vi
      .fn()
      .mockResolvedValueOnce({ status: "preview", digest: "hash" })
      .mockResolvedValueOnce({
        id: "one",
        status: "pending",
        revision: 7,
        output: { private: true },
      });
    const confirm = vi.fn().mockResolvedValue(true);
    const receipt = await requestApproval(
      api as Api,
      item,
      "debit",
      input,
      "key",
      confirm,
    );
    const base = {
      op: "approval",
      instance: "home",
      revision: 7,
      generation: "new",
      action: "debit",
      input,
      key: "key",
    };
    expect(api.mock.calls).toEqual([
      [{ ...base, command: "preview" }],
      [{ ...base, command: "request", digest: "hash" }],
    ]);
    expect(receipt).toEqual({
      revision: 7,
      output: { approval: "one", status: "pending" },
    });
  });
  it("never submits after cancellation or an invalid quote", async () => {
    const api = vi
      .fn()
      .mockResolvedValueOnce({ status: "preview", digest: "hash" })
      .mockResolvedValueOnce({ status: "pending" });
    const confirm = vi.fn().mockResolvedValue(false);
    const invoke = () =>
      requestApproval(api as Api, item, "debit", input, "key", confirm);
    expect(await invoke()).toBeUndefined();
    await expect(invoke()).rejects.toThrow();
    expect(confirm).toHaveBeenCalledOnce();
    expect(api).toHaveBeenCalledTimes(2);
  });
});
