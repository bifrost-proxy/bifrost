import { useMemo, useState, type CSSProperties } from "react";
import { ClearOutlined, CopyOutlined } from "@ant-design/icons";
import { Button, Empty, Segmented, Space, message } from "antd";
import VirtualTrafficTable from "../../../components/TrafficTable/VirtualTrafficTable";
import type { DebugNetworkEvent } from "../../../api/devtools";
import type { TrafficSummary } from "../../../types";
import { filterBySearch } from "./sharedUtils";
import { useI18n, type TFunction } from "../../../i18n";

const METHOD_COLORS: Record<string, string> = {
  GET: "green",
  POST: "blue",
  PUT: "orange",
  DELETE: "red",
  PATCH: "purple",
  OPTIONS: "default",
  HEAD: "cyan",
  CONNECT: "magenta",
};

type NetworkFilterKind = "all" | "fetch" | "js" | "css" | "img" | "errors";

export function NetworkList({
  events,
  searchQuery,
  onOpenTraffic,
  onClear,
}: {
  events: DebugNetworkEvent[];
  searchQuery: string;
  onOpenTraffic?: (event: DebugNetworkEvent) => void;
  onClear?: () => void;
}) {
  const { t } = useI18n();
  const [selectedId, setSelectedId] = useState<string | undefined>();
  const [kindFilter, setKindFilter] = useState<NetworkFilterKind>("all");
  const dedupedEvents = useMemo(() => dedupeNetworkEvents(events), [events]);
  const filteredEvents = useMemo(
    () =>
      filterBySearch(
        dedupedEvents.filter((event) => matchesNetworkKind(event, kindFilter)),
        searchQuery,
        (event) =>
          [
            event.method,
            event.status,
            event.resource_type,
            event.url,
            event.traffic_id,
            event.client_req_id,
            event.error_text,
            event.from_cache ? "from cache" : "",
            ...(event.query_params ?? []).flat(),
            ...(event.request_headers ?? []).flat(),
            ...(event.response_headers ?? []).flat(),
          ].join(" "),
      )
        .slice()
        .reverse(),
    [dedupedEvents, kindFilter, searchQuery],
  );
  const rows = useMemo(
    () =>
      filteredEvents.map((event, index) =>
        networkEventToTrafficSummary(event, index, filteredEvents.length, t),
      ),
    [filteredEvents, t],
  );
  const eventByRowId = useMemo(() => {
    const map = new Map<string, DebugNetworkEvent>();
    rows.forEach((row, index) => {
      const event = filteredEvents[index];
      if (event) map.set(row.id, event);
    });
    return map;
  }, [filteredEvents, rows]);

  const selectedEvent = selectedId ? eventByRowId.get(selectedId) : undefined;

  if (!events.length) return <Empty description={t("devtools.network.noEvents")} />;

  return (
    <div style={shellStyle}>
      <div style={toolbarStyle}>
        <Segmented
          size="small"
          value={kindFilter}
          onChange={(val) => setKindFilter(val as NetworkFilterKind)}
          options={[
            { label: t("devtools.network.filterAll"), value: "all" },
            { label: t("devtools.network.filterFetch"), value: "fetch" },
            { label: "JS", value: "js" },
            { label: "CSS", value: "css" },
            { label: "Img", value: "img" },
            { label: t("devtools.network.filterErrors"), value: "errors" },
          ]}
        />
        <Space size={6}>
          {selectedEvent ? (
            <Button
              size="small"
              icon={<CopyOutlined />}
              data-testid="devtools-network-copy-curl"
              onClick={() => {
                const curl = buildCurlCommand(selectedEvent);
                void navigator.clipboard.writeText(curl).then(() => {
                  void message.success(t("common.copied"));
                });
              }}
            >
              {t("devtools.network.copyCurl")}
            </Button>
          ) : null}
          {onClear ? (
            <Button
              size="small"
              icon={<ClearOutlined />}
              data-testid="devtools-network-clear"
              onClick={onClear}
            >
              {t("devtools.network.clear")}
            </Button>
          ) : null}
        </Space>
      </div>
      <div data-testid="devtools-network-traffic-table" style={{ flex: 1, minHeight: 0 }}>
        <VirtualTrafficTable
          data={rows}
          selectedId={selectedId}
          autoScroll={false}
          onSelect={(record) => {
            setSelectedId(record.id);
            const event = eventByRowId.get(record.id);
            if (event) onOpenTraffic?.(event);
          }}
        />
      </div>
    </div>
  );
}

const shellStyle: CSSProperties = {
  display: "flex",
  flexDirection: "column",
  height: "100%",
  minHeight: 0,
  gap: 6,
};

const toolbarStyle: CSSProperties = {
  display: "flex",
  alignItems: "center",
  justifyContent: "space-between",
  gap: 8,
  flexWrap: "wrap",
  flexShrink: 0,
};

function matchesNetworkKind(event: DebugNetworkEvent, kind: NetworkFilterKind): boolean {
  if (kind === "all") return true;
  const rt = (event.resource_type || "").toLowerCase();
  const status = event.status ?? 0;
  if (kind === "fetch") return rt === "fetch" || rt === "xhr" || rt === "xmlhttprequest";
  if (kind === "js") return rt === "script" || /\.m?js(\?|$)/i.test(event.url);
  if (kind === "css") return rt === "link" || rt === "css" || /\.css(\?|$)/i.test(event.url);
  if (kind === "img") return rt === "img" || rt === "image" || /\.(png|jpe?g|gif|webp|svg|ico)(\?|$)/i.test(event.url);
  if (kind === "errors") return Boolean(event.error_text) || status === 0 || status >= 400;
  return true;
}

function buildCurlCommand(event: DebugNetworkEvent): string {
  const parts = [`curl -X ${shellQuote((event.method || "GET").toUpperCase())}`, shellQuote(event.url)];
  for (const [k, v] of event.request_headers ?? []) {
    parts.push(`-H ${shellQuote(`${k}: ${v}`)}`);
  }
  return parts.join(" ");
}

function shellQuote(value: string): string {
  return `'${value.replace(/'/g, "'\\''")}'`;
}

function dedupeNetworkEvents(events: DebugNetworkEvent[]): DebugNetworkEvent[] {
  return events.filter((event) => {
    if (event.client_req_id || event.local_req_id) return true;
    const eventKey = networkDedupeKey(event.url);
    return !events.some(
      (candidate) =>
        candidate !== event &&
        Boolean(candidate.client_req_id || candidate.local_req_id) &&
        networkDedupeKey(candidate.url) === eventKey,
    );
  });
}

function networkDedupeKey(url: string): string {
  try {
    const parsed = new URL(url, window.location.href);
    parsed.hash = "";
    parsed.searchParams.delete("__bifrost_client_req_id");
    return parsed.href;
  } catch {
    return url.replace(/([?&])__bifrost_client_req_id=[^&#]*&?/g, "$1").replace(/[?&]$/, "");
  }
}

function formatByteSize(bytes: number | null | undefined): string {
  if (bytes == null || !Number.isFinite(bytes) || bytes < 0) return "-";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

function networkEventToTrafficSummary(
  event: DebugNetworkEvent,
  index: number,
  total: number,
  t: TFunction,
): TrafficSummary {
  const parsed = parseUrl(event.url);
  const status = event.status ?? 0;
  const method = (event.method || "GET").toUpperCase();
  const id =
    event.traffic_id ||
    event.client_req_id ||
    event.local_req_id ||
    `devtools-network-${event.at_ms}-${index}`;
  const startDate = new Date(event.at_ms || Date.now());
  const sizeBytes = typeof event.size_bytes === "number" ? event.size_bytes : 0;
  const durationMs = typeof event.duration_ms === "number" ? event.duration_ms : 0;

  return {
    id,
    sequence: total - index,
    timestamp: event.at_ms || Date.now(),
    method,
    url: event.url,
    status,
    content_type: event.error_text ? `${event.resource_type || "Fetch"} (${event.error_text})` : (event.resource_type || null),
    request_size: 0,
    response_size: sizeBytes,
    duration_ms: durationMs,
    host: parsed.host,
    path: parsed.path,
    protocol: parsed.protocol,
    client_ip: "page",
    has_rule_hit: Boolean(event.traffic_id),
    matched_rule_count: event.traffic_id ? 1 : 0,
    matched_protocols: event.traffic_id ? ["traffic"] : [],
    start_time: formatNetworkTime(startDate),
    end_time: null,
    _displayProtocol: parsed.protocol.toUpperCase(),
    _methodColor: METHOD_COLORS[method] || "default",
    _statusColor: getStatusColor(status, Boolean(event.error_text)),
    _statusDotColor: getStatusDotColor(status, Boolean(event.error_text)),
    _displaySize: formatByteSize(event.size_bytes),
    _contentTypeShort: event.error_text ? "ERR" : (event.resource_type || "-"),
    _clientDisplay: t("devtools.network.clientPage"),
    _clientTooltip: event.client_req_id
      ? t("devtools.network.clientRequestTooltip", { id: event.client_req_id })
      : t("devtools.network.capturedFromBridge"),
  };
}

function parseUrl(url: string): { host: string; path: string; protocol: string } {
  try {
    const parsed = new URL(url);
    return {
      host: parsed.host || "-",
      path: `${parsed.pathname || "/"}${parsed.search || ""}`,
      protocol: parsed.protocol.replace(":", "") || "http",
    };
  } catch {
    return {
      host: "-",
      path: url || "-",
      protocol: "http",
    };
  }
}

function formatNetworkTime(date: Date): string {
  const pad = (value: number, size = 2) => String(value).padStart(size, "0");
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}.${pad(date.getMilliseconds(), 3)}`;
}

function getStatusColor(status: number, hasError: boolean): string {
  if (hasError || status >= 500) return "error";
  if (status >= 400) return "warning";
  if (status >= 300) return "processing";
  if (status >= 200) return "success";
  return "default";
}

function getStatusDotColor(status: number, hasError: boolean): string {
  if (hasError) return "#f5222d";
  if (status === 0) return "#d9d9d9";
  if (status >= 100 && status < 200) return "#73d13d";
  if (status >= 200 && status < 300) return "#52c41a";
  if (status >= 300 && status < 400) return "#faad14";
  if (status >= 400 && status < 500) return "#fa8c16";
  if (status >= 500) return "#f5222d";
  return "#d9d9d9";
}
