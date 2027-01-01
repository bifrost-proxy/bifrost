// Use only on the disposable loopback gallery tab identified by the caller.
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { setTimeout as sleep } from "node:timers/promises";
import assert from "node:assert/strict";
import { out, save } from "./registry.mjs";
const [bin, tab] = process.argv.slice(2);
function browser(cmd, ...args) {
  return JSON.parse(
    execFileSync(bin, ["browser", cmd, "--tab-id", tab, ...args], {
      encoding: "utf8",
    }),
  );
}
const js = (expr) => browser("eval", expr).result;
const read = (name) => JSON.parse(readFileSync(out + name + ".json"));
const r = read("registry");
const coverage = read("tree-coverage");
const at = new URL(js("location.href"));
assert.equal(at.hostname, "127.0.0.1");
assert.equal(at.protocol, "http:");
assert.equal(js("document.title"), "OpenUI · 三端对照");
const checkJS = (file) => js(readFileSync(file, "utf8"));
function interactions(results, mode) {
  for (const key of [
    "Accordion",
    "Carousel",
    "EditableTable",
    "ImageGallery",
    mode === "chat" ? "SectionBlock" : "Modal",
  ])
    assert.equal(results[key], true, key);
  assert.ok(results.Tabs.includes("周末 20 分"));
  assert.deepEqual(results.Form, {
    required: true,
    min: true,
    sentToLocalHandler: true,
  });
  const demo = (k) => JSON.parse(results[k]).state.demo;
  assert.equal(demo("Select").period.value, "b");
  assert.equal(demo("Slider").goal.value[0], 50);
  assert.equal(demo("CheckBoxGroup").tasks.value.b, true);
  assert.equal(demo("RadioGroup").day.value, "sun");
  assert.equal(demo("TextArea").notes.value, "本地记录");
  assert.ok(demo("DatePicker").date.value);
  assert.ok(demo("range").period.value.to);
  assert.deepEqual(demo("Chips").tags.value, ["b"]);
  assert.equal(demo("OptionCards").choice.value, "b");
  assert.equal(
    JSON.parse(results.SwitchGroup).state.alerts.value.monthly,
    true,
  );
  for (const id of [
    "IconButton",
    "Buttons",
    ...(mode === "chat" ? ["FollowUpBlock"] : []),
  ])
    assert.equal(JSON.parse(results[id]).action.type, "continue_conversation");
}
try {
  for (const [mode, width, color] of [
    ["chat", 360, "light"],
    ["general", 390, "dark"],
  ]) {
    browser(
      "set-viewport",
      "--width",
      String(width),
      "--height",
      "900",
      "--device-scale-factor",
      "1",
      "--color-scheme",
      color,
    );
    const url = new URL(at);
    url.search = new URLSearchParams({ library: mode, keep: "test" });
    js("location.assign(" + JSON.stringify(url.href) + ")");
    for (let i = 0; i < 60; i++) {
      await sleep(200);
      if (
        js(
          '!!document.querySelector("#official svg") && location.search===' +
            JSON.stringify(url.search),
        )
      )
        break;
    }
    assert.equal(js("document.documentElement.dataset.openuiTheme"), color);
    const cases = read(mode + ".samples");
    const results = checkJS("probe.js");
    save(mode + ".results.json", results);
    assert.deepEqual(
      results.map((x) => x.id),
      cases.map((x) => x.id),
    );
    for (const [i, row] of results.entries()) {
      const sample = cases[i];
      assert.deepEqual(row.errors, [], row.id);
      assert.ok(row.overflow <= 0, row.id);
      assert.equal(
        Boolean(row.text || row.controls || row.images.length || row.graphics),
        row.id !== "Slice",
        row.id,
      );
      if (row.id.endsWith("Chart")) assert.ok(row.graphics > 0, row.id);
      assert.ok(
        row.images.every((w) => w > 0),
        row.id,
      );
      const record = coverage[mode + "/" + sample.id];
      assert.equal(row.cardVersion, record.feishu ? "2.0" : null, row.id);
      if (record.reply) assert.ok(row.reply?.includes("只读预览"), row.id);
      const n = record.pages ?? 0;
      if (
        row.id.endsWith("Chart") ||
        row.id === "display" ||
        row.id === "mixed"
      )
        assert.equal(n, 1, row.id);
      if (row.id === "long") assert.equal(n, 3);
      if (row.id === "overflow") {
        assert.equal(n, 0);
        assert.equal(record.status, "text only");
      }
      if (row.id === "Form" || row.id === "interaction") {
        assert.equal(n, 0);
        assert.ok(record.reply);
      }
      assert.deepEqual(row.pngs, Array(n).fill(2184), row.id);
      const block = {
        LineChart: "chart",
        negative: "chart",
        Table: "table",
        EntityList: "column_set",
      }[row.id];
      if (block) assert.deepEqual(row.tags, ["div", block]);
      if (
        ["Card", "CardHeader", "TextContent"].includes(row.id) &&
        row.cardVersion
      )
        assert.deepEqual(row.tags, ["div"]);
    }
    const actions = checkJS("interact.js");
    save(mode + ".interactions.json", actions);
    interactions(actions, mode);
    assert.equal(js("new URL(location.href).searchParams.get('keep')"), "test");
    const resources = js(
      "performance.getEntriesByType('resource').map(r=>r.name)",
    );
    assert.equal(resources.length, 2);
    for (const name of resources) {
      const file = new URL(name);
      assert.equal(file.origin, at.origin);
      assert.match(file.pathname, /\/assets\/index-[\w-]+\.(js|css)$/);
    }
    for (const row of r.items.filter((x) => x[mode])) {
      const id = row[mode].preferred;
      const test = results.find((x) => x.id === id);
      row[mode].observed = {
        id,
        width,
        color,
        web:
          row.name === "Slice"
            ? "null"
            : id === row.name
              ? "sample"
              : "parent sample",
        interaction: Object.hasOwn(actions, id)
          ? "sample tested"
          : "not separately tested",
        cardTags: test.tags,
        pngWidths: test.pngs,
      };
    }
    console.log(
      mode,
      results.length,
      "samples,",
      Object.keys(actions).length,
      "interactions",
    );
  }
  save("verified.json", r);
} finally {
  browser("set-viewport", "--reset");
  js("location.assign(" + JSON.stringify(at.href) + ")");
}
