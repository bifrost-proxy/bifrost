// Content is text only. Coordinates, paint and SMIL attributes come exclusively
// from this renderer. No raw markup or user supplied presentation properties.
import type { ReactNode, Ref } from "react";
import type { Tree } from "../ViewPreview/Tree";

type Node = Tree["children"][number];
type Measure = (s: string, size: number, bold: boolean) => number;
type Part = { y: number; node: ReactNode };
type Sheet = { height: number; parts: Part[] };
export const font = "system-ui, sans-serif";
export function browserMeasure(): Measure {
  const ctx = document.createElement("canvas").getContext("2d");
  return (s, size, bold) => {
    if (!ctx) return Array.from(s).length * size;
    ctx.font = (bold ? 650 : 400) + " " + size + "px " + font;
    return ctx.measureText(s).width;
  };
}
const light = {
  paper: "#ffffff",
  ink: "#162941",
  muted: "#495f79",
  accent: "#225ac8",
  tint: "#edf4ff",
  mint: "#087964",
  rule: "#dbe5f0",
};
const night = {
  paper: "#151b26",
  ink: "#edf4ff",
  muted: "#b2c3da",
  accent: "#96bcff",
  tint: "#223353",
  mint: "#75deca",
  rule: "#384961",
};
function check(ok: boolean): asserts ok {
  if (!ok) throw Error("该报表请使用标准视图");
}
function clean(s: string) {
  check(
    typeof s === "string" &&
      s.length <= 8192 &&
      !/[<>\u202a-\u202e\u2066-\u2069]|\/\/|(?:javascript|data|https?):/i.test(
        s,
      ),
  );
  return s;
}
function enter(
  attributeName: "opacity" | "height" | "y" | "stroke-dashoffset",
  from: number,
  to: number,
  delay: number,
  ms: number,
) {
  // The base attribute always describes the complete final frame.
  const end = delay + ms;
  return (
    <animate
      attributeName={attributeName}
      begin="0s"
      dur={end + "ms"}
      values={delay ? `${from};${from};${to}` : `${from};${to}`}
      keyTimes={delay ? `0;${delay / end};1` : "0;1"}
      fill="freeze"
    />
  );
}
export function compose(
  tree: Tree,
  width: number,
  dark: boolean,
  motion: boolean,
  measure: Measure,
) {
  check(Number.isInteger(width) && width >= 260 && width <= 680);
  const c = dark ? night : light;
  const left = 12,
    right = width - left,
    span = right - left;
  function lines(text: string, w: number, size: number, bold = false) {
    const out: string[] = [];
    for (const paragraph of clean(text).split("\n")) {
      const start = out.length;
      let row = "";
      for (const ch of paragraph) {
        if (row && measure(row + ch, size, bold) > w - 3) {
          out.push(row);
          row = "";
        }
        row += ch;
      }
      // Keep a short trailing phrase together, without changing any glyphs.
      if (out.length > start && measure(row, size, bold) < w * 0.28) {
        const before = Array.from(out[out.length - 1]);
        while (before.length > 1 && measure(row, size, bold) < w * 0.38) {
          const ch = before[before.length - 1];
          if (
            !/[\u3400-\u9fff]/u.test(ch) ||
            measure(ch + row, size, bold) > w - 3
          )
            break;
          row = before.pop() + row;
        }
        out[out.length - 1] = before.join("");
      }
      out.push(row);
    }
    return out;
  }
  const label = (
    s: string,
    x: number,
    y: number,
    size = 14,
    color = c.ink,
    bold = false,
    anchor: "middle" | "start" | "end" = "start",
  ) => (
    <text
      x={x}
      y={y}
      fontSize={size}
      fill={color}
      fontWeight={bold ? 650 : 400}
      textAnchor={anchor}
    >
      {clean(s)}
    </text>
  );
  const title = lines(tree.title, span, 20, true);
  check(title.length <= 4);
  const header = title.length * 27 + 24,
    pages: Sheet[] = [];
  function next() {
    check(pages.length < 16);
    const sheet: Sheet = { height: header, parts: [] };
    pages.push(sheet);
    return sheet;
  }
  let sheet = next();
  const max = 860;
  const space = (h: number) => {
    check(h + header <= max);
    if (sheet.height + h > max) sheet = next();
  };
  const block = (height: number, draw: (delay: number) => ReactNode) => {
    space(height);
    const delay = Math.min(660, sheet.parts.length * 68);
    sheet.parts.push({
      y: sheet.height,
      node: (
        <g>
          {motion && enter("opacity", 0.56, 1, delay, 290)}
          {draw(delay)}
        </g>
      ),
    });
    sheet.height += height;
  };
  function para(s: string, strong = false) {
    const size = strong ? 16 : 14;
    const rows = lines(s, span, size, strong);
    while (rows.length) {
      const chunk = rows.splice(0, 7);
      block(chunk.length * 22 + 10, () =>
        chunk.map((t, i) => (
          <g key={i}>
            {label(
              t,
              left,
              i * 22 + 16,
              size,
              strong ? c.ink : c.muted,
              strong,
            )}
          </g>
        )),
      );
    }
  }
  function table(columns: string[], rows: string[][]) {
    const n = columns.length;
    check(n >= 1 && n <= 3 && rows.length <= 120);
    const w =
      n === 2 ? [span * 0.64, span * 0.36] : columns.map(() => span / n);
    const x = w.map((_, i) => left + w.slice(0, i).reduce((a, b) => a + b, 0));
    const row = (cells: string[], head: boolean) => {
      check(cells.length === n);
      const wrapped = cells.map((v, i) =>
        lines(v, w[i] - 10, head ? 13 : 14, head),
      );
      const height = Math.max(...wrapped.map((v) => v.length)) * 20 + 14;
      const draw = () => (
        <>
          {head && (
            <rect
              x={4}
              width={width - 8}
              height={height}
              rx={8}
              fill={c.tint}
            />
          )}
          {wrapped.map((cell, i) => (
            <g key={i}>
              {cell.map((s, j) => {
                const end = n > 1 && i === n - 1;
                return (
                  <g key={j}>
                    {label(
                      s,
                      end ? right : x[i],
                      22 + j * 20,
                      head ? 13 : 14,
                      head ? c.muted : c.ink,
                      head,
                      end ? "end" : "start",
                    )}
                  </g>
                );
              })}
            </g>
          ))}
          {!head && (
            <line
              x1={left}
              y1={height}
              x2={right}
              y2={height}
              stroke={c.rule}
            />
          )}
        </>
      );
      return { height, draw };
    };
    const head = row(columns, true);
    if (!rows.length) {
      space(head.height + 50);
      block(head.height, head.draw);
      para("暂无记录");
    }
    rows.forEach((cells, i) => {
      const r = row(cells, false);
      if (i === 0 || sheet.height + r.height > max) {
        space(head.height + r.height);
        block(head.height, head.draw);
      }
      block(r.height, r.draw);
    });
    sheet.height += 10;
  }
  function plot(p: Extract<Node, { type: "Plot" }>) {
    check(
      ["bar", "line"].includes(p.kind) &&
        (!p.variant || p.variant === "standard") &&
        p.series.length === 1 &&
        !p.x_label &&
        !p.y_label,
    );
    const {
      labels,
      series: [serie],
    } = p;
    const v = serie.values.map((a) => {
      check(
        typeof a === "number" && Number.isSafeInteger(a) && Math.abs(a) <= 1e6,
      );
      return a;
    });
    check(v.length === labels.length && v.length >= 2 && v.length <= 12);
    const high = Math.max(0, ...v),
      low = Math.min(0, ...v);
    const baseline = high === low ? 1 : high;
    const ticks = [...new Set([low, 0, baseline])];
    const start =
      left +
      Math.ceil(Math.max(...ticks.map((t) => measure(String(t), 12, false)))) +
      11;
    const step = (right - start) / v.length;
    const x = (i: number) => start + (i + 0.5) * step;
    const heading = lines(
      p.title + (serie.name ? " · " + serie.name : ""),
      span,
      15,
      true,
    );
    const top = heading.length * 21 + 20,
      bottom = top + 116;
    const y = (a: number) => top + ((baseline - a) / (baseline - low)) * 116;
    const zero = y(0);
    const key = labels.some(
      (s, i) =>
        Math.max(
          measure(clean(s), 12, false),
          measure(String(v[i]), 13, true),
        ) >
        step - 3,
    );
    const stagger = key && step < 19;
    const height = bottom + (key ? (stagger ? 52 : 36) : 60);
    block(height, (delay) => {
      const duration = 670;
      const d = v.map((a, i) => (i ? "L" : "M") + x(i) + " " + y(a)).join(" ");
      return (
        <>
          {heading.map((s, i) => (
            <g key={i}>{label(s, left, i * 21 + 16, 15, c.ink, true)}</g>
          ))}
          {ticks.map((t) => (
            <g key={t}>
              <line
                x1={start}
                x2={right}
                y1={y(t)}
                y2={y(t)}
                stroke={t === 0 ? c.muted : c.rule}
                strokeDasharray={t === 0 ? "none" : "3 4"}
              />
              {(t === 0 || Math.abs(zero - y(t)) >= 16) &&
                label(
                  String(t),
                  start - 8,
                  y(t) + 4,
                  12,
                  c.muted,
                  false,
                  "end",
                )}
            </g>
          ))}
          {p.kind === "line" && (
            <path
              d={d}
              fill="none"
              pathLength="1"
              stroke={c.accent}
              strokeWidth={2.4}
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeDasharray="1 1"
              strokeDashoffset="0"
            >
              {motion && enter("stroke-dashoffset", 1, 0, delay, duration)}
            </path>
          )}
          {v.map((a, i) => {
            const h = Math.abs(zero - y(a)),
              w = Math.min(25, step * 0.58),
              ty = Math.min(y(a), zero);
            return (
              <g key={i}>
                {p.kind === "bar" ? (
                  <rect
                    x={x(i) - w / 2}
                    y={ty}
                    width={w}
                    height={h}
                    rx={Math.min(4, h / 2)}
                    fill={a < 0 ? c.mint : c.accent}
                  >
                    {motion && enter("height", 0, h, delay, duration)}
                    {motion && a > 0 && enter("y", zero, ty, delay, duration)}
                  </rect>
                ) : (
                  <circle
                    cx={x(i)}
                    cy={y(a)}
                    r={3}
                    fill={c.paper}
                    stroke={c.accent}
                    strokeWidth={2}
                  />
                )}
                {label(
                  key ? String(i + 1) : labels[i],
                  x(i),
                  bottom + 21 + (stagger && i % 2 ? 15 : 0),
                  12,
                  c.muted,
                  false,
                  "middle",
                )}
                {!key &&
                  label(
                    String(a),
                    x(i),
                    bottom + 41,
                    13,
                    c.ink,
                    true,
                    "middle",
                  )}
              </g>
            );
          })}
        </>
      );
    });
    if (key)
      table(
        ["序号 · 项目", "数值"],
        labels.map((s, i) => [i + 1 + " · " + s, String(v[i])]),
      );
  }
  let count = 0;
  function add(n: Node, depth: number) {
    check(++count <= 128 && depth <= 8);
    switch (n.type) {
      case "Group": {
        check(
          n.children.length > 0 &&
            [
              "card",
              "section",
              "row",
              "list",
              "stack",
              "steps",
              "tabs",
              "carousel",
              "accordion",
            ].includes(n.layout),
        );
        if (n.title) para(n.title, true);
        if (["tabs", "carousel", "accordion"].includes(n.layout)) {
          check(
            Number.isInteger(n.active) &&
              n.active >= 0 &&
              n.active < n.children.length,
          );
          add(n.children[n.active], depth + 1);
        } else n.children.forEach((child) => add(child, depth + 1));
        break;
      }
      case "Text":
        check(
          ["title", "heading", "body", "strong", "muted"].includes(n.style),
        );
        para(n.text, ["heading", "title", "strong"].includes(n.style));
        break;
      case "Metrics": {
        const size = n.items.length;
        check(size > 0 && size <= 3);
        const cell = span / size;
        const items = n.items.map((m) => ({
          label: lines(m.label, cell - 8, 13),
          value: lines(m.value, cell - 8, 19, true),
        }));
        const top = 12 + Math.max(...items.map((m) => m.label.length)) * 18;
        const height =
          top + Math.max(...items.map((m) => m.value.length)) * 25 + 12;
        block(height + 18, () => (
          <>
            <rect
              x={3}
              width={width - 6}
              height={height}
              rx={14}
              fill={c.tint}
            />
            {items.map((m, i) => (
              <g key={i}>
                {m.label.map((s, j) => (
                  <g key={j}>
                    {label(
                      s,
                      left + cell * (i + 0.5),
                      24 + j * 18,
                      13,
                      c.muted,
                      false,
                      "middle",
                    )}
                  </g>
                ))}
                {m.value.map((s, j) => (
                  <g key={j}>
                    {label(
                      s,
                      left + cell * (i + 0.5),
                      top + 20 + j * 25,
                      19,
                      c.accent,
                      true,
                      "middle",
                    )}
                  </g>
                ))}
              </g>
            ))}
          </>
        ));
        break;
      }
      case "Plot":
        plot(n);
        break;
      case "Table":
        table(n.columns, n.rows);
        break;
      case "Rule":
        block(18, () => (
          <line x1={left} x2={right} y1={8} y2={8} stroke={c.rule} />
        ));
        break;
      default:
        throw Error("unsupported");
    }
  }
  tree.children.forEach((node) => add(node, 1));
  check(count > 0);
  const footer = pages.length > 1 ? 28 : 8;
  return pages.map(({ height, parts }, i) => ({
    height: height + footer,
    body: (
      <>
        <rect width={width} height={height + footer} rx={16} fill={c.paper} />
        {title.map((s, j) => (
          <g key={j}>{label(s, left, j * 27 + 29, 20, c.ink, true)}</g>
        ))}
        {parts.map((b, j) => (
          <g key={j} transform={`translate(0 ${b.y})`}>
            {b.node}
          </g>
        ))}
        {pages.length > 1 &&
          label(
            `${i + 1} / ${pages.length}`,
            right,
            height + 18,
            12,
            c.muted,
            false,
            "end",
          )}
      </>
    ),
  }));
}
export function Drawing({
  page,
  width,
  svg,
  title,
}: {
  page: ReturnType<typeof compose>[number];
  width: number;
  svg?: Ref<SVGSVGElement>;
  title: string;
}) {
  return (
    <svg
      ref={svg}
      xmlns="http://www.w3.org/2000/svg"
      width={width}
      height={page.height}
      viewBox={`0 0 ${width} ${page.height}`}
      role="img"
      aria-label={clean(title)}
      fontFamily={font}
    >
      {page.body}
    </svg>
  );
}
