import { afterEach, expect, it, vi } from "vitest";
import { sharePendingStreams } from "./pendingStreams";

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});
it("only opens streams on lock acquisition and releases them when leaving", async () => {
  let acquire!: () => Promise<void>;
  vi.stubGlobal("navigator", {
    locks: {
      request: vi.fn((_key, _opts, fn) => {
        acquire = fn;
        return Promise.resolve();
      }),
    },
  });
  const close = vi.fn(),
    postMessage = vi.fn();
  vi.stubGlobal(
    "BroadcastChannel",
    class {
      close = close;
      postMessage = postMessage;
    },
  );
  const stop = vi.fn(),
    start = vi.fn((notify: () => void) => {
      notify();
      return stop;
    });
  const dispose = sharePendingStreams(start, vi.fn());
  expect(start).not.toHaveBeenCalled();
  const held = acquire();
  expect(start).toHaveBeenCalledTimes(1);
  expect(postMessage).toHaveBeenCalledWith("refresh");
  dispose();
  expect(stop).toHaveBeenCalledTimes(1);
  start.mock.calls[0][0]();
  expect(postMessage).toHaveBeenCalledTimes(1);
  await held;
  expect(close).toHaveBeenCalledTimes(1);
});
it("bounds polling and cancels it without Web Locks", async () => {
  vi.useFakeTimers();
  vi.stubGlobal("navigator", {});
  const refresh = vi.fn();
  const release = sharePendingStreams(vi.fn(), refresh);
  await vi.advanceTimersByTimeAsync(10000);
  release();
  await vi.advanceTimersByTimeAsync(12000);
  expect(refresh).toHaveBeenCalledTimes(1);
});
