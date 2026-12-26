import { useCallback, useEffect, useRef, useState } from "react";
import {
  Alert,
  Button,
  Card,
  Col,
  Divider,
  Input,
  InputNumber,
  List,
  Row,
  Space,
  Switch,
  Tag,
  Typography,
  message,
  theme,
} from "antd";
import {
  CheckCircleOutlined,
  DesktopOutlined,
  GlobalOutlined,
  ReloadOutlined,
  SettingOutlined,
  StopOutlined,
  ThunderboltOutlined,
  WarningOutlined,
} from "@ant-design/icons";
import {
  getAutomationStatus,
  getCuaHelperStatus,
  installCuaHelperApp,
  launchCuaHelperApp,
  openAutomationPermission,
  runLocalBrowserCommand,
  setAutomationAbort,
  setAutomationAppApproval,
  updateAutomationConfig,
  type AppApprovalDecision,
  type AutomationConfig,
  type AutomationStatusReport,
  type CuaHelperStatus,
  type PermissionState,
  type PermissionTarget,
} from "../../api/remoteInvoke";
import LocalAgentsMcpSection from "../../components/LocalAgentsMcpSection";
import {
  PERMISSION_REFRESH_POLL_INTERVAL_MS,
  PERMISSION_REFRESH_POLL_MAX_ATTEMPTS,
  formatPermissionOpenFeedback,
  getHelperPermissionItems,
  isPermissionGranted,
} from "../../utils/automationPermissions";

const { Text } = Typography;

function renderPermissionTag(state: PermissionState) {
  switch (state) {
    case "granted":
      return (
        <Tag color="success" icon={<CheckCircleOutlined />}>
          Granted
        </Tag>
      );
    case "denied":
      return (
        <Tag color="error" icon={<WarningOutlined />}>
          Missing
        </Tag>
      );
    case "unknown":
      return <Tag color="warning">Check</Tag>;
    default:
      return <Tag>N/A</Tag>;
  }
}

export default function AutomationPanel() {
  const { token } = theme.useToken();
  const [report, setReport] = useState<AutomationStatusReport | null>(null);
  const [helperStatus, setHelperStatus] = useState<CuaHelperStatus | null>(null);
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [launching, setLaunching] = useState(false);
  const [helperBusy, setHelperBusy] = useState(false);
  const [openingPerm, setOpeningPerm] = useState<string | null>(null);
  const [allowedAppsText, setAllowedAppsText] = useState("");
  const [blockedAppsText, setBlockedAppsText] = useState("");
  const [maxActionsPerMinute, setMaxActionsPerMinute] = useState<number>(120);
  const [settleMs, setSettleMs] = useState<number>(250);
  const [blockHighRiskShortcuts, setBlockHighRiskShortcuts] = useState<boolean>(true);
  const [requireAppApproval, setRequireAppApproval] = useState<boolean>(false);
  const [enableEscapeAbort, setEnableEscapeAbort] = useState<boolean>(true);
  const [allowedOriginsText, setAllowedOriginsText] = useState("");
  const [cdpEndpoint, setCdpEndpoint] = useState("");
  const [managedPort, setManagedPort] = useState<number>(9222);
  const [approvalAppInput, setApprovalAppInput] = useState("");
  const [updatingApproval, setUpdatingApproval] = useState(false);
  const permPollCleanupRef = useRef<(() => void) | null>(null);
  const mountedRef = useRef(true);

  const syncForm = (cfg: AutomationConfig) => {
    setAllowedAppsText(cfg.computer_use.allowed_apps.join(", "));
    setBlockedAppsText(cfg.computer_use.blocked_apps.join(", "));
    setMaxActionsPerMinute(cfg.computer_use.max_actions_per_minute ?? 120);
    setSettleMs(cfg.computer_use.settle_ms ?? 250);
    setBlockHighRiskShortcuts(cfg.computer_use.block_high_risk_shortcuts ?? true);
    setRequireAppApproval(cfg.computer_use.require_app_approval ?? false);
    setEnableEscapeAbort(cfg.computer_use.enable_escape_abort ?? true);
    setAllowedOriginsText(cfg.browser_use.allowed_origins.join(", "));
    setCdpEndpoint(cfg.browser_use.cdp_endpoint || "");
    setManagedPort(cfg.browser_use.managed_cdp_port);
  };

  const refreshStatusOnly = useCallback(async () => {
    const [data, helper] = await Promise.all([
      getAutomationStatus(),
      getCuaHelperStatus().catch(() => null),
    ]);
    const resolvedHelper = helper ?? data.cua_helper ?? null;
    setReport(data);
    setHelperStatus(resolvedHelper);
    return { data, helper: resolvedHelper };
  }, []);

  const refresh = useCallback(async () => {
    setLoading(true);
    try {
      const { data } = await refreshStatusOnly();
      syncForm(data.config);
    } catch (err) {
      message.error(
        err instanceof Error ? err.message : "Failed to load automation status",
      );
    } finally {
      setLoading(false);
    }
  }, [refreshStatusOnly]);

  const stopPermissionRefreshPoll = useCallback(() => {
    permPollCleanupRef.current?.();
    permPollCleanupRef.current = null;
  }, []);

  const startPermissionRefreshPoll = useCallback(
    (permissionId: string, target: PermissionTarget) => {
      stopPermissionRefreshPoll();
      let cancelled = false;
      let inFlight = false;
      let attempts = 0;

      const stop = () => {
        if (cancelled) return;
        cancelled = true;
        window.clearInterval(timer);
        window.removeEventListener("focus", onFocus);
        if (permPollCleanupRef.current === stop) {
          permPollCleanupRef.current = null;
        }
      };

      const checkOnce = async (countAttempt: boolean) => {
        if (cancelled || inFlight) return;
        if (countAttempt) {
          attempts += 1;
        }
        inFlight = true;
        try {
          const { data, helper } = await refreshStatusOnly();
          if (
            !cancelled &&
            isPermissionGranted(data, helper, permissionId, target)
          ) {
            stop();
            return;
          }
        } catch {
          // Silent background poll; explicit refresh surfaces errors.
        } finally {
          inFlight = false;
        }
        if (attempts >= PERMISSION_REFRESH_POLL_MAX_ATTEMPTS) {
          stop();
        }
      };

      const onFocus = () => {
        void checkOnce(false);
      };

      const timer = window.setInterval(() => {
        void checkOnce(true);
      }, PERMISSION_REFRESH_POLL_INTERVAL_MS);

      window.addEventListener("focus", onFocus);
      permPollCleanupRef.current = stop;
    },
    [refreshStatusOnly, stopPermissionRefreshPoll],
  );

  useEffect(() => {
    void refresh();
  }, [refresh]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      stopPermissionRefreshPoll();
    };
  }, [stopPermissionRefreshPoll]);

  const pendingApprovals = report?.approvals?.pending ?? [];
  const shouldPollLiveStatus = Boolean(
    report?.config.computer_use.require_app_approval ||
      report?.abort.takeover_active ||
      pendingApprovals.length > 0,
  );

  useEffect(() => {
    if (!shouldPollLiveStatus) return;
    let cancelled = false;
    const timer = window.setInterval(() => {
      void getAutomationStatus()
        .then((data) => {
          if (!cancelled) {
            setReport(data);
            if (data.cua_helper) {
              setHelperStatus(data.cua_helper);
            }
          }
        })
        .catch(() => {
          // Silent background poll; explicit refresh surfaces errors.
        });
    }, 4000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [shouldPollLiveStatus]);

  const saveConfig = async (next: AutomationConfig) => {
    setSaving(true);
    try {
      await updateAutomationConfig(next);
      message.success("Automation policy saved.");
      await refresh();
    } catch (err) {
      message.error(
        err instanceof Error ? err.message : "Failed to save automation policy",
      );
    } finally {
      setSaving(false);
    }
  };

  const handleSaveFields = async () => {
    if (!report) return;
    const splitList = (raw: string) =>
      raw
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean);
    const next: AutomationConfig = {
      ...report.config,
      computer_use: {
        ...report.config.computer_use,
        allowed_apps: splitList(allowedAppsText),
        blocked_apps: splitList(blockedAppsText),
        max_actions_per_minute: Math.max(0, Math.floor(maxActionsPerMinute || 0)),
        settle_ms: Math.max(0, Math.floor(settleMs || 0)),
        block_high_risk_shortcuts: blockHighRiskShortcuts,
        require_app_approval: requireAppApproval,
        enable_escape_abort: enableEscapeAbort,
      },
      browser_use: {
        ...report.config.browser_use,
        cdp_endpoint: cdpEndpoint.trim() ? cdpEndpoint.trim() : null,
        managed_cdp_port: managedPort || 9222,
        allowed_origins: splitList(allowedOriginsText),
      },
    };
    await saveConfig(next);
  };

  const handleOpenPerm = async (
    id: string,
    target: PermissionTarget = "local",
  ) => {
    const busyKey = target === "helper" ? `helper:${id}` : id;
    setOpeningPerm(busyKey);
    try {
      await openAutomationPermission(id, target);
      let grantedNow = false;
      try {
        const latest = await refreshStatusOnly();
        grantedNow = isPermissionGranted(latest.data, latest.helper, id, target);
      } catch {
        // Keep going and allow short background poll to pick up status.
      }
      if (!mountedRef.current) {
        return;
      }
      const feedback = formatPermissionOpenFeedback(id, target, grantedNow);
      if (feedback.kind === "success") {
        message.success(feedback.text);
      } else {
        message.info(feedback.text);
      }
      if (grantedNow) {
        stopPermissionRefreshPoll();
      } else {
        startPermissionRefreshPoll(id, target);
      }
    } catch (err) {
      if (mountedRef.current) {
        message.error(
          err instanceof Error ? err.message : "Failed to open system settings",
        );
      }
    } finally {
      if (mountedRef.current) {
        setOpeningPerm(null);
      }
    }
  };

  const handleToggleAbort = async () => {
    if (!report) return;
    try {
      if (report.abort.aborted) {
        await setAutomationAbort({ reset: true });
        message.success("Automation kill-switch reset.");
      } else {
        await setAutomationAbort({ reason: "stopped from WebUI" });
        message.warning("Emergency kill-switch activated. All remote automation blocked.");
      }
      await refresh();
    } catch (err) {
      message.error(err instanceof Error ? err.message : "Abort toggle failed");
    }
  };

  const handleLaunchBrowser = async () => {
    setLaunching(true);
    try {
      await runLocalBrowserCommand("launch", {});
      message.success("Managed browser CDP endpoint is ready.");
      await refresh();
    } catch (err) {
      message.error(
        err instanceof Error ? err.message : "Failed to launch browser",
      );
    } finally {
      setLaunching(false);
    }
  };

  const handleInstallAndLaunchHelper = async () => {
    setHelperBusy(true);
    try {
      await installCuaHelperApp();
      await launchCuaHelperApp();
      message.success(
        "Installed and launched Bifrost Computer Use.app helper.",
      );
      await refresh();
    } catch (err) {
      message.error(
        err instanceof Error
          ? err.message
          : "Failed to install or launch Computer Use helper app",
      );
    } finally {
      setHelperBusy(false);
    }
  };

  const handleApprovalDecision = async (
    rawApp: string,
    decision: AppApprovalDecision,
  ) => {
    const app = rawApp.trim();
    if (!app) return;
    setUpdatingApproval(true);
    try {
      await setAutomationAppApproval(app, decision);
      if (decision !== "clear") {
        setApprovalAppInput("");
      }
      const label =
        decision === "always"
          ? `Approved "${app}" always.`
          : decision === "session"
            ? `Approved "${app}" for this session.`
            : decision === "deny"
              ? `Denied "${app}".`
              : `Cleared approval state for "${app}".`;
      message.success(label);
      await refresh();
    } catch (err) {
      message.error(
        err instanceof Error
          ? err.message
          : "Failed to update application approval",
      );
    } finally {
      setUpdatingApproval(false);
    }
  };

  if (!report) {
    return (
      <Card
        size="small"
        title="Computer Use & Browser Use"
        loading={loading}
        style={{ marginBottom: 16 }}
      />
    );
  }

  return (
    <Card
      size="small"
      data-testid="automation-panel"
      styles={{ title: { whiteSpace: "normal", paddingBlock: 8 } }}
      title={
        <Space wrap style={{ width: "100%", justifyContent: "space-between" }}>
          <Space wrap size={6}>
            <DesktopOutlined />
            <span>Computer Use &amp; Browser Use</span>
            {report.abort.aborted && <Tag color="error">ABORTED</Tag>}
            {report.abort.takeover_active && !report.abort.aborted && (
              <Tag color="warning" icon={<WarningOutlined />}>
                TAKEOVER ACTIVE
              </Tag>
            )}
            {report.abort.escape_listener_active ? (
              <Tag color="processing">Esc Abort Armed</Tag>
            ) : (
              <Tag>Esc Listener Idle</Tag>
            )}
          </Space>
          <Space wrap>
            <Button
              size="small"
              danger={!report.abort.aborted}
              icon={<StopOutlined />}
              onClick={() => void handleToggleAbort()}
            >
              {report.abort.aborted ? "Resume Automation" : "Emergency Stop"}
            </Button>
            <Button
              size="small"
              icon={<ReloadOutlined />}
              loading={loading}
              onClick={() => void refresh()}
            >
              Refresh
            </Button>
          </Space>
        </Space>
      }
      style={{
        marginBottom: 16,
        background: token.colorBgContainer,
        borderColor: token.colorBorderSecondary,
      }}
    >
      {report.abort.takeover_active && (
        <Alert
          type="warning"
          showIcon
          style={{ marginBottom: 12 }}
          data-testid="automation-takeover-banner"
          message="Remote Computer Use active — press physical Esc or click Emergency Stop to interrupt"
          description={
            report.abort.escape_listener_active
              ? "Physical Esc emergency abort listener is active on this machine."
              : "Physical Esc listener is currently inactive; use Emergency Stop above to interrupt immediately."
          }
        />
      )}

      {pendingApprovals.length > 0 && (
        <Alert
          type="warning"
          showIcon
          style={{ marginBottom: 12 }}
          data-testid="automation-pending-approvals"
          message={`Pending App Approval Requests (${pendingApprovals.length})`}
          description={
            <Space direction="vertical" size={8} style={{ width: "100%", marginTop: 4 }}>
              <Text type="secondary" style={{ fontSize: 12 }}>
                A remote Computer Use call requested access to the following application(s). Choose an approval decision below:
              </Text>
              {pendingApprovals.map((app) => (
                <div
                  key={`pending-${app}`}
                  data-testid={`automation-pending-app-${app}`}
                  style={{
                    display: "flex",
                    alignItems: "center",
                    justifyContent: "space-between",
                    flexWrap: "wrap",
                    gap: 8,
                    padding: "6px 10px",
                    borderRadius: token.borderRadiusSM,
                    background: token.colorBgContainer,
                    border: `1px solid ${token.colorBorderSecondary}`,
                  }}
                >
                  <Space size={6}>
                    <Tag color="warning" style={{ marginInlineEnd: 0 }}>
                      Pending
                    </Tag>
                    <Text strong>{app}</Text>
                  </Space>
                  <Space wrap size={6}>
                    <Button
                      size="small"
                      type="primary"
                      ghost
                      loading={updatingApproval}
                      onClick={() => void handleApprovalDecision(app, "always")}
                    >
                      Approve Always
                    </Button>
                    <Button
                      size="small"
                      loading={updatingApproval}
                      onClick={() => void handleApprovalDecision(app, "session")}
                    >
                      Approve Session
                    </Button>
                    <Button
                      size="small"
                      danger
                      loading={updatingApproval}
                      onClick={() => void handleApprovalDecision(app, "deny")}
                    >
                      Deny
                    </Button>
                  </Space>
                </div>
              ))}
            </Space>
          }
        />
      )}

      {report.permissions.carrier.warning && (
        <Alert
          type="warning"
          showIcon
          style={{ marginBottom: 12 }}
          message={`Carrier: ${report.permissions.carrier.display_name}`}
          description={report.permissions.carrier.warning}
        />
      )}

      <Row gutter={[16, 16]}>
        <Col xs={24} lg={12}>
          <Space
            style={{
              width: "100%",
              justifyContent: "space-between",
              marginBottom: 8,
            }}
          >
            <Space>
              <DesktopOutlined />
              <Text strong>Computer Use</Text>
              {report.permissions.computer_use_ready ? (
                <Tag color="success">Permissions Ready</Tag>
              ) : (
                <Tag color="warning">Needs Permissions</Tag>
              )}
            </Space>
            <Switch
              checked={report.config.computer_use.enabled}
              loading={saving}
              onChange={(checked) =>
                void saveConfig({
                  ...report.config,
                  computer_use: { ...report.config.computer_use, enabled: checked },
                })
              }
            />
          </Space>

          <List
            size="small"
            dataSource={report.permissions.items}
            renderItem={(item) => (
              <List.Item
                data-testid={`automation-permission-item-${item.id}`}
                actions={
                  item.settings_url
                    ? [
                        <Button
                          key="open"
                          size="small"
                          data-testid={`automation-authorize-${item.id}`}
                          icon={<SettingOutlined />}
                          loading={openingPerm === item.id}
                          onClick={() => void handleOpenPerm(item.id, "local")}
                        >
                          Authorize
                        </Button>,
                      ]
                    : []
                }
              >
                <List.Item.Meta
                  title={
                    <Space size={6}>
                      <Text>{item.title}</Text>
                      {renderPermissionTag(item.state)}
                    </Space>
                  }
                  description={
                    <Text type="secondary" style={{ fontSize: 12 }}>
                      {item.guidance}
                    </Text>
                  }
                />
              </List.Item>
            )}
          />

          {report.permissions.platform === "macos" && (
            <Card
              size="small"
              data-testid="automation-cua-helper-card"
              title={
                <Space wrap size={6}>
                  <Text strong style={{ fontSize: 12 }}>
                    Bifrost Computer Use.app Helper (TCC + Overlay)
                  </Text>
                  {helperStatus?.installed ? (
                    <Tag color="success" style={{ marginInlineEnd: 0 }}>
                      Installed
                    </Tag>
                  ) : (
                    <Tag style={{ marginInlineEnd: 0 }}>Not Installed</Tag>
                  )}
                  {helperStatus?.running ? (
                    <Tag color="processing" style={{ marginInlineEnd: 0 }}>
                      Running
                    </Tag>
                  ) : (
                    <Tag style={{ marginInlineEnd: 0 }}>Stopped</Tag>
                  )}
                  {helperStatus?.accessibility_trusted &&
                  helperStatus?.screen_recording_granted ? (
                    <Tag
                      color="success"
                      icon={<CheckCircleOutlined />}
                      style={{ marginInlineEnd: 0 }}
                    >
                      TCC Ready
                    </Tag>
                  ) : (
                    <Tag color="warning" style={{ marginInlineEnd: 0 }}>
                      TCC Needed
                    </Tag>
                  )}
                </Space>
              }
              style={{
                marginTop: 8,
                background: token.colorFillAlter,
                borderColor: token.colorBorderSecondary,
              }}
              styles={{ body: { padding: 10 } }}
            >
              <Space direction="vertical" size={8} style={{ width: "100%" }}>
                <Text type="secondary" style={{ fontSize: 12 }}>
                  Installing <Text code>Bifrost Computer Use.app</Text> gives
                  Bifrost a stable signed macOS TCC identity independent of
                  Terminal and enables the full-screen glowing takeover border +
                  virtual cursor overlay.
                </Text>
                <div
                  data-testid="automation-helper-tcc-list"
                  style={{
                    display: "flex",
                    flexDirection: "column",
                    gap: 6,
                  }}
                >
                  {getHelperPermissionItems(helperStatus).map((entry) => (
                    <div
                      key={`helper-tcc-${entry.id}`}
                      data-testid={`automation-helper-tcc-${entry.id}`}
                      style={{
                        display: "flex",
                        alignItems: "center",
                        justifyContent: "space-between",
                        flexWrap: "wrap",
                        gap: 8,
                        padding: "4px 8px",
                        borderRadius: token.borderRadiusSM,
                        background: token.colorBgContainer,
                        border: `1px solid ${token.colorBorderSecondary}`,
                      }}
                    >
                      <Space size={6}>
                        <Text style={{ fontSize: 12 }}>{entry.label}</Text>
                        {renderPermissionTag(entry.state)}
                      </Space>
                      {helperStatus?.running && (
                        <Button
                          size="small"
                          data-testid={`automation-helper-authorize-${entry.id}`}
                          icon={<SettingOutlined />}
                          loading={openingPerm === `helper:${entry.id}`}
                          onClick={() => void handleOpenPerm(entry.id, "helper")}
                        >
                          Authorize
                        </Button>
                      )}
                    </div>
                  ))}
                </div>
                <Space wrap size={8}>
                  <Button
                    size="small"
                    type="primary"
                    ghost
                    icon={<ThunderboltOutlined />}
                    loading={helperBusy}
                    onClick={() => void handleInstallAndLaunchHelper()}
                  >
                    Install &amp; Launch Helper App
                  </Button>
                  {helperStatus?.app_path && (
                    <Text type="secondary" style={{ fontSize: 11 }}>
                      Bundle: {helperStatus.bundle_id}
                    </Text>
                  )}
                </Space>
              </Space>
            </Card>
          )}

          <Space direction="vertical" size={8} style={{ width: "100%", marginTop: 8 }}>
            <div>
              <Text type="secondary" style={{ fontSize: 12 }}>
                Allowed Apps (comma-separated, empty = allow all non-blocked)
              </Text>
              <Input
                size="small"
                value={allowedAppsText}
                onChange={(e) => setAllowedAppsText(e.target.value)}
                placeholder="e.g. Safari, com.google.*"
              />
            </div>
            <div>
              <Text type="secondary" style={{ fontSize: 12 }}>
                Blocked Apps (always denied)
              </Text>
              <Input
                size="small"
                value={blockedAppsText}
                onChange={(e) => setBlockedAppsText(e.target.value)}
                placeholder="Keychain Access, 1Password"
              />
            </div>
            <Space wrap size={[12, 8]}>
              <Space size={6}>
                <Text type="secondary" style={{ fontSize: 12 }}>
                  Rate Limit (actions/min, 0 = unlimited):
                </Text>
                <InputNumber
                  size="small"
                  min={0}
                  max={10000}
                  value={maxActionsPerMinute}
                  onChange={(v) => setMaxActionsPerMinute(Number(v) || 0)}
                  style={{ width: 84 }}
                />
              </Space>
              <Space size={6}>
                <Text type="secondary" style={{ fontSize: 12 }}>
                  Post-Action Settle (ms):
                </Text>
                <InputNumber
                  size="small"
                  min={0}
                  max={10000}
                  value={settleMs}
                  onChange={(v) => setSettleMs(Number(v) || 0)}
                  style={{ width: 84 }}
                />
              </Space>
            </Space>
            <Space direction="vertical" size={6} style={{ width: "100%" }}>
              <Space style={{ width: "100%", justifyContent: "space-between" }}>
                <Text type="secondary" style={{ fontSize: 12 }}>
                  Block High-Risk Shortcuts (Cmd+Q / Force Quit / Lock)
                </Text>
                <Switch
                  size="small"
                  checked={blockHighRiskShortcuts}
                  loading={saving}
                  onChange={(checked) => {
                    setBlockHighRiskShortcuts(checked);
                    void saveConfig({
                      ...report.config,
                      computer_use: {
                        ...report.config.computer_use,
                        block_high_risk_shortcuts: checked,
                      },
                    });
                  }}
                />
              </Space>
              <Space style={{ width: "100%", justifyContent: "space-between" }}>
                <Text type="secondary" style={{ fontSize: 12 }}>
                  Require Per-App Approval
                </Text>
                <Switch
                  size="small"
                  checked={requireAppApproval}
                  loading={saving}
                  onChange={(checked) => {
                    setRequireAppApproval(checked);
                    void saveConfig({
                      ...report.config,
                      computer_use: {
                        ...report.config.computer_use,
                        require_app_approval: checked,
                      },
                    });
                  }}
                />
              </Space>
              <Space style={{ width: "100%", justifyContent: "space-between" }}>
                <Text type="secondary" style={{ fontSize: 12 }}>
                  Physical Esc Emergency Abort
                </Text>
                <Switch
                  size="small"
                  checked={enableEscapeAbort}
                  loading={saving}
                  onChange={(checked) => {
                    setEnableEscapeAbort(checked);
                    void saveConfig({
                      ...report.config,
                      computer_use: {
                        ...report.config.computer_use,
                        enable_escape_abort: checked,
                      },
                    });
                  }}
                />
              </Space>
            </Space>

            <Card
              size="small"
              data-testid="automation-per-app-approvals"
              title={
                <Text strong style={{ fontSize: 12 }}>
                  Per-App Approvals (Always / Session / Deny)
                </Text>
              }
              style={{
                marginTop: 4,
                background: token.colorFillAlter,
                borderColor: token.colorBorderSecondary,
              }}
              styles={{ body: { padding: 10 } }}
            >
              <Space direction="vertical" size={8} style={{ width: "100%" }}>
                <Input
                  size="small"
                  value={approvalAppInput}
                  onChange={(e) => setApprovalAppInput(e.target.value)}
                  placeholder="App name or bundle ID (e.g. Safari, com.apple.Notes)"
                  disabled={updatingApproval}
                  onPressEnter={() =>
                    void handleApprovalDecision(approvalAppInput, "session")
                  }
                />
                <Space wrap size={6}>
                  <Button
                    size="small"
                    type="primary"
                    ghost
                    loading={updatingApproval}
                    disabled={!approvalAppInput.trim()}
                    onClick={() =>
                      void handleApprovalDecision(approvalAppInput, "always")
                    }
                  >
                    Approve Always
                  </Button>
                  <Button
                    size="small"
                    loading={updatingApproval}
                    disabled={!approvalAppInput.trim()}
                    onClick={() =>
                      void handleApprovalDecision(approvalAppInput, "session")
                    }
                  >
                    Approve Session
                  </Button>
                  <Button
                    size="small"
                    danger
                    loading={updatingApproval}
                    disabled={!approvalAppInput.trim()}
                    onClick={() =>
                      void handleApprovalDecision(approvalAppInput, "deny")
                    }
                  >
                    Deny
                  </Button>
                </Space>

                <div>
                  <Text type="secondary" style={{ fontSize: 11, display: "block", marginBottom: 4 }}>
                    Always Approved
                  </Text>
                  <Space wrap size={[4, 4]}>
                    {(report.approvals?.always ?? []).length > 0 ? (
                      (report.approvals?.always ?? []).map((app) => (
                        <Tag
                          key={`always-${app}`}
                          color="green"
                          closable
                          onClose={(e) => {
                            e.preventDefault();
                            void handleApprovalDecision(app, "clear");
                          }}
                        >
                          {app}
                        </Tag>
                      ))
                    ) : (
                      <Text type="secondary" style={{ fontSize: 11 }}>
                        None
                      </Text>
                    )}
                  </Space>
                </div>

                <div>
                  <Text type="secondary" style={{ fontSize: 11, display: "block", marginBottom: 4 }}>
                    Session Approved
                  </Text>
                  <Space wrap size={[4, 4]}>
                    {(report.approvals?.session ?? []).length > 0 ? (
                      (report.approvals?.session ?? []).map((app) => (
                        <Tag
                          key={`session-${app}`}
                          color="blue"
                          closable
                          onClose={(e) => {
                            e.preventDefault();
                            void handleApprovalDecision(app, "clear");
                          }}
                        >
                          {app}
                        </Tag>
                      ))
                    ) : (
                      <Text type="secondary" style={{ fontSize: 11 }}>
                        None
                      </Text>
                    )}
                  </Space>
                </div>

                <div>
                  <Text type="secondary" style={{ fontSize: 11, display: "block", marginBottom: 4 }}>
                    Denied
                  </Text>
                  <Space wrap size={[4, 4]}>
                    {(report.approvals?.denied ?? []).length > 0 ? (
                      (report.approvals?.denied ?? []).map((app) => (
                        <Tag
                          key={`denied-${app}`}
                          color="red"
                          closable
                          onClose={(e) => {
                            e.preventDefault();
                            void handleApprovalDecision(app, "clear");
                          }}
                        >
                          {app}
                        </Tag>
                      ))
                    ) : (
                      <Text type="secondary" style={{ fontSize: 11 }}>
                        None
                      </Text>
                    )}
                  </Space>
                </div>
              </Space>
            </Card>
          </Space>
        </Col>

        <Col xs={24} lg={12}>
          <Space
            style={{
              width: "100%",
              justifyContent: "space-between",
              marginBottom: 8,
            }}
          >
            <Space>
              <GlobalOutlined />
              <Text strong>Browser Use (CDP)</Text>
              {report.browser.connected ? (
                <Tag color="success">
                  Connected ({report.browser.open_tabs} tabs)
                </Tag>
              ) : (
                <Tag>Disconnected</Tag>
              )}
            </Space>
            <Switch
              checked={report.config.browser_use.enabled}
              loading={saving}
              onChange={(checked) =>
                void saveConfig({
                  ...report.config,
                  browser_use: { ...report.config.browser_use, enabled: checked },
                })
              }
            />
          </Space>

          <Space direction="vertical" size={8} style={{ width: "100%" }}>
            <Space wrap>
              <Button
                size="small"
                type="primary"
                ghost
                loading={launching}
                onClick={() => void handleLaunchBrowser()}
              >
                Launch Managed Browser
              </Button>
              <Text type="secondary" style={{ fontSize: 12 }}>
                Browsers:{" "}
                {report.browser.installed_browsers.length > 0
                  ? report.browser.installed_browsers.map((b) => b.name).join(", ")
                  : "None detected"}
              </Text>
            </Space>
            <div>
              <Text type="secondary" style={{ fontSize: 12 }}>
                Explicit CDP Endpoint (optional, overrides managed port)
              </Text>
              <Input
                size="small"
                value={cdpEndpoint}
                onChange={(e) => setCdpEndpoint(e.target.value)}
                placeholder="http://127.0.0.1:9222"
              />
            </div>
            <Space wrap>
              <Text type="secondary" style={{ fontSize: 12 }}>
                Managed CDP Port:
              </Text>
              <InputNumber
                size="small"
                min={1024}
                max={65535}
                value={managedPort}
                onChange={(v) => setManagedPort(Number(v) || 9222)}
              />
              <Text type="secondary" style={{ fontSize: 12 }}>
                Route via Bifrost Proxy:
              </Text>
              <Switch
                size="small"
                checked={report.config.browser_use.use_bifrost_proxy}
                onChange={(checked) =>
                  void saveConfig({
                    ...report.config,
                    browser_use: {
                      ...report.config.browser_use,
                      use_bifrost_proxy: checked,
                    },
                  })
                }
              />
            </Space>
            <div>
              <Text type="secondary" style={{ fontSize: 12 }}>
                Allowed Origins (comma-separated, empty = any http/https)
              </Text>
              <Input
                size="small"
                value={allowedOriginsText}
                onChange={(e) => setAllowedOriginsText(e.target.value)}
                placeholder="e.g. http://127.0.0.1:8080, *.example.com"
              />
            </div>
            <Text type="secondary" style={{ fontSize: 11 }}>
              Mode: {report.browser.connection_mode || "http_cdp"} · Managed Profile:{" "}
              {report.browser.managed_profile_dir}
            </Text>
            {!report.browser.connected && report.browser.setup_guidance && (
              <Alert
                type="info"
                showIcon
                style={{ fontSize: 12 }}
                message="Browser CDP Setup"
                description={report.browser.setup_guidance}
              />
            )}
          </Space>
        </Col>
      </Row>

      <LocalAgentsMcpSection
        agents={report.local_agents ?? []}
        onRefresh={async () => {
          await refreshStatusOnly();
        }}
      />

      <Divider style={{ margin: "12px 0" }} />

      <Space wrap style={{ width: "100%", justifyContent: "space-between" }}>
        <Space>
          <Text type="secondary" style={{ fontSize: 12 }}>
            Startup Onboarding Prompt:
          </Text>
          <Switch
            size="small"
            checked={!report.config.onboarding.dismissed}
            onChange={(checked) =>
              void saveConfig({
                ...report.config,
                onboarding: {
                  dismissed: !checked,
                  updated_at: Date.now(),
                },
              })
            }
          />
        </Space>
        <Button
          size="small"
          type="primary"
          loading={saving}
          onClick={() => void handleSaveFields()}
        >
          Save Automation Policy
        </Button>
      </Space>
    </Card>
  );
}
