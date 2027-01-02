import {
  lazy,
  Suspense,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { createRoot } from "react-dom/client";
import { appPath, selectApp } from "../pages/Plugins/routes";
import type { Catalog } from "../pages/Plugins/model";
import { connect, login, needsLogin, appRequest } from "./api";
import "./style.css";

const Business = lazy(() => import("./Business"));
const parse = () =>
  location.pathname.match(
    /^\/_bifrost\/apps\/([a-zA-Z0-9_.-]{1,80})(?:\/([a-zA-Z0-9_.-]{1,80})(?:\/([a-zA-Z0-9_.-]{1,80}))?)?\/?$/,
  );
const brand = parse()?.[1] ?? "应用";
document.title = brand;
function App() {
  const [member, setMember] = useState("");
  const [state, setState] = useState<"loading" | "auth" | "member">("loading");
  const [error, fail] = useState("");
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    setState("loading");
    let alive = true;
    needsLogin()
      .then(async (auth) => {
        if (!alive) return;
        if (auth) {
          setState("auth");
          return;
        }
        const result = await appRequest<{ id: string }>(brand, {
          command: "resume",
        }).catch(() => null);
        if (!alive) return;
        if (result) setMember(result.id);
        else setState("member");
      })
      .catch(() => {
        if (alive) fail("无法连接，请刷新重试");
      });
    return () => {
      alive = false;
    };
  }, []);
  if (!parse()) return <p>应用路径无效</p>;
  if (member)
    return (
      <Session
        member={member}
        lock={async () => {
          if (busy) return;
          setBusy(true);
          try {
            await appRequest(brand, { command: "logout" }, member);
            document.title = brand;
            setState("member");
            setMember("");
            fail("");
          } catch {
            // A newer login may already have replaced this tab's session.
            const active = await appRequest<{ id: string }>(brand, {
              command: "resume",
            }).catch(() => null);
            if (active?.id === member) window.alert("退出未完成，请重试");
            else {
              document.title = brand;
              setState("member");
              setMember("");
              fail("此页登录已失效。请从插件中心重新打开。");
            }
          } finally {
            setBusy(false);
          }
        }}
      />
    );
  const auth = state === "auth";
  return (
    <main className="launch">
      <section>
        <small>我的应用</small>
        <h1>{brand}</h1>
        {state !== "loading" && (
          <form
            key={state}
            onSubmit={async (e) => {
              e.preventDefault();
              if (busy) return;
              const f = new FormData(e.currentTarget);
              fail("");
              setBusy(true);
              try {
                if (auth) {
                  await login(
                    String(f.get("username")),
                    String(f.get("password")),
                  );
                  setState("member");
                } else {
                  const code = String(f.get("member"))
                    .replace(/[\s-]/g, "")
                    .toLowerCase();
                  const data = await appRequest<{ id: string }>(brand, {
                    command: "claim",
                    code,
                    instance: parse()?.[2],
                  });
                  setMember(data.id);
                }
              } catch (e) {
                fail(String(e));
              } finally {
                setBusy(false);
              }
            }}
          >
            {auth ? (
              <>
                <label>
                  账号
                  <input required name="username" autoComplete="username" />
                </label>
                <label>
                  密码
                  <input
                    type="password"
                    required
                    name="password"
                    autoComplete="current-password"
                  />
                </label>
              </>
            ) : (
              <label>
                一次性邀请码
                <input
                  name="member"
                  id="token"
                  required
                  type="password"
                  autoComplete="off"
                  placeholder="输入家长提供的邀请码"
                  maxLength={32}
                />
              </label>
            )}
            <button type="submit" disabled={busy}>
              {auth ? "登录" : "进入应用"}
            </button>
          </form>
        )}
        {state === "member" && (
          <p className="appHint">
            已有成员身份？从
            <a
              href="/_bifrost/plugins"
              target="_blank"
              rel="noopener noreferrer"
            >
              插件中心
            </a>
            打开应用后，
            <button type="button" onClick={() => location.reload()}>
              回到此页继续
            </button>
            。
          </p>
        )}
        {error && <p role="alert">{error}</p>}
      </section>
    </main>
  );
}
function Session({ member, lock }: { member: string; lock: () => void }) {
  const api = useMemo(() => connect(brand, member), [member]);
  const [catalog, set] = useState<Catalog>();
  const [error, fail] = useState("");
  const [route, routeTo] = useState(parse);
  const seq = useRef(0);
  const refresh = useCallback(() => {
    const key = ++seq.current;
    return api<Catalog>({ op: "list" })
      .then((c) => {
        if (key === seq.current) {
          set(c);
          fail("");
        }
      })
      .catch((e) => {
        if (key === seq.current) {
          set(undefined);
          fail(String(e));
        }
      });
  }, [api]);
  useEffect(() => {
    const onPop = () => routeTo(parse());
    // Avoid starving every response on a slow connection.
    let timer: number | undefined;
    let alive = true;
    async function poll() {
      await refresh();
      if (alive) timer = window.setTimeout(poll, 5000);
    }
    void poll();
    window.addEventListener("popstate", onPop);
    window.addEventListener("focus", refresh);
    return () => {
      alive = false;
      clearTimeout(timer);
      window.removeEventListener("popstate", onPop);
      window.removeEventListener("focus", refresh);
    };
  }, [refresh]);
  const [, plugin = "", instance, view] = route ?? [];
  const { item, options, unavailable } = selectApp(
    catalog?.instances ?? [],
    plugin,
    instance,
  );
  useEffect(() => {
    document.title = item?.title ?? brand;
  }, [item?.title]);
  const open = (path: string) => {
    history.pushState(null, "", "/_bifrost" + path);
    routeTo(parse());
  };
  if (route && item && catalog && !error)
    return (
      <Suspense fallback={<p>正在打开应用…</p>}>
        <Business
          key={JSON.stringify([item.id, item.generation, item.accessVersion])}
          session={member}
          item={item}
          api={api}
          view={view}
          refresh={refresh}
          lock={lock}
          open={open}
        />
      </Suspense>
    );
  return (
    <main className="launch">
      <section>
        <h1>{brand}</h1>
        {error || !route || (catalog && unavailable) ? (
          <p role="alert">{error || "应用不可用或未获授权"}</p>
        ) : catalog ? (
          <>
            <p>选择实例</p>
            {options.map((i) => (
              <button key={i.id} onClick={() => open(appPath(i))}>
                {i.title} · {i.id}
              </button>
            ))}
          </>
        ) : (
          <p>正在验证…</p>
        )}
        <button className="quiet" onClick={lock}>
          退出应用
        </button>
      </section>
    </main>
  );
}
createRoot(document.getElementById("app")!).render(<App />);
