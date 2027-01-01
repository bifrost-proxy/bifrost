import type { ApprovalRule } from "./approval";
import { apiFetch } from "../../api/apiFetch";
import { buildApiUrl } from "../../runtime";

export type Fields = Record<string, unknown>;
export interface Instance {
  id: string;
  plugin: string;
  title: string;
  space: string;
  revision: number;
  generation: string;
  accessVersion?: string;
  enabled: boolean;
}
export interface Definition {
  id: string;
  title: string;
  version: string;
  enabled: boolean;
  permissions: string[];
  mounts: string[][];
}
export interface Catalog {
  role: string;
  instances: Instance[];
  plugins?: Definition[];
  mounts?: {
    id: string;
    instance: string;
    member: string;
    provider: string;
    permissions: string[];
  }[];
}
export interface Action {
  id: string;
  description: string;
  mode: "read" | "write";
  permission?: string;
  input: Record<string, string>;
  example: Fields;
}
export interface Component {
  type: "form" | "table" | "list" | "statistic" | "chart";
  label: string;
  field: string;
  action: string;
  columns: string[];
}
export interface View {
  id: string;
  title: string;
  kind: "react" | "declarative";
  query: string;
  actions: string[];
  components: Component[];
}
interface RecordRights {
  read: string[];
  write: string[];
  remove: boolean;
}
export interface Detail {
  record_access?: Record<string, { own: RecordRights; all: RecordRights }>;
  member?: string;
  approvals?: ApprovalRule[];
  title: string;
  actions: Action[];
  views: View[];
  react: string;
}
export interface Receipt {
  output: Fields;
  revision: number;
}
export type Invoke = (action: string, input: Fields) => Promise<Receipt>;
export type Api = <T>(request: Fields) => Promise<T>;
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
export function nonce() {
  return Array.from(crypto.getRandomValues(new Uint8Array(16)), (x) =>
    x.toString(16).padStart(2, "0"),
  ).join("");
}
