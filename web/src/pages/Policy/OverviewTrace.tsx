import { useMemo, useState } from "react";
import { Link } from "react-router-dom";
import { Alert, Button, Empty, Flex, Modal, Space, Table, Typography } from "antd";
import { QuestionCircleOutlined, SettingOutlined } from "@ant-design/icons";
import type { Observed, Policy } from "../../api/policy";
import { protocols } from "../../api/listeners";
import { useI18n } from "../../i18n";
import type {
  AttentionKind,
  DeviceView,
  PolicyOverviewStats,
} from "./model";
import {
  AttentionPill,
  RawSymbol,
  formatApplyBadge,
  formatAttentionNote,
  formatBytes,
  formatFetchBadge,
  formatTargetLabel,
} from "./helpers";
import DeviceStageTrace, { type StageId } from "./DeviceStageTrace";

type FilterKey = "all" | AttentionKind;

interface OverviewTraceProps {
  doc: Policy;
  publishedRevision: number;
  dirty: boolean;
  showRaw?: boolean;
  deviceViews: DeviceView[];
  overviewStats: PolicyOverviewStats;
  observed: Observed | undefined;
  devicesError: string;
  statsError: string;
  selectedDeviceKey: string | null;
  selectedStage: StageId;
  onSelectDevice: (rowKey: string) => void;
  onSelectStage: (stage: StageId) => void;
  onOpenConfigSection: (section: string) => void;
}

export default function OverviewTrace({
  doc,
  publishedRevision,
  dirty,
  showRaw = false,
  deviceViews,
  overviewStats,
  observed,
  devicesError,
  statsError,
  selectedDeviceKey,
  selectedStage,
  onSelectDevice,
  onSelectStage,
  onOpenConfigSection,
}: OverviewTraceProps) {
  const { t } = useI18n();
  const [filter, setFilter] = useState<FilterKey>("all");
  const [guideModal, setGuideModal] = useState<
    { kind: "unconfirmed" } | { kind: "device"; deviceKey: string } | null
  >(null);

  const filteredDevices = useMemo(
    () =>
      deviceViews.filter(
        (device) => filter === "all" || device.attentionKind === filter,
      ),
    [deviceViews, filter],
  );

  const selectedDevice = useMemo(() => {
    if (selectedDeviceKey) {
      const found = filteredDevices.find(
        (device) => device.rowKey === selectedDeviceKey,
      );
      if (found) return found;
      const globalFound = deviceViews.find(
        (device) => device.rowKey === selectedDeviceKey,
      );
      if (globalFound && filter === "all") return globalFound;
    }
    return filteredDevices[0] ?? deviceViews[0] ?? null;
  }, [deviceViews, filter, filteredDevices, selectedDeviceKey]);

  const filterChips: Array<{
    key: FilterKey;
    label: string;
    count: number;
    tone?: "danger" | "amber";
  }> = [
    {
      key: "all",
      label: t("policy.overview.filterAll"),
      count: overviewStats.totalDevices,
    },
    {
      key: "listener_blocked",
      label: t("policy.overview.filterListenerBlocked"),
      count: overviewStats.countsByAttention.listener_blocked,
      tone: "danger",
    },
    {
      key: "version_mixed",
      label: t("policy.overview.filterVersionMixed"),
      count: overviewStats.countsByAttention.version_mixed,
      tone: "danger",
    },
    {
      key: "behind_revision",
      label: t("policy.overview.filterBehindRevision"),
      count: overviewStats.countsByAttention.behind_revision,
      tone: "amber",
    },
    {
      key: "shared_only",
      label: t("policy.overview.filterSharedOnly"),
      count: overviewStats.countsByAttention.shared_only,
      tone: "amber",
    },
    {
      key: "partial_fetch",
      label: t("policy.overview.filterPartialFetch"),
      count: overviewStats.countsByAttention.partial_fetch,
      tone: "amber",
    },
    {
      key: "no_fetch_recorded",
      label: t("policy.overview.filterNoRecord"),
      count: overviewStats.countsByAttention.no_fetch_recorded,
    },
    {
      key: "fetched_unconfirmed",
      label: t("policy.overview.filterFetchedUnconfirmed"),
      count: overviewStats.countsByAttention.fetched_unconfirmed,
    },
    {
      key: "fixed_or_disabled",
      label: t("policy.overview.filterFixedOrDisabled"),
      count: overviewStats.countsByAttention.fixed_or_disabled,
    },
  ];

  function renderLayerSummary(device: DeviceView): string {
    if (!device.enabled || device.target === "deny") {
      return t("policy.table.layerDisabled");
    }
    if (device.target === "inherit") {
      return t("policy.table.layerInherit");
    }
    if (device.target !== "auto") {
      return t("policy.table.layerFixed");
    }
    const parts: string[] = [];
    if (device.assignment && device.assignment.rules.length > 0) {
      parts.push(
        t("policy.table.layerAssignment", {
          count: device.assignment.rules.length,
        }),
      );
    }
    if (device.plan) {
      parts.push(t("policy.table.layerPlan", { plan: device.plan.id }));
    }
    parts.push(t("policy.table.layerRoutes", { count: doc.routes.length }));
    return parts.join(" → ");
  }

  const guideDevice =
    guideModal?.kind === "device"
      ? (deviceViews.find((item) => item.rowKey === guideModal.deviceKey) ??
        selectedDevice)
      : null;

  return (
    <Flex vertical gap={14} data-testid="policy-overview-workspace">
      <div className="policy-kpi-grid" data-testid="policy-kpi-grid">
        <div className="policy-kpi-card policy-kpi-teal">
          <div className="policy-kpi-label">
            {t("policy.kpi.publishedTitle")}
          </div>
          <div className="policy-kpi-value">v{publishedRevision}</div>
          <div className="policy-kpi-note">{t("policy.kpi.publishedNote")}</div>
        </div>
        <div className="policy-kpi-card policy-kpi-blue">
          <div className="policy-kpi-label">{t("policy.kpi.fetchedTitle")}</div>
          <div className="policy-kpi-value">
            {t("policy.kpi.fetchedValue", {
              fetched: overviewStats.fullyFetchedUnconfirmed,
              total: overviewStats.autoDevices,
            })}
          </div>
          <div className="policy-kpi-note">
            {t("policy.kpi.fetchedNote", { rev: publishedRevision })}
          </div>
        </div>
        <div className="policy-kpi-card policy-kpi-danger">
          <div className="policy-kpi-label">
            {t("policy.kpi.attentionTitle")}
          </div>
          <div className="policy-kpi-value">
            {t("policy.kpi.attentionValue", {
              count: overviewStats.attentionCount,
            })}
          </div>
          <div className="policy-kpi-note">
            {t("policy.kpi.attentionNote", {
              mixed: overviewStats.countsByAttention.version_mixed,
              behind: overviewStats.countsByAttention.behind_revision,
              sharedOnly: overviewStats.countsByAttention.shared_only,
              partial: overviewStats.countsByAttention.partial_fetch,
              blocked: overviewStats.countsByAttention.listener_blocked,
            })}
          </div>
        </div>
        <div className="policy-kpi-card policy-kpi-amber">
          <div className="policy-kpi-label">
            {t("policy.kpi.observedTitle")}
          </div>
          <div className="policy-kpi-value">
            {t("policy.kpi.observedValue", {
              active: overviewStats.observedActive,
              total: overviewStats.totalDevices,
            })}
          </div>
          <div className="policy-kpi-note">{t("policy.kpi.observedNote")}</div>
        </div>
      </div>

      {devicesError ? (
        <Alert
          type="warning"
          showIcon
          title={t("policy.alert.devicesUnavailable", { error: devicesError })}
        />
      ) : !overviewStats.hasSupportedListeners ? (
        <Alert
          type="info"
          showIcon
          title={t("policy.alert.emptyListeners")}
          action={
            <Link to="/settings?tab=proxy">
              <Button size="small" type="link">
                {t("policy.header.configureListeners")}
              </Button>
            </Link>
          }
        />
      ) : null}

      {overviewStats.needsTuicGlobal && (
        <Alert
          type="warning"
          showIcon
          title={t("policy.alert.needsTuic")}
          action={
            <Link to="/settings?tab=proxy">
              <Button size="small" type="link">
                {t("policy.header.configureListeners")}
              </Button>
            </Link>
          }
        />
      )}

      {statsError && (
        <Alert
          type="warning"
          showIcon
          title={t("policy.alert.statsUnavailable", { error: statsError })}
        />
      )}

      <section className="policy-panel">
        <div className="policy-panel-head">
          <div>
            <Typography.Title level={5} style={{ margin: 0 }}>
              {t("policy.overview.title")}
            </Typography.Title>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              {t("policy.overview.subtitle")}
            </Typography.Text>
          </div>
          <Space wrap>
            <Button
              size="small"
              icon={<SettingOutlined />}
              onClick={() => onOpenConfigSection("accounts")}
            >
              {t("policy.overview.manageAccounts")}
            </Button>
            <Button
              size="small"
              icon={<QuestionCircleOutlined />}
              onClick={() => setGuideModal({ kind: "unconfirmed" })}
            >
              {t("policy.overview.whyUnconfirmed")}
            </Button>
          </Space>
        </div>
        <div className="policy-panel-body">
          <div
            className="policy-filter-bar"
            role="group"
            aria-label={t("policy.overview.filterAria")}
            data-testid="policy-anomaly-filters"
          >
            {filterChips.map((chip) => (
              <button
                key={chip.key}
                type="button"
                className={`policy-filter-chip${
                  chip.tone === "danger"
                    ? " chip-danger"
                    : chip.tone === "amber"
                      ? " chip-amber"
                      : ""
                }`}
                aria-pressed={filter === chip.key}
                data-testid={`policy-filter-${chip.key}`}
                onClick={() => setFilter(chip.key)}
              >
                <span>{chip.label}</span>
                <strong>{chip.count}</strong>
              </button>
            ))}
          </div>

          {deviceViews.length === 0 ? (
            <Empty description={t("policy.overview.emptyDevices")}>
              <Button
                type="primary"
                onClick={() => onOpenConfigSection("accounts")}
              >
                {t("policy.overview.manageAccounts")}
              </Button>
            </Empty>
          ) : filteredDevices.length === 0 ? (
            <Empty description={t("policy.overview.emptyFiltered")} />
          ) : (
            <Table<DeviceView>
              size="small"
              rowKey="rowKey"
              dataSource={filteredDevices}
              pagination={{ hideOnSinglePage: true, pageSize: 10 }}
              scroll={{ x: 960 }}
              rowClassName={(record) =>
                selectedDevice?.rowKey === record.rowKey
                  ? "policy-table-row-selected"
                  : ""
              }
              onRow={(record) => ({
                onClick: () => onSelectDevice(record.rowKey),
                onKeyDown: (event) => {
                  if (event.key === "Enter" || event.key === " ") {
                    event.preventDefault();
                    onSelectDevice(record.rowKey);
                  }
                },
                tabIndex: 0,
                style: { cursor: "pointer" },
                "aria-selected": selectedDevice?.rowKey === record.rowKey,
              })}
              columns={[
                {
                  title: t("policy.table.device"),
                  width: 230,
                  render: (_, device) => (
                    <Flex vertical gap={3}>
                      <Space size={6} wrap>
                        <Typography.Text strong>
                          {device.name ||
                            (device.isAnonymous
                              ? t("policy.table.anonymousAccount")
                              : device.identityKey)}
                        </Typography.Text>
                        <span
                          className={`policy-pill ${
                            device.online
                              ? "policy-pill-teal"
                              : "policy-pill-neutral"
                          }`}
                        >
                          {device.online
                            ? t("policy.table.online")
                            : t("policy.table.offline")}
                        </span>
                      </Space>
                      <Typography.Text
                        type="secondary"
                        style={{ fontSize: 11.5 }}
                      >
                        {protocols[device.protocol] ?? device.protocol}
                        {device.listenerPort ? ` · :${device.listenerPort}` : ""}{" "}
                        ·{" "}
                        {device.managed
                          ? t("policy.table.managedAccount")
                          : t("policy.table.startupAccount")}
                        <RawSymbol
                          value={device.managed ? "devices.json" : "bindings"}
                        />
                      </Typography.Text>
                      <Typography.Text
                        type="secondary"
                        style={{ fontSize: 11.5 }}
                      >
                        {t("policy.table.layersPrefix")}
                        {renderLayerSummary(device)}
                      </Typography.Text>
                    </Flex>
                  ),
                },
                {
                  title: t("policy.table.exit"),
                  width: 215,
                  render: (_, device) => (
                    <Flex vertical gap={2}>
                      <Typography.Text strong style={{ fontSize: 12.5 }}>
                        {!device.enabled || device.target === "deny"
                          ? t("policy.table.exitDisabled")
                          : device.target === "auto"
                            ? t("policy.table.exitAuto")
                            : device.target === "inherit"
                              ? t("policy.table.exitInherit")
                              : t("policy.table.exitFixed", {
                                  target: formatTargetLabel(device.target, t),
                                })}
                        <RawSymbol value={`target=${device.target}`} />
                      </Typography.Text>
                      <Typography.Text
                        type="secondary"
                        style={{ fontSize: 11.5 }}
                      >
                        {!device.enabled || device.target === "deny"
                          ? t("policy.table.exitDisabledNote")
                          : device.target === "auto"
                            ? t("policy.table.exitAutoFallback")
                            : device.target === "inherit"
                              ? t("policy.table.exitInheritNote")
                              : t("policy.table.exitFixedNote")}
                      </Typography.Text>
                    </Flex>
                  ),
                },
                {
                  title: t("policy.table.tristate"),
                  width: 235,
                  render: (_, device) => {
                    const fetchBadge = formatFetchBadge(
                      device,
                      publishedRevision,
                      t,
                    );
                    const applyBadge = formatApplyBadge(device, t);
                    return (
                      <Flex vertical gap={4} align="start">
                        <span className="policy-pill policy-pill-teal">
                          {t("policy.table.statePublished", {
                            rev: publishedRevision,
                          })}
                        </span>
                        <span className={fetchBadge.className}>
                          {fetchBadge.text}
                        </span>
                        <span className={applyBadge.className}>
                          {applyBadge.text}
                        </span>
                      </Flex>
                    );
                  },
                },
                {
                  title: t("policy.table.attention"),
                  width: 210,
                  render: (_, device) => (
                    <Flex vertical gap={4} align="start">
                      <AttentionPill kind={device.attentionKind} t={t} />
                      <Typography.Text
                        type="secondary"
                        style={{ fontSize: 11.5 }}
                      >
                        {formatAttentionNote(device, publishedRevision, t)}
                      </Typography.Text>
                    </Flex>
                  ),
                },
                {
                  title: t("policy.table.observed"),
                  width: 170,
                  render: (_, device) => (
                    <Flex vertical gap={2}>
                      <Typography.Text strong style={{ fontSize: 12.5 }}>
                        {t("policy.table.decisionsCount", {
                          count: device.observed?.decisions ?? 0,
                        })}
                      </Typography.Text>
                      <Typography.Text
                        type="secondary"
                        style={{ fontSize: 11.5 }}
                      >
                        {device.observed
                          ? t("policy.table.lastDecision", {
                              target: formatTargetLabel(
                                device.observed.last_target,
                                t,
                              ),
                            })
                          : t("policy.table.noObserved")}
                      </Typography.Text>
                      <Typography.Text
                        type="secondary"
                        className="policy-mono"
                        style={{ fontSize: 11 }}
                      >
                        {device.ip || "—"} · ↑{formatBytes(device.up)} ↓
                        {formatBytes(device.down)}
                      </Typography.Text>
                    </Flex>
                  ),
                },
                {
                  title: t("policy.table.actions"),
                  width: 120,
                  render: (_, device) => {
                    const isSelected = selectedDevice?.rowKey === device.rowKey;
                    return (
                      <Flex vertical gap={4} align="start">
                        <Button
                          size="small"
                          type={isSelected ? "primary" : "default"}
                          onClick={(event) => {
                            event.stopPropagation();
                            onSelectDevice(device.rowKey);
                          }}
                        >
                          {isSelected
                            ? t("policy.table.tracing")
                            : t("policy.table.traceBtn")}
                        </Button>
                        <Button
                          size="small"
                          type="link"
                          style={{ paddingInline: 0 }}
                          onClick={(event) => {
                            event.stopPropagation();
                            setGuideModal({
                              kind: "device",
                              deviceKey: device.rowKey,
                            });
                          }}
                        >
                          {t("policy.table.guideBtn")}
                        </Button>
                      </Flex>
                    );
                  },
                },
              ]}
            />
          )}
        </div>
      </section>

      {selectedDevice && (
        <DeviceStageTrace
          doc={doc}
          publishedRevision={publishedRevision}
          dirty={dirty}
          device={selectedDevice}
          observed={observed}
          selectedStage={selectedStage}
          layerSummary={renderLayerSummary(selectedDevice)}
          onSelectStage={onSelectStage}
          onOpenConfigSection={onOpenConfigSection}
          onOpenDeviceGuide={(deviceKey) =>
            setGuideModal({ kind: "device", deviceKey })
          }
        />
      )}

      <Modal
        open={guideModal !== null}
        rootClassName={`policy-theme-scope${showRaw ? " policy-show-raw" : ""}`}
        onCancel={() => setGuideModal(null)}
        title={
          guideModal?.kind === "unconfirmed"
            ? t("policy.guide.unconfirmedTitle")
            : t("policy.guide.deviceTitle", {
                name: guideDevice?.name || guideDevice?.identityKey || "",
              })
        }
        footer={
          guideModal?.kind === "unconfirmed" ? (
            <Button type="primary" onClick={() => setGuideModal(null)}>
              {t("policy.guide.gotIt")}
            </Button>
          ) : (
            <Space>
              {guideDevice && (
                <Button
                  onClick={() => {
                    onSelectDevice(guideDevice.rowKey);
                    onSelectStage(4);
                    setGuideModal(null);
                  }}
                >
                  {t("policy.guide.jumpStage4")}
                </Button>
              )}
              <Button type="primary" onClick={() => setGuideModal(null)}>
                {t("policy.guide.close")}
              </Button>
            </Space>
          )
        }
      >
        {guideModal?.kind === "unconfirmed" ? (
          <Flex vertical gap={10}>
            <div className="policy-callout policy-callout-amber">
              <strong>{t("policy.guide.unconfirmedPrinciple")}</strong>
            </div>
            <Typography.Paragraph style={{ marginBottom: 0 }}>
              {t("policy.guide.unconfirmedBody")}
            </Typography.Paragraph>
            <ol style={{ margin: 0, paddingLeft: 18 }}>
              <li>
                {t("policy.guide.unconfirmedStep1", { rev: publishedRevision })}
              </li>
              <li>
                {t("policy.guide.unconfirmedStep2", { rev: publishedRevision })}
              </li>
              <li>{t("policy.guide.unconfirmedStep3")}</li>
            </ol>
          </Flex>
        ) : guideDevice ? (
          <Flex vertical gap={10}>
            <div className="policy-callout">
              <strong>{t("policy.guide.whatHappened")}</strong>
              <div>
                <AttentionPill kind={guideDevice.attentionKind} t={t} />
              </div>
              <div>
                {formatAttentionNote(guideDevice, publishedRevision, t)}
              </div>
            </div>
            <div className="policy-callout">
              <strong>{t("policy.guide.evidenceBasis")}</strong>
              <div>{t("policy.inspector.ledgerHint")}</div>
              <div>{t("policy.dual.obsBoundary")}</div>
            </div>
            <Space wrap>
              <Button
                size="small"
                onClick={() => {
                  setGuideModal(null);
                  onOpenConfigSection("accounts");
                }}
              >
                {t("policy.inspector.openAccountsBtn")}
              </Button>
              <Link to="/settings?tab=proxy">
                <Button size="small" onClick={() => setGuideModal(null)}>
                  {t("policy.inspector.openListenersBtn")}
                </Button>
              </Link>
            </Space>
          </Flex>
        ) : null}
      </Modal>
    </Flex>
  );
}
