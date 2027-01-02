// offline fixture import only. The host accepts ViewSpec, never OpenUI syntax.
import { createParser } from "@openuidev/react-lang";
import { readFileSync } from "node:fs";
import { photos } from "./samples.mjs";
import { libraries } from "./registry.mjs";
export const hostExamples = JSON.parse(
  readFileSync("../../web/src/pages/ViewPreview/fixtures/trees.json"),
);
const plotNames = [
  "LineChart",
  "AreaChart",
  "BarChart",
  "HorizontalBarChart",
  "RadarChart",
  "PieChart",
  "RadialChart",
  "SingleStackedBarChart",
  "ScatterChart",
];
const text = (text, style = "body") => ({ type: "Text", text, style });
const group = (children, layout = "stack", title = "") => ({
  type: "Group",
  layout,
  children,
  title,
});
const ask = (kind, label, options = [], current = []) => ({
  type: "Question",
  kind,
  label,
  options,
  current,
});
const names = {
  Input: "input",
  TextArea: "textArea",
  Select: "select",
  Slider: "slider",
  CheckBoxGroup: "check",
  SwitchGroup: "switch",
  RadioGroup: "radio",
  Chips: "chips",
  OptionCards: "options",
};
function lower(el, context) {
  const { typeName: n, props: v } = el;
  const many = (xs) => xs.flatMap((x) => lower(x, context));
  if (plotNames.includes(n)) {
    const kind = n[0].toLowerCase() + n.slice(1, -5);
    const series = v.datasets?.map(({ props: s }) => ({
      name: s.name,
      points: s.points.map(({ props: q }) => [q.x, q.y]),
    })) ??
      v.series?.map(({ props: s }) => ({
        name: s.category,
        values: s.values,
      })) ?? [{ name: "积分", values: v.values }];
    const variant =
      v.appearance === "semiCircular"
        ? "semiDonut"
        : ["step", "stacked", "donut"].includes(v.variant)
          ? v.variant
          : "standard";
    return [
      {
        type: "Plot",
        kind,
        title: context,
        labels: v.labels ?? [],
        series,
        variant,
        x_label: v.xLabel ?? "",
        y_label: v.yLabel ?? "",
      },
    ];
  }
  if (names[n] || n === "DatePicker") {
    const kind = names[n] ?? (v.mode === "range" ? "dateRange" : "date");
    const opts = v.items?.map(({ props: p }) => p.label ?? p.title) ?? [];
    const q = ask(kind, context, opts);
    q.disabled = opts.filter((_, i) => v.items[i].props.disabled);
    q.multiple = v.type === "multiple";
    q.required = !!v.rules?.required;
    q.min_length = v.rules?.minLength ?? 0;
    if (n === "Slider") {
      q.range = [v.min, v.max, v.step ?? 1];
      q.current = v.defaultValue.map(String);
    } else
      q.current = opts.filter((_, i) => {
        const p = v.items[i].props;
        return (
          p.defaultChecked ||
          (p.value !== undefined && p.value === v.defaultValue)
        );
      });
    return [q];
  }
  const image = (src, alt) => {
    const asset = ["dawn", "lake", "sunset"][photos.indexOf(src)];
    if (!asset) throw Error("Only the three bundled pictures are allowed");
    return { type: "Picture", asset, alt };
  };
  switch (n) {
    case "InlineHeader":
      return [text(v.heading, "heading"), text(v.description, "muted")];
    case "MarkDownRenderer":
      return [text(v.textMarkdown, "markdown")];
    case "Callout":
    case "TextCallout":
      return [
        text(
          v.title + " · " + v.description,
          { danger: "error", neutral: "muted" }[v.variant] ?? v.variant,
        ),
      ];
    case "CodeBlock":
      return [text(v.codeString, "code")];
    case "Image":
    case "ImageBlock":
      return [image(v.src, v.alt)];
    case "ImageGallery":
      return [
        group(
          v.images.map((i) => image(i.src, i.alt)),
          "gallery",
        ),
      ];
    case "EditableTable":
      return [
        {
          type: "Table",
          columns: v.columns.map((c) => c.header),
          rows: v.data.map((r) => r.values.map(String)),
        },
        ask("input", "需要修改哪一项？请告诉我项目名称和新数值。"),
      ];
    case "TagBlock":
      return [
        group(
          v.tags.map((t) => text(t, "tag")),
          "row",
        ),
      ];
    case "ListBlock":
    case "Steps":
      return [
        group(
          v.items.map(({ props: i }, index) =>
            text(
              index + 1 + ". " + i.title + " · " + (i.subtitle ?? i.details),
            ),
          ),
          n === "Steps" ? "steps" : "list",
        ),
      ];
    case "Separator":
      return [{ type: "Rule" }];
    case "SectionBlock":
    case "Accordion":
    case "Tabs":
      return [
        group(
          (v.items ?? v.sections).map(({ props: i }) =>
            group(many(i.content), "section", i.trigger),
          ),
          n === "Tabs" ? "tabs" : n === "Accordion" ? "accordion" : "section",
        ),
      ];
    case "Carousel":
      return [
        group(
          v.children.map((row) => group(many(row))),
          "carousel",
        ),
      ];
    case "Modal":
      return [group(many(v.children), "dialog", v.title)];
    case "SnippetCardBlock":
    case "OverviewCardBlock":
    case "ContextCardBlock":
    case "CompositeCardBlock":
    case "VisualCardBlock":
      return v.items.map((item) => group(lower(item, context), "card"));
    case "SnippetCardItem":
      return many([v.lhs, v.rhs]);
    case "OverviewCardItem":
      return many([v.top, v.bottom]);
    case "ContextCardItem":
      return [
        typeof v.title === "string"
          ? text(v.title, "heading")
          : text(v.title.props.text, "tag"),
        text(v.body),
      ];
    case "VisualCardItem":
      return [
        image(v.bgImageSrc, v.bgImageAlt),
        text(v.tag.props.text, "tag"),
        ...many([v.body]),
      ];
    case "CompositeCardItem":
      return many([v.header, ...v.body, v.footer?.price].filter(Boolean));
    case "Text":
    case "BoldText":
      return [
        text(v.value + (v.subtext ?? ""), n === "BoldText" ? "strong" : "body"),
      ];
    case "IconText":
    case "ImageText":
    case "ImageTextLarge":
      return [
        ...(v.src ? [image(v.src, v.alt)] : []),
        text(v.title + " · " + v.subtitle, "heading"),
      ];
    case "MetricIndicatorInline":
      return [
        text(
          v.value +
            v.subtext +
            "  " +
            (v.trend.direction === "up" ? "+" : "−") +
            v.trend.value +
            "%",
          "metric",
        ),
      ];
    case "MetricIndicatorWithStrikethrough":
      return [
        text(v.previousValue + v.subtext, "strike"),
        text(v.value + v.subtext, "metric"),
      ];

    case "Card":
    case "Stack":
      return [
        group(
          many(v.children),
          n === "Card" ? "card" : v.direction === "row" ? "row" : "stack",
        ),
      ];
    case "CardHeader":
      return [
        text(v.title, "title"),
        ...(v.subtitle ? [text(v.subtitle, "muted")] : []),
      ];
    case "TextContent":
    case "Label":
      return [text(v.text)];
    case "EntityList":
      return [
        {
          type: "Metrics",
          items: v.rows.map((p) => ({ label: p.left, value: p.right })),
        },
      ];
    case "Table":
      return [
        {
          type: "Table",
          columns: v.columns.map((c) => c.props.label),
          rows: v.columns[0].props.data.map((_, i) =>
            v.columns.map((c) => String(c.props.data[i])),
          ),
        },
      ];
    case "Form":
      return [group(many(v.fields), "form")];
    case "FormControl":
      return lower(v.input, v.label);
    case "Buttons":
      return [
        ask(
          "button",
          "你希望怎样处理这项申请？",
          v.buttons.map((c) => c.props.label.replace(/ A12$/, "")),
        ),
      ];
    case "IconButton":
      return [ask("button", "是否" + v.name + "？", [v.name, "暂不"])];
    case "FollowUpBlock":
      return [
        ask(
          "followUp",
          "还想了解哪些内容？",
          v.items.map((c) => c.props.text),
        ),
      ];
    case "Slice":
      return [];
    default:
      throw Error(n);
  }
}
export function importCase(mode, sample) {
  const lib = libraries[mode];
  const root = createParser(lib.toJSONSchema(), lib.root).parse(
    sample.response,
  ).root;
  return {
    version: 1,
    view: {
      type: "Tree",
      title: sample.title,
      children: root.props.children.flatMap((el) => lower(el, sample.title)),
    },
  };
}
// Reconstruct only literal component calls for the checked presentation tree.
// This is a build-time adapter for bundled samples, never an evaluator.
export function toOfficial(mode, tree) {
  const j = JSON.stringify;
  const nodes = (items) => items.flatMap(node).join(",");
  function node(n) {
    if (n.type === "Group") {
      if (n.layout === "form")
        return [
          'Form("demo", Buttons([Button("本地提交")]),[' +
            nodes(n.children) +
            "])",
        ];
      return [
        ...(n.title ? ["InlineHeader(" + j(n.title) + ")"] : []),
        nodes(n.children),
      ];
    }
    if (n.type === "Text") return ["TextContent(" + j(n.text) + ")"];
    if (n.type === "Table")
      return [
        "Table([" +
          n.columns
            .map(
              (label, i) =>
                "Col(" + j(label) + "," + j(n.rows.map((row) => row[i])) + ")",
            )
            .join(",") +
          "])",
      ];
    if (n.type === "Question") {
      const opts = (n.options ?? []).filter((o) => !n.disabled?.includes(o));
      const id = j(n.label);
      const field =
        n.kind === "radio"
          ? "RadioGroup(" +
            id +
            ",[" +
            opts
              .map((s) => "RadioItem(" + j(s) + ',"可选择",' + j(s) + ")")
              .join(",") +
            "]," +
            j(n.current[0]) +
            ")"
          : n.kind === "select"
            ? "Select(" +
              id +
              ",[" +
              opts
                .map((s) => "SelectItem(" + j(s) + "," + j(s) + ")")
                .join(",") +
              '],"选择",{},' +
              j(n.current[0]) +
              ")"
            : "Input(" +
              id +
              ',"请输入","text",' +
              j({ minLength: n.min_length }) +
              ")";
      const c = "FormControl(" + id + "," + field + ")";
      return [
        n.kind === "select"
          ? 'Form("demo",Buttons([Button("本地提交")]),[' + c + "])"
          : c,
      ];
    }
    if (n.type !== "Plot") throw Error(n.type);
    const name = n.kind[0].toUpperCase() + n.kind.slice(1) + "Chart";
    if (n.kind === "scatter")
      return [
        "ScatterChart([" +
          n.series
            .map(
              (s) =>
                "ScatterSeries(" +
                j(s.name) +
                ",[" +
                s.points
                  .map(([x, y]) => "Point(" + x + "," + y + ")")
                  .join(",") +
                "])",
            )
            .join(",") +
          "]," +
          j(n.x_label) +
          "," +
          j(n.y_label) +
          ")",
      ];
    const slice = ["pie", "radial", "singleStackedBar"].includes(n.kind);
    const data = slice
      ? j(n.series[0].values)
      : "[" +
        n.series
          .map((s) => "Series(" + j(s.name) + "," + j(s.values) + ")")
          .join(",") +
        "]";
    const variant =
      {
        stacked: ',"stacked"',
        step: ',"step"',
        semiDonut: ',"donut","semiCircular"',
        donut: ',"donut"',
      }[n.variant] ?? "";
    return [name + "(" + j(n.labels) + "," + data + variant + ")"];
  }
  return (
    "root = " +
    (mode === "chat" ? "Card" : "Stack") +
    "([" +
    nodes(tree.children) +
    "])"
  );
}
