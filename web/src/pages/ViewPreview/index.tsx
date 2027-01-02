import ComponentGuide from "./ComponentGuide";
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
import { Block, type Component, useAccent } from "./Block";
import { FeishuCard, type Card, reviewCard, reviewMessage } from "./FeishuCard";
import { getApiErrorPayload, post } from "../../api/client";
import { useI18n } from "../../i18n";
import { createDemo, type Role, type Result } from "./demo";
import { TreeView, type Tree } from "./Tree";
import { imageNotice } from "./imageStatus";
import trees from "./fixtures/trees.json";
import month from "./fixtures/month.json";
import review from "./fixtures/review.json";
import energy from "./fixtures/energy.json";
import styles from "./index.module.css";

type Output = {
  reply?: string;
  display?: boolean;
  image_status?: string;
  total_pages?: number | null;
  first_page?: number;
  next_page?: number | null;
  page_message?: string;
  web: {
    tree?: Tree;
    summary: { title: string; body: string };
    components: Component[];
    choices: { action: string; label: string }[];
  };
  ticks: string[] | null;
  feishu: Card | null;
  feishu_warnings: string[];
  images: string[];
  text: string;
};
const samples = { month, review, energy, ...trees };
type Scene = keyof typeof samples;
type Channel = "web" | "feishu" | "weixin" | "text";
const format = (data: unknown) => JSON.stringify(data, null, 2);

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
  state,
  commit,
}: {
  commit: (t: Tree) => void;
  output: Output;
  channel: Channel;
  state?: Result;
}) {
  const { locale } = useI18n();
  const zh = locale === "zh-CN";
  const { web, images, ticks } = output;
  const first = output.first_page ?? 1;
  const decision = web.choices.length ? reviewMessage(state) : undefined;
  const reply = decision ? "只读预览 · " + decision : output.reply;
  const text = decision
    ? [web.summary.title, web.summary.body, reply].join("\n\n")
    : output.text;
  const feishu =
    channel === "feishu" && output.feishu && reviewCard(output.feishu, state);
  if (web.tree) {
    if (channel === "web")
      return <TreeView tree={web.tree} commit={commit} zh={zh} />;
    if (channel === "weixin" && !images.length && !output.display)
      return <Copy value={text} />;
    if (channel === "feishu" && !feishu)
      return <Alert type="info" title={output.feishu_warnings.join(" ")} />;
  }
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
        {output.feishu_warnings?.map((note) => (
          <Alert type="warning" key={note} title={note} showIcon />
        ))}
        <FeishuCard card={feishu} />
        <details>
          <summary>{zh ? "查看卡片 JSON" : "Card JSON"}</summary>
          <Copy value={format(feishu)} />
        </details>
      </>
    );
  if (channel === "weixin" && images.length > 0)
    return (
      <>
        {output.page_message && <Copy value={output.page_message} />}
        {reply && <Copy value={reply} />}
        {images.map((png, i) => {
          const url = "data:image/png;base64," + png;
          return (
            <div key={i}>
              <img
                className={styles.png}
                src={url}
                alt={web.summary.title + " · " + (i + first)}
              />
              <Button
                type="link"
                href={url}
                download={"preview-" + (i + first) + ".png"}
                icon={<DownloadOutlined />}
              >
                PNG · {i + first} / {output.total_pages ?? images.length}
              </Button>
            </div>
          );
        })}
        {!reply &&
          web.choices.map((c) => <Copy key={c.action} value={c.label} />)}
        {web.tree || reply ? (
          <details>
            <summary>{zh ? "完整文字" : "Full text"}</summary>
            <Copy value={text} />
          </details>
        ) : (
          <Copy value={text} />
        )}
      </>
    );
  return (
    <>
      <Alert
        type="warning"
        showIcon
        title={imageNotice(
          channel === "weixin" ? output.image_status : undefined,
          zh,
        )}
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
  const [request, setRequest] = useState({ source, starts: [1] });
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
    const first = request.starts.at(-1) ?? 1;
    const suffix = first === 1 ? "" : "?from_page=" + first;
    post<Output>("/im-gateway/view-preview" + suffix, request.source, {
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
  function apply(next: string, starts = [1]) {
    setOutput(undefined);
    setError("");
    setRequest({ source: next, starts });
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
          style={{ maxWidth: "100%", overflowX: "auto" }}
          options={[
            { value: "month", label: zh ? "积分月报" : "Points" },
            { value: "review", label: zh ? "家庭审批" : "Review" },
            { value: "energy", label: zh ? "社区光伏" : "Solar" },
            { value: "display", label: zh ? "展示" : "Display" },
            { value: "interaction", label: zh ? "问答" : "Fields" },
            { value: "mixed", label: zh ? "混合" : "Mixed" },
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
              <ComponentGuide zh={zh} />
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
          {output && !output.web.tree && !output.web.choices.length && (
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
              : output?.web.tree
                ? zh
                  ? "编辑 children 内容和顺序，重新渲染后同步各端。"
                  : "Edit and reorder children, then render all channels."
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
              {channel === "feishu" && output.feishu && (
                <span className={styles.muted}>
                  {zh
                    ? "卡片 2.0 模拟预览 · 未连接回调"
                    : "Card 2.0 simulation · No callbacks"}
                </span>
              )}
              {channel === "weixin" &&
                (output.next_page ||
                  request.starts.length > 1 ||
                  output.image_status === "busy") && (
                  <div className={styles.buttons}>
                    {request.starts.length > 1 && (
                      <Button
                        disabled={dirty}
                        onClick={() =>
                          apply(request.source, request.starts.slice(0, -1))
                        }
                      >
                        {zh ? "上一批" : "Previous batch"}
                      </Button>
                    )}
                    {output.next_page && (
                      <Button
                        type="primary"
                        disabled={dirty}
                        onClick={() =>
                          apply(request.source, [
                            ...request.starts,
                            output.next_page!,
                          ])
                        }
                      >
                        {zh ? "下一批" : "Next batch"}
                      </Button>
                    )}
                    {output.image_status === "busy" && (
                      <Button
                        disabled={dirty}
                        onClick={() => apply(request.source, request.starts)}
                      >
                        {zh ? "重新获取" : "Retry batch"}
                      </Button>
                    )}
                    {dirty && (
                      <small>
                        {zh
                          ? "数据有改动，请重新渲染。"
                          : "Render your changes first."}
                      </small>
                    )}
                  </div>
                )}
              <ChannelOutput
                commit={(tree) => {
                  if (dirty) {
                    setError(
                      zh
                        ? "请先渲染编辑器中的修改。"
                        : "Render editor changes first.",
                    );
                    return;
                  }
                  const value = format({
                    version: 1,
                    view: { type: "Tree", ...tree },
                  });
                  setSource(value);
                  apply(value);
                }}
                output={output}
                channel={channel}
                state={demo?.decision ?? result}
              />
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
