import { useMemo, useRef, useState, type KeyboardEvent } from "react";
import { Link } from "react-router-dom";
import { Button, Flex, Segmented, Space, Table, Typography } from "antd";
import {
  ApiOutlined,
  RadarChartOutlined,
  SettingOutlined,
  UnorderedListOutlined,
} from "@ant-design/icons";
import type { Observed, Policy } from "../../api/policy";
import { protocols, transport } from "../../api/listeners";
import { useI18n, type TranslationKey } from "../../i18n";
import { ALL_ROLES, buildFeedUrls, type DeviceView } from "./model";
import {
  AttentionPill,
  RawSymbol,
  formatApplyBadge,
  formatAttentionNote,
  formatEpochSeconds,
  formatFetchBadge,
  formatRoleLabel,
  formatTargetLabel,
  renderRuleActions,
} from "./helpers";
import DualTrackPanel from "./DualTrackPanel";

export type StageId = 1 | 2 | 3 | 4;

interface DeviceStageTraceProps {
  doc: Policy;
  publishedRevision: number;
  dirty: boolean;
  device: DeviceView;
  observed: Observed | undefined;
  selectedStage: StageId;
  layerSummary: string;
  onSelectStage: (stage: StageId) => void;
  onOpenConfigSection: (section: string) => void;
  onOpenDeviceGuide: (deviceKey: string) => void;
}

function ConnectorArrow({ highlighted }: { highlighted: boolean }) {
  return (
    <div
      aria-hidden="true"
      className={`policy-connector-slot${highlighted ? " is-highlighted" : ""}`}
    >
      <svg width="24" height="24" viewBox="0 0 24 24" fill="none">
        <line
          x1="2"
          y1="12"
          x2="17"
          y2="12"
          stroke="currentColor"
          strokeWidth="1.6"
          strokeLinecap="round"
        />
        <polyline
          points="13,7 19,12 13,17"
          stroke="currentColor"
          strokeWidth="1.6"
          strokeLinecap="round"
          strokeLinejoin="round"
        />
        <circle
          className="policy-connector-dot"
          cx="10"
          cy="12"
          r="2.2"
          fill="var(--policy-blue)"
        />
      </svg>
    </div>
  );
}

export default function DeviceStageTrace({
  doc,
  publishedRevision,
  dirty,
  device,
  observed,
  selectedStage,
  layerSummary,
  onSelectStage,
  onOpenConfigSection,
  onOpenDeviceGuide,
}: DeviceStageTraceProps) {
  const { t } = useI18n();
  const [viewMode, setViewMode] = useState<"flow" | "list">("flow");
  const stageRefs = useRef<Record<StageId, HTMLButtonElement | null>>({
    1: null,
    2: null,
    3: null,
    4: null,
  });
  const feedUrls = useMemo(() => buildFeedUrls(), []);

  const isAuto = device.enabled && device.target === "auto";
  const shadowsCount = device.mergedRules.filter(
    (entry) => entry.shadowsPattern !== null,
  ).length;
  const fetchBadge = formatFetchBadge(device, publishedRevision, t);
  const applyBadge = formatApplyBadge(device, t);
  const protocolName = protocols[device.protocol] ?? device.protocol;

  const stages = [
    {
      id: 1 as StageId,
      title: t("policy.trace.stage1Title"),
      badge: isAuto
        ? t("policy.trace.stage1BadgeLayers")
        : t("policy.trace.stage1BadgeFixed"),
      badgeClass: isAuto
        ? "policy-pill policy-pill-blue"
        : "policy-pill policy-pill-neutral",
      items: isAuto
        ? [
            {
              text: t("policy.trace.stage1AccountRules", {
                count: device.assignment?.rules.length ?? 0,
              }),
              tone:
                device.attentionKind === "shared_only" &&
                (device.assignment?.rules.length ?? 0) > 0
                  ? "warn"
                  : "",
            },
            {
              text: device.plan
                ? t("policy.trace.stage1Plan", { plan: device.plan.id })
                : t("policy.trace.stage1PlanNone"),
              tone:
                device.attentionKind === "shared_only" && device.plan
                  ? "warn"
                  : "",
            },
            {
              text: t("policy.trace.stage1Routes", { count: doc.routes.length }),
              tone: "",
            },
            { text: t("policy.trace.stage1Fallback"), tone: "" },
          ]
        : [
            {
              text: t("policy.trace.stage1GateItem", {
                target: formatTargetLabel(device.target, t),
              }),
              tone: "warn",
            },
            { text: t("policy.trace.stage1ShortCircuited"), tone: "muted" },
          ],
      summary: isAuto
        ? layerSummary
        : t("policy.trace.stage1GateItem", {
            target: formatTargetLabel(device.target, t),
          }),
    },
    {
      id: 2 as StageId,
      title: t("policy.trace.stage2Title"),
      badge: isAuto
        ? t("policy.trace.stage2BadgeCount", {
            count: device.mergedRules.length,
          })
        : t("policy.trace.stage2BadgeFixed"),
      badgeClass: isAuto
        ? "policy-pill policy-pill-teal"
        : "policy-pill policy-pill-neutral",
      items: isAuto
        ? [
            { text: t("policy.trace.stage2Dimension"), tone: "" },
            {
              text:
                shadowsCount > 0
                  ? t("policy.trace.stage2Shadows", { count: shadowsCount })
                  : t("policy.trace.stage2Projection"),
              tone: "",
            },
            { text: t("policy.trace.stage2Caveat"), tone: "warn" },
          ]
        : [
            { text: t("policy.trace.stage2FixedNote"), tone: "" },
            { text: t("policy.trace.stage2NoProjection"), tone: "muted" },
          ],
      summary: isAuto
        ? t("policy.trace.stage2Projection")
        : t("policy.trace.stage2FixedNote"),
    },
    {
      id: 3 as StageId,
      title: t("policy.trace.stage3Title"),
      badge: device.managed
        ? t("policy.trace.stage3BadgeManaged")
        : t("policy.trace.stage3BadgeStartup"),
      badgeClass: device.managed
        ? "policy-pill policy-pill-teal"
        : "policy-pill policy-pill-neutral",
      items: [
        {
          text: t("policy.trace.stage3Protocol", {
            protocol: `${protocolName}${transport[device.protocol] ? ` · ${transport[device.protocol]}` : ""}`,
          }),
          tone: "",
        },
        {
          text: device.needsTuic
            ? t("policy.trace.stage3TuicMissing")
            : device.available && device.listenerPort
              ? t("policy.trace.stage3ListenerUp", {
                  port: device.listenerPort,
                })
              : t("policy.trace.stage3ListenerDown"),
          tone: device.needsTuic || !device.available ? "danger" : "",
        },
        {
          text: t("policy.trace.stage3FeedsObserved", {
            shared: device.fetches.sharedCount,
            account: device.fetches.policyCount,
          }),
          tone: device.attentionKind === "shared_only" ? "warn" : "",
        },
        ...(device.hasIdConflict
          ? [{ text: t("policy.trace.stage3IdConflict"), tone: "danger" }]
          : []),
      ],
      summary: `${protocolName}${device.listenerPort ? `:${device.listenerPort}` : ""} · ${device.fetches.sharedCount}/5 + ${device.fetches.policyCount}/10`,
    },
    {
      id: 4 as StageId,
      title: t("policy.trace.stage4Title"),
      badge: t(`policy.attention.${device.attentionKind}` as TranslationKey),
      badgeClass:
        device.attentionKind === "listener_blocked" ||
        device.attentionKind === "version_mixed"
          ? "policy-pill policy-pill-danger"
          : device.attentionKind === "fetched_unconfirmed"
            ? "policy-pill policy-pill-amber-dashed"
            : "policy-pill policy-pill-amber",
      items: [
        {
          text: t("policy.trace.stage4Published", { rev: publishedRevision }),
          tone: "",
        },
        {
          text: t("policy.trace.stage4Fetched", { text: fetchBadge.text }),
          tone:
            device.attentionKind === "listener_blocked" ||
            device.attentionKind === "version_mixed"
              ? "danger"
              : device.attentionKind === "behind_revision" ||
                  device.attentionKind === "shared_only" ||
                  device.attentionKind === "partial_fetch"
                ? "warn"
                : "",
        },
        {
          text: t("policy.trace.stage4Apply", { text: applyBadge.text }),
          tone: isAuto ? "warn" : "",
        },
        {
          text: t("policy.trace.stage4Observed", {
            count: device.observed?.decisions ?? 0,
          }),
          tone: "",
        },
      ],
      summary: `${fetchBadge.text} · ${applyBadge.text}`,
    },
  ];

  function handleStageKeyDown(
    event: KeyboardEvent<HTMLButtonElement>,
    stage: StageId,
  ) {
    let next: StageId | null = null;
    if (event.key === "ArrowRight" || event.key === "ArrowDown") {
      next = stage < 4 ? ((stage + 1) as StageId) : 1;
    } else if (event.key === "ArrowLeft" || event.key === "ArrowUp") {
      next = stage > 1 ? ((stage - 1) as StageId) : 4;
    } else if (event.key === "Home") {
      next = 1;
    } else if (event.key === "End") {
      next = 4;
    }
    if (next !== null) {
      event.preventDefault();
      onSelectStage(next);
      stageRefs.current[next]?.focus();
    }
  }

  const stageTitles: Record<StageId, string> = {
    1: t("policy.trace.stage1Title"),
    2: t("policy.trace.stage2Title"),
    3: t("policy.trace.stage3Title"),
    4: t("policy.trace.stage4Title"),
  };
  const stageSubs: Record<StageId, string> = {
    1: t("policy.inspector.sub1", { name: device.name || device.identityKey }),
    2: t("policy.inspector.sub2"),
    3: t("policy.inspector.sub3"),
    4: t("policy.inspector.sub4"),
  };

  return (
    <section
      className="policy-panel policy-animate-enter"
      key={device.rowKey}
      aria-label={t("policy.trace.title", {
        name: device.name || device.identityKey,
      })}
      data-testid="policy-device-trace"
    >
      <div className="policy-panel-head">
        <div>
          <Space wrap size={8}>
            <Typography.Title level={5} style={{ margin: 0 }}>
              {t("policy.trace.title", {
                name: device.name || device.identityKey,
              })}
            </Typography.Title>
            <AttentionPill kind={device.attentionKind} t={t} />
          </Space>
          <Typography.Text
            type="secondary"
            style={{ display: "block", fontSize: 12, marginTop: 2 }}
          >
            {device.managed
              ? t("policy.trace.subtitleManaged", {
                  identity: device.identityKey,
                })
              : t("policy.trace.subtitleStartup", {
                  identity: device.identityKey,
                })}
          </Typography.Text>
        </div>
        <Segmented
          aria-label={t("policy.trace.viewAria")}
          value={viewMode}
          onChange={(value) => setViewMode(value as "flow" | "list")}
          options={[
            {
              value: "flow",
              icon: <RadarChartOutlined />,
              label: t("policy.trace.viewFlow"),
            },
            {
              value: "list",
              icon: <UnorderedListOutlined />,
              label: t("policy.trace.viewList"),
            },
          ]}
        />
      </div>

      <div className="policy-panel-body">
        <div className="policy-tracker-split">
          <div style={{ minWidth: 0 }}>
            {viewMode === "list" ? (
              <Table
                size="small"
                pagination={false}
                scroll={{ x: "max-content" }}
                data-testid="policy-accessible-stage-list"
                aria-label={t("policy.trace.listAria")}
                rowKey="id"
                dataSource={stages}
                rowClassName={(stage) =>
                  selectedStage === stage.id ? "policy-table-row-selected" : ""
                }
                onRow={(stage) => ({
                  onClick: () => onSelectStage(stage.id),
                  onKeyDown: (event) => {
                    if (event.key === "Enter" || event.key === " ") {
                      event.preventDefault();
                      onSelectStage(stage.id);
                    }
                  },
                  tabIndex: 0,
                  style: { cursor: "pointer" },
                })}
                columns={[
                  {
                    title: t("policy.trace.listColStage"),
                    render: (_, stage) => (
                      <strong>
                        {t("policy.trace.stageLabel", { num: stage.id })}
                      </strong>
                    ),
                  },
                  {
                    title: t("policy.trace.listColName"),
                    dataIndex: "title",
                    render: (title: string) => <strong>{title}</strong>,
                  },
                  {
                    title: t("policy.trace.listColStatus"),
                    render: (_, stage) => (
                      <span className={stage.badgeClass}>{stage.badge}</span>
                    ),
                  },
                  {
                    title: t("policy.trace.listColSummary"),
                    dataIndex: "summary",
                  },
                  {
                    title: t("policy.trace.listColAction"),
                    render: (_, stage) => (
                      <Button
                        size="small"
                        type={
                          selectedStage === stage.id ? "primary" : "default"
                        }
                        onClick={(event) => {
                          event.stopPropagation();
                          onSelectStage(stage.id);
                        }}
                      >
                        {selectedStage === stage.id
                          ? t("policy.trace.listInspecting")
                          : t("policy.trace.listInspect")}
                      </Button>
                    ),
                  },
                ]}
              />
            ) : (
              <div
                className="policy-pipeline-track"
                role="group"
                aria-label={t("policy.trace.graphAria")}
                data-testid="policy-stage-graph"
              >
                {stages.map((stage, index) => {
                  const active = selectedStage === stage.id;
                  return (
                    <div key={stage.id} style={{ display: "contents" }}>
                      <button
                        ref={(node) => {
                          stageRefs.current[stage.id] = node;
                        }}
                        type="button"
                        className={`policy-stage-node${active ? "" : " is-dimmed"}`}
                        aria-pressed={active}
                        data-testid={`policy-stage-node-${stage.id}`}
                        onClick={() => onSelectStage(stage.id)}
                        onKeyDown={(event) =>
                          handleStageKeyDown(event, stage.id)
                        }
                      >
                        <div className="policy-stage-header">
                          <span className="policy-stage-num">
                            {t("policy.trace.stageLabel", { num: stage.id })}
                          </span>
                          <span className={stage.badgeClass}>{stage.badge}</span>
                        </div>
                        <h3 className="policy-stage-title">{stage.title}</h3>
                        <ul className="policy-stage-list">
                          {stage.items.map((item, itemIndex) => (
                            <li
                              key={itemIndex}
                              className={`policy-stage-item${
                                item.tone ? ` is-${item.tone}` : ""
                              }`}
                            >
                              {item.text}
                            </li>
                          ))}
                        </ul>
                        <div className="policy-stage-footer">
                          {active
                            ? t("policy.trace.stageActiveHint")
                            : t("policy.trace.stageClickHint")}
                        </div>
                      </button>
                      {index < stages.length - 1 && (
                        <ConnectorArrow
                          highlighted={
                            selectedStage === stage.id ||
                            selectedStage === stage.id + 1
                          }
                        />
                      )}
                    </div>
                  );
                })}
              </div>
            )}

            <DualTrackPanel
              doc={doc}
              publishedRevision={publishedRevision}
              dirty={dirty}
              device={device}
              observed={observed}
            />
          </div>

          <aside
            className="policy-inspector policy-animate-enter"
            key={`${device.rowKey}-stage-${selectedStage}`}
            aria-label={t("policy.inspector.title", {
              num: selectedStage,
              title: stageTitles[selectedStage],
            })}
            data-testid="policy-stage-inspector"
          >
            <div
              className="policy-panel-head"
              style={{ background: "var(--policy-bg-surface)" }}
            >
              <div>
                <Typography.Title level={5} style={{ margin: 0 }}>
                  {t("policy.inspector.title", {
                    num: selectedStage,
                    title: stageTitles[selectedStage],
                  })}
                </Typography.Title>
                <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                  {stageSubs[selectedStage]}
                </Typography.Text>
              </div>
            </div>
            <div className="policy-panel-body" aria-live="polite">
              {selectedStage === 1 && (
                <>
                  {!isAuto && (
                    <div
                      className="policy-callout policy-callout-amber"
                      style={{ marginBottom: 12 }}
                    >
                      <strong>{formatTargetLabel(device.target, t)}</strong>
                      <span>{t("policy.dual.simWarnFixed")}</span>
                    </div>
                  )}
                  <dl className="policy-kv-list">
                    <dt>{t("policy.inspector.gateLabel")}</dt>
                    <dd>
                      <strong>{formatTargetLabel(device.target, t)}</strong>
                      <RawSymbol value={`target=${device.target}`} />
                    </dd>
                    <dt>{t("policy.inspector.accountRulesLabel")}</dt>
                    <dd>
                      {device.assignment && device.assignment.rules.length > 0
                        ? device.assignment.rules.map((rule, index) => (
                            <div key={`${rule.pattern}-${index}`}>
                              <code className="policy-mono">{rule.pattern}</code>{" "}
                              · {renderRuleActions(rule, t)}
                            </div>
                          ))
                        : t("policy.inspector.noRules")}
                    </dd>
                    <dt>{t("policy.inspector.planLabel")}</dt>
                    <dd>
                      {device.plan ? (
                        <>
                          <strong>{device.plan.id}</strong> (
                          {device.plan.rules.length})
                          <RawSymbol value={`plan=${device.plan.id}`} />
                        </>
                      ) : (
                        t("policy.inspector.noRules")
                      )}
                    </dd>
                    <dt>{t("policy.inspector.routesLabel")}</dt>
                    <dd>
                      {doc.routes.length > 0
                        ? doc.routes.map((route, index) => {
                            const group = doc.groups.find(
                              (item) =>
                                String(item.id) === String(route.group ?? ""),
                            );
                            return (
                              <div key={`${String(route.set)}-${index}`}>
                                #{index + 1} <strong>{String(route.set)}</strong>{" "}
                                → {String(route.group)}
                                {group?.default ? (
                                  <>
                                    {" "}
                                    (
                                    {formatTargetLabel(
                                      String(group.default),
                                      t,
                                    )}
                                    <RawSymbol
                                      value={`default=${String(group.default)}`}
                                    />
                                    )
                                  </>
                                ) : null}
                              </div>
                            );
                          })
                        : t("policy.inspector.noRules")}
                    </dd>
                    <dt>{t("policy.inspector.fallbackLabel")}</dt>
                    <dd>
                      <div>
                        {t("policy.inspector.fallbackClient")}
                        <RawSymbol value="final: DIRECT" />
                      </div>
                      <div>
                        {t("policy.inspector.fallbackGateway")}
                        <RawSymbol value="inherit" />
                      </div>
                      <div>
                        {t("policy.inspector.fallbackTrojan")}
                        <RawSymbol value="final: auto" />
                      </div>
                    </dd>
                  </dl>
                  <details className="policy-fold">
                    <summary>{t("policy.inspector.rawJsonFold")}</summary>
                    <pre>
                      {JSON.stringify(
                        {
                          gate: {
                            managed: device.managed,
                            enabled: device.enabled,
                            target: device.target,
                          },
                          assignment: device.assignment,
                          plan: device.plan,
                          shared_routes_count: doc.routes.length,
                        },
                        null,
                        2,
                      )}
                    </pre>
                  </details>
                </>
              )}

              {selectedStage === 2 &&
                (!isAuto ? (
                  <div className="policy-callout">
                    {t("policy.trace.stage2FixedNote")}
                  </div>
                ) : (
                  <>
                    {device.mergedRules.length > 0 ? (
                      <Table
                        size="small"
                        pagination={false}
                        scroll={{ x: "max-content" }}
                        rowKey={(entry) =>
                          `${entry.source}-${entry.planId ?? ""}-${entry.pattern}`
                        }
                        dataSource={device.mergedRules}
                        columns={[
                          {
                            title: t("policy.inspector.mergedPattern"),
                            render: (_, entry) => (
                              <code className="policy-mono">
                                {entry.pattern}
                              </code>
                            ),
                          },
                          {
                            title: t("policy.inspector.mergedAction"),
                            render: (_, entry) => (
                              <div>
                                <div>
                                  <strong>
                                    {entry.source === "assignment"
                                      ? t("policy.inspector.sourceAssignment")
                                      : t("policy.inspector.sourcePlan", {
                                          plan: entry.planId ?? "",
                                        })}
                                  </strong>
                                </div>
                                <div>{renderRuleActions(entry.rule, t)}</div>
                              </div>
                            ),
                          },
                          {
                            title: t("policy.inspector.mergedNote"),
                            render: (_, entry) =>
                              entry.shadowsPattern
                                ? t("policy.inspector.shadowsNote", {
                                    pattern: entry.shadowsPattern,
                                  })
                                : entry.overriddenByPattern
                                  ? t("policy.inspector.overriddenNote", {
                                      pattern: entry.overriddenByPattern,
                                    })
                                  : t("policy.inspector.normalNote"),
                          },
                        ]}
                      />
                    ) : (
                      <div className="policy-callout">
                        {t("policy.inspector.noOverrides")}
                      </div>
                    )}
                    <div className="policy-callout" style={{ marginTop: 12 }}>
                      <strong>{t("policy.inspector.dualEndTitle")}</strong>
                      <div>{t("policy.inspector.dualEnd1")}</div>
                      <div>{t("policy.inspector.dualEnd2")}</div>
                      <div>{t("policy.inspector.dualEnd3")}</div>
                    </div>
                    <details className="policy-fold">
                      <summary>{t("policy.inspector.feedUrlsFold")}</summary>
                      <pre>
                        {feedUrls
                          .map((entry) => `${entry.role.feed} -> ${entry.url}`)
                          .join("\n")}
                      </pre>
                    </details>
                  </>
                ))}

              {selectedStage === 3 && (
                <>
                  <dl className="policy-kv-list" style={{ marginBottom: 12 }}>
                    <dt>{t("policy.inspector.deviceName")}</dt>
                    <dd>
                      <strong>{device.name || device.identityKey}</strong>
                      <RawSymbol value={device.identityKey} />
                    </dd>
                    <dt>{t("policy.inspector.protocol")}</dt>
                    <dd>
                      {protocolName}
                      {transport[device.protocol]
                        ? ` · ${transport[device.protocol]}`
                        : ""}
                      {device.listenerPort ? ` · :${device.listenerPort}` : ""}
                    </dd>
                    <dt>{t("policy.inspector.storeFace")}</dt>
                    <dd>
                      {device.managed
                        ? t("policy.inspector.storeManaged")
                        : t("policy.inspector.storeStartup")}
                    </dd>
                    <dt>{t("policy.inspector.exportBoundary")}</dt>
                    <dd>{t("policy.inspector.exportNote")}</dd>
                  </dl>
                  {device.needsTuic && (
                    <div
                      className="policy-callout policy-callout-danger"
                      style={{ marginBottom: 12 }}
                    >
                      <strong>{t("policy.alert.needsTuic")}</strong>
                      <span>
                        {t("policy.attentionNote.listener_blocked_tuic")}
                      </span>
                    </div>
                  )}
                  <Space wrap>
                    <Button
                      size="small"
                      icon={<SettingOutlined />}
                      onClick={() => onOpenConfigSection("accounts")}
                    >
                      {t("policy.inspector.openAccountsBtn")}
                    </Button>
                    <Link to="/settings?tab=proxy">
                      <Button size="small" icon={<ApiOutlined />}>
                        {t("policy.inspector.openListenersBtn")}
                      </Button>
                    </Link>
                    <Button
                      size="small"
                      onClick={() => onOpenDeviceGuide(device.rowKey)}
                    >
                      {t("policy.inspector.openGuideBtn")}
                    </Button>
                  </Space>
                </>
              )}

              {selectedStage === 4 && (
                <>
                  <div
                    className={`policy-callout ${
                      device.attentionKind === "listener_blocked" ||
                      device.attentionKind === "version_mixed"
                        ? "policy-callout-danger"
                        : "policy-callout-amber"
                    }`}
                    style={{ marginBottom: 12 }}
                  >
                    <Flex align="center" justify="space-between" gap={8} wrap>
                      <AttentionPill kind={device.attentionKind} t={t} />
                      <Button
                        size="small"
                        onClick={() => onOpenDeviceGuide(device.rowKey)}
                      >
                        {t("policy.table.guideBtn")}
                      </Button>
                    </Flex>
                    <div>
                      {formatAttentionNote(device, publishedRevision, t)}
                    </div>
                  </div>
                  <dl className="policy-kv-list" style={{ marginBottom: 12 }}>
                    <dt>{t("policy.inspector.tristate1")}</dt>
                    <dd>
                      <span className="policy-pill policy-pill-teal">
                        {t("policy.table.statePublished", {
                          rev: publishedRevision,
                        })}
                      </span>
                    </dd>
                    <dt>{t("policy.inspector.tristate2")}</dt>
                    <dd>
                      <span className={fetchBadge.className}>
                        {fetchBadge.text}
                      </span>
                    </dd>
                    <dt>{t("policy.inspector.tristate3")}</dt>
                    <dd>
                      <span className={applyBadge.className}>
                        {applyBadge.text}
                      </span>
                    </dd>
                  </dl>
                  {isAuto && (
                    <>
                      <Typography.Text strong style={{ fontSize: 12 }}>
                        {t("policy.inspector.ledgerTitle")}
                      </Typography.Text>
                      <div
                        className="policy-feeds-grid"
                        data-testid="policy-feeds-ledger"
                      >
                        {ALL_ROLES.map((role) => {
                          const record = device.fetches.roles[role.key];
                          const stateClass = !record
                            ? "is-missing"
                            : record.revision === publishedRevision
                              ? "is-ok"
                              : "is-stale";
                          return (
                            <div
                              key={role.key}
                              className={`policy-feed-cell ${stateClass}`}
                            >
                              <strong>
                                {formatRoleLabel(role.key, t)}
                                <RawSymbol value={role.key} />
                              </strong>
                              <span className="policy-mono">
                                {record
                                  ? `v${record.revision} · ${formatEpochSeconds(record.time)}`
                                  : t("policy.inspector.ledgerMissing")}
                              </span>
                            </div>
                          );
                        })}
                      </div>
                      <Typography.Text
                        type="secondary"
                        style={{
                          display: "block",
                          fontSize: 11.5,
                          marginTop: 8,
                        }}
                      >
                        {t("policy.inspector.ledgerHint")}
                      </Typography.Text>
                    </>
                  )}
                </>
              )}
            </div>
          </aside>
        </div>
      </div>
    </section>
  );
}
