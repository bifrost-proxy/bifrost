import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type HTMLAttributes,
} from "react";
import {
  Alert,
  Button,
  Grid,
  Input,
  Segmented,
  Space,
  Table,
  theme,
  Tooltip,
  Typography,
} from "antd";
import { ArrowRightOutlined, SearchOutlined } from "@ant-design/icons";
import type { ColumnsType } from "antd/es/table";
import ReactECharts from "echarts-for-react";
import { useNavigate } from "react-router-dom";
import { get, getApiErrorPayload } from "../../../api/client";
import { useI18n } from "../../../i18n";
import {
  dimensions,
  openObservation,
  type Dimension,
} from "../../../stores/observation";
import {
  appendRate,
  rateSeries,
  type Counts,
  type Point,
  type UsageRow,
  type Snapshot,
} from "./metricsModel";
import styles from "./MetricsTab.module.css";

type SortKey = keyof Counts | "name";
type Selection = {
  group: Dimension;
  filter: string;
  sort: SortKey;
  reverse: boolean;
  page: number;
  limit: number;
};
const defaults: Selection = {
  group: "devices",
  filter: "",
  sort: "download_bytes",
  reverse: true,
  page: 1,
  limit: 10,
};
// A single in-memory return position. Device labels and searches never enter
// persistent settings, URLs or the Performance Mode store.
export function usageRowKey(row: Pick<UsageRow, "name" | "overflow">): string {
  return JSON.stringify([row.name, row.overflow]);
}

export interface UsageScrollRestoreInput {
  savedTop: number;
  savedLeft: number;
  savedRowOffset: number | null;
  currentRowOffset: number | null;
  currentScrollTop: number;
  maxScrollTop: number;
  maxScrollLeft: number;
}

export function computeUsageScrollRestore({
  savedTop,
  savedLeft,
  savedRowOffset,
  currentRowOffset,
  currentScrollTop,
  maxScrollTop,
  maxScrollLeft,
}: UsageScrollRestoreInput): { top: number; left: number } {
  const clamp = (value: number, max: number) =>
    Math.max(0, Math.min(value, Math.max(0, max)));
  const desiredTop =
    savedRowOffset !== null && currentRowOffset !== null
      ? currentScrollTop + currentRowOffset - savedRowOffset
      : savedTop;
  return {
    top: clamp(desiredTop, maxScrollTop),
    left: clamp(savedLeft, maxScrollLeft),
  };
}

let returnSelection:
  | {
      selection: Selection;
      top: number;
      left: number;
      rowKey: string;
      rowOffsetInParent: number | null;
    }
  | undefined;
let preference = defaults;
const scrollParent = (panel: HTMLDivElement | null) =>
  panel?.closest<HTMLElement>(".observe-scroll-container") ??
  panel?.closest<HTMLElement>(".settings-tabs > .ant-tabs-content-holder") ??
  panel?.closest<HTMLElement>(".app-content");
const tableScroller = (panel: HTMLDivElement | null) =>
  panel?.querySelector<HTMLElement>(".ant-table-content");

function useUsage(active: boolean) {
  const [data, setData] = useState<Snapshot>();
  const [points, setPoints] = useState<Point[]>([]);
  const [failure, setFailure] = useState<"denied" | "offline">();
  useEffect(() => {
    if (!active) return;
    let disposed = false;
    let inFlight = false;
    let timer: number;
    let errors = 0;
    let request: AbortController | undefined;
    async function poll() {
      if (disposed || document.hidden || inFlight) return;
      inFlight = true;
      request = new AbortController();
      try {
        const snapshot = await get<Snapshot>("/metrics/usage", {
          signal: request.signal,
          timeout: 8000,
        });
        if (
          !snapshot?.total ||
          !dimensions.every((key) => Array.isArray(snapshot[key])) ||
          !Number.isFinite(snapshot.total.upload_bps) ||
          !Number.isFinite(snapshot.total.download_bps)
        ) {
          throw new Error("Incomplete usage snapshot");
        }
        if (!disposed && !request.signal.aborted) {
          const time = Date.now();
          errors = 0;
          setData(snapshot);
          setPoints((prev) => appendRate(prev, snapshot.total, time));
          setFailure(undefined);
        }
      } catch (e) {
        if (!disposed && !request.signal.aborted) {
          errors++;
          const { status } = getApiErrorPayload(e);
          const denied = status === 401 || status === 403;
          if (denied) {
            setData(undefined);
            setPoints([]);
          }
          setFailure(denied ? "denied" : "offline");
        }
      } finally {
        inFlight = false;
        if (!disposed && !document.hidden)
          timer = window.setTimeout(poll, Math.min(1000 * 2 ** errors, 15000));
      }
    }
    function visible() {
      clearTimeout(timer);
      if (document.hidden) request?.abort();
      else void poll();
    }
    document.addEventListener("visibilitychange", visible);
    void poll();
    return () => {
      disposed = true;
      request?.abort();
      window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", visible);
    };
  }, [active]);
  return { data, points, failure };
}

interface Props {
  active: boolean;
  formatBytes: (n: number) => string;
  formatBytesRate: (n: number) => string;
}

export default function UsageTable({
  active,
  formatBytes,
  formatBytesRate,
}: Props) {
  const { token } = theme.useToken();
  const { t } = useI18n();
  const navigate = useNavigate();
  const compact = Grid.useBreakpoint().md === false;
  const panel = useRef<HTMLDivElement>(null);
  const returning = useRef(returnSelection);
  const [selection, setSelection] = useState<Selection>(
    () => returnSelection?.selection ?? preference,
  );
  useEffect(() => {
    returnSelection = undefined;
    preference = { ...selection, filter: "", page: 1 };
  }, [selection]);
  const { group, filter, sort, reverse, page, limit } = selection;
  const { data, points, failure } = useUsage(active);
  const names = {
    accounts: t("settings.usage.accounts"),
    devices: t("settings.usage.devices"),
    hosts: t("settings.usage.hosts"),
    client_ips: t("settings.usage.ips"),
  };
  const other = t("settings.usage.other"),
    unknown = t("settings.usage.unbound");
  const label = (r: UsageRow) => r.name ?? (r.overflow ? other : unknown);
  const newest = points.at(-1)?.time;
  const down = t("settings.usage.downRate"),
    up = t("settings.usage.upRate");
  const chart = useMemo(
    () => ({
      animation: false,
      grid: { top: 14, bottom: 26, left: 4, right: 78 },
      tooltip: {
        trigger: "axis",
        confine: true,
        backgroundColor: token.colorBgElevated,
        textStyle: { color: token.colorText },
        valueFormatter: (n: number | null) =>
          n === null ? "—" : formatBytesRate(n),
      },
      xAxis: {
        type: "time",
        min: (newest ?? 0) - 60000,
        max: newest,
        splitNumber: 6,
        axisLabel: {
          color: token.colorTextSecondary,
          hideOverlap: true,
          formatter: (time: number) =>
            new Date(time).toLocaleTimeString([], { hour12: false }),
        },
        axisLine: { show: false },
        axisTick: { show: false },
      },
      yAxis: {
        type: "value",
        position: "right",
        min: 0,
        splitNumber: 3,
        minInterval: 1,
        axisLabel: {
          color: token.colorTextSecondary,
          formatter: (v: number) => formatBytesRate(v),
        },
        splitLine: { lineStyle: { color: token.colorBorderSecondary } },
      },
      series: (["down", "up"] as const).map((key) => ({
        name: key === "up" ? up : down,
        type: "line",
        symbolSize: 4,
        showSymbol: points.length < 2,
        color: key === "up" ? token.colorSuccess : token.colorPrimary,
        lineStyle: { width: 2 },
        areaStyle: { opacity: 0.065 },
        data: rateSeries(points, key),
        connectNulls: false,
      })),
    }),
    [newest, points, token, up, down, formatBytesRate],
  );
  const rows = useMemo(() => {
    const text = (r: UsageRow) => r.name ?? (r.overflow ? other : unknown);
    const search = filter.trim().toLocaleLowerCase();
    return (data?.[group] ?? [])
      .filter((r) => text(r).toLocaleLowerCase().includes(search))
      .sort(
        (a, b) =>
          (reverse ? -1 : 1) *
            (sort === "name"
              ? text(a).localeCompare(text(b))
              : a[sort] - b[sort]) || text(a).localeCompare(text(b)),
      );
  }, [data, group, filter, sort, reverse, other, unknown]);
  useEffect(() => {
    const restore = returning.current;
    if (!data || !restore) return;
    const rowIndex = rows.findIndex(
      (item) => usageRowKey(item) === restore.rowKey,
    );
    if (rowIndex >= 0) {
      const targetPage = Math.floor(rowIndex / limit) + 1;
      if (targetPage !== page) {
        setSelection((prev) => ({ ...prev, page: targetPage }));
        return;
      }
    }
    const frame = requestAnimationFrame(() => {
      const parent = scrollParent(panel.current);
      const table = tableScroller(panel.current);
      const rowEl = Array.from(
        panel.current?.querySelectorAll<HTMLElement>("[data-usage-row-key]") ??
          [],
      ).find((el) => el.dataset.usageRowKey === restore.rowKey);
      const currentRowOffset =
        rowEl && parent
          ? rowEl.getBoundingClientRect().top -
            parent.getBoundingClientRect().top
          : null;
      const nextScroll = computeUsageScrollRestore({
        savedTop: restore.top,
        savedLeft: restore.left,
        savedRowOffset: restore.rowOffsetInParent,
        currentRowOffset,
        currentScrollTop: parent?.scrollTop ?? 0,
        maxScrollTop: parent
          ? Math.max(0, parent.scrollHeight - parent.clientHeight)
          : 0,
        maxScrollLeft: table
          ? Math.max(0, table.scrollWidth - table.clientWidth)
          : 0,
      });
      if (parent) parent.scrollTop = nextScroll.top;
      if (table) table.scrollLeft = nextScroll.left;
      returning.current = undefined;
    });
    return () => cancelAnimationFrame(frame);
  }, [data, rows, page, limit]);
  const update = (next: Partial<Selection>) =>
    setSelection((prev) => ({ ...prev, page: 1, ...next }));
  function open(row: UsageRow) {
    if (row.overflow) return;
    const key = usageRowKey(row);
    const parent = scrollParent(panel.current);
    const rowEl = Array.from(
      panel.current?.querySelectorAll<HTMLElement>("[data-usage-row-key]") ?? [],
    ).find((el) => el.dataset.usageRowKey === key);
    returnSelection = {
      selection,
      top: parent?.scrollTop ?? 0,
      left: tableScroller(panel.current)?.scrollLeft ?? 0,
      rowKey: key,
      rowOffsetInParent:
        rowEl && parent
          ? rowEl.getBoundingClientRect().top -
            parent.getBoundingClientRect().top
          : null,
    };
    navigate(
      openObservation(
        { group, name: row.name, overflow: false },
        "/observe",
      ),
    );
  }
  const order = (field: SortKey) =>
    sort === field
      ? reverse
        ? ("descend" as const)
        : ("ascend" as const)
      : null;
  const max =
    sort !== "name" && rows.length
      ? rows[reverse ? 0 : rows.length - 1][sort]
      : 0;
  const numeric = (
    key: keyof Counts,
    title: string,
    format = (v: number) => v.toLocaleString(),
  ) => ({
    key,
    title,
    dataIndex: key,
    width: 125,
    align: "right" as const,
    sorter: true,
    sortOrder: order(key),
    render: (n: number) => {
      const percent = sort === key && max ? (n / max) * 100 : 0;
      return (
        <span
          className={styles.meter}
          title={n.toLocaleString()}
          style={
            percent
              ? {
                  background: `linear-gradient(to right,var(--obs-selected) ${percent}%,transparent ${percent}%)`,
                }
              : undefined
          }
        >
          {format(n)}
        </span>
      );
    },
  });
  const columns: ColumnsType<UsageRow> = [
    {
      title: names[group],
      key: "name",
      fixed: "left",
      width: compact ? 108 : 172,
      sorter: true,
      sortOrder: order("name"),
      render: (_, row) =>
        row.overflow ? (
          <Tooltip title={t("settings.observe.other")}>{label(row)}</Tooltip>
        ) : (
          <button
            type="button"
            className={styles.rowName}
            title={label(row)}
            onClick={() => open(row)}
          >
            {label(row)}
          </button>
        ),
    },
    ...(compact
      ? [
          numeric("download_bytes", t("settings.usage.down"), formatBytes),
          numeric("upload_bytes", t("settings.usage.up"), formatBytes),
          numeric("download_bps", down, formatBytesRate),
          numeric("upload_bps", up, formatBytesRate),
          numeric("flows", t("settings.usage.flows")),
          numeric("requests", t("settings.usage.requests")),
        ]
      : [
          numeric("requests", t("settings.usage.requests")),
          numeric("flows", t("settings.usage.flows")),
          numeric("upload_bytes", t("settings.usage.up"), formatBytes),
          numeric("download_bytes", t("settings.usage.down"), formatBytes),
          numeric("upload_bps", up, formatBytesRate),
          numeric("download_bps", down, formatBytesRate),
        ]),
    {
      title: "Network",
      key: "open",
      align: "right",
      width: 134,
      render: (_, row) =>
        row.overflow ? (
          "—"
        ) : (
          <Button type="link" size="small" onClick={() => open(row)}>
            {t("settings.observe.open")} <ArrowRightOutlined />
          </Button>
        ),
    },
  ];
  const total = data?.total;
  const cells = [
    [up, total && formatBytesRate(total.upload_bps), styles.up],
    [down, total && formatBytesRate(total.download_bps), styles.down],
    [t("settings.usage.up"), total && formatBytes(total.upload_bytes)],
    [t("settings.usage.down"), total && formatBytes(total.download_bytes)],
    [t("settings.usage.requests"), total?.requests.toLocaleString()],
    [t("settings.usage.flows"), total?.flows.toLocaleString()],
  ];
  return (
    <div ref={panel} data-testid="usage-panel">
      <div className={styles.bar}>
        <div className={styles.meta}>
          {t("settings.usage.total")} ·{" "}
          {t("settings.observe.window", { seconds: data?.window_seconds ?? 3 })}
        </div>
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          {newest
            ? `${t("settings.observe.latest")} ${new Date(newest).toLocaleTimeString()}`
            : !failure
              ? t("settings.observe.loading")
              : ""}
        </Typography.Text>
      </div>
      {failure && (
        <Alert
          data-testid="usage-failure"
          type="warning"
          showIcon
          message={t(
            failure === "denied"
              ? "settings.observe.noAccess"
              : data
                ? "settings.observe.offline"
                : "settings.observe.unavailable",
          )}
        />
      )}
      <div className={styles.stats} data-testid="usage-totals">
        {cells.map(([key, value, cls]) => {
          const [digits, unit] = value?.split(" ") ?? ["—"];
          return (
            <div key={key}>
              <small>{key}</small>
              <strong className={cls}>
                {digits}
                {unit && <span> {unit}</span>}
              </strong>
            </div>
          );
        })}
      </div>
      {newest && (
        <>
          <Space size={18} wrap className={styles.meta}>
            <span className={styles.down}>━ {down}</span>
            <span className={styles.up}>━ {up}</span>
            <span>{t("settings.observe.trend")}</span>
          </Space>
          <ReactECharts
            style={{ height: 155 }}
            option={chart}
            notMerge={true}
          />
        </>
      )}
      <div className={styles.tools}>
        <Segmented<Dimension>
          options={dimensions.map((value) => ({ value, label: names[value] }))}
          value={group}
          onChange={(group) => update({ group, filter: "" })}
        />
        <Input
          allowClear
          style={{ width: 230, maxWidth: "100%" }}
          size="small"
          prefix={<SearchOutlined />}
          value={filter}
          onChange={(e) => update({ filter: e.target.value })}
          placeholder={t("settings.usage.search")}
        />
      </div>
      <Table<UsageRow>
        className={styles.table}
        rowKey={usageRowKey}
        onRow={(row) =>
          ({
            "data-usage-row-key": usageRowKey(row),
          }) as HTMLAttributes<HTMLElement>
        }
        dataSource={rows}
        columns={columns}
        loading={!data && !failure}
        size="small"
        scroll={{ x: 1056 }}
        sortDirections={["descend", "ascend", "descend"]}
        locale={{
          emptyText: !data
            ? "—"
            : t(
                filter.trim()
                  ? "settings.observe.noMatches"
                  : "settings.observe.empty",
              ),
        }}
        pagination={{
          current: Math.min(page, Math.max(1, Math.ceil(rows.length / limit))),
          pageSize: limit,
          showSizeChanger: true,
          hideOnSinglePage: true,
        }}
        onChange={(pagination, _, sorter, extra) => {
          const s = Array.isArray(sorter) ? sorter[0] : sorter;
          if (extra.action === "sort")
            update({
              sort: s.columnKey as SortKey,
              reverse: s.order === "descend",
            });
          else
            update({
              page: pagination.current ?? 1,
              limit: pagination.pageSize ?? 10,
            });
        }}
      />
      <div className={styles.note}>{t("settings.observe.recordLimit")}</div>
    </div>
  );
}
