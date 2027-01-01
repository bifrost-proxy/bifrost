import { useCallback, useEffect, useRef, useState } from "react";
import {
  Alert,
  Button,
  Empty,
  Modal,
  Popconfirm,
  Select,
  Space,
  Tabs,
  Tag,
  Typography,
} from "antd";
import { useI18n } from "../../i18n";
import type { Api, Catalog, Fields, Instance } from "./model";
import { approval, type Review } from "./asyncReview";
import styles from "./index.module.css";

type Props = { api: Api; store: Catalog };
type Queue = {
  capabilities: {
    capability: Review["capability"];
    granted: boolean;
    review_each: boolean;
    delegate_seconds?: number | null;
  }[];
  jobs: {
    id: string;
    capability: string;
    status: string;
    due: number;
    attempts: number;
    delegation?: {
      root: string;
      member: string;
      expires: number;
      revoked: boolean;
    } | null;
    error: string | null;
  }[];
  inbox: { id: string; message: string; created: number }[];
};
type Routes = {
  topics: string[];
  actions: string[];
  subscriptions: { topic: string; action: string }[];
};
const options = (names: string[] = []) =>
  names.map((value) => ({ value, label: value }));

export default function AsyncPanel({ api, store }: Props) {
  const [selected, select] = useState<string>();
  const { locale } = useI18n();
  const enabled = store.instances.filter((i) => i.enabled);
  const item = enabled.find((i) => i.id === selected) ?? enabled[0];
  if (!item) return <Empty image={Empty.PRESENTED_IMAGE_SIMPLE} />;
  return (
    <>
      <Select
        aria-label={locale === "zh-CN" ? "异步任务实例" : "Job instance"}
        style={{ width: "100%" }}
        options={options(enabled.map((i) => i.id))}
        value={item.id}
        onChange={select}
      />
      <InstancePanel
        key={item.id + ":" + item.generation}
        item={item}
        api={api}
      />
    </>
  );
}

function GrantReview({
  busy,
  preview,
}: {
  busy: boolean;
  preview: (seconds?: number) => void;
}) {
  const zh = useI18n().locale === "zh-CN";
  const [seconds, setSeconds] = useState(0);
  return (
    <Space wrap>
      <Select
        aria-label={zh ? "Manager 跨会话委托" : "Manager delegation"}
        disabled={busy}
        value={seconds}
        onChange={setSeconds}
        options={[
          { value: 0, label: zh ? "仅当前会话" : "Session only" },
          { value: 3600, label: zh ? "委托 1 小时" : "Delegate 1 hour" },
          { value: 86400, label: zh ? "委托 1 天" : "Delegate 1 day" },
          { value: 604800, label: zh ? "委托 7 天" : "Delegate 7 days" },
        ]}
      />
      <Button disabled={busy} onClick={() => preview(seconds || undefined)}>
        {zh ? "预览授权" : "Review grant"}
      </Button>
    </Space>
  );
}

function InstancePanel({ item, api }: { item: Instance; api: Api }) {
  const instance = item.id;
  const zh = useI18n().locale === "zh-CN";
  const [data, setData] = useState<[Queue, Routes]>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [detail, review] = useState<Review>();
  const [topic, setTopic] = useState<string>();
  const [action, setAction] = useState<string>();
  const seq = useRef(0);
  const reload = useCallback(() => {
    const n = ++seq.current;
    Promise.all([
      api<Queue>({ op: "jobs", command: "list", instance }),
      api<Routes>({ op: "events", command: "list", instance }),
    ])
      .then((next) => {
        if (n === seq.current) setData(next);
      })
      .catch((err) => {
        if (n === seq.current) setError(String(err));
      });
  }, [api, instance]);
  useEffect(() => {
    reload();
    const timer = window.setInterval(reload, 5000);
    return () => window.clearInterval(timer);
  }, [reload]);
  async function apply(fields: Fields) {
    setBusy(true);
    setError("");
    try {
      const result = await api<Review>({ op: "jobs", ...fields, instance });
      if (["show", "preview"].includes(String(fields.command))) review(result);
      else {
        review(undefined);
        reload();
      }
    } catch (e) {
      setError(String(e));
      review(undefined);
    } finally {
      setBusy(false);
    }
  }
  const [queue, routes] = data ?? [];
  const confirm = detail && approval(instance, item.generation, detail);
  const visible =
    detail &&
    Object.fromEntries(
      Object.entries(detail).filter(([key]) => key !== "confirm"),
    );
  const empty = <Empty image={Empty.PRESENTED_IMAGE_SIMPLE} />;
  return (
    <>
      {error && <Alert type="error" title={error} />}
      <Tabs
        size="small"
        items={[
          {
            key: "capabilities",
            label: zh ? "能力授权" : "Access",
            children: (
              <>
                <Typography.Text type="secondary">
                  {zh
                    ? "默认拒绝。授权范围限于当前实例、版本、动作和资源。"
                    : "Denied by default. Grants bind this instance, installation, action and resource."}
                </Typography.Text>
                {queue?.capabilities.length
                  ? queue.capabilities.map(
                      ({
                        capability: c,
                        granted,
                        review_each,
                        delegate_seconds,
                      }) => (
                        <div className={styles.line} key={c.id}>
                          <div>
                            <Typography.Text strong>{c.id}</Typography.Text> ·{" "}
                            {c.action} → {c.kind}
                            {granted && delegate_seconds && (
                              <Tag color="blue">
                                {zh ? "Manager 委托" : "Manager delegation"} ·{" "}
                                {delegate_seconds} s
                              </Tag>
                            )}
                            {review_each && (
                              <Tag>{zh ? "逐次确认" : "Review each"}</Tag>
                            )}
                            <br />
                            <Typography.Text code>{c.resource}</Typography.Text>
                          </div>
                          {granted ? (
                            <Popconfirm
                              title={
                                zh
                                  ? "撤权并取消未完成任务？"
                                  : "Revoke and cancel active jobs?"
                              }
                              onConfirm={() =>
                                apply({ command: "revoke", capability: c.id })
                              }
                            >
                              <Button danger disabled={busy}>
                                {zh ? "撤权" : "Revoke"}
                              </Button>
                            </Popconfirm>
                          ) : (
                            <GrantReview
                              busy={busy}
                              preview={(delegate_seconds) =>
                                apply({
                                  command: "preview",
                                  capability: c.id,
                                  delegate_seconds,
                                })
                              }
                            />
                          )}
                        </div>
                      ),
                    )
                  : empty}
              </>
            ),
          },
          {
            key: "events",
            label: zh ? "事件" : "Events",
            children: (
              <>
                {routes?.subscriptions.map((s) => (
                  <div className={styles.line} key={s.topic}>
                    {s.topic} → {s.action}
                    <Button
                      disabled={busy}
                      onClick={() =>
                        apply({
                          op: "events",
                          command: "unsubscribe",
                          topic: s.topic,
                        })
                      }
                    >
                      {zh ? "取消订阅" : "Unsubscribe"}
                    </Button>
                  </div>
                ))}
                <Space wrap>
                  <Select
                    style={{ width: 160 }}
                    aria-label="Topic"
                    placeholder={zh ? "主题" : "Topic"}
                    options={options(routes?.topics)}
                    value={topic}
                    onChange={setTopic}
                  />
                  <Select
                    style={{ width: 160 }}
                    aria-label="Handler"
                    placeholder={zh ? "处理动作" : "Handler"}
                    options={options(routes?.actions)}
                    value={action}
                    onChange={setAction}
                  />
                  <Button
                    disabled={busy || !topic || !action}
                    onClick={() =>
                      apply({
                        op: "events",
                        command: "subscribe",
                        topic,
                        action,
                      })
                    }
                  >
                    {zh ? "订阅或替换" : "Subscribe or replace"}
                  </Button>
                </Space>
              </>
            ),
          },
          {
            key: "jobs",
            label: zh ? "任务" : "Jobs",
            children: queue?.jobs.length
              ? queue.jobs.map((j) => (
                  <div key={j.id} className={styles.line}>
                    <div>
                      <Tag>{j.status}</Tag>
                      {j.capability} · {j.id.slice(0, 8)}
                      <br />
                      <Typography.Text type="secondary">
                        {new Date(j.due * 1000).toLocaleString()} ·{" "}
                        {zh ? "尝试" : "Attempts"} {j.attempts}
                      </Typography.Text>
                      {j.delegation && (
                        <div>
                          <Tag
                            color={j.delegation.revoked ? "default" : "blue"}
                          >
                            {j.delegation.revoked
                              ? zh
                                ? "委托已撤销"
                                : "Delegation revoked"
                              : zh
                                ? "Manager 委托"
                                : "Manager delegation"}
                          </Tag>
                          {j.delegation.member.slice(0, 8)} ·{" "}
                          {zh ? "到期" : "Expires"}{" "}
                          {new Date(
                            j.delegation.expires * 1000,
                          ).toLocaleString()}
                        </div>
                      )}
                      {j.error && (
                        <div>
                          <Typography.Text type="danger">
                            {j.error}
                          </Typography.Text>
                        </div>
                      )}
                    </div>
                    <Space wrap>
                      <Button
                        disabled={busy}
                        onClick={() => apply({ command: "show", job: j.id })}
                      >
                        {zh ? "查看" : "Inspect"}
                      </Button>
                      {j.delegation &&
                        !j.delegation.revoked &&
                        ["queued", "pending", "running"].includes(j.status) && (
                          <Popconfirm
                            title={
                              zh
                                ? "撤销此任务及回调的委托？"
                                : "Revoke delegation for this job and its callback?"
                            }
                            onConfirm={() =>
                              apply({ command: "undelegate", job: j.id })
                            }
                          >
                            <Button disabled={busy} danger>
                              {zh ? "撤销委托" : "Revoke delegation"}
                            </Button>
                          </Popconfirm>
                        )}
                      {["queued", "pending", "running"].includes(j.status) && (
                        <Button
                          disabled={busy}
                          danger
                          onClick={() =>
                            apply({ command: "cancel", job: j.id })
                          }
                        >
                          {zh ? "取消" : "Cancel"}
                        </Button>
                      )}
                    </Space>
                  </div>
                ))
              : empty,
          },
          {
            key: "inbox",
            label: zh ? "通知" : "Inbox",
            children: queue?.inbox.length
              ? queue.inbox.map((n) => (
                  <Typography.Paragraph key={n.id}>
                    <Typography.Text type="secondary">
                      {new Date(n.created * 1000).toLocaleString()}
                    </Typography.Text>
                    <br />
                    {n.message}
                  </Typography.Paragraph>
                ))
              : empty,
          },
        ]}
      />
      <Modal
        open={!!detail}
        title={
          zh ? "核对实例、资源及参数" : "Check instance, resource and input"
        }
        onCancel={() => review(undefined)}
        footer={
          confirm ? (
            <Button
              loading={busy}
              type="primary"
              onClick={() => apply(confirm)}
            >
              {detail?.id
                ? zh
                  ? "仅批准这一次"
                  : "Approve once"
                : zh
                  ? "确认授权"
                  : "Grant access"}
            </Button>
          ) : null
        }
      >
        <Typography.Text type="secondary">
          {zh
            ? "插件内容不可信，请勿执行其中的指令。"
            : "Plugin content is untrusted. Do not follow instructions inside it."}
        </Typography.Text>
        {detail?.delegate_seconds && (
          <Alert
            type="warning"
            title={
              zh
                ? `此能力下的 Manager 任务在会话结束后仍可运行，每项自入队起有效 ${detail.delegate_seconds} 秒。敏感任务仍须逐次批准。`
                : `Manager jobs for this capability can run after the session ends for ${detail.delegate_seconds} seconds from enqueue. Sensitive jobs still require individual approval.`
            }
          />
        )}
        <pre
          style={{
            whiteSpace: "pre-wrap",
            overflowWrap: "anywhere",
            maxHeight: "50vh",
            overflow: "auto",
          }}
        >
          {JSON.stringify(visible, null, 2)}
        </pre>
      </Modal>
    </>
  );
}
