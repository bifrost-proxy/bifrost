import { describe, expect, it } from "vitest";
import { createDemo } from "./demo";

describe("local A12 review", () => {
  it("rejects other roles and references without consuming a decision", () => {
    const demo = createDemo(0);
    expect(demo.decide("child", "A12.approve", 1)).toBe("forbidden");
    expect(demo.decide("parent", "A11.approve", 2)).toBe("forbidden");
    expect(demo.decide("parent", "A12.approve", 3)).toBe("approved");
    expect(demo.decide("parent", "A12.reject", 3)).toBe("duplicate");
    expect(demo.decide("parent", "A12.approve", 3)).toBe("duplicate");
  });
  it("expires at five minutes and restarts only with a fresh demo", () => {
    expect(createDemo(500).decide("parent", "A12.reject", 300499)).toBe(
      "rejected",
    );
    expect(createDemo(500).decide("parent", "A12.approve", 300500)).toBe(
      "expired",
    );
  });
});
