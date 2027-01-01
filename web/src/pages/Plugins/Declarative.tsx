import { useId, useState } from "react";
import {
  Alert,
  Button,
  Card,
  Empty,
  Form,
  Input,
  InputNumber,
  Progress,
  Statistic,
  Switch,
  Table,
  Typography,
} from "antd";
import type { Action, View, Fields, Invoke } from "./model";
import styles from "./index.module.css";

function ActionForm({
  label,
  action,
  run,
}: {
  label: string;
  action: Action;
  run: Invoke;
}) {
  const formId = useId();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [output, setOutput] = useState("");
  const defaults = Object.fromEntries(
    Object.entries(action.example).map(([key, value]) => [
      key,
      typeof value === "object" ? JSON.stringify(value) : value,
    ]),
  );
  async function submit(fields: Fields) {
    if (busy) return;
    setBusy(true);
    setError("");
    setOutput("");
    try {
      const input = Object.fromEntries(
        Object.entries(action.input).map(([name, type]) => [
          name,
          ["object", "array"].includes(type)
            ? JSON.parse(String(fields[name]))
            : fields[name],
        ]),
      );
      const receipt = await run(action.id, input);
      setOutput(JSON.stringify(receipt.output));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }
  return (
    <Form
      name={formId}
      layout="vertical"
      initialValues={defaults}
      onFinish={submit}
    >
      <Typography.Paragraph type="secondary">
        {action.description}
      </Typography.Paragraph>
      <div className={styles.fields}>
        {Object.entries(action.input).map(([name, type]) => (
          <Form.Item
            key={name}
            name={name}
            label={name}
            rules={[{ required: true }]}
            valuePropName={type === "boolean" ? "checked" : "value"}
          >
            {type === "boolean" ? (
              <Switch />
            ) : type === "number" || type === "integer" ? (
              <InputNumber
                precision={type === "integer" ? 0 : undefined}
                style={{ width: "100%" }}
              />
            ) : (
              <Input />
            )}
          </Form.Item>
        ))}
      </div>
      <Button type="primary" htmlType="submit" loading={busy}>
        {label}
      </Button>
      {error && <Alert type="error" title={error} />}
      {output && (
        <Typography.Paragraph className={styles.result} type="secondary">
          {output}
        </Typography.Paragraph>
      )}
    </Form>
  );
}
function text(value: unknown) {
  return typeof value === "string" ? value : JSON.stringify(value);
}
export default function Declarative({
  view,
  data,
  actions,
  run,
}: {
  view: View;
  data: Fields;
  actions: Action[];
  run: Invoke;
}) {
  return (
    <div className={styles.grid}>
      {view.components.map((c, i) => {
        const value = data[c.field];
        const list = Array.isArray(value) ? value.slice(0, 200) : [];
        const action = actions.find((a) => a.id === c.action);
        const total = list.reduce((sum, v) => sum + (Number(v?.value) || 0), 0);
        return (
          <Card
            key={i}
            title={c.type === "statistic" ? null : c.label}
            className={c.type === "table" ? styles.wide : undefined}
          >
            {c.type === "statistic" && (
              <Statistic
                title={c.label}
                value={String(value)}
                styles={{ content: { fontSize: 44 } }}
              />
            )}
            {c.type === "form" && action && (
              <ActionForm label={c.label} action={action} run={run} />
            )}
            {c.type === "list" &&
              (list.length ? (
                <ul>
                  {list.map((v, j) => (
                    <li key={j}>{text(v)}</li>
                  ))}
                </ul>
              ) : (
                <Empty image={Empty.PRESENTED_IMAGE_SIMPLE} />
              ))}
            {c.type === "chart" &&
              (list.length ? (
                list.map((v, j) => (
                  <div key={j}>
                    {text(v?.label)} · {text(v?.value)}
                    <Progress
                      percent={
                        total
                          ? Math.max(
                              0,
                              Math.min(
                                100,
                                Math.round((100 * Number(v?.value)) / total),
                              ),
                            )
                          : 0
                      }
                    />
                  </div>
                ))
              ) : (
                <Empty image={Empty.PRESENTED_IMAGE_SIMPLE} />
              ))}
            {c.type === "table" && (
              <Table
                size="small"
                dataSource={list.map((row, index) => ({ key: index, row }))}
                scroll={{ x: "max-content" }}
                pagination={{ pageSize: 8, hideOnSinglePage: true }}
                columns={c.columns.map((name) => ({
                  key: name,
                  title: name,
                  render: (_, record) => text(record.row?.[name]),
                }))}
              />
            )}
          </Card>
        );
      })}
    </div>
  );
}
