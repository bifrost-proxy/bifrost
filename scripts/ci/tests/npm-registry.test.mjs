import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { alreadyPublished } from "../npm-registry.mjs";
import { parsePublishConcurrency, runWithConcurrency } from "../../npm-publish.mjs";

test("resume skips identical npm tarballs only", async (t) => {
  const dir = mkdtempSync(join(tmpdir(), "bifrost-npm-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const pkg = { name: "@bifrost-proxy/fixture", version: "1.0.0-beta.1" };
  writeFileSync(join(dir, "package.json"), JSON.stringify(pkg));
  assert.equal(await alreadyPublished(dir, async (url) => {
    assert.equal(url, "https://registry.npmjs.org/@bifrost-proxy%2ffixture/1.0.0-beta.1");
    return new Response(null, { status: 404 });
  }), false);
  await assert.rejects(alreadyPublished(dir, async () => new Response(null, { status: 503 })), /503/);
  const [dist] = JSON.parse(execFileSync("npm", ["pack", "--json", "--dry-run"], { cwd: dir }));
  const request = async () => Response.json({ ...pkg, dist });
  assert.equal(await alreadyPublished(dir, request), true);
  writeFileSync(join(dir, "README.md"), "changed");
  await assert.rejects(alreadyPublished(dir, request), /differs/);
});

test("npm publish concurrency clamps input and bounds in-flight workers", async () => {
  assert.equal(parsePublishConcurrency(undefined, 9), 3);
  assert.equal(parsePublishConcurrency("0", 9), 3);
  assert.equal(parsePublishConcurrency("bad", 9), 3);
  assert.equal(parsePublishConcurrency("2", 9), 2);
  assert.equal(parsePublishConcurrency("99", 9), 9);

  let active = 0;
  let peak = 0;
  const items = [1, 2, 3, 4, 5, 6, 7];
  const results = await runWithConcurrency(items, 3, async (item) => {
    active += 1;
    peak = Math.max(peak, active);
    await new Promise((resolve) => setTimeout(resolve, 10));
    active -= 1;
    return item * 10;
  });
  assert.equal(peak, 3);
  assert.deepEqual(results, [10, 20, 30, 40, 50, 60, 70]);
});
