import { get, post, del, patch } from "./client";

// Types
export type ImProviderType = "feishu" | "weixin" | "wechat" | "webhook";
export type ConnectionState =
  | "disconnected"
  | "connecting"
  | "connected"
  | "reconnecting"
  | "authentication_required"
  | "failed";

export type ImProviderAgentMode = "manager" | "direct";
export type ImProviderSecurityMode =
  | "owner_manager"
  | "workspace_scoped"
  | "strict_application";
export type ImProviderManagerSessionScope = "unified" | "per_conversation";
export type NonOwnerDmPolicy = "deny" | "allow" | "create_group";
export type GroupThreadAutoFollowPolicy = "mention_only" | "auto_selective";
export type GroupThreadTriageMode = "lightweight" | "direct_no_action";

export interface GroupThreadAutoFollowConfig {
  policy?: GroupThreadAutoFollowPolicy;
  triage_mode?: GroupThreadTriageMode;
  debounce_ms?: number;
  confidence_threshold?: number;
  idle_ttl_hours?: number;
  allow_non_owner_worker_relay?: boolean;
}

export interface ImProviderConfig {
  id: string;
  provider_type: ImProviderType;
  display_name: string;
  enabled: boolean;
  base_url?: string;
  app_id?: string;
  secret_configured?: boolean;
  owner_open_id?: string;
  owner_auth_enabled?: boolean;
  non_owner_dm_policy?: NonOwnerDmPolicy;
  event_connection_enabled: boolean;
  event_types: string[];
  agent_config?: {
    mode?: ImProviderAgentMode;
    security_mode?: ImProviderSecurityMode;
    workspace_allowed_paths?: string[];
    manager_session_scope?: ImProviderManagerSessionScope;
    manager_workspace?: string;
    manager_max_concurrency?: number;
    chat_max_concurrency?: number;
    manager_show_worker_progress_card?: boolean;
    group_reply_in_thread?: boolean;
    runner?: string;
    work_dir?: string;
    base_instructions?: string;
    developer_instructions?: string;
    user_instructions?: string;
  };
  group_thread_auto_follow?: GroupThreadAutoFollowConfig;
  created_at: number;
  updated_at: number;
}

export interface ExternalCliAdapterConfig {
  executable?: string;
  args?: string[];
  env?: Record<string, string>;
  profile?: string;
  profileV2?: string;
  model?: string;
  sandbox?: string;
  approvalPolicy?: string;
  permissionMode?: string;
  reasoningEffort?: string;
  reasoningSummary?: string;
  dangerFullAccess?: boolean;
  dangerouslyBypassHookTrust?: boolean;
  strictConfig?: boolean;
  skipGitRepoCheck?: boolean;
  ignoreUserConfig?: boolean;
  ignoreRules?: boolean;
  oss?: boolean;
  localProvider?: string;
  outputSchema?: string;
  color?: string;
  addDirs?: string[];
  configOverrides?: string[];
  enableFeatures?: string[];
  disableFeatures?: string[];
  search?: boolean;
  ephemeral?: boolean;
  timeoutSecs?: number;

}

export interface ExternalCliAgentSettings {
  enabled: boolean;
  adapter: string;
  instructions?: string;
  adapterConfig: ExternalCliAdapterConfig;
  /** @deprecated Retained for config compatibility; Bifrost no longer injects tool context. */
  injectBifrostTools: boolean;
  skillPaths: string[];
  deliveryMode: "no_im" | "final_reply" | "progress_card";
}

export interface ExternalCliChannelSettings {
  enabled?: boolean;
  runnerId?: string;
  deliveryMode?: "no_im" | "final_reply" | "progress_card";
}

export interface ExternalCliGatewayConfig {
  version: number;
  defaultRunnerId: string;
  runners: Record<string, ExternalCliAgentSettings>;
  channels: Record<string, ExternalCliChannelSettings>;
}

export interface ExternalCliEffectiveConfig {
  providerId?: string;
  runnerId: string;
  settings: ExternalCliAgentSettings;
  sources: Record<string, string>;
}

export interface ExternalCliRunResult {
  runId: string;
  sessionKey?: string;
  runtime: string;
  adapter: string;
  status: string;
  exitCode?: number;
  response: string;
  startedAt: number;
  finishedAt: number;
  durationMs: number;
  events: Array<{ eventType: string; content: string; title?: string; raw?: unknown }>;
  metadata?: Record<string, string>;
  artifacts: {
    runDir: string;
    prompt: string;
    commandSnapshot: string;
    stdout: string;
    stderr: string;
    normalizedEvents: string;
    lastMessage: string;
  };
}

export interface ImTarget {
  id: string;
  provider_id: string;
  display_name: string;
  receive_id_type: string;
  receive_id: string;
  default_msg_type: string;
  enabled: boolean;
  created_at: number;
  updated_at: number;
}

export type MessageTargetMode =
  | "source_thread"
  | "source_user"
  | "owner"
  | "configured_target";

export interface ImMessageChannelBinding {
  provider_id: string;
  target_id: string;
  target_mode: MessageTargetMode;
}

export interface ImProviderPolicy {
  policy_id: string;
  provider_id: string;
  provider_type: ImProviderType;
  identity_key_type: string;
  identity_key_masked: string;
  status: string;
  permissions: string[];
  script_policy_binding?: {
    shell_policy_ids: string[];
    default_policy_id?: string;
    allow_script_text: boolean;
    allow_script_file: boolean;
  };
  created_at: number;
  updated_at: number;
}

export interface ImRoute {
  id: string;
  provider_id: string;
  name: string;
  enabled: boolean;
  event_type: string;
  matcher: {
    chat_ids: string[];
    user_ids: string[];
    keyword?: string;
    regex?: string;
  };
  action: {
    type: string;
    script_text?: string;
    script_file?: string;
    cwd?: string;
    env?: Record<string, string>;
    reply_target: string;
    reply_mode: string;
  };
  timeout_ms: number;
  max_output_bytes: number;
  created_at: number;
  updated_at: number;
}

export type ManagerScheduleSessionMode =
  | "manager_session"
  | "isolated_manager";
export type ManagerScheduleDeliveryMode =
  | "auto"
  | "always"
  | "on_failure_only"
  | "silent";
export type ScheduleMisfirePolicy = "skip" | "coalesce_one";

export interface SchedulePreflightCheck {
  script_text?: string;
  script_file?: string;
  cwd?: string;
  env?: Record<string, string>;
  timeout_ms?: number;
  max_output_bytes?: number;
}

export interface ScheduleManagerTask {
  prompt: string;
  parent_session_key?: string;
  session_mode?: ManagerScheduleSessionMode;
  reset_session_each_run?: boolean;
  delivery_mode?: ManagerScheduleDeliveryMode;
  runner_id?: string;
  model?: string;
  reasoning_effort?: string;
  work_dir?: string;
  conversation_ref?: {
    adapter: string;
    conversationId?: string;
    threadId?: string;
    updatedAt?: number;
  };
  preflight?: SchedulePreflightCheck;
}

export interface ImSchedule {
  id: string;
  name: string;
  enabled: boolean;
  idempotency_key?: string;
  message_channel?: ImMessageChannelBinding;
  trigger: {
    type: "cron" | "interval" | "once";
    expr?: string;
    timezone?: string;
    every_ms?: number;
    run_at?: number;
  };
  task_type?: "script" | "agent" | "manager";
  script: {
    script_text?: string;
    script_file?: string;
    cwd?: string;
    env?: Record<string, string>;
    delivery_mode?: ManagerScheduleDeliveryMode;
  };
  agent?: {
    prompt: string;
    runner_id?: string;
    initial_prompt?: string;
    session_key?: string;
    work_dir?: string;
    system_prompt?: string;
    adapter_config?: ExternalCliAdapterConfig;
    conversation_ref?: {
      adapter: string;
      conversationId?: string;
      threadId?: string;
      updatedAt?: number;
    };
  };
  manager?: ScheduleManagerTask;
  timeout_ms: number;
  max_output_bytes: number;
  concurrency_policy?: "forbid" | "skip_if_running" | "queue_one";
  misfire_policy?: ScheduleMisfirePolicy;
  misfire_grace_ms?: number;
  max_runs?: number;
  expires_at?: number;
  max_consecutive_failures?: number;
  retry?: {
    max_retries: number;
    delay_ms: number;
  };
  next_run_at?: number;
  last_run_at?: number;
  last_run_id?: string;
  last_run_status?: string;
  run_count?: number;
  consecutive_failures?: number;
  auto_paused_reason?: string;
  created_at: number;
  updated_at: number;
}

export interface ImTaskRun {
  run_id: string;
  trigger_source: string;
  route_id?: string;
  schedule_id?: string;
  provider_id?: string;
  target_id?: string;
  status: string;
  started_at: number;
  ended_at?: number;
  duration_ms?: number;
  exit_code?: number;
  input_preview?: string;
  stdout_preview?: string;
  stderr_preview?: string;
  stdout_digest?: string;
  stderr_digest?: string;
  error?: string;
  task_type?: "script" | "agent" | "manager";
  runner_id?: string;
  agent_final_response?: string;
  agent_tool_calls?: Array<{
    tool_name: string;
    arguments: string;
    result: string;
    success: boolean;
  }>;
  agent_plan_steps?: Array<{
    step: string;
    status: string;
  }>;
  delivery_status?: string;
  misfired?: boolean;
  scheduled_for_at?: number;
}

export interface ImEvent {
  event_id: string;
  provider_id: string;
  provider_type: string;
  event_type: string;
  source: {
    chat_id?: string;
    user_id?: string;
    message_id?: string;
  };
  message?: {
    text: string;
    mentions: string[];
    raw_type: string;
  };
  received_at: number;
}

export interface ConnectionStatus {
  state: ConnectionState;
  last_connected_at?: number;
  last_event_at?: number;
  reconnect_count: number;
  last_error?: string;
}

// API functions
const BASE = "/im-gateway";

// Providers
function providerPath(id: string): string {
  return `${BASE}/providers/${encodeURIComponent(id)}`;
}

export async function listProviders(): Promise<ImProviderConfig[]> {
  return get(`${BASE}/providers`);
}

export async function createProvider(
  data: Partial<ImProviderConfig> & { app_secret?: string },
): Promise<ImProviderConfig> {
  return post(`${BASE}/providers`, data);
}

export async function getProvider(id: string): Promise<ImProviderConfig> {
  return get(providerPath(id));
}

export async function updateProvider(
  id: string,
  data: Partial<ImProviderConfig> & { app_secret?: string },
): Promise<ImProviderConfig> {
  return patch(providerPath(id), data);
}

export async function deleteProvider(id: string): Promise<void> {
  return del(providerPath(id));
}

export async function getProviderStatus(
  id: string,
): Promise<ConnectionStatus> {
  return get(`${providerPath(id)}/status`);
}

export async function connectProvider(
  id: string,
): Promise<{ success: boolean; message?: string }> {
  return post(`${providerPath(id)}/connect`);
}

export async function disconnectProvider(
  id: string,
): Promise<{ success: boolean; message?: string }> {
  return post(`${providerPath(id)}/disconnect`);
}

export async function startWeixinLogin(
  id: string,
): Promise<{ success: boolean; scan_url: string; expires_in_seconds: number }> {
  return post(`${providerPath(id)}/weixin-login/start`, {});
}

export async function getWeixinLoginStatus(id: string): Promise<{
  success: boolean;
  status: "idle" | "pending" | "expired" | "confirmed" | "authorized";
  expires_at?: number;
  provider?: ImProviderConfig;
  account?: { account_id: string; user_id: string; base_url: string };
}> {
  return get(`${providerPath(id)}/weixin-login/status`);
}

export async function completeWeixinLogin(
  id: string,
): Promise<{
  success: boolean;
  provider: ImProviderConfig;
  account: { account_id: string; user_id: string; base_url: string };
}> {
  return post(`${providerPath(id)}/weixin-login/complete`, {});
}

export async function startFeishuSetup(
  data: { brand?: "feishu" | "lark" } = {},
): Promise<{
  success: boolean;
  session_id: string;
  verification_url: string;
  expires_at: number;
  expires_in_seconds: number;
  interval_seconds: number;
  brand: "feishu" | "lark";
}> {
  return post(`${BASE}/providers/feishu-setup/start`, data);
}

export async function getFeishuSetupStatus(sessionId: string): Promise<{
  success: boolean;
  status: "pending" | "expired" | "confirmed";
  app_id?: string;
  secret_configured?: boolean;
  owner_open_id?: string;
  brand?: "feishu" | "lark";
  base_url?: string;
  expires_at?: number;
  interval_seconds?: number;
}> {
  return get(`${BASE}/providers/feishu-setup/${encodeURIComponent(sessionId)}/status`);
}

export async function createFeishuSetupProvider(
  sessionId: string,
  data: Partial<ImProviderConfig>,
): Promise<{ success: boolean; provider: ImProviderConfig }> {
  return post(`${BASE}/providers/feishu-setup/${encodeURIComponent(sessionId)}/provider`, data);
}

export type OwnerGrantScope =
  | "multi_use"
  | "session_always"
  | "thread_session"
  | "always";
export type OwnerGrantRiskTier =
  | "public_read"
  | "write"
  | "sensitive_read"
  | "critical_sensitive";

export interface ImOwnerGrant {
  grant_id: string;
  provider_id: string;
  chat_id?: string;
  requester_open_id: string;
  granted_by_open_id: string;
  scope: OwnerGrantScope;
  thread_scope_key?: string;
  session_key?: string;
  risk_tier: OwnerGrantRiskTier;
  action_pattern: string;
  summary: string;
  max_uses?: number;
  use_count?: number;
  created_at: number;
}

export function effectiveOwnerAuthEnabled(
  provider?: Pick<ImProviderConfig, "owner_auth_enabled">,
): boolean {
  return provider?.owner_auth_enabled !== false;
}

export function effectiveNonOwnerDmPolicy(
  provider?: Pick<ImProviderConfig, "non_owner_dm_policy">,
): NonOwnerDmPolicy {
  const policy = provider?.non_owner_dm_policy;
  if (policy === "allow" || policy === "create_group" || policy === "deny") {
    return policy;
  }
  return "deny";
}

export async function listOwnerGrants(
  providerId: string,
): Promise<ImOwnerGrant[]> {
  return get(`${providerPath(providerId)}/owner-grants`);
}

export async function revokeOwnerGrant(
  providerId: string,
  grantId: string,
): Promise<{ success: boolean }> {
  return del(
    `${providerPath(providerId)}/owner-grants/${encodeURIComponent(grantId)}`,
  );
}

export async function clearOwnerGrants(
  providerId: string,
): Promise<{ success: boolean; removed: number }> {
  return del(`${providerPath(providerId)}/owner-grants`);
}

export async function getProviderPolicy(
  id: string,
): Promise<ImProviderPolicy> {
  return get(`${providerPath(id)}/policy`);
}

export async function updateProviderPolicy(
  id: string,
  data: Partial<ImProviderPolicy>,
): Promise<ImProviderPolicy> {
  return patch(`${providerPath(id)}/policy`, data);
}

export async function getExternalCliConfig(): Promise<ExternalCliGatewayConfig> {
  return get(`${BASE}/chat/config`);
}

export async function updateExternalCliConfig(
  data: ExternalCliGatewayConfig,
): Promise<ExternalCliGatewayConfig> {
  return patch(`${BASE}/chat/config`, data);
}

export async function getExternalCliChannel(
  providerId: string,
): Promise<{
  providerId: string;
  override?: ExternalCliChannelSettings;
  effective: ExternalCliEffectiveConfig;
}> {
  return get(`${BASE}/chat/config/channels/${encodeURIComponent(providerId)}`);
}

export async function updateExternalCliChannel(
  providerId: string,
  data: ExternalCliChannelSettings,
): Promise<{
  providerId: string;
  override?: ExternalCliChannelSettings;
  effective: ExternalCliEffectiveConfig;
}> {
  return patch(`${BASE}/chat/config/channels/${encodeURIComponent(providerId)}`, data);
}

export async function runExternalCliChat(data: {
  message: string;
  operation?: string;
  params?: Record<string, unknown>;
  providerId?: string;
  sessionKey?: string;
  adapter?: string;
  workDir?: string;
  instructions?: string;
  adapterConfig?: ExternalCliAdapterConfig;
}): Promise<ExternalCliRunResult> {
  return post(`${BASE}/chat`, data);
}







// Targets
export async function listTargets(): Promise<ImTarget[]> {
  return get(`${BASE}/targets`);
}

export async function createTarget(
  data: Partial<ImTarget>,
): Promise<ImTarget> {
  return post(`${BASE}/targets`, data);
}

export async function updateTarget(
  id: string,
  data: Partial<ImTarget>,
): Promise<ImTarget> {
  return patch(`${BASE}/targets/${id}`, data);
}

export async function deleteTarget(id: string): Promise<void> {
  return del(`${BASE}/targets/${id}`);
}

// Messages
export async function sendMessage(data: {
  target_id: string;
  msg_type?: string;
  card?: unknown;
  text?: string;
}): Promise<{ message_id: string; request_id: string }> {
  return post(`${BASE}/messages/send`, data);
}

// Routes
export async function listRoutes(): Promise<ImRoute[]> {
  return get(`${BASE}/routes`);
}

export async function createRoute(data: Partial<ImRoute>): Promise<ImRoute> {
  return post(`${BASE}/routes`, data);
}

export async function updateRoute(
  id: string,
  data: Partial<ImRoute>,
): Promise<ImRoute> {
  return patch(`${BASE}/routes/${id}`, data);
}

export async function deleteRoute(id: string): Promise<void> {
  return del(`${BASE}/routes/${id}`);
}

export async function pauseRoute(id: string): Promise<ImRoute> {
  return post(`${BASE}/routes/${id}/pause`, {});
}

export async function resumeRoute(id: string): Promise<ImRoute> {
  return post(`${BASE}/routes/${id}/resume`, {});
}

// Schedules
export async function listSchedules(): Promise<ImSchedule[]> {
  return get(`${BASE}/schedules`);
}

export async function createSchedule(
  data: Partial<ImSchedule>,
): Promise<ImSchedule> {
  return post(`${BASE}/schedules`, data);
}

export interface ImSchedulePreview {
  schedule: ImSchedule;
  upcoming_run_times: number[];
}

export async function previewSchedule(
  data: Partial<ImSchedule>,
): Promise<ImSchedulePreview> {
  return post(`${BASE}/schedules/preview`, data);
}

export async function updateSchedule(
  id: string,
  data: Partial<ImSchedule>,
): Promise<ImSchedule> {
  return patch(`${BASE}/schedules/${id}`, data);
}

export async function deleteSchedule(id: string): Promise<void> {
  return del(`${BASE}/schedules/${id}`);
}

export async function pauseSchedule(id: string): Promise<ImSchedule> {
  return post(`${BASE}/schedules/${id}/pause`, {});
}

export async function resumeSchedule(id: string): Promise<ImSchedule> {
  return post(`${BASE}/schedules/${id}/resume`, {});
}

export async function runSchedule(id: string): Promise<ImTaskRun> {
  return post(`${BASE}/schedules/${id}/run`, {});
}

export async function getScheduleRuns(id: string): Promise<ImTaskRun[]> {
  return get(`${BASE}/schedules/${id}/runs`);
}

// History
export async function listHistoryEvents(): Promise<ImEvent[]> {
  return get(`${BASE}/history/events`);
}

export async function listHistoryRuns(): Promise<ImTaskRun[]> {
  return get(`${BASE}/history/runs`);
}
// Legacy records remain visible for migration/history, but are never offered for execution.
export function isRetiredRunnerAdapter(adapter: string): boolean {
  return ["chatgpt_web", "gpt_web", "chatgptweb", "gptweb"].includes(
    adapter.trim().toLowerCase().replace(/[- ]/g, "_"),
  );
}

export function selectableRunnerIds(
  config: ExternalCliGatewayConfig | null | undefined,
): string[] {
  return Object.entries(config?.runners || {})
    .filter(([, runner]) => !isRetiredRunnerAdapter(runner.adapter))
    .map(([id]) => id)
    .sort();
}

export function effectiveProviderMode(
  provider: Pick<ImProviderConfig, "agent_config"> | null | undefined,
): ImProviderAgentMode {
  return provider?.agent_config?.mode === "direct" ? "direct" : "manager";
}

export function effectiveSecurityMode(
  provider: Pick<ImProviderConfig, "agent_config"> | null | undefined,
): ImProviderSecurityMode {
  const mode = provider?.agent_config?.security_mode;
  if (mode === "strict_application" || mode === "workspace_scoped") {
    return mode;
  }
  return "owner_manager";
}

export function effectiveWorkspaceAllowedPaths(
  provider: Pick<ImProviderConfig, "agent_config"> | null | undefined,
): string[] {
  const raw = provider?.agent_config?.workspace_allowed_paths;
  if (!Array.isArray(raw)) return [];
  const seen = new Set<string>();
  const result: string[] = [];
  for (const item of raw) {
    if (typeof item !== "string") continue;
    const trimmed = item.trim().replace(/[\\/]+$/, (m, offset, str) =>
      offset === 0 && str.length === m.length ? m : "",
    );
    if (!trimmed || seen.has(trimmed)) continue;
    seen.add(trimmed);
    result.push(trimmed);
  }
  return result;
}

export function effectiveManagerSessionScope(
  provider: Pick<ImProviderConfig, "agent_config"> | null | undefined,
): ImProviderManagerSessionScope {
  return provider?.agent_config?.manager_session_scope === "unified"
    ? "unified"
    : "per_conversation";
}

export function effectiveGroupReplyInThread(
  provider: Pick<ImProviderConfig, "agent_config"> | null | undefined,
): boolean {
  return provider?.agent_config?.group_reply_in_thread ?? true;
}

export function effectiveGroupThreadAutoFollow(
  provider: Pick<ImProviderConfig, "group_thread_auto_follow"> | null | undefined,
): Required<GroupThreadAutoFollowConfig> {
  const raw = provider?.group_thread_auto_follow;
  const policy: GroupThreadAutoFollowPolicy =
    raw?.policy === "auto_selective" ? "auto_selective" : "mention_only";
  const triage_mode: GroupThreadTriageMode =
    raw?.triage_mode === "direct_no_action" ? "direct_no_action" : "lightweight";
  const debounce_ms =
    typeof raw?.debounce_ms === "number" && Number.isFinite(raw.debounce_ms)
      ? Math.min(30000, Math.max(0, Math.round(raw.debounce_ms)))
      : 2000;
  const confidence_threshold =
    typeof raw?.confidence_threshold === "number" && Number.isFinite(raw.confidence_threshold)
      ? Math.min(1, Math.max(0, raw.confidence_threshold))
      : 0.7;
  const idle_ttl_hours =
    typeof raw?.idle_ttl_hours === "number" && Number.isFinite(raw.idle_ttl_hours)
      ? Math.min(720, Math.max(1, Math.round(raw.idle_ttl_hours)))
      : 24;
  const allow_non_owner_worker_relay = Boolean(raw?.allow_non_owner_worker_relay);
  return {
    policy,
    triage_mode,
    debounce_ms,
    confidence_threshold,
    idle_ttl_hours,
    allow_non_owner_worker_relay,
  };
}

// ─── Agent Manager API ───────────────────────────────────────────────────────

export type ManagerTaskStatus =
  | "queued"
  | "running"
  | "needs_input"
  | "completed"
  | "failed"
  | "stopped"
  | "archived";

export interface PendingWorkerQuestion {
  question: string;
  options: string[];
  choiceCardMessageId?: string;
  createdAt: number;
}

export interface ManagerTask {
  taskId: string;
  providerId: string;
  parentSessionKey: string;
  workerSessionKey: string;
  name: string;
  role: "worker" | "adopted";
  depth: number;
  runnerId: string;
  adapter: string;
  model?: string;
  reasoningEffort?: string;
  prompt: string;
  workDir: string;
  sourceRepoDir?: string;
  worktreePath?: string;
  worktreeBranch?: string;
  deviceSelector?: string;
  deviceName?: string;
  remoteCallId?: string;
  status: ManagerTaskStatus;
  imReceiveIdType?: string;
  imReceiveId?: string;
  progressCardMessageId?: string;
  showProgressCard: boolean;
  notifyParent: boolean;
  pendingQuestion?: PendingWorkerQuestion;
  latestRunId?: string;
  summary?: string;
  error?: string;
  lastEventSummary?: string;
  adoptedExternalSessionId?: string;
  createdAt: number;
  updatedAt: number;
  startedAt?: number;
  finishedAt?: number;
}

export interface ManagerTaskEvent {
  id: number;
  taskId: string;
  eventType: string;
  title?: string;
  content: string;
  createdAt: number;
}

export interface ManagerWorkspaceInfo {
  providerId: string;
  displayName: string;
  mode: ImProviderAgentMode;
  workspacePath: string;
  isCustomWorkspace: boolean;
  exists: boolean;
  maxConcurrency: number;
  showWorkerProgressCard: boolean;
  defaultTargetWorkDir?: string;
  files: string[];
  activeTaskCount: number;
  totalTaskCount: number;
}

export interface LocalCliSessionEntry {
  adapter: string;
  id: string;
  title: string;
  datetime: string;
  updatedAtMillis: number;
}

export interface ManagedDeviceInfo {
  id: string;
  deviceName: string;
  platform: string;
  isLocal: boolean;
  relayUrl?: string;
  grantMode?: string;
  authMethod?: string;
  connectedAt?: number;
  expiresAt?: string;
  expired: boolean;
}

export interface SpawnManagerTaskRequest {
  prompt: string;
  name?: string;
  providerId?: string;
  parentSessionKey?: string;
  runnerId?: string;
  model?: string;
  reasoningEffort?: string;
  workDir?: string;
  worktree?: boolean;
  branch?: string;
  device?: string;
  silent?: boolean;
  notifyParent?: boolean;
  timeoutSecs?: number;
}

export async function listManagerWorkspaces(): Promise<ManagerWorkspaceInfo[]> {
  const res = await get<{ workspaces: ManagerWorkspaceInfo[] }>(
    `${BASE}/manager/workspaces`,
  );
  return res.workspaces || [];
}

export async function getManagerWorkspace(providerId: string): Promise<{
  workspace: ManagerWorkspaceInfo;
  agentsMd?: string;
  memoryMd?: string;
  userMd?: string;
}> {
  return get(`${BASE}/manager/workspaces/${encodeURIComponent(providerId)}`);
}

export async function listManagerTasks(params?: {
  providerId?: string;
  status?: string;
  includeArchived?: boolean;
  limit?: number;
}): Promise<ManagerTask[]> {
  const search = new URLSearchParams();
  if (params?.providerId) search.set("provider_id", params.providerId);
  if (params?.status) search.set("status", params.status);
  if (params?.includeArchived) search.set("include_archived", "true");
  if (params?.limit) search.set("limit", String(params.limit));
  const qs = search.toString();
  const res = await get<{ tasks: ManagerTask[] }>(
    `${BASE}/manager/tasks${qs ? `?${qs}` : ""}`,
  );
  return res.tasks || [];
}

export async function getManagerTask(taskId: string): Promise<{
  task: ManagerTask;
  events: ManagerTaskEvent[];
  queuedFollowUpCount?: number;
  queuedFollowUps?: string[];
}> {
  return get(`${BASE}/manager/tasks/${encodeURIComponent(taskId)}`);
}

export async function getManagerTaskLogs(
  taskId: string,
  limit = 50,
): Promise<{ taskId: string; status: ManagerTaskStatus; events: ManagerTaskEvent[] }> {
  return get(
    `${BASE}/manager/tasks/${encodeURIComponent(taskId)}/logs?limit=${limit}`,
  );
}

export async function spawnManagerTask(
  payload: SpawnManagerTaskRequest,
): Promise<{ success: boolean; task: ManagerTask }> {
  return post(`${BASE}/manager/tasks/spawn`, payload);
}

export type WorkerSendMode = "steer" | "queue";

export async function sendManagerTaskMessage(
  taskId: string,
  message: string,
  options?: {
    mode?: WorkerSendMode;
    model?: string;
    reasoningEffort?: string;
    timeoutSecs?: number;
  },
): Promise<{
  success: boolean;
  delivery: string;
  queuePosition?: number;
  task?: ManagerTask;
}> {
  return post(`${BASE}/manager/tasks/${encodeURIComponent(taskId)}/send`, {
    message,
    mode: options?.mode ?? "steer",
    ...(options?.model ? { model: options.model } : {}),
    ...(options?.reasoningEffort
      ? { reasoningEffort: options.reasoningEffort }
      : {}),
    ...(options?.timeoutSecs ? { timeoutSecs: options.timeoutSecs } : {}),
  });
}

export async function guideManagerTask(
  taskId: string,
  message: string,
): Promise<{ success: boolean; delivery: string }> {
  return post(`${BASE}/manager/tasks/${encodeURIComponent(taskId)}/guide`, {
    message,
  });
}

export async function stopManagerTask(
  taskId: string,
): Promise<{
  success: boolean;
  aborted: boolean;
  clearedQueuedCount?: number;
  task: ManagerTask;
}> {
  return post(`${BASE}/manager/tasks/${encodeURIComponent(taskId)}/stop`, {});
}

export async function retryManagerTask(
  taskId: string,
  payload?: {
    prompt?: string;
    model?: string;
    reasoningEffort?: string;
    timeoutSecs?: number;
  },
): Promise<{ success: boolean; delivery: string; task: ManagerTask }> {
  return post(
    `${BASE}/manager/tasks/${encodeURIComponent(taskId)}/retry`,
    payload ?? {},
  );
}

export async function archiveManagerTask(
  taskId: string,
  cleanupWorktree = false,
): Promise<{ success: boolean; worktreeRemoved: boolean; task: ManagerTask }> {
  return post(`${BASE}/manager/tasks/${encodeURIComponent(taskId)}/archive`, {
    cleanupWorktree,
  });
}

export async function archiveFinishedManagerTasks(payload?: {
  providerId?: string;
  cleanupWorktree?: boolean;
}): Promise<{
  success: boolean;
  archivedCount: number;
  worktreesRemoved: number;
  taskIds: string[];
}> {
  return post(`${BASE}/manager/tasks/archive-finished`, payload ?? {});
}

export async function deleteManagerTask(
  taskId: string,
  options?: { force?: boolean; cleanupWorktree?: boolean },
): Promise<{ success: boolean; taskId: string; worktreeRemoved: boolean }> {
  const params = new URLSearchParams();
  if (options?.force) params.set("force", "true");
  if (options?.cleanupWorktree) params.set("cleanup_worktree", "true");
  const suffix = params.toString() ? `?${params.toString()}` : "";
  return del(`${BASE}/manager/tasks/${encodeURIComponent(taskId)}${suffix}`);
}

export async function answerManagerTask(
  taskId: string,
  payload: { optionIndex?: number; answer?: string },
): Promise<{ success: boolean; choice: string; delivery: string }> {
  return post(
    `${BASE}/manager/tasks/${encodeURIComponent(taskId)}/answer`,
    payload,
  );
}

export async function listManagerLocalSessions(
  adapter?: string,
  limit = 20,
): Promise<{ sessions: LocalCliSessionEntry[]; warnings: string[] }> {
  const search = new URLSearchParams({ limit: String(limit) });
  if (adapter) search.set("adapter", adapter);
  return get(`${BASE}/manager/local-sessions?${search.toString()}`);
}

export async function adoptManagerLocalSession(payload: {
  externalSessionId: string;
  adapter: string;
  runnerId?: string;
  workDir?: string;
  name?: string;
  providerId?: string;
}): Promise<{ success: boolean; task: ManagerTask }> {
  return post(`${BASE}/manager/tasks/adopt`, payload);
}

export async function listManagerDevices(): Promise<ManagedDeviceInfo[]> {
  const res = await get<{ devices: ManagedDeviceInfo[] }>(
    `${BASE}/manager/devices`,
  );
  return res.devices || [];
}

export interface ManagerSchedulesSummary {
  total: number;
  active: number;
  paused: number;
  autoPaused: number;
  maxPerProvider: number;
}

export interface CreateManagerScheduleRequest {
  name: string;
  providerId?: string;
  targetId?: string;
  targetMode?: ImMessageChannelBinding["target_mode"];
  trigger: ImSchedule["trigger"];
  prompt: string;
  parentSessionKey?: string;
  sessionMode?: ManagerScheduleSessionMode;
  resetSessionEachRun?: boolean;
  deliveryMode?: ManagerScheduleDeliveryMode;
  misfirePolicy?: ScheduleMisfirePolicy;
  misfireGraceMs?: number;
  concurrencyPolicy?: ImSchedule["concurrency_policy"];
  runnerId?: string;
  model?: string;
  reasoningEffort?: string;
  workDir?: string;
  preflight?: SchedulePreflightCheck;
  checkCmd?: string;
  checkScriptFile?: string;
  checkTimeoutSecs?: number;
  timeoutMs?: number;
  maxRuns?: number;
  expiresAt?: number;
  maxConsecutiveFailures?: number;
  idempotencyKey?: string;
  enabled?: boolean;
}

export interface ManagerSchedulePreviewResponse {
  schedule: ImSchedule;
  upcoming_run_times: number[];
  warnings?: string[];
}

export async function listManagerSchedules(params?: {
  providerId?: string;
  enabled?: boolean;
  taskType?: "manager" | "all";
}): Promise<{ schedules: ImSchedule[]; summary: ManagerSchedulesSummary }> {
  const search = new URLSearchParams();
  if (params?.providerId) search.set("provider_id", params.providerId);
  if (typeof params?.enabled === "boolean") {
    search.set("enabled", String(params.enabled));
  }
  if (params?.taskType) search.set("task_type", params.taskType);
  const suffix = search.toString() ? `?${search.toString()}` : "";
  return get(`${BASE}/manager/schedules${suffix}`);
}

export async function previewManagerSchedule(
  payload: CreateManagerScheduleRequest,
): Promise<ManagerSchedulePreviewResponse> {
  return post(`${BASE}/manager/schedules/preview`, payload);
}

export async function createManagerSchedule(
  payload: CreateManagerScheduleRequest,
): Promise<{ success: boolean; schedule: ImSchedule; idempotentReplay?: boolean }> {
  return post(`${BASE}/manager/schedules`, payload);
}

export async function getManagerSchedule(
  id: string,
): Promise<{ schedule: ImSchedule; runs: ImTaskRun[] }> {
  return get(`${BASE}/manager/schedules/${encodeURIComponent(id)}`);
}

export async function updateManagerSchedule(
  id: string,
  payload: Record<string, unknown>,
): Promise<{ success: boolean; schedule: ImSchedule }> {
  return patch(`${BASE}/manager/schedules/${encodeURIComponent(id)}`, payload);
}

export async function pauseManagerSchedule(
  id: string,
): Promise<{ success: boolean; schedule: ImSchedule }> {
  return post(`${BASE}/manager/schedules/${encodeURIComponent(id)}/pause`, {});
}

export async function resumeManagerSchedule(
  id: string,
): Promise<{ success: boolean; schedule: ImSchedule }> {
  return post(`${BASE}/manager/schedules/${encodeURIComponent(id)}/resume`, {});
}

export async function runManagerSchedule(
  id: string,
): Promise<{ success: boolean; run: ImTaskRun }> {
  return post(`${BASE}/manager/schedules/${encodeURIComponent(id)}/run`, {});
}

export async function deleteManagerSchedule(
  id: string,
): Promise<{ success: boolean }> {
  return del(`${BASE}/manager/schedules/${encodeURIComponent(id)}`);
}
