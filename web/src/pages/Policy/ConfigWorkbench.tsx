import { useState } from "react";
import {
  Alert,
  Button,
  Card,
  Flex,
  Form,
  Grid,
  Input,
  Modal,
  Popconfirm,
  Select,
  Space,
  Table,
  Tabs,
  Tag,
  Typography,
} from "antd";
import {
  ArrowDownOutlined,
  ArrowUpOutlined,
  PlusOutlined,
} from "@ant-design/icons";
import {
  collections,
  explain,
  move,
  stats,
  type Collection,
  type Entity,
  type Observed,
  type Policy,
  type Snapshot,
} from "../../api/policy";
import { useI18n, type TranslationKey } from "../../i18n";
import AccountPolicies from "./AccountPolicies";
import Devices from "./Devices";
import type { DeviceView } from "./model";

const COLLECTION_FIELDS: Record<Collection, string[]> = {
  nodes: ["id", "endpoint", "credential"],
  sets: ["id", "entries", "srs"],
  groups: ["id", "mode", "options", "default"],
  routes: ["set", "group", "transport"],
  bindings: ["device", "protocol", "user", "target"],
};

export const CONFIG_SECTIONS = [
  "accounts",
  "assignments",
  "plans",
  "routes",
  "sets",
  "groups",
  "nodes",
  "bindings",
  "feeds",
  "delivery",
  "diagnose",
  "glossary",
] as const;

export type ConfigSection = (typeof CONFIG_SECTIONS)[number];

interface ConfigWorkbenchProps {
  snap: Snapshot;
  doc: Policy;
  section: ConfigSection;
  deviceViews: DeviceView[];
  observed: Observed | undefined;
  onObservedUpdate: (next: Observed) => void;
  onSectionChange: (next: ConfigSection) => void;
  onDocChange: (next: Policy) => void;
  onRunTask: (task: () => Promise<void>) => Promise<void>;
}

function entityIds(items: Entity[]): string[] {
  return items.map((item) => String(item.id));
}

export default function ConfigWorkbench({
  snap,
  doc,
  section,
  deviceViews,
  observed,
  onObservedUpdate,
  onSectionChange,
  onDocChange,
  onRunTask,
}: ConfigWorkbenchProps) {
  const { t } = useI18n();
  const narrow = !Grid.useBreakpoint().md;
  const [editIndex, setEditIndex] = useState<number>();
  const [editInitialValues, setEditInitialValues] = useState<
    Record<string, unknown>
  >({});
  const [form] = Form.useForm();
  const [selectedExplainKey, setSelectedExplainKey] = useState<string>();
  const [explainHost, setExplainHost] = useState("");
  const [explainOutput, setExplainOutput] = useState("");

  const collectionKey = section as Collection;
  const rows = collections.includes(collectionKey)
    ? doc[collectionKey]
    : undefined;

  const fieldChoices: Record<string, string[]> = {
    transport: ["standard", "tcp", "fakeip", "fakeip-tcp"],
    protocol: ["trojan", "ss", "hysteria2", "tuic", "wireguard"],
    target: [
      "auto",
      "direct",
      "deny",
      ...entityIds(doc.nodes),
      ...entityIds(
        doc.groups.filter((g) =>
          ["weighted", "affinity", "least"].includes(String(g.mode)),
        ),
      ),
    ],
    mode: ["select", "fixed", "urltest", "weighted", "affinity", "least"],
    options: ["auto", "direct", "local", ...entityIds(doc.nodes)],
    default: ["auto", "direct", "local", ...entityIds(doc.nodes)],
    set: entityIds(doc.sets),
    group: entityIds(doc.groups),
  };

  const menuItems = CONFIG_SECTIONS.map((key) => {
    const countSuffix = collections.includes(key as Collection)
      ? ` · ${doc[key as Collection].length}`
      : key === "plans"
        ? ` · ${doc.plans?.length ?? 0}`
        : key === "assignments"
          ? ` · ${doc.assignments?.length ?? 0}`
          : "";
    return {
      key,
      label: t(`policy.config.${key}` as TranslationKey) + countSuffix,
    };
  });

  function updateCollection(items: Entity[]) {
    onDocChange({ ...doc, [collectionKey]: items });
  }

  function openEditor(index: number) {
    if (!rows) return;
    const item = { ...rows[index] };
    if (Array.isArray(item.entries)) {
      item.entries = item.entries.join("\n");
    }
    if (collectionKey === "routes" && !item.transport) {
      item.transport = "standard";
    }
    form.resetFields();
    form.setFieldsValue(item);
    setEditInitialValues(item);
    setEditIndex(index);
  }

  function saveEditor(values: Entity) {
    if (editIndex === undefined || !rows) return;
    if (collectionKey === "sets") {
      values.entries = String(values.entries || "")
        .split(/[\s,]+/)
        .filter(Boolean);
      values.srs = values.srs || null;
    }
    if (collectionKey === "bindings") {
      values.device = values.device || "";
    }
    const next = rows.slice();
    if (
      collectionKey === "groups" &&
      ["weighted", "affinity", "least"].includes(String(values.mode))
    ) {
      const old = rows[editIndex].weights as Record<string, number> | undefined;
      values.weights = Object.fromEntries(
        (values.options as string[]).map((id) => [id, old?.[id] ?? 1]),
      );
    }
    next[editIndex] = values;
    updateCollection(next);
    setEditIndex(undefined);
  }

  const explainOptions = (() => {
    const seen = new Set<string>();
    const list: Array<{ value: string; label: string }> = [];
    for (const device of deviceViews) {
      if (!device.id) continue;
      if (seen.has(device.identityKey)) continue;
      seen.add(device.identityKey);
      list.push({
        value: device.identityKey,
        label: `${device.name || device.id} · ${device.identityKey} (${device.managed ? t("policy.table.managedAccount") : t("policy.table.startupAccount")})`,
      });
    }
    for (const binding of snap.document.bindings) {
      const key = `${String(binding.protocol)}/${String(binding.user)}`;
      if (seen.has(key)) continue;
      seen.add(key);
      list.push({
        value: key,
        label: `${String(binding.device || binding.user)} · ${key}`,
      });
    }
    return list;
  })();

  const glossaryRows = [
    [
      t("policy.table.managedAccount"),
      "devices.json (managed: true)",
      t("policy.inspector.storeManaged"),
    ],
    [
      t("policy.table.startupAccount"),
      "Document.bindings (managed: false)",
      t("policy.inspector.storeStartup"),
    ],
    [
      t("policy.config.assignments"),
      "Document.assignments",
      t("policy.trace.stage2Dimension"),
    ],
    [t("policy.config.plans"), "Document.plans", t("policy.impact.prio3")],
    [
      t("policy.config.sets"),
      "Document.sets (entries / srs)",
      t("policy.inspector.dualEnd1"),
    ],
    [
      t("policy.config.groups"),
      "Document.groups (mode / default)",
      t("policy.inspector.dualEnd3"),
    ],
    [
      t("policy.inspector.fallbackLabel"),
      "final: DIRECT / inherit / auto",
      `${t("policy.inspector.fallbackClient")} · ${t("policy.inspector.fallbackGateway")}`,
    ],
    [
      t("policy.attention.fetched_unconfirmed"),
      "stats.fetches (HTTP 200/304)",
      t("policy.inspector.ledgerHint"),
    ],
  ];

  return (
    <Flex
      align="start"
      vertical={narrow}
      gap={14}
      data-testid="policy-config-workspace"
    >
      {narrow ? (
        <Select
          aria-label={t("policy.config.subnavAria")}
          style={{ width: "100%" }}
          value={section}
          options={menuItems.map((item) => ({
            value: item.key,
            label: item.label,
          }))}
          onChange={(value) => onSectionChange(value as ConfigSection)}
        />
      ) : (
        <div className="policy-config-subnav">
          <Tabs
            tabPlacement="start"
            size="small"
            activeKey={section}
            onChange={(value) => onSectionChange(value as ConfigSection)}
            items={menuItems}
          />
        </div>
      )}

      <Card
        size="small"
        style={{ width: "100%", minWidth: 0, overflowX: "auto" }}
      >
        {section === "accounts" && (
          <Devices nodes={entityIds(snap.document.nodes)} />
        )}

        {(section === "plans" ||
          section === "assignments" ||
          section === "delivery") && (
          <AccountPolicies
            key={section}
            kind={section}
            doc={doc}
            onChange={onDocChange}
          />
        )}

        {rows && (
          <>
            <Flex
              justify="space-between"
              align="center"
              gap={12}
              wrap
              style={{ marginBottom: 14 }}
            >
              <Typography.Text type="secondary">
                {t(`policy.config.hint.${collectionKey}` as TranslationKey)}
              </Typography.Text>
              <Button
                icon={<PlusOutlined />}
                onClick={() => openEditor(rows.length)}
              >
                {t("policy.config.add")}
              </Button>
            </Flex>
            <Table<Entity>
              size="small"
              rowKey={(record) => `${collectionKey}-${rows.indexOf(record)}`}
              dataSource={rows}
              pagination={false}
              scroll={{ x: "max-content" }}
              columns={[
                ...COLLECTION_FIELDS[collectionKey].map((field) => ({
                  title: t(`policy.field.${field}` as TranslationKey),
                  dataIndex: field,
                  render: (value: Entity[string]) =>
                    Array.isArray(value) ? (
                      <Space wrap style={{ maxWidth: 400 }}>
                        {value.slice(0, 5).map((entry, idx) => (
                          <Tag key={idx}>{entry}</Tag>
                        ))}
                        {value.length > 5 ? `+${value.length - 5}` : ""}
                      </Space>
                    ) : (
                      value || "—"
                    ),
                })),
                {
                  title: "",
                  render: (_, __, index) => (
                    <Space>
                      {collectionKey === "routes" && (
                        <>
                          <Button
                            disabled={!index}
                            aria-label={t("policy.config.up")}
                            icon={<ArrowUpOutlined />}
                            onClick={() =>
                              updateCollection(move(rows, index, -1))
                            }
                          />
                          <Button
                            disabled={index === rows.length - 1}
                            aria-label={t("policy.config.down")}
                            icon={<ArrowDownOutlined />}
                            onClick={() =>
                              updateCollection(move(rows, index, 1))
                            }
                          />
                        </>
                      )}
                      <Button type="link" onClick={() => openEditor(index)}>
                        {t("policy.config.edit")}
                      </Button>
                      <Popconfirm
                        title={t("policy.config.removeDraftConfirm")}
                        onConfirm={() =>
                          updateCollection(
                            rows.filter((_, candidate) => candidate !== index),
                          )
                        }
                      >
                        <Button type="link" danger>
                          {t("policy.config.remove")}
                        </Button>
                      </Popconfirm>
                    </Space>
                  ),
                },
              ]}
            />
          </>
        )}

        {section === "feeds" && (
          <Flex vertical gap={12}>
            <Alert type="info" showIcon title={t("policy.config.feedsInfo")} />
            <Table
              size="small"
              rowKey="device"
              pagination={false}
              scroll={{ x: "max-content" }}
              dataSource={[
                ...new Set(
                  doc.bindings
                    .filter((item) => item.protocol === "trojan" && item.device)
                    .map((item) => String(item.device)),
                ),
              ].map((device) => ({
                device,
                targets: doc.bindings
                  .filter(
                    (item) =>
                      item.device === device &&
                      item.protocol === "trojan" &&
                      item.target !== "deny",
                  )
                  .map((item) => item.target)
                  .join(", "),
              }))}
              columns={[
                { title: t("policy.field.device"), dataIndex: "device" },
                { title: t("policy.field.options"), dataIndex: "targets" },
              ]}
            />
          </Flex>
        )}

        {section === "diagnose" && (
          <Flex vertical gap={12}>
            <Typography.Text>{t("policy.config.diagnoseNote")}</Typography.Text>
            <Space wrap>
              <Select
                style={{ minWidth: 260 }}
                placeholder={t("policy.config.diagnosePlaceholder")}
                value={selectedExplainKey}
                options={explainOptions}
                showSearch={{ optionFilterProp: "label" }}
                onChange={(value) => {
                  setSelectedExplainKey(value);
                  setExplainOutput("");
                }}
              />
              <Input
                placeholder="api.example.org"
                value={explainHost}
                onChange={(event) => {
                  setExplainHost(event.target.value);
                  setExplainOutput("");
                }}
              />
              <Button
                type="primary"
                disabled={!selectedExplainKey || !explainHost.trim()}
                onClick={() =>
                  void onRunTask(async () => {
                    const slashIndex = selectedExplainKey!.indexOf("/");
                    const protocol = selectedExplainKey!.slice(0, slashIndex);
                    const user = selectedExplainKey!.slice(slashIndex + 1);
                    const reply = await explain(
                      protocol,
                      user,
                      explainHost.trim(),
                    );
                    setExplainOutput(
                      [reply.matched, reply.target].filter(Boolean).join(" → "),
                    );
                  })
                }
              >
                {t("policy.config.diagnoseTest")}
              </Button>
            </Space>
            {explainOutput && (
              <div>
                <Tag color="blue">{explainOutput}</Tag>
              </div>
            )}
            <Space>
              <Typography.Text strong>
                {t("policy.config.diagnoseLive")}
              </Typography.Text>
              <Button
                size="small"
                onClick={() =>
                  void onRunTask(async () => onObservedUpdate(await stats()))
                }
              >
                {t("policy.header.refresh")}
              </Button>
            </Space>
            <Typography.Text type="secondary">
              {t("policy.config.diagnoseLiveNote")}
            </Typography.Text>
            {observed && (
              <Table
                rowKey="identity"
                size="small"
                pagination={false}
                scroll={{ x: "max-content" }}
                dataSource={Object.entries(observed.accounts).map(
                  ([identity, row]) => ({ identity, ...row }),
                )}
                columns={[
                  { title: t("policy.field.user"), dataIndex: "identity" },
                  {
                    title: t("policy.config.diagnoseDecisions"),
                    dataIndex: "decisions",
                  },
                  {
                    title: t("policy.config.diagnoseLastSet"),
                    dataIndex: "last_set",
                    render: (value?: string) => value || "—",
                  },
                  {
                    title: t("policy.config.diagnoseLastTarget"),
                    dataIndex: "last_target",
                  },
                ]}
              />
            )}
          </Flex>
        )}

        {section === "glossary" && (
          <Flex vertical gap={14}>
            <div className="policy-two-col">
              <div className="policy-callout">
                <Space wrap size={6}>
                  <strong>{t("policy.glossary.storeATitle")}</strong>
                  <span className="policy-pill policy-pill-teal">
                    {t("policy.glossary.storeABadge")}
                  </span>
                </Space>
                <div>{t("policy.glossary.storeABody")}</div>
              </div>
              <div className="policy-callout policy-callout-amber">
                <Space wrap size={6}>
                  <strong>{t("policy.glossary.storeBTitle")}</strong>
                  <span className="policy-pill policy-pill-amber">
                    {t("policy.glossary.storeBBadge")}
                  </span>
                </Space>
                <div>{t("policy.glossary.storeBBody")}</div>
              </div>
            </div>
            <div>
              <Typography.Text
                strong
                style={{ display: "block", marginBottom: 8, fontSize: 13 }}
              >
                {t("policy.glossary.tableTitle")}
              </Typography.Text>
              <Table
                size="small"
                pagination={false}
                scroll={{ x: "max-content" }}
                rowKey={(record) => record.raw}
                dataSource={glossaryRows.map(([readable, raw, boundary]) => ({
                  readable,
                  raw,
                  boundary,
                }))}
                columns={[
                  {
                    title: t("policy.glossary.colReadable"),
                    dataIndex: "readable",
                    render: (value: string) => <strong>{value}</strong>,
                  },
                  {
                    title: t("policy.glossary.colRaw"),
                    dataIndex: "raw",
                    render: (value: string) => (
                      <code className="policy-mono">{value}</code>
                    ),
                  },
                  {
                    title: t("policy.glossary.colBoundary"),
                    dataIndex: "boundary",
                  },
                ]}
              />
            </div>
          </Flex>
        )}
      </Card>

      <Modal
        title={t(`policy.config.${section}` as TranslationKey)}
        rootClassName="policy-theme-scope"
        open={editIndex !== undefined}
        onCancel={() => setEditIndex(undefined)}
        onOk={() => form.submit()}
        destroyOnHidden
      >
        <Form
          key={`${collectionKey}-${editIndex ?? "closed"}`}
          form={form}
          layout="vertical"
          initialValues={editInitialValues}
          onFinish={saveEditor}
          preserve={false}
        >
          {COLLECTION_FIELDS[collectionKey]?.map((field) => (
            <Form.Item
              key={field}
              name={field}
              label={t(`policy.field.${field}` as TranslationKey)}
              rules={[
                { required: !["device", "entries", "srs"].includes(field) },
              ]}
            >
              {fieldChoices[field] ? (
                <Select
                  mode={field === "options" ? "multiple" : undefined}
                  options={fieldChoices[field].map((option) => ({
                    value: option,
                    label: option,
                  }))}
                />
              ) : field === "entries" ? (
                <Input.TextArea
                  rows={6}
                  placeholder={"example.org\n192.0.2.0/24"}
                />
              ) : (
                <Input
                  placeholder={
                    field === "endpoint"
                      ? "trojan:// | shadowsocks:// | hysteria2:// | tuic:// host:port"
                      : field === "credential"
                        ? "SG_HY2"
                        : ""
                  }
                />
              )}
            </Form.Item>
          ))}
        </Form>
      </Modal>
    </Flex>
  );
}
