import type { Api, Fields } from "../pages/Plugins/model";
import { getClientId } from "../services/clientId";

// Same-origin HttpOnly session. Neither the sandbox nor any plugin query sees
// the login response, member credential or CSRF header.
const root = "/_bifrost/api/";
async function send(
  path:
    | "security/csrf"
    | "auth/login"
    | "auth/session"
    | "auth/status"
    | "plugins/app",
  body?: Fields,
  session?: string,
  member?: string,
): Promise<Response> {
  const headers: Record<string, string> = { "X-Client-Id": getClientId() };
  if (body) {
    const csrf = await send("security/csrf");
    if (!csrf.ok) throw Error("无法验证会话，请刷新后重试");
    const { csrf_token } = await csrf.json();
    if (!csrf_token) throw Error("缺少会话校验");
    headers["X-Bifrost-CSRF"] = csrf_token;
    headers["Content-Type"] = "application/json";
  }
  if (session) headers["X-Bifrost-App-Session"] = session;
  if (member) headers["X-Bifrost-Plugin"] = member;
  return fetch(root + path, {
    method: body ? "POST" : "GET",
    body: body ? JSON.stringify(body) : undefined,
    headers,
    credentials: "same-origin",
    cache: "no-store",
    redirect: "error",
    signal: AbortSignal.timeout(10000),
  });
}
export async function needsLogin() {
  const status = await send("auth/status");
  if (!status.ok) throw Error("应用暂不可用");
  return (
    Boolean((await status.json()).auth_required) &&
    !(await send("auth/session")).ok
  );
}
export async function login(username: string, password: string) {
  const res = await send("auth/login", { username, password });
  if (!res.ok) throw Error("登录失败，请核对账号");
}
export async function openBusiness(
  plugin: string,
  instance: string,
  member: string,
) {
  const r = await send(
    "plugins/app",
    { plugin, request: { command: "login", instance } },
    undefined,
    member,
  );
  if (!r.ok) throw Error("请使用已授权的成员身份进入应用");
}
export async function appRequest<T>(
  plugin: string,
  request: Fields,
  session?: string,
): Promise<T> {
  const r = await send("plugins/app", { plugin, request }, session);
  if (!r.ok)
    throw Error(
      r.status === 403
        ? "邀请或登录已失效，请重新验证"
        : r.status === 409
          ? "数据已变化，请刷新后重试"
          : "操作未完成，请检查输入及权限",
    );
  return r.json();
}
export function connect(plugin: string, session: string): Api {
  return <T>(operation: Fields) =>
    appRequest<T>(plugin, { command: "invoke", operation }, session);
}
