import { describe, it, expect } from "vitest";
import { packageFiles, spaceRequest } from "./identity";
const file = (path: string, body = "ok") =>
  ({
    webkitRelativePath: "studio/" + path,
    name: path.split("/").pop(),
    size: body.length,
    text: async () => body,
  }) as File;
describe("plugin identity", () => {
  it("preserves skill paths, excluding unrelated scripts and nested manifests", async () => {
    const base = [file("manifest.json", '{"id":"test"}'), file("main.js")];
    expect(await packageFiles(base)).not.toHaveProperty("skills");
    const found = await packageFiles([
      ...base,
      file("sub/manifest.json", "bad"),
      file("check.sh"),
      file("skills/SKILL.md"),
      file("skills/sub/SKILL.md", "doc"),
    ]);
    expect(found).toEqual({
      manifest: { id: "test" },
      script: "ok",
      skills: { "skills/SKILL.md": "ok", "skills/sub/SKILL.md": "doc" },
    });
    for (const item of [
      file("main.js"),
      file("skills/bad.js"),
      file("skills/../SKILL.md"),
      file("skills/SKILL.md", "x".repeat(32769)),
    ]) {
      await expect(packageFiles([...base, item])).rejects.toThrow();
    }
    await expect(
      packageFiles([file("sub/main.js"), file("manifest.json")]),
    ).rejects.toThrow();
  });
  it("requires a policy and distinguishes inheritance, explicit denial and replacement", () => {
    const policy = (permissions?: string) =>
      spaceRequest("override", "demo", {
        instance: "a",
        subject: "me",
        permissions,
      });
    expect(() => policy()).toThrow();
    expect(policy(":inherit").permissions).toBeNull();
    expect(policy(":deny").permissions).toEqual([]);
    expect(policy("browse,paint")).toEqual({
      op: "space",
      command: "override",
      space: "demo",
      instance: "a",
      subject: "me",
      permissions: ["browse", "paint"],
    });
  });
});
