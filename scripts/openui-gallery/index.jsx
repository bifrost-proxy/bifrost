import React, { useState, useEffect } from "react";
import { createRoot } from "react-dom/client";
import { Renderer } from "@openuidev/react-lang";
import {
  openuiChatLibrary,
  openuiLibrary,
} from "@openuidev/react-ui/genui-lib";
import "@openuidev/react-ui/index.css";
import "./style.css";
import { r, samples, schemas, artifacts } from "gallery-data";

const modes = { chat: openuiChatLibrary, general: openuiLibrary };
const channels = ["官方 Web", "飞书 2.0", "微信"];
const json = (v) => JSON.stringify(v, null, 2);
const picture = (data) => "data:image/png;base64," + data;
const groups = [...new Set(samples.chat.map((s) => s.group))];
const names = (mode) => r.items.filter((x) => x[mode]);
function read() {
  const q = new URL(location.href).searchParams;
  const mode = q.get("library") === "general" ? "general" : "chat";
  const id = q.get("sample");
  const focus = names(mode).find((x) => x.name === q.get("component"));
  const items = samples[mode];
  const sample =
    items.find(
      (s) => s.id === id && (!focus || s.names.includes(focus.name)),
    ) ??
    items.find((s) => s.id === focus?.name) ??
    items.find((s) => s.id === focus?.[mode].preferred) ??
    items[0];
  return { mode, sample, focus };
}
class Guard extends React.Component {
  state = {};
  static getDerivedStateFromError(e) {
    return { error: String(e) };
  }
  render() {
    return this.state.error ? (
      <pre role="alert">{this.state.error}</pre>
    ) : (
      this.props.children
    );
  }
}
function Code({ title, text, expanded = false }) {
  const [msg, set] = useState("复制");
  return (
    <details className="inspect" open={expanded || undefined}>
      <summary>{title}</summary>
      <button
        className="small"
        onClick={async () => {
          try {
            await navigator.clipboard.writeText(text);
            set("已复制");
          } catch {
            set("请长按文字复制");
          }
        }}
      >
        {msg}
      </button>
      <pre>{text}</pre>
    </details>
  );
}
function Web({ sample, mode }) {
  const [tick, reset] = useState(0);
  const [state, set] = useState(null);
  const [action, fire] = useState(null);
  const [errors, fail] = useState([]);
  return (
    <>
      <div className="tools">
        <span>官方 Renderer · 1.4.3</span>
        <button
          className="small"
          onClick={() => {
            reset(tick + 1);
            set(null);
            fire(null);
            fail([]);
          }}
        >
          重置
        </button>
      </div>
      <div id="official">
        <Guard key={tick}>
          <Renderer
            library={modes[mode]}
            response={sample.response}
            onAction={fire}
            onStateUpdate={set}
            onError={fail}
            publishObservability={false}
          />
        </Guard>
      </div>
      {sample.id === "Slice" && (
        <p className="blank">组件返回 null · 无独立图元</p>
      )}
      {errors.length > 0 && <pre role="alert">{json(errors)}</pre>}
      {(action || state) && <pre id="events">{json({ action, state })}</pre>}
      <Code title="OpenUI Lang 样例" text={sample.response} />
    </>
  );
}
function Capture({ data, feishu }) {
  if (!data)
    return (
      <p className="blank">
        未支持 · 当前 ViewSpec 无对应输出
        <br />
        未生成替代内容
      </p>
    );
  if (feishu && !data.feishu)
    return <p className="blank">当前组合无飞书映射</p>;
  if (feishu)
    return (
      <>
        <p className="level">真实 Card JSON · 尚无客户端画面</p>
        {data.feishu_warnings.map((t) => (
          <p className="note" key={t}>
            {t}
          </p>
        ))}
        <Code expanded title="Card JSON 2.0" text={json(data.feishu)} />
      </>
    );
  return (
    <>
      {data.reply && (
        <>
          <p className="level">自然语言 · 只读预览</p>
          <p style={{ whiteSpace: "pre-wrap" }}>{data.reply}</p>
        </>
      )}
      {data.images.length > 0 && (
        <p className="level">Rust 离屏输出 · {data.images.length} 页</p>
      )}
      {data.images.map((im, i) => (
        <img alt={"高清原图 " + (i + 1)} key={i} src={picture(im)} />
      ))}
      {!data.images.length && data.display !== false && (
        <p className="blank">超过绘图预算 · 仅有原始文字</p>
      )}
      <Code
        title="完整上下文 / CLI 文字"
        expanded={!data.images.length && data.display !== false}
        text={data.text}
      />
    </>
  );
}
function Gallery() {
  const [{ mode, sample, focus }, load] = useState(read);
  const [tab, select] = useState(0);
  const [dark, theme] = useState(
    () => matchMedia("(prefers-color-scheme:dark)").matches,
  );
  useEffect(() => {
    document.documentElement.dataset.openuiTheme = dark ? "dark" : "light";
  }, [dark]);
  useEffect(() => {
    const back = () => {
      select(0);
      load(read());
    };
    addEventListener("popstate", back);
    return () => removeEventListener("popstate", back);
  }, []);
  function go(next, id, name) {
    const u = new URL(location.href);
    u.searchParams.set("library", next);
    for (const [k, v] of [
      ["sample", id],
      ["component", name],
    ])
      if (v) u.searchParams.set(k, v);
      else u.searchParams.delete(k);
    history.pushState(history.state, "", u);
    load(read());
    select(0);
  }
  const data = Object.hasOwn(artifacts, sample.scene)
    ? artifacts[sample.scene]
    : null;
  const principal = {
    negative: "LineChart",
    multi: "BarChart",
    donut: "PieChart",
    step: "LineChart",
    range: "DatePicker",
    review: "Buttons",
    long: "Table",
    duplicate: "LineChart",
    overflow: "Table",
    empty: "Table",
    month: "Card",
    energy: "LineChart",
  };
  const current =
    focus ??
    r.items.find((x) => x.name === (principal[sample.id] ?? sample.id));
  const items = samples[mode],
    index = items.indexOf(sample);
  return (
    <div className="shell">
      <header className="mast">
        <div>
          <strong>
            OpenUI <span>/</span> 三端对照
          </strong>
          <small>react-ui {r.version} · 86 项注册 · 离线实验</small>
        </div>
        <div className="controls">
          {["chat", "general"].map((m) => (
            <button
              key={m}
              aria-pressed={m === mode}
              onClick={() => go(m, sample.id, focus?.[m] ? focus.name : null)}
            >
              {m === "chat" ? "Chat 84" : "通用 82"}
            </button>
          ))}
          <button onClick={() => theme(!dark)}>{dark ? "浅色" : "深色"}</button>
        </div>
      </header>
      <div className="picker">
        <label>
          样例 · {index + 1} / {items.length}
          <select
            aria-label="样例"
            value={sample.id}
            onChange={(e) => go(mode, e.target.value)}
          >
            {groups.map((g) => (
              <optgroup label={g} key={g}>
                {items
                  .filter((x) => x.group === g)
                  .map((x) => (
                    <option value={x.id} key={x.id}>
                      {x.title} · {x.id}
                    </option>
                  ))}
              </optgroup>
            ))}
          </select>
        </label>
        <label>
          按注册名定位 · 含子项
          <select
            aria-label="组件"
            value={focus?.name ?? ""}
            onChange={(e) => go(mode, null, e.target.value)}
          >
            <option value="">全部组件</option>
            {names(mode).map((x) => (
              <option key={x.name}>{x.name}</option>
            ))}
          </select>
        </label>
        <div className="controls">
          {[-1, 1].map((n) => (
            <button
              key={n}
              onClick={() =>
                go(mode, items[(index + n + items.length) % items.length].id)
              }
            >
              {n === 1 ? "下一项 →" : "← 上一项"}
            </button>
          ))}
        </div>
      </div>
      <div className="intro">
        <div className="eyebrow">
          {sample.group}　/　
          {mode === "chat" ? "openuiChatLibrary" : "openuiLibrary"}
        </div>
        <h1>{sample.title}</h1>
        <p>{sample.hint} 所有动作只留在本页。</p>

        <div className="chips">
          {sample.names.map((name) => (
            <button
              key={name}
              aria-pressed={current?.name === name}
              onClick={() => go(mode, sample.id, name)}
            >
              {name}
            </button>
          ))}
        </div>
        {current && (
          <div className="audit">
            <b>{current.name}</b> ·{" "}
            {data?.images.length
              ? "原生 Rust PNG"
              : data?.display === false && data.reply
                ? "微信使用自然语言"
                : data
                  ? "仅文字"
                  : "无独立画面"}
            · {data?.feishu ? "已生成飞书 JSON" : "暂无飞书原生映射"}　
            {data?.web.tree ? "宿主组件树 · 交互状态为初始快照" : "固定示例"}
            <br />
            {current.schemaDiff && " 两库直接 schema 不同。"}
            {!current.chat && " 仅通用。"}
            {!current.general && " 仅 Chat。"}
            <Code
              title="注册约束与两库 schema"
              text={json({
                registration: { ...current, audit: undefined },
                chat: schemas.chat[current.name],
                general: schemas.general[current.name],
              })}
            />
          </div>
        )}
      </div>
      <nav className="segments controls">
        {channels.map((s, i) => (
          <button key={s} aria-pressed={tab === i} onClick={() => select(i)}>
            {s}
          </button>
        ))}
      </nav>
      <main className="panes" key={mode + sample.id}>
        {channels.map((s, i) => (
          <section className={"pane " + (tab === i ? "active" : "")} key={s}>
            <h2>{s}</h2>
            {i === 0 ? (
              <Web mode={mode} sample={sample} />
            ) : (
              <Capture data={data} feishu={i === 1} />
            )}
          </section>
        ))}
      </main>
      {data && <Code title="固定 ViewSpec" text={json(data.input)} />}
      <footer>
        本地事件不传输。飞书为 Bifrost 生成的
        JSON，未核验官方客户端。微信未发送。注册子项由父组件呈现，注册数不代表独立控件数。
      </footer>
    </div>
  );
}
createRoot(document.getElementById("gallery")).render(<Gallery />);
