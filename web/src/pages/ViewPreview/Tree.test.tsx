// @vitest-environment node
import { describe, it, expect } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { imageNotice } from "./imageStatus";
import { plotOptions, TreeView, type Tree } from "./Tree";

describe("host tree", () => {
  it("keeps short rows and ordered list children without duplicating labels", () => {
    const tree: Tree = {
      title: "Weekend",
      children: [
        {
          type: "Group",
          layout: "section",
          title: "Route",
          active: 0,
          children: [
            {
              type: "Group",
              layout: "row",
              title: "",
              active: 0,
              children: [
                { type: "Text", style: "body", text: "Lake" },
                { type: "Text", style: "body", text: "Park" },
              ],
            },
            {
              type: "Group",
              layout: "list",
              title: "Steps",
              active: 0,
              children: [
                { type: "Text", style: "body", text: "East" },
                { type: "Text", style: "body", text: "2. West" },
              ],
            },
          ],
        },
      ],
    };
    const html = renderToStaticMarkup(
      <TreeView tree={tree} zh commit={() => {}} />,
    );
    expect(html).toContain('data-layout="row"');
    expect(html.indexOf("Lake")).toBeLessThan(html.indexOf("Park"));
    expect(html).toContain("East");
    expect(html).toMatch(/>1(?:<!-- -->)?\.<\/b>/);
    expect(html).not.toContain(">2.</b>");
    expect(html).toContain("2. West");
    expect(imageNotice("plan_limit", true)).toContain("排版安全上限");
  });
  it("reports why no partial PNG was returned", () => {
    expect(imageNotice("page_limit", true)).toContain("页数上限");
    expect(imageNotice("busy", false)).toContain("busy");
    expect(imageNotice("missing_glyph", true)).toContain("字体");
    expect(imageNotice("__proto__", false)).toEqual(
      imageNotice(undefined, false),
    );
  });
  it("uses the same signed values, gaps and order for ECharts", () => {
    const values = [-999999, null, 999999];
    const input = {
      type: "Plot" as const,
      title: "energy",
      labels: ["A", "B", "C"],
      series: [{ name: "Power", values, points: [] }],
      x_label: "",
      y_label: "",
      variant: null,
    };
    for (const kind of [
      "line",
      "area",
      "bar",
      "horizontalBar",
      "radar",
      "pie",
      "radial",
      "singleStackedBar",
      "scatter",
    ] as const) {
      const option = plotOptions({ ...input, kind }, "#345");
      expect(option.tooltip.renderMode).toBe("richText");
      expect(option.series.length).toBeGreaterThan(0);
      if (["line", "area", "bar", "horizontalBar"].includes(kind))
        expect(option.series[0].data).toEqual(values);
    }
    const scatter = plotOptions(
      {
        ...input,
        kind: "scatter",
        series: [
          {
            name: "power",
            points: [
              [-10, 70],
              [20, -50],
            ],
            values: [],
          },
        ],
      },
      "#345",
    );
    expect(scatter.series[0].data).toEqual([
      [-10, 70],
      [20, -50],
    ]);
  });
  it("shows safe inline content, disabled choices and the active page", () => {
    const tree: Tree = {
      title: "preview",
      children: [
        {
          type: "Group",
          title: "",
          layout: "tabs",
          active: 1,
          children: [
            { type: "Text", style: "body", text: "not active" },
            { type: "Text", style: "markdown", text: "**power** <script>" },
          ],
        },
        {
          type: "Question",
          kind: "radio",
          label: "question",
          options: ["available", "none"],
          current: ["available"],
          disabled: ["none"],
          multiple: false,
          min_length: 0,
          required: true,
        },
      ],
    };
    const html = renderToStaticMarkup(
      <TreeView tree={tree} zh commit={() => {}} />,
    );
    expect(html).not.toContain("not active");
    expect(html).toContain("<b>power</b>");
    expect(html).toContain("&lt;script&gt;");
    expect(html).toContain("disabled");
    expect(html).toContain('aria-pressed="true"');
  });
});
