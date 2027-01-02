import { useState } from "react";
import { Button, Drawer, Select, Space, Tag, Typography } from "antd";
import registry from "../../../../crates/bifrost-admin/src/plugins/components.json";

const labels: Record<string, string> = {
  web: "Web",
  wechat: "微信 PNG",
  feishu: "飞书卡片",
  svg: "SVG",
  text: "文字",
};
const support: Record<string, string> = {
  native: "原生",
  conditional: "有条件",
  fallback: "文字降级",
  unsupported: "不支持",
};

export default function ComponentGuide({ zh }: { zh: boolean }) {
  const [open, show] = useState(false);
  const [name, choose] = useState("Table");
  const item = registry.components.find((r) => r.name === name)!;
  return (
    <>
      <Button size="small" onClick={() => show(true)}>
        {zh ? "组件能力" : "Components"}
      </Button>
      <Drawer
        open={open}
        onClose={() => show(false)}
        title={(zh ? "组件能力" : "Components") + " · v" + registry.version}
        size={440}
      >
        <Space orientation="vertical" style={{ width: "100%" }}>
          <Select
            aria-label={zh ? "组件" : "Component"}
            style={{ width: "100%" }}
            value={name}
            onChange={choose}
            options={registry.components.map((r) => ({
              value: r.name,
              label: r.surface + " / " + r.name,
            }))}
          />
          <Typography.Text type="secondary">
            {zh
              ? "仅供开发参考。实际输出取决于服务端授权、字体和通道限制。"
              : "Preview only. Authorization, fonts and channel limits apply."}
          </Typography.Text>
          {Object.entries(item.support).map(([key, value]) => (
            <div key={key}>
              <Tag>{zh ? labels[key] : key}</Tag>
              {zh ? support[value] : value}
              <Typography.Paragraph
                type="secondary"
                style={{ marginBottom: 0 }}
              >
                {value !== "unsupported" &&
                  (zh ? registry.limitsZh : registry.limits)[
                    key as keyof typeof item.support
                  ]}
                {key === "svg" && item.svg && " · " + item.svg.join(", ")}
                {key === "feishu" &&
                  item.feishu &&
                  " · " + item.feishu.join(", ")}
                {key === "wechat" &&
                  item.wechatFallback &&
                  (zh ? " · 转文字 " : " · Text for ") +
                    item.wechatFallback.join(", ")}
              </Typography.Paragraph>
            </div>
          ))}
          <Typography.Text>{zh ? item.limitsZh : item.limits}</Typography.Text>
          <Typography.Paragraph style={{ overflowWrap: "anywhere" }}>
            {Object.entries(item.params)
              .map(([k, v]) => k + " · " + v)
              .join(" / ")}
          </Typography.Paragraph>
          {"values" in item && (
            <Typography.Paragraph>
              {Object.entries(item.values ?? {})
                .map(([key, list]) => key + " · " + list.join(", "))
                .join(" / ")}
            </Typography.Paragraph>
          )}
          <Typography.Paragraph
            copyable={{ text: JSON.stringify(item.example, null, 2) }}
          >
            <pre style={{ whiteSpace: "pre-wrap", overflowWrap: "anywhere" }}>
              {JSON.stringify(item.example, null, 2)}
            </pre>
          </Typography.Paragraph>
        </Space>
      </Drawer>
    </>
  );
}
