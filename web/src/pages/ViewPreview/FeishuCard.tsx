import { useState } from "react";
import { Button, Pagination } from "antd";
import { Block } from "./Block";
import type { Result } from "./demo";
import styles from "./index.module.css";

type Plain = {
  tag: "plain_text";
  content: string;
  text_color?: "blue" | "grey";
  text_size?: "heading-2";
};
type Cell =
  | { tag: "div"; text: Plain }
  | {
      tag: "button";
      text: Plain;
      type: "primary" | "default";
      disabled: true;
      disabled_tips: Plain;
    };
type Table = {
  tag: "table";
  page_size: number;
  freeze_first_column: boolean;
  columns: {
    name: string;
    display_name: string;
    horizontal_align: "left" | "right";
  }[];
  rows: Record<string, string>[];
};
type Trend = {
  tag: "chart";
  chart_spec: {
    title: { text: string };
    xField: "period";
    yField: "amount";
    label: { visible: boolean };
    data: { values: { period: string; amount: number }[] };
  };
};
type Element =
  | Table
  | Trend
  | Cell
  | { tag: "markdown"; element_id: "review_state"; content: string }
  | { tag: "column_set"; columns: { weight: number; elements: Cell[] }[] };
export type Card = {
  schema: "2.0";
  header: { title: Plain };
  body: { elements: Element[] };
};

export function reviewMessage(status?: Result) {
  return status === "approved"
    ? "已同意，等待本人确认。未扣分。"
    : status === "rejected"
      ? "已拒绝，未扣分。"
      : status === "expired"
        ? "演示已过期。"
        : undefined;
}

// Project the local decision into the displayed JSON. No callbacks, mutation
// of the API response or user-supplied Markdown.
export function reviewCard(card: Card, status?: Result): Card {
  const message = reviewMessage(status);
  if (!message) return card;
  return {
    ...card,
    body: {
      elements: card.body.elements.map((el) =>
        el.tag === "markdown" && el.element_id === "review_state"
          ? { ...el, content: "**审批状态** · " + message }
          : el,
      ),
    },
  };
}

function NativeTable({ table }: { table: Table }) {
  const [page, setPage] = useState(1);
  const start = (page - 1) * table.page_size;
  return (
    <div>
      <div className={styles.scroll}>
        <table
          className={table.freeze_first_column ? styles.frozen : undefined}
        >
          <thead>
            <tr>
              {table.columns.map((c) => (
                <th key={c.name} style={{ textAlign: "left" }}>
                  {c.display_name}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {table.rows.slice(start, start + table.page_size).map((row, i) => (
              <tr key={i}>
                {table.columns.map((c) => (
                  <td
                    key={c.name}
                    title={row[c.name]}
                    style={{ textAlign: c.horizontal_align }}
                  >
                    {row[c.name]}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <Pagination
        align="center"
        size="small"
        simple={{ readOnly: true }}
        current={page}
        onChange={setPage}
        hideOnSinglePage
        showSizeChanger={false}
        total={table.rows.length}
        pageSize={table.page_size}
      />
    </div>
  );
}

function CellView({ item }: { item: Cell }) {
  if (item.tag === "button")
    return (
      <Button
        block
        type={item.type}
        disabled
        title={item.disabled_tips.content}
      >
        {item.text.content}
      </Button>
    );
  const { text } = item;
  return (
    <div
      style={{
        color:
          text.text_color === "blue"
            ? "var(--accent)"
            : text.text_color === "grey"
              ? "var(--muted)"
              : undefined,
        fontSize: text.text_size === "heading-2" ? 20 : undefined,
      }}
    >
      {text.content}
    </div>
  );
}

// The API emits one known VChart line spec. Reuse ECharts only for
// drawing the values. Never execute or spread chart JSON as options.
export function trendData(spec: Trend["chart_spec"]) {
  const labels = spec.data.values.map((v) => v[spec.xField]);
  const values = spec.data.values.map((v) => v[spec.yField]);
  const ticks = labels.map((label, i) => {
    const chars = Array.from(label);
    if (
      labels.length > 6 &&
      ![0, Math.floor(labels.length / 2), labels.length - 1].includes(i)
    )
      return "";
    if (chars.length <= 5) return label;
    return (
      chars.slice(0, 4).join("") +
      "\n" +
      (chars.length > 8
        ? chars.slice(4, 7).join("") + "…"
        : chars.slice(4).join(""))
    );
  });
  return {
    part: { type: "Chart" as const, title: spec.title.text, labels, values },
    ticks,
  };
}

function CardPart({ item }: { item: Element }) {
  switch (item.tag) {
    case "table":
      return <NativeTable table={item} />;
    case "chart":
      return (
        <Block
          {...trendData(item.chart_spec)}
          lineOnly
          showValues={item.chart_spec.label.visible}
        />
      );
    case "column_set":
      return (
        <div className={styles.columns}>
          {item.columns.map((col, i) => (
            <div key={i} style={{ flex: col.weight }}>
              {col.elements.map((cell, j) => (
                <CellView key={j} item={cell} />
              ))}
            </div>
          ))}
        </div>
      );
    case "markdown": {
      const prefix = "**审批状态**";
      return item.content.startsWith(prefix) ? (
        <span>
          <strong>审批状态</strong>
          {item.content.slice(prefix.length)}
        </span>
      ) : (
        <span>{item.content}</span>
      );
    }
    case "div":
    case "button":
      return <CellView item={item} />;
  }
}

export function FeishuCard({ card }: { card: Card }) {
  return (
    <article className={styles.card}>
      <h3>{card.header.title.content}</h3>
      <div className={styles.cardBody}>
        {card.body.elements.map((item, i) => (
          <CardPart key={i} item={item} />
        ))}
      </div>
    </article>
  );
}
