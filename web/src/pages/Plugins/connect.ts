import type { Api, Fields } from "./model";
import { apiFetch } from "../../api/apiFetch";
import { buildApiUrl } from "../../runtime";
export function connect(secret: string): Api {
  return async <T>(request: Fields) => {
    const response = await apiFetch(buildApiUrl("/plugins"), {
      method: "POST",
      redirect: "error",
      cache: "no-store",
      signal: AbortSignal.timeout(10000),
      headers: {
        "Content-Type": "application/json",
        "X-Bifrost-Plugin": secret,
      },
      body: JSON.stringify(request),
    });
    const data = await response.json();
    if (!response.ok) throw new Error(data.error || response.statusText);
    return data as T;
  };
}
