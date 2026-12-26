import React, { useCallback, useEffect, useState } from "react";
import {
  Button,
  Empty,
  Popconfirm,
  Space,
  Table,
  Tag,
  Typography,
  message,
  theme,
} from "antd";
import type { ColumnsType } from "antd/es/table";
import { DeleteOutlined, ReloadOutlined, SafetyCertificateOutlined } from "@ant-design/icons";
import * as imGatewayApi from "../../../../api/imGateway";
import type { ImOwnerGrant, OwnerGrantRiskTier } from "../../../../api/imGateway";
import { useI18n } from "../../../../i18n";

const { Text } = Typography;

interface OwnerGrantsSectionProps {
  providerId: string;
}

function formatCreatedAt(timestampMs: number): string {
  if (!timestampMs) return "-";
  try {
    return new Date(timestampMs).toLocaleString();
  } catch {
    return String(timestampMs);
  }
}

export const OwnerGrantsSection: React.FC<OwnerGrantsSectionProps> = ({
  providerId,
}) => {
  const { token } = theme.useToken();
  const { t } = useI18n();
  const [grants, setGrants] = useState<ImOwnerGrant[]>([]);
  const [loading, setLoading] = useState(false);

  const loadGrants = useCallback(async () => {
    setLoading(true);
    try {
      const list = await imGatewayApi.listOwnerGrants(providerId);
      setGrants(Array.isArray(list) ? list : []);
    } catch (err) {
      message.error(
        err instanceof Error ? err.message : t("imGateway.ownerGrants.loadFailed"),
      );
    } finally {
      setLoading(false);
    }
  }, [providerId, t]);

  useEffect(() => {
    void loadGrants();
  }, [loadGrants]);

  const handleRevoke = async (grantId: string) => {
    try {
      await imGatewayApi.revokeOwnerGrant(providerId, grantId);
      message.success(t("imGateway.ownerGrants.revoked"));
      await loadGrants();
    } catch (err) {
      message.error(
        err instanceof Error ? err.message : t("imGateway.ownerGrants.revokeFailed"),
      );
    }
  };

  const handleClearAll = async () => {
    try {
      const result = await imGatewayApi.clearOwnerGrants(providerId);
      message.success(
        t("imGateway.ownerGrants.cleared", { count: result?.removed ?? grants.length }),
      );
      await loadGrants();
    } catch (err) {
      message.error(
        err instanceof Error ? err.message : t("imGateway.ownerGrants.clearFailed"),
      );
    }
  };

  const renderRiskTag = (tier: OwnerGrantRiskTier) => {
    switch (tier) {
      case "write":
        return <Tag color="orange">{t("imGateway.ownerGrants.riskWrite")}</Tag>;
      case "sensitive_read":
        return <Tag color="gold">{t("imGateway.ownerGrants.riskSensitiveRead")}</Tag>;
      case "critical_sensitive":
        return <Tag color="red">{t("imGateway.ownerGrants.riskCritical")}</Tag>;
      default:
        return <Tag>{t("imGateway.ownerGrants.riskPublicRead")}</Tag>;
    }
  };

  const renderScopeTag = (record: ImOwnerGrant) => {
    switch (record.scope) {
      case "multi_use":
        return (
          <Tag color="purple">
            {t("imGateway.ownerGrants.scopeMultiUse", {
              used: record.use_count ?? 0,
              max: record.max_uses ?? 0,
            })}
          </Tag>
        );
      case "session_always":
        return (
          <Tag color="cyan">{t("imGateway.ownerGrants.scopeSessionAlways")}</Tag>
        );
      case "always":
        return <Tag color="blue">{t("imGateway.ownerGrants.scopeAlways")}</Tag>;
      default:
        return <Tag color="cyan">{t("imGateway.ownerGrants.scopeThread")}</Tag>;
    }
  };

  const columns: ColumnsType<ImOwnerGrant> = [
    {
      title: t("imGateway.ownerGrants.colChat"),
      dataIndex: "chat_id",
      key: "chat_id",
      render: (value?: string) =>
        value ? (
          <Text code ellipsis={{ tooltip: value }} style={{ maxWidth: 160 }}>
            {value}
          </Text>
        ) : (
          <Text type="secondary">-</Text>
        ),
    },
    {
      title: t("imGateway.ownerGrants.colRequester"),
      dataIndex: "requester_open_id",
      key: "requester_open_id",
      render: (value: string) => <Text code>{value}</Text>,
    },
    {
      title: t("imGateway.ownerGrants.colScope"),
      dataIndex: "scope",
      key: "scope",
      render: (_: ImOwnerGrant["scope"], record: ImOwnerGrant) =>
        renderScopeTag(record),
    },
    {
      title: t("imGateway.ownerGrants.colRisk"),
      dataIndex: "risk_tier",
      key: "risk_tier",
      render: (tier: OwnerGrantRiskTier) => renderRiskTag(tier),
    },
    {
      title: t("imGateway.ownerGrants.colPattern"),
      dataIndex: "action_pattern",
      key: "action_pattern",
      render: (pattern: string) => (
        <Text code ellipsis={{ tooltip: pattern }} style={{ maxWidth: 220 }}>
          {pattern}
        </Text>
      ),
    },
    {
      title: t("imGateway.ownerGrants.colCreatedAt"),
      dataIndex: "created_at",
      key: "created_at",
      render: (ts: number) => (
        <Text type="secondary" style={{ fontSize: 12 }}>
          {formatCreatedAt(ts)}
        </Text>
      ),
    },
    {
      title: t("imGateway.ownerGrants.colActions"),
      key: "actions",
      width: 96,
      render: (_: unknown, record: ImOwnerGrant) => (
        <Popconfirm
          title={t("imGateway.ownerGrants.revokeConfirm")}
          onConfirm={() => void handleRevoke(record.grant_id)}
        >
          <Button
            size="small"
            danger
            type="link"
            icon={<DeleteOutlined />}
            data-testid={`owner-grant-revoke-${record.grant_id}`}
          >
            {t("imGateway.ownerGrants.revoke")}
          </Button>
        </Popconfirm>
      ),
    },
  ];

  return (
    <div
      data-testid={`owner-grants-section-${providerId}`}
      style={{
        marginTop: 12,
        paddingTop: 10,
        borderTop: `1px solid ${token.colorBorderSecondary}`,
      }}
    >
      <div
        style={{
          display: "flex",
          justifyContent: "space-between",
          alignItems: "center",
          marginBottom: 8,
          gap: 8,
          flexWrap: "wrap",
        }}
      >
        <Space size={6}>
          <SafetyCertificateOutlined style={{ color: token.colorPrimary }} />
          <Text strong style={{ fontSize: 13 }}>
            {t("imGateway.ownerGrants.title")}
          </Text>
          <Tag>{grants.length}</Tag>
        </Space>
        <Space size={6}>
          <Button
            size="small"
            icon={<ReloadOutlined />}
            loading={loading}
            onClick={() => void loadGrants()}
            data-testid={`owner-grants-refresh-${providerId}`}
          >
            {t("imGateway.ownerGrants.refresh")}
          </Button>
          <Popconfirm
            title={t("imGateway.ownerGrants.clearAllConfirm")}
            onConfirm={() => void handleClearAll()}
            disabled={grants.length === 0}
          >
            <Button
              size="small"
              danger
              disabled={grants.length === 0}
              data-testid={`owner-grants-clear-all-${providerId}`}
            >
              {t("imGateway.ownerGrants.clearAll")}
            </Button>
          </Popconfirm>
        </Space>
      </div>
      {grants.length === 0 ? (
        <Empty
          image={Empty.PRESENTED_IMAGE_SIMPLE}
          description={t("imGateway.ownerGrants.empty")}
          style={{ margin: "8px 0" }}
        />
      ) : (
        <Table<ImOwnerGrant>
          rowKey="grant_id"
          size="small"
          pagination={false}
          loading={loading}
          columns={columns}
          dataSource={grants}
          scroll={{ x: "max-content" }}
        />
      )}
    </div>
  );
};
