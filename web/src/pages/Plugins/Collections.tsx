import { useEffect, useState } from "react";
import { Alert, Card, Empty, Select, Space, Spin, Tag, Typography } from "antd";
import { useI18n } from "../../i18n";
import type { Api, Catalog } from "./model";
import { RecordsPolicy, type Policy } from "./RecordsPolicy";
import styles from "./index.module.css";

type Schema = Record<
  string,
  {
    fields: Record<string, string>;
    indexes: string[];
    policy?: Policy;
    shared?: true;
  }
>;

export default function Collections({
  api,
  store,
}: {
  api: Api;
  store: Catalog;
}) {
  const zh = useI18n().locale === "zh-CN";
  const [selected, setSelected] = useState<string>();
  const options = store.instances.filter((i) => i.enabled);
  const active = options.find((i) => i.id === selected) ?? options[0];
  const [schemas, setSchemas] = useState<Schema>();
  const [error, setError] = useState("");
  const id = active?.id;
  useEffect(() => {
    let live = true;
    setSchemas(undefined);
    setError("");
    if (id)
      api<Schema>({ op: "records", instance: id })
        .then((data) => {
          if (live) setSchemas(data);
        })
        .catch((e) => {
          if (live) setError(String(e));
        });
    return () => {
      live = false;
    };
  }, [api, id, active?.generation]);
  if (!active)
    return (
      <Empty description={zh ? "没有已启用的实例" : "No enabled instances"} />
    );
  return (
    <Space orientation="vertical" style={{ width: "100%" }} size="middle">
      <Typography.Text type="secondary">
        {zh
          ? "成员权限按规则合并。中心管理员拥有全部权限。实例快照仍共享，请勿存放受保护数据。"
          : "Member rules combine. The center owner has full access. Keep protected data out of the shared instance snapshot."}
      </Typography.Text>
      <Select
        style={{ width: "100%" }}
        aria-label={zh ? "选择实例" : "Select instance"}
        value={id}
        onChange={setSelected}
        options={options.map((i) => ({
          value: i.id,
          label: i.space + " / " + i.id,
        }))}
      />
      {error ? (
        <Alert type="error" title={error} />
      ) : !schemas ? (
        <Spin />
      ) : !Object.keys(schemas).length ? (
        <Empty description={zh ? "没有声明集合" : "No collections declared"} />
      ) : (
        Object.entries(schemas).map(([name, def]) => (
          <Card key={name} title={name} size="small">
            <RecordsPolicy shared={def.shared} policy={def.policy} zh={zh} />
            {Object.entries(def.fields).map(([field, kind]) => (
              <div key={field} className={styles.line}>
                <Typography.Text code>{field}</Typography.Text>
                <Space wrap>
                  {def.indexes.includes(field) && (
                    <Tag color="blue">{zh ? "索引" : "Indexed"}</Tag>
                  )}
                  <Tag>{kind}</Tag>
                </Space>
              </div>
            ))}
          </Card>
        ))
      )}
    </Space>
  );
}
