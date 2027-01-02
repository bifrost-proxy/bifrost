// @vitest-environment node
import { renderToStaticMarkup } from "react-dom/server";
import { it, expect } from "vitest";
import { compose, Drawing } from "./reportSvg";
import type { Tree } from "../ViewPreview/Tree";

type Node = Tree["children"][number];
const plot = (kind: "line" | "bar", value = 4): Node => ({
  type: "Plot",
  kind,
  labels: ["晨", "午", "夜"],
  title: "Power",
  variant: null,
  x_label: "",
  y_label: "",
  series: [{ name: "瓦", values: [-5, value, 6], points: [] }],
});
const draw = (children: Node[], motion = true, dark = false, width = 300) => {
  const tree = { title: "A & B", children };
  const pages = compose(
    tree,
    width,
    dark,
    motion,
    (s, size) => Array.from(s).length * size,
  );
  return pages.map((page) =>
    renderToStaticMarkup(
      <Drawing title={tree.title} page={page} width={width} />,
    ),
  );
};

it("uses the final data as the SVG base, animating only fixed attributes", () => {
  const [animated] = draw([plot("line"), plot("bar")]);
  const [still] = draw([plot("line"), plot("bar")], false);
  expect(animated).toContain('attributeName="stroke-dashoffset"');
  expect(animated).toContain('attributeName="height"');
  expect(animated).toContain('attributeName="y"');
  expect(still).not.toMatch(/<animate/);
  expect(still).toContain("-5");
  expect(still).toContain("A &amp; B");
  expect(animated.replace(/<animate[^>]*><\/animate>/g, "")).toEqual(still);
  expect(draw([plot("line", 5)])[0]).not.toBe(draw([plot("line")])[0]);
  expect(draw([plot("line")], true, true)[0]).not.toBe(draw([plot("line")])[0]);
  expect(draw([plot("line"), plot("bar")])[0]).toBe(animated);
});
it("renders only the current branch, including after selection changes", () => {
  const group: Node = {
    type: "Group",
    layout: "tabs",
    active: 0,
    title: "",
    children: ["First", "Second"].map((text) => ({
      type: "Text",
      style: "body",
      text,
    })),
  };
  const [first] = draw([group]);
  expect(first).toContain("First");
  expect(first).not.toContain("Second");
  expect(draw([{ ...group, active: 1 }])[0]).not.toContain("First");
  expect(() => draw([{ ...group, active: -1 }])).toThrow();
});
it("repeats table headings on each sheet and preserves all rows in order", () => {
  const rows = Array.from({ length: 120 }, (_, i) => ["ITEM-" + i, String(i)]);
  const pages = draw([{ type: "Table", columns: ["Item", "Value"], rows }]);
  expect(pages.length).toBeGreaterThan(3);
  expect(pages.every((p) => p.includes(">Item<"))).toBe(true);
  expect(pages.flatMap((p) => p.match(/ITEM-[0-9]+/g))).toEqual(
    rows.map((r) => r[0]),
  );
  expect(draw([{ type: "Table", columns: ["Item"], rows: [] }])[0]).toContain(
    "暂无记录",
  );
  expect(() =>
    draw([{ type: "Table", columns: ["Item"], rows: [["长".repeat(8192)]] }]),
  ).toThrow();
});
it("rejects untrusted markup, nonfinite values and unsupported components", () => {
  for (const text of [
    "<script>",
    '<svg onload="1">',
    "<foreignObject>",
    "https://bad",
    "data:text",
    "javascript:alert(1)",
  ]) {
    expect(() => draw([{ type: "Text", style: "body", text }])).toThrow();
  }
  for (const v of [Infinity, NaN, 1e8])
    expect(() => draw([plot("line", v)])).toThrow();
  expect(() => draw([{ type: "Picture", asset: "lake", alt: "A" }])).toThrow();
  expect(() => draw([])).toThrow();
  const [s] = draw([
    { type: "Text", style: "body", text: '" onload="bad" & A' },
  ]);
  expect(s).not.toMatch(/<[^>]+ onload=/);
  expect(s).not.toMatch(/href=|<script|<foreignObject/);
});
