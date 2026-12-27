import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Link, useSearchParams } from "react-router-dom";
import {
  Alert,
  App,
  Button,
  Drawer,
  Dropdown,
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
  type MenuProps,
} from "antd";
import {
  ApiOutlined,
  BranchesOutlined,
  CodeOutlined,
  DownloadOutlined,
  MoreOutlined,
  ReloadOutlined,
  TeamOutlined,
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
import { buildPolicyListItems, type PolicyScope } from "./dag";
import {
  buildDeviceViews,
  buildOverviewStats,
  computePolicyDiff,
} from "./model";
import PolicyWorkspace from "./PolicyWorkspace";
import AccountsWorkspace, { type AccountsSubTab } from "./AccountsWorkspace";
import PolicyImpact from "./PolicyImpact";
import ChangesRollback, { PolicyDiffView } from "./ChangesRollback";
import ConfigWorkbench, { type ConfigSection } from "./ConfigWorkbench";
import DualTrackPanel from "./DualTrackPanel";
import "./policy.css";

type WorkspaceKey = "policies" | "accounts";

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
  const [searchParams] = useSearchParams();
  const privateEntry = searchParams.get("view") === "private-network";
  const [workspace, setWorkspace] = useState<WorkspaceKey>(
    privateEntry ? "accounts" : "policies",
  );
  const [activeScope, setActiveScope] = useState<PolicyScope | null>(null);
  const [accountsSubTab, setAccountsSubTab] =
    useState<AccountsSubTab>(privateEntry ? "private-network" : "credentials");
  useEffect(() => {
    if (privateEntry) {
      setWorkspace("accounts");
      setAccountsSubTab("private-network");
    }
  }, [privateEntry]);
  const [focusedAccountKey, setFocusedAccountKey] = useState<string | null>(
    null,
  );
  const [simulateAccountKey, setSimulateAccountKey] = useState<string | null>(
    null,
  );
  const [impactDrawerOpen, setImpactDrawerOpen] = useState(false);
  const [changesDrawerOpen, setChangesDrawerOpen] = useState(false);
  const [simulateDrawerOpen, setSimulateDrawerOpen] = useState(false);
  const [libraryDrawerOpen, setLibraryDrawerOpen] = useState(false);
  const [configSection, setConfigSection] = useState<ConfigSection>("sets");
  const [changesMode, setChangesMode] = useState<"draft" | "rollback">("draft");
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
  const centerRef = useRef<HTMLDivElement | null>(null);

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

  useEffect(() => {
    if (centerRef.current) {
      centerRef.current.scrollTop = 0;
    }
  }, [workspace, activeScope]);

  const dirty = useMemo(() => {
    if (!doc || !snap || doc === snap.document) return false;
    return JSON.stringify(doc) !== JSON.stringify(snap.document);
  }, [doc, snap]);

  const handleWorkspaceChange = useCallback(
    (nextWorkspace: WorkspaceKey) => {
      setWorkspace(nextWorkspace);
      void refreshTelemetry();
    },
    [refreshTelemetry],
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

  const policyEntries = useMemo(() => {
    if (!doc) return [];
    return buildPolicyListItems(doc, deviceViews);
  }, [deviceViews, doc]);

  const overviewStats = useMemo(() => {
    return buildOverviewStats(
      snap?.revision ?? 0,
      deviceViews,
      accounts,
      liveListeners,
    );
  }, [accounts, deviceViews, liveListeners, snap?.revision]);

  const draftDiff = useMemo(() => {
    if (!doc || !snap || !dirty) return null;
    return computePolicyDiff(snap.document, doc, deviceViews);
  }, [deviceViews, dirty, doc, snap]);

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
    setImpactDrawerOpen(false);
    setChangesDrawerOpen(false);
    setLibraryDrawerOpen(true);
  }, []);

  const handleJumpToDevice = useCallback((rowKey: string) => {
    setFocusedAccountKey(rowKey);
    setAccountsSubTab("credentials");
    setImpactDrawerOpen(false);
    setWorkspace("accounts");
  }, []);

  const handleJumpPolicyFromAccount = useCallback((scope: PolicyScope) => {
    setActiveScope(scope);
    setWorkspace("policies");
  }, []);

  const handleOpenChangesDrawer = useCallback(
    (mode?: "draft" | "rollback") => {
      setChangesMode(mode ?? (dirty ? "draft" : "rollback"));
      setChangesDrawerOpen(true);
      void refreshTelemetry();
    },
    [dirty, refreshTelemetry],
  );

  const effectiveSimulateAccount = useMemo(() => {
    if (simulateAccountKey) {
      const found = deviceViews.find(
        (view) =>
          view.rowKey === simulateAccountKey ||
          view.identityKey === simulateAccountKey,
      );
      if (found) return found;
    }
    return deviceViews[0] ?? null;
  }, [deviceViews, simulateAccountKey]);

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
  const portalScopeClass = `policy-theme-scope${showRaw ? " policy-show-raw" : ""}`;
  const viewingScopeLabel = !activeScope
    ? t("policy.list.title")
    : activeScope.kind === "global"
      ? t("policy.list.globalTitle")
      : activeScope.kind === "plan"
        ? t("policy.dag.entryPlanTitle", { id: activeScope.planId })
        : t("policy.dag.entryAssignmentTitle", {
            id: `${activeScope.protocol}/${activeScope.user}`,
          });
  const topbarMoreMenuItems: MenuProps["items"] = [
    {
      key: "validate",
      label: t("policy.header.validate"),
      disabled: publishing,
      onClick: () => void handleValidate(),
    },
    {
      key: "discard",
      label: t("policy.header.discard"),
      disabled: !dirty || busy,
      onClick: () => applySnapshot(snap),
    },
    {
      key: "json",
      icon: <CodeOutlined />,
      label: t("policy.header.json"),
      onClick: () => setSource(formatJson(doc)),
    },
    {
      key: "refresh",
      icon: <ReloadOutlined />,
      label: t("policy.header.refresh"),
      disabled: busy,
      onClick: () => void reload(),
    },
    { type: "divider" },
    {
      key: "raw-toggle",
      label: showRaw
        ? t("policy.header.readableMode")
        : t("policy.header.rawMode"),
      onClick: () => setShowRaw((prev) => !prev),
    },
  ];
  const workspaceItems: Array<{
    key: WorkspaceKey;
    label: React.ReactNode;
  }> = [
    {
      key: "policies",
      label: (
        <Space size={6}>
          <BranchesOutlined />
          <span>{t("policy.nav.policies")}</span>
          <Tag style={{ marginInlineEnd: 0 }}>
            {t("policy.nav.policiesBadge", { count: policyEntries.length })}
          </Tag>
        </Space>
      ),
    },
    {
      key: "accounts",
      label: (
        <Space size={6}>
          <TeamOutlined />
          <span>{t("policy.nav.accounts")}</span>
          <Tag style={{ marginInlineEnd: 0 }}>
            {t("policy.nav.accountsBadge", {
              count: overviewStats.totalDevices,
            })}
          </Tag>
        </Space>
      ),
    },
  ];

  return (
    <div
      ref={centerRef}
      className={`policy-center${showRaw ? " policy-show-raw" : ""}`}
      data-testid="policy-center-root"
    >
      <div className="policy-shell">
        <div className="policy-header-card">
          <header className="policy-topbar">
            <Flex vertical gap={2}>
              <Space wrap size={8}>
                <Typography.Title level={4} style={{ margin: 0 }}>
                  {t("app.navPolicy")}
                </Typography.Title>
                <Tag
                  color={dirty ? "warning" : undefined}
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
                    onClick={() => handleOpenChangesDrawer("draft")}
                  >
                    {t("policy.header.draftPreviewPill", {
                      nextRev: nextRevision,
                      count: draftDiff.items.length,
                    })}
                  </Button>
                )}
                {!narrow && (
                  <Link to="/settings?tab=proxy">
                    <Button size="small" type="text" icon={<ApiOutlined />}>
                      {t("policy.header.listenersBadge", {
                        count: overviewStats.activeListenerProtocols.length,
                      })}
                    </Button>
                  </Link>
                )}
              </Space>
              {!narrow && (
                <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                  {t("policy.workspace.subtitle")}
                </Typography.Text>
              )}
            </Flex>

            {narrow ? (
              <Space size={6}>
                <Button
                  size="small"
                  type="primary"
                  disabled={!dirty || busy || publishing}
                  onClick={() => setPublishReviewOpen(true)}
                >
                  {t("policy.header.publish")}
                </Button>
                <Dropdown
                  trigger={["click"]}
                  placement="bottomRight"
                  menu={{ items: topbarMoreMenuItems }}
                >
                  <Button
                    size="small"
                    icon={<MoreOutlined />}
                    aria-label={t("policy.workspace.moreActions")}
                    data-testid="policy-topbar-more-btn"
                  />
                </Dropdown>
              </Space>
            ) : (
              <Space wrap size={8}>
                <Segmented
                  size="small"
                  aria-label={t("policy.header.termModeAria")}
                  value={showRaw ? "raw" : "readable"}
                  onChange={(value) => setShowRaw(value === "raw")}
                  options={[
                    {
                      value: "readable",
                      label: t("policy.header.readableMode"),
                    },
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
            )}
          </header>

          <nav
            className="policy-workspace-nav"
            aria-label={t("policy.nav.workspaceAria")}
          >
            <Tabs
              animated={false}
              activeKey={workspace}
              onChange={(key) => handleWorkspaceChange(key as WorkspaceKey)}
              items={workspaceItems.map((item) => ({
                key: item.key,
                label: item.label,
              }))}
            />
          </nav>
        </div>

        {alert}
        {(devicesError || statsError) && (
          <Alert
            type="warning"
            showIcon
            closable
            title={devicesError || statsError}
          />
        )}

        {workspace === "policies" && (
          <PolicyWorkspace
            doc={doc}
            dirty={dirty}
            showRaw={showRaw}
            deviceViews={deviceViews}
            policyEntries={policyEntries}
            activeScope={activeScope}
            onSelectScope={setActiveScope}
            onDocChange={setDoc}
            onOpenImpact={() => {
              setImpactDrawerOpen(true);
              void refreshTelemetry();
            }}
            onOpenChanges={() => handleOpenChangesDrawer()}
            onOpenSimulate={() => {
              setSimulateDrawerOpen(true);
              void refreshTelemetry();
            }}
            onOpenEvidence={() => {
              setFocusedAccountKey(null);
              setAccountsSubTab("evidence");
              setWorkspace("accounts");
              void refreshTelemetry();
            }}
            onOpenLibrary={(section) => {
              setConfigSection(section ?? "sets");
              setLibraryDrawerOpen(true);
            }}
            onJumpAccounts={(accountKey) => {
              setFocusedAccountKey(accountKey ?? null);
              setAccountsSubTab("credentials");
              setWorkspace("accounts");
            }}
          />
        )}

        {workspace === "accounts" && (
          <AccountsWorkspace
            key={accountsSubTab}
            snap={snap}
            doc={doc}
            dirty={dirty}
            deviceViews={deviceViews}
            devices={accounts?.rows}
            observed={observed}
            focusedAccountKey={focusedAccountKey}
            initialSubTab={accountsSubTab}
            onDocChange={setDoc}
            onJumpPolicy={handleJumpPolicyFromAccount}
            onOpenBindingsEditor={() => {
              setConfigSection("bindings");
              setLibraryDrawerOpen(true);
            }}
          />
        )}

        <Drawer
          title={t("policy.workspace.drawerImpactTitle")}
          rootClassName={portalScopeClass}
          styles={{ wrapper: { width: narrow ? "100%" : 980 } }}
          open={impactDrawerOpen}
          onClose={() => setImpactDrawerOpen(false)}
          destroyOnHidden
        >
          <PolicyImpact
            doc={doc}
            deviceViews={deviceViews}
            onJumpToDevice={handleJumpToDevice}
            onOpenConfigSection={handleOpenConfigSection}
          />
        </Drawer>

        <Drawer
          title={t("policy.workspace.drawerChangesTitle")}
          rootClassName={portalScopeClass}
          styles={{ wrapper: { width: narrow ? "100%" : 980 } }}
          open={changesDrawerOpen}
          onClose={() => setChangesDrawerOpen(false)}
          destroyOnHidden
        >
          <ChangesRollback
            key={changesMode}
            snap={snap}
            doc={doc}
            dirty={dirty}
            busy={busy || validating || publishing}
            deviceViews={deviceViews}
            initialMode={changesMode}
            viewingScopeLabel={viewingScopeLabel}
            onValidate={handleValidate}
            onPublish={handlePublish}
            onDiscard={() => applySnapshot(snap)}
            onRollback={handleRollback}
            onOpenConfigSection={handleOpenConfigSection}
          />
        </Drawer>

        <Drawer
          title={t("policy.workspace.drawerSimulateTitle")}
          rootClassName={portalScopeClass}
          styles={{ wrapper: { width: narrow ? "100%" : 860 } }}
          open={simulateDrawerOpen}
          onClose={() => setSimulateDrawerOpen(false)}
          destroyOnHidden
        >
          <Flex vertical gap={12}>
            {deviceViews.length > 0 ? (
              <>
                <Select
                  data-testid="policy-simulate-account-select"
                  style={{ width: "100%" }}
                  placeholder={t("policy.accounts.simulateSelectPlaceholder")}
                  value={effectiveSimulateAccount?.rowKey}
                  options={deviceViews.map((view) => ({
                    value: view.rowKey,
                    label: `${view.name} (${view.identityKey})`,
                  }))}
                  onChange={(value) => setSimulateAccountKey(value)}
                />
                {effectiveSimulateAccount && (
                  <DualTrackPanel
                    doc={doc}
                    publishedRevision={snap.revision}
                    dirty={dirty}
                    device={effectiveSimulateAccount}
                    observed={observed}
                  />
                )}
              </>
            ) : (
              <Typography.Text type="secondary">
                {t("policy.accounts.noEvidenceRows")}
              </Typography.Text>
            )}
          </Flex>
        </Drawer>

        <Drawer
          title={t("policy.workspace.drawerLibraryTitle")}
          rootClassName={portalScopeClass}
          styles={{ wrapper: { width: narrow ? "100%" : 980 } }}
          open={libraryDrawerOpen}
          onClose={() => setLibraryDrawerOpen(false)}
          destroyOnHidden
        >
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
        </Drawer>

        <Modal
          title={t("policy.changes.publishModalTitle", {
            rev: snap.revision,
            nextRev: nextRevision,
          })}
          rootClassName={portalScopeClass}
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
              <Alert
                type="info"
                showIcon
                data-testid="policy-global-scope-notice"
                title={t("policy.changes.globalScopeTitle")}
                description={
                  <Flex vertical gap={2}>
                    <span>{t("policy.changes.globalScopeDesc")}</span>
                    <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                      {t("policy.changes.globalScopeViewing", {
                        scope: viewingScopeLabel,
                      })}
                    </Typography.Text>
                  </Flex>
                }
              />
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
          rootClassName={portalScopeClass}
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
