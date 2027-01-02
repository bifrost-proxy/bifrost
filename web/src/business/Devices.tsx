import { useRef, useState } from "react";
import type { Instance, Fields } from "../pages/Plugins/model";
import { appRequest } from "./api";
type Entry = {
  id: string;
  subject: string;
  expires: number;
  current?: boolean;
  pending?: boolean;
};
type List = { members: string[]; devices: Entry[]; parent: boolean };
export default function Devices({
  item,
  session,
}: {
  item: Instance;
  session: string;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [state, set] = useState<List>();
  const [busy, wait] = useState(false);
  const [error, fail] = useState("");
  const [code, show] = useState("");
  async function update(request?: Fields) {
    if (busy) return;
    wait(true);
    fail("");
    show("");
    const call = <T,>(fields: Fields) =>
      appRequest<T>(item.plugin, { instance: item.id, ...fields }, session);
    try {
      if (request) {
        const r = await call<{ code?: string }>(request);
        if (dialog.current?.open && r.code) show(r.code);
      }
      set(await call<List>({ command: "devices" }));
    } catch (e) {
      fail(String(e));
      set(undefined);
    } finally {
      wait(false);
    }
  }
  return (
    <>
      <button
        type="button"
        onClick={() => {
          dialog.current?.showModal();
          void update();
        }}
      >
        登录管理
      </button>
      <dialog
        ref={dialog}
        aria-label="登录管理"
        onClose={() => {
          show("");
          set(undefined);
        }}
        className="appDevices"
      >
        <div>
          <h2>登录管理</h2>
          <button onClick={() => dialog.current?.close()}>关闭</button>
        </div>
        {error && <p role="alert">{error}</p>}
        {busy && <p role="status">正在处理…</p>}
        {state?.parent && (
          <>
            <h3>邀请成员</h3>
            <p>
              仅限本实例中已分配权限、尚未绑定的普通成员。邀请码十分钟内有效，只能使用一次。
            </p>
            {state.members.map((subject) => (
              <div key={subject}>
                <strong>{subject}</strong>
                <button
                  disabled={busy}
                  onClick={() => update({ command: "invite", subject })}
                >
                  生成邀请码
                </button>
              </div>
            ))}
            {!state.members.length && <p>暂无可邀请的成员</p>}
            {code && (
              <section>
                <small>请单独交给受邀成员，关闭后不再显示。</small>
                <output>{code.match(/.{4}/g)?.join(" ")}</output>
                <button
                  onClick={() =>
                    navigator.clipboard
                      ?.writeText(code)
                      .then(() => show(""))
                      .catch(() => fail("请长按复制邀请码"))
                  }
                >
                  复制并隐藏
                </button>
              </section>
            )}
          </>
        )}
        {state && (
          <>
            <h3>登录与待用邀请</h3>
            {state.devices.map((d) => (
              <div key={d.id}>
                <span>
                  {d.subject || "本人"} ·{" "}
                  {d.pending ? "等待使用" : d.current ? "当前设备" : "已登录"}
                  <small>
                    {new Date(d.expires * 1000).toLocaleString()} 到期
                  </small>
                </span>
                {!d.current && (
                  <button
                    disabled={busy}
                    onClick={() => {
                      if (window.confirm("撤销后将立即失效，是否继续？"))
                        void update({ command: "revoke", id: d.id });
                    }}
                  >
                    撤销
                  </button>
                )}
              </div>
            ))}
          </>
        )}
      </dialog>
    </>
  );
}
