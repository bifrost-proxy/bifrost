import { describe, it, expect, vi } from "vitest";
import { accepts, bind } from "./bridge";
describe("plugin frame", () => {
  it("requires the opaque frame source, exact challenge and a transferred port", () => {
    const source = {} as Window;
    const event = {
      source,
      origin: "null",
      data: "challenge",
      ports: [{}],
    } as unknown as MessageEvent;
    expect(accepts(event, source, "challenge")).toBe(true);
    for (const patch of [
      { source: {} },
      { origin: "https://example.org" },
      { data: "wrong" },
      { ports: [] },
    ]) {
      expect(
        accepts({ ...event, ...patch } as MessageEvent, source, "challenge"),
      ).toBe(false);
    }
  });
  it("rejects cross-instance envelopes, non-view actions, oversize and replays; drops late results", async () => {
    const port = {
      postMessage: vi.fn(),
      close: vi.fn(),
    } as unknown as MessagePort;
    const run = vi.fn(async () => ({ output: {}, revision: 1 }));
    const dispose = bind(port, ["paint"], run);
    const send = (data: string) => port.onmessage?.({ data } as MessageEvent);
    const valid = { action: "paint", input: {}, id: 3 };
    await send("oops");
    await send("x".repeat(32769));
    await send(JSON.stringify({ ...valid, id: 1, instance: "another" }));
    await send(JSON.stringify({ ...valid, id: 2, action: "admin" }));
    expect(run).not.toHaveBeenCalled();
    const pending = send(JSON.stringify(valid));
    await send(JSON.stringify(valid));
    expect(run).toHaveBeenCalledTimes(1);
    await pending;
    expect(port.postMessage).toHaveBeenCalledWith({
      id: 3,
      receipt: { output: {}, revision: 1 },
    });
    dispose();
    expect(port.onmessage).toBeNull();
    expect(port.close).toHaveBeenCalledOnce();
    const disposeAgain = bind(port, ["paint"], run);
    const late = send(JSON.stringify({ ...valid, id: 4 }));
    disposeAgain();
    await late;
    expect(port.postMessage).not.toHaveBeenCalledWith(
      expect.objectContaining({ id: 4 }),
    );
  });
});
