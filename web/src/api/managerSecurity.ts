import { get, post } from "./client";
import { isInvalidAdminCsrfMessage } from "./csrf";

const endpoint = "/im-gateway/manager/security";
export const projectName = /^[a-z][a-z0-9-]{0,47}$/;

export type PermissionMode = "application" | "development" | "management";
export type SecurityChange =
  | { op: "configure"; mode: "application" }
  | {
      op: "configure";
      mode: "development";
      project: string;
      ttlSeconds: number;
    }
  | { op: "configure"; mode: "management"; ttlSeconds: number }
  | { op: "revoke" }
  | { op: "bind" | "approve" | "reject"; id: string };

export interface PendingAction {
  id: string;
  subject: string;
  action: string;
  resource: string;
  parameters: string;
  risk: string;
  expiresAt: number;
}

export interface SecuritySnapshot {
  channel: "feishu" | "weixin";
  effective: boolean;
  verified: boolean;
  pairing: { id: string; expiresAt: number } | null;
  providerId: string;
  version: string;
  serverTime: number;
  mode: PermissionMode;
  project: string | null;
  owner: string | null;
  expiresAt: number | null;
  sandbox: { available: boolean; engine: string; detail: string };
  pending: PendingAction[];
  audit: {
    at: number;
    subject: string;
    action: string;
    resource: string;
    outcome: string;
  }[];
}

// Never send backend error bodies to the shared client's console logger.
// Preserve only the fixed CSRF marker used by its refresh interceptor.
function parseResponse(body: unknown, _headers: unknown, status?: number) {
  if (status && status >= 400) {
    return status === 403 &&
      typeof body === "string" &&
      isInvalidAdminCsrfMessage(body)
      ? "Missing or invalid admin CSRF token"
      : "Manager permission request failed";
  }
  return typeof body === "string" ? JSON.parse(body) : body;
}

function text(value: unknown): value is string {
  return (
    typeof value === "string" &&
    value.trim() !== "" &&
    !/[\u202a-\u202e\u2066-\u2069]/.test(value)
  );
}

function timestamp(value: unknown): value is number {
  return (
    typeof value === "number" &&
    Number.isSafeInteger(value) &&
    value > 0 &&
    value <= 8.64e15
  );
}

// A legacy or partial response must never enable a privileged control.
function validate(s: SecuritySnapshot, providerId: string) {
  if (
    !s ||
    s.providerId !== providerId ||
    !["feishu", "weixin"].includes(s.channel) ||
    typeof s.effective !== "boolean" ||
    typeof s.verified !== "boolean" ||
    (s.pairing !== null &&
      (!s.pairing ||
        !text(s.pairing.id) ||
        !timestamp(s.pairing.expiresAt) ||
        s.verified)) ||
    ((s.pairing || s.verified) && (s.mode !== "management" || !s.owner)) ||
    (s.effective && (!s.owner || (s.mode !== "development" && !s.verified))) ||
    !text(s.version) ||
    !timestamp(s.serverTime) ||
    (s.owner !== null && !text(s.owner)) ||
    !["application", "development", "management"].includes(s.mode) ||
    (s.mode === "application"
      ? s.expiresAt !== null
      : !timestamp(s.expiresAt)) ||
    (s.mode === "development"
      ? !text(s.project) || !projectName.test(s.project)
      : s.project !== null) ||
    typeof s.sandbox?.available !== "boolean" ||
    !text(s.sandbox.engine) ||
    !text(s.sandbox.detail) ||
    !Array.isArray(s.pending) ||
    !s.pending.every(
      (p) =>
        p &&
        [p.id, p.subject, p.action, p.resource, p.parameters, p.risk].every(
          text,
        ) &&
        timestamp(p.expiresAt),
    ) ||
    new Set(s.pending.map((p) => p.id)).size !== s.pending.length ||
    !Array.isArray(s.audit) ||
    !s.audit.every(
      (a) =>
        a &&
        timestamp(a.at) &&
        [a.subject, a.action, a.outcome].every(text) &&
        typeof a.resource === "string",
    )
  )
    throw new Error("Invalid Manager permissions snapshot");
  return s;
}

export async function readSecurity(providerId: string, signal: AbortSignal) {
  const snapshot = await get<SecuritySnapshot>(endpoint, {
    params: { providerId },
    signal,
    headers: { "Cache-Control": "no-store" },
    transformResponse: parseResponse,
  });
  return validate(snapshot, providerId);
}

export async function changeSecurity(
  { providerId, version }: SecuritySnapshot,
  change: SecurityChange,
) {
  const snapshot = await post<SecuritySnapshot>(
    endpoint,
    { ...change, providerId, version },
    {
      transformResponse: parseResponse,
    },
  );
  return validate(snapshot, providerId);
}
