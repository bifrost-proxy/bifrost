import { memo, useRef, type PointerEvent } from "react";
import { theme } from "antd";
import { useI18n } from "../../i18n";
import { useTrafficColumnStore } from "../../stores/useTrafficColumnStore";
import {
  clampWidth,
  columnDefinitions,
  type ColumnKey,
  type TrafficColumn,
} from "./trafficColumns";
import { useColumnDrag } from "./useColumnDrag";
import "./trafficHeader.css";

export type WidthPreview = { key: ColumnKey; width: number };
type Preview = (value: WidthPreview | undefined) => void;

function ResizeHandle({
  column,
  onPreview,
}: {
  column: ColumnKey;
  onPreview: Preview;
}) {
  const { t } = useI18n();
  const { token } = theme.useToken();
  const start = useRef<{ x: number; width: number } | null>(null);
  const label = t("traffic.columns.resize", {
    column: t(columnDefinitions[column].label),
  });

  function commit(width?: number) {
    const { columns, setColumns } = useTrafficColumnStore.getState();
    setColumns(
      columns.map((item) => (item.key === column ? { ...item, width } : item)),
    );
  }

  function nextWidth(event: PointerEvent<HTMLSpanElement>) {
    const origin = start.current;
    if (!origin || !event.currentTarget.hasPointerCapture(event.pointerId))
      return;
    return clampWidth(column, origin.width + event.clientX - origin.x);
  }

  function cancel() {
    start.current = null;
    onPreview(undefined);
  }

  return (
    <span
      className="traffic-resizer"
      data-testid={`traffic-resize-${column}`}
      role="separator"
      aria-orientation="vertical"
      aria-label={label}
      title={label}
      tabIndex={0}
      style={{ color: token.colorPrimary }}
      onPointerDown={(event) => {
        if (event.button !== 0 || !event.isPrimary) return;
        event.preventDefault();
        event.currentTarget.setPointerCapture(event.pointerId);
        start.current = {
          x: event.clientX,
          width:
            event.currentTarget.parentElement!.getBoundingClientRect().width,
        };
      }}
      onPointerMove={(event) => {
        const width = nextWidth(event);
        if (width !== undefined) onPreview({ key: column, width });
      }}
      onPointerUp={(event) => {
        const width = nextWidth(event);
        if (width !== undefined && event.clientX !== start.current?.x)
          commit(width);
        cancel();
      }}
      onLostPointerCapture={cancel}
      onPointerCancel={cancel}
      onDoubleClick={() => commit()}
      onKeyDown={(event) => {
        if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
        event.preventDefault();
        const width =
          event.currentTarget.parentElement!.getBoundingClientRect().width;
        commit(
          clampWidth(column, width + (event.key === "ArrowLeft" ? -8 : 8)),
        );
      }}
    />
  );
}

export default memo(function TrafficTableHeader({
  columns,
  count,
  openSettings,
  onPreview,
}: {
  columns: TrafficColumn[];
  count: number;
  openSettings?: () => void;
  onPreview: Preview;
}) {
  const { token } = theme.useToken();
  const { t } = useI18n();
  const drag = useColumnDrag("horizontal", token.colorPrimary);
  return (
    <div
      className="traffic-header"
      data-testid="traffic-header"
      style={{
        color: token.colorTextSecondary,
        backgroundColor: token.colorBgContainer,
        borderBottom: `1px solid ${token.colorBorderSecondary}`,
      }}
      onContextMenu={
        openSettings
          ? (event) => {
              event.preventDefault();
              openSettings();
            }
          : undefined
      }
    >
      {columns.map(({ key }) => (
        <div
          key={key}
          data-column-key={key}
          className="traffic-heading"
          {...(openSettings && drag.targetProps(key))}
          style={{ boxShadow: drag.indicator(key) }}
        >
          <div
            className="traffic-heading-label"
            {...(openSettings && drag.sourceProps(key))}
            aria-label={t(columnDefinitions[key].label)}
          >
            {key === "sequence" ? (
              <div className="traffic-sequence">
                <span>#</span>
                <span style={{ color: token.colorTextTertiary }}>
                  {count.toLocaleString()}
                </span>
              </div>
            ) : key !== "status_dot" ? (
              t(columnDefinitions[key].label)
            ) : null}
          </div>
          {openSettings && <ResizeHandle column={key} onPreview={onPreview} />}
        </div>
      ))}
    </div>
  );
});
