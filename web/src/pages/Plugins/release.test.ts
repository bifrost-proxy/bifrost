import { describe, it, expect } from "vitest";
import { preview, reviewed, type Candidate } from "./release";

describe("offline plugin review", () => {
  const pkg = {
    manifest: { id: "studio", version: "1.0.0", permissions: ["read"] },
    op: "uninstall",
  };
  const artifact = {
    payload: JSON.stringify(pkg),
    signature: "s",
    publisher: "key",
  };
  const release: Candidate = { op: "release", artifact };
  it("requires a separately supplied matching publisher", () => {
    expect(preview(release).id).toBe("studio");
    for (const key of ["", "another"])
      expect(() => reviewed(release, key, "", false)).toThrow();
    expect(reviewed(release, "key", "", false)).toEqual({
      op: "release",
      artifact,
      publisher: "key",
      confirm_permissions: false,
    });
  });
  it("preserves local package contents without promoting embedded fields", () => {
    const local: Candidate = { op: "install", package: pkg };
    expect(reviewed(local, "", " digest ", true)).toEqual({
      op: "install",
      package: pkg,
      replace_digest: "digest",
      confirm_permissions: true,
    });
    expect(() => preview({ op: "install", package: {} })).toThrow();
  });
});
