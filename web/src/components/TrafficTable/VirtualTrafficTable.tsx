"use no memo";

import {
  useRef,
  useEffect,
  useCallback,
  useState,
  memo,
  useMemo,
  type CSSProperties,
} from "react";
import { useVirtualizer } from "@tanstack/react-virtual";
import { Tag, Tooltip, Badge, theme } from "antd";
import {
  ThunderboltOutlined,
  ArrowDownOutlined,
  ArrowUpOutlined,
} from "@ant-design/icons";
import type { TrafficSummary } from "../../types";
import type { TrafficScrollAnchor } from "../../stores/trafficStoreTypes";
import {
  formatDurationCompact,
  formatDurationDetailed,
  getEffectiveDurationMs,
  isLiveStreamingTraffic,
} from "../../utils/duration";
import { formatTimestamp } from "../../utils/datetime";
import { useLiveNow } from "../../hooks/useLiveNow";
import AppIcon from "../AppIcon";
import { formatSize } from "../../stores/trafficRecordModel";
import TrafficContextMenu from "./TrafficContextMenu";
import { useI18n, type TFunction } from "../../i18n";
import { useTrafficColumnStore } from "../../stores/useTrafficColumnStore";
import {
  cellAlignment,
  columnLayout,
  embeddedColumns,
  type ColumnKey,
  type TrafficColumn,
} from "./trafficColumns";
import TrafficTableHeader, { type WidthPreview } from "./TrafficTableHeader";

const ellipsisStyle: CSSProperties = {
  overflow: "hidden",
  textOverflow: "ellipsis",
  whiteSpace: "nowrap",
  display: "block",
  maxWidth: "100%",
};

type SetSelectedIds = (ids: string[] | ((prev: string[]) => string[])) => void;

interface VirtualTrafficTableProps {
  data: TrafficSummary[];
  onOpenColumnSettings?: () => void;
  breakpointPhases?: Map<string, "request" | "response">;
  onSelect?: (record: TrafficSummary) => void;
  onDoubleClick?: (record: TrafficSummary) => void;
  selectedId?: string;
  selectedIds?: string[];
  onSelectedIdsChange?: SetSelectedIds;
  onLoadOlder?: () => void;
  hasOlder?: boolean;
  onLoadNewer?: () => void;
  hasNewer?: boolean;
  loadingMore?: boolean;
  autoScroll?: boolean;
  onScrollPositionChange?: (isAtBottom: boolean) => void;
  newRecordsCount?: number;
  onScrollToBottom?: () => void;
  onKeyboardNavigate?: (record: TrafficSummary) => void;
  initialScrollTop?: number;
  onScrollTopChange?: (scrollTop: number) => void;
  initialScrollAnchor?: TrafficScrollAnchor | null;
  onScrollAnchorChange?: (anchor: TrafficScrollAnchor | null) => void;
}

const ROW_HEIGHT = 36;
const SCROLL_THRESHOLD = 50;

export interface ResolveRestoredScrollInput {
  data: ReadonlyArray<Pick<TrafficSummary, "id">>;
  rowHeight: number;
  headerHeight: number;
  anchor?: TrafficScrollAnchor | null;
  selectedId?: string;
  autoScroll?: boolean;
  fallbackScrollTop: number;
  maxScrollTop?: number;
}

export interface ResolvedRestoredScroll {
  scrollTop: number;
  anchor: { id: string; offset: number } | null;
}

export function resolveRestoredScrollTop({
  data,
  rowHeight,
  headerHeight,
  anchor,
  selectedId,
  autoScroll = true,
  fallbackScrollTop,
  maxScrollTop,
}: ResolveRestoredScrollInput): ResolvedRestoredScroll | null {
  const clampTop = (value: number) => {
    const nonNegative = Math.max(0, value);
    if (typeof maxScrollTop === "number" && Number.isFinite(maxScrollTop)) {
      return Math.min(nonNegative, Math.max(0, maxScrollTop));
    }
    return nonNegative;
  };

  if (anchor?.id) {
    const anchorIndex = data.findIndex((record) => record.id === anchor.id);
    if (anchorIndex >= 0) {
      return {
        scrollTop: clampTop(headerHeight + anchorIndex * rowHeight + anchor.offset),
        anchor: { id: anchor.id, offset: anchor.offset },
      };
    }
  }

  if (selectedId && (!autoScroll || anchor != null || fallbackScrollTop > 0)) {
    const selectedIndex = data.findIndex((record) => record.id === selectedId);
    if (selectedIndex >= 0) {
      return {
        scrollTop: clampTop(headerHeight + selectedIndex * rowHeight),
        anchor: { id: selectedId, offset: 0 },
      };
    }
  }

  if (fallbackScrollTop > 0) {
    return {
      scrollTop: clampTop(fallbackScrollTop),
      anchor: null,
    };
  }

  return null;
}

const DEFAULT_STATUS_DOT_COLOR = "#d9d9d9";

const formatSequence = (seq: number): string => {
  const raw = seq.toString();
  const trimmed = raw.length > 5 ? raw.slice(-5) : raw;
  return trimmed.padStart(5, "0");
};

type RenderCell = (
  record: TrafficSummary,
  textSecondary: string,
  rowIndex: number,
  breakpointPhase: "request" | "response" | undefined,
  t: TFunction,
) => React.ReactNode;

function transferSize(bytes?: number) {
  if (bytes === undefined) return "-";
  return (
    <span
      title={String(bytes) + " B"}
      style={{ fontVariantNumeric: "tabular-nums" }}
    >
      {bytes === 0 ? "0 B" : formatSize(bytes)}
    </span>
  );
}

const renderers: Record<Exclude<ColumnKey, "duration_ms">, RenderCell> = {
  sequence: (record, textSecondary, rowIndex) => {
    const displaySequence = record.sequence ?? rowIndex + 1;
    return (
      <span
        style={{ fontSize: 11, fontFamily: "monospace", color: textSecondary }}
      >
        {formatSequence(displaySequence)}
      </span>
    );
  },
  status_dot: (record, _textSecondary, _rowIndex, breakpointPhase, t) => (
    <Tooltip
      title={
        breakpointPhase === "request"
          ? t("traffic.table.breakpointPausedRequest")
          : breakpointPhase === "response"
            ? t("traffic.table.breakpointPausedResponse")
            : record.vpn
              ? t(
                  record.socket_status?.is_open
                    ? "traffic.table.flowOpen"
                    : "traffic.table.flowClosed",
                )
              : record.status === 0
                ? t("traffic.table.pending")
                : t("traffic.table.statusTooltip", { status: record.status })
      }
    >
      <div
        data-testid={
          breakpointPhase
            ? `breakpoint-${breakpointPhase}-indicator`
            : undefined
        }
        style={{
          width: breakpointPhase ? 22 : 8,
          height: breakpointPhase ? 18 : 8,
          borderRadius: breakpointPhase ? 4 : "50%",
          fontSize: 9,
          fontWeight: 600,
          lineHeight: "18px",
          textAlign: "center",
          color: "inherit",
          backgroundColor: breakpointPhase
            ? "transparent"
            : record._statusDotColor || DEFAULT_STATUS_DOT_COLOR,
          boxShadow: breakpointPhase
            ? `inset 0 0 0 1px ${_textSecondary}`
            : undefined,
        }}
      >
        {breakpointPhase === "request"
          ? t("traffic.table.reqShort")
          : breakpointPhase === "response"
            ? t("traffic.table.resShort")
            : null}
      </div>
    </Tooltip>
  ),
  protocol: (record) => (
    <Tag
      color={record.is_h3 ? "purple" : "default"}
      style={{ margin: 0, fontSize: 11 }}
    >
      {record._displayProtocol || record.protocol || "-"}
    </Tag>
  ),
  method: (record) => (
    <Tag
      color={record._methodColor || "default"}
      style={{ margin: 0, fontSize: 11 }}
    >
      {record.method}
    </Tag>
  ),
  status: (record, textSecondary, _index, _phase, t) =>
    record.vpn ? (
      <span style={{ fontSize: 11, color: textSecondary }}>
        {t(
          record.socket_status?.is_open
            ? "traffic.table.flowOpen"
            : "traffic.table.flowClosed",
        )}
      </span>
    ) : record.status > 0 ? (
      <Tag
        color={record._statusColor || "default"}
        style={{ margin: 0, fontSize: 11 }}
      >
        {record.status}
      </Tag>
    ) : (
      <span style={{ color: textSecondary }}>-</span>
    ),
  client: (record, textSecondary) => (
    <div
      style={{
        display: "flex",
        alignItems: "center",
        gap: 4,
        overflow: "hidden",
      }}
      title={record._clientTooltip || record.client_ip || "-"}
    >
      {record.client_app && (
        <AppIcon
          appName={record.client_app}
          size={16}
          style={{ flexShrink: 0 }}
        />
      )}
      <span
        style={{
          ...ellipsisStyle,
          fontSize: 11,
          lineHeight: "16px",
          color: textSecondary,
        }}
      >
        {record._clientDisplay || record.client_app || record.client_ip || "-"}
      </span>
    </div>
  ),
  upload_bytes: (record) => transferSize(record.upload_bytes),
  download_bytes: (record) => transferSize(record.download_bytes),
  device_name: (record, textSecondary, _index, _phase, t) => (
    <span
      style={{ ...ellipsisStyle, fontSize: 12, color: textSecondary }}
      title={record.vpn?.device_name ?? undefined}
    >
      {record.vpn
        ? (record.vpn.device_name ?? t("settings.usage.unbound"))
        : "-"}
    </span>
  ),
  account_name: (record, textSecondary) =>
    record.account_name ? (
      <Tag
        color="blue"
        style={{ margin: 0, fontSize: 11, maxWidth: "100%" }}
        title={record.account_name}
      >
        <span style={ellipsisStyle}>{record.account_name}</span>
      </Tag>
    ) : (
      <span style={{ color: textSecondary }}>-</span>
    ),
  listener_port: (record, textSecondary) =>
    record.listener_port ? (
      <Tag style={{ margin: 0, fontSize: 11 }}>{record.listener_port}</Tag>
    ) : (
      <span style={{ color: textSecondary }}>-</span>
    ),
  rules: (record, textSecondary, _rowIndex, _breakpointPhase, t) =>
    record.has_rule_hit ? (
      <Tooltip
        title={
          <div>
            <div>
              {t("traffic.table.rulesMatched", {
                count: record.matched_rule_count,
              })}
            </div>
            {record.matched_protocols.length > 0 && (
              <div style={{ marginTop: 4 }}>
                {record.matched_protocols.join(", ")}
              </div>
            )}
          </div>
        }
      >
        <Badge count={record.matched_rule_count} size="small" color="blue">
          <ThunderboltOutlined style={{ fontSize: 14, color: "#1890ff" }} />
        </Badge>
      </Tooltip>
    ) : (
      <span style={{ color: textSecondary }}>-</span>
    ),
  host: (record, textSecondary) => (
    <span
      style={{ ...ellipsisStyle, fontSize: 12, color: textSecondary }}
      title={record.host}
    >
      {record.host}
    </span>
  ),
  path: (record, textSecondary) => (
    <span
      style={{ ...ellipsisStyle, fontSize: 12, color: textSecondary }}
      title={record.path}
    >
      {record.path}
    </span>
  ),
  content_type: (record, textSecondary) => (
    <span style={{ fontSize: 11, color: textSecondary }}>
      {record._contentTypeShort || "-"}
    </span>
  ),
  response_size: (record, textSecondary) => (
    <span style={{ fontSize: 11, color: textSecondary }}>
      {record._displaySize || "-"}
    </span>
  ),
  start_time: (record, textSecondary) => {
    const time = formatTimestamp(record.timestamp);
    return (
      <span
        style={{ fontSize: 11, fontFamily: "monospace", color: textSecondary }}
        title={time}
      >
        {time}
      </span>
    );
  },
  end_time: (record, textSecondary) => {
    const time =
      record.duration_ms > 0 && !isLiveStreamingTraffic(record)
        ? formatTimestamp(record.timestamp + record.duration_ms)
        : "-";
    return (
      <span
        style={{ fontSize: 11, fontFamily: "monospace", color: textSecondary }}
        title={time}
      >
        {time}
      </span>
    );
  },
};

const baseRowStyle: CSSProperties = {
  display: "grid",
  gridTemplateColumns: "var(--traffic-grid)",
  alignItems: "center",
  height: ROW_HEIGHT,
  maxHeight: ROW_HEIGHT,
  minHeight: ROW_HEIGHT,
  boxSizing: "border-box",
  cursor: "pointer",
  position: "absolute",
  top: 0,
  left: 0,
  width: "100%",
  willChange: "transform",
  contain: "layout style",
};

const baseCellStyle: CSSProperties = {
  padding: "0 8px",
  overflow: "hidden",
  textOverflow: "ellipsis",
  whiteSpace: "nowrap",
  display: "flex",
  alignItems: "center",
  height: "100%",
  maxHeight: ROW_HEIGHT,
  lineHeight: `${ROW_HEIGHT - 2}px`,
  contain: "layout style paint",
};

interface TableRowProps {
  columns: TrafficColumn[];
  record: TrafficSummary;
  breakpointPhase?: "request" | "response";
  liveNow: number;
  isSelected: boolean;
  isMultiSelected: boolean;
  isImported: boolean;
  translateY: number;
  rowIndex: number;
  borderColor: string;
  selectedBg: string;
  multiSelectedBg: string;
  importedBg: string;
  breakpointBg: string;
  selectionAccent: string;
  evenBg: string;
  oddBg: string;
  textSecondary: string;
  onRowClick: (e: React.MouseEvent) => void;
  onRowDoubleClick: () => void;
  onRowContextMenu: (e: React.MouseEvent) => void;
}

export const areTrafficRowPropsEqual = (
  prev: TableRowProps,
  next: TableRowProps,
): boolean => {
  if (prev.columns !== next.columns) return false;
  if (prev.isSelected !== next.isSelected) return false;
  if (prev.isMultiSelected !== next.isMultiSelected) return false;
  if (prev.isImported !== next.isImported) return false;
  if (prev.translateY !== next.translateY) return false;
  if (prev.rowIndex !== next.rowIndex) return false;
  if (prev.liveNow !== next.liveNow) return false;
  if (prev.breakpointPhase !== next.breakpointPhase) return false;
  if (prev.borderColor !== next.borderColor) return false;
  if (prev.selectedBg !== next.selectedBg) return false;
  if (prev.multiSelectedBg !== next.multiSelectedBg) return false;
  if (prev.importedBg !== next.importedBg) return false;
  if (prev.breakpointBg !== next.breakpointBg) return false;
  if (prev.selectionAccent !== next.selectionAccent) return false;
  if (prev.evenBg !== next.evenBg) return false;
  if (prev.oddBg !== next.oddBg) return false;
  if (prev.textSecondary !== next.textSecondary) return false;

  const prevRecord = prev.record;
  const nextRecord = next.record;
  if (prevRecord.id !== nextRecord.id) return false;
  if (prevRecord.sequence !== nextRecord.sequence) return false;
  if (prevRecord.method !== nextRecord.method) return false;
  if (prevRecord.protocol !== nextRecord.protocol) return false;
  if (prevRecord.status !== nextRecord.status) return false;
  if (prevRecord.client_ip !== nextRecord.client_ip) return false;
  if (prevRecord.client_app !== nextRecord.client_app) return false;
  if (prevRecord.account_name !== nextRecord.account_name) return false;
  if (prevRecord.vpn?.device_name !== nextRecord.vpn?.device_name) return false;
  if (
    prevRecord.upload_bytes !== nextRecord.upload_bytes ||
    prevRecord.download_bytes !== nextRecord.download_bytes
  )
    return false;
  if (prevRecord.socket_status?.is_open !== nextRecord.socket_status?.is_open)
    return false;
  if (prevRecord.host !== nextRecord.host) return false;
  if (prevRecord.path !== nextRecord.path) return false;
  if (prevRecord.request_size !== nextRecord.request_size) return false;
  if (prevRecord.duration_ms !== nextRecord.duration_ms) return false;
  if (prevRecord.listener_port !== nextRecord.listener_port) return false;
  if (prevRecord.response_size !== nextRecord.response_size) return false;
  if (prevRecord.frame_count !== nextRecord.frame_count) return false;
  if (prevRecord.content_type !== nextRecord.content_type) return false;
  if (prevRecord.has_rule_hit !== nextRecord.has_rule_hit) return false;
  if (prevRecord.matched_rule_count !== nextRecord.matched_rule_count)
    return false;
  if (
    prevRecord.matched_protocols.join(",") !==
    nextRecord.matched_protocols.join(",")
  )
    return false;
  if (prevRecord.end_time !== nextRecord.end_time) return false;
  if (
    prevRecord.socket_status?.send_bytes !==
    nextRecord.socket_status?.send_bytes
  )
    return false;
  if (
    prevRecord.socket_status?.receive_bytes !==
    nextRecord.socket_status?.receive_bytes
  )
    return false;

  return true;
};

const TableRow = memo(function TableRow({
  columns,
  record,
  breakpointPhase,
  liveNow,
  isSelected,
  isMultiSelected,
  isImported,
  translateY,
  rowIndex,
  borderColor,
  selectedBg,
  multiSelectedBg,
  importedBg,
  breakpointBg,
  selectionAccent,
  evenBg,
  oddBg,
  textSecondary,
  onRowClick,
  onRowDoubleClick,
  onRowContextMenu,
}: TableRowProps) {
  // Subscribes to the locale store, so memoized rows still re-render on language switch.
  const { t } = useI18n();
  const durationMs = getEffectiveDurationMs(record, liveNow);
  const rowStyle: CSSProperties = {
    ...baseRowStyle,
    borderBottom: `1px solid ${borderColor}`,
    transform: `translateY(${translateY}px)`,
    backgroundColor: breakpointPhase
      ? breakpointBg
      : isMultiSelected
        ? multiSelectedBg
        : isSelected
          ? selectedBg
          : isImported
            ? importedBg
            : rowIndex % 2 === 0
              ? evenBg
              : oddBg,
    boxShadow:
      breakpointPhase && (isSelected || isMultiSelected)
        ? `inset 3px 0 ${selectionAccent}`
        : undefined,
  };

  return (
    <div
      data-index={rowIndex}
      data-testid="traffic-row"
      data-record-id={record.id}
      data-sequence={record.sequence}
      data-request-size={record.request_size}
      data-response-size={record.response_size}
      data-frame-count={record.frame_count}
      data-breakpoint-phase={breakpointPhase}
      style={rowStyle}
      onClick={onRowClick}
      onDoubleClick={onRowDoubleClick}
      onContextMenu={onRowContextMenu}
    >
      {columns.map(({ key }) => (
        <div
          key={key}
          data-column-key={key}
          style={{ ...baseCellStyle, justifyContent: cellAlignment(key) }}
        >
          {key === "duration_ms" ? (
            <Tooltip title={formatDurationDetailed(durationMs)}>
              <span
                style={{
                  fontSize: 11,
                  color: durationMs > 1000 ? "#faad14" : textSecondary,
                }}
              >
                {formatDurationCompact(durationMs)}
              </span>
            </Tooltip>
          ) : (
            renderers[key](record, textSecondary, rowIndex, breakpointPhase, t)
          )}
        </div>
      ))}
    </div>
  );
}, areTrafficRowPropsEqual);

const keyframesStyle = `
  @keyframes slideUp {
    from {
      opacity: 0;
      transform: translateX(-50%) translateY(20px);
    }
    to {
      opacity: 1;
      transform: translateX(-50%) translateY(0);
    }
  }
  @keyframes pulse {
    0%, 100% {
      transform: translateX(-50%) scale(1);
    }
    50% {
      transform: translateX(-50%) scale(1.05);
    }
  }
  @keyframes fadeSlideIn {
    from {
      opacity: 0;
      transform: translateY(10px);
    }
    to {
      opacity: 1;
      transform: translateY(0);
    }
  }
  @keyframes fadeSlideInCenter {
    from {
      opacity: 0;
      transform: translateX(-50%) translateY(10px);
    }
    to {
      opacity: 1;
      transform: translateX(-50%) translateY(0);
    }
  }
  @keyframes fadeSlideDownCenter {
    from {
      opacity: 0;
      transform: translateX(-50%) translateY(-10px);
    }
    to {
      opacity: 1;
      transform: translateX(-50%) translateY(0);
    }
  }
`;

export default function VirtualTrafficTable({
  data,
  onOpenColumnSettings,
  breakpointPhases,
  onSelect,
  onDoubleClick,
  selectedId,
  selectedIds = [],
  onSelectedIdsChange,
  onLoadOlder,
  hasOlder,
  onLoadNewer,
  hasNewer,
  loadingMore = false,
  autoScroll = true,
  onScrollPositionChange,
  newRecordsCount = 0,
  onScrollToBottom,
  onKeyboardNavigate,
  initialScrollTop = 0,
  onScrollTopChange,
  initialScrollAnchor = null,
  onScrollAnchorChange,
}: VirtualTrafficTableProps) {
  const { t } = useI18n();
  const { token } = theme.useToken();
  const columns = useTrafficColumnStore((state) =>
    onOpenColumnSettings ? state.columns : embeddedColumns,
  );
  const visibleColumns = useMemo(
    () =>
      columns === embeddedColumns
        ? columns
        : columns.filter((column) => column.visible),
    [columns],
  );
  const [preview, setPreview] = useState<WidthPreview>();
  const layout = useMemo(
    () => columnLayout(visibleColumns, preview),
    [visibleColumns, preview],
  );
  const hasLiveDuration = useMemo(
    () => data.some((record) => isLiveStreamingTraffic(record)),
    [data],
  );
  const liveNow = useLiveNow(hasLiveDuration);
  const parentRef = useRef<HTMLDivElement>(null);
  const containerRef = useRef<HTMLDivElement>(null);
  const prevDataLengthRef = useRef(data.length);
  const isAtBottomRef = useRef(true);
  const [showNewIndicator, setShowNewIndicator] = useState(false);
  const initialScrollRestoredRef = useRef(false);
  const [isAtTop, setIsAtTop] = useState(true);
  const [isAtBottom, setIsAtBottom] = useState(true);
  const lastSelectedIndexRef = useRef<number | null>(null);
  const pendingScrollAnchorRef = useRef<{
    id: string;
    offset: number;
  } | null>(null);
  const currentScrollAnchorRef = useRef<{
    id: string;
    offset: number;
  } | null>(null);
  const previousWindowFirstIdRef = useRef<string | undefined>(data[0]?.id);
  const hasLeftTopRef = useRef(false);
  const loadRequestPendingRef = useRef(false);

  const [contextMenu, setContextMenu] = useState<{
    visible: boolean;
    record: TrafficSummary | null;
    position: { x: number; y: number };
  }>({
    visible: false,
    record: null,
    position: { x: 0, y: 0 },
  });

  const handleContextMenu = useCallback(
    (e: React.MouseEvent, record: TrafficSummary) => {
      e.preventDefault();
      e.stopPropagation();
      if (selectedIds.length > 0 && !selectedIds.includes(record.id)) {
        onSelectedIdsChange?.([]);
      }
      setContextMenu({
        visible: true,
        record,
        position: { x: e.clientX, y: e.clientY },
      });
    },
    [selectedIds, onSelectedIdsChange],
  );

  const handleCloseContextMenu = useCallback(() => {
    setContextMenu((prev) => ({ ...prev, visible: false }));
  }, []);

  const handleRowClick = useCallback(
    (e: React.MouseEvent, record: TrafficSummary, index: number) => {
      const isMeta = e.metaKey || e.ctrlKey;
      const isShift = e.shiftKey;

      if (isMeta) {
        onSelectedIdsChange?.((prev) => {
          let currentSelectedIds = [...prev];
          if (currentSelectedIds.length === 0 && selectedId) {
            currentSelectedIds = [selectedId];
          }
          return currentSelectedIds.includes(record.id)
            ? currentSelectedIds.filter((id) => id !== record.id)
            : [...currentSelectedIds, record.id];
        });
        lastSelectedIndexRef.current = index;
      } else if (isShift && lastSelectedIndexRef.current !== null) {
        const start = Math.min(lastSelectedIndexRef.current, index);
        const end = Math.max(lastSelectedIndexRef.current, index);
        const rangeIds = data.slice(start, end + 1).map((r) => r.id);
        onSelectedIdsChange?.((prev) => {
          let currentSelectedIds = [...prev];
          if (currentSelectedIds.length === 0 && selectedId) {
            currentSelectedIds = [selectedId];
          }
          return Array.from(new Set([...currentSelectedIds, ...rangeIds]));
        });
      } else {
        onSelectedIdsChange?.([]);
        lastSelectedIndexRef.current = index;
        onSelect?.(record);
      }
    },
    [data, selectedId, onSelectedIdsChange, onSelect],
  );

  const selectedRecords =
    selectedIds.length > 0
      ? data.filter((r) => selectedIds.includes(r.id))
      : contextMenu.record
        ? [contextMenu.record]
        : [];

  const rowVirtualizer = useVirtualizer({
    count: data.length,
    getScrollElement: () => parentRef.current,
    estimateSize: () => ROW_HEIGHT,
    overscan: 5,
    getItemKey: (index) => data[index]?.id ?? index,
  });

  const checkIsAtBottom = useCallback(() => {
    if (!parentRef.current) return true;
    const { scrollTop, scrollHeight, clientHeight } = parentRef.current;
    return scrollHeight - scrollTop - clientHeight < SCROLL_THRESHOLD;
  }, []);

  const handleScroll = useCallback(() => {
    if (!parentRef.current) return;

    const { scrollTop, scrollHeight, clientHeight } = parentRef.current;
    onScrollTopChange?.(scrollTop);

    const atTopNow = scrollTop < SCROLL_THRESHOLD;
    const atBottomNow =
      scrollHeight - scrollTop - clientHeight < SCROLL_THRESHOLD;
    const firstVisible = rowVirtualizer.getVirtualItems()[0];
    const visibleRecord = firstVisible ? data[firstVisible.index] : data[0];
    if (visibleRecord) {
      const rowStart = ROW_HEIGHT + (firstVisible?.start ?? 0);
      const nextAnchor = {
        id: visibleRecord.id,
        offset: scrollTop - rowStart,
      };
      currentScrollAnchorRef.current = nextAnchor;
      onScrollAnchorChange?.({
        ...nextAnchor,
        scrollTop,
      });
    }

    setIsAtTop(atTopNow);
    setIsAtBottom(atBottomNow);
    if (!atTopNow) {
      hasLeftTopRef.current = true;
    }

    if (isAtBottomRef.current !== atBottomNow) {
      isAtBottomRef.current = atBottomNow;
      onScrollPositionChange?.(atBottomNow);

      if (atBottomNow) {
        setShowNewIndicator(false);
      }
    }

    if (
      !loadingMore &&
      !loadRequestPendingRef.current &&
      atTopNow &&
      hasLeftTopRef.current &&
      onLoadOlder &&
      hasOlder
    ) {
      pendingScrollAnchorRef.current = currentScrollAnchorRef.current;
      loadRequestPendingRef.current = true;
      onLoadOlder();
    } else if (
      !loadingMore &&
      !loadRequestPendingRef.current &&
      atBottomNow &&
      onLoadNewer &&
      hasNewer
    ) {
      loadRequestPendingRef.current = true;
      onLoadNewer();
    }
  }, [
    data,
    hasNewer,
    hasOlder,
    loadingMore,
    onLoadNewer,
    onLoadOlder,
    onScrollAnchorChange,
    onScrollPositionChange,
    onScrollTopChange,
    rowVirtualizer,
  ]);

  const dataWindowKey = `${data[0]?.id ?? "empty"}:${data.at(-1)?.id ?? "empty"}:${data.length}`;

  useEffect(() => {
    if (!loadingMore) {
      loadRequestPendingRef.current = false;
    }
  }, [loadingMore]);

  const handleWheel = useCallback(
    (event: React.WheelEvent<HTMLDivElement>) => {
      if (
        event.deltaY >= 0 ||
        !parentRef.current ||
        parentRef.current.scrollTop >= SCROLL_THRESHOLD ||
        loadingMore ||
        loadRequestPendingRef.current ||
        !onLoadOlder ||
        !hasOlder
      ) {
        return;
      }

      const firstVisible = rowVirtualizer.getVirtualItems()[0];
      const anchor = firstVisible ? data[firstVisible.index] : data[0];
      if (anchor) {
        const rowStart = ROW_HEIGHT + (firstVisible?.start ?? 0);
        pendingScrollAnchorRef.current = {
          id: anchor.id,
          offset: parentRef.current.scrollTop - rowStart,
        };
      }
      hasLeftTopRef.current = true;
      loadRequestPendingRef.current = true;
      onLoadOlder();
    },
    [data, hasOlder, loadingMore, onLoadOlder, rowVirtualizer],
  );

  useEffect(() => {
    if (
      !initialScrollRestoredRef.current &&
      data.length > 0 &&
      parentRef.current
    ) {
      initialScrollRestoredRef.current = true;
      const maxScrollTop = Math.max(
        0,
        parentRef.current.scrollHeight - parentRef.current.clientHeight,
      );
      const restored = resolveRestoredScrollTop({
        data,
        rowHeight: ROW_HEIGHT,
        headerHeight: ROW_HEIGHT,
        anchor: initialScrollAnchor,
        selectedId,
        autoScroll,
        fallbackScrollTop: initialScrollTop,
        maxScrollTop,
      });
      if (restored) {
        parentRef.current.scrollTop = restored.scrollTop;
        if (restored.anchor) {
          currentScrollAnchorRef.current = restored.anchor;
        }
        isAtBottomRef.current = checkIsAtBottom();
      }
      prevDataLengthRef.current = data.length;
      previousWindowFirstIdRef.current = data[0]?.id;
      return;
    }

    const pendingAnchor = pendingScrollAnchorRef.current;
    if (pendingAnchor && parentRef.current) {
      const anchorIndex = data.findIndex(
        (record) => record.id === pendingAnchor.id,
      );
      pendingScrollAnchorRef.current = null;
      if (anchorIndex >= 0) {
        parentRef.current.scrollTop =
          ROW_HEIGHT + anchorIndex * ROW_HEIGHT + pendingAnchor.offset;
        prevDataLengthRef.current = data.length;
        previousWindowFirstIdRef.current = data[0]?.id;
        return;
      }
    }

    const windowFirstChanged = previousWindowFirstIdRef.current !== data[0]?.id;
    const currentAnchor = currentScrollAnchorRef.current;
    previousWindowFirstIdRef.current = data[0]?.id;
    if (
      windowFirstChanged &&
      !isAtBottomRef.current &&
      currentAnchor &&
      parentRef.current
    ) {
      const anchorIndex = data.findIndex(
        (record) => record.id === currentAnchor.id,
      );
      if (anchorIndex >= 0) {
        parentRef.current.scrollTop =
          ROW_HEIGHT + anchorIndex * ROW_HEIGHT + currentAnchor.offset;
        prevDataLengthRef.current = data.length;
        return;
      }
    }

    const prevLength = prevDataLengthRef.current;
    const currLength = data.length;

    if (currLength > prevLength && prevLength > 0) {
      if (autoScroll && isAtBottomRef.current) {
        rowVirtualizer.scrollToIndex(currLength - 1, {
          align: "end",
          behavior: "auto",
        });
      } else if (!isAtBottomRef.current) {
        setShowNewIndicator(true);
      }
    }

    prevDataLengthRef.current = currLength;
  }, [
    data,
    dataWindowKey,
    autoScroll,
    rowVirtualizer,
    initialScrollAnchor,
    initialScrollTop,
    selectedId,
    checkIsAtBottom,
  ]);

  useEffect(() => {
    const scrollElement = parentRef.current;
    if (!scrollElement || typeof ResizeObserver === "undefined") {
      return;
    }
    let previousHeight = scrollElement.clientHeight;
    const observer = new ResizeObserver(() => {
      const currentHeight = scrollElement.clientHeight;
      if (Math.abs(currentHeight - previousHeight) < 1) {
        return;
      }
      previousHeight = currentHeight;
      if (isAtBottomRef.current || !currentScrollAnchorRef.current) {
        return;
      }
      const anchor = currentScrollAnchorRef.current;
      const anchorIndex = data.findIndex((record) => record.id === anchor.id);
      if (anchorIndex >= 0) {
        const maxScrollTop = Math.max(
          0,
          scrollElement.scrollHeight - scrollElement.clientHeight,
        );
        scrollElement.scrollTop = Math.max(
          0,
          Math.min(
            ROW_HEIGHT + anchorIndex * ROW_HEIGHT + anchor.offset,
            maxScrollTop,
          ),
        );
      }
    });
    observer.observe(scrollElement);
    return () => observer.disconnect();
  }, [data]);

  useEffect(() => {
    if (data.length === 0) {
      prevDataLengthRef.current = 0;
      isAtBottomRef.current = true;
      setShowNewIndicator(false);
    }
  }, [data.length]);

  useEffect(() => {
    if (newRecordsCount > 0 && !isAtBottomRef.current) {
      setShowNewIndicator(true);
    } else if (newRecordsCount === 0 || isAtBottomRef.current) {
      setShowNewIndicator(false);
    }
  }, [newRecordsCount]);

  const handleScrollToBottomClick = useCallback(() => {
    rowVirtualizer.scrollToIndex(data.length - 1, {
      align: "end",
      behavior: "smooth",
    });
    setShowNewIndicator(false);
    onScrollToBottom?.();
  }, [rowVirtualizer, data.length, onScrollToBottom]);

  const handleScrollToTopClick = useCallback(() => {
    rowVirtualizer.scrollToIndex(0, {
      align: "start",
      behavior: "smooth",
    });
  }, [rowVirtualizer]);

  const scrollToRow = useCallback(
    (index: number, smooth: boolean = true) => {
      if (!parentRef.current) return;

      const scrollTop = parentRef.current.scrollTop;
      const clientHeight = parentRef.current.clientHeight;
      const headerHeight = ROW_HEIGHT;
      const rowTop = index * ROW_HEIGHT + headerHeight;
      const rowBottom = rowTop + ROW_HEIGHT;
      const visibleTop = scrollTop + headerHeight;
      const visibleBottom = scrollTop + clientHeight;

      const behavior = smooth ? "smooth" : "auto";
      if (rowTop < visibleTop) {
        rowVirtualizer.scrollToIndex(index, { align: "start", behavior });
      } else if (rowBottom > visibleBottom) {
        rowVirtualizer.scrollToIndex(index, { align: "end", behavior });
      }
    },
    [rowVirtualizer],
  );

  const handleKeyDown = useCallback(
    (e: KeyboardEvent) => {
      if (data.length === 0) return;
      if (e.key !== "ArrowUp" && e.key !== "ArrowDown") return;

      e.preventDefault();

      const currentIndex = selectedId
        ? data.findIndex((r) => r.id === selectedId)
        : -1;

      let nextIndex: number;

      if (e.key === "ArrowDown") {
        if (currentIndex === -1 || currentIndex >= data.length - 1) {
          nextIndex = 0;
        } else {
          nextIndex = currentIndex + 1;
        }
      } else {
        if (currentIndex === -1 || currentIndex <= 0) {
          nextIndex = data.length - 1;
        } else {
          nextIndex = currentIndex - 1;
        }
      }

      const nextRecord = data[nextIndex];
      if (nextRecord) {
        onSelect?.(nextRecord);
        onKeyboardNavigate?.(nextRecord);
        scrollToRow(nextIndex);
      }
    },
    [data, selectedId, onSelect, onKeyboardNavigate, scrollToRow],
  );

  useEffect(() => {
    const container = containerRef.current;
    if (!container) return;

    container.addEventListener("keydown", handleKeyDown);
    return () => {
      container.removeEventListener("keydown", handleKeyDown);
    };
  }, [handleKeyDown]);

  const styles = useMemo(
    () => ({
      container: {
        display: "flex",
        flexDirection: "column" as const,
        height: "100%",
        width: "100%",
        overflow: "hidden",
        position: "relative" as const,
        backgroundColor: token.colorBgContainer,
        outline: "none",
      },
      scrollContainer: {
        flex: 1,
        overflow: "auto",
        position: "relative" as const,
        minWidth: 0,
        backgroundColor: token.colorBgContainer,
      },
      tableInner: {
        display: "flex",
        flexDirection: "column" as const,
        height: "fit-content",
        minHeight: "100%",
        backgroundColor: token.colorBgContainer,
      },
      virtualList: {
        width: "100%",
        position: "relative" as const,
        willChange: "transform",
        contain: "strict",
        backgroundColor: token.colorBgContainer,
      },
      emptyState: {
        display: "flex",
        alignItems: "center",
        justifyContent: "center",
        height: "100%",
        color: token.colorTextSecondary,
      },
      newRecordsIndicator: {
        position: "absolute" as const,
        bottom: 16,
        left: "50%",
        transform: "translateX(-50%)",
        display: "flex",
        alignItems: "center",
        gap: 8,
        padding: "8px 16px",
        backgroundColor: token.colorPrimary,
        color: "#fff",
        borderRadius: 20,
        cursor: "pointer",
        boxShadow: "0 2px 8px rgba(0, 0, 0, 0.15)",
        zIndex: 100,
        animation: "slideUp 0.3s ease-out",
        transition: "transform 0.2s, box-shadow 0.2s",
      },
      scrollButton: {
        position: "absolute" as const,
        display: "flex",
        alignItems: "center",
        justifyContent: "center",
        width: 36,
        height: 36,
        backgroundColor: token.colorBgElevated,
        color: token.colorTextSecondary,
        borderRadius: "50%",
        cursor: "pointer",
        boxShadow: "0 2px 8px rgba(0, 0, 0, 0.08)",
        zIndex: 100,
        border: `1px solid ${token.colorBorderSecondary}`,
        transition:
          "opacity 0.3s ease, transform 0.3s ease, background-color 0.2s",
      },
      scrollToTopButton: {
        top: 52,
        left: "50%",
        transform: "translateX(-50%)",
      },
      scrollToBottomButton: {
        bottom: 16,
        left: "50%",
        transform: "translateX(-50%)",
      },
    }),
    [token],
  );

  const virtualItems = rowVirtualizer.getVirtualItems();

  return (
    <div
      ref={containerRef}
      style={styles.container}
      tabIndex={0}
      data-testid="traffic-table"
      data-loaded-count={data.length}
    >
      <style>{keyframesStyle}</style>
      <div
        ref={parentRef}
        style={styles.scrollContainer}
        onScroll={handleScroll}
        onWheel={handleWheel}
        data-testid="traffic-table-scroll"
      >
        <div
          style={
            {
              ...styles.tableInner,
              minWidth: layout.minWidth,
              "--traffic-grid": layout.gridTemplateColumns,
              "--traffic-row-height": `${ROW_HEIGHT}px`,
            } as CSSProperties
          }
        >
          <TrafficTableHeader
            columns={visibleColumns}
            count={data.length}
            openSettings={onOpenColumnSettings}
            onPreview={setPreview}
          />

          {data.length === 0 ? (
            <div style={styles.emptyState} data-testid="traffic-empty">
              {t("traffic.table.noTrafficData")}
            </div>
          ) : (
            <div
              style={{
                ...styles.virtualList,
                height: `${rowVirtualizer.getTotalSize()}px`,
              }}
            >
              {virtualItems.map((virtualRow) => {
                const record = data[virtualRow.index];
                if (!record) return null;
                return (
                  <TableRow
                    key={virtualRow.key}
                    columns={visibleColumns}
                    record={record}
                    breakpointPhase={breakpointPhases?.get(record.id)}
                    liveNow={liveNow}
                    isSelected={record.id === selectedId}
                    isMultiSelected={selectedIds.includes(record.id)}
                    isImported={
                      record.id.startsWith("OUT-") ||
                      record.client_app === "Bifrost Import"
                    }
                    translateY={virtualRow.start}
                    rowIndex={virtualRow.index}
                    borderColor={token.colorBorderSecondary}
                    selectedBg={token.colorPrimaryBg}
                    multiSelectedBg={token.colorInfoBg}
                    importedBg={token.colorWarningBg}
                    breakpointBg={token.colorWarningBg}
                    selectionAccent={token.colorPrimary}
                    evenBg={token.colorBgContainer}
                    oddBg={token.colorFillQuaternary}
                    textSecondary={token.colorTextSecondary}
                    onRowClick={(e) =>
                      handleRowClick(e, record, virtualRow.index)
                    }
                    onRowDoubleClick={() => onDoubleClick?.(record)}
                    onRowContextMenu={(e) => handleContextMenu(e, record)}
                  />
                );
              })}
            </div>
          )}
        </div>
      </div>

      {!isAtTop && data.length > 0 && (
        <div
          style={{
            ...styles.scrollButton,
            ...styles.scrollToTopButton,
            animation: "fadeSlideDownCenter 0.3s ease-out",
          }}
          data-testid="traffic-scroll-top"
          onClick={handleScrollToTopClick}
        >
          <ArrowUpOutlined style={{ fontSize: 14 }} />
        </div>
      )}

      {showNewIndicator && newRecordsCount > 0 ? (
        <div
          style={{
            ...styles.newRecordsIndicator,
            animation: "slideUp 0.3s ease-out, pulse 2s ease-in-out infinite",
          }}
          data-testid="traffic-new-indicator"
          onClick={handleScrollToBottomClick}
        >
          <Badge
            count={newRecordsCount}
            size="small"
            style={{ backgroundColor: "#fff", color: token.colorPrimary }}
          >
            <span style={{ color: "#fff", fontSize: 13 }}>
              {t("traffic.table.newTraffic")}
            </span>
          </Badge>
          <ArrowDownOutlined style={{ fontSize: 14 }} />
        </div>
      ) : !isAtBottom && data.length > 0 ? (
        <div
          style={{
            ...styles.scrollButton,
            ...styles.scrollToBottomButton,
            animation: "fadeSlideInCenter 0.3s ease-out",
          }}
          data-testid="traffic-scroll-bottom"
          onClick={handleScrollToBottomClick}
        >
          <ArrowDownOutlined style={{ fontSize: 14 }} />
        </div>
      ) : null}

      <TrafficContextMenu
        record={contextMenu.record}
        visible={contextMenu.visible}
        position={contextMenu.position}
        onClose={handleCloseContextMenu}
        selectedRecords={selectedRecords}
      />
    </div>
  );
}
