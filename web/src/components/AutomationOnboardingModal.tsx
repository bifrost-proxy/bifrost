import { useCallback, useEffect, useRef, useState } from "react";
import { useLocation } from "react-router-dom";
import {
  Alert,
  Button,
  Divider,
  List,
  Modal,
  Space,
  Steps,
  Tag,
  Typography,
  message,
  theme,
} from "antd";
import {
  CheckCircleOutlined,
  CopyOutlined,
  DesktopOutlined,
  FolderOpenOutlined,
  GlobalOutlined,
  ReloadOutlined,
  SettingOutlined,
  ThunderboltOutlined,
  WarningOutlined,
} from "@ant-design/icons";
import {
  getAutomationStatus,
  getCuaHelperStatus,
  installCuaHelperApp,
  installLocalBrowserExtension,
  launchCuaHelperApp,
  openAutomationPermission,
  openBrowserExtensionDir,
  runLocalBrowserCommand,
  setCodexCompatBridge,
  updateAutomationConfig,
  type AutomationStatusReport,
  type CuaHelperStatus,
  type PermissionState,
  type PermissionTarget,
} from "../api/remoteInvoke";
import {
  PERMISSION_REFRESH_POLL_INTERVAL_MS,
  PERMISSION_REFRESH_POLL_MAX_ATTEMPTS,
  formatPermissionOpenFeedback,
  getHelperPermissionItems,
  isPermissionGranted,
} from "../utils/automationPermissions";
import { copyToClipboard } from "../utils/clipboard";
import LocalAgentsMcpSection from "./LocalAgentsMcpSection";

const { Text, Paragraph } = Typography;

const SESSION_SUPPRESS_KEY = "bifrost.automationOnboarding.sessionDismissed";

function permissionTag(state: PermissionState) {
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

export default function AutomationOnboardingModal() {
  const location = useLocation();
  const { token } = theme.useToken();
  const [open, setOpen] = useState(false);
  const [report, setReport] = useState<AutomationStatusReport | null>(null);
  const [helperStatus, setHelperStatus] = useState<CuaHelperStatus | null>(null);
  const [loading, setLoading] = useState(false);
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const permPollCleanupRef = useRef<(() => void) | null>(null);
  const mountedRef = useRef(true);
  const openRef = useRef(false);

  const isAuthPage =
    location.pathname.startsWith("/login") ||
    location.pathname.startsWith("/sync-login");

  const fetchStatusSilent = useCallback(async () => {
    const [data, helper] = await Promise.all([
      getAutomationStatus(),
      getCuaHelperStatus().catch(() => null),
    ]);
    const resolvedHelper = helper ?? data.cua_helper ?? null;
    setReport(data);
    setHelperStatus(resolvedHelper);
    return { data, helper: resolvedHelper };
  }, []);

  const fetchStatus = useCallback(
    async (autoOpen: boolean) => {
      setLoading(true);
      try {
        const { data } = await fetchStatusSilent();
        if (autoOpen && data.should_prompt_onboarding) {
          setOpen(true);
        }
        if (!data.should_prompt_onboarding && autoOpen) {
          setOpen(false);
        }
      } catch {
        // Never block startup if backend is warming up or auth gate is active.
      } finally {
        setLoading(false);
      }
    },
    [fetchStatusSilent],
  );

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
          const { data, helper } = await fetchStatusSilent();
          if (
            !cancelled &&
            isPermissionGranted(data, helper, permissionId, target)
          ) {
            stop();
            return;
          }
        } catch {
          // Silent background poll; explicit re-check surfaces errors.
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
    [fetchStatusSilent, stopPermissionRefreshPoll],
  );

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      stopPermissionRefreshPoll();
    };
  }, [stopPermissionRefreshPoll]);

  useEffect(() => {
    openRef.current = open;
    if (!open) {
      stopPermissionRefreshPoll();
    }
  }, [open, stopPermissionRefreshPoll]);

  useEffect(() => {
    if (
      isAuthPage ||
      (typeof navigator !== "undefined" && navigator.webdriver === true)
    ) {
      return;
    }
    try {
      if (sessionStorage.getItem(SESSION_SUPPRESS_KEY) === "1") {
        return;
      }
    } catch {
      // ignore storage restrictions
    }
    const timer = window.setTimeout(() => {
      void fetchStatus(true);
    }, 1200);
    return () => window.clearTimeout(timer);
  }, [fetchStatus, isAuthPage]);

  const runAction = async (key: string, fn: () => Promise<void>) => {
    setBusyAction(key);
    try {
      await fn();
      await fetchStatus(false);
    } catch (err) {
      message.error(err instanceof Error ? err.message : "Operation failed");
    } finally {
      setBusyAction(null);
    }
  };

  const handleOpenPermission = async (
    permissionId: string,
    target: PermissionTarget = "local",
  ) => {
    const busyKey =
      target === "helper" ? `helper-perm:${permissionId}` : `perm:${permissionId}`;
    setBusyAction(busyKey);
    try {
      await openAutomationPermission(permissionId, target);
      let grantedNow = false;
      try {
        const latest = await fetchStatusSilent();
        grantedNow = isPermissionGranted(
          latest.data,
          latest.helper,
          permissionId,
          target,
        );
      } catch {
        // Keep going so bounded background poll can pick up status.
      }
      if (!mountedRef.current) {
        return;
      }
      const feedback = formatPermissionOpenFeedback(
        permissionId,
        target,
        grantedNow,
      );
      if (feedback.kind === "success") {
        message.success(feedback.text);
      } else {
        message.info(feedback.text);
      }
      if (grantedNow || !openRef.current) {
        stopPermissionRefreshPoll();
      } else {
        startPermissionRefreshPoll(permissionId, target);
      }
    } catch (err) {
      if (mountedRef.current) {
        message.error(err instanceof Error ? err.message : "Operation failed");
      }
    } finally {
      if (mountedRef.current) {
        setBusyAction(null);
      }
    }
  };

  const handleDismissLater = () => {
    try {
      sessionStorage.setItem(SESSION_SUPPRESS_KEY, "1");
    } catch {
      // ignore
    }
    setOpen(false);
  };

  const handleDismissForever = async () => {
    if (!report) {
      setOpen(false);
      return;
    }
    await runAction("dismiss", async () => {
      await updateAutomationConfig({
        ...report.config,
        onboarding: {
          dismissed: true,
          updated_at: Date.now(),
        },
      });
      setOpen(false);
    });
  };

  if (!report) {
    return null;
  }

  const ext = report.browser.extension;
  const currentStep = !report.permissions.computer_use_ready
    ? 0
    : !report.browser.connected
      ? 1
      : 2;

  return (
    <Modal
      open={open}
      title="Remote Computer Use & Browser Use Setup"
      onCancel={handleDismissLater}
      width={680}
      footer={
        <Space style={{ width: "100%", justifyContent: "space-between" }}>
          <Button
            type="text"
            loading={busyAction === "dismiss"}
            onClick={() => void handleDismissForever()}
          >
            Don&apos;t show again
          </Button>
          <Space>
            <Button
              icon={<ReloadOutlined />}
              loading={loading}
              onClick={() => void fetchStatus(false)}
            >
              Re-check
            </Button>
            <Button type="primary" onClick={handleDismissLater}>
              Done / Later
            </Button>
          </Space>
        </Space>
      }
    >
      <Steps
        size="small"
        current={currentStep}
        style={{ marginBottom: 16 }}
        items={[
          {
            title: "OS Permissions",
            status: report.permissions.computer_use_ready ? "finish" : "process",
          },
          {
            title: "Browser Extension / CDP",
            status: report.browser.connected ? "finish" : "process",
          },
          {
            title: "Ready",
            status:
              report.permissions.computer_use_ready && report.browser.connected
                ? "finish"
                : "wait",
          },
        ]}
      />

      {report.permissions.carrier.warning && (
        <Alert
          type="warning"
          showIcon
          style={{ marginBottom: 12 }}
          message={`Running via ${report.permissions.carrier.display_name}`}
          description={report.permissions.carrier.warning}
        />
      )}

      <div
        style={{
          padding: 12,
          borderRadius: token.borderRadiusLG,
          border: `1px solid ${token.colorBorderSecondary}`,
          background: token.colorBgElevated,
          marginBottom: 12,
        }}
      >
        <Space style={{ marginBottom: 8 }}>
          <DesktopOutlined />
          <Text strong>Step 1 · Computer Use System Permissions</Text>
          {report.permissions.computer_use_ready ? (
            <Tag color="success">Ready</Tag>
          ) : (
            <Tag color="warning">Action Needed</Tag>
          )}
        </Space>
        <List
          size="small"
          dataSource={report.permissions.items}
          renderItem={(item) => (
            <List.Item
              data-testid={`onboarding-permission-item-${item.id}`}
              actions={
                item.settings_url
                  ? [
                      <Button
                        key="open"
                        size="small"
                        data-testid={`onboarding-authorize-${item.id}`}
                        icon={<SettingOutlined />}
                        loading={busyAction === `perm:${item.id}`}
                        onClick={() => void handleOpenPermission(item.id, "local")}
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
                    {permissionTag(item.state)}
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
          <div
            data-testid="onboarding-cua-helper-card"
            style={{
              marginTop: 10,
              padding: 10,
              borderRadius: token.borderRadius,
              border: `1px solid ${token.colorBorderSecondary}`,
              background: token.colorBgContainer,
            }}
          >
            <Space
              style={{
                width: "100%",
                justifyContent: "space-between",
                marginBottom: 4,
              }}
              wrap
            >
              <Space size={6} wrap>
                <Text strong style={{ fontSize: 13 }}>
                  Bifrost Computer Use.app Helper (TCC + Overlay)
                </Text>
                {helperStatus?.installed ? (
                  <Tag color="success">Installed</Tag>
                ) : (
                  <Tag>Not Installed</Tag>
                )}
                {helperStatus?.running ? (
                  <Tag color="processing">Running</Tag>
                ) : (
                  <Tag>Stopped</Tag>
                )}
                {helperStatus?.accessibility_trusted &&
                helperStatus?.screen_recording_granted ? (
                  <Tag color="success" icon={<CheckCircleOutlined />}>
                    TCC Ready
                  </Tag>
                ) : (
                  <Tag color="warning">TCC Needed</Tag>
                )}
              </Space>
              <Button
                size="small"
                type="primary"
                ghost
                icon={<ThunderboltOutlined />}
                loading={busyAction === "install-helper"}
                onClick={() =>
                  void runAction("install-helper", async () => {
                    await installCuaHelperApp();
                    await launchCuaHelperApp();
                    message.success(
                      "Installed and launched Bifrost Computer Use.app helper.",
                    );
                  })
                }
              >
                Install &amp; Launch Helper App
              </Button>
            </Space>
            <Text type="secondary" style={{ fontSize: 12, display: "block" }}>
              Installing <Text code>Bifrost Computer Use.app</Text> provides a
              stable signed macOS TCC identity independent of Terminal and
              enables the full-screen glowing takeover border + virtual cursor.
            </Text>
            <div
              data-testid="onboarding-helper-tcc-list"
              style={{
                display: "flex",
                flexDirection: "column",
                gap: 6,
                marginTop: 8,
              }}
            >
              {getHelperPermissionItems(helperStatus).map((entry) => (
                <div
                  key={`onboarding-helper-tcc-${entry.id}`}
                  data-testid={`onboarding-helper-tcc-${entry.id}`}
                  style={{
                    display: "flex",
                    alignItems: "center",
                    justifyContent: "space-between",
                    flexWrap: "wrap",
                    gap: 8,
                    padding: "4px 8px",
                    borderRadius: token.borderRadiusSM,
                    background: token.colorBgElevated,
                    border: `1px solid ${token.colorBorderSecondary}`,
                  }}
                >
                  <Space size={6}>
                    <Text style={{ fontSize: 12 }}>{entry.label}</Text>
                    {permissionTag(entry.state)}
                  </Space>
                  {helperStatus?.running && (
                    <Button
                      size="small"
                      data-testid={`onboarding-helper-authorize-${entry.id}`}
                      icon={<SettingOutlined />}
                      loading={busyAction === `helper-perm:${entry.id}`}
                      onClick={() => void handleOpenPermission(entry.id, "helper")}
                    >
                      Authorize
                    </Button>
                  )}
                </div>
              ))}
            </div>
          </div>
        )}
      </div>

      <Divider style={{ margin: "12px 0" }} />

      <div
        style={{
          padding: 12,
          borderRadius: token.borderRadiusLG,
          border: `1px solid ${token.colorBorderSecondary}`,
          background: token.colorBgElevated,
        }}
      >
        <Space
          style={{
            width: "100%",
            justifyContent: "space-between",
            marginBottom: 8,
          }}
        >
          <Space>
            <GlobalOutlined />
            <Text strong>Step 2 · Browser Use (Extension Bridge / CDP)</Text>
            {report.browser.connected ? (
              <Tag color="success">
                Connected ({report.browser.connection_mode} · {report.browser.open_tabs} tabs)
              </Tag>
            ) : (
              <Tag color="warning">Not Connected</Tag>
            )}
          </Space>
          <Button
            size="small"
            loading={busyAction === "launch"}
            onClick={() =>
              void runAction("launch", async () => {
                await runLocalBrowserCommand("launch", {});
                message.success("Managed browser CDP endpoint is ready.");
              })
            }
          >
            Launch Managed Browser
          </Button>
        </Space>

        {ext?.codex_extension_installed && !report.browser.connected && (
          <Alert
            type="success"
            showIcon
            style={{ marginBottom: 10 }}
            message="Codex Chrome/Edge Extension Detected (Recommended)"
            description={
              <Space direction="vertical" size={6} style={{ width: "100%" }}>
                <Text style={{ fontSize: 12 }}>
                  Reuse your existing Codex browser extension with zero new plugins. Bifrost
                  transparently multiplexes Native Messaging so Codex continues to work.
                </Text>
                <Space wrap>
                  <Button
                    size="small"
                    type="primary"
                    icon={<ThunderboltOutlined />}
                    loading={busyAction === "codex-on"}
                    onClick={() =>
                      void runAction("codex-on", async () => {
                        await setCodexCompatBridge(true);
                        message.success(
                          "Codex extension bridge enabled. Reload the extension or open a browser window, then click Re-check.",
                        );
                      })
                    }
                  >
                    Enable Codex Extension Bridge
                  </Button>
                  {ext.codex_compat_enabled && (
                    <Button
                      size="small"
                      loading={busyAction === "codex-off"}
                      onClick={() =>
                        void runAction("codex-off", async () => {
                          await setCodexCompatBridge(false);
                          message.info("Restored original Codex Native Messaging manifest.");
                        })
                      }
                    >
                      Restore Codex Default
                    </Button>
                  )}
                </Space>
              </Space>
            }
          />
        )}

        {!report.browser.connected && ext && (
          <div
            style={{
              padding: 10,
              borderRadius: token.borderRadius,
              border: `1px solid ${token.colorBorderSecondary}`,
              background: token.colorBgContainer,
              marginBottom: 8,
            }}
          >
            <Space
              style={{
                width: "100%",
                justifyContent: "space-between",
                marginBottom: 6,
              }}
              wrap
            >
              <Text strong style={{ fontSize: 13 }}>
                Bifrost Built-in Local Extension (No Store Required)
              </Text>
              <Space size={6} wrap>
                <Button
                  size="small"
                  type={!ext.codex_extension_installed ? "primary" : "default"}
                  loading={busyAction === "install-ext"}
                  onClick={() =>
                    void runAction("install-ext", async () => {
                      await installLocalBrowserExtension();
                      message.success("Extracted extension & registered Native Messaging Host.");
                    })
                  }
                >
                  {ext.bifrost_extension_extracted
                    ? "Re-extract & Register"
                    : "Extract & Register"}
                </Button>
                <Button
                  size="small"
                  icon={<FolderOpenOutlined />}
                  loading={busyAction === "open-ext"}
                  onClick={() =>
                    void runAction("open-ext", async () => {
                      await openBrowserExtensionDir();
                    })
                  }
                >
                  Open Folder
                </Button>
                <Button
                  size="small"
                  icon={<CopyOutlined />}
                  onClick={() => {
                    void copyToClipboard(ext.bifrost_extension_dir);
                    message.success("Extension path copied.");
                  }}
                >
                  Copy Path
                </Button>
              </Space>
            </Space>
            <Paragraph type="secondary" style={{ fontSize: 12, marginBottom: 4 }}>
              1. Open <Text code>chrome://extensions</Text> (or{" "}
              <Text code>edge://extensions</Text>) and turn ON{" "}
              <Text strong>Developer mode</Text>.
              <br />
              2. Click <Text strong>Load unpacked</Text> and select:{" "}
              <Text code>{ext.bifrost_extension_dir}</Text>
              <br />
              3. Return here and click <Text strong>Re-check</Text>.
            </Paragraph>
            {!ext.codex_extension_installed && (
              <Text type="secondary" style={{ fontSize: 11 }}>
                Or install the published Codex extension from{" "}
                <a href={ext.chrome_store_codex_url} target="_blank" rel="noreferrer">
                  Chrome Web Store
                </a>{" "}
                /{" "}
                <a href={ext.edge_addons_codex_url} target="_blank" rel="noreferrer">
                  Edge Add-ons
                </a>
                , or toggle <Text code>chrome://inspect/#remote-debugging</Text>.
              </Text>
            )}
          </div>
        )}

        <Text type="secondary" style={{ fontSize: 11, display: "block" }}>
          Endpoint: {report.browser.endpoint} · Profile:{" "}
          {report.browser.managed_profile_dir}
        </Text>
      </div>

      <Divider style={{ margin: "12px 0" }} />

      <LocalAgentsMcpSection
        compact
        agents={report.local_agents ?? []}
        onRefresh={() => fetchStatus(false)}
      />
    </Modal>
  );
}
