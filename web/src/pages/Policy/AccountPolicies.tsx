import { useEffect, useState } from "react";
import {
  App,
  Button,
  Card,
  Flex,
  Form,
  Input,
  Modal,
  Popconfirm,
  Select,
  Space,
  Table,
  Tag,
  Typography,
} from "antd";
import {
  ArrowDownOutlined,
  ArrowUpOutlined,
  DeleteOutlined,
  PlusOutlined,
} from "@ant-design/icons";
import {
  devices,
  stats,
  type AccountRule,
  type Assignment,
  type Device,
  type Observed,
  type Plan,
  type Policy,
} from "../../api/policy";
import { useI18n } from "../../i18n";
import { getApiErrorPayload } from "../../api/client";
import { classifyAttention, summarizeFetches } from "./model";
import { AttentionPill, renderRuleActions } from "./helpers";

type Kind = "plans" | "assignments" | "delivery";
const identity = (row: Plan | Assignment) =>
  "id" in row ? row.id : row.protocol + "/" + row.user;
type Draft = { id: string; plan?: string; rules: AccountRule[] };

export default function AccountPolicies({
  kind,
  doc,
  onChange,
}: {
  kind: Kind;
  doc: Policy;
  onChange: (doc: Policy) => void;
}) {
  const { locale, t } = useI18n();
  const l = (en: string, zh: string) => (locale === "zh-CN" ? zh : en);
  const { message } = App.useApp();
  const [accounts, setAccounts] = useState<Device[]>([]);
  const [listenerProtocols, setListenerProtocols] = useState<string[]>([]);
  const [observed, setObserved] = useState<Observed>();
  const [form] = Form.useForm<Draft>();
  const [editing, setEditing] = useState<number>();
  const [editingInitial, setEditingInitial] = useState<Partial<Draft>>({});
  const group = kind === "plans";
  const rows: (Plan | Assignment)[] = group
    ? (doc.plans ?? [])
    : (doc.assignments ?? []);
  const options = new Map<string, string>();
  doc.bindings.forEach((b) =>
    options.set(b.protocol + "/" + b.user, String(b.device || b.user)),
  );
  for (const a of accounts) {
    if (!a.id || (!a.managed && a.protocol !== "tuic")) continue;
    const id = a.protocol + "/" + a.id;
    if (!options.has(id))
      options.set(
        id,
        a.name || l("Startup account", "启动账号") + " · " + a.protocol,
      );
  }
  function refresh() {
    if (group) return;
    void devices()
      .then((v) => {
        setAccounts(v.rows);
        setListenerProtocols(v.listeners.map((listener) => listener.protocol));
      })
      .catch((e) => message.error(getApiErrorPayload(e).message));
    if (kind === "delivery")
      void stats()
        .then(setObserved)
        .catch((e) => message.error(getApiErrorPayload(e).message));
  }
  useEffect(refresh, [kind, group, message]);
  if (kind === "delivery") {
    const entries = observed?.fetches ?? {};
    const ids = new Set([
      ...options.keys(),
      ...(doc.assignments ?? []).map(identity),
      ...Object.keys(entries),
    ]);
    const accountByKey = new Map<string, Device>();
    for (const acc of accounts) {
      if (acc.id) accountByKey.set(`${acc.protocol}/${acc.id}`, acc);
    }
    const hasTuicListener = listenerProtocols.includes("tuic");
    const activeRev = observed?.revision ?? 0;
    return (
      <Flex vertical gap={14}>
        <Flex wrap align="center" gap={10} justify="space-between">
          <Typography.Text type="secondary">
            {l(
              "Fetches since restart. A fetch does not confirm activation. Missing records do not prove failure; partial fetches do not prove a legacy template.",
              "显示重启后收到的拉取请求，不能据此确认手机已应用。缺记录不等于失败，部分拉取不证明旧模板。",
            )}
          </Typography.Text>
          <Button onClick={refresh}>{l("Refresh", "刷新")}</Button>
        </Flex>
        <Table
          size="small"
          rowKey="id"
          scroll={{ x: 650 }}
          dataSource={Array.from(ids, (id) => {
            const summary = summarizeFetches(entries[id], activeRev);
            const acc = accountByKey.get(id);
            const binding = doc.bindings.find(
              (item) => `${item.protocol}/${item.user}` === id,
            );
            const target =
              acc?.target ??
              (binding ? String(binding.target ?? "auto") : "auto");
            const enabled = acc ? acc.enabled : target !== "deny";
            const available = acc ? acc.available : true;
            const needsTuic =
              (acc?.protocol === "wireguard" || id.startsWith("wireguard/")) &&
              !hasTuicListener;
            const attention = classifyAttention({
              enabled,
              target,
              available,
              needsTuic,
              fetches: summary,
              currentRevision: activeRev,
            });
            return {
              id,
              summary,
              attention,
            };
          })}
          expandable={{
            expandedRowRender: (row) => (
              <Space wrap>
                {Object.keys(row.summary.roles).length === 0 ? (
                  <Typography.Text type="secondary">
                    {l(
                      "No HTTP 200/304 fetch recorded since restart.",
                      "重启后尚未记录到 HTTP 200/304 拉取请求。",
                    )}
                  </Typography.Text>
                ) : (
                  Object.entries(row.summary.roles).map(([name, f]) => (
                    <Tag
                      key={name}
                      color={f.revision === activeRev ? "blue" : "red"}
                    >
                      {name} · v{f.revision} ·{" "}
                      {new Date(f.time * 1000).toLocaleString()}
                    </Tag>
                  ))
                )}
              </Space>
            ),
          }}
          columns={[
            {
              title: l("Account", "账号"),
              render: (_, r) => (
                <Typography.Text copyable={{ text: r.id }}>
                  {options.get(r.id) || r.id}
                </Typography.Text>
              ),
            },
            {
              title: l("Last fetch", "最近拉取"),
              render: (_, r) =>
                r.summary.latestTime
                  ? new Date(r.summary.latestTime * 1000).toLocaleString()
                  : "—",
            },
            {
              title: l("Revisions", "版本分布"),
              render: (_, r) =>
                r.summary.revisionKeys.length === 0
                  ? "—"
                  : r.summary.revisionKeys
                      .map((rev) => `v${rev} (${r.summary.revisions[rev]})`)
                      .join(" / "),
            },
            {
              title: l("Fetch evidence & state", "拉取证据与状态"),
              render: (_, r) => (
                <Space wrap size={6}>
                  <Tag color={r.summary.mixed ? "red" : "blue"}>
                    {r.summary.currentCount} / 15
                  </Tag>
                  <AttentionPill kind={r.attention} t={t} />
                </Space>
              ),
            },
          ]}
        />
        <Typography.Text type="secondary">
          {l(
            "SFM / sing-box has no apply receipt, so 15/15 stays unconfirmed. Expand an account for per-feed revisions and timestamps.",
            "SFM / sing-box 无应用回执，拉满 15/15 仍标记为生效未确认。展开账号可查看各份规则的版本和时间。",
          )}
        </Typography.Text>
      </Flex>
    );
  }
  function open(i: number) {
    const row = rows[i];
    setEditingInitial({
      id: row ? identity(row) : undefined,
      plan: row && "plan" in row ? (row.plan ?? undefined) : undefined,
      rules: row ? structuredClone(row.rules) : [],
    });
    setEditing(i);
  }
  function save(values: Draft) {
    if (editing === undefined) return;
    const rules = values.rules ?? [];
    if (group) {
      const plans = [...(doc.plans ?? [])];
      plans[editing] = { id: values.id, rules };
      onChange({ ...doc, plans });
    } else {
      const [protocol, user] = values.id.split("/");
      const assignments = [...(doc.assignments ?? [])];
      assignments[editing] = {
        protocol,
        user,
        plan: values.plan ?? null,
        rules,
      };
      onChange({ ...doc, assignments });
    }
    setEditing(undefined);
  }
  const text = group
    ? l("Shared plan", "共享方案")
    : l("Account policy", "账号策略");
  const onOff = (yes: string, no: string) => [
    { label: yes, value: true },
    { label: no, value: false },
  ];
  const inherit = l("Inherit", "继承");
  return (
    <Flex vertical gap={14}>
      <Flex align="center" justify="space-between" gap={12} wrap>
        <Typography.Text type="secondary" style={{ flex: "1 1 320px" }}>
          {l(
            "First match per field. Account rules precede the shared plan, then shared routes. Requires the 15-feed profile.",
            "每项按顺序首次匹配，账号规则优先于共享方案，其次沿用全局路由。需使用 15 份规则的新版配置。",
          )}
        </Typography.Text>
        <Button icon={<PlusOutlined />} onClick={() => open(rows.length)}>
          {l("Add", "新增")}
        </Button>
      </Flex>
      <Table<Plan | Assignment>
        rowKey={identity}
        size="small"
        scroll={{ x: 540 }}
        dataSource={rows}
        expandable={{
          expandedRowRender: (r) => (
            <Flex vertical gap={8}>
              {r.rules.length === 0 ? (
                <Typography.Text type="secondary">
                  {l("No rules", "暂无规则")}
                </Typography.Text>
              ) : (
                r.rules.map((rule, idx) => (
                  <div key={`${rule.pattern}-${idx}`}>
                    <code className="policy-mono">{rule.pattern}</code> ·{" "}
                    {renderRuleActions(rule, t)}
                  </div>
                ))
              )}
              <details className="policy-fold">
                <summary>{l("Raw JSON", "原始 JSON")}</summary>
                <pre style={{ whiteSpace: "pre-wrap" }}>
                  {JSON.stringify(r.rules, null, 2)}
                </pre>
              </details>
            </Flex>
          ),
        }}
        columns={[
          {
            title: text,
            render: (_, r) => (
              <Typography.Text copyable={{ text: identity(r) }}>
                {group ? identity(r) : options.get(identity(r)) || identity(r)}
              </Typography.Text>
            ),
          },
          {
            title: group
              ? l("Accounts", "关联账号")
              : l("Shared plan", "共享方案"),
            render: (_, r) =>
              "id" in r
                ? (doc.assignments?.filter((a) => a.plan === r.id).length ?? 0)
                : r.plan || "—",
          },
          { title: l("Rules", "规则数"), render: (_, r) => r.rules.length },
          {
            title: l("Actions", "操作"),
            render: (_, r) => (
              <Space>
                <Button size="small" onClick={() => open(rows.indexOf(r))}>
                  {l("Edit", "编辑")}
                </Button>
                <Popconfirm
                  title={l("Remove from draft?", "从草稿移除？")}
                  onConfirm={() =>
                    onChange(
                      group
                        ? { ...doc, plans: doc.plans?.filter((p) => p !== r) }
                        : {
                            ...doc,
                            assignments: doc.assignments?.filter(
                              (a) => a !== r,
                            ),
                          },
                    )
                  }
                >
                  <Button size="small" danger>
                    {l("Remove", "移除")}
                  </Button>
                </Popconfirm>
              </Space>
            ),
          },
        ]}
      />
      <Modal
        title={text}
        rootClassName="policy-theme-scope"
        width={780}
        open={editing !== undefined}
        onCancel={() => setEditing(undefined)}
        onOk={() => form.submit()}
        okText={l("Save to draft", "保存到草稿")}
        destroyOnHidden
      >
        <Form
          key={`${kind}-${editing ?? "closed"}`}
          form={form}
          layout="vertical"
          initialValues={editingInitial}
          onFinish={save}
          preserve={false}
        >
          <Form.Item
            label={group ? l("Plan ID", "方案 ID") : l("Account", "账号")}
            name="id"
            rules={[{ required: true }]}
          >
            {group ? (
              <Input disabled={editing !== undefined && !!rows[editing]} />
            ) : (
              <Select
                showSearch={{ optionFilterProp: "label" }}
                disabled={editing !== undefined && !!rows[editing]}
                options={Array.from(options, ([value, name]) => ({
                  value,
                  label: name + " · " + value,
                  disabled: rows.some((r) => identity(r) === value),
                }))}
              />
            )}
          </Form.Item>
          {!group && (
            <Form.Item label={l("Shared plan", "共享方案")} name="plan">
              <Select
                allowClear
                options={doc.plans?.map((p) => ({ label: p.id, value: p.id }))}
              />
            </Form.Item>
          )}
          <Typography.Paragraph type="secondary">
            {l(
              "Use domain suffixes or IP/CIDR. DNS and IPv4 apply to domains only. A fixed account exit overrides node selection.",
              "填写域名后缀或 IP/CIDR。DNS 和 IPv4 仅用于域名。账号固定出口优先于规则选点。",
            )}
          </Typography.Paragraph>
          <Form.List name="rules">
            {(fields, { add, remove, move }) => (
              <Flex vertical gap={10}>
                {fields.map(({ key, name: i }) => (
                  <Card size="small" key={key}>
                    <Flex align="center" gap={6}>
                      <Form.Item
                        name={[i, "pattern"]}
                        style={{ flex: 1, margin: 0 }}
                        rules={[{ required: true, whitespace: true }]}
                      >
                        <Input
                          aria-label={l("Pattern", "匹配目标")}
                          placeholder="example.org / 192.0.2.0/24"
                        />
                      </Form.Item>
                      <Button
                        icon={<ArrowUpOutlined />}
                        disabled={!i}
                        onClick={() => move(i, i - 1)}
                      />
                      <Button
                        icon={<ArrowDownOutlined />}
                        disabled={i === fields.length - 1}
                        onClick={() => move(i, i + 1)}
                      />
                      <Button
                        danger
                        icon={<DeleteOutlined />}
                        onClick={() => remove(i)}
                      />
                    </Flex>
                    <Flex gap={8} wrap>
                      <Form.Item
                        label={l("Route / exit", "路由 / 出口")}
                        name={[i, "target"]}
                        style={{ flex: "1 1 162px", margin: 0 }}
                      >
                        <Select
                          allowClear
                          placeholder={inherit}
                          options={[
                            {
                              value: "local",
                              label: l("Device direct", "设备直连"),
                            },
                            { value: "gateway", label: l("Proxy", "走代理") },
                            { value: "reject", label: l("Reject", "拒绝") },
                            {
                              value: "direct",
                              label: l("Gateway direct", "服务器直出"),
                            },
                            ...doc.nodes.map((n) => ({
                              value: String(n.id),
                              label: String(n.id),
                            })),
                          ]}
                        />
                      </Form.Item>
                      <Form.Item
                        label="DNS"
                        name={[i, "dns"]}
                        style={{ flex: "1 1 132px", margin: 0 }}
                      >
                        <Select
                          allowClear
                          placeholder={inherit}
                          options={[
                            { value: "cn", label: l("Domestic", "国内") },
                            { value: "global", label: l("Global", "海外") },
                            { value: "system", label: l("System", "系统") },
                            { value: "fakeip", label: "FakeIP" },
                          ]}
                        />
                      </Form.Item>
                      <Form.Item
                        label={l("IPv4 only", "仅 IPv4")}
                        name={[i, "ipv4_only"]}
                        style={{ flex: "1 1 118px", margin: 0 }}
                      >
                        <Select
                          allowClear
                          placeholder={inherit}
                          options={onOff(l("Yes", "启用"), l("No", "关闭"))}
                        />
                      </Form.Item>
                      <Form.Item
                        label="UDP 443"
                        name={[i, "no_quic"]}
                        style={{ flex: "1 1 118px", margin: 0 }}
                      >
                        <Select
                          allowClear
                          placeholder={inherit}
                          options={onOff(
                            l("Reject", "拒绝"),
                            l("Allow", "允许"),
                          )}
                        />
                      </Form.Item>
                    </Flex>
                  </Card>
                ))}
                <Button type="dashed" onClick={() => add({})}>
                  {l("Add rule", "新增规则")}
                </Button>
              </Flex>
            )}
          </Form.List>
        </Form>
      </Modal>
    </Flex>
  );
}
