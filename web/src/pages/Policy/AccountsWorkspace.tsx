import { useMemo, useState } from "react";
import {
  Alert,
  Button,
  Empty,
  Flex,
  Grid,
  Segmented,
  Select,
  Space,
  Table,
  Tag,
  Typography,
} from "antd";
import {
  BranchesOutlined,
  KeyOutlined,
  LinkOutlined,
  RadarChartOutlined,
  SafetyCertificateOutlined,
} from "@ant-design/icons";
import type { Device, Observed, Policy, Snapshot } from "../../api/policy";
import { protocols } from "../../api/listeners";
import { useI18n } from "../../i18n";
import type { PolicyScope } from "./dag";
import type { DeviceView } from "./model";
import {
  formatApplyBadge,
  formatFetchBadge,
  formatTargetLabel,
} from "./helpers";
import AccountPolicies from "./AccountPolicies";
import Devices from "./Devices";
import DualTrackPanel from "./DualTrackPanel";
import PrivateNetwork from "./PrivateNetwork";

export type AccountsSubTab = "credentials" | "bindings" | "evidence" | "private-network";

interface AccountsWorkspaceProps {
  snap: Snapshot;
  doc: Policy;
  dirty: boolean;
  deviceViews: DeviceView[];
  devices?: Device[];
  observed: Observed | undefined;
  focusedAccountKey: string | null;
  initialSubTab?: AccountsSubTab;
  onDocChange: (next: Policy) => void;
  onJumpPolicy: (scope: PolicyScope) => void;
  onOpenBindingsEditor: () => void;
}

function resolveBestPolicyScope(doc: Policy, account: DeviceView): PolicyScope {
  const hasAssignment = (doc.assignments ?? []).some(
    (item) => item.protocol === account.protocol && item.user === account.id,
  );
  if (hasAssignment) {
    return {
      kind: "assignment",
      protocol: account.protocol,
      user: account.id,
    };
  }
  if (account.plan) {
    return { kind: "plan", planId: account.plan.id };
  }
  return { kind: "global" };
}

export default function AccountsWorkspace({
  snap,
  doc,
  dirty,
  deviceViews,
  devices = [],
  observed,
  focusedAccountKey,
  initialSubTab = "credentials",
  onDocChange,
  onJumpPolicy,
  onOpenBindingsEditor,
}: AccountsWorkspaceProps) {
  const { t } = useI18n();
  const narrow = !Grid.useBreakpoint().md;
  const [subTab, setSubTab] = useState<AccountsSubTab>(initialSubTab);
  const [simulateAccountKey, setSimulateAccountKey] = useState<string | null>(
    focusedAccountKey,
  );

  const bindingLabelMap = useMemo(() => {
    const map = new Map<string, string>();
    for (const binding of doc.bindings) {
      const key = `${String(binding.protocol ?? "")}/${String(binding.user ?? "")}`;
      const label = String(binding.device ?? "").trim();
      if (label && label !== String(binding.user ?? "")) {
        map.set(key, label);
      }
    }
    return map;
  }, [doc.bindings]);

  const effectiveSimulateAccount = useMemo(() => {
    const wanted = simulateAccountKey ?? focusedAccountKey;
    if (wanted) {
      const found = deviceViews.find(
        (view) => view.rowKey === wanted || view.identityKey === wanted,
      );
      if (found) return found;
    }
    return deviceViews[0] ?? null;
  }, [deviceViews, focusedAccountKey, simulateAccountKey]);

  const renderTerminalEvidence = (account: DeviceView) => {
    const items: string[] = [];
    const bindingLabel = bindingLabelMap.get(account.identityKey);
    if (bindingLabel) {
      items.push(
        t("policy.accounts.terminalFromBinding", { label: bindingLabel }),
      );
    }
    if (account.ip) {
      items.push(t("policy.accounts.terminalFromWg", { ip: account.ip }));
    }
    if (items.length === 0) {
      return (
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          {t("policy.accounts.noTerminalEvidence")}
        </Typography.Text>
      );
    }
    return (
      <Typography.Text style={{ fontSize: 12.5 }}>
        {items.join(" · ")}
      </Typography.Text>
    );
  };

  const renderBoundPolicySummary = (account: DeviceView) => {
    const assignment = (doc.assignments ?? []).find(
      (item) => item.protocol === account.protocol && item.user === account.id,
    );
    if (assignment) {
      const parts = [
        t("policy.accounts.policyOverride", { count: assignment.rules.length }),
      ];
      if (assignment.plan) {
        parts.push(t("policy.accounts.policyPlan", { plan: assignment.plan }));
      }
      return parts.join(" · ");
    }
    if (account.plan) {
      return t("policy.accounts.policyPlan", { plan: account.plan.id });
    }
    return t("policy.accounts.policyGlobalOnly");
  };

  return (
    <Flex vertical gap={14} data-testid="accounts-workspace">
      <section className="policy-panel">
        <div className="policy-panel-head">
          <div>
            <Typography.Title level={5} style={{ margin: 0 }}>
              {t("policy.accounts.title")}
            </Typography.Title>
            <Typography.Text type="secondary" style={{ fontSize: 13 }}>
              {t("policy.accounts.subtitle")}
            </Typography.Text>
          </div>
          <Segmented
            size="small"
            data-testid="accounts-subtab-switch"
            value={subTab}
            onChange={(value) => setSubTab(value as AccountsSubTab)}
            options={[
              {
                value: "credentials",
                label: (
                  <Space size={6}>
                    <KeyOutlined />
                    <span>{t("policy.accounts.tabCredentials")}</span>
                  </Space>
                ),
              },
              {
                value: "bindings",
                label: (
                  <Space size={6}>
                    <LinkOutlined />
                    <span>{t("policy.accounts.tabBindings")}</span>
                  </Space>
                ),
              },
              {
                value: "private-network",
                label: (
                  <Space size={6}>
                    <SafetyCertificateOutlined />
                    <span>{t("policy.privateNetwork.title")}</span>
                  </Space>
                ),
              },
              {
                value: "evidence",
                label: (
                  <Space size={6}>
                    <RadarChartOutlined />
                    <span>{t("policy.accounts.tabEvidence")}</span>
                  </Space>
                ),
              },
            ]}
          />
        </div>

        <div className="policy-panel-body">
          {subTab === "private-network" && <PrivateNetwork devices={devices} />}
          {subTab === "credentials" && (
            <Flex vertical gap={16} data-testid="accounts-credentials-panel">
              <Devices
                nodes={doc.nodes.map((node) => String(node.id))}
              />

              {deviceViews.length > 0 && (
                <section className="policy-sub-box">
                  <Typography.Text
                    strong
                    style={{ display: "block", marginBottom: 8, fontSize: 13 }}
                  >
                    {t("policy.accounts.colPolicy")} &{" "}
                    {t("policy.accounts.colTerminalEvidence")}
                  </Typography.Text>
                  <Table<DeviceView>
                    size="small"
                    pagination={false}
                    scroll={narrow ? { x: 640 } : undefined}
                    rowKey="rowKey"
                    dataSource={deviceViews}
                    rowClassName={(row) =>
                      focusedAccountKey &&
                      (row.rowKey === focusedAccountKey ||
                        row.identityKey === focusedAccountKey)
                        ? "policy-row-focused"
                        : ""
                    }
                    columns={[
                      {
                        title: t("policy.accounts.colAccount"),
                        key: "account",
                        render: (_, row) => (
                          <Space size={6} wrap>
                            <Typography.Text strong>{row.name}</Typography.Text>
                            <Tag style={{ marginInlineEnd: 0 }}>
                              {protocols[row.protocol] ?? row.protocol}
                            </Tag>
                            <Typography.Text
                              type="secondary"
                              className="policy-mono"
                            >
                              {row.id}
                            </Typography.Text>
                          </Space>
                        ),
                      },
                      {
                        title: t("policy.accounts.colGate"),
                        key: "gate",
                        width: 130,
                        render: (_, row) => (
                          <Tag style={{ marginInlineEnd: 0 }}>
                            {formatTargetLabel(row.target, t)}
                          </Tag>
                        ),
                      },
                      {
                        title: t("policy.accounts.colPolicy"),
                        key: "policy",
                        render: (_, row) => renderBoundPolicySummary(row),
                      },
                      {
                        title: t("policy.accounts.colTerminalEvidence"),
                        key: "terminal",
                        render: (_, row) => renderTerminalEvidence(row),
                      },
                      {
                        title: t("policy.accounts.colActions"),
                        key: "actions",
                        width: 145,
                        align: "right",
                        render: (_, row) => (
                          <Button
                            size="small"
                            type="link"
                            icon={<BranchesOutlined />}
                            data-testid={`account-jump-policy-${row.identityKey}`}
                            onClick={() =>
                              onJumpPolicy(resolveBestPolicyScope(doc, row))
                            }
                          >
                            {t("policy.accounts.openPolicy")}
                          </Button>
                        ),
                      },
                    ]}
                  />
                </section>
              )}
            </Flex>
          )}

          {subTab === "bindings" && (
            <Flex vertical gap={18} data-testid="accounts-bindings-panel">
              <Alert
                type="info"
                showIcon
                title={t("policy.accounts.entityNote")}
              />
              <AccountPolicies
                kind="assignments"
                doc={doc}
                onChange={onDocChange}
              />
              <AccountPolicies kind="plans" doc={doc} onChange={onDocChange} />
              <section className="policy-sub-box">
                <Flex justify="space-between" align="center" gap={8} wrap>
                  <div>
                    <Typography.Text strong>
                      {t("policy.accounts.bindingsTitle")} ({doc.bindings.length})
                    </Typography.Text>
                    <div>
                      <Typography.Text type="secondary" style={{ fontSize: 12.5 }}>
                        {t("policy.accounts.bindingsNote")}
                      </Typography.Text>
                    </div>
                  </div>
                  <Button size="small" onClick={onOpenBindingsEditor}>
                    {t("policy.config.bindings")}
                  </Button>
                </Flex>
              </section>
            </Flex>
          )}

          {subTab === "evidence" && (
            <Flex vertical gap={16} data-testid="accounts-evidence-panel">
              <Alert
                type="info"
                showIcon
                title={t("policy.accounts.evidenceTitle")}
                description={t("policy.accounts.evidenceDisclaimer")}
              />

              {deviceViews.length === 0 ? (
                <Empty description={t("policy.accounts.noEvidenceRows")} />
              ) : (
                <Table<DeviceView>
                  size="small"
                  pagination={false}
                  scroll={narrow ? { x: 680 } : undefined}
                  rowKey="rowKey"
                  dataSource={deviceViews}
                  columns={[
                    {
                      title: t("policy.accounts.colAccount"),
                      key: "account",
                      render: (_, row) => (
                        <Space size={6} wrap>
                          <Typography.Text strong>{row.name}</Typography.Text>
                          <Tag style={{ marginInlineEnd: 0 }}>
                            {protocols[row.protocol] ?? row.protocol}
                          </Tag>
                        </Space>
                      ),
                    },
                    {
                      title: t("policy.accounts.colTerminalEvidence"),
                      key: "terminal",
                      render: (_, row) => renderTerminalEvidence(row),
                    },
                    {
                      title: t("policy.accounts.colFetchEvidence"),
                      key: "fetch",
                      render: (_, row) => {
                        const fetchBadge = formatFetchBadge(
                          row,
                          snap.revision,
                          t,
                        );
                        const applyBadge = formatApplyBadge(row, t);
                        return (
                          <Space size={6} wrap>
                            <span className={fetchBadge.className}>
                              {fetchBadge.text}
                            </span>
                            <span className={applyBadge.className}>
                              {applyBadge.text}
                            </span>
                          </Space>
                        );
                      },
                    },
                    {
                      title: t("policy.accounts.colActions"),
                      key: "actions",
                      width: 145,
                      align: "right",
                      render: (_, row) => (
                        <Button
                          size="small"
                          type="link"
                          icon={<BranchesOutlined />}
                          onClick={() =>
                            onJumpPolicy(resolveBestPolicyScope(doc, row))
                          }
                        >
                          {t("policy.accounts.openPolicy")}
                        </Button>
                      ),
                    },
                  ]}
                />
              )}

              <AccountPolicies
                kind="delivery"
                doc={doc}
                onChange={onDocChange}
              />

              {deviceViews.length > 0 && (
                <section className="policy-sub-box">
                  <Flex vertical gap={10}>
                    <Flex justify="space-between" align="center" gap={8} wrap>
                      <Typography.Text strong>
                        {t("policy.accounts.simulateForAccount")}
                      </Typography.Text>
                      <Select
                        size="small"
                        style={{ minWidth: narrow ? "100%" : 280 }}
                        placeholder={t(
                          "policy.accounts.simulateSelectPlaceholder",
                        )}
                        value={effectiveSimulateAccount?.rowKey}
                        options={deviceViews.map((view) => ({
                          value: view.rowKey,
                          label: `${view.name} (${view.identityKey})`,
                        }))}
                        onChange={(val) => setSimulateAccountKey(val)}
                      />
                    </Flex>
                    {effectiveSimulateAccount && (
                      <DualTrackPanel
                        doc={doc}
                        publishedRevision={snap.revision}
                        dirty={dirty}
                        device={effectiveSimulateAccount}
                        observed={observed}
                      />
                    )}
                  </Flex>
                </section>
              )}
            </Flex>
          )}
        </div>
      </section>
    </Flex>
  );
}
