import { useEffect, useMemo, useState } from "react";
import {
  Alert,
  Button,
  Empty,
  Flex,
  Popconfirm,
  Segmented,
  Space,
  Table,
  Tag,
  Typography,
} from "antd";
import {
  CheckCircleOutlined,
  HistoryOutlined,
  RollbackOutlined,
  SendOutlined,
  WarningOutlined,
} from "@ant-design/icons";
import {
  collections,
  type Policy,
  type Snapshot,
} from "../../api/policy";
import { useI18n, type TranslationKey } from "../../i18n";
import {
  canConfirmRollbackTarget,
  computePolicyDiff,
  summarizeRollbackFetchEvidence,
  type DeviceDiffImpact,
  type DeviceView,
  type PolicyDiffResult,
} from "./model";
import { RawSymbol } from "./helpers";

export function PolicyDiffView({
  diff,
  fromLabel,
  toLabel,
  fromDoc,
  toDoc,
}: {
  diff: PolicyDiffResult;
  fromLabel: string;
  toLabel: string;
  fromDoc: Policy;
  toDoc: Policy;
}) {
  const { t } = useI18n();
  const showFallbackWarning =
    diff.droppedPatterns.length > 0 ||
    diff.routesOrSetsChanged ||
    diff.plansOrAssignmentsChanged;

  return (
    <Flex vertical gap={14}>
      {showFallbackWarning && (
        <div
          className="policy-callout policy-callout-amber"
          data-testid="policy-default-exit-warning"
        >
          <Space size={6} wrap>
            <WarningOutlined />
            <strong>{t("policy.changes.fallbackTitle")}</strong>
          </Space>
          <div>
            {diff.droppedPatterns.length > 0
              ? t("policy.changes.fallbackDroppedIntro")
              : t("policy.changes.fallbackReminderIntro")}
          </div>
          {diff.droppedPatterns.length > 0 && (
            <Space wrap size={6}>
              {diff.droppedPatterns.map((entry) => (
                <Tag
                  key={`${entry.sourceSection}-${entry.sourceId}-${entry.pattern}`}
                  color="orange"
                  className="policy-mono"
                >
                  {entry.pattern} ({entry.sourceId})
                </Tag>
              ))}
            </Space>
          )}
          <div className="policy-fallback-grid">
            <div className="policy-fallback-box">
              <strong>{t("policy.changes.fallbackClientTitle")}</strong>
              <RawSymbol value="sing-box.json:226" />
              <div>{t("policy.changes.fallbackClientDesc")}</div>
            </div>
            <div className="policy-fallback-box">
              <strong>{t("policy.changes.fallbackGatewayTitle")}</strong>
              <RawSymbol value="mod.rs:231" />
              <div>{t("policy.changes.fallbackGatewayDesc")}</div>
            </div>
            <div className="policy-fallback-box">
              <strong>{t("policy.changes.fallbackTrojanTitle")}</strong>
              <RawSymbol value="profile.rs:173" />
              <div>{t("policy.changes.fallbackTrojanDesc")}</div>
            </div>
          </div>
        </div>
      )}

      <div>
        <Typography.Text
          strong
          style={{ display: "block", marginBottom: 8, fontSize: 13 }}
        >
          {t("policy.changes.diffListTitle", { count: diff.items.length })} (
          {fromLabel} → {toLabel})
        </Typography.Text>
        <div className="policy-diff-grid" data-testid="policy-semantic-diff">
          {diff.items.map((item) => (
            <div
              key={item.id}
              className={`policy-diff-card is-${item.changeKind}`}
            >
              <Space size={6} wrap>
                <span
                  className={`policy-pill ${
                    item.changeKind === "added"
                      ? "policy-pill-success"
                      : item.changeKind === "removed"
                        ? "policy-pill-danger"
                        : "policy-pill-amber"
                  }`}
                >
                  {item.changeKind === "added"
                    ? "+"
                    : item.changeKind === "removed"
                      ? "-"
                      : "~"}{" "}
                  {t(`policy.config.${item.section}` as TranslationKey)}
                </span>
                <code className="policy-mono">{item.entityId}</code>
              </Space>
              <div style={{ fontSize: 12.5 }}>{item.summary}</div>
            </div>
          ))}
        </div>
      </div>

      {diff.deviceImpacts.length > 0 && (
        <div>
          <Typography.Text
            strong
            style={{ display: "block", marginBottom: 8, fontSize: 13 }}
          >
            {t("policy.changes.deviceImpactTitle")}
          </Typography.Text>
          <Table<DeviceDiffImpact>
            size="small"
            pagination={false}
            scroll={{ x: "max-content" }}
            rowKey={(entry) => entry.device.rowKey}
            dataSource={diff.deviceImpacts}
            columns={[
              {
                title: t("policy.changes.colDevice"),
                render: (_, entry) => (
                  <strong>
                    {entry.device.name || entry.device.identityKey}
                  </strong>
                ),
              },
              {
                title: t("policy.changes.colImpact"),
                render: (_, entry) => {
                  const badgeMap: Record<
                    DeviceDiffImpact["status"],
                    { text: string; cls: string }
                  > = {
                    affected: {
                      text: t("policy.changes.impactAffected"),
                      cls: "policy-pill policy-pill-blue",
                    },
                    limited_visibility: {
                      text: t("policy.changes.impactLimited"),
                      cls: "policy-pill policy-pill-amber",
                    },
                    fixed_exempt: {
                      text: t("policy.changes.impactFixedExempt"),
                      cls: "policy-pill policy-pill-neutral",
                    },
                    unchanged: {
                      text: t("policy.changes.impactUnchanged"),
                      cls: "policy-pill policy-pill-neutral",
                    },
                  };
                  const badge = badgeMap[entry.status];
                  return <span className={badge.cls}>{badge.text}</span>;
                },
              },
              {
                title: t("policy.changes.colChanges"),
                render: (_, entry) =>
                  entry.changedItems.length > 0
                    ? entry.changedItems.slice(0, 3).join(" · ") +
                      (entry.changedItems.length > 3
                        ? ` +${entry.changedItems.length - 3}`
                        : "")
                    : "—",
              },
              {
                title: t("policy.changes.colDropped"),
                render: (_, entry) =>
                  entry.droppedPatterns.length > 0 ? (
                    <Space wrap size={4}>
                      {entry.droppedPatterns.map((pattern) => (
                        <Tag
                          key={pattern}
                          color="orange"
                          className="policy-mono"
                        >
                          {pattern}
                        </Tag>
                      ))}
                    </Space>
                  ) : (
                    "—"
                  ),
              },
            ]}
          />
        </div>
      )}

      <details className="policy-fold">
        <summary>{t("policy.changes.jsonDiffFold")}</summary>
        <pre>
          {JSON.stringify(
            {
              from: { label: fromLabel, document: fromDoc },
              to: { label: toLabel, document: toDoc },
            },
            null,
            2,
          )}
        </pre>
      </details>
    </Flex>
  );
}

interface ChangesRollbackProps {
  snap: Snapshot;
  doc: Policy;
  dirty: boolean;
  busy: boolean;
  deviceViews: DeviceView[];
  initialMode?: "draft" | "rollback";
  viewingScopeLabel?: string;
  onValidate: () => Promise<void>;
  onPublish: () => Promise<void>;
  onDiscard: () => void;
  onRollback: (targetRevision: number) => Promise<void>;
  onOpenConfigSection: (section: string) => void;
}

export default function ChangesRollback({
  snap,
  doc,
  dirty,
  busy,
  deviceViews,
  initialMode,
  viewingScopeLabel,
  onValidate,
  onPublish,
  onDiscard,
  onRollback,
  onOpenConfigSection,
}: ChangesRollbackProps) {
  const { t } = useI18n();
  const [mode, setMode] = useState<"draft" | "rollback">(
    initialMode ?? (dirty ? "draft" : "rollback"),
  );
  const historyDescending = useMemo(
    () => [...snap.history].reverse(),
    [snap.history],
  );
  const [previewSelection, setPreviewSelection] = useState<{
    targetRev: number;
    baseRev: number;
  } | null>(null);
  const [pendingRollback, setPendingRollback] = useState<{
    targetRev: number;
    baseRev: number;
  } | null>(null);
  const availableHistoryRevs = useMemo(
    () => historyDescending.map((item) => item[0]),
    [historyDescending],
  );

  const draftDiff = useMemo(
    () => computePolicyDiff(snap.document, doc, deviceViews),
    [deviceViews, doc, snap.document],
  );

  const activeRollbackEntry = useMemo(() => {
    if (
      previewSelection !== null &&
      previewSelection.baseRev === snap.revision
    ) {
      const found = historyDescending.find(
        (item) => item[0] === previewSelection.targetRev,
      );
      if (found) return found;
    }
    return historyDescending[0] ?? null;
  }, [historyDescending, previewSelection, snap.revision]);

  const rollbackDiff = useMemo(() => {
    if (!activeRollbackEntry) return null;
    return computePolicyDiff(
      snap.document,
      activeRollbackEntry[1],
      deviceViews,
    );
  }, [activeRollbackEntry, deviceViews, snap.document]);

  const rollbackFetchEvidence = useMemo(
    () => summarizeRollbackFetchEvidence(deviceViews, snap.revision),
    [deviceViews, snap.revision],
  );

  const activeRollbackRev = activeRollbackEntry?.[0] ?? null;
  const canConfirmCurrent = canConfirmRollbackTarget({
    pendingTargetRev: pendingRollback?.targetRev ?? null,
    pendingBaseRev: pendingRollback?.baseRev ?? null,
    activePreviewRev: activeRollbackRev,
    currentRevision: snap.revision,
    availableHistoryRevs,
    dirty,
    busy,
  });

  useEffect(() => {
    if (dirty || busy) {
      setPendingRollback(null);
    }
  }, [dirty, busy]);

  const nextRevision = snap.revision + 1;

  function handleSelectPreview(targetRevision: number) {
    setPreviewSelection({ targetRev: targetRevision, baseRev: snap.revision });
    setPendingRollback(null);
  }

  function handleOpenRollbackConfirm(targetRevision: number) {
    if (
      dirty ||
      busy ||
      activeRollbackRev === null ||
      targetRevision !== activeRollbackRev
    ) {
      setPendingRollback(null);
      return;
    }
    setPendingRollback({
      targetRev: targetRevision,
      baseRev: snap.revision,
    });
  }

  async function handleConfirmRollback(targetRevision: number) {
    const allowed = canConfirmRollbackTarget({
      pendingTargetRev: pendingRollback?.targetRev ?? null,
      pendingBaseRev: pendingRollback?.baseRev ?? null,
      activePreviewRev: activeRollbackRev,
      currentRevision: snap.revision,
      availableHistoryRevs,
      dirty,
      busy,
    });
    if (!allowed || targetRevision !== activeRollbackRev) {
      setPendingRollback(null);
      return;
    }
    setPendingRollback(null);
    await onRollback(targetRevision);
  }

  function summarizeDocumentCounts(policyDoc: Policy): string {
    const base = collections.map(
      (key) =>
        `${t(`policy.config.${key}` as TranslationKey)} ${policyDoc[key].length}`,
    );
    base.push(`${t("policy.config.plans")} ${policyDoc.plans?.length ?? 0}`);
    base.push(
      `${t("policy.config.assignments")} ${policyDoc.assignments?.length ?? 0}`,
    );
    return base.join(" · ");
  }

  return (
    <section className="policy-panel" data-testid="policy-changes-workspace">
      <div className="policy-panel-head">
        <div>
          <Typography.Title level={5} style={{ margin: 0 }}>
            {t("policy.changes.title")}
          </Typography.Title>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            {t("policy.changes.subtitle")}
          </Typography.Text>
        </div>
        <Segmented
          value={mode}
          onChange={(value) => {
            setPendingRollback(null);
            setMode(value as "draft" | "rollback");
          }}
          options={[
            {
              value: "draft",
              icon: <SendOutlined />,
              label: t("policy.changes.modeDraft", {
                rev: snap.revision,
                nextRev: nextRevision,
              }),
            },
            {
              value: "rollback",
              icon: <HistoryOutlined />,
              label: t("policy.changes.modeRollback", {
                count: historyDescending.length,
              }),
            },
          ]}
        />
      </div>

      <div className="policy-panel-body" aria-live="polite">
        <Alert
          type="info"
          showIcon
          style={{ marginBottom: 14 }}
          data-testid="policy-global-scope-notice"
          title={t("policy.changes.globalScopeTitle")}
          description={
            <Flex vertical gap={2}>
              <span>{t("policy.changes.globalScopeDesc")}</span>
              {viewingScopeLabel && (
                <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                  {t("policy.changes.globalScopeViewing", {
                    scope: viewingScopeLabel,
                  })}
                </Typography.Text>
              )}
            </Flex>
          }
        />
        {mode === "draft" ? (
          !dirty || !draftDiff.hasChanges ? (
            <Empty description={t("policy.changes.noDraftChanges")}>
              <Button
                type="primary"
                onClick={() => onOpenConfigSection("routes")}
              >
                {t("policy.changes.openConfig")}
              </Button>
            </Empty>
          ) : (
            <Flex vertical gap={14} className="policy-animate-enter">
              <PolicyDiffView
                diff={draftDiff}
                fromLabel={`v${snap.revision}`}
                toLabel={`v${nextRevision}`}
                fromDoc={snap.document}
                toDoc={doc}
              />
              <div className="policy-callout policy-callout-teal">
                <strong>{t("policy.changes.publishBoxTitle")}</strong>
                <div>{t("policy.changes.publishCaveat")}</div>
                <Space wrap style={{ marginTop: 4 }}>
                  <Button disabled={busy} onClick={onDiscard}>
                    {t("policy.header.discard")}
                  </Button>
                  <Button
                    loading={busy}
                    icon={<CheckCircleOutlined />}
                    onClick={() => void onValidate()}
                  >
                    {t("policy.header.validate")}
                  </Button>
                  <Button
                    type="primary"
                    loading={busy}
                    icon={<SendOutlined />}
                    onClick={() => void onPublish()}
                  >
                    {t("policy.changes.confirmPublishBtn", {
                      nextRev: nextRevision,
                    })}
                  </Button>
                </Space>
              </div>
            </Flex>
          )
        ) : (
          <Flex vertical gap={14} className="policy-animate-enter">
            <div className="policy-callout policy-callout-danger">
              <strong>
                {t("policy.changes.rollbackContractTitle", {
                  nextRev: nextRevision,
                })}
              </strong>
              <div>
                {t("policy.changes.rollbackRule1", {
                  target: activeRollbackEntry?.[0] ?? Math.max(0, snap.revision - 1),
                  nextRev: nextRevision,
                })}
              </div>
              <div>{t("policy.changes.rollbackRule2")}</div>
              <div>
                {t("policy.changes.rollbackRule3", {
                  rev: snap.revision,
                  nextRev: nextRevision,
                })}
              </div>
            </div>

            {dirty && (
              <Alert
                type="warning"
                showIcon
                title={t("policy.changes.restoreDirtyHint")}
              />
            )}

            <div>
              <Typography.Text
                strong
                style={{ display: "block", marginBottom: 8, fontSize: 13 }}
              >
                {t("policy.changes.historyTableTitle")}
              </Typography.Text>
              {historyDescending.length === 0 ? (
                <Empty description={t("policy.changes.noHistory")} />
              ) : (
                <Table<[number, Policy]>
                  size="small"
                  rowKey={(entry) => String(entry[0])}
                  dataSource={historyDescending}
                  pagination={false}
                  scroll={{ x: "max-content" }}
                  rowClassName={(entry) =>
                    activeRollbackEntry?.[0] === entry[0]
                      ? "policy-table-row-selected"
                      : ""
                  }
                  columns={[
                    {
                      title: t("policy.changes.colRevision"),
                      width: 90,
                      render: (_, entry) => <strong>v{entry[0]}</strong>,
                    },
                    {
                      title: t("policy.changes.colSummary"),
                      render: (_, entry) => summarizeDocumentCounts(entry[1]),
                    },
                    {
                      title: t("policy.changes.colHistoryAction"),
                      width: 210,
                      render: (_, entry) => {
                        const isPreviewing = activeRollbackRev === entry[0];
                        const restoreDisabled = dirty || busy || !isPreviewing;
                        const popconfirmOpen =
                          isPreviewing &&
                          canConfirmCurrent &&
                          pendingRollback?.targetRev === entry[0];
                        return (
                          <Space>
                            <Button
                              size="small"
                              type={isPreviewing ? "primary" : "default"}
                              data-testid={`policy-rollback-preview-v${entry[0]}`}
                              onClick={() => handleSelectPreview(entry[0])}
                            >
                              {isPreviewing
                                ? t("policy.changes.previewing")
                                : t("policy.changes.previewBtn")}
                            </Button>
                            <Popconfirm
                              open={popconfirmOpen}
                              disabled={restoreDisabled}
                              title={t("policy.changes.restoreConfirmTitle", {
                                target: entry[0],
                                nextRev: nextRevision,
                              })}
                              description={t(
                                "policy.changes.restoreConfirmDesc",
                                {
                                  target: entry[0],
                                  nextRev: nextRevision,
                                },
                              )}
                              okText={t("policy.changes.confirmRestoreBtn", {
                                target: entry[0],
                                nextRev: nextRevision,
                              })}
                              okButtonProps={{
                                danger: true,
                                disabled: !popconfirmOpen,
                              }}
                              styles={{ container: { maxWidth: 360 } }}
                              onOpenChange={(nextOpen) => {
                                if (!nextOpen) {
                                  setPendingRollback(null);
                                  return;
                                }
                                handleOpenRollbackConfirm(entry[0]);
                              }}
                              onCancel={() => setPendingRollback(null)}
                              onConfirm={() =>
                                void handleConfirmRollback(entry[0])
                              }
                            >
                              <Button
                                size="small"
                                icon={<RollbackOutlined />}
                                disabled={restoreDisabled}
                                title={
                                  !isPreviewing
                                    ? t("policy.changes.restorePreviewFirst")
                                    : dirty
                                      ? t("policy.changes.restoreDirtyHint")
                                      : undefined
                                }
                                data-testid={`policy-rollback-restore-v${entry[0]}`}
                              >
                                {t("policy.changes.restoreBtn")}
                              </Button>
                            </Popconfirm>
                          </Space>
                        );
                      },
                    },
                  ]}
                />
              )}
            </div>

            {activeRollbackEntry && rollbackDiff && (
              <Flex vertical gap={12}>
                <Typography.Text strong style={{ fontSize: 13 }}>
                  {t("policy.changes.rollbackDiffTitle", {
                    rev: snap.revision,
                    target: activeRollbackEntry[0],
                    nextRev: nextRevision,
                  })}
                </Typography.Text>
                <div
                  className="policy-callout policy-callout-amber"
                  data-testid="policy-rollback-evidence"
                >
                  <strong>
                    {t("policy.changes.rollbackConvergeTitle", {
                      rev: snap.revision,
                      auto: rollbackFetchEvidence.autoDevices,
                      complete:
                        rollbackFetchEvidence.completeCurrentPullDevices,
                      partial: rollbackFetchEvidence.partialCurrentPullDevices,
                      unrecorded:
                        rollbackFetchEvidence.noCurrentPullEvidenceDevices,
                    })}
                  </strong>
                  <div>{t("policy.changes.rollbackConvergeNote")}</div>
                </div>
                {rollbackDiff.hasChanges ? (
                  <PolicyDiffView
                    diff={rollbackDiff}
                    fromLabel={`v${snap.revision}`}
                    toLabel={`v${activeRollbackEntry[0]} → v${nextRevision}`}
                    fromDoc={snap.document}
                    toDoc={activeRollbackEntry[1]}
                  />
                ) : (
                  <Alert
                    type="info"
                    showIcon
                    title={t("policy.changes.noDraftChanges")}
                  />
                )}
              </Flex>
            )}
          </Flex>
        )}
      </div>
    </section>
  );
}
