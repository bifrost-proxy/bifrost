import { Space, Tag, Typography } from "antd";

export type Policy = {
  owner: string;
  rules: {
    permission: string;
    scope: "own" | "all";
    read: string[];
    write: string[];
    remove: boolean;
  }[];
};

export function RecordsPolicy({
  shared,
  policy,
  zh,
}: {
  shared?: true;
  policy?: Policy;
  zh: boolean;
}) {
  if (shared === true && policy === undefined)
    return (
      <Tag>
        {zh
          ? "共享集合 · 按动作授权"
          : "Shared collection · Action permissions"}
      </Tag>
    );
  if (!policy || shared !== undefined)
    return (
      <Tag color="error">
        {zh ? "集合授权声明无效" : "Invalid collection scope"}
      </Tag>
    );
  const none = zh ? "无" : "None";
  return (
    <Space
      orientation="vertical"
      style={{ width: "100%", overflowWrap: "anywhere" }}
    >
      <div>
        <Tag color="blue">{zh ? "默认拒绝" : "Deny by default"}</Tag>
        {zh ? "归属字段" : "Owner field"}{" "}
        <Typography.Text code>{policy.owner}</Typography.Text>
      </div>
      {!policy.rules.length && (
        <Typography.Text>
          {zh ? "仅中心管理员可访问" : "Center owner only"}
        </Typography.Text>
      )}
      {policy.rules.map((rule, index) => (
        <div key={index}>
          <Tag>{rule.permission}</Tag>
          <Typography.Text strong>
            {rule.scope === "own"
              ? zh
                ? "本人记录"
                : "Own rows"
              : zh
                ? "全部记录"
                : "All rows"}
          </Typography.Text>
          {rule.remove && (
            <Tag color="orange">{zh ? "允许删除" : "Can delete"}</Tag>
          )}
          <div>
            {zh ? "可读" : "Read"} · {rule.read.join(", ") || none}
          </div>
          <div>
            {zh ? "可写" : "Write"} · {rule.write.join(", ") || none}
          </div>
        </div>
      ))}
    </Space>
  );
}
