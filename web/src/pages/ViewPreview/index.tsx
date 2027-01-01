import { useEffect, useState, type CSSProperties } from "react";
import {
  Alert,
  Button,
  Input,
  Segmented,
  Select,
  Spin,
  Typography,
  theme,
} from "antd";
import {
  ArrowUpOutlined,
  MinusOutlined,
  PlusOutlined,
  CaretRightOutlined,
  DownloadOutlined,
  ReloadOutlined,
} from "@ant-design/icons";
import ReactECharts from "echarts-for-react";
import { getApiErrorPayload, post } from "../../api/client";
import { useThemeStore } from "../../stores/useThemeStore";
import { useI18n } from "../../i18n";
import { createDemo, type Role, type Result } from "./demo";
import month from "./fixtures/month.json";
import review from "./fixtures/review.json";
import energy from "./fixtures/energy.json";
import styles from "./index.module.css";

type Component =
  | { type: "Metrics"; items: { label: string; value: string }[] }
  | { type: "Chart"; title: string; labels: string[]; values: number[] }
  | { type: "Table"; columns: string[]; rows: string[][] };
type Card = {
  header: { title: { content: string } };
  body: { elements: { tag: "div" | "button"; text: { content: string } }[] };
};
type Output = {
  web: {
    summary: { title: string; body: string };
    components: Component[];
    choices: { action: string; label: string }[];
  };
  ticks: string[] | null;
  feishu: Card | null;
  images: string[];
  text: string;
};
const samples = { month, review, energy };
type Scene = keyof typeof samples;
type Channel = "web" | "feishu" | "weixin" | "text";
const format = (data: unknown) => JSON.stringify(data, null, 2);

function useAccent() {
  const { token } = theme.useToken();
  const dark = useThemeStore((state) => state.resolvedTheme === "dark");
  return dark ? token.colorPrimaryTextHover : token.colorPrimaryTextActive;
}

function Block({ part, ticks }: { part: Component; ticks: string[] | null }) {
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
      (sum, ch) => sum + (/^[ -~]$/.test(ch) ? 8 : 12),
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
                areaStyle: signed ? undefined : { opacity: 0.08 },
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
                    show: !!ticks?.[i],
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

function Copy({ value }: { value: string }) {
  return (
    <Typography.Paragraph className={styles.copy} copyable={{ text: value }}>
      {value}
    </Typography.Paragraph>
  );
}

function ChannelOutput({
  output,
  channel,
}: {
  output: Output;
  channel: Channel;
}) {
  const { locale } = useI18n();
  const zh = locale === "zh-CN";
  const { web, images, feishu, text, ticks } = output;
  if (channel === "web")
    return (
      <>
        <div>
          <h2>{web.summary.title}</h2>
          <span className={styles.muted}>{web.summary.body}</span>
        </div>
        {web.components.map((part) => (
          <Block key={part.type} part={part} ticks={ticks} />
        ))}
      </>
    );
  if (channel === "text") return <Copy value={text} />;
  if (channel === "feishu" && feishu)
    return (
      <>
        <div className={styles.card}>
          <h3>{feishu.header.title.content}</h3>
          {feishu.body.elements.map(({ tag, text }, i) =>
            tag === "button" ? (
              <Button disabled key={i}>
                {text.content}
              </Button>
            ) : (
              <div key={i}>{text.content}</div>
            ),
          )}
        </div>
        <details>
          <summary>{zh ? "查看卡片 JSON" : "Card JSON"}</summary>
          <Copy value={format(feishu)} />
        </details>
      </>
    );
  if (channel === "weixin" && images.length > 0)
    return (
      <>
        {images.map((png, i) => {
          const url = "data:image/png;base64," + png;
          return (
            <div key={i}>
              <img
                className={styles.png}
                src={url}
                alt={web.summary.title + " · " + (i + 1)}
              />
              <Button
                type="link"
                href={url}
                download={"preview-" + (i + 1) + ".png"}
                icon={<DownloadOutlined />}
              >
                PNG · {i + 1} / {images.length}
              </Button>
            </div>
          );
        })}
        {web.choices.map((c) => (
          <Copy key={c.action} value={c.label} />
        ))}
        <Copy value={text} />
      </>
    );
  return (
    <>
      <Alert
        type="warning"
        showIcon
        title={
          zh
            ? "受通道、字体或资源限制，已降级为纯文字。"
            : "Channel, font or resource limit reached. Showing text."
        }
      />
      <Copy value={text} />
    </>
  );
}

export default function ViewPreview() {
  const { locale } = useI18n();
  const zh = locale === "zh-CN";
  const { token } = theme.useToken();
  const [scene, setScene] = useState<Scene>("month");
  const [source, setSource] = useState(format(month));
  const [request, setRequest] = useState({ source });
  const [channel, setChannel] = useState<Channel>("web");
  const [output, setOutput] = useState<Output>();
  const [error, setError] = useState("");
  const [role, setRole] = useState<Role>("parent");
  const [demo, setDemo] = useState<ReturnType<typeof createDemo>>();
  const [result, setResult] = useState<Result>();
  const results: Record<Result, string> = zh
    ? {
        approved: "已同意，等待本人确认。未扣分。",
        rejected: "已拒绝，未扣分。",
        duplicate: "已处理，拒绝重复操作。",
        expired: "演示已过期，请重新开始。",
        forbidden: "无权审批，仅家长可以操作。",
      }
    : {
        approved: "Approved, awaiting confirmation. No points deducted.",
        rejected: "Rejected. No points deducted.",
        duplicate: "Already processed. Duplicate blocked.",
        expired: "Expired. Restart the demo.",
        forbidden: "Only a parent can review.",
      };
  useEffect(() => {
    const controller = new AbortController();
    post<Output>("/im-gateway/view-preview", request.source, {
      signal: controller.signal,
      transformRequest: (data) => data,
    })
      .then((data) => {
        if (controller.signal.aborted) return;
        if (data.web.choices.length) {
          const initial = createDemo();
          setDemo((previous) => previous ?? initial);
        }
        setOutput(data);
      })
      .catch((e) => {
        if (!controller.signal.aborted) setError(getApiErrorPayload(e).message);
      });
    return () => controller.abort();
  }, [request]);
  function apply(next: string) {
    setOutput(undefined);
    setError("");
    setRequest({ source: next });
  }
  function select(next: Scene) {
    setScene(next);
    const value = format(samples[next]);
    setSource(value);
    apply(value);
  }
  const dirty = request.source !== source;
  function compose(components: Component[]) {
    if (!output || dirty || output.web.choices.length) return;
    const next = format({
      version: 1,
      view: { type: "Report", summary: output.web.summary, components },
    });
    setSource(next);
    apply(next);
  }
  const parts = output?.web.components ?? [];
  const titles = zh
    ? { Metrics: "指标", Chart: "趋势", Table: "表格" }
    : { Metrics: "Metrics", Chart: "Trend", Table: "Table" };
  const defaults: Component[] = [
    { type: "Metrics", items: [{ label: "Total", value: "42" }] },
    {
      type: "Chart",
      title: "Trend",
      labels: ["A", "B", "C"],
      values: [12, 18, 15],
    },
    {
      type: "Table",
      columns: ["Item", "Value"],
      rows: [
        ["A", "12"],
        ["B", "18"],
      ],
    },
  ];
  const vars = {
    "--surface": token.colorBgContainer,
    "--well": token.colorFillQuaternary,
    "--border": token.colorBorderSecondary,
    "--ink": token.colorText,
    "--muted": token.colorTextSecondary,
    "--accent": useAccent(),
    "--wash": token.colorPrimaryBg,
  } as CSSProperties;
  return (
    <main className={styles.root} style={vars}>
      <div className={styles.bar}>
        <Segmented<Scene>
          value={scene}
          onChange={select}
          options={[
            { value: "month", label: zh ? "积分月报" : "Points" },
            { value: "review", label: zh ? "家庭审批" : "Review" },
            { value: "energy", label: zh ? "社区光伏" : "Solar" },
          ]}
        />
        <span className={styles.muted}>
          {zh
            ? "隔离演示 · 不发送消息，不执行交易"
            : "Local demo · No messages or transactions"}
        </span>
      </div>
      <div className={styles.layout}>
        <section className={styles.editor}>
          <div className={styles.bar}>
            <b>ViewSpec v1</b>
            <div>
              <Button
                type="text"
                aria-label={zh ? "重置输入" : "Reset input"}
                icon={<ReloadOutlined />}
                onClick={() => select(scene)}
              />
              <Button
                type="primary"
                icon={<CaretRightOutlined />}
                onClick={() => apply(source)}
              >
                {zh ? "重新渲染" : "Render"}
              </Button>
            </div>
          </div>
          {output && !output.web.choices.length && (
            <div className={styles.tools}>
              {parts.map(({ type }, i) => (
                <span key={type}>
                  {titles[type]}
                  {i > 0 && (
                    <Button
                      size="small"
                      type="text"
                      disabled={dirty}
                      aria-label={(zh ? "上移" : "Move up ") + titles[type]}
                      icon={<ArrowUpOutlined />}
                      onClick={() => {
                        const next = parts.slice();
                        [next[i - 1], next[i]] = [next[i], next[i - 1]];
                        compose(next);
                      }}
                    />
                  )}
                  <Button
                    size="small"
                    type="text"
                    disabled={dirty}
                    aria-label={(zh ? "删除" : "Remove ") + titles[type]}
                    icon={<MinusOutlined />}
                    onClick={() =>
                      compose(parts.filter((p) => p.type !== type))
                    }
                  />
                </span>
              ))}
              {defaults
                .filter((p) => !parts.some((q) => q.type === p.type))
                .map((p) => (
                  <Button
                    key={p.type}
                    size="small"
                    type="dashed"
                    icon={<PlusOutlined />}
                    disabled={dirty}
                    onClick={() => compose([...parts, p])}
                  >
                    {titles[p.type]}
                  </Button>
                ))}
            </div>
          )}
          <Input.TextArea
            aria-label="ViewSpec JSON"
            spellCheck={false}
            value={source}
            onChange={(e) => setSource(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) apply(source);
            }}
          />
          <span className={styles.muted}>
            {dirty
              ? zh
                ? "有未渲染的修改"
                : "Unapplied changes"
              : zh
                ? "调整 components 顺序或增删组件，按 ⌘ / Ctrl + Enter 渲染。"
                : "Edit or reorder components. Render with ⌘ / Ctrl + Enter."}
          </span>
        </section>
        <section className={styles.preview}>
          <Segmented<Channel>
            block
            value={channel}
            onChange={setChannel}
            options={[
              { value: "web", label: "Web" },
              { value: "feishu", label: zh ? "飞书" : "Feishu" },
              { value: "weixin", label: zh ? "微信" : "Weixin" },
              { value: "text", label: "CLI" },
            ]}
          />
          {error ? (
            <Alert type="error" showIcon title={error} />
          ) : !output ? (
            <Spin />
          ) : (
            <>
              {channel === "feishu" && (
                <span className={styles.muted}>
                  {zh
                    ? "卡片 2.0 模拟预览 · 未连接回调"
                    : "Card 2.0 simulation · No callbacks"}
                </span>
              )}
              <ChannelOutput output={output} channel={channel} />
              {demo && output.web.choices.length > 0 && (
                <div className={styles.actions}>
                  <div className={styles.bar}>
                    <b>
                      {zh ? "本地审批演示 · 5 分钟" : "Local review · 5 min"}
                    </b>
                    <Select
                      value={role}
                      aria-label="Role"
                      onChange={setRole}
                      options={[
                        { value: "parent", label: zh ? "家长" : "Parent" },
                        { value: "child", label: zh ? "孩子" : "Child" },
                      ]}
                    />
                  </div>
                  <div className={styles.buttons}>
                    {output.web.choices.map((choice, i) => (
                      <Button
                        key={choice.action}
                        disabled={dirty}
                        type={i === 0 ? "primary" : "default"}
                        onClick={() =>
                          setResult(demo.decide(role, choice.action))
                        }
                      >
                        {choice.label}
                      </Button>
                    ))}
                    <Button
                      type="link"
                      onClick={() => {
                        setDemo(createDemo());
                        setResult(undefined);
                      }}
                    >
                      {zh ? "重开演示" : "Restart demo"}
                    </Button>
                  </div>
                  {result && (
                    <Alert
                      showIcon
                      type={
                        result === "approved" || result === "rejected"
                          ? "success"
                          : "warning"
                      }
                      title={results[result]}
                    />
                  )}
                </div>
              )}
            </>
          )}
        </section>
      </div>
    </main>
  );
}
