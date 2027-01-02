import { useState } from "react";
import ReactECharts from "echarts-for-react";
import {
  Button,
  Input,
  Select,
  Slider,
  Space,
  Tag,
  Typography,
  theme,
} from "antd";
import { Block, type Component } from "./Block";
import styles from "./index.module.css";

type Series = { name: string; values: (number | null)[]; points: number[][] };
type Plot = {
  type: "Plot";
  kind:
    | "line"
    | "area"
    | "bar"
    | "horizontalBar"
    | "radar"
    | "pie"
    | "radial"
    | "singleStackedBar"
    | "scatter";
  labels: string[];
  series: Series[];
  title: string;
  variant: "standard" | "stacked" | "step" | "donut" | "semiDonut" | null;
  x_label: string;
  y_label: string;
};
type Question = {
  type: "Question";
  label: string;
  kind:
    | "select"
    | "check"
    | "switch"
    | "radio"
    | "options"
    | "chips"
    | "input"
    | "textArea"
    | "date"
    | "dateRange"
    | "slider"
    | "button"
    | "followUp";
  options: string[];
  disabled: string[];
  multiple: boolean;
  current: string[];
  required: boolean;
  min_length: number;
  range?: [number, number, number];
};
type Group = {
  type: "Group";
  layout:
    | "card"
    | "stack"
    | "row"
    | "list"
    | "steps"
    | "tabs"
    | "accordion"
    | "carousel"
    | "section"
    | "dialog"
    | "gallery"
    | "form";
  title: string;
  active: number;
  children: Node[];
};
type Node =
  | Exclude<Component, { type: "Chart" }>
  | Plot
  | Group
  | Question
  | { type: "Text"; style: string; text: string }
  | { type: "Rule" }
  | { type: "Picture"; asset: "dawn" | "lake" | "sunset"; alt: string };
export type Tree = { title: string; children: Node[] };
export function plotOptions(p: Plot, ink: string) {
  const color = [
    "#4669dc",
    "#159680",
    "#9868da",
    "#e28c41",
    "#41a3d3",
    "#d65875",
    "#46899b",
    "#dba844",
    "#6f7ddd",
    "#5db27f",
    "#af679a",
    "#93805d",
  ];
  const base = {
    color,
    textStyle: { color: ink },
    tooltip: { renderMode: "richText", confine: true },
    aria: { enabled: true },
    animation: false,
  };
  const names = p.labels.map((name, i) => ({
    name,
    value: p.series[0].values[i],
  }));
  if (p.kind === "pie")
    return {
      ...base,
      series: [
        {
          type: "pie",
          label: { show: false },
          radius:
            p.variant === "donut" || p.variant === "semiDonut"
              ? ["44%", "80%"]
              : "80%",
          ...(p.variant === "semiDonut"
            ? { startAngle: 180, endAngle: 0, center: ["50%", "72%"] }
            : {}),
          data: names,
        },
      ],
    };
  if (p.kind === "radial") {
    const sum = names.reduce((a, b) => a + (b.value ?? 0), 0);
    const step = 72 / names.length;
    return {
      ...base,
      series: names.map(({ name, value }, i) => ({
        type: "pie",
        label: { show: false },
        radius: [90 - step * i - step * 0.78 + "%", 90 - step * i + "%"],
        data: [
          { name, value, itemStyle: { color: color[i] } },
          {
            value: sum - (value ?? 0),
            itemStyle: { color: ink, opacity: 0.08 },
            tooltip: { show: false },
          },
        ],
      })),
    };
  }
  if (p.kind === "singleStackedBar")
    return {
      ...base,
      grid: { left: 5, right: 5, top: 5, bottom: 5 },
      yAxis: { type: "category", data: [""], show: false },
      xAxis: { type: "value", show: false },
      series: names.map(({ name, value }) => ({
        name,
        type: "bar",
        stack: "total",
        data: [value],
      })),
    };
  if (p.kind === "radar") {
    const max = Math.max(
      1,
      ...p.series.flatMap((s) => s.values.map((x) => x ?? 0)),
    );
    return {
      ...base,
      radar: {
        radius: "58%",
        axisName: { color: ink, width: 54, overflow: "truncate" },
        indicator: p.labels.map((name) => ({ name, max })),
      },
      series: [
        {
          type: "radar",
          data: p.series.map((s) => ({ name: s.name, value: s.values })),
        },
      ],
    };
  }
  const category = {
    type: "category",
    data: p.labels,
    axisLabel: {
      color: ink,
      interval: 0,
      overflow: "truncate",
      width: Math.min(82, 260 / p.labels.length),
      formatter: (s: string) =>
        s.length > 4 ? s.slice(0, 4) + "\n" + s.slice(4) : s,
    },
  };
  const numeric = {
    type: "value",
    axisLabel: { color: ink },
    splitLine: { lineStyle: { opacity: 0.24 } },
  };
  const sideways = p.kind === "horizontalBar";
  return {
    ...base,
    grid: { containLabel: true, left: 6, right: 16, bottom: 10, top: 16 },
    xAxis: sideways || p.kind === "scatter" ? numeric : category,
    yAxis: sideways ? { ...category, inverse: true } : numeric,
    series: p.series.map((s) => ({
      name: s.name,
      type:
        p.kind === "scatter"
          ? "scatter"
          : p.kind === "bar" || sideways
            ? "bar"
            : "line",
      data: p.kind === "scatter" ? s.points : s.values,
      stack: p.variant === "stacked" ? "total" : undefined,
      step: p.variant === "step" ? "end" : false,
      areaStyle: p.kind === "area" ? { origin: 0, opacity: 0.16 } : undefined,
    })),
  };
}
function RenderNode({
  node,
  change,
}: {
  node: Node;
  change: (v: Node) => void;
}) {
  const { token } = theme.useToken();
  switch (node.type) {
    case "Rule":
      return <hr />;
    case "Picture": {
      const [sky, x] = {
        dawn: ["#6085ec", 90],
        lake: ["#32af9a", 170],
        sunset: ["#e5a352", 250],
      }[node.asset];
      return (
        <figure>
          <svg role="img" aria-label={node.alt} viewBox="0 0 360 215">
            <rect width="360" height="215" fill={String(sky)} />
            <circle cx={x} cy="74" r="36" fill="#fff1c3" />
            <path
              d="M0 155L85 89L172 171L236 116L360 194V215H0"
              fill="#183553"
            />
          </svg>
          <figcaption>{node.alt}</figcaption>
        </figure>
      );
    }
    case "Table":
    case "Metrics":
      return <Block part={node} ticks={null} />;
    case "Text": {
      const { text, style } = node;
      if (style === "code") return <pre>{text}</pre>;
      if (style === "tag") return <Tag>{text}</Tag>;
      if (style === "strike") return <del>{text}</del>;
      if (style === "markdown")
        return (
          <div style={{ whiteSpace: "pre-wrap" }}>
            {text.split("**").map((s, i) => (i % 2 ? <b key={i}>{s}</b> : s))}
          </div>
        );
      return (
        <Typography.Text
          strong={["title", "heading", "strong", "metric"].includes(style)}
          type={
            style === "error"
              ? "danger"
              : style === "muted"
                ? "secondary"
                : style === "success" || style === "warning"
                  ? style
                  : undefined
          }
          style={{
            fontSize: style === "title" || style === "metric" ? 22 : undefined,
            whiteSpace: "pre-wrap",
          }}
        >
          {text}
        </Typography.Text>
      );
    }
    case "Plot":
      return (
        <div className={styles.chartTree}>
          <strong>{node.title}</strong>
          <ReactECharts
            option={plotOptions(node, token.colorTextSecondary)}
            notMerge
            style={{ height: node.kind === "singleStackedBar" ? 70 : 260 }}
          />
          <small>
            {[node.x_label, node.y_label].filter(Boolean).join(" / ")}
          </small>
          {node.series.map((s, i) => (
            <div key={i}>
              <b>{s.name}</b>{" "}
              {node.kind === "scatter"
                ? s.points.map((pt) => "(" + pt.join(", ") + ")").join(" · ")
                : s.values
                    .map((v, j) => node.labels[j] + " " + (v ?? "—"))
                    .join(" · ")}
            </div>
          ))}
        </div>
      );
    case "Question": {
      const current = node.current;
      const set = (current: string[]) => change({ ...node, current });
      const multi =
        ["check", "switch"].includes(node.kind) ||
        (["chips", "options"].includes(node.kind) && node.multiple);
      const range = node.range;
      return (
        <div className={styles.field}>
          <b>
            {node.label}
            {node.required ? " *" : ""}
          </b>
          {range ? (
            <Slider
              min={range[0]}
              max={range[1]}
              step={range[2]}
              value={Number(current[0] ?? range[0])}
              onChange={(v) => set([String(v)])}
            />
          ) : node.kind === "select" ? (
            <Select
              aria-label={node.label}
              value={current[0]}
              onChange={(v) => set([v])}
              options={node.options.map((value) => ({
                value,
                disabled: node.disabled.includes(value),
              }))}
            />
          ) : node.options.length ? (
            <Space wrap>
              {node.options.map((o) => (
                <Button
                  key={o}
                  disabled={node.disabled.includes(o)}
                  aria-pressed={current.includes(o)}
                  type={current.includes(o) ? "primary" : "default"}
                  onClick={() =>
                    set(
                      !multi
                        ? [o]
                        : current.includes(o)
                          ? current.filter((x) => x !== o)
                          : [...current, o],
                    )
                  }
                >
                  {o}
                </Button>
              ))}
            </Space>
          ) : node.kind === "textArea" ? (
            <Input.TextArea
              aria-label={node.label}
              maxLength={200}
              value={current[0]}
              onChange={(e) => set(e.target.value ? [e.target.value] : [])}
            />
          ) : (
            <Input
              aria-label={node.label}
              type={node.kind === "date" ? "date" : "text"}
              placeholder={
                node.kind === "dateRange" ? "开始日期 — 结束日期" : undefined
              }
              maxLength={200}
              value={current[0] ?? ""}
              onChange={(e) => set(e.target.value ? [e.target.value] : [])}
            />
          )}
        </div>
      );
    }
    case "Group": {
      const tabs = ["tabs", "accordion", "carousel"].includes(node.layout);
      return (
        <div className={styles.field} data-layout={node.layout}>
          {node.title && (
            <strong className={styles.groupTitle}>{node.title}</strong>
          )}
          {tabs && (
            <Space wrap>
              {node.children.map((c, i) => (
                <Button
                  key={i}
                  type={i === node.active ? "primary" : "default"}
                  onClick={() => change({ ...node, active: i })}
                >
                  {("title" in c && c.title) || String(i + 1)}
                </Button>
              ))}
            </Space>
          )}
          {node.children.map((c, i) =>
            tabs && i !== node.active ? null : (
              <div key={i} className={styles.groupItem}>
                {["steps", "list"].includes(node.layout) &&
                  node.children.length > 1 &&
                  c.type === "Text" &&
                  !c.text.startsWith(String(i + 1) + ". ") && (
                    <b className={styles.ordinal}>{i + 1}.</b>
                  )}
                <RenderNode
                  node={c}
                  change={(v) =>
                    change({
                      ...node,
                      children: node.children.map((x, k) => (i === k ? v : x)),
                    })
                  }
                />
              </div>
            ),
          )}
        </div>
      );
    }
  }
}
function invalid(n: Node): boolean {
  if (n.type === "Group") {
    if (["tabs", "accordion", "carousel"].includes(n.layout))
      return invalid(n.children[n.active]);
    return n.children.some(invalid);
  }
  return (
    n.type === "Question" &&
    ((n.required && !n.current.length) ||
      n.current.some((v) => Array.from(v.trim()).length < n.min_length))
  );
}
export function TreeView({
  tree,
  onDraft,
  commit,
  zh,
}: {
  tree: Tree;
  onDraft?: (t: Tree) => void;
  commit?: (t: Tree) => void;
  zh: boolean;
}) {
  const [draft, set] = useState(tree);
  const bad = draft.children.some(invalid);
  return (
    <>
      <h2>{draft.title}</h2>
      {draft.children.map((node, i) => (
        <RenderNode
          key={i}
          node={node}
          change={(v) => {
            const next = {
              ...draft,
              children: draft.children.map((c, j) => (i === j ? v : c)),
            };
            set(next);
            onDraft?.(next);
          }}
        />
      ))}
      {commit && draft !== tree && (
        <Button disabled={bad} onClick={() => commit(draft)}>
          {bad
            ? zh
              ? "请检查必填字段和最短长度"
              : "Check required fields and lengths"
            : zh
              ? "更新本地预览 · 不提交"
              : "Update local preview only"}
        </Button>
      )}
    </>
  );
}
