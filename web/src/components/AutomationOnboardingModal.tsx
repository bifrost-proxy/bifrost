import { useCallback, useEffect, useState } from "react";
import { useLocation } from "react-router-dom";
import {
  Alert,
  Button,
  Divider,
  Modal,
  Space,
  Steps,
  Tag,
  Typography,
  message,
  theme,
} from "antd";
import {
  CopyOutlined,
  DesktopOutlined,
  FolderOpenOutlined,
  GlobalOutlined,
  ReloadOutlined,
  ThunderboltOutlined,
} from "@ant-design/icons";
import {
  installLocalBrowserExtension,
  openBrowserExtensionDir,
  runLocalBrowserCommand,
  setCodexCompatBridge,
  updateAutomationConfig,
} from "../api/remoteInvoke";
import { useAutomationPermissions } from "../hooks/useAutomationPermissions";
import ComputerUsePermissions from "./ComputerUsePermissions";
import { isCuaHelperUpgradeRequired } from "../utils/automationPermissions";
import { copyToClipboard } from "../utils/clipboard";
import LocalAgentsMcpSection from "./LocalAgentsMcpSection";

const { Text, Paragraph } = Typography;

const SESSION_SUPPRESS_KEY = "bifrost.automationOnboarding.sessionDismissed";

export default function AutomationOnboardingModal() {
  const location = useLocation();
  const { token } = theme.useToken();
  const [open, setOpen] = useState(false);
  const permissions = useAutomationPermissions(open);
  const { report, refreshStatusOnly } = permissions;
  const [loading, setLoading] = useState(false);
  const [busyAction, setBusyAction] = useState<string | null>(null);

  const isAuthPage =
    location.pathname.startsWith("/login") ||
    location.pathname.startsWith("/sync-login");

  const fetchStatus = useCallback(
    async (autoOpen: boolean) => {
      setLoading(true);
      try {
        const data = await refreshStatusOnly();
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
    [refreshStatusOnly],
  );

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
  const helperUpgradeRequired =
    report.permissions.platform === "macos" &&
    isCuaHelperUpgradeRequired(report.cua_helper);
  const computerUseReady =
    report.permissions.computer_use_ready && !helperUpgradeRequired;
  const currentStep = !computerUseReady
    ? 0
    : !report.browser.connected
      ? 1
      : 2;

  return (
    <Modal
      open={open}
      title="Computer Use & Browser Use Setup"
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
            status: computerUseReady ? "finish" : "process",
          },
          {
            title: "Browser Extension / CDP",
            status: report.browser.connected ? "finish" : "process",
          },
          {
            title: "Ready",
            status:
              computerUseReady && report.browser.connected ? "finish" : "wait",
          },
        ]}
      />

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
          {helperUpgradeRequired ? (
            <Tag color="warning">Update Required</Tag>
          ) : report.permissions.computer_use_ready ? (
            <Tag color="success">Ready</Tag>
          ) : (
            <Tag color="warning">Action Needed</Tag>
          )}
        </Space>
        <ComputerUsePermissions prefix="onboarding" controller={permissions} />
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
                Connected ({report.browser.connection_mode} ·{" "}
                {report.browser.open_tabs} tabs)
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
                  Reuse your existing Codex browser extension with zero new
                  plugins. Bifrost transparently multiplexes Native Messaging so
                  Codex continues to work.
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
                          message.info(
                            "Restored original Codex Native Messaging manifest.",
                          );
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
                      message.success(
                        "Extracted extension & registered Native Messaging Host.",
                      );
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
            <Paragraph
              type="secondary"
              style={{ fontSize: 12, marginBottom: 4 }}
            >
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
                <a
                  href={ext.chrome_store_codex_url}
                  target="_blank"
                  rel="noreferrer"
                >
                  Chrome Web Store
                </a>{" "}
                /{" "}
                <a
                  href={ext.edge_addons_codex_url}
                  target="_blank"
                  rel="noreferrer"
                >
                  Edge Add-ons
                </a>
                , or toggle <Text code>chrome://inspect/#remote-debugging</Text>
                .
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
