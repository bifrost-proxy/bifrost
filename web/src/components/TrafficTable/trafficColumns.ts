import type { TranslationKey } from "../../i18n";

interface ColumnDefinition {
  label: TranslationKey;
  width: number | "auto";
  align?: "center" | "right";
}

export const columnDefinitions = {
  sequence: { label: "traffic.columns.sequence", width: 50, align: "right" },
  status_dot: {
    label: "traffic.columns.indicator",
    width: 24,
    align: "center",
  },
  protocol: { label: "traffic.column.protocol", width: 70 },
  method: { label: "traffic.column.method", width: 70 },
  status: { label: "traffic.column.status", width: 55, align: "center" },
  client: { label: "traffic.column.client", width: 140 },
  account_name: { label: "traffic.column.account", width: 100 },
  device_name: { label: "traffic.column.device", width: 112 },
  listener_port: { label: "traffic.column.port", width: 70, align: "center" },
  rules: { label: "traffic.column.rules", width: 60, align: "center" },
  host: { label: "traffic.column.host", width: 160 },
  upload_bytes: { label: "traffic.column.upload", width: 80 },
  download_bytes: { label: "traffic.column.download", width: 80 },
  path: { label: "traffic.column.path", width: "auto" },
  content_type: { label: "traffic.column.type", width: 80 },
  response_size: { label: "traffic.column.size", width: 65, align: "right" },
  duration_ms: { label: "traffic.column.time", width: 55, align: "right" },
  start_time: { label: "traffic.column.startTime", width: 160 },
  end_time: { label: "traffic.column.endTime", width: 160 },
} satisfies Record<string, ColumnDefinition>;

export type ColumnKey = keyof typeof columnDefinitions;

export interface TrafficColumn {
  key: ColumnKey;
  visible: boolean;
  width?: number;
}

export const defaultColumns: TrafficColumn[] = (
  Object.keys(columnDefinitions) as ColumnKey[]
).map((key) => ({ key, visible: true }));

export const maxColumnWidth = 4096;
export const minColumnWidth = (key: ColumnKey) =>
  key === "status_dot" ? 24 : 48;

export function clampWidth(key: ColumnKey, width: number) {
  return Math.max(
    minColumnWidth(key),
    Math.min(maxColumnWidth, Math.round(width)),
  );
}

export function normalizeColumns(value: unknown): TrafficColumn[] {
  if (!Array.isArray(value)) return defaultColumns;
  const remaining = new Map(
    defaultColumns.map((column) => [column.key, column]),
  );
  const result: TrafficColumn[] = [];
  for (const entry of value) {
    if (!entry || typeof entry !== "object") continue;
    const column = remaining.get(entry.key);
    if (!column) continue;
    remaining.delete(column.key);
    const item = { ...column, visible: entry.visible !== false };
    if (Number.isFinite(entry.width) && entry.width > 0) {
      item.width = clampWidth(column.key, entry.width);
    }
    result.push(item);
  }
  result.push(...remaining.values());
  return result.some((column) => column.visible) ? result : defaultColumns;
}

export function moveColumn(
  columns: TrafficColumn[],
  source: ColumnKey,
  target: ColumnKey,
  after: boolean,
) {
  if (source === target) return columns;
  const item = columns.find((column) => column.key === source);
  const rest = columns.filter((column) => column.key !== source);
  const targetIndex = rest.findIndex((column) => column.key === target);
  if (!item || targetIndex < 0) return columns;
  rest.splice(targetIndex + Number(after), 0, item);
  return rest;
}

// Keep the original DevTools layout and the path track's original share.
export const embeddedColumns = defaultColumns.filter(
  ({ key }) => !["device_name", "upload_bytes", "download_bytes"].includes(key),
);
const fullLayoutPathWidth = 291;

export function columnLayout(
  visible: TrafficColumn[],
  preview?: { key: ColumnKey; width: number },
) {
  let minWidth = 0;
  const template = visible.map(({ key, width }) => {
    const size =
      preview?.key === key
        ? preview.width
        : (width ?? columnDefinitions[key].width);
    if (size === "auto") {
      minWidth +=
        visible.length === defaultColumns.length || visible === embeddedColumns
          ? fullLayoutPathWidth
          : 250;
      return "minmax(250px, 1fr)";
    }
    minWidth += size;
    return `${size}px`;
  });
  return { minWidth, gridTemplateColumns: template.join(" ") };
}

export function cellAlignment(key: ColumnKey) {
  const definition: ColumnDefinition = columnDefinitions[key];
  return definition.align === "center"
    ? "center"
    : definition.align === "right"
      ? "flex-end"
      : "flex-start";
}
