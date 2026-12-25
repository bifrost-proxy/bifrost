import { useState } from "react";
import {
  Alert,
  Button,
  Card,
  Space,
  Tag,
  Tooltip,
  Typography,
  message,
  theme,
} from "antd";
import {
  ApiOutlined,
  CheckCircleOutlined,
  DeleteOutlined,
  ThunderboltOutlined,
  WarningOutlined,
} from "@ant-design/icons";
import {
  registerAutomationAgents,
  uninstallAutomationAgents,
  type AgentMcpStatus,
} from "../api/remoteInvoke";

const { Text } = Typography;

export interface LocalAgentsMcpSectionProps {
  agents: AgentMcpStatus[];
  onRefresh: () => Promise<void>;
  compact?: boolean;
}

export default function LocalAgentsMcpSection({
  agents,
  onRefresh,
  compact = false,
}: LocalAgentsMcpSectionProps) {
  const { token } = theme.useToken();
  const [busyKey, setBusyKey] = useState<string | null>(null);

  const detectedAgents = agents.filter((agent) => agent.detected);
  const registeredCount = detectedAgents.filter((agent) => agent.registered).length;
  const unregisteredCount = detectedAgents.length - registeredCount;

  const handleRegisterAll = async () => {
    setBusyKey("all");
    try {
      const res = await registerAutomationAgents({ mode: "repl" });
      const results = res.data?.results ?? [];
      const errors = results.filter((item) => item.error);
      if (errors.length > 0) {
        message.warning(
          `Registered with ${errors.length} error(s): ${errors[0].name} (${errors[0].error})`,
        );
      } else if (results.length === 0) {
        message.info(
          "No local coding agents detected. Run `bifrost install-mcp --agent <name>` to pre-configure.",
        );
      } else {
        const changed = results.filter((item) => item.changed).length;
        message.success(
          changed > 0
            ? `Registered Bifrost MCP in ${changed} local agent(s).`
            : "All detected local agents already have Bifrost MCP registered.",
        );
      }
      await onRefresh();
    } catch (err) {
      message.error(
        err instanceof Error
          ? err.message
          : "Failed to register Bifrost MCP in local agents",
      );
    } finally {
      setBusyKey(null);
    }
  };

  const handleToggleSingle = async (agent: AgentMcpStatus) => {
    const key = `${agent.registered ? "remove" : "add"}:${agent.id}`;
    setBusyKey(key);
    try {
      if (agent.registered) {
        await uninstallAutomationAgents({ agents: [agent.id] });
        message.success(`Removed Bifrost MCP from ${agent.name}.`);
      } else {
        const res = await registerAutomationAgents({
          agents: [agent.id],
          mode: "repl",
        });
        const firstErr = res.data?.results.find((r) => r.error)?.error;
        if (firstErr) {
          message.error(`${agent.name}: ${firstErr}`);
        } else {
          message.success(`Registered Bifrost MCP in ${agent.name}.`);
        }
      }
      await onRefresh();
    } catch (err) {
      message.error(
        err instanceof Error
          ? err.message
          : `Failed to update ${agent.name} MCP config`,
      );
    } finally {
      setBusyKey(null);
    }
  };

  const renderStatusTag = (agent: AgentMcpStatus) => {
    if (agent.error) {
      return (
        <Tooltip title={agent.error}>
          <Tag color="error" icon={<WarningOutlined />} style={{ marginInlineEnd: 0 }}>
            Config Error
          </Tag>
        </Tooltip>
      );
    }
    if (agent.registered) {
      return (
        <Tag
          color="success"
          icon={<CheckCircleOutlined />}
          style={{ marginInlineEnd: 0 }}
        >
          Registered ({agent.mode || "repl"})
        </Tag>
      );
    }
    return (
      <Tag color="warning" style={{ marginInlineEnd: 0 }}>
        Not Registered
      </Tag>
    );
  };

  return (
    <Card
      size="small"
      data-testid="automation-local-agents-mcp"
      title={
        <Space wrap size={6}>
          <ApiOutlined />
          <Text strong style={{ fontSize: compact ? 13 : 14 }}>
            Local Coding Agents (MCP)
          </Text>
          {detectedAgents.length > 0 ? (
            <Tag
              color={unregisteredCount === 0 ? "success" : "processing"}
              style={{ marginInlineEnd: 0 }}
            >
              {registeredCount}/{detectedAgents.length} Registered
            </Tag>
          ) : (
            <Tag style={{ marginInlineEnd: 0 }}>None Detected</Tag>
          )}
        </Space>
      }
      extra={
        <Button
          size="small"
          type="primary"
          icon={<ThunderboltOutlined />}
          data-testid="register-local-agents-mcp-btn"
          loading={busyKey === "all"}
          disabled={detectedAgents.length === 0}
          onClick={() => void handleRegisterAll()}
        >
          Register to Local Agents
        </Button>
      }
      style={{
        marginTop: compact ? 0 : 12,
        background: compact ? token.colorBgElevated : token.colorFillAlter,
        borderColor: token.colorBorderSecondary,
      }}
      styles={{ body: { padding: compact ? 10 : 12 } }}
    >
      <Space orientation="vertical" size={8} style={{ width: "100%" }}>
        <Text type="secondary" style={{ fontSize: 12 }}>
          Register <Text code>bifrost mcp --mode repl</Text> directly into detected local
          agents (Codex, TraeX, TRAE IDE, Claude Code, Cursor, OpenCode) so they can
          discover local &amp; paired remote Browser Use and Computer Use with zero Relay
          setup.
        </Text>

        {detectedAgents.length === 0 ? (
          <Alert
            type="info"
            showIcon
            title="No supported local coding agents detected on this machine"
            description="Install Codex, TraeX, TRAE IDE, Claude Code, Cursor, or OpenCode, or run `bifrost install-mcp --agent <name>` from CLI."
          />
        ) : (
          <Space orientation="vertical" size={6} style={{ width: "100%" }}>
            {detectedAgents.map((agent) => (
              <div
                key={agent.id}
                data-testid={`local-agent-mcp-row-${agent.id}`}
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
                <Space orientation="vertical" size={2} style={{ minWidth: 0 }}>
                  <Space wrap size={6}>
                    <Text strong style={{ fontSize: 12 }}>
                      {agent.name}
                    </Text>
                    {renderStatusTag(agent)}
                  </Space>
                  <Text
                    type="secondary"
                    style={{
                      fontSize: 11,
                      wordBreak: "break-all",
                    }}
                  >
                    {agent.config_path}
                  </Text>
                </Space>

                {!compact && (
                  <Space size={6}>
                    {agent.registered ? (
                      <Button
                        size="small"
                        danger
                        ghost
                        icon={<DeleteOutlined />}
                        data-testid={`local-agent-mcp-remove-${agent.id}`}
                        loading={busyKey === `remove:${agent.id}`}
                        onClick={() => void handleToggleSingle(agent)}
                      >
                        Remove
                      </Button>
                    ) : (
                      <Button
                        size="small"
                        type="primary"
                        ghost
                        data-testid={`local-agent-mcp-register-${agent.id}`}
                        loading={busyKey === `add:${agent.id}`}
                        onClick={() => void handleToggleSingle(agent)}
                      >
                        Register
                      </Button>
                    )}
                  </Space>
                )}
              </div>
            ))}
          </Space>
        )}
      </Space>
    </Card>
  );
}
