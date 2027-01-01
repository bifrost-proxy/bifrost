import { useEffect, useState } from "react";
import { Alert, Card, Empty, Select, Space, Spin, Tag, Typography } from "antd";
import { useI18n } from "../../i18n";
import type { Api, Catalog } from "./model";
import styles from "./index.module.css";

type Schema = Record<
  string,
  { fields: Record<string, string>; indexes: string[] }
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
          ? "按实例查看字段与索引。读写记录请使用已授权的插件动作。"
          : "Inspect fields and indexes by instance. Read and write records through authorized actions."}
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
