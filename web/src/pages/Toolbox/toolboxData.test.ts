import { describe, expect, it } from "vitest";
import { isToolboxRoute, TOOLBOX_GROUPS } from "./toolboxData";

describe("Toolbox catalog and route matching", () => {
  it("groups all 9 tools under Proxy & Debugging and Remote & AI Automation", () => {
    expect(TOOLBOX_GROUPS.map((group) => group.id)).toEqual([
      "proxy-debug",
      "remote-ai",
    ]);
    expect(TOOLBOX_GROUPS[0].tools.map((tool) => tool.to)).toEqual([
      "/values",
      "/scripts",
      "/replay",
      "/devtools",
      "/policy",
    ]);
    expect(TOOLBOX_GROUPS[1].tools.map((tool) => tool.to)).toEqual([
      "/remote-invoke",
      "/automation",
      "/ai",
      "/ai/asr",
    ]);
    for (const group of TOOLBOX_GROUPS) {
      for (const tool of group.tools) {
        expect(["teal", "blue", "amber"]).toContain(tool.accent);
      }
    }
  });

  it("highlights Toolbox for /toolbox and every tool detail path", () => {
    for (const path of [
      "/toolbox",
      "/values",
      "/scripts",
      "/replay",
      "/devtools",
      "/devtools/page-123",
      "/policy",
      "/remote-invoke",
      "/automation",
      "/ai",
      "/ai/manager",
      "/ai/channels",
      "/ai/agents",
      "/ai/asr",
      "/ai/runs",
    ]) {
      expect(isToolboxRoute(path), path).toBe(true);
    }

    for (const path of [
      "/",
      "/activity",
      "/traffic",
      "/rules",
      "/groups",
      "/groups/team-1",
      "/observe",
      "/settings",
      "/notifications",
      "/values-other",
      "/automation-other",
    ]) {
      expect(isToolboxRoute(path), path).toBe(false);
    }
  });
});
