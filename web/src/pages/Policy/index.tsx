import { useState, useEffect, useCallback } from "react";
import {
  App,
  Button,
  Card,
  Space,
  Input,
  Modal,
  Popconfirm,
  Select,
  Table,
  Tabs,
  Grid,
  Tag,
  Typography,
  Alert,
  Form,
  theme,
  Flex,
} from "antd";
import {
  ArrowUpOutlined,
  ArrowDownOutlined,
  PlusOutlined,
  CodeOutlined,
} from "@ant-design/icons";
import {
  collections,
  loadPolicy,
  stats,
  type Observed,
  validate,
  publish,
  rollback,
  explain,
  move,
  parseDraft,
  type Entity,
  type Snapshot,
  type Collection,
  type Policy,
} from "../../api/policy";
import AccountPolicies from "./AccountPolicies";
import Devices from "./Devices";
import { useI18n } from "../../i18n";
import { getApiErrorPayload } from "../../api/client";

const fields: Record<Collection, string[]> = {
  nodes: ["id", "endpoint", "credential"],
  sets: ["id", "entries", "srs"],
  groups: ["id", "mode", "options", "default"],
  routes: ["set", "group", "transport"],
  bindings: ["device", "protocol", "user", "target"],
};
const fmt = (v: unknown) => JSON.stringify(v, null, 2);
const ids = (items: Entity[]) => items.map((i) => String(i.id));
export default function PolicyCenter() {
  const { locale, t } = useI18n();
  const l = (en: string, zh: string) => (locale === "zh-CN" ? zh : en);
  const { message } = App.useApp();
  const narrow = !Grid.useBreakpoint().md;
  const { token } = theme.useToken();
  const [snap, setSnap] = useState<Snapshot>();
  const [doc, setDoc] = useState<Policy>();
  const [tab, setTab] = useState("accounts");
  const [edit, setEdit] = useState<number>();
  const [source, setSource] = useState<string>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [form] = Form.useForm();
  const [observed, setObserved] = useState<Observed>();
  const [account, setAccount] = useState<number>();
  const [host, setHost] = useState("");
  const [result, setResult] = useState("");
  const ready = useCallback((s: Snapshot) => {
    setSnap(s);
    setDoc(s.document);
    setResult("");
    setAccount(undefined);
    setObserved(undefined);
    setError("");
  }, []);
  const run = useCallback(async (task: () => Promise<void>) => {
    setBusy(true);
    setError("");
    try {
      await task();
    } catch (e) {
      setError(getApiErrorPayload(e).message);
    } finally {
      setBusy(false);
    }
  }, []);
  const reload = useCallback(
    () => run(async () => ready(await loadPolicy())),
    [ready, run],
  );
  useEffect(() => {
    void reload();
  }, [reload]);
  const names: Record<string, string> = {
    accounts: l("Accounts", "设备账号"),
    plans: l("Shared plans", "共享方案"),
    assignments: l("Account policies", "账号策略"),
    delivery: l("Rule delivery", "下发状态"),
    nodes: l("Nodes", "出口节点"),
    sets: l("Rule sets", "规则集"),
    groups: l("Groups", "策略组"),
    routes: l("Routes", "路由顺序"),
    bindings: l("Bindings", "策略绑定"),
    history: l("History", "发布历史"),
    diagnose: l("Explain", "路由测试"),
    feeds: l("Subscriptions", "订阅"),
    id: "ID",
    credential: l("Credential reference", "凭据引用"),
    endpoint: l("Endpoint", "节点地址"),
    entries: l("Domains / CIDRs", "域名 / CIDR"),
    srs: l("Remote SRS · client", "远程 SRS · 客户端"),
    mode: l("Mode", "模式"),
    options: l("Choices", "可选出口"),
    default: l("Default", "默认出口"),
    set: l("Rule set", "规则集"),
    group: l("Group", "策略组"),
    transport: l("Client transport", "客户端传输"),
    protocol: l("Protocol", "协议"),
    user: l("Account", "认证账号"),
    target: l("Exit", "出口"),
    device: l("Device", "设备"),
  };
  const alert = error && (
    <Alert
      showIcon
      type="error"
      title={error}
      action={<Button onClick={reload}>{l("Reload", "重新加载")}</Button>}
    />
  );
  if (!doc || !snap)
    return (
      <div style={{ padding: 24 }}>{alert || l("Loading…", "加载中…")}</div>
    );
  const key = tab as Collection;
  const rows = collections.includes(key) ? doc[key] : undefined;
  const menu = [
    "accounts",
    "assignments",
    "plans",
    "delivery",
    ...collections,
    "feeds",
    "diagnose",
    "history",
  ].map((k) => ({
    key: k,
    label:
      names[k] +
      (collections.includes(k as Collection)
        ? " · " + doc[k as Collection].length
        : ""),
  }));
  const dirty = fmt(doc) !== fmt(snap.document);
  const update = (items: Entity[]) => setDoc({ ...doc, [key]: items });
  const choices: Record<string, string[]> = {
    transport: ["standard", "tcp", "fakeip", "fakeip-tcp"],
    protocol: ["trojan", "ss", "hysteria2", "tuic", "wireguard"],
    target: ["auto", "direct", "deny", ...ids(doc.nodes)],
    mode: ["select", "fixed", "urltest"],
    options: ["auto", "direct", "local", ...ids(doc.nodes)],
    default: ["auto", "direct", "local", ...ids(doc.nodes)],
    set: ids(doc.sets),
    group: ids(doc.groups),
  };
  const open = (i: number) => {
    if (!rows) return;
    form.resetFields();
    const item = { ...rows[i] };
    if (Array.isArray(item.entries)) item.entries = item.entries.join("\n");
    if (key === "routes" && !item.transport) item.transport = "standard";
    form.setFieldsValue(item);
    setEdit(i);
  };
  const save = (values: Entity) => {
    if (edit === undefined || !rows) return;
    if (key === "sets") {
      values.entries = String(values.entries || "")
        .split(/[\s,]+/)
        .filter(Boolean);
      values.srs = values.srs || null;
    }
    if (key === "bindings") values.device = values.device || "";
    const next = rows.slice();
    next[edit] = values;
    update(next);
    setEdit(undefined);
  };
  return (
    <div
      style={{
        height: "100%",
        overflow: "auto",
        background: token.colorBgLayout,
        padding: narrow ? 4 : 12,
      }}
    >
      <Flex vertical gap={16} style={{ maxWidth: 1260, margin: "0 auto" }}>
        <Flex align="center" justify="space-between" wrap gap={10}>
          <Space>
            <Typography.Title level={3} style={{ margin: 0 }}>
              {t("app.navPolicy")}
            </Typography.Title>
            <Tag color={dirty ? "orange" : "green"}>
              v{snap.revision} ·{" "}
              {dirty ? l("Draft", "草稿") : l("Published", "已发布")}
            </Tag>
          </Space>
          {tab !== "accounts" && (
            <Space wrap>
              <Button
                icon={<CodeOutlined />}
                onClick={() => setSource(fmt(doc))}
              >
                JSON
              </Button>
              <Button disabled={!dirty || busy} onClick={() => ready(snap)}>
                {l("Discard", "放弃修改")}
              </Button>
              <Button
                loading={busy}
                onClick={() =>
                  run(async () => {
                    await validate(doc);
                    message.success(l("Valid policy", "校验通过"));
                  })
                }
              >
                {l("Validate", "校验")}
              </Button>
              <Popconfirm
                title={l(
                  "Publish for new connections?",
                  "发布后将影响新连接，确认发布？",
                )}
                onConfirm={() =>
                  run(async () => ready(await publish(snap.revision, doc)))
                }
              >
                <Button disabled={!dirty || busy} type="primary">
                  {l("Publish", "发布")}
                </Button>
              </Popconfirm>
            </Space>
          )}
        </Flex>
        {alert}
        <Flex align="start" vertical={narrow} gap={14}>
          {narrow ? (
            <Select
              aria-label={t("app.navPolicy")}
              style={{ width: "100%" }}
              value={tab}
              options={menu.map((m) => ({ value: m.key, label: m.label }))}
              onChange={setTab}
            />
          ) : (
            <Tabs
              tabPlacement="start"
              style={{
                flexShrink: 0,
                position: "sticky",
                top: 0,
                maxHeight: "calc(100vh - 175px)",
              }}
              activeKey={tab}
              onChange={setTab}
              items={menu}
            />
          )}
          <Card
            size="small"
            style={{ width: "100%", minWidth: 0, overflowX: "auto" }}
          >
            {(tab === "plans" ||
              tab === "assignments" ||
              tab === "delivery") && (
              <AccountPolicies
                key={tab}
                kind={tab}
                doc={doc}
                onChange={setDoc}
              />
            )}
            {tab === "accounts" && <Devices nodes={ids(snap.document.nodes)} />}
            {rows && (
              <>
                <Flex
                  justify="space-between"
                  align="center"
                  gap={12}
                  style={{ marginBottom: 16 }}
                >
                  <Typography.Text type="secondary">
                    {
                      {
                        nodes: l(
                          "Use a server credential reference. Never paste passwords.",
                          "只填写服务端凭据引用，勿填密码。",
                        ),
                        sets: l(
                          "Domain suffixes and CIDRs apply on both ends. Remote SRS is client-only.",
                          "域名后缀及 CIDR 双端生效。远程 SRS 仅由客户端加载。",
                        ),
                        groups: l(
                          "local stays on the device, direct exits at the gateway, auto uses gateway rules.",
                          "local 在设备直连，direct 从入口服务器直出，auto 沿用服务端规则。",
                        ),
                        routes: l(
                          "First match wins. tcp rejects UDP 443 for this set.",
                          "按顺序首次匹配生效。tcp 会拒绝此集合的 UDP 443。",
                        ),
                        bindings: l(
                          "Bind existing accounts. Use deny to revoke access. Removing a binding restores legacy routing.",
                          "绑定已有身份。停用请选择 deny，删除绑定会恢复原有路由。",
                        ),
                      }[key]
                    }
                  </Typography.Text>
                  <Button
                    icon={<PlusOutlined />}
                    onClick={() => open(rows.length)}
                  >
                    {l("Add", "新增")}
                  </Button>
                </Flex>
                <Table<Entity>
                  size="small"
                  rowKey={(_, i) => String(i)}
                  dataSource={rows}
                  pagination={false}
                  scroll={{ x: "max-content" }}
                  columns={[
                    ...fields[key].map((f) => ({
                      title: names[f],
                      dataIndex: f,
                      render: (v: Entity[string]) =>
                        Array.isArray(v) ? (
                          <Space wrap style={{ maxWidth: 400 }}>
                            {v.slice(0, 5).map((s, i) => (
                              <Tag key={i}>{s}</Tag>
                            ))}
                            {v.length > 5 ? "+" + (v.length - 5) : ""}
                          </Space>
                        ) : (
                          v || "—"
                        ),
                    })),
                    {
                      title: "",
                      render: (_, __, i) => (
                        <Space>
                          {key === "routes" && (
                            <>
                              <Button
                                disabled={!i}
                                aria-label="Up"
                                icon={<ArrowUpOutlined />}
                                onClick={() => update(move(rows, i, -1))}
                              />
                              <Button
                                disabled={i === rows.length - 1}
                                aria-label="Down"
                                icon={<ArrowDownOutlined />}
                                onClick={() => update(move(rows, i, 1))}
                              />
                            </>
                          )}
                          <Button type="link" onClick={() => open(i)}>
                            {l("Edit", "编辑")}
                          </Button>
                          <Popconfirm
                            title={l("Remove from draft?", "从草稿移除？")}
                            onConfirm={() =>
                              update(rows.filter((_, j) => i !== j))
                            }
                          >
                            <Button type="link" danger>
                              {l("Remove", "移除")}
                            </Button>
                          </Popconfirm>
                        </Space>
                      ),
                    },
                  ]}
                />
              </>
            )}
            {tab === "history" && (
              <Table
                rowKey={(r) => String(r[0])}
                dataSource={[...snap.history].reverse()}
                pagination={false}
                columns={[
                  {
                    title: l("Revision", "版本"),
                    render: (_, r) => "v" + r[0],
                  },
                  {
                    title: l("Contents", "内容"),
                    render: (_, r) =>
                      collections
                        .map((k) => names[k] + " " + r[1][k].length)
                        .join(" · "),
                  },
                  {
                    title: "",
                    render: (_, r) => (
                      <Popconfirm
                        title={l(
                          "Publish this revision again?",
                          "将此版本重新发布？",
                        )}
                        onConfirm={() =>
                          run(async () =>
                            ready(await rollback(snap.revision, r[0])),
                          )
                        }
                      >
                        <Button disabled={dirty || busy}>
                          {l("Restore", "回滚")}
                        </Button>
                      </Popconfirm>
                    ),
                  },
                ]}
              />
            )}
            {tab === "diagnose" && (
              <Space direction="vertical">
                <Typography.Text>
                  {l(
                    "Simulate the published policy only. inherit delegates to existing rules.",
                    "仅模拟已发布策略，inherit 表示继续匹配原有规则。",
                  )}
                </Typography.Text>
                <Space wrap>
                  <Select
                    style={{ minWidth: 210 }}
                    placeholder={names.user}
                    value={account}
                    options={snap.document.bindings.map((b, i) => ({
                      value: i,
                      label: b.protocol + " / " + b.user,
                    }))}
                    onChange={(v) => {
                      setAccount(v);
                      setResult("");
                    }}
                  />
                  <Input
                    placeholder="api.example.org"
                    value={host}
                    onChange={(e) => {
                      setHost(e.target.value);
                      setResult("");
                    }}
                  />
                  <Button
                    disabled={account === undefined || !host.trim()}
                    onClick={() =>
                      run(async () => {
                        const b = snap.document.bindings[account!];
                        const r = await explain(
                          String(b.protocol),
                          String(b.user),
                          host.trim(),
                        );
                        setResult(
                          [r.matched, r.target].filter(Boolean).join(" → "),
                        );
                      })
                    }
                  >
                    {l("Test", "测试")}
                  </Button>
                </Space>
                {result && <Tag color="blue">{result}</Tag>}
                <Space>
                  <Typography.Text strong>
                    {l("Live decisions", "实际路由决策")}
                  </Typography.Text>
                  <Button
                    onClick={() => run(async () => setObserved(await stats()))}
                  >
                    {l("Refresh", "刷新")}
                  </Button>
                </Space>
                <Typography.Text type="secondary">
                  {l(
                    "Counts decisions, not completed requests. Resets on publish or restart.",
                    "记录策略判断次数，不代表请求成功次数。发布或重启后清零。",
                  )}
                </Typography.Text>
                {observed && (
                  <Table
                    rowKey="identity"
                    size="small"
                    dataSource={Object.entries(observed.accounts).map(
                      ([identity, row]) => ({ identity, ...row }),
                    )}
                    columns={[
                      { title: names.user, dataIndex: "identity" },
                      {
                        title: l("Decisions", "决策次数"),
                        dataIndex: "decisions",
                      },
                      {
                        title: l("Last set", "最近规则集"),
                        dataIndex: "last_set",
                      },
                      {
                        title: l("Last target", "最近出口"),
                        dataIndex: "last_target",
                      },
                    ]}
                  />
                )}
              </Space>
            )}
            {tab === "feeds" && (
              <>
                <Alert
                  type="info"
                  showIcon
                  title={l(
                    "Private feed templates and links stay on the server. Publish a device binding for each authorized exit.",
                    "私有订阅模板和链接只保存在服务器。请为每个可用出口绑定独立设备账号。",
                  )}
                />
                <Table
                  rowKey="device"
                  pagination={false}
                  dataSource={[
                    ...new Set(
                      doc.bindings
                        .filter((b) => b.protocol === "trojan" && b.device)
                        .map((b) => String(b.device)),
                    ),
                  ].map((device) => ({
                    device,
                    targets: doc.bindings
                      .filter(
                        (b) =>
                          b.device === device &&
                          b.protocol === "trojan" &&
                          b.target !== "deny",
                      )
                      .map((b) => b.target)
                      .join(", "),
                  }))}
                  columns={[
                    { title: names.device, dataIndex: "device" },
                    { title: names.options, dataIndex: "targets" },
                  ]}
                />
              </>
            )}
          </Card>
        </Flex>
        <Modal
          title={names[tab]}
          open={edit !== undefined}
          onCancel={() => setEdit(undefined)}
          onOk={() => form.submit()}
          destroyOnHidden
        >
          <Form form={form} layout="vertical" onFinish={save} preserve={false}>
            {fields[key]?.map((f) => (
              <Form.Item
                key={f}
                name={f}
                label={names[f]}
                rules={[
                  { required: !["device", "entries", "srs"].includes(f) },
                ]}
              >
                {choices[f] ? (
                  <Select
                    mode={f === "options" ? "multiple" : undefined}
                    options={choices[f].map((v) => ({ value: v, label: v }))}
                  />
                ) : f === "entries" ? (
                  <Input.TextArea
                    rows={6}
                    placeholder={"example.org\n192.0.2.0/24"}
                  />
                ) : (
                  <Input
                    placeholder={
                      f === "endpoint"
                        ? "trojan://sg.example.org:8443"
                        : f === "credential"
                          ? "SG"
                          : ""
                    }
                  />
                )}
              </Form.Item>
            ))}
          </Form>
        </Modal>
        <Modal
          title="JSON"
          width={800}
          open={source !== undefined}
          onCancel={() => setSource(undefined)}
          onOk={() => {
            try {
              const parsed = parseDraft(source!);
              setDoc(parsed);
              setSource(undefined);
            } catch (e) {
              message.error(String(e));
            }
          }}
        >
          <Input.TextArea
            style={{ fontFamily: "monospace" }}
            rows={20}
            value={source}
            onChange={(e) => setSource(e.target.value)}
          />
        </Modal>
      </Flex>
    </div>
  );
}
