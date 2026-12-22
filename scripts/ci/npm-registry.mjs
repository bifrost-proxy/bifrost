import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join } from "node:path";

// A previous attempt can have uploaded a subset of the platform packages.
// Only an identical tarball is safe to treat as already published.
export async function alreadyPublished(dir, request = fetch) {
  const { name, version } = JSON.parse(readFileSync(join(dir, "package.json"), "utf8"));
  const url = "https://registry.npmjs.org/" + name.replace("/", "%2f") + "/" + version;
  const response = await request(url, { signal: AbortSignal.timeout(20000) });
  if (response.status === 404) return false;
  if (!response.ok) throw new Error("npm registry lookup failed: HTTP " + response.status);

  const remote = await response.json();
  const [local] = JSON.parse(
    execFileSync("npm", ["pack", "--ignore-scripts", "--dry-run", "--json"], {
      cwd: dir,
      encoding: "utf8",
    }),
  );
  if (
    remote.name !== name ||
    remote.version !== version ||
    !local.integrity ||
    remote.dist?.integrity !== local.integrity
  ) {
    throw new Error("Published npm package differs from local build: " + name + "@" + version);
  }
  console.log("Verified existing npm package " + name + "@" + version);
  return true;
}
