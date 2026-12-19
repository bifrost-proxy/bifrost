import { describe, it, expect, vi } from "vitest";
vi.mock("./client", () => ({ get: vi.fn(), post: vi.fn() }));
import { move, parseDraft, explain, publish, rollback } from "./policy";
import { post } from "./client";
describe("policy editor", () => {
  const doc = {
    nodes: [],
    sets: [],
    groups: [],
    routes: [{ set: "media" }, { set: "other" }],
    bindings: [],
  };
  it("preserves source order and never mutates a published revision", () => {
    expect(move(doc.routes, 1, -1)[0].set).toBe("other");
    expect(move(doc.routes, 0, -1)).toEqual(doc.routes);
    expect(doc.routes[0].set).toBe("media");
    expect(parseDraft(JSON.stringify(doc))).toEqual(doc);
    for (const value of [null, {}, { ...doc, groups: [{ options: [{}] }] }])
      expect(() => parseDraft(JSON.stringify(value))).toThrow();
  });
  it("sends base revision for each mutation", () => {
    publish(7, doc);
    expect(post).toHaveBeenCalledWith("/policy", {
      action: "publish",
      revision: 7,
      document: doc,
    });
    rollback(8, 3);
    expect(post).toHaveBeenCalledWith("/policy", {
      action: "rollback",
      revision: 8,
      to: 3,
    });
    explain("ss", "phone", "example.org");
    expect(post).toHaveBeenCalledWith("/policy", {
      action: "explain",
      protocol: "ss",
      user: "phone",
      host: "example.org",
    });
  });
});
