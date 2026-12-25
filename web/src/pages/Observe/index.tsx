import { useCallback, useLayoutEffect, useRef, useState } from "react";
import { useSearchParams } from "react-router-dom";
import { useShallow } from "zustand/react/shallow";
import { Alert, Spin, theme } from "antd";
import { useMetricsStore } from "../../stores/useMetricsStore";
import { useDesktopCoreStore } from "../../stores/useDesktopCoreStore";
import { getAppMetrics, getHostMetrics } from "../../api/metrics";
import { isConnectionIssueError } from "../../api/client";
import { isDesktopShell, isMacDesktopShell } from "../../runtime";
import { useI18n } from "../../i18n";
import type {
  AppMetrics,
  HostMetrics,
  MetricsAggregateSummary,
} from "../../types";
import MetricsTab from "../Settings/tabs/MetricsTab";

function formatBytes(bytes: number) {
  if (bytes === 0) return "0 B";
  const k = 1024;
  const sizes = ["B", "KB", "MB", "GB", "TB"];
  const i = Math.floor(Math.log(bytes) / Math.log(k));
  return `${(bytes / Math.pow(k, i)).toFixed(1)} ${sizes[i]}`;
}

function formatBytesRate(bytesPerSec: number) {
  return `${formatBytes(bytesPerSec)}/s`;
}

export default function Observe() {
  const { t } = useI18n();
  const { token } = theme.useToken();
  const [searchParams] = useSearchParams();
  const view = searchParams.get("view");
  const scrollRef = useRef<HTMLDivElement>(null);

  const { overview, history, loading, error, fetchHistory } = useMetricsStore(
    useShallow((state) => ({
      overview: state.overview,
      history: state.history,
      loading: state.loading,
      error: state.error,
      fetchHistory: state.fetchHistory,
    })),
  );

  const desktopCoreVisible = useDesktopCoreStore((state) => state.visible);
  const desktopCorePhase = useDesktopCoreStore((state) => state.phase);
  const suppressRestartErrors =
    isDesktopShell() &&
    desktopCoreVisible &&
    desktopCorePhase !== "idle" &&
    desktopCorePhase !== "error";

  const [appMetricsError, setAppMetricsError] = useState(false);
  const [hostMetricsError, setHostMetricsError] = useState(false);
  const [appMetrics, setAppMetrics] = useState<AppMetrics[]>([]);
  const [appMetricsSummary, setAppMetricsSummary] =
    useState<MetricsAggregateSummary>({
      total: 0,
      requests: 0,
      bytes_sent: 0,
      bytes_received: 0,
      total_traffic_bytes: 0,
    });
  const [appMetricsLoading, setAppMetricsLoading] = useState(false);
  const [hostMetrics, setHostMetrics] = useState<HostMetrics[]>([]);
  const [hostMetricsSummary, setHostMetricsSummary] =
    useState<MetricsAggregateSummary>({
      total: 0,
      requests: 0,
      bytes_sent: 0,
      bytes_received: 0,
      total_traffic_bytes: 0,
    });
  const [hostMetricsLoading, setHostMetricsLoading] = useState(false);

  useLayoutEffect(() => {
    if (scrollRef.current) {
      scrollRef.current.scrollTop = 0;
      scrollRef.current.scrollLeft = 0;
    }
  }, [view]);

  const fetchAppMetricsData = useCallback(async () => {
    setAppMetricsLoading(true);
    try {
      const response = await getAppMetrics();
      setAppMetricsError(false);
      setAppMetrics(response.items);
      setAppMetricsSummary(response.summary);
    } catch (err) {
      setAppMetricsError(true);
      if (!suppressRestartErrors && !isConnectionIssueError(err)) {
        console.error("Failed to fetch app metrics");
      }
    } finally {
      setAppMetricsLoading(false);
    }
  }, [suppressRestartErrors]);

  const fetchHostMetricsData = useCallback(async () => {
    setHostMetricsLoading(true);
    try {
      const response = await getHostMetrics();
      setHostMetricsError(false);
      setHostMetrics(response.items);
      setHostMetricsSummary(response.summary);
    } catch (err) {
      setHostMetricsError(true);
      if (!suppressRestartErrors && !isConnectionIssueError(err)) {
        console.error("Failed to fetch host metrics");
      }
    } finally {
      setHostMetricsLoading(false);
    }
  }, [suppressRestartErrors]);

  const shouldDeferToDesktopOverlay = !overview;

  if (loading && !overview && !suppressRestartErrors) {
    return (
      <Spin size="large" style={{ display: "block", margin: "100px auto" }} />
    );
  }

  if (error && !suppressRestartErrors && !shouldDeferToDesktopOverlay) {
    return (
      <Alert
        type="error"
        message={t("settings.loadSystemInfoFailed")}
        description={error}
        style={{ margin: 16 }}
      />
    );
  }

  const memoryPercent = overview?.metrics.memory_usage_percent ?? 0;

  return (
    <div
      ref={scrollRef}
      className="observe-scroll-container"
      data-testid="observe-page"
      style={{
        height: "100%",
        minHeight: 0,
        overflowY: "auto",
        overflowX: "hidden",
        padding: "16px 20px 28px",
        background: isMacDesktopShell() ? "transparent" : token.colorBgLayout,
      }}
    >
      <MetricsTab
        active
        onHistory={fetchHistory}
        appError={appMetricsError}
        hostError={hostMetricsError}
        overview={overview}
        history={history}
        memoryPercent={memoryPercent}
        appMetrics={appMetrics}
        appMetricsSummary={appMetricsSummary}
        appMetricsLoading={appMetricsLoading}
        hostMetrics={hostMetrics}
        hostMetricsSummary={hostMetricsSummary}
        hostMetricsLoading={hostMetricsLoading}
        formatBytes={formatBytes}
        formatBytesRate={formatBytesRate}
        onRefreshAppMetrics={fetchAppMetricsData}
        onRefreshHostMetrics={fetchHostMetricsData}
      />
    </div>
  );
}
