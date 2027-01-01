import assert from "node:assert/strict";
import { approval, approvalFixture } from "./samples.mjs";
import { build } from "esbuild";
import { readFileSync, writeFileSync } from "node:fs";
import { out } from "./registry.mjs";
import { r, samples } from "./check.mjs";
import { exportTrees } from "./export.mjs";
const artifacts = await exportTrees(process.argv[2]);
assert.deepEqual(approval(artifacts["chat/review"].web), approvalFixture);
const schemas = Object.fromEntries(
  ["general", "chat"].map((k) => [
    k,
    JSON.parse(readFileSync(out + k + ".schema.json")).$defs,
  ]),
);
const result = await build({
  entryPoints: { index: "index.jsx" },
  outdir: out,
  entryNames: "assets/[name]-[hash]",
  bundle: true,
  metafile: true,
  minify: true,
  define: { "process.env.NODE_ENV": '"production"' },
  loader: {
    ".woff2": "dataurl",
    ".woff": "dataurl",
    ".ttf": "dataurl",
    ".svg": "dataurl",
    ".png": "dataurl",
  },
  plugins: [
    {
      name: "fixed-cases",
      setup(b) {
        b.onResolve({ filter: /^gallery-data$/ }, () => ({
          path: "data",
          namespace: "gallery",
        }));
        b.onLoad({ filter: /.*/, namespace: "gallery" }, () => ({
          contents: JSON.stringify({ r, samples, schemas, artifacts }),
          loader: "json",
        }));
      },
    },
  ],
});
const asset = (ext) =>
  Object.keys(result.metafile.outputs)
    .find((f) => f.endsWith(ext))
    .slice(out.length);
const html =
  '<!doctype html><html lang="zh-CN"><meta charset="UTF-8"><meta name="viewport" content="width=device-width, initial-scale=1"><meta http-equiv="Content-Security-Policy" content="default-src \'none\'; script-src \'self\'; style-src \'self\' \'unsafe-inline\'; font-src data:; img-src data: blob:; base-uri \'none\'; form-action \'none\'"><title>OpenUI · 三端对照</title><link rel="stylesheet" href="./' +
  asset(".css") +
  '"><div id="gallery"></div><script defer src="./' +
  asset(".js") +
  '"></script></html>';
writeFileSync(out + "index.html", html);
console.log(out, asset(".js"), asset(".css"));
