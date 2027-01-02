import { describe, expect, it } from "vitest";
import { isToolboxRoute, TOOLBOX_GROUPS } from "./toolboxData";

describe("Toolbox catalog and route matching", () => {
  it("groups all 11 tools under Proxy & Debugging and Remote & AI Automation", () => {
    expect(TOOLBOX_GROUPS.map((group) => group.id)).toEqual([
      "proxy-debug",
      "remote-ai",
    ]);
    expect(TOOLBOX_GROUPS[0].tools.map((tool) => tool.to)).toEqual([
      "/values",
      "/scripts",
      "/replay",
      "/devtools",
      "/vpn-client",
      "/policy",
    ]);
    expect(TOOLBOX_GROUPS[1].tools.map((tool) => tool.to)).toEqual([
      "/remote-invoke",
      "/automation",
      "/ai",
      "/view-preview",
      "/plugins",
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
      "/vpn-client",
      "/policy",
      "/remote-invoke",
      "/automation",
      "/ai",
      "/view-preview",
      "/ai/manager",
      "/ai/channels",
      "/ai/agents",
      "/ai/runs",
      "/plugins/demo/desk",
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
      "/vpn-client-other",
      "/values-other",
      "/automation-other",
    ]) {
      expect(isToolboxRoute(path), path).toBe(false);
    }
  });
});
