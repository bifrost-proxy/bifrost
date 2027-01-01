// @vitest-environment node
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import registry from "../../../../crates/bifrost-admin/src/plugins/components.json";
import { TreeView, type Tree } from "./Tree";
import { compose } from "../Plugins/reportSvg";
import Declarative from "../Plugins/Declarative";
import type { View } from "../Plugins/model";

const treeRows = registry.components.filter((r) => r.surface === "tree");
it("matches every Tree and declarative renderer and every channel", () => {
  const names: Record<Tree["children"][number]["type"], true> = {
    Group: true,
    Text: true,
    Rule: true,
    Metrics: true,
    Table: true,
    Plot: true,
    Question: true,
    Picture: true,
  };
  expect(treeRows.map((r) => r.name).sort()).toEqual(Object.keys(names).sort());
  for (const row of registry.components) {
    expect(Object.keys(row.support)).toEqual(registry.channels);
    for (const level of Object.values(row.support))
      expect(registry.status).toHaveProperty(level);
    if (row.surface === "declarative") {
      const view = { components: [row.example] } as unknown as View;
      const html = renderToStaticMarkup(
        <Declarative
          view={view}
          data={{ rows: [{ book: "Test", label: "Item", value: 3 }] }}
          actions={[{ id: "record", input: {}, example: {} }] as never}
          run={async () => ({}) as never}
        />,
      );
      expect(html).toContain("Reading");
    }
  }
});
for (const row of treeRows)
  it("renders " + row.name + " on Web and checks actual SVG support", () => {
    const key = row.values && Object.keys(row.values)[0];
    const variants = key
      ? Object.entries(row.values!).find(([k]) => k === key)![1]
      : [""];
    for (const variant of variants) {
      const node = JSON.parse(JSON.stringify(row.example));
      if (key) node[key] = variant;
      if (row.name === "Question")
        Object.assign(node, {
          current: [],
          options: [],
          disabled: [],
          range: variant === "slider" ? [0, 10, 1] : null,
        });
      if (row.name === "Group") node.active = 0;
      if (row.name === "Plot") {
        if (variant === "scatter") {
          node.labels = [];
          node.series = [{ name: "x", points: [[1, 2]], values: [] }];
        } else if (!["line", "bar"].includes(variant)) {
          node.labels = ["A", "B", "C"];
          node.series[0].values = [2, 3, 4];
        }
      }
      const tree: Tree = { title: "Example", children: [node] };
      const html = renderToStaticMarkup(<TreeView tree={tree} zh />);
      expect(html.length).toBeGreaterThan("<h2>Example</h2>".length);
      const svg = () =>
        compose(tree, 400, false, false, (s, size) => s.length * size);
      if (
        row.support.svg === "unsupported" ||
        (row.svg && !row.svg.includes(variant))
      )
        expect(svg).toThrow();
      else expect(svg().length).toBeGreaterThan(0);
    }
  });
