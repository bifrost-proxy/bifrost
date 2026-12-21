import { useMemo, useState } from "react";
import { Button, Empty, Flex, Space, Table, Typography } from "antd";
import { EditOutlined, RadarChartOutlined } from "@ant-design/icons";
import type { Policy } from "../../api/policy";
import { protocols } from "../../api/listeners";
import { useI18n, type TranslationKey } from "../../i18n";
import {
  buildPolicyImpactItems,
  evaluatePolicyImpact,
  getSetEntries,
  isIpOrCidr,
  type DeviceImpactStatus,
  type DevicePolicyImpact,
  type DeviceView,
  type PolicyImpactItem,
  type PolicyImpactKind,
} from "./model";
import { RawSymbol, formatTargetLabel, renderRuleActions } from "./helpers";

interface PolicyImpactProps {
  doc: Policy;
  deviceViews: DeviceView[];
  onJumpToDevice: (rowKey: string) => void;
  onOpenConfigSection: (section: string) => void;
}

function statusPillClass(status: DeviceImpactStatus): string {
  switch (status) {
    case "full":
      return "policy-pill policy-pill-teal";
    case "partial_override":
    case "fixed_pinned":
      return "policy-pill policy-pill-blue";
    case "shared_only_risk":
    case "behind_revision_risk":
      return "policy-pill policy-pill-amber";
    case "version_mixed_risk":
    case "listener_blocked":
      return "policy-pill policy-pill-danger";
    case "fixed_bypass":
    case "disabled":
    case "unused":
    default:
      return "policy-pill policy-pill-neutral";
  }
}

const KIND_TO_SECTION: Record<PolicyImpactKind, string> = {
  plan: "plans",
  set: "sets",
  group: "groups",
  route: "routes",
  node: "nodes",
};

const GROUP_TITLES: Record<PolicyImpactKind, TranslationKey> = {
  plan: "policy.impact.groupPlans",
  set: "policy.impact.groupSets",
  route: "policy.impact.groupRoutes",
  group: "policy.impact.groupGroups",
  node: "policy.impact.groupNodes",
};

export default function PolicyImpact({
  doc,
  deviceViews,
  onJumpToDevice,
  onOpenConfigSection,
}: PolicyImpactProps) {
  const { t } = useI18n();
  const items = useMemo(() => buildPolicyImpactItems(doc), [doc]);
  const [selectedId, setSelectedId] = useState<string>("");

  const current = useMemo(() => {
    if (selectedId) {
      const found = items.find((item) => item.id === selectedId);
      if (found) return found;
    }
    return items[0] ?? null;
  }, [items, selectedId]);

  const grouped = useMemo(() => {
    const order: PolicyImpactKind[] = ["plan", "set", "route", "group", "node"];
    return order
      .map((kind) => ({
        kind,
        title: t(GROUP_TITLES[kind]),
        entries: items.filter((item) => item.kind === kind),
      }))
      .filter((group) => group.entries.length > 0);
  }, [items, t]);

  const impacts = useMemo(() => {
    if (!current) return [];
    return evaluatePolicyImpact(doc, current, deviceViews);
  }, [current, deviceViews, doc]);

  if (!current) {
    return (
      <section className="policy-panel" data-testid="policy-impact-workspace">
        <div className="policy-panel-body">
          <Empty description={t("policy.impact.emptyPolicy")}>
            <Button
              type="primary"
              onClick={() => onOpenConfigSection("plans")}
            >
              {t("policy.changes.openConfig")}
            </Button>
          </Empty>
        </div>
      </section>
    );
  }

  const prioritySteps = [
    t("policy.impact.prio1"),
    t("policy.impact.prio2"),
    t("policy.impact.prio3"),
    t("policy.impact.prio4"),
    t("policy.impact.prio5"),
  ];

  function renderEntityDetail(item: PolicyImpactItem) {
    if (item.kind === "plan") {
      const plan = (doc.plans ?? []).find((entry) => entry.id === item.rawId);
      if (!plan) return null;
      return (
        <div style={{ marginBottom: 14 }}>
          <Typography.Text
            strong
            style={{ display: "block", marginBottom: 6, fontSize: 13 }}
          >
            {t("policy.impact.planRulesTitle", { count: plan.rules.length })}
          </Typography.Text>
          <Table
            size="small"
            pagination={false}
            scroll={{ x: 520 }}
            rowKey={(rule) =>
              `${rule.pattern}-${rule.target ?? ""}-${rule.dns ?? ""}`
            }
            dataSource={plan.rules}
            columns={[
              {
                title: "#",
                width: 48,
                render: (_, __, index) => `#${index + 1}`,
              },
              {
                title: t("policy.inspector.mergedPattern"),
                width: 210,
                render: (_, rule) => (
                  <code className="policy-mono">{rule.pattern}</code>
                ),
              },
              {
                title: t("policy.inspector.mergedAction"),
                render: (_, rule) => renderRuleActions(rule, t),
              },
            ]}
          />
        </div>
      );
    }

    if (item.kind === "set") {
      const setEntity = doc.sets.find(
        (entry) => String(entry.id ?? "") === item.rawId,
      );
      if (!setEntity) return null;
      const entries = getSetEntries(setEntity);
      const hasIp = entries.some((entry) => isIpOrCidr(entry));
      return (
        <div className="policy-callout" style={{ marginBottom: 14 }}>
          <div>
            <strong>{t("policy.impact.setInline")}</strong>
            {entries.length > 0
              ? entries.map((entry, index) => (
                  <span key={entry}>
                    {index > 0 ? " · " : null}
                    <code className="policy-mono">{entry}</code>
                  </span>
                ))
              : "—"}
          </div>
          <div>
            <strong>{t("policy.impact.setSrs")}</strong>
            {setEntity.srs ? (
              <code className="policy-mono">{String(setEntity.srs)}</code>
            ) : (
              "—"
            )}
          </div>
          {hasIp && (
            <div style={{ color: "var(--policy-amber-ink)" }}>
              {t("policy.impact.setIpWarning")}
            </div>
          )}
        </div>
      );
    }

    if (item.kind === "route" && item.routeIndex !== undefined) {
      const route = doc.routes[item.routeIndex];
      if (!route) return null;
      return (
        <div className="policy-callout" style={{ marginBottom: 14 }}>
          <div>
            {t("policy.impact.routeNote", {
              rank: item.routeIndex + 1,
              set: String(route.set ?? ""),
              group: String(route.group ?? ""),
              transport: String(route.transport ?? "standard"),
            })}
            <RawSymbol
              value={`transport=${String(route.transport ?? "standard")}`}
            />
          </div>
        </div>
      );
    }

    if (item.kind === "group") {
      const group = doc.groups.find(
        (entry) => String(entry.id ?? "") === item.rawId,
      );
      if (!group) return null;
      return (
        <div className="policy-callout" style={{ marginBottom: 14 }}>
          <div>
            {t("policy.impact.groupNote", {
              mode: String(group.mode ?? "select"),
              defaultTarget: formatTargetLabel(String(group.default ?? ""), t),
            })}
            <RawSymbol value={`default=${String(group.default ?? "")}`} />
          </div>
        </div>
      );
    }

    const node = doc.nodes.find(
      (entry) => String(entry.id ?? "") === item.rawId,
    );
    if (!node) return null;
    return (
      <div className="policy-callout" style={{ marginBottom: 14 }}>
        <div>
          {t("policy.impact.nodeEndpoint", {
            endpoint: String(node.endpoint ?? ""),
            credential: String(node.credential ?? ""),
          })}
        </div>
      </div>
    );
  }

  return (
    <div className="policy-impact-split" data-testid="policy-impact-workspace">
      <aside className="policy-panel">
        <div className="policy-panel-head">
          <div>
            <Typography.Title level={5} style={{ margin: 0 }}>
              {t("policy.impact.selectTitle")}
            </Typography.Title>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              {t("policy.impact.selectSub")}
            </Typography.Text>
          </div>
        </div>
        <div className="policy-panel-body">
          <Flex vertical gap={12}>
            {grouped.map((group) => (
              <div key={group.kind}>
                <Typography.Text
                  type="secondary"
                  strong
                  style={{
                    display: "block",
                    fontSize: 11,
                    textTransform: "uppercase",
                    marginBottom: 6,
                  }}
                >
                  {group.title}
                </Typography.Text>
                {group.entries.map((entry) => (
                  <button
                    key={entry.id}
                    type="button"
                    className="policy-impact-item"
                    aria-pressed={current.id === entry.id}
                    data-testid={`policy-impact-item-${entry.id}`}
                    onClick={() => setSelectedId(entry.id)}
                  >
                    <strong>
                      {entry.title}
                      <RawSymbol value={entry.rawId} />
                    </strong>
                    <Typography.Text type="secondary" style={{ fontSize: 11.5 }}>
                      {entry.subtitle}
                    </Typography.Text>
                  </button>
                ))}
              </div>
            ))}
          </Flex>
        </div>
      </aside>

      <section
        className="policy-panel policy-animate-enter"
        key={current.id}
        aria-live="polite"
        data-testid="policy-impact-detail"
      >
        <div className="policy-panel-head">
          <div>
            <Space wrap size={8}>
              <Typography.Title level={5} style={{ margin: 0 }}>
                {current.title}
                <RawSymbol value={current.rawId} />
              </Typography.Title>
              <span className="policy-pill policy-pill-blue">
                {t("policy.impact.priorityBadge", {
                  step: current.priorityStep,
                })}
              </span>
            </Space>
          </div>
          <Button
            size="small"
            icon={<EditOutlined />}
            onClick={() => onOpenConfigSection(KIND_TO_SECTION[current.kind])}
          >
            {t("policy.impact.editInConfig")}
          </Button>
        </div>

        <div className="policy-panel-body">
          <Typography.Text
            type="secondary"
            strong
            style={{ display: "block", fontSize: 12 }}
          >
            {t("policy.impact.priorityTitle")}
          </Typography.Text>
          <ol className="policy-priority-bar">
            {prioritySteps.map((label, index) => {
              const isCurrent = index + 1 === current.priorityStep;
              return (
                <li
                  key={label}
                  className={`policy-priority-step${isCurrent ? " is-current" : ""}`}
                  aria-current={isCurrent ? "step" : undefined}
                >
                  {label}
                </li>
              );
            })}
          </ol>

          {renderEntityDetail(current)}

          <Typography.Text
            strong
            style={{ display: "block", marginBottom: 8, fontSize: 13 }}
          >
            {t("policy.impact.matrixTitle")}
          </Typography.Text>
          <Table<DevicePolicyImpact>
            size="small"
            rowKey={(entry) => entry.device.rowKey}
            pagination={false}
            scroll={{ x: 660 }}
            dataSource={impacts}
            columns={[
              {
                title: t("policy.impact.colDevice"),
                width: 190,
                render: (_, entry) => (
                  <div>
                    <strong>
                      {entry.device.name || entry.device.identityKey}
                    </strong>
                    <div
                      style={{
                        fontSize: 11.5,
                        color: "var(--policy-ink-muted)",
                      }}
                    >
                      {protocols[entry.device.protocol] ?? entry.device.protocol}
                      {entry.device.listenerPort
                        ? ` · :${entry.device.listenerPort}`
                        : ""}
                    </div>
                  </div>
                ),
              },
              {
                title: t("policy.impact.colStatus"),
                width: 185,
                render: (_, entry) => (
                  <span className={statusPillClass(entry.status)}>
                    {t(
                      `policy.impact.status.${entry.status}` as TranslationKey,
                    )}
                  </span>
                ),
              },
              {
                title: t("policy.impact.colReason"),
                render: (_, entry) =>
                  t(
                    `policy.impact.reason.${entry.reasonCode}` as TranslationKey,
                    entry.detailParams,
                  ),
              },
              {
                title: t("policy.impact.colAction"),
                width: 120,
                render: (_, entry) => (
                  <Button
                    size="small"
                    icon={<RadarChartOutlined />}
                    onClick={() => onJumpToDevice(entry.device.rowKey)}
                  >
                    {t("policy.impact.jumpTrace")}
                  </Button>
                ),
              },
            ]}
          />
        </div>
      </section>
    </div>
  );
}
