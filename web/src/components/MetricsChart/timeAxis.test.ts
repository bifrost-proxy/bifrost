import { expect, it, vi } from "vitest";
import { createTimeAxis } from "./timeAxis";

it("formats each retained snapshot once across both charts and rolling updates", () => {
  const format = vi.fn((timestamp: number) => String(timestamp));
  const axis = createTimeAxis(format);
  const history = Array.from({ length: 3600 }, (_, timestamp) => ({
    timestamp,
  }));

  expect(axis([])).toEqual([]);
  const cpu = axis(history);
  expect(axis(history)).toEqual(cpu);
  expect(format).toHaveBeenCalledTimes(3600);

  const next = [...history.slice(1), { timestamp: 3600 }];
  expect(axis(next)).toEqual([...cpu.slice(1), "3600"]);
  expect(axis(next).at(-1)).toBe("3600");
  expect(format).toHaveBeenCalledTimes(3601);
});

it("keeps local time, input order and duplicate labels when history is replaced", () => {
  const axis = createTimeAxis();
  const timestamps = [86400000, 0, 0, 43201000];
  const history = timestamps.map((timestamp) => ({ timestamp }));
  expect(axis(history)).toEqual(
    timestamps.map((t) => new Date(t).toLocaleTimeString()),
  );
  expect(axis([{ timestamp: 1000 }])).toEqual([
    new Date(1000).toLocaleTimeString(),
  ]);
});
