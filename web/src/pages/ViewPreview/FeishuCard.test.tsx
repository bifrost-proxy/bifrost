// @vitest-environment node
import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import {
  FeishuCard,
  reviewCard,
  reviewMessage,
  trendData,
  type Card,
} from "./FeishuCard";

describe("Card JSON 2.0 projection", () => {
  it("uses signed VChart fields and fits three long category labels", () => {
    const label = "傍晚集中用水时段";
    const values = [-999999, 0, 999999];
    const { ticks, part } = trendData({
      title: { text: "电量" },
      xField: "period",
      yField: "amount",
      label: { visible: true },
      data: { values: values.map((amount) => ({ amount, period: label })) },
    });
    expect(part.values).toEqual(values);
    expect(ticks).toEqual(Array(3).fill("傍晚集中\n用水时段"));
    expect(part.labels[0]).toEqual(label);
  });
  it("keeps order, escapes text, respects table keys and limits to the first page", () => {
    const card: Card = {
      schema: "2.0",
      header: { title: { tag: "plain_text", content: "Title" } },
      body: {
        elements: [
          {
            tag: "table",
            freeze_first_column: true,
            page_size: 1,
            columns: [
              { name: "c0", display_name: "数值", horizontal_align: "right" },
            ],
            rows: [{ c0: "<b>literal</b>" }, { c0: "next page" }],
          },
          {
            tag: "column_set",
            columns: [
              {
                weight: 1,
                elements: [
                  { tag: "div", text: { tag: "plain_text", content: "value" } },
                ],
              },
            ],
          },
        ],
      },
    };
    const html = renderToStaticMarkup(<FeishuCard card={card} />);
    expect(html).toContain("&lt;b&gt;literal&lt;/b&gt;");
    expect(html).not.toContain("next page");
    expect(html.indexOf("literal")).toBeLessThan(html.lastIndexOf("value"));
  });
  it("projects the trusted state into a copy while preserving pending JSON", () => {
    const card: Card = {
      schema: "2.0",
      header: { title: { tag: "plain_text", content: "A12" } },
      body: {
        elements: [
          { tag: "markdown", element_id: "review_state", content: "pending" },
        ],
      },
    };
    expect(JSON.stringify(reviewCard(card, "approved"))).toContain(
      "等待本人确认",
    );
    expect(JSON.stringify(reviewCard(card, "expired"))).toContain("已过期");
    expect(JSON.stringify(reviewCard(card, "rejected"))).toContain("已拒绝");
    expect(reviewCard(card, "forbidden")).toBe(card);
    expect(reviewMessage("approved")).toContain("等待本人确认");
    expect(reviewMessage("expired")).toContain("过期");
    expect(reviewMessage("forbidden")).toBeUndefined();
    expect(JSON.stringify(card)).toContain("pending");
  });
});
