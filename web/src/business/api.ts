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
    | "plugins",
  body?: Fields,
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
export function connect(member: string): Api {
  return async <T>(body: Fields) => {
    const res = await send("plugins", body, member);
    if (!res.ok)
      throw Error(
        res.status === 403
          ? "凭据无效或授权已撤销"
          : res.status === 409
            ? "数据已变化，请刷新后重试"
            : "操作未完成，请检查输入及权限",
      );
    return (await res.json()) as T;
  };
}
