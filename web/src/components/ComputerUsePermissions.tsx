import { useState } from "react";
import { Alert, Button, List, Space, Tag, Typography, message } from "antd";
import { SettingOutlined, ThunderboltOutlined } from "@ant-design/icons";
import { installCuaHelperApp, launchCuaHelperApp } from "../api/remoteInvoke";
import type { useAutomationPermissions } from "../hooks/useAutomationPermissions";
import { getHelperPermissionItems } from "../utils/automationPermissions";

type Props = {
  prefix: "automation" | "onboarding";
  controller: ReturnType<typeof useAutomationPermissions>;
};

export default function ComputerUsePermissions({ prefix, controller }: Props) {
  const [starting, setStarting] = useState(false);
  const {
    report,
    helperStatus,
    refreshStatusOnly,
    authorize,
    isOpening,
    busy,
    hint,
    waitingFor,
  } = controller;
  if (!report) return null;
  if (report.permissions.platform !== "macos") {
    return (
      <Typography.Text type="secondary">
        {report.permissions.items[0]?.guidance}
      </Typography.Text>
    );
  }

  const start = async () => {
    setStarting(true);
    try {
      if (!helperStatus?.installed) await installCuaHelperApp();
      await launchCuaHelperApp();
      const fresh = await refreshStatusOnly();
      if (!fresh.cua_helper?.running)
        message.warning("Helper has not started. Refresh to check again.");
    } catch (err) {
      message.error(
        err instanceof Error
          ? err.message
          : "Failed to start Bifrost Computer Use.app",
      );
    } finally {
      setStarting(false);
    }
  };

  if (!helperStatus?.running) {
    return (
      <Space direction="vertical" data-testid={`${prefix}-cua-helper-card`}>
        <Typography.Text type="secondary">
          Start Bifrost Computer Use.app to check permissions.
        </Typography.Text>
        <Button
          type="primary"
          ghost
          size="small"
          icon={<ThunderboltOutlined />}
          loading={starting || busy}
          onClick={() => void start()}
        >
          {helperStatus?.installed
            ? "Launch Helper"
            : "Install & Launch Helper"}
        </Button>
      </Space>
    );
  }

  const items = getHelperPermissionItems(helperStatus);
  return (
    <div data-testid={`${prefix}-cua-helper-card`}>
      <Typography.Text type="secondary">
        <Typography.Text strong>Bifrost Computer Use.app</Typography.Text>
        {items.some(({ state }) => state !== "granted") &&
          " · Authorize reinstalls the helper."}
      </Typography.Text>
      {hint && (
        <Alert
          type="warning"
          showIcon
          message={hint}
          description={
            helperStatus.app_path && (
              <details>
                <summary>Helper missing from the list?</summary>
                Click + and press ⇧⌘G to add{" "}
                <Typography.Text copyable>
                  {helperStatus.app_path}
                </Typography.Text>
                {waitingFor && (
                  <Button
                    size="small"
                    type="link"
                    disabled={busy}
                    onClick={() => void authorize(waitingFor)}
                  >
                    Retry authorization
                  </Button>
                )}
              </details>
            )
          }
        />
      )}
      <List
        size="small"
        dataSource={items}
        renderItem={({ id, label, state }) => (
          <List.Item
            data-testid={`${prefix}-permission-item-${id}`}
            actions={[
              <Button
                key="open"
                size="small"
                data-testid={`${prefix}-authorize-${id}`}
                icon={<SettingOutlined />}
                title={
                  state === "granted" || waitingFor === id
                    ? `Open ${label} in System Settings`
                    : id === "automation"
                      ? "Request Automation access for the helper"
                      : `Clear the helper’s old ${label} entry and request access again`
                }
                loading={isOpening(id)}
                disabled={busy && !isOpening(id)}
                onClick={() =>
                  void authorize(id, waitingFor === id || state === "granted")
                }
              >
                {state === "granted" || waitingFor === id
                  ? "Open Settings"
                  : "Authorize"}
              </Button>,
            ]}
          >
            <Space size={6} wrap>
              <Typography.Text>
                {label} (
                {id === "accessibility"
                  ? "辅助功能"
                  : id === "screen_recording"
                    ? "屏幕录制"
                    : "自动化"}
                )
              </Typography.Text>
              {state === "granted" ? (
                <Tag color="success">Granted</Tag>
              ) : state === "denied" ? (
                <Tag color="error">Missing</Tag>
              ) : (
                <Tag color="warning">Check</Tag>
              )}
              {id === "automation" && (
                <Typography.Text type="secondary">Optional</Typography.Text>
              )}
            </Space>
          </List.Item>
        )}
      />
    </div>
  );
}
