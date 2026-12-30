import {
  Alert,
  Badge,
  Button,
  Card,
  Col,
  Empty,
  Flex,
  Progress,
  Row,
  Space,
  Statistic,
  Table,
  Tabs,
  Tag,
  Typography,
  theme,
} from "antd";
import type { ColumnsType } from "antd/es/table";
import {
  DashboardOutlined,
  ThunderboltOutlined,
  WarningOutlined,
} from "@ant-design/icons";
import { useI18n } from "../../i18n";
import {
  formatBytes,
  formatPercent,
  formatRate,
  type BottleneckAlert,
  type LivePolicy,
  type MetricsSample,
  type Operation,
  type OutboundItem,
  type ProtocolStat,
  type RoutingDecision,
  type VpnDiagnostics,
} from "./model";

type Props = {
  diagnostics?: VpnDiagnostics;
  policy?: LivePolicy;
  busy: boolean;
  submit: (op: Operation) => void;
};

type SeriesSpec = {
  label: string;
  color: string;
  values: (number | null)[];
  format: (v: number) => string;
};

function TrendChart({
  title,
  series,
  emptyText,
}: {
  title: string;
  series: SeriesSpec[];
  emptyText: string;
}) {
  const { token } = theme.useToken();
  const count = series[0]?.values.length ?? 0;
  const width = 320;
  const height = 84;
  const pad = 6;

  const allNums = series.flatMap((s) =>
    s.values.filter((v): v is number => v != null && Number.isFinite(v)),
  );
  const maxVal = Math.max(1, ...allNums);

  const buildPath = (values: (number | null)[]) => {
    const pts: string[] = [];
    const denom = Math.max(1, values.length - 1);
    values.forEach((v, idx) => {
      if (v == null || !Number.isFinite(v)) return;
      const x = pad + ((width - pad * 2) * idx) / denom;
      const y = height - pad - ((height - pad * 2) * Math.max(0, v)) / maxVal;
      pts.push(`${pts.length === 0 ? "M" : "L"}${x.toFixed(1)},${y.toFixed(1)}`);
    });
    return pts.join(" ");
  };

  return (
    <Card
      size="small"
      styles={{ body: { padding: 12 } }}
      title={
        <Typography.Text style={{ fontSize: 13 }} strong>
          {title}
        </Typography.Text>
      }
    >
      {count < 2 || allNums.length === 0 ? (
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          {emptyText}
        </Typography.Text>
      ) : (
        <Flex vertical gap={6}>
          <svg
            viewBox={`0 0 ${width} ${height}`}
            style={{ width: "100%", height: 84, display: "block" }}
            role="img"
            aria-label={title}
          >
            <line
              x1={pad}
              y1={height - pad}
              x2={width - pad}
              y2={height - pad}
              stroke={token.colorBorderSecondary}
              strokeWidth="1"
            />
            <line
              x1={pad}
              y1={height / 2}
              x2={width - pad}
              y2={height / 2}
              stroke={token.colorBorderSecondary}
              strokeDasharray="3 3"
              strokeWidth="1"
            />
            {series.map((s) => {
              const d = buildPath(s.values);
              if (!d) return null;
              return (
                <path
                  key={s.label}
                  d={d}
                  fill="none"
                  stroke={s.color}
                  strokeWidth="2"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                />
              );
            })}
          </svg>
          <Flex wrap justify="space-between" gap={8}>
            {series.map((s) => {
              const latest = [...s.values]
                .reverse()
                .find((v): v is number => v != null && Number.isFinite(v));
              return (
                <Space key={s.label} size={4}>
                  <span
                    style={{
                      display: "inline-block",
                      width: 8,
                      height: 8,
                      borderRadius: 4,
                      backgroundColor: s.color,
                    }}
                  />
                  <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                    {s.label}
                  </Typography.Text>
                  <Typography.Text strong style={{ fontSize: 12 }}>
                    {latest != null ? s.format(latest) : "—"}
                  </Typography.Text>
                </Space>
              );
            })}
          </Flex>
        </Flex>
      )}
    </Card>
  );
}

function scoreColor(score: number): string {
  if (score >= 75) return "#52c41a";
  if (score >= 40) return "#faad14";
  return "#ff4d4f";
}

function statusTagColor(status: string): string {
  switch (status) {
    case "healthy":
      return "success";
    case "degraded":
    case "half_open":
      return "warning";
    case "poor":
    case "circuit_open":
      return "error";
    default:
      return "default";
  }
}

export default function PerformanceCenter({
  diagnostics,
  policy,
  busy,
  submit,
}: Props) {
  const { t } = useI18n();
  const { token } = theme.useToken();

  const outbounds: OutboundItem[] =
    diagnostics?.routing?.outbounds?.length
      ? diagnostics.routing.outbounds
      : (policy?.outbounds ?? []);
  const decisions: RoutingDecision[] =
    diagnostics?.routing?.decisions?.length
      ? diagnostics.routing.decisions
      : (policy?.routing_decisions ?? []);
  const summary = diagnostics?.routing?.summary ?? policy?.routing_summary ?? null;
  const tun = diagnostics?.tun;
  const conn = diagnostics?.connections;
  const overload = diagnostics?.overload;
  const series: MetricsSample[] = diagnostics?.time_series ?? [];
  const protocols: ProtocolStat[] = diagnostics?.protocols ?? [];
  const hasUrlTest = outbounds.some((o) => o.type === "urltest");

  const reasonLabel = (code?: string) => {
    if (!code) return "—";
    const key = `vpnClient.reason_${code}` as Parameters<typeof t>[0];
    const translated = t(key);
    return translated === key ? code : translated;
  };

  const statusLabel = (code?: string) => {
    if (!code) return "—";
    const key = `vpnClient.status_${code}` as Parameters<typeof t>[0];
    const translated = t(key);
    return translated === key ? code : translated;
  };

  const circuitLabel = (code?: string) => {
    if (!code) return "—";
    const key = `vpnClient.circuit_${code}` as Parameters<typeof t>[0];
    const translated = t(key);
    return translated === key ? code : translated;
  };

  const bottleneckText = (b: BottleneckAlert) => {
    const key = `vpnClient.bottleneck_${b.code}` as Parameters<typeof t>[0];
    return t(key, { count: String(b.count) });
  };

  const overloadLevel = overload?.level ?? "normal";
  const overloadBadgeStatus =
    overloadLevel === "overloaded"
      ? "error"
      : overloadLevel === "elevated"
        ? "warning"
        : "success";

  const nodeColumns: ColumnsType<OutboundItem> = [
    {
      title: t("vpnClient.nodeCol"),
      dataIndex: "tag",
      key: "tag",
      render: (_: string, row) => (
        <Space direction="vertical" size={0}>
          <Space size={6}>
            <Typography.Text strong>{row.tag}</Typography.Text>
            <Tag>{row.type}</Tag>
            {row.detour != null && outbounds[row.detour] && (
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                via {outbounds[row.detour].tag}
              </Typography.Text>
            )}
          </Space>
        </Space>
      ),
    },
    {
      title: t("vpnClient.healthScoreCol"),
      key: "health",
      width: 170,
      render: (_, row) => {
        const q = row.quality;
        if (!q) return "—";
        return (
          <Space direction="vertical" size={2} style={{ width: "100%" }}>
            <Flex justify="space-between" align="center" gap={6}>
              <Tag color={statusTagColor(q.status)} style={{ margin: 0 }}>
                {statusLabel(q.status)}
              </Tag>
              <Typography.Text strong style={{ fontSize: 12 }}>
                {q.health_score}/100
              </Typography.Text>
            </Flex>
            <Progress
              percent={q.health_score}
              showInfo={false}
              size="small"
              strokeColor={scoreColor(q.health_score)}
            />
          </Space>
        );
      },
    },
    {
      title: t("vpnClient.rttJitterCol"),
      key: "rtt",
      render: (_, row) => {
        const q = row.quality;
        const rtt = q?.ewma_rtt_ms ?? row.latency_ms;
        if (rtt == null) return "—";
        return (
          <Typography.Text style={{ fontVariantNumeric: "tabular-nums" }}>
            {rtt.toFixed(1)} ms
            {q?.jitter_ms != null ? ` ± ${q.jitter_ms.toFixed(1)} ms` : ""}
          </Typography.Text>
        );
      },
    },
    {
      title: t("vpnClient.lossErrorCol"),
      key: "loss",
      render: (_, row) => {
        const q = row.quality;
        if (!q) return "—";
        return (
          <Typography.Text style={{ fontVariantNumeric: "tabular-nums" }}>
            {formatPercent(q.loss_rate)} / {formatPercent(q.error_rate)}
          </Typography.Text>
        );
      },
    },
    {
      title: t("vpnClient.circuitCol"),
      key: "circuit",
      render: (_, row) => {
        const q = row.quality;
        if (!q) return "—";
        const color =
          q.circuit_state === "open"
            ? "error"
            : q.circuit_state === "half_open"
              ? "warning"
              : "default";
        return (
          <Space size={4} wrap>
            <Tag color={color}>{circuitLabel(q.circuit_state)}</Tag>
            {q.cooldown_remaining_ms > 0 && (
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                {t("vpnClient.cooldownLeft", {
                  sec: String(Math.ceil(q.cooldown_remaining_ms / 1000)),
                })}
              </Typography.Text>
            )}
          </Space>
        );
      },
    },
    {
      title: t("vpnClient.selectionCol"),
      key: "selection",
      render: (_, row) => {
        if (row.type !== "urltest" && row.type !== "selector") return "—";
        const target =
          row.selected_tag ??
          (row.selected != null ? outbounds[row.selected]?.tag : undefined);
        return (
          <Space size={4} wrap>
            {target && <Typography.Text strong>{target}</Typography.Text>}
            {row.selection_reason && (
              <Tag color="blue">{reasonLabel(row.selection_reason)}</Tag>
            )}
            {row.dwell_remaining_ms != null && row.dwell_remaining_ms > 0 && (
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                {t("vpnClient.dwellLeft", {
                  sec: String(Math.ceil(row.dwell_remaining_ms / 1000)),
                })}
              </Typography.Text>
            )}
          </Space>
        );
      },
    },
  ];

  const decisionColumns: ColumnsType<RoutingDecision> = [
    {
      title: t("vpnClient.timeCol"),
      dataIndex: "timestamp",
      key: "timestamp",
      width: 110,
      render: (ts: number) =>
        new Date(ts * 1000).toLocaleTimeString([], {
          hour: "2-digit",
          minute: "2-digit",
          second: "2-digit",
        }),
    },
    {
      title: t("vpnClient.groupCol"),
      dataIndex: "group_tag",
      key: "group_tag",
    },
    {
      title: t("vpnClient.switchPathCol"),
      key: "path",
      render: (_, d) => (
        <Typography.Text>
          {d.from_tag} → <strong>{d.to_tag}</strong>
        </Typography.Text>
      ),
    },
    {
      title: t("vpnClient.scoreDeltaCol"),
      key: "score",
      render: (_, d) => (
        <Typography.Text style={{ fontVariantNumeric: "tabular-nums" }}>
          {d.old_score} → {d.new_score}
        </Typography.Text>
      ),
    },
    {
      title: t("vpnClient.reasonCol"),
      dataIndex: "reason",
      key: "reason",
      render: (r: string) => <Tag color="processing">{reasonLabel(r)}</Tag>,
    },
  ];

  const protocolColumns: ColumnsType<ProtocolStat> = [
    {
      title: t("vpnClient.protocolCol"),
      dataIndex: "protocol",
      key: "protocol",
      render: (p: string) => <Tag>{p}</Tag>,
    },
    {
      title: t("vpnClient.connectionsCol"),
      dataIndex: "connections",
      key: "connections",
    },
    {
      title: t("vpnClient.activeCol"),
      dataIndex: "active",
      key: "active",
    },
    {
      title: t("vpnClient.avgConnectCol"),
      dataIndex: "avg_connect_ms",
      key: "avg_connect_ms",
      render: (v: number | null) => (v != null ? `${v.toFixed(1)} ms` : "—"),
    },
    {
      title: t("vpnClient.errorsCol"),
      dataIndex: "errors",
      key: "errors",
      render: (n: number) => (
        <Typography.Text type={n > 0 ? "danger" : undefined}>
          {n}
        </Typography.Text>
      ),
    },
    {
      title: t("vpnClient.trafficCol"),
      key: "traffic",
      render: (_, row) =>
        `${formatBytes(row.tx_bytes)} / ${formatBytes(row.rx_bytes)}`,
    },
  ];

  const totalDrops =
    (tun?.tcp_drops ?? 0) +
    (tun?.udp_drops ?? 0) +
    (tun?.private_drops ?? 0) +
    (conn?.flow_limit_hits ?? 0);

  return (
    <Card
      size="small"
      data-testid="vpn-performance-center"
      title={
        <Space>
          <DashboardOutlined />
          <span>{t("vpnClient.perfCenter")}</span>
          <Badge
            status={overloadBadgeStatus}
            text={t(
              `vpnClient.overload_${overloadLevel}` as Parameters<typeof t>[0],
            )}
          />
        </Space>
      }
      extra={
        hasUrlTest && (
          <Button
            size="small"
            icon={<ThunderboltOutlined />}
            disabled={busy}
            onClick={() => submit({ action: "test_groups" })}
          >
            {t("vpnClient.testNow")}
          </Button>
        )
      }
    >
      <Flex vertical gap={14}>
        <Typography.Text type="secondary" style={{ fontSize: 13 }}>
          {t("vpnClient.perfSubtitle")}
        </Typography.Text>

        {overload?.bottlenecks?.length ? (
          <Flex vertical gap={8} data-testid="vpn-bottlenecks">
            {overload.bottlenecks.map((b) => (
              <Alert
                key={b.code}
                showIcon
                icon={<WarningOutlined />}
                type={b.severity === "critical" ? "error" : "warning"}
                message={bottleneckText(b)}
              />
            ))}
          </Flex>
        ) : (
          <Alert
            type="success"
            showIcon
            message={t("vpnClient.noBottlenecks")}
          />
        )}

        <Row gutter={[12, 12]}>
          <Col xs={12} sm={8} lg={4}>
            <Card size="small" styles={{ body: { padding: 12 } }}>
              <Statistic
                title={t("vpnClient.tunThroughput")}
                value={`${formatRate(tun?.rx_bps ?? 0)} / ${formatRate(tun?.tx_bps ?? 0)}`}
                valueStyle={{ fontSize: 15 }}
              />
              <Typography.Text type="secondary" style={{ fontSize: 11 }}>
                {t("vpnClient.packetsPerSec", {
                  rx: String(tun?.rx_pps ?? 0),
                  tx: String(tun?.tx_pps ?? 0),
                })}
              </Typography.Text>
            </Card>
          </Col>
          <Col xs={12} sm={8} lg={4}>
            <Card size="small" styles={{ body: { padding: 12 } }}>
              <Statistic
                title={t("vpnClient.activeFlows")}
                value={`${conn?.active_tcp ?? 0} / ${conn?.active_udp ?? 0}`}
                valueStyle={{ fontSize: 15 }}
              />
              <Typography.Text type="secondary" style={{ fontSize: 11 }}>
                {conn?.active_total ?? 0} / {(conn?.max_tcp_flows ?? 1024) + (conn?.max_udp_flows ?? 1024)}
              </Typography.Text>
            </Card>
          </Col>
          <Col xs={12} sm={8} lg={4}>
            <Card size="small" styles={{ body: { padding: 12 } }}>
              <Statistic
                title={t("vpnClient.dropsBackpressure")}
                value={totalDrops}
                valueStyle={{
                  fontSize: 15,
                  color: totalDrops > 0 ? token.colorError : undefined,
                }}
              />
              <Typography.Text type="secondary" style={{ fontSize: 11 }}>
                {t("vpnClient.dropBreakdown", {
                  tcp: String(tun?.tcp_drops ?? 0),
                  udp: String(tun?.udp_drops ?? 0),
                  priv: String(tun?.private_drops ?? 0),
                  limit: String(conn?.flow_limit_hits ?? 0),
                })}
              </Typography.Text>
            </Card>
          </Col>
          <Col xs={12} sm={8} lg={4}>
            <Card size="small" styles={{ body: { padding: 12 } }}>
              <Statistic
                title={t("vpnClient.tunWriteLatency")}
                value={`${tun?.avg_write_us ?? 0} / ${tun?.max_write_us ?? 0} µs`}
                valueStyle={{ fontSize: 15 }}
              />
              <Typography.Text type="secondary" style={{ fontSize: 11 }}>
                {t("vpnClient.slowWrites", {
                  count: String(tun?.slow_writes ?? 0),
                })}
              </Typography.Text>
            </Card>
          </Col>
          <Col xs={12} sm={8} lg={4}>
            <Card size="small" styles={{ body: { padding: 12 } }}>
              <Statistic
                title={t("vpnClient.avgHealthScore")}
                value={
                  summary?.avg_health_score != null
                    ? `${summary.avg_health_score}/100`
                    : "—"
                }
                valueStyle={{
                  fontSize: 15,
                  color:
                    summary?.avg_health_score != null
                      ? scoreColor(summary.avg_health_score)
                      : undefined,
                }}
              />
              <Typography.Text type="secondary" style={{ fontSize: 11 }}>
                {t("vpnClient.avgRtt")}:{" "}
                {summary?.avg_rtt_ms != null
                  ? `${summary.avg_rtt_ms.toFixed(1)} ms`
                  : "—"}
              </Typography.Text>
            </Card>
          </Col>
          <Col xs={12} sm={8} lg={4}>
            <Card size="small" styles={{ body: { padding: 12 } }}>
              <Statistic
                title={t("vpnClient.relayErrors")}
                value={conn?.relay_errors ?? 0}
                valueStyle={{
                  fontSize: 15,
                  color:
                    (conn?.relay_errors ?? 0) > 0
                      ? token.colorWarning
                      : undefined,
                }}
              />
              <Typography.Text type="secondary" style={{ fontSize: 11 }}>
                {formatPercent(overload?.relay_error_rate ?? 0)}
              </Typography.Text>
            </Card>
          </Col>
        </Row>

        <Tabs
          size="small"
          items={[
            {
              key: "overview",
              label: t("vpnClient.perfOverview"),
              children: (
                <Row gutter={[12, 12]}>
                  <Col xs={24} md={8}>
                    <TrendChart
                      title={t("vpnClient.throughputTrend")}
                      emptyText={t("vpnClient.noSeries")}
                      series={[
                        {
                          label: t("vpnClient.rxLabel"),
                          color: token.colorPrimary,
                          values: series.map((s) => s.tun_rx_bps),
                          format: formatRate,
                        },
                        {
                          label: t("vpnClient.txLabel"),
                          color: token.colorSuccess,
                          values: series.map((s) => s.tun_tx_bps),
                          format: formatRate,
                        },
                      ]}
                    />
                  </Col>
                  <Col xs={24} md={8}>
                    <TrendChart
                      title={t("vpnClient.dropsErrorsTrend")}
                      emptyText={t("vpnClient.noSeries")}
                      series={[
                        {
                          label: t("vpnClient.dropsLabel"),
                          color: token.colorError,
                          values: series.map((s) => s.drops_per_sec),
                          format: (v) => `${Math.round(v)}/s`,
                        },
                        {
                          label: t("vpnClient.flowsLabel"),
                          color: token.colorInfo,
                          values: series.map((s) => s.active_flows),
                          format: (v) => String(Math.round(v)),
                        },
                      ]}
                    />
                  </Col>
                  <Col xs={24} md={8}>
                    <TrendChart
                      title={t("vpnClient.latencyHealthTrend")}
                      emptyText={t("vpnClient.noSeries")}
                      series={[
                        {
                          label: t("vpnClient.rttLabel"),
                          color: token.colorWarning,
                          values: series.map((s) => s.avg_node_rtt_ms),
                          format: (v) => `${v.toFixed(1)} ms`,
                        },
                        {
                          label: t("vpnClient.scoreLabel"),
                          color: token.colorSuccess,
                          values: series.map((s) => s.avg_health_score),
                          format: (v) => `${Math.round(v)}/100`,
                        },
                      ]}
                    />
                  </Col>
                </Row>
              ),
            },
            {
              key: "nodes",
              label: `${t("vpnClient.perfNodes")} (${outbounds.length})`,
              children: outbounds.length ? (
                <Table
                  size="small"
                  pagination={false}
                  scroll={{ x: 720 }}
                  rowKey="index"
                  dataSource={outbounds}
                  columns={nodeColumns}
                />
              ) : (
                <Empty
                  image={Empty.PRESENTED_IMAGE_SIMPLE}
                  description={t("vpnClient.none")}
                />
              ),
            },
            {
              key: "decisions",
              label: `${t("vpnClient.perfDecisions")} (${decisions.length})`,
              children: decisions.length ? (
                <Table
                  size="small"
                  pagination={false}
                  scroll={{ x: 640 }}
                  rowKey={(d, idx) => `${d.timestamp}-${d.group_index}-${idx}`}
                  dataSource={[...decisions].reverse()}
                  columns={decisionColumns}
                />
              ) : (
                <Empty
                  image={Empty.PRESENTED_IMAGE_SIMPLE}
                  description={t("vpnClient.noDecisions")}
                />
              ),
            },
            {
              key: "protocols",
              label: `${t("vpnClient.perfProtocols")} (${protocols.length})`,
              children: protocols.length ? (
                <Table
                  size="small"
                  pagination={false}
                  scroll={{ x: 560 }}
                  rowKey="protocol"
                  dataSource={protocols}
                  columns={protocolColumns}
                />
              ) : (
                <Empty
                  image={Empty.PRESENTED_IMAGE_SIMPLE}
                  description={t("vpnClient.noProtocols")}
                />
              ),
            },
          ]}
        />
      </Flex>
    </Card>
  );
}
