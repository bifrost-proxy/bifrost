import { useState } from "react";
import { Button, Divider, Drawer, Space, Tag, Typography } from "antd";
import { IdcardOutlined } from "@ant-design/icons";
import { useI18n } from "../../i18n";
import type { Detail } from "./model";

export default function MemberAccess({ detail }: { detail: Detail }) {
  const [open, setOpen] = useState(false);
  const zh = useI18n().locale === "zh-CN";
  if (!detail.member) return null;
  const none = zh ? "无" : "None";
  const title = zh ? "我的权限" : "My access";
  return (
    <>
      <Button
        icon={<IdcardOutlined aria-hidden />}
        onClick={() => setOpen(true)}
      >
        {title}
      </Button>
      <Drawer
        title={title}
        open={open}
        onClose={() => setOpen(false)}
        destroyOnHidden
      >
        <Typography.Text strong>
          {zh ? "本实例成员标识" : "Your ID in this instance"}
        </Typography.Text>
        <Typography.Paragraph copyable style={{ overflowWrap: "anywhere" }}>
          {detail.member}
        </Typography.Paragraph>
        <Typography.Paragraph type="secondary">
          {zh
            ? "仅在此实例内核对身份或指定操作对象时使用。切勿分享登录凭据。"
            : "Use this ID to check your identity or select a recipient here. Keep your login token private."}
        </Typography.Paragraph>
        {Object.entries(detail.record_access ?? {}).map(([name, scopes]) => (
          <section key={name} style={{ overflowWrap: "anywhere" }}>
            <Typography.Title level={5}>
              {zh ? "集合访问范围" : "Record access"} · {name}
            </Typography.Title>
            {(["own", "all"] as const).map((scope) => {
              const rights = scopes[scope];
              return (
                <Typography.Paragraph key={scope}>
                  <Tag>
                    {scope === "own"
                      ? zh
                        ? "本人记录"
                        : "Own rows"
                      : zh
                        ? "全部记录"
                        : "All rows"}
                  </Tag>
                  {rights.remove && (
                    <Tag color="red">{zh ? "可删除" : "May remove"}</Tag>
                  )}
                  <br />
                  {zh ? "可读字段" : "Read fields"} ·{" "}
                  {rights.read.join(", ") || none}
                  <br />
                  {zh ? "可写字段" : "Write fields"} ·{" "}
                  {rights.write.join(", ") || none}
                </Typography.Paragraph>
              );
            })}
          </section>
        ))}
        <Divider />
        <Typography.Title level={5}>
          {zh ? "已授权动作" : "Granted actions"}
        </Typography.Title>
        <Typography.Paragraph type="secondary">
          {zh
            ? "字段权限仅对授权动作内部生效。部分写操作需要独立审批。"
            : "Field access applies only within granted actions. Some writes require independent approval."}
        </Typography.Paragraph>
        {detail.actions.map((a) => (
          <div key={a.id} style={{ overflowWrap: "anywhere" }}>
            <Space wrap>
              <Typography.Text code>{a.id}</Typography.Text>
              {a.permission && <Tag>{a.permission}</Tag>}
              <Tag color={a.mode === "read" ? "cyan" : "gold"}>
                {zh ? (a.mode === "read" ? "读取" : "写入") : a.mode}
              </Tag>
            </Space>
            <Typography.Paragraph>{a.description}</Typography.Paragraph>
          </div>
        ))}
      </Drawer>
    </>
  );
}
