import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Alert,
  Badge,
  Button,
  Card,
  Descriptions,
  Drawer,
  Empty,
  Flex,
  Segmented,
  Space,
  Switch,
  Table,
  Tag,
  Typography,
} from "antd";
import { DownloadOutlined, ReloadOutlined } from "@ant-design/icons";
import { useI18n } from "../../../i18n";
import {
  loadQuicConnectionDetail,
  loadQuicConnections,
  releaseQuicConnectionSampling,
  type QuicConnectionDetail,
  type QuicConnectionSummary,
  type QuicHopRole,
  type QuicMetricSample,
  type QuicProtocolName,
} from "../../../api/listeners";

function formatBytes(bytes: number | null | undefined, unavailable: string) {
  if (bytes === null || bytes === undefined) return unavailable;
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  if (bytes < 1024 * 1024 * 1024) {
    return `${(bytes / (1024 * 1024)).toFixed(2)} MiB`;
  }
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GiB`;
}

export function adaptiveReason(reason: string, l: (en: string, zh: string) => string) {
  switch (reason) {
    case "baseline":
      return l("Configured limit", "配置上限");
    case "pressure":
      return l("Persistent delay or loss", "持续延迟或丢包");
    case "recovery":
      return l("Recovery", "链路恢复");
    case "fair_share":
      return l("Shared buffer budget", "共享缓冲预算");
    case "rollback":
      return l("Rate regression", "速率下降，已回退");
    case "idle":
      return l("Low traffic", "低流量");
    default:
      return l("Unknown", "未知");
  }
}

function formatRate(bps: number | null | undefined, unavailable: string) {
  if (bps === null || bps === undefined) return unavailable;
  return `${formatBytes(bps, unavailable)}/s`;
}

function formatMs(ms: number | null | undefined, unavailable: string) {
  if (ms === null || ms === undefined) return unavailable;
  return `${ms.toFixed(1)} ms`;
}

function formatLoss(rate: number | null | undefined, unavailable: string) {
  if (rate === null || rate === undefined) return unavailable;
  return `${(rate * 100).toFixed(2)}%`;
}

interface SparklineProps {
  title: string;
  values: Array<number | null>;
  colorVar: string;
  formatter: (v: number) => string;
  unavailableLabel: string;
}

function Sparkline({
  title,
  values,
  colorVar,
  formatter,
  unavailableLabel,
}: SparklineProps) {
  const valid = values.filter((v): v is number => v !== null && Number.isFinite(v));
  const latest = valid.length > 0 ? valid[valid.length - 1] : null;
  const maxVal = valid.length > 0 ? Math.max(...valid, 1) : 1;
  const width = 220;
  const height = 44;
  const points = values
    .map((v, idx) => {
      if (v === null || !Number.isFinite(v)) return null;
      const x =
        values.length <= 1 ? width : (idx / (values.length - 1)) * width;
      const y = height - (Math.max(0, v) / maxVal) * (height - 6) - 3;
      return `${x.toFixed(1)},${y.toFixed(1)}`;
    })
    .filter(Boolean)
    .join(" ");

  return (
    <Card
      size="small"
      style={{
        flex: "1 1 220px",
        background: "var(--color-bg-elevated, transparent)",
        borderColor: "var(--color-border-secondary, var(--ant-color-border-secondary))",
      }}
    >
      <Flex justify="space-between" align="baseline" style={{ marginBottom: 4 }}>
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          {title}
        </Typography.Text>
        <Typography.Text strong style={{ fontSize: 13 }}>
          {latest !== null ? formatter(latest) : unavailableLabel}
        </Typography.Text>
      </Flex>
      <svg
        width="100%"
        height={height}
        viewBox={`0 0 ${width} ${height}`}
        preserveAspectRatio="none"
        role="img"
        aria-label={title}
      >
        <line
          x1={0}
          y1={height - 2}
          x2={width}
          y2={height - 2}
          stroke="var(--ant-color-border-secondary, currentColor)"
          strokeOpacity={0.35}
          strokeWidth={1}
        />
        {points && (
          <polyline
            fill="none"
            stroke={colorVar}
            strokeWidth={2}
            points={points}
          />
        )}
      </svg>
    </Card>
  );
}

export function buildSanitizedExport(
  primary: QuicConnectionDetail,
  compare: QuicConnectionDetail | null,
) {
  return {
    exported_at: new Date().toISOString(),
    sanitized: true,
    correlation_note:
      "Each connection uses an anonymous process-local ID (local_hop_only). Cross-machine hop pairing is never inferred.",
    primary,
    compare,
  };
}

export default function QuicConnectionsPanel() {
  const { locale } = useI18n();
  const l = useCallback(
    (en: string, zh: string) => (locale === "zh-CN" ? zh : en),
    [locale],
  );
  const unavailable = l("Unavailable", "不可用");

  const [roleFilter, setRoleFilter] = useState<"all" | QuicHopRole>("all");
  const [protoFilter, setProtoFilter] = useState<"all" | QuicProtocolName>("all");
  const [includeClosed, setIncludeClosed] = useState(true);
  const [page, setPage] = useState(1);
  const [total, setTotal] = useState(0);
  const [activeCount, setActiveCount] = useState(0);
  const [items, setItems] = useState<QuicConnectionSummary[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [compareId, setCompareId] = useState<string | null>(null);
  const [detail, setDetail] = useState<QuicConnectionDetail | null>(null);
  const [compareDetail, setCompareDetail] = useState<QuicConnectionDetail | null>(
    null,
  );
  const detailAbort = useRef<AbortController | null>(null);

  const refreshList = useCallback(async () => {
    setLoading(true);
    try {
      const res = await loadQuicConnections({
        role: roleFilter === "all" ? undefined : roleFilter,
        protocol: protoFilter === "all" ? undefined : protoFilter,
        include_closed: includeClosed,
        page,
        page_size: 20,
      });
      setItems(res.items);
      setTotal(res.total);
      setActiveCount(res.active_count);
      setError(null);
    } catch {
      setError(
        l(
          "Failed to load QUIC connection metrics.",
          "加载 QUIC 实时连接指标失败。",
        ),
      );
    } finally {
      setLoading(false);
    }
  }, [includeClosed, l, page, protoFilter, roleFilter]);

  useEffect(() => {
    void refreshList();
    const timer = setInterval(() => {
      if (!document.hidden) void refreshList();
    }, 4000);
    return () => clearInterval(timer);
  }, [refreshList]);

  const pollDetail = useCallback(async (id: string, cmpId: string | null) => {
    detailAbort.current?.abort();
    const controller = new AbortController();
    detailAbort.current = controller;
    try {
      const [primaryRes, compareRes] = await Promise.all([
        loadQuicConnectionDetail(id, controller.signal),
        cmpId
          ? loadQuicConnectionDetail(cmpId, controller.signal).catch(() => null)
          : Promise.resolve(null),
      ]);
      if (!controller.signal.aborted) {
        setDetail(primaryRes);
        setCompareDetail(compareRes);
      }
    } catch {
      // Ignore abort / transient poll errors.
    }
  }, []);

  useEffect(() => {
    if (!selectedId) return;
    void pollDetail(selectedId, compareId);
    const timer = setInterval(() => {
      if (!document.hidden) void pollDetail(selectedId, compareId);
    }, 2000);
    return () => {
      clearInterval(timer);
      detailAbort.current?.abort();
    };
  }, [compareId, pollDetail, selectedId]);

  const closeDrawer = useCallback(() => {
    const idToRelease = selectedId;
    const cmpToRelease = compareId;
    detailAbort.current?.abort();
    setSelectedId(null);
    setCompareId(null);
    setDetail(null);
    setCompareDetail(null);
    if (idToRelease) {
      void releaseQuicConnectionSampling(idToRelease).catch(() => undefined);
    }
    if (cmpToRelease) {
      void releaseQuicConnectionSampling(cmpToRelease).catch(() => undefined);
    }
  }, [compareId, selectedId]);

  const exportSanitizedJson = useCallback(() => {
    if (!detail) return;
    const payload = buildSanitizedExport(detail, compareDetail);
    const blob = new Blob([JSON.stringify(payload, null, 2)], {
      type: "application/json",
    });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = `quic-metrics-${detail.summary.id}.json`;
    a.click();
    URL.revokeObjectURL(url);
  }, [compareDetail, detail]);

  const compareCandidates = useMemo(
    () => items.filter((item) => item.id !== selectedId),
    [items, selectedId],
  );

  const renderStages = (row: QuicConnectionSummary) => (
    <Space size={4} wrap>
      <Tag color={row.stages.handshake_ok ? "green" : "default"}>
        {l("HS", "握手")}
      </Tag>
      <Tag color={row.stages.auth_ok ? "blue" : "default"}>
        {l("Auth", "认证")}
      </Tag>
      <Tag color={row.stages.forward_ok ? "cyan" : "default"}>
        {l("Fwd", "转发")}
      </Tag>
    </Space>
  );

  const renderSeriesBlock = (title: string, target: QuicConnectionDetail) => {
    const samples: QuicMetricSample[] = target.samples;
    const latest = target.summary.latest;
    const adaptive = latest?.adaptive;
    return (
      <Flex vertical gap={12} style={{ flex: "1 1 360px", minWidth: 0 }}>
        <Flex justify="space-between" align="center" wrap gap={8}>
          <Space>
            <Tag color={target.summary.role === "inbound" ? "geekblue" : "purple"}>
              {target.summary.role === "inbound"
                ? l("Inbound Hop", "入口跳")
                : l("Upstream Hop", "上游跳")}
            </Tag>
            <Typography.Text strong>{title}</Typography.Text>
            <Typography.Text code>{target.summary.id}</Typography.Text>
          </Space>
          <Space size={4}>
            <Tag>{target.summary.protocol.toUpperCase()}</Tag>
            <Tag>v{target.summary.config_version}</Tag>
            <Tag>{target.summary.congestion_control}</Tag>
          </Space>
        </Flex>

        <Descriptions size="small" column={2} bordered>
          <Descriptions.Item label={l("Node", "节点")}>
            {target.summary.node}
          </Descriptions.Item>
          <Descriptions.Item label={l("Correlation", "关联范围")}>
            <Typography.Text type="secondary">
              {l("Local hop only", "仅本机单跳")}
            </Typography.Text>
          </Descriptions.Item>
          {adaptive && (
            <Descriptions.Item span={2} label={l("Auto · send buffer", "自动调节 · 发送缓冲")}>
              <Space wrap>
                <Tag>{adaptiveReason(adaptive.reason, l)}</Tag>
                {formatBytes(adaptive.previous_bytes, unavailable)} →{" "}
                {formatBytes(adaptive.window_bytes, unavailable)}
                <Typography.Text type="secondary">
                  {l("Rollbacks", "回退次数")} {adaptive.rollbacks}
                </Typography.Text>
              </Space>
            </Descriptions.Item>
          )}
          {adaptive && adaptive.before_bytes_sec > 0 && (
            <Descriptions.Item span={2} label={l("UDP TX before / after", "调整前后 UDP 发送速率")}>
              {formatRate(adaptive.before_bytes_sec, unavailable)} →{" "}
              {formatRate(adaptive.after_bytes_sec, unavailable)}
            </Descriptions.Item>
          )}
          <Descriptions.Item label={l("Stages", "阶段状态")}>
            {renderStages(target.summary)}
          </Descriptions.Item>
          <Descriptions.Item label={l("Handshake / Auth", "握手 / 认证耗时")}>
            {formatMs(target.summary.handshake_ms, unavailable)} /{" "}
            {formatMs(target.summary.auth_ms, unavailable)}
          </Descriptions.Item>
          <Descriptions.Item label={l("Streams (Active / Reused)", "活动流 / 复用流")}>
            {target.summary.active_streams} / {target.summary.reused_streams}
          </Descriptions.Item>
          <Descriptions.Item label={l("Close reason", "断开原因")}>
            {target.summary.close_reason ?? l("Active", "活跃")}
          </Descriptions.Item>
          <Descriptions.Item label={l("Client Upload (Payload / Tunnel)", "手机上传（有效 / 隧道）")}>
            {formatBytes(latest?.direction.client_upload_payload_bytes, unavailable)} /{" "}
            {formatBytes(latest?.direction.client_upload_tunnel_bytes, unavailable)}
          </Descriptions.Item>
          <Descriptions.Item label={l("Client Download (Payload / Tunnel)", "手机下载（有效 / 隧道）")}>
            {formatBytes(latest?.direction.client_download_payload_bytes, unavailable)} /{" "}
            {formatBytes(latest?.direction.client_download_tunnel_bytes, unavailable)}
          </Descriptions.Item>
          <Descriptions.Item label={l("Sender Loss (Estimated)", "发送端判丢（累计估算）")}>
            {formatLoss(latest?.estimated_loss_rate, unavailable)} (
            {latest ? `${latest.lost_packets}/${latest.sent_packets}` : unavailable})
          </Descriptions.Item>
          <Descriptions.Item
            label={l(
              "Active UDP flows / Reclaimed / Capacity drops",
              "活跃 UDP 流 / 已回收 / 容量丢弃",
            )}
          >
            {target.summary.active_udp_flows} /{" "}
            {target.summary.udp_reclaims ?? unavailable} /{" "}
            {target.summary.udp_capacity_drops ?? unavailable}
          </Descriptions.Item>
          <Descriptions.Item label={l("App Datagram Drops / UDP Overflow", "应用数据报丢弃 / 队列溢出")}>
            {target.summary.datagram_drops} / {target.summary.udp_queue_overflows}
          </Descriptions.Item>
          <Descriptions.Item label={l("In-flight / FC Blocked", "在途字节 / 流控阻塞")}>
            {formatBytes(latest?.bytes_in_flight, unavailable)} /{" "}
            {formatMs(latest?.flow_control_blocked_ms, unavailable)}
          </Descriptions.Item>
          <Descriptions.Item label={l("Blocked Frames (TX / RX)", "流控阻塞帧（发 / 收）")}>
            {latest
              ? `${latest.tx_data_blocked_frames} / ${latest.rx_data_blocked_frames}`
              : unavailable}
          </Descriptions.Item>
        </Descriptions>

        <Flex wrap gap={8}>
          <Sparkline
            title={l("Client Upload Rate", "手机上传速率")}
            values={samples.map((s) => s.direction.client_upload_bps)}
            colorVar="var(--ant-color-primary, #1677ff)"
            formatter={(v) => formatRate(v, unavailable)}
            unavailableLabel={unavailable}
          />
          <Sparkline
            title={l("Client Download Rate", "手机下载速率")}
            values={samples.map((s) => s.direction.client_download_bps)}
            colorVar="var(--ant-color-success, #52c41a)"
            formatter={(v) => formatRate(v, unavailable)}
            unavailableLabel={unavailable}
          />
          <Sparkline
            title={l("RTT (ms)", "RTT (ms)")}
            values={samples.map((s) => s.rtt_ms)}
            colorVar="var(--ant-color-warning, #faad14)"
            formatter={(v) => formatMs(v, unavailable)}
            unavailableLabel={unavailable}
          />
          <Sparkline
            title={l("Estimated Loss Rate", "累计估算判丢率")}
            values={samples.map((s) =>
              s.estimated_loss_rate !== null ? s.estimated_loss_rate * 100 : null,
            )}
            colorVar="var(--ant-color-error, #ff4d4f)"
            formatter={(v) => `${v.toFixed(2)}%`}
            unavailableLabel={unavailable}
          />
        </Flex>

        {target.markers.length > 0 && (
          <Flex wrap gap={6}>
            {target.markers.map((m, idx) => (
              <Tag key={`${m.ts_ms}-${idx}`} color="orange">
                {m.kind}: {m.detail}
              </Tag>
            ))}
          </Flex>
        )}
      </Flex>
    );
  };

  return (
    <Card
      size="small"
      data-testid="quic-connections-panel"
      title={
        <Space>
          <span>{l("QUIC Real-Time Telemetry", "QUIC 实时连接指标")}</span>
          <Badge
            count={activeCount}
            showZero
            color="var(--ant-color-primary, #1677ff)"
          />
        </Space>
      }
      extra={
        <Space wrap>
          <Segmented
            size="small"
            value={roleFilter}
            onChange={(val) => {
              setRoleFilter(val as "all" | QuicHopRole);
              setPage(1);
            }}
            options={[
              { label: l("All hops", "全部跳"), value: "all" },
              { label: l("Inbound", "入口"), value: "inbound" },
              { label: l("Upstream", "上游"), value: "upstream" },
            ]}
          />
          <Segmented
            size="small"
            value={protoFilter}
            onChange={(val) => {
              setProtoFilter(val as "all" | QuicProtocolName);
              setPage(1);
            }}
            options={[
              { label: l("All", "全部"), value: "all" },
              { label: "HY2", value: "hysteria2" },
              { label: "TUIC", value: "tuic" },
            ]}
          />
          <Space size={4}>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              {l("Closed", "含已断开")}
            </Typography.Text>
            <Switch
              size="small"
              checked={includeClosed}
              onChange={(checked) => {
                setIncludeClosed(checked);
                setPage(1);
              }}
            />
          </Space>
          <Button
            size="small"
            icon={<ReloadOutlined />}
            loading={loading}
            onClick={() => void refreshList()}
          >
            {l("Refresh", "刷新")}
          </Button>
        </Space>
      }
    >
      <Flex vertical gap={10}>
        {error && <Alert type="warning" showIcon title={error} />}
        <Table<QuicConnectionSummary>
          size="small"
          rowKey="id"
          loading={loading}
          dataSource={items}
          locale={{
            emptyText: (
              <Empty
                image={Empty.PRESENTED_IMAGE_SIMPLE}
                description={l(
                  "No QUIC connections recorded yet",
                  "暂无 QUIC 连接指标记录",
                )}
              />
            ),
          }}
          pagination={{
            current: page,
            pageSize: 20,
            total,
            size: "small",
            onChange: (nextPage) => setPage(nextPage),
          }}
          columns={[
            {
              title: l("Connection", "匿名连接 ID"),
              dataIndex: "id",
              render: (id: string, row) => (
                <Space size={4}>
                  <Typography.Text code>{id}</Typography.Text>
                  <Tag color={row.role === "inbound" ? "geekblue" : "purple"}>
                    {row.role === "inbound" ? l("In", "入") : l("Up", "上")}
                  </Tag>
                  <Tag>{row.protocol === "hysteria2" ? "HY2" : "TUIC"}</Tag>
                </Space>
              ),
            },
            {
              title: l("Node", "节点"),
              dataIndex: "node",
            },
            {
              title: l("Stages", "阶段"),
              render: (_, row) => renderStages(row),
            },
            {
              title: l("Upload / Download", "手机上传 / 下载"),
              render: (_, row) => (
                <Typography.Text style={{ fontSize: 12 }}>
                  ↑ {formatRate(row.latest?.direction.client_upload_bps, unavailable)}{" "}
                  · ↓{" "}
                  {formatRate(row.latest?.direction.client_download_bps, unavailable)}
                </Typography.Text>
              ),
            },
            {
              title: l("RTT / CWND", "RTT / 拥塞窗口"),
              render: (_, row) => (
                <Typography.Text style={{ fontSize: 12 }}>
                  {formatMs(row.latest?.rtt_ms, unavailable)} /{" "}
                  {formatBytes(row.latest?.cwnd_bytes, unavailable)}
                </Typography.Text>
              ),
            },
            {
              title: l("Loss (Est.) / Drops", "估算判丢 / 数据报丢弃"),
              render: (_, row) => (
                <Typography.Text style={{ fontSize: 12 }}>
                  {formatLoss(row.latest?.estimated_loss_rate, unavailable)} /{" "}
                  {row.datagram_drops}
                </Typography.Text>
              ),
            },
            {
              title: l("Streams", "活动流"),
              render: (_, row) => `${row.active_streams} (${row.total_streams})`,
            },
            {
              title: l("Action", "操作"),
              render: (_, row) => (
                <Button
                  size="small"
                  onClick={() => {
                    setSelectedId(row.id);
                    setCompareId(null);
                  }}
                >
                  {l("Inspect", "详情")}
                </Button>
              ),
            },
          ]}
        />
      </Flex>

      <Drawer
        open={Boolean(selectedId)}
        onClose={closeDrawer}
        width={960}
        title={l("QUIC Hop Telemetry Detail", "QUIC 连接实时趋势详情")}
        extra={
          <Space>
            {compareCandidates.length > 0 && (
              <Segmented
                size="small"
                value={compareId ?? "none"}
                onChange={(v) => setCompareId(v === "none" ? null : String(v))}
                options={[
                  { label: l("Single hop", "单跳"), value: "none" },
                  ...compareCandidates.slice(0, 3).map((c) => ({
                    label: `${c.role === "inbound" ? "In" : "Up"} ${c.id}`,
                    value: c.id,
                  })),
                ]}
              />
            )}
            <Button
              size="small"
              icon={<DownloadOutlined />}
              disabled={!detail}
              onClick={exportSanitizedJson}
            >
              {l("Export Sanitized JSON", "导出脱敏 JSON")}
            </Button>
          </Space>
        }
      >
        {detail ? (
          <Flex vertical gap={16}>
            <Alert
              type="info"
              showIcon
              title={l(
                "2s sampling · 5 min retention · On-demand detail lease releases when this drawer closes. Sender loss is cumulative estimate; unavailable fields are never coerced to 0.",
                "每 2 秒采样 · 保留 5 分钟 · 关闭详情页后自动释放采样缓存。发送端判丢率为累计估算；不可用字段显示“不可用”而非 0。",
              )}
            />
            <Flex wrap gap={16}>
              {renderSeriesBlock(l("Primary Connection", "主连接"), detail)}
              {compareDetail &&
                renderSeriesBlock(
                  l("Side-by-Side Comparison", "并排对比连接"),
                  compareDetail,
                )}
            </Flex>
          </Flex>
        ) : (
          <Empty description={l("Loading connection detail...", "正在加载连接详情...")} />
        )}
      </Drawer>
    </Card>
  );
}
