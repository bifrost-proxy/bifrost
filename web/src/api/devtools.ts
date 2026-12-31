import { get, post } from './client';
import { buildWsUrl } from '../runtime';

export interface DebugPage {
  page_id: string;
  title?: string | null;
  url: string;
  origin: string;
  user_agent?: string | null;
  adapter: 'page_bridge';
  fidelity: 'fallback';
  state: 'candidate' | 'discoverable' | 'fallback_attached' | 'stale' | 'denied';
  mode: 'read' | 'control';
  last_seen_at_ms: number;
  capabilities: Record<string, string>;
  status_reason?: string | null;
  matched_rule?: {
    pattern: string;
    raw?: string | null;
    line?: number | null;
    evaluate_allowlist?: string[];
  } | null;
  traffic_ids?: string[];
  evaluate_allowlist?: string[];
  tab_id?: string | null;
  dom_version?: number;
  bridge_transport?: string | null;
  device_metrics?: Record<string, unknown> | null;
}

export interface DebugSession {
  session_id: string;
  page_id: string;
  adapter: 'page_bridge';
  mode: 'read' | 'control';
  state: string;
}

export interface DevtoolsSnapshot {
  page: DebugPage;
  scope?: 'full' | 'elements' | 'network' | 'storage' | 'console' | string;
  console: DebugConsoleMessage[];
  dom_snapshot?: string | null;
  dom_tree?: DebugDomNode | null;
  network: DebugNetworkEvent[];
  storage?: DebugStorageSnapshot | null;
}

export type DevtoolsLiveMessage =
  | { type: 'snapshot'; snapshot: DevtoolsSnapshot }
  | { type: 'console'; message: DebugConsoleMessage }
  | { type: 'network'; event: DebugNetworkEvent }
  | { type: 'node_selected'; node_id: number }
  | { type: 'disconnected'; page_id?: string; reason: string };

export interface DebugConsoleMessage {
  level: string;
  text: string;
  at_ms: number;
  args?: DebugConsoleValue[];
  raw?: string | null;
  msg_id?: number | null;
  source?: string | null;
  stack?: string | null;
}

export interface DebugConsoleValue {
  type: string;
  subtype?: string;
  preview?: string;
  raw?: string;
  value?: unknown;
  properties?: Array<{ name: string; value: DebugConsoleValue }>;
  overflow?: number;
}

export interface DebugNetworkEvent {
  url: string;
  method: string;
  status?: number | null;
  resource_type: string;
  at_ms: number;
  client_req_id?: string | null;
  local_req_id?: string | null;
  duration_ms?: number | null;
  size_bytes?: number | null;
  error_text?: string | null;
  traffic_id?: string | null;
  query_params?: Array<[string, string]>;
  request_headers?: Array<[string, string]>;
  response_headers?: Array<[string, string]>;
  from_cache?: boolean | null;
}

export interface DebugComputedStylesResult {
  node_id?: number | null;
  dom_version?: number;
  tag?: string;
  rect?: { x: number; y: number; width: number; height: number };
  box_model?: {
    margin?: string;
    border?: string;
    padding?: string;
    client_width?: number;
    client_height?: number;
    scroll_width?: number;
    scroll_height?: number;
    overflow_x?: boolean;
    overflow_y?: boolean;
  };
  occluded_by?: string | null;
  styles?: Record<string, string>;
}

export interface DebugStorageSnapshot {
  local_storage: Array<[string, string]>;
  session_storage: Array<[string, string]>;
  cookies: Array<[string, string]>;
}

export interface DebugDomNode {
  nodeId?: number;
  backendNodeId?: number;
  nodeName?: string;
  nodeType?: number;
  nodeValue?: string;
  attributes?: Record<string, string> | string[] | null;
  children?: DebugDomNode[];
  [key: string]: unknown;
}

export interface DevtoolsCommandResponse<T = unknown> {
  ok: boolean;
  result: T;
}

export async function listDevtoolsPages(online = true): Promise<DebugPage[]> {
  const res = await get<{ pages: DebugPage[] }>(`/devtools/pages?online=${online}`);
  return res.pages;
}

export async function openDevtoolsSession(pageId: string): Promise<DebugSession> {
  return post<DebugSession>('/devtools/sessions', { page_id: pageId });
}

export async function getDevtoolsSnapshot(sessionId: string): Promise<DevtoolsSnapshot> {
  return get<DevtoolsSnapshot>(`/devtools/sessions/${sessionId}/snapshot`);
}

export async function requestDevtoolsSnapshotRefresh(sessionId: string, scope = 'full'): Promise<void> {
  await post<{ ok: boolean }>(`/devtools/sessions/${sessionId}/refresh`, { scope });
}

export function buildDevtoolsSessionWsUrl(sessionId: string): string {
  return buildWsUrl(`/api/devtools/sessions/${encodeURIComponent(sessionId)}/ws`);
}

export async function findTrafficForDevtoolsRequest(clientReqId: string): Promise<string> {
  const res = await get<{ ok: boolean; traffic_id: string }>(
    `/devtools/network/traffic/${encodeURIComponent(clientReqId)}`,
  );
  return res.traffic_id;
}

export async function sendDevtoolsCommand(
  sessionId: string,
  command: string,
  params: unknown = {},
): Promise<DevtoolsCommandResponse> {
  return post<DevtoolsCommandResponse>(`/devtools/sessions/${sessionId}/commands`, { command, params });
}
