import {
  openuiChatLibrary,
  openuiLibrary,
} from "@openuidev/react-ui/genui-lib";
import { readFileSync, writeFileSync, mkdirSync } from "node:fs";
import assert from "node:assert/strict";
export const libraries = { chat: openuiChatLibrary, general: openuiLibrary };
export const out = "../../target/view-preview/openui-gallery/";
export function save(path, value) {
  mkdirSync(out, { recursive: true });
  writeFileSync(out + path, JSON.stringify(value, null, 2) + "\n");
}
export function registry() {
  const version = JSON.parse(
    readFileSync("node_modules/@openuidev/react-ui/package.json"),
  ).version;
  assert.equal(version, "0.20.8");
  const rows = new Map(),
    defs = {};
  for (const [key, lib] of Object.entries(libraries)) {
    const schema = lib.toJSONSchema();
    defs[key] = schema.$defs;
    save(key + ".schema.json", schema);
    assert.equal(Object.keys(lib.components).length, key === "chat" ? 84 : 82);
    for (const [registered, component] of Object.entries(lib.components)) {
      const { name } = component;
      assert.equal(registered, name);
      const def = schema.$defs[name];
      assert.ok(def);
      const parents = Object.keys(lib.components).filter((parent) =>
        JSON.stringify(schema.$defs[parent]).includes(
          JSON.stringify("#/$defs/" + name),
        ),
      );
      const item = rows.get(name) ?? { name };
      item[key] = {
        root: name === lib.root,
        group:
          lib.componentGroups.find((g) => g.components.includes(name))?.name ??
          "Root",
        parents,
        properties: Object.keys(def.properties),
        required: def.required ?? [],
        schema: key + ".schema.json#/$defs/" + name,
      };
      rows.set(name, item);
    }
  }
  const items = [...rows.values()];
  assert.equal(items.length, 86);
  const difference = (key) =>
    items
      .filter((x) => !x[key])
      .map((x) => x.name)
      .sort();
  assert.deepEqual(difference("chat"), ["Modal", "Stack"]);
  assert.deepEqual(difference("general"), [
    "FollowUpBlock",
    "FollowUpItem",
    "SectionBlock",
    "SectionItem",
  ]);
  for (const row of items) {
    if (row.chat && row.general)
      row.schemaDiff =
        JSON.stringify(defs.chat[row.name]) !==
        JSON.stringify(defs.general[row.name]);
  }
  return {
    package: "@openuidev/react-ui",
    version,
    roots: { chat: openuiChatLibrary.root, general: openuiLibrary.root },
    items,
  };
}
