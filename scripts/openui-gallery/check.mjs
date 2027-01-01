import { hostExamples, toOfficial } from "./tree.mjs";
import { audit } from "./gaps.mjs";
import assert from "node:assert/strict";
import { libraries, registry, save } from "./registry.mjs";
import { examples } from "./samples.mjs";
import { createParser } from "@openuidev/react-lang";
export const r = registry();
export const samples = {};
for (const [mode, lib] of Object.entries(libraries)) {
  const schema = lib.toJSONSchema();
  const p = createParser(schema, lib.root);
  const cases = examples(mode);
  for (const [id, input] of Object.entries(hostExamples))
    cases.push({
      id,
      group: "同源验证",
      title: input.view.title,
      response: toOfficial(mode, input.view),
      hint: "由 Host Tree 生成。交互在 Web 本地进行，其他端显示初始状态。",
    });
  samples[mode] = cases;
  assert.equal(new Set(cases.map((c) => c.id)).size, cases.length);
  for (const sample of cases) {
    const { root, meta } = p.parse(sample.response);
    if (meta.errors.length || !root || meta.incomplete)
      throw Error(mode + sample.id + JSON.stringify(meta.errors));
    assert.doesNotMatch(
      sample.response,
      /Query\(|Mutation\(|@Run|https?:|javascript:|@OpenUrl/i,
    );
    const allowed = schema.$defs.Card.properties.children.items.anyOf.map((v) =>
      v.$ref.split("/").pop(),
    );
    const unlisted =
      mode === "chat"
        ? root.props.children
            .filter((x) => !allowed.includes(x.typeName))
            .map((x) => x.typeName)
        : [];
    assert.deepEqual(
      unlisted,
      mode === "chat" && ["Label", "SwitchGroup", "Slice"].includes(sample.id)
        ? [sample.id]
        : [],
    );
    sample.unlisted = unlisted;
    const names = new Set();
    JSON.parse(JSON.stringify(root), (k, v) => {
      if (v?.type !== "element") return v;
      names.add(v.typeName);
      lib.components[v.typeName].props.parse(v.props);
      return v.props;
    });
    sample.names = [...names];
  }
  for (const row of r.items)
    if (row[mode]) {
      row[mode].examples = cases
        .filter((s) => s.names.includes(row.name))
        .map((s) => s.id);
      assert.ok(row[mode].examples.length, row.name);
      const preferred = {
        TabItem: "Tabs",
        Series: "LineChart",
        Col: "Table",
        Button: "Buttons",
        FormControl: "Form",
        Icon: "IconButton",
        Point: "ScatterChart",
        ScatterSeries: "ScatterChart",
        SwitchItem: "SwitchGroup",
      }[row.name];
      row[mode].preferred =
        preferred ??
        (row[mode].examples.includes(row.name)
          ? row.name
          : row[mode].examples.at(-1));
      assert.ok(row[mode].examples.includes(row[mode].preferred));
      row.audit = audit(row.name);
    }
  save(mode + ".samples.json", cases);
  console.log(mode, cases.length);
}
assert.deepEqual(
  r.items
    .filter((x) => x.schemaDiff)
    .map((x) => x.name)
    .sort(),
  ["AccordionItem", "Card", "Carousel", "TabItem"],
);
save("registry.json", r);
