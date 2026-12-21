import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Link } from "react-router-dom";
import {
  Alert,
  App,
  Button,
  Flex,
  Grid,
  Input,
  Modal,
  Segmented,
  Select,
  Space,
  Tabs,
  Tag,
  Typography,
} from "antd";
import {
  ApiOutlined,
  BranchesOutlined,
  CodeOutlined,
  DownloadOutlined,
  HistoryOutlined,
  PartitionOutlined,
  RadarChartOutlined,
  ReloadOutlined,
  SettingOutlined,
  UploadOutlined,
} from "@ant-design/icons";
import {
  devices,
  loadPolicy,
  parseDraft,
  publish,
  rollback,
  stats,
  validate,
  type Accounts,
  type Observed,
  type Policy,
  type Snapshot,
} from "../../api/policy";
import { loadListeners, type SocketInfo } from "../../api/listeners";
import { getApiErrorPayload } from "../../api/client";
import { useI18n } from "../../i18n";
import {
  buildDeviceViews,
  buildOverviewStats,
  computePolicyDiff,
} from "./model";
import OverviewTrace from "./OverviewTrace";
import PolicyImpact from "./PolicyImpact";
import ChangesRollback, { PolicyDiffView } from "./ChangesRollback";
import ConfigWorkbench, { type ConfigSection } from "./ConfigWorkbench";
import "./policy.css";

type WorkspaceKey = "overview" | "impact" | "changes" | "config";

const formatJson = (value: unknown) => JSON.stringify(value, null, 2);

export default function PolicyCenter() {
  const { t } = useI18n();
  const { message } = App.useApp();
  const narrow = !Grid.useBreakpoint().md;
  const [snap, setSnap] = useState<Snapshot>();
  const [doc, setDoc] = useState<Policy>();
  const [accounts, setAccounts] = useState<Accounts>();
  const [observed, setObserved] = useState<Observed>();
  const [liveListeners, setLiveListeners] = useState<SocketInfo[]>();
  const [workspace, setWorkspace] = useState<WorkspaceKey>("overview");
  const [configSection, setConfigSection] = useState<ConfigSection>("accounts");
  const [changesMode, setChangesMode] = useState<"draft" | "rollback">("draft");
  const [selectedDeviceKey, setSelectedDeviceKey] = useState<string | null>(
    null,
  );
  const [selectedStage, setSelectedStage] = useState<1 | 2 | 3 | 4>(4);
  const [showRaw, setShowRaw] = useState(false);
  const [source, setSource] = useState<string>();
  const [publishReviewOpen, setPublishReviewOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [validating, setValidating] = useState(false);
  const [publishing, setPublishing] = useState(false);
  const [error, setError] = useState("");
  const [devicesError, setDevicesError] = useState("");
  const [statsError, setStatsError] = useState("");
  const fileInputRef = useRef<HTMLInputElement | null>(null);

  const refreshTelemetry = useCallback(async () => {
    const [devicesResult, statsResult, listenersResult] =
      await Promise.allSettled([devices(), stats(), loadListeners()]);
    if (devicesResult.status === "fulfilled") {
      setAccounts(devicesResult.value);
      setDevicesError("");
    } else {
      setDevicesError(getApiErrorPayload(devicesResult.reason).message);
    }
    if (statsResult.status === "fulfilled") {
      setObserved(statsResult.value);
      setStatsError("");
    } else {
      setStatsError(getApiErrorPayload(statsResult.reason).message);
    }
    if (listenersResult.status === "fulfilled") {
      setLiveListeners(listenersResult.value);
    }
  }, []);

  const applySnapshot = useCallback((snapshot: Snapshot) => {
    setSnap(snapshot);
    setDoc(snapshot.document);
    setError("");
  }, []);

  const run = useCallback(async (task: () => Promise<void>) => {
    setBusy(true);
    setError("");
    try {
      await task();
    } catch (caught) {
      setError(getApiErrorPayload(caught).message);
    } finally {
      setBusy(false);
    }
  }, []);

  const reload = useCallback(
    () =>
      run(async () => {
        const snapshot = await loadPolicy();
        applySnapshot(snapshot);
        await refreshTelemetry();
      }),
    [applySnapshot, refreshTelemetry, run],
  );

  useEffect(() => {
    void reload();
  }, [reload]);

  const dirty = useMemo(() => {
    if (!doc || !snap) return false;
    return formatJson(doc) !== formatJson(snap.document);
  }, [doc, snap]);

  const handleWorkspaceChange = useCallback(
    (nextWorkspace: WorkspaceKey) => {
      if (nextWorkspace === "changes") {
        setChangesMode(dirty ? "draft" : "rollback");
      }
      setWorkspace(nextWorkspace);
      if (nextWorkspace !== "config") {
        void refreshTelemetry();
      }
    },
    [dirty, refreshTelemetry],
  );

  const deviceViews = useMemo(() => {
    if (!doc || !snap) return [];
    return buildDeviceViews(
      doc,
      snap.revision,
      accounts,
      observed,
      liveListeners,
    );
  }, [accounts, doc, liveListeners, observed, snap]);

  const overviewStats = useMemo(() => {
    return buildOverviewStats(
      snap?.revision ?? 0,
      deviceViews,
      accounts,
      liveListeners,
    );
  }, [accounts, deviceViews, liveListeners, snap?.revision]);

  const draftDiff = useMemo(() => {
    if (!doc || !snap) return null;
    return computePolicyDiff(snap.document, doc, deviceViews);
  }, [deviceViews, doc, snap]);

  const handleValidate = useCallback(async () => {
    if (!doc) return;
    setValidating(true);
    setError("");
    try {
      await validate(doc);
      message.success(t("policy.header.validSuccess"));
    } catch (caught) {
      setError(getApiErrorPayload(caught).message);
    } finally {
      setValidating(false);
    }
  }, [doc, message, t]);

  const handlePublish = useCallback(async () => {
    if (!doc || !snap) return;
    setPublishing(true);
    setError("");
    try {
      const nextSnapshot = await publish(snap.revision, doc);
      applySnapshot(nextSnapshot);
      setChangesMode("rollback");
      setPublishReviewOpen(false);
      await refreshTelemetry();
    } catch (caught) {
      setError(getApiErrorPayload(caught).message);
    } finally {
      setPublishing(false);
    }
  }, [applySnapshot, doc, refreshTelemetry, snap]);

  const handleRollback = useCallback(
    async (targetRevision: number) => {
      if (!snap) return;
      await run(async () => {
        const nextSnapshot = await rollback(snap.revision, targetRevision);
        applySnapshot(nextSnapshot);
        await refreshTelemetry();
      });
    },
    [applySnapshot, refreshTelemetry, run, snap],
  );

  const handleOpenConfigSection = useCallback((section: string) => {
    setConfigSection(section as ConfigSection);
    setWorkspace("config");
  }, []);

  const handleJumpToDevice = useCallback((rowKey: string) => {
    setSelectedDeviceKey(rowKey);
    setSelectedStage(1);
    setWorkspace("overview");
  }, []);

  function downloadPolicyJson() {
    if (!doc || !snap) return;
    const blob = new Blob([formatJson(doc)], { type: "application/json" });
    const anchor = document.createElement("a");
    anchor.href = URL.createObjectURL(blob);
    anchor.download = `bifrost-policy-v${snap.revision}.json`;
    anchor.click();
    window.setTimeout(() => URL.revokeObjectURL(anchor.href), 1000);
  }

  function importPolicyJsonFile(file: File | undefined) {
    if (!file) return;
    const reader = new FileReader();
    reader.onload = () => {
      try {
        const parsed = parseDraft(String(reader.result ?? ""));
        setDoc(parsed);
        setSource(formatJson(parsed));
        message.success(t("policy.config.jsonImportSuccess"));
      } catch (caught) {
        message.error(String(caught));
      }
    };
    reader.readAsText(file);
  }

  const alert = error && (
    <Alert
      showIcon
      type="error"
      title={error}
      action={
        <Button onClick={() => void reload()}>
          {t("policy.header.reload")}
        </Button>
      }
    />
  );

  if (!doc || !snap) {
    return (
      <div style={{ padding: 24 }}>{alert || t("policy.header.loading")}</div>
    );
  }

  const nextRevision = snap.revision + 1;
  const workspaceItems: Array<{
    key: WorkspaceKey;
    label: React.ReactNode;
    plainLabel: string;
  }> = [
    {
      key: "overview",
      plainLabel: `${t("policy.nav.overview")} · ${t("policy.nav.overviewBadge", { count: overviewStats.totalDevices })}`,
      label: (
        <Space size={6}>
          <RadarChartOutlined />
          <span>{t("policy.nav.overview")}</span>
          <Tag style={{ marginInlineEnd: 0 }}>
            {t("policy.nav.overviewBadge", {
              count: overviewStats.totalDevices,
            })}
          </Tag>
        </Space>
      ),
    },
    {
      key: "impact",
      plainLabel: `${t("policy.nav.impact")} · ${t("policy.nav.impactBadge")}`,
      label: (
        <Space size={6}>
          <PartitionOutlined />
          <span>{t("policy.nav.impact")}</span>
          <Tag style={{ marginInlineEnd: 0 }}>
            {t("policy.nav.impactBadge")}
          </Tag>
        </Space>
      ),
    },
    {
      key: "changes",
      plainLabel: `${t("policy.nav.changes")} · ${
        dirty
          ? t("policy.nav.changesDirty", {
              rev: snap.revision,
              nextRev: nextRevision,
            })
          : t("policy.nav.changesClean", { count: snap.history.length })
      }`,
      label: (
        <Space size={6}>
          <HistoryOutlined />
          <span>{t("policy.nav.changes")}</span>
          <Tag
            color={dirty ? "orange" : undefined}
            style={{ marginInlineEnd: 0 }}
          >
            {dirty
              ? t("policy.nav.changesDirty", {
                  rev: snap.revision,
                  nextRev: nextRevision,
                })
              : t("policy.nav.changesClean", { count: snap.history.length })}
          </Tag>
        </Space>
      ),
    },
    {
      key: "config",
      plainLabel: `${t("policy.nav.config")} · ${t("policy.nav.configBadge")}`,
      label: (
        <Space size={6}>
          <SettingOutlined />
          <span>{t("policy.nav.config")}</span>
          <Tag style={{ marginInlineEnd: 0 }}>
            {t("policy.nav.configBadge")}
          </Tag>
        </Space>
      ),
    },
  ];

  return (
    <div
      className={`policy-center${showRaw ? " policy-show-raw" : ""}`}
      data-testid="policy-center-root"
    >
      <div className="policy-shell">
        <header className="policy-topbar">
          <Space wrap size={8}>
            <Typography.Title level={4} style={{ margin: 0 }}>
              <BranchesOutlined style={{ marginInlineEnd: 6 }} />
              {t("app.navPolicy")}
            </Typography.Title>
            <Tag
              color={dirty ? "orange" : "cyan"}
              data-testid="policy-revision-tag"
            >
              {dirty
                ? t("policy.header.draftTag", { rev: snap.revision })
                : t("policy.header.publishedTag", { rev: snap.revision })}
            </Tag>
            {dirty && draftDiff && (
              <Button
                size="small"
                type="dashed"
                data-testid="policy-draft-preview-btn"
                onClick={() => {
                  setChangesMode("draft");
                  setWorkspace("changes");
                  void refreshTelemetry();
                }}
              >
                {t("policy.header.draftPreviewPill", {
                  nextRev: nextRevision,
                  count: draftDiff.items.length,
                })}
              </Button>
            )}
            <Link to="/settings?tab=proxy">
              <Button size="small" type="text" icon={<ApiOutlined />}>
                {t("policy.header.listenersBadge", {
                  count: overviewStats.activeListenerProtocols.length,
                })}
              </Button>
            </Link>
          </Space>

          <Space wrap size={8}>
            <Segmented
              size="small"
              aria-label={t("policy.header.termModeAria")}
              value={showRaw ? "raw" : "readable"}
              onChange={(value) => setShowRaw(value === "raw")}
              options={[
                { value: "readable", label: t("policy.header.readableMode") },
                { value: "raw", label: t("policy.header.rawMode") },
              ]}
            />
            <Button
              size="small"
              icon={<ReloadOutlined />}
              loading={busy}
              onClick={() => void reload()}
            >
              {t("policy.header.refresh")}
            </Button>
            <Button
              size="small"
              icon={<CodeOutlined />}
              onClick={() => setSource(formatJson(doc))}
            >
              {t("policy.header.json")}
            </Button>
            <Button
              size="small"
              disabled={!dirty || busy}
              onClick={() => applySnapshot(snap)}
            >
              {t("policy.header.discard")}
            </Button>
            <Button
              size="small"
              loading={validating}
              disabled={publishing}
              onClick={() => void handleValidate()}
            >
              {t("policy.header.validate")}
            </Button>
            <Button
              size="small"
              type="primary"
              disabled={!dirty || busy || publishing}
              onClick={() => setPublishReviewOpen(true)}
            >
              {t("policy.header.publish")}
            </Button>
          </Space>
        </header>

        {alert}

        <nav
          className="policy-workspace-nav"
          aria-label={t("policy.nav.workspaceAria")}
        >
          {narrow ? (
            <div style={{ padding: "8px 0" }}>
              <Select
                aria-label={t("app.navPolicy")}
                style={{ width: "100%" }}
                value={workspace}
                options={workspaceItems.map((item) => ({
                  value: item.key,
                  label: item.plainLabel,
                }))}
                onChange={(value) =>
                  handleWorkspaceChange(value as WorkspaceKey)
                }
              />
            </div>
          ) : (
            <Tabs
              animated={false}
              activeKey={workspace}
              onChange={(key) => handleWorkspaceChange(key as WorkspaceKey)}
              items={workspaceItems.map((item) => ({
                key: item.key,
                label: item.label,
              }))}
            />
          )}
        </nav>

        {workspace === "overview" && (
          <OverviewTrace
            doc={doc}
            publishedRevision={snap.revision}
            dirty={dirty}
            deviceViews={deviceViews}
            overviewStats={overviewStats}
            observed={observed}
            devicesError={devicesError}
            statsError={statsError}
            selectedDeviceKey={selectedDeviceKey}
            selectedStage={selectedStage}
            onSelectDevice={setSelectedDeviceKey}
            onSelectStage={setSelectedStage}
            onOpenConfigSection={handleOpenConfigSection}
          />
        )}

        {workspace === "impact" && (
          <PolicyImpact
            doc={doc}
            deviceViews={deviceViews}
            onJumpToDevice={handleJumpToDevice}
            onOpenConfigSection={handleOpenConfigSection}
          />
        )}

        {workspace === "changes" && (
          <ChangesRollback
            key={changesMode}
            snap={snap}
            doc={doc}
            dirty={dirty}
            busy={busy || validating || publishing}
            deviceViews={deviceViews}
            initialMode={changesMode}
            onValidate={handleValidate}
            onPublish={handlePublish}
            onDiscard={() => applySnapshot(snap)}
            onRollback={handleRollback}
            onOpenConfigSection={handleOpenConfigSection}
          />
        )}

        {workspace === "config" && (
          <ConfigWorkbench
            snap={snap}
            doc={doc}
            section={configSection}
            deviceViews={deviceViews}
            observed={observed}
            onObservedUpdate={setObserved}
            onSectionChange={setConfigSection}
            onDocChange={setDoc}
            onRunTask={run}
          />
        )}

        <Modal
          title={t("policy.changes.publishModalTitle", {
            rev: snap.revision,
            nextRev: nextRevision,
          })}
          width={900}
          open={publishReviewOpen}
          onCancel={() => setPublishReviewOpen(false)}
          destroyOnHidden
          footer={
            <Space>
              <Button onClick={() => setPublishReviewOpen(false)}>
                {t("policy.guide.close")}
              </Button>
              <Button
                loading={validating}
                disabled={publishing}
                onClick={() => void handleValidate()}
              >
                {t("policy.header.validate")}
              </Button>
              <Button
                type="primary"
                loading={publishing}
                disabled={!dirty}
                onClick={() => void handlePublish()}
              >
                {t("policy.changes.confirmPublishBtn", {
                  nextRev: nextRevision,
                })}
              </Button>
            </Space>
          }
        >
          {draftDiff && (
            <Flex vertical gap={12}>
              <PolicyDiffView
                diff={draftDiff}
                fromLabel={`v${snap.revision}`}
                toLabel={`v${nextRevision}`}
                fromDoc={snap.document}
                toDoc={doc}
              />
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                {t("policy.changes.publishCaveat")}
              </Typography.Text>
            </Flex>
          )}
        </Modal>

        <Modal
          title={t("policy.header.json")}
          width={800}
          open={source !== undefined}
          onCancel={() => setSource(undefined)}
          okText={t("policy.config.jsonApply")}
          onOk={() => {
            try {
              const parsed = parseDraft(source!);
              setDoc(parsed);
              setSource(undefined);
            } catch (caught) {
              message.error(String(caught));
            }
          }}
        >
          <Flex vertical gap={10}>
            <Space wrap>
              <Button
                size="small"
                icon={<DownloadOutlined />}
                onClick={downloadPolicyJson}
              >
                {t("policy.config.jsonExport")}
              </Button>
              <Button
                size="small"
                icon={<UploadOutlined />}
                onClick={() => fileInputRef.current?.click()}
              >
                {t("policy.config.jsonImport")}
              </Button>
              <input
                ref={fileInputRef}
                type="file"
                accept=".json,application/json"
                style={{ display: "none" }}
                onChange={(event) => {
                  importPolicyJsonFile(event.target.files?.[0]);
                  event.target.value = "";
                }}
              />
            </Space>
            <Input.TextArea
              style={{ fontFamily: "monospace" }}
              rows={18}
              value={source}
              onChange={(event) => setSource(event.target.value)}
            />
          </Flex>
        </Modal>
      </div>
    </div>
  );
}
