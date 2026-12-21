import { describe, expect, it } from "vitest";
import { computeUsageScrollRestore, usageRowKey } from "./UsageTable";

describe("UsageTable scroll anchor restoration", () => {
  it("builds stable row keys for named, unbound, and overflow rows", () => {
    expect(usageRowKey({ name: "iphone-15", overflow: false })).toBe(
      '["iphone-15",false]',
    );
    expect(usageRowKey({ name: null, overflow: false })).toBe("[null,false]");
    expect(usageRowKey({ name: null, overflow: true })).toBe("[null,true]");
  });

  it("restores vertical position relative to the target business row and clamps horizontal scroll", () => {
    const shifted = computeUsageScrollRestore({
      savedTop: 220,
      savedLeft: 180,
      savedRowOffset: 120,
      currentRowOffset: 300,
      currentScrollTop: 100,
      maxScrollTop: 500,
      maxScrollLeft: 140,
    });
    // 100 + 300 - 120 = 280 brings the row back to its saved 120px viewport offset
    expect(shifted).toEqual({ top: 280, left: 140 });

    const fallback = computeUsageScrollRestore({
      savedTop: 420,
      savedLeft: 180,
      savedRowOffset: 120,
      currentRowOffset: null,
      currentScrollTop: 0,
      maxScrollTop: 320,
      maxScrollLeft: 240,
    });
    expect(fallback).toEqual({ top: 320, left: 180 });
  });
});
