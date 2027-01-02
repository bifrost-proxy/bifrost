import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { convert } from "./adapter.mjs";

const read = (name) => readFileSync(new URL(name, import.meta.url), "utf8");
for (const name of ["month", "review"])
  test(name + " matches native v1", () => {
    assert.deepEqual(
      convert(read(name + ".openui")),
      JSON.parse(
        read("../../web/src/pages/ViewPreview/fixtures/" + name + ".json"),
      ),
    );
  });
test("retains component order", () => {
  const { view } = convert(
    'root = Report("A","B",[Table(["C"],[]),Chart("D",["X","Y"],[-1,2])])',
  );
  assert.deepEqual(
    view.components.map((x) => x.type),
    ["Table", "Chart"],
  );
});
test("rejects partial, repaired, dynamic, excess and unsupported input", () => {
  for (const s of [
    'Review("A12"',
    'Review("X")',
    'Review("A12",20)',
    'Unknown("A12")',
    "Review(code)",
    'Review("A12")\nx = Review("A12")',
    'Review("A12") // ignore',
    'Report("x","y",[Query("a")])',
    'Mutation("a")',
    '@Run("x")',
    'Report("x","https://example.org",[])',
    'Report("x","<script>",[])',
    'Report("x","y",[Chart("D",["X"],[1,2])])',
    'Report("x","y",[Metrics([["cost", "1234567890123"]])])',
    'Report("x","y",[Table(["a"],[]),Table(["b"],[])])',
    'Report("x","y",[Table(["a"],[["b","c"]])])',
    "[".repeat(30),
    " ".repeat(17000),
  ])
    assert.throws(() => convert("root = " + s), undefined, s.slice(0, 40));
});
