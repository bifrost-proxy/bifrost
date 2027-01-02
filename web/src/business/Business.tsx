import { useEffect, useState } from "react";
import { ConfigProvider, theme } from "antd";
import type { Api, Detail, Instance } from "../pages/Plugins/model";
import { useApprovals } from "../pages/Plugins/Approvals";
import { Content } from "../pages/Plugins/Content";
import Devices from "./Devices";
import { appPath } from "../pages/Plugins/routes";

type Props = {
  api: Api;
  session: string;
  item: Instance;
  view?: string;
  refresh: () => void;
  lock: () => void;
  open: (path: string) => void;
};
export default function Business(props: Props) {
  const [dark, setDark] = useState(
    () => matchMedia("(prefers-color-scheme: dark)").matches,
  );
  useEffect(() => {
    const q = matchMedia("(prefers-color-scheme: dark)");
    const change = () => setDark(q.matches);
    q.addEventListener("change", change);
    return () => q.removeEventListener("change", change);
  }, []);
  return (
    <ConfigProvider
      theme={{
        algorithm: dark ? theme.darkAlgorithm : theme.defaultAlgorithm,
        token: { colorPrimary: dark ? "#7fb4ff" : "#2768c8", borderRadius: 12 },
      }}
    >
      <Screen {...props} mode={dark ? "dark" : "light"} />
    </ConfigProvider>
  );
}
function Screen({
  session,
  api,
  item,
  view,
  refresh,
  lock,
  open,
  mode,
}: Props & { mode: string }) {
  const [detail, set] = useState<Detail>();
  const [error, fail] = useState("");
  const locale = "zh-CN";
  const { panel, request } = useApprovals(
    api,
    item,
    detail,
    refresh,
    locale,
    true,
  );
  useEffect(() => {
    let alive = true;
    api<Detail>({ op: "describe", instance: item.id })
      .then((d) => {
        if (alive) set(d);
      })
      .catch((e) => {
        if (alive) fail(String(e));
      });
    return () => {
      alive = false;
    };
  }, [api, item.id]);
  const selected = view
    ? detail?.views.find((v) => v.id === view)
    : detail?.views[0];
  return (
    <div className="business">
      <header>
        <strong>{item.title}</strong>
        {panel}
        <Devices item={item} session={session} />
        <button onClick={lock}>退出</button>
      </header>
      {detail && detail.views.length > 1 && (
        <nav aria-label="应用视图">
          {detail.views.map((v) => (
            <button
              key={v.id}
              aria-current={selected === v ? "page" : undefined}
              onClick={() => open(appPath(item, v.id))}
            >
              {v.title}
            </button>
          ))}
        </nav>
      )}
      <main className={selected?.kind === "react" ? "custom" : undefined}>
        {error ? (
          <p role="alert">{error}</p>
        ) : !detail ? (
          <p>正在载入…</p>
        ) : selected ? (
          <Content
            standalone
            mode={mode}
            locale={locale}
            key={selected.id + ":" + item.revision}
            api={api}
            item={item}
            view={selected}
            detail={detail}
            refresh={refresh}
            request={request}
          />
        ) : (
          <p>当前视图不可用</p>
        )}
      </main>
    </div>
  );
}
