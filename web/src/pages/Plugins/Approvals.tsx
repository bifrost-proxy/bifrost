import { useRef, useState } from "react";
import {
  Alert,
  Button,
  Card,
  Drawer,
  Empty,
  Input,
  Modal,
  Select,
  Space,
  Tag,
  Typography,
} from "antd";
import { AuditOutlined } from "@ant-design/icons";

import {
  nonce,
  type Api,
  type Detail,
  type Fields,
  type Instance,
  type Invoke,
} from "./model";
import { requestApproval, type Ticket } from "./approval";

const labels: Record<string, string> = {
  pending: "待审批",
  approved: "待执行",
  rejected: "已驳回",
  cancelled: "已取消",
  expired: "已过期",
  stale: "需重新申请",
  executed: "已执行",
  compensated: "已补偿",
  approve: "批准",
  reject: "驳回",
  cancel: "取消申请",
  execute: "执行",
  undo: "追加补偿",
};

function Data({ value }: { value: Fields }) {
  return (
    <pre
      style={{
        whiteSpace: "pre-wrap",
        overflowWrap: "anywhere",
        maxHeight: 180,
        overflow: "auto",
      }}
    >
      {JSON.stringify(value, null, 2)}
    </pre>
  );
}

export function useApprovals(
  api: Api,
  item: Instance,
  detail: Detail | undefined,
  refresh: () => void,
  locale: string,
  standalone = false,
) {
  const zh = locale === "zh-CN";
  const label = (s: string) =>
    zh
      ? (labels[s] ?? s)
      : s === "undo"
        ? "Compensate"
        : s[0].toUpperCase() + s.slice(1);
  const [modal, holder] = Modal.useModal();
  const [open, setOpen] = useState(false);
  const [tickets, setTickets] = useState<Ticket[]>([]);
  const [more, setMore] = useState(false);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [selected, setSelected] = useState("");
  const [input, setInput] = useState("");
  const active = useRef(false);
  const rules = detail?.approvals ?? [];
  const actions =
    detail?.actions.filter((a) =>
      rules.some((r) => r.action === a.id && r.can_request),
    ) ?? [];
  const command = (command: string, params: Fields = {}) => ({
    op: "approval",
    instance: item.id,
    command,
    ...params,
  });

  async function load(before?: string) {
    const values = await api<Ticket[]>(command("list", { before }));
    setTickets((old) => (before ? [...old, ...values] : values));
    setMore(values.length === 50);
  }
  async function update(task: () => Promise<void>) {
    if (active.current) return;
    active.current = true;
    setBusy(true);
    setError("");
    try {
      await task();
    } catch (e) {
      setError(String(e));
    } finally {
      active.current = false;
      setBusy(false);
    }
  }
  const request: Invoke = async (action, fields) => {
    const receipt = await requestApproval(
      api,
      item,
      action,
      fields,
      nonce(),
      async (quote) =>
        await modal.confirm({
          title: zh ? "确认提交审批" : "Confirm approval request",
          okText: zh ? "提交申请" : "Submit request",
          cancelText: zh ? "取消" : "Cancel",
          autoFocusButton: "cancel",
          content: (
            <div style={{ overflowWrap: "anywhere" }}>
              <strong>
                {item.id} / {quote.action} · v{quote.revision}
              </strong>
              <Data value={fields} />
              {zh ? "试算结果（尚未执行）" : "Preview (no changes yet)"}
              <Data value={quote.output} />
              {quote.external && (
                <Alert
                  type="warning"
                  title={
                    zh
                      ? "含异步任务，执行后不可撤销"
                      : "Contains jobs. Cannot be undone."
                  }
                />
              )}
              {zh
                ? "提交后，审批人可查看申请参数。批准后请回到业务审批执行。"
                : "Reviewers can see the submitted input. Return to Approvals to execute after approval."}
            </div>
          ),
        }),
    );
    if (!receipt) throw Error(zh ? "已取消" : "Cancelled");
    setOpen(true);
    setError("");
    try {
      await load();
    } catch (e) {
      setError(String(e));
    }
    return receipt;
  };
  const panel = rules.length > 0 && (
    <>
      {holder}
      <Button
        icon={<AuditOutlined />}
        onClick={() => {
          setOpen(true);
          void update(() => load());
        }}
      >
        {zh ? "业务审批" : "Approvals"}
      </Button>
      <Drawer
        open={open}
        onClose={() => setOpen(false)}
        title={zh ? "业务审批" : "Approvals"}
        extra={
          <Button disabled={busy} onClick={() => void update(() => load())}>
            {zh ? "刷新" : "Refresh"}
          </Button>
        }
      >
        <Space
          orientation="vertical"
          size="middle"
          style={{ width: "100%", overflowWrap: "anywhere" }}
        >
          {error && <Alert type="error" title={error} />}
          {!standalone && actions.length > 0 && (
            <Card size="small" title={zh ? "发起申请" : "New request"}>
              <Space orientation="vertical" style={{ width: "100%" }}>
                <Select
                  style={{ width: "100%" }}
                  placeholder={zh ? "选择动作" : "Choose an action"}
                  value={selected || undefined}
                  options={actions.map((a) => ({
                    value: a.id,
                    label: a.id + " · " + a.description,
                  }))}
                  onChange={(id) => {
                    setSelected(id);
                    setInput(
                      JSON.stringify(
                        actions.find((a) => a.id === id)?.example,
                        null,
                        2,
                      ),
                    );
                  }}
                />
                {selected && (
                  <>
                    <Input.TextArea
                      aria-label="JSON"
                      rows={4}
                      value={input}
                      onChange={(e) => setInput(e.target.value)}
                    />
                    <Button
                      type="primary"
                      disabled={busy}
                      onClick={() =>
                        void update(async () => {
                          await request(selected, JSON.parse(input));
                        })
                      }
                    >
                      {zh ? "试算" : "Preview"}
                    </Button>
                  </>
                )}
              </Space>
            </Card>
          )}
          {!busy && !tickets.length && (
            <Empty description={zh ? "暂无申请" : "No requests"} />
          )}
          {tickets.map((t) => (
            <Card
              key={t.id}
              size="small"
              title={t.action}
              extra={
                <Tag color={t.can_review || t.can_execute ? "blue" : undefined}>
                  {label(t.status)}
                </Tag>
              }
            >
              <Typography.Text type="secondary" copyable={{ text: t.id }}>
                {t.id.slice(0, 12)} · v{t.revision}
              </Typography.Text>
              {t.member && (
                <div>
                  {zh ? "申请人" : "Applicant"}{" "}
                  <Typography.Text copyable={{ text: t.member }}>
                    {t.member.slice(0, 12)}
                  </Typography.Text>
                </div>
              )}
              {t.input && <Data value={t.input} />}
              {["pending", "approved"].includes(t.status) && (
                <p>
                  {zh ? "有效期至 " : "Expires "}
                  {new Date(t.expires * 1000).toLocaleString()}
                </p>
              )}
              {t.external && (
                <p>
                  {zh
                    ? "含异步任务，不可撤销"
                    : "Contains jobs. Cannot be undone."}
                </p>
              )}
              <Space wrap>
                {[
                  ...(t.can_review ? ["approve", "reject"] : []),
                  ...(t.can_cancel ? ["cancel"] : []),
                  ...(t.can_execute ? ["execute"] : []),
                  ...(t.can_undo ? ["undo"] : []),
                ].map((cmd) => (
                  <Button
                    key={cmd}
                    disabled={busy}
                    type={
                      cmd === "execute" || cmd === "approve"
                        ? "primary"
                        : "default"
                    }
                    onClick={() =>
                      void update(async () => {
                        if (
                          !(await modal.confirm({
                            title: label(cmd) + " · " + t.action,
                            content: (
                              <>
                                <p>
                                  {item.id} / {t.id.slice(0, 12)}
                                </p>
                                {t.input && <Data value={t.input} />}
                              </>
                            ),
                            okText: label(cmd),
                            cancelText: zh ? "返回" : "Back",
                            autoFocusButton: "cancel",
                          }))
                        )
                          return;
                        await api(command(cmd, { id: t.id }));
                        refresh();
                        await load();
                      })
                    }
                  >
                    {label(cmd)}
                  </Button>
                ))}
              </Space>
            </Card>
          ))}
          {more && (
            <Button
              disabled={busy}
              onClick={() =>
                void update(() => load(tickets[tickets.length - 1]?.id))
              }
            >
              {zh ? "更多" : "More"}
            </Button>
          )}
        </Space>
      </Drawer>
    </>
  );
  return { panel, request };
}
