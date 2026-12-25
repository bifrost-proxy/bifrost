import { useEffect, useMemo, useState } from "react";
import {
  Alert,
  Badge,
  Button,
  Segmented,
  Space,
  Table,
  Tabs,
  Tag,
  theme,
  Tooltip,
  Typography,
} from "antd";
import type { ColumnsType } from "antd/es/table";
import { ReloadOutlined, InfoCircleOutlined } from "@ant-design/icons";
import { Link, useSearchParams } from "react-router-dom";
import MetricsChart from "../../../components/MetricsChart";
import { useI18n } from "../../../i18n";
import { useNotificationStore } from "../../../stores/useNotificationStore";
import { usePerformanceModeStore } from "../../../stores/usePerformanceModeStore";
import { RunRecordsPanel } from "../../AI";
import Notifications from "../../Notifications";
import type {
  AppMetrics,
  HostMetrics,
  MetricsSnapshot,
  SystemOverview,
  MetricsAggregateSummary,
  TrafficTypeMetrics,
} from "../../../types";
import {
  chronological,
  protocolDisplayNames,
  protocols,
  viewKey,
  type ProtocolMetricKey,
} from "./metricsModel";
import UsageTable from "./UsageTable";
import styles from "./MetricsTab.module.css";

interface Props {
  active: boolean;
  overview: SystemOverview | null;
  history: MetricsSnapshot[];
  memoryPercent: number;
  appMetrics: AppMetrics[];
  appMetricsSummary: MetricsAggregateSummary;
  appMetricsLoading: boolean;
  hostMetrics: HostMetrics[];
  hostMetricsSummary: MetricsAggregateSummary;
  hostMetricsLoading: boolean;
  formatBytes: (n: number) => string;
  formatBytesRate: (n: number) => string;
  onRefreshAppMetrics: () => void;
  onRefreshHostMetrics: () => void;
  onHistory: (limit: number) => void;
  appError: boolean;
  hostError: boolean;
}

type Group = "protocol" | "apps" | "hosts";
type Item = TrafficTypeMetrics & {
  name: string;
  details?: AppMetrics | HostMetrics;
};
function Breakdown({ source: p }: { source: Props }) {
  const { t } = useI18n();
  const [group, setGroup] = useState<Group>("protocol");
  const apps = group === "apps";
  const split = group !== "protocol";
  const summary = apps ? p.appMetricsSummary : p.hostMetricsSummary;
  const loading = apps ? p.appMetricsLoading : p.hostMetricsLoading;
  const refresh = apps ? p.onRefreshAppMetrics : p.onRefreshHostMetrics;
  useEffect(() => {
    if (split) refresh();
  }, [split, refresh]);
  const caption = (key: ProtocolMetricKey) => {
    if (key === "tunnel") return t("settings.metrics.tunnel");
    if (key === "https_proxy") return t("settings.metrics.httpsProxy");
    return protocolDisplayNames[key] ?? key.toUpperCase();
  };
  const emptyMetrics: TrafficTypeMetrics = {
    requests: 0,
    bytes_sent: 0,
    bytes_received: 0,
    active_connections: 0,
  };
  const items: Item[] = split
    ? (apps ? p.appMetrics : p.hostMetrics).map((item) => ({
        ...item,
        details: item,
        name: "app_name" in item ? item.app_name : item.host,
      }))
    : p.overview?.metrics
      ? protocols.map((key) => ({
          ...(p.overview?.metrics[key] ?? emptyMetrics),
          name: caption(key),
        }))
      : [];
  const labels = {
    protocol: t("settings.observe.protocol"),
    apps: t("settings.metrics.applications"),
    hosts: t("settings.observe.proxyHosts"),
  };
  const number = (
    name: keyof TrafficTypeMetrics,
    title: string,
    bytes = false,
  ) => ({
    title,
    dataIndex: name,
    width: 126,
    align: "right" as const,
    sorter: (a: Item, b: Item) => a[name] - b[name],
    render: (n: number) => (bytes ? p.formatBytes(n) : n.toLocaleString()),
  });
  const columns: ColumnsType<Item> = [
    {
      title: labels[group],
      dataIndex: "name",
      fixed: "left",
      width: 190,
      ellipsis: true,
      sorter: (a, b) => a.name.localeCompare(b.name),
    },
    number("requests", t("settings.metrics.requests")),
    number("active_connections", t("settings.metrics.active")),
    number("bytes_sent", t("settings.metrics.upload"), true),
    number("bytes_received", t("settings.metrics.download"), true),
  ];
  if (split)
    for (const key of protocols) {
      const field = `${key}_requests` as const;
      columns.push({
        title: caption(key),
        width: 108,
        align: "right",
        render: (_, item) => item.details?.[field]?.toLocaleString() ?? "—",
      });
    }
  return (
    <div data-testid="metrics-breakdown">
      <div className={styles.bar}>
        <Segmented<Group>
          value={group}
          onChange={setGroup}
          options={(Object.keys(labels) as Group[]).map((value) => ({
            value,
            label: labels[value],
          }))}
        />
        {split && (
          <Space wrap>
            <Typography.Text type="secondary">
              {t(
                apps
                  ? "settings.metrics.totalApplicationsCount"
                  : "settings.metrics.totalHostsCount",
                { total: summary.total },
              )}{" "}
              · {t("settings.metrics.requests")}{" "}
              {summary.requests.toLocaleString()} ·{" "}
              {t("settings.metrics.totalTraffic")}{" "}
              {p.formatBytes(summary.total_traffic_bytes)}
            </Typography.Text>
            <Button
              size="small"
              loading={loading}
              icon={<ReloadOutlined />}
              onClick={refresh}
            >
              {t("common.refresh")}
            </Button>
          </Space>
        )}
      </div>
      <div className={styles.note}>
        <InfoCircleOutlined />{" "}
        {t(apps ? "settings.observe.diagnose" : "settings.observe.source")}
      </div>
      {split && (apps ? p.appError : p.hostError) && (
        <Alert
          type="warning"
          message={t("settings.observe.proxyFailure")}
          showIcon
        />
      )}
      <Table<Item>
        key={group}
        rowKey="name"
        size="small"
        loading={split && loading}
        columns={columns}
        dataSource={items}
        scroll={{ x: split ? 2100 : 694 }}
        pagination={
          split ? { defaultPageSize: 10, hideOnSinglePage: true } : false
        }
      />
    </div>
  );
}

function Health({ source: p }: { source: Props }) {
  const { t } = useI18n();
  const { onHistory, overview, history, formatBytes, formatBytesRate } = p;
  useEffect(() => {
    onHistory(3600);
  }, [onHistory]);
  const snapshots = useMemo(() => chronological(history), [history]);
  if (!overview)
    return (
      <Typography.Text type="secondary">
        {t("settings.observe.loading")}
      </Typography.Text>
    );
  const m = overview.metrics;
  const num = (n: number) => n?.toLocaleString() ?? "—";
  const metrics = [
    [t("settings.metrics.activeConnections"), num(m.active_connections)],
    [
      t("settings.metrics.currentQps") + " / " + t("settings.observe.peak"),
      num(m.qps) + " / " + num(m.max_qps),
    ],
    [t("settings.usage.requests"), num(m.total_requests)],
    [t("settings.usage.flows"), num(m.total_flows ?? 0)],
    [t("settings.observe.retained"), num(overview.traffic.recorded)],
    [
      t("settings.observe.rules"),
      num(overview.rules.enabled) + " / " + num(overview.rules.total),
    ],
  ];
  const transfer = [
    [t("settings.metrics.uploadRate"), formatBytesRate(m.bytes_sent_rate)],
    [
      t("settings.metrics.downloadRate"),
      formatBytesRate(m.bytes_received_rate),
    ],
    [t("settings.metrics.totalUpload"), formatBytes(m.bytes_sent)],
    [t("settings.metrics.totalDownload"), formatBytes(m.bytes_received)],
    [
      t("settings.metrics.uploadRate") + " · " + t("settings.observe.peak"),
      formatBytesRate(m.max_bytes_sent_rate),
    ],
    [
      t("settings.metrics.downloadRate") + " · " + t("settings.observe.peak"),
      formatBytesRate(m.max_bytes_received_rate),
    ],
  ];
  const stats = (rows: string[][]) => (
    <div className={styles.stats}>
      {rows.map(([label, value]) => (
        <div key={label}>
          <small>{label}</small>
          <strong>{value}</strong>
        </div>
      ))}
    </div>
  );
  return (
    <div data-testid="metrics-health">
      {stats(metrics)}
      <div className={styles.graphs}>
        {(["cpu", "memory"] as const).map((k) => (
          <div key={k}>
            <div className={styles.bar}>
              <b>
                {t(
                  k === "cpu"
                    ? "settings.metrics.cpuUsage"
                    : "settings.metrics.memoryUsage",
                )}
              </b>
              <span>
                {k === "cpu"
                  ? m.cpu_usage.toFixed(1) + "%"
                  : formatBytes(m.memory_used) +
                    " / " +
                    formatBytes(m.memory_total) +
                    " · " +
                    p.memoryPercent.toFixed(1) +
                    "%"}
              </span>
            </div>
            <small>{t("settings.metrics.lastHour")}</small>
            {snapshots.length > 0 ? (
              <MetricsChart data={snapshots} type={k} height={164} />
            ) : (
              <div className={styles.note}>{t("settings.observe.loading")}</div>
            )}
          </div>
        ))}
      </div>
      <h4>{t("settings.observe.summary")}</h4>
      {stats(transfer)}
      <div className={styles.note}>{t("settings.observe.source")}</div>
    </div>
  );
}

export default function MetricsTab(props: Props) {
  const { active, overview, formatBytes, formatBytesRate } = props;
  const { t } = useI18n();
  const { token } = theme.useToken();
  const [params, setParams] = useSearchParams();
  const view = viewKey(params.get("view"));
  const mode = usePerformanceModeStore((s) => s.superPerformanceMode);
  const fetchMode = usePerformanceModeStore((s) => s.fetchPerformanceMode);
  const unreadCount = useNotificationStore((s) => s.unreadCount);
  useEffect(() => {
    if (active) void fetchMode(true);
  }, [active, fetchMode]);
  if (!active) return null;
  const change = (key: string) =>
    setParams(
      (previous) => {
        const next = new URLSearchParams(previous);
        if (key === "usage") next.delete("view");
        else next.set("view", key);
        return next;
      },
      { replace: true },
    );
  return (
    <section
      className={styles.surface}
      data-testid="observability"
      style={
        {
          background: token.colorBgContainer,
          color: token.colorText,
          "--obs-line": token.colorBorderSecondary,
          "--obs-muted": token.colorTextSecondary,
          "--obs-fill": token.colorFillQuaternary,
          "--obs-up": token.colorSuccessText,
          "--obs-down": token.colorPrimaryText,
          "--obs-selected": token.colorPrimaryBg,
        } as React.CSSProperties
      }
    >
      <div className={styles.bar}>
        <Space wrap size={8}>
          <h2>{t("settings.tabMetrics")}</h2>
          <Tag>
            {t("settings.observe.unit")}
            {overview?.server?.port ? ` · :${overview.server.port}` : ""}
          </Tag>
          {mode !== null && (
            <Link
              to="/settings?tab=performance&highlight=super-performance-mode"
              title={t("settings.tabPerformance")}
              data-testid="observation-performance"
            >
              <Tag
                style={{ cursor: "pointer" }}
                color={mode ? "processing" : undefined}
              >
                {t(mode ? "settings.observe.mode" : "settings.observe.normal")}
              </Tag>
            </Link>
          )}
          <Tooltip title={t("settings.observe.about")}>
            <InfoCircleOutlined style={{ color: token.colorTextSecondary }} />
          </Tooltip>
        </Space>
      </div>
      <Tabs
        activeKey={view}
        onChange={change}
        destroyOnHidden
        items={[
          {
            key: "usage",
            label: t("settings.observe.analysis"),
            children: (
              <UsageTable
                active={view === "usage"}
                formatBytes={formatBytes}
                formatBytesRate={formatBytesRate}
              />
            ),
          },
          {
            key: "breakdown",
            label: t("settings.observe.breakdown"),
            children: <Breakdown source={props} />,
          },
          {
            key: "health",
            label: t("settings.observe.health"),
            children: <Health source={props} />,
          },
          {
            key: "runs",
            label: t("settings.observe.runs"),
            children: <RunRecordsPanel />,
          },
          {
            key: "notifications",
            label: (
              <Space size={6}>
                <span>{t("settings.observe.notifications")}</span>
                {unreadCount > 0 && <Badge count={unreadCount} size="small" />}
              </Space>
            ),
            children: <Notifications embedded />,
          },
        ]}
      />
    </section>
  );
}
