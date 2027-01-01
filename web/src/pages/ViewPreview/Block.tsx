import { theme } from "antd";
import ReactECharts from "echarts-for-react";
import { useThemeStore } from "../../stores/useThemeStore";
import styles from "./index.module.css";

export type Component =
  | { type: "Metrics"; items: { label: string; value: string }[] }
  | { type: "Chart"; title: string; labels: string[]; values: number[] }
  | { type: "Table"; columns: string[]; rows: string[][] };
export function useAccent() {
  const { token } = theme.useToken();
  const dark = useThemeStore((state) => state.resolvedTheme === "dark");
  return dark ? token.colorPrimaryTextHover : token.colorPrimaryTextActive;
}

export function Block({
  part,
  ticks,
  lineOnly = false,
  showValues = true,
}: {
  part: Component;
  ticks: string[] | null;
  lineOnly?: boolean;
  showValues?: boolean;
}) {
  const { token } = theme.useToken();
  const color = useAccent();
  if (part.type === "Metrics")
    return (
      <div className={styles.metrics}>
        {part.items.map((item, i) => (
          <div key={i}>
            {item.label}
            <strong>{item.value}</strong>
          </div>
        ))}
      </div>
    );
  if (part.type === "Table")
    return (
      <div className={styles.scroll}>
        <table>
          <thead>
            <tr>
              {part.columns.map((col, i) => (
                <th key={i}>{col}</th>
              ))}
            </tr>
          </thead>
          <tbody>
            {part.rows.length === 0 ? (
              <tr>
                <td colSpan={part.columns.length}>暂无记录</td>
              </tr>
            ) : (
              part.rows.map((row, i) => (
                <tr key={i}>
                  {row.map((cell, j) => (
                    <td key={j}>{cell}</td>
                  ))}
                </tr>
              ))
            )}
          </tbody>
        </table>
      </div>
    );
  const signed = part.values.some((n) => n < 0);
  // Only reserve horizontal scrolling for labels that really need it.
  const width = (label: string) =>
    Array.from(label).reduce(
      (sum, ch) => sum + (ch === " " ? 4 : /^[!-~]$/.test(ch) ? 8 : 12),
      0,
    );
  const visible = ticks?.filter(Boolean) ?? part.labels;
  const slot =
    Math.max(
      ...visible.flatMap((t) => t.split("\n").map(width)),
      ...part.values.map((v) => width(String(v))),
    ) + 6;
  return (
    <section>
      <b>{part.title}</b>
      <div className={styles.scroll}>
        <ReactECharts
          notMerge
          style={{
            height: 208,
            minWidth: 72 + (visible.length - 1) * slot,
          }}
          option={{
            animation: false,
            aria: { enabled: true },
            tooltip: { trigger: "axis", renderMode: "richText", confine: true },
            grid: { left: 36, right: 36, top: 32, bottom: signed ? 62 : 50 },
            xAxis: {
              type: "category",
              data: part.labels,
              boundaryGap: false,
              axisLine: { show: false },
              axisTick: { show: false },
              axisLabel: {
                interval: 0,
                lineHeight: 16,
                margin: signed ? 26 : 16,
                color: token.colorTextSecondary,
                formatter: (_: string, i: number) =>
                  ticks?.[i] ?? part.labels[i],
              },
            },
            yAxis: {
              type: "value",
              splitNumber: 3,
              axisLabel: { show: false },
              splitLine: { lineStyle: { color: token.colorBorderSecondary } },
            },
            series: [
              {
                type: "line",
                symbol: "circle",
                symbolSize: 8,
                color,
                areaStyle: signed || lineOnly ? undefined : { opacity: 0.08 },
                markLine: signed
                  ? {
                      silent: true,
                      symbol: "none",
                      lineStyle: {
                        color: token.colorTextSecondary,
                        type: "solid",
                      },
                      label: {
                        formatter: "0",
                        position: "start",
                        color: token.colorText,
                      },
                      data: [{ yAxis: 0 }],
                    }
                  : undefined,
                data: part.values.map((value, i) => ({
                  value,
                  label: {
                    show: showValues && !!ticks?.[i],
                    position: value < 0 ? "bottom" : "top",
                    color: token.colorText,
                  },
                })),
              },
            ],
          }}
        />
      </div>
    </section>
  );
}
