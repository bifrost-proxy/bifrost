import { afterEach, expect, it, vi } from "vitest";
import { get, post } from "./client";
import { openAutomationPermission } from "./remoteInvoke";

vi.mock("./client", () => ({ get: vi.fn(), post: vi.fn() }));
afterEach(() => {
  vi.useRealTimers();
  vi.resetAllMocks();
});

it("submits once, polls the same job and separates navigation from consent", async () => {
  vi.useFakeTimers();
  const pending = { pending: true, request_id: "job" };
  vi.mocked(post).mockResolvedValueOnce(pending);
  vi.mocked(get)
    .mockResolvedValueOnce(pending)
    .mockResolvedValueOnce({ success: true });
  const result = openAutomationPermission("accessibility", "helper");
  await vi.advanceTimersByTimeAsync(1100);
  expect(await result).toEqual({ success: true });
  expect(get).toHaveBeenCalledTimes(2);
  expect(get).toHaveBeenLastCalledWith(
    "/remote-invoke/automation/permissions/result",
    expect.objectContaining({ params: { request_id: "job" } }),
  );
  expect(post).toHaveBeenCalledTimes(1);
  vi.mocked(post).mockResolvedValueOnce({ success: true });
  await openAutomationPermission("screen_recording", "helper", true);
  expect(post).toHaveBeenLastCalledWith(
    "/remote-invoke/automation/permissions/open",
    expect.objectContaining({ settings_only: true, background: true }),
  );
});

it("reports a failed job without resubmitting the authorization", async () => {
  vi.useFakeTimers();
  vi.mocked(post).mockResolvedValueOnce({ pending: true, request_id: "job" });
  vi.mocked(get).mockResolvedValueOnce({
    success: false,
    error: "Helper quit",
  });
  const result = expect(
    openAutomationPermission("screen_recording", "helper"),
  ).rejects.toThrow("Helper quit");
  await vi.advanceTimersByTimeAsync(600);
  await result;
  expect(post).toHaveBeenCalledTimes(1);
});

it("stops polling a stalled job without requesting consent again", async () => {
  vi.useFakeTimers();
  const pending = { pending: true, request_id: "stalled" };
  vi.mocked(post).mockResolvedValue(pending);
  vi.mocked(get).mockResolvedValue(pending);
  const result = expect(
    openAutomationPermission("accessibility", "helper"),
  ).rejects.toThrow("timed out");
  await vi.advanceTimersByTimeAsync(61000);
  await result;
  expect(post).toHaveBeenCalledTimes(1);
  const attempts = vi.mocked(get).mock.calls.length;
  await vi.advanceTimersByTimeAsync(10000);
  expect(get).toHaveBeenCalledTimes(attempts);
});
