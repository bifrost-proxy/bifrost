import { useState } from "react";
import { Button, Card, Space, Tag, Typography, message, theme } from "antd";
import {
  CopyOutlined,
  ExportOutlined,
  FolderOpenOutlined,
  ThunderboltOutlined,
} from "@ant-design/icons";
import {
  installLocalBrowserExtension,
  openBrowserExtensionDir,
  setCodexCompatBridge,
  type BrowserStatusReport,
} from "../api/remoteInvoke";
import { copyToClipboard } from "../utils/clipboard";

const { Text, Paragraph } = Typography;

export const DEFAULT_CHATGPT_CHROME_STORE_URL =
  "https://chromewebstore.google.com/detail/chatgpt/hehggadaopoacecdllhhajmbjkdcmajg";
export const DEFAULT_CHATGPT_EDGE_ADDONS_URL =
  "https://microsoftedge.microsoft.com/addons/detail/odlomjlbamekndcpllcnffbgeohgkmjh";

interface BrowserExtensionSectionProps {
  prefix: "automation" | "onboarding";
  browser: BrowserStatusReport;
  onRefresh: () => Promise<unknown>;
  compact?: boolean;
}

export default function BrowserExtensionSection({
  prefix,
  browser,
  onRefresh,
  compact = false,
}: BrowserExtensionSectionProps) {
  const { token } = theme.useToken();
  const [busyAction, setBusyAction] = useState<string | null>(null);

  const ext = browser.extension;
  const chromeStoreUrl =
    ext?.chrome_store_codex_url || DEFAULT_CHATGPT_CHROME_STORE_URL;
  const edgeAddonsUrl =
    ext?.edge_addons_codex_url || DEFAULT_CHATGPT_EDGE_ADDONS_URL;
  const chatgptConnected =
    Boolean(ext?.bridge_connected) && ext?.bridge_mode === "codex_compat";
  const bifrostConnected =
    Boolean(ext?.bridge_connected) && ext?.bridge_mode === "bifrost";
  const chatgptInstalled = Boolean(
    ext?.codex_extension_installed || browser.codex_extension_detected,
  );
  const chatgptCompatEnabled = Boolean(ext?.codex_compat_enabled);
  const bifrostExtracted = Boolean(ext?.bifrost_extension_extracted);
  const bifrostHostRegistered = Boolean(ext?.bifrost_native_host_registered);

  const runAction = async (key: string, fn: () => Promise<void>) => {
    setBusyAction(key);
    try {
      await fn();
      await onRefresh();
    } catch (err) {
      message.error(err instanceof Error ? err.message : "Operation failed");
    } finally {
      setBusyAction(null);
    }
  };

  return (
    <Card
      size="small"
      data-testid={`${prefix}-browser-extensions`}
      title={
        <Text strong style={{ fontSize: 12 }}>
          Browser Extensions (Recommended)
        </Text>
      }
      style={{
        marginTop: compact ? 0 : 4,
        marginBottom: compact ? 8 : 0,
        background: token.colorFillAlter,
        borderColor: token.colorBorderSecondary,
      }}
      styles={{ body: { padding: 10 } }}
    >
      <Space direction="vertical" size={10} style={{ width: "100%" }}>
        <div
          data-testid={`${prefix}-chatgpt-extension-card`}
          style={{
            padding: 10,
            borderRadius: token.borderRadiusSM,
            border: `1px solid ${token.colorBorderSecondary}`,
            background: token.colorBgContainer,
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
            <Space size={6} wrap>
              <Text strong style={{ fontSize: 12 }}>
                ChatGPT Browser Extension
              </Text>
              {chatgptConnected ? (
                <Tag color="success" style={{ marginInlineEnd: 0 }}>
                  Bridge Connected
                </Tag>
              ) : chatgptCompatEnabled ? (
                <Tag color="processing" style={{ marginInlineEnd: 0 }}>
                  Bridge Enabled
                </Tag>
              ) : chatgptInstalled ? (
                <Tag color="success" style={{ marginInlineEnd: 0 }}>
                  Detected
                </Tag>
              ) : (
                <Tag color="blue" style={{ marginInlineEnd: 0 }}>
                  Recommended
                </Tag>
              )}
            </Space>
            <Space size={6} wrap>
              <Button
                size="small"
                type={!chatgptInstalled ? "primary" : "default"}
                icon={<ExportOutlined />}
                href={chromeStoreUrl}
                target="_blank"
                rel="noreferrer"
                data-testid={`${prefix}-chatgpt-chrome-store-link`}
              >
                Chrome Web Store
              </Button>
              <Button
                size="small"
                icon={<ExportOutlined />}
                href={edgeAddonsUrl}
                target="_blank"
                rel="noreferrer"
                data-testid={`${prefix}-chatgpt-edge-addons-link`}
              >
                Edge Add-ons
              </Button>
            </Space>
          </Space>

          <Paragraph
            type="secondary"
            style={{ fontSize: 12, marginBottom: 8 }}
          >
            {chatgptInstalled
              ? "ChatGPT Chrome/Edge extension detected. Enable the bridge to let Bifrost control your active browser tabs while coexisting with ChatGPT and Codex."
              : "Install the official ChatGPT browser extension from Chrome Web Store or Edge Add-ons, then enable the bridge so Bifrost can control your active browser tabs."}
          </Paragraph>

          <Space wrap size={6}>
            {!chatgptCompatEnabled && (
              <Button
                size="small"
                type={chatgptInstalled ? "primary" : "default"}
                icon={<ThunderboltOutlined />}
                loading={busyAction === "codex-on"}
                data-testid={`${prefix}-enable-chatgpt-bridge-btn`}
                onClick={() =>
                  void runAction("codex-on", async () => {
                    await setCodexCompatBridge(true);
                    message.success(
                      "ChatGPT extension bridge enabled. Reload the extension or open a browser window, then refresh.",
                    );
                  })
                }
              >
                Enable ChatGPT Extension Bridge
              </Button>
            )}
            {chatgptCompatEnabled && (
              <Button
                size="small"
                loading={busyAction === "codex-off"}
                data-testid={`${prefix}-restore-chatgpt-bridge-btn`}
                onClick={() =>
                  void runAction("codex-off", async () => {
                    await setCodexCompatBridge(false);
                    message.info(
                      "Restored original ChatGPT/Codex Native Messaging manifest.",
                    );
                  })
                }
              >
                Restore Default
              </Button>
            )}
          </Space>
        </div>

        <div
          data-testid={`${prefix}-bifrost-extension-card`}
          style={{
            padding: 10,
            borderRadius: token.borderRadiusSM,
            border: `1px solid ${token.colorBorderSecondary}`,
            background: token.colorBgContainer,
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
            <Space size={6} wrap>
              <Text strong style={{ fontSize: 12 }}>
                Bifrost Browser Extension
              </Text>
              {bifrostConnected ? (
                <Tag color="success" style={{ marginInlineEnd: 0 }}>
                  Bridge Connected
                </Tag>
              ) : bifrostExtracted && bifrostHostRegistered ? (
                <Tag color="processing" style={{ marginInlineEnd: 0 }}>
                  Ready to Load
                </Tag>
              ) : (
                <Tag style={{ marginInlineEnd: 0 }}>Built-in Local</Tag>
              )}
            </Space>
            <Space size={6} wrap>
              <Button
                size="small"
                loading={busyAction === "install-ext"}
                data-testid={`${prefix}-install-bifrost-extension-btn`}
                onClick={() =>
                  void runAction("install-ext", async () => {
                    await installLocalBrowserExtension();
                    message.success(
                      "Extracted Bifrost extension and registered Native Messaging Host.",
                    );
                  })
                }
              >
                {bifrostExtracted ? "Re-extract & Register" : "Extract & Register"}
              </Button>
              {ext && (
                <Button
                  size="small"
                  icon={<FolderOpenOutlined />}
                  loading={busyAction === "open-ext"}
                  data-testid={`${prefix}-open-bifrost-extension-dir-btn`}
                  onClick={() =>
                    void runAction("open-ext", async () => {
                      await openBrowserExtensionDir();
                    })
                  }
                >
                  Open Folder
                </Button>
              )}
              {ext?.bifrost_extension_dir && (
                <Button
                  size="small"
                  icon={<CopyOutlined />}
                  data-testid={`${prefix}-copy-bifrost-extension-dir-btn`}
                  onClick={() => {
                    void copyToClipboard(ext.bifrost_extension_dir);
                    message.success("Extension path copied.");
                  }}
                >
                  Copy Path
                </Button>
              )}
            </Space>
          </Space>

          <Paragraph type="secondary" style={{ fontSize: 12, marginBottom: 0 }}>
            You can also install the built-in Bifrost extension locally without
            any extension store. Open <Text code>chrome://extensions</Text> or{" "}
            <Text code>edge://extensions</Text>, enable{" "}
            <Text strong>Developer mode</Text>, and click{" "}
            <Text strong>Load unpacked</Text>
            {ext?.bifrost_extension_dir ? (
              <>
                {" "}
                with <Text code>{ext.bifrost_extension_dir}</Text>.
              </>
            ) : (
              " after extracting above."
            )}
          </Paragraph>
        </div>
      </Space>
    </Card>
  );
}
