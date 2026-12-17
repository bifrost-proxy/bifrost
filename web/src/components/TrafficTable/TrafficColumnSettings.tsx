import { HolderOutlined, TableOutlined } from "@ant-design/icons";
import { Button, Checkbox, Popover, theme } from "antd";
import { useI18n } from "../../i18n";
import { useTrafficColumnStore } from "../../stores/useTrafficColumnStore";
import {
  columnDefinitions,
  defaultColumns,
  moveColumn,
} from "./trafficColumns";
import { useColumnDrag } from "./useColumnDrag";

function ColumnList() {
  const { token } = theme.useToken();
  const { t } = useI18n();
  const { columns, setColumns } = useTrafficColumnStore();
  const drag = useColumnDrag("vertical", token.colorPrimary);
  const visibleCount = columns.filter((column) => column.visible).length;
  return (
    <div data-testid="traffic-column-list" style={{ width: 264 }}>
      <div
        style={{
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
        }}
      >
        <strong>{t("traffic.columns.settings")}</strong>
        <Button
          type="link"
          size="small"
          onClick={() => setColumns(defaultColumns)}
          data-testid="traffic-columns-reset"
        >
          {t("traffic.columns.restore")}
        </Button>
      </div>
      <div
        style={{
          marginBlock: 6,
          fontSize: 12,
          color: token.colorTextSecondary,
        }}
      >
        {t("traffic.columns.hint")}
      </div>
      <div
        style={{
          maxHeight: "min(512px, 60vh)",
          overflowY: "auto",
          overscrollBehavior: "contain",
        }}
      >
        {columns.map(({ key, visible }, index) => {
          const label = t(columnDefinitions[key].label);
          return (
            <div
              key={key}
              data-column-key={key}
              {...drag.targetProps(key)}
              style={{
                display: "flex",
                alignItems: "center",
                minHeight: 32,
                gap: 8,
                boxShadow: drag.indicator(key),
              }}
            >
              <Button
                type="text"
                size="small"
                {...drag.sourceProps(key)}
                icon={<HolderOutlined style={{ pointerEvents: "none" }} />}
                aria-label={`${t("traffic.columns.reorder")} · ${label}`}
                style={{ cursor: "grab", color: token.colorTextSecondary }}
                onKeyDown={(event) => {
                  if (event.key !== "ArrowUp" && event.key !== "ArrowDown")
                    return;
                  event.preventDefault();
                  const down = event.key === "ArrowDown";
                  const neighbor = columns[index + (down ? 1 : -1)];
                  if (neighbor)
                    setColumns(moveColumn(columns, key, neighbor.key, down));
                }}
              />
              <Checkbox
                checked={visible}
                disabled={visible && visibleCount === 1}
                onChange={() =>
                  setColumns(
                    columns.map((column) =>
                      column.key === key
                        ? { ...column, visible: !visible }
                        : column,
                    ),
                  )
                }
                style={{ flex: 1 }}
              >
                {label}
              </Checkbox>
            </div>
          );
        })}
      </div>
    </div>
  );
}

export default function TrafficColumnSettings({
  open,
  onOpenChange,
}: {
  open: boolean;
  onOpenChange: (value: boolean) => void;
}) {
  const { t } = useI18n();
  const title = t("traffic.columns.settings");
  return (
    <Popover
      open={open}
      onOpenChange={onOpenChange}
      trigger="click"
      placement="bottomRight"
      content={<ColumnList />}
    >
      <Button
        type="text"
        size="small"
        icon={<TableOutlined />}
        aria-label={title}
        aria-expanded={open}
        title={title}
        data-testid="traffic-column-settings"
      />
    </Popover>
  );
}
