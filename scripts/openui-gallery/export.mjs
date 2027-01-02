import { importCase, hostExamples, toOfficial } from "./tree.mjs";
import { r, samples } from "./check.mjs";
import { snapshots, scenes } from "./scenes.mjs";
import { out, save } from "./registry.mjs";
import { mkdirSync, writeFileSync } from "node:fs";
import assert from "node:assert/strict";

export async function exportTrees(port) {
  const cache = new Map(),
    manifest = {},
    artifacts = {};
  for (const [mode, list] of Object.entries(samples)) {
    const dir = out + "trees/" + mode + "/";
    mkdirSync(dir, { recursive: true });
    for (const sample of list) {
      const id = sample.id;
      const key = mode + "/" + id;
      if (id === "Slice") {
        manifest[key] = { status: "no visual element" };
        continue;
      }
      const input = Object.hasOwn(hostExamples, id)
        ? hostExamples[id]
        : Object.hasOwn(scenes, id)
          ? scenes[id]
          : importCase(mode, sample);
      const signature = JSON.stringify(input);
      if (!cache.has(signature)) {
        try {
          const output = (await snapshots(port, { [id]: input }))[id];
          if (output.web.tree) {
            output.input = {
              version: 1,
              view: { type: "Tree", ...output.web.tree },
            };
            assert.ok(
              output.images.length || (!output.display && output.reply),
              id,
            );
          }
          cache.set(signature, key);
          artifacts[key] = output;
        } catch (e) {
          throw Error(key + ": " + e.message);
        }
      }
      sample.scene = cache.get(signature);
      const data = artifacts[sample.scene];
      if (
        Object.hasOwn(hostExamples, id) ||
        (data.web.tree?.children.length === 1 &&
          ["Plot", "Table"].includes(data.web.tree.children[0].type))
      ) {
        sample.response = toOfficial(mode, data.web.tree);
      }
      const base = dir + id;
      writeFileSync(base + ".json", JSON.stringify(data.input, null, 2));
      if (data.feishu)
        writeFileSync(
          base + ".card.json",
          JSON.stringify(data.feishu, null, 2),
        );
      writeFileSync(base + ".txt", data.text);
      data.images.forEach((b64, i) =>
        writeFileSync(
          base + (i ? "-" + (i + 1) : "") + ".png",
          Buffer.from(b64, "base64"),
        ),
      );
      manifest[key] = {
        input: "trees/" + key + ".json",
        web: "?library=" + mode + "&sample=" + id,
        feishu: !!data.feishu,
        pages: data.images.length,
        reply: data.reply ?? null,
        status: data.images.length
          ? "Rust PNG"
          : data.display === false && data.reply
            ? "natural language"
            : "text only",
      };
    }
  }
  for (const row of r.items)
    for (const mode of Object.keys(samples)) {
      if (!row[mode]) continue;
      const key = mode + "/" + row[mode].preferred;
      const m = manifest[key];
      row[mode].projection = {
        source: key,
        weixin: m.status,
        feishu: m.feishu ? "Card JSON 2.0" : "none",
        input: m.input,
      };
    }
  save("registry.json", r);
  for (const [mode, list] of Object.entries(samples))
    save(mode + ".samples.json", list);
  save("tree-coverage.json", manifest);
  console.log(
    Object.keys(manifest).length,
    "samples",
    cache.size,
    "distinct inputs",
  );
  return artifacts;
}
