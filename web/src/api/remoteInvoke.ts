import { get, post, del, patch, put } from "./client";

export type WorkerState =
  | "disconnected"
  | "registering"
  | "connecting"
  | "connected"
  | "reconnecting";

export type GrantMode = "once" | "30m" | "1h" | "1d" | "permanent";
export type GrantScope =
  | "remote_query"
  | "remote_shell_exec"
  | "remote_shell_interactive";
export type FileAccessScope = "none" | "read" | "read_write";
export type AutomationScope = "none" | "observe" | "control";
export type PermissionState = "granted" | "denied" | "unknown" | "not_required";
export type PermissionTarget = "local" | "helper";
export type RemoteInvokeAuthMethod = "pair_code" | "ssh_publickey";

export interface PermissionItem {
  id: string;
  title: string;
  state: PermissionState;
  required_for: string;
  settings_url?: string;
  guidance: string;
}

export interface CarrierInfo {
  kind: string;
  display_name: string;
  executable_path: string;
  warning?: string;
}

export interface PermissionsReport {
  platform: string;
  carrier: CarrierInfo;
  computer_use_supported: boolean;
  computer_use_ready: boolean;
  items: PermissionItem[];
}

export interface InstalledBrowser {
  family: string;
  name: string;
  executable_path: string;
}

export interface DevToolsActivePortInfo {
  browser_name: string;
  port: number;
  ws_url: string;
  http_endpoint: string;
  file_path: string;
}

export interface ExtensionBridgeStatus {
  bifrost_extension_id: string;
  bifrost_extension_dir: string;
  bifrost_extension_extracted: boolean;
  bifrost_native_host_registered: boolean;
  codex_extension_installed: boolean;
  codex_compat_enabled: boolean;
  codex_backup_exists: boolean;
  bridge_connected: boolean;
  bridge_mode?: "bifrost" | "codex_compat" | null;
  recommended_action: string;
  chrome_store_codex_url: string;
  edge_addons_codex_url: string;
}

export interface BrowserStatusReport {
  enabled: boolean;
  endpoint: string;
  connected: boolean;
  connection_mode?: string;
  browser_version?: string;
  open_tabs: number;
  installed_browsers: InstalledBrowser[];
  devtools_active_ports?: DevToolsActivePortInfo[];
  codex_extension_detected?: boolean;
  extension?: ExtensionBridgeStatus;
  setup_guidance?: string;
  managed_profile_dir: string;
}

export interface ComputerUseConfig {
  enabled: boolean;
  allowed_apps: string[];
  blocked_apps: string[];
  max_screenshot_width: number;
  max_actions_per_minute?: number;
  settle_ms?: number;
  block_high_risk_shortcuts?: boolean;
  require_app_approval?: boolean;
  enable_escape_abort?: boolean;
}

export interface BrowserOriginPolicy {
  origin: string;
  allow_read: boolean;
  allow_write: boolean;
  allow_upload: boolean;
  allow_download: boolean;
  allow_raw_cdp: boolean;
  allow_cookies: boolean;
}

export interface BrowserUseConfig {
  enabled: boolean;
  cdp_endpoint?: string | null;
  managed_cdp_port: number;
  preferred_browser: string;
  profile_dir?: string | null;
  use_bifrost_proxy: boolean;
  allowed_origins: string[];
  origin_policies?: BrowserOriginPolicy[];
  download_dir?: string | null;
  headless: boolean;
}

export interface AppApprovalsSnapshot {
  always: string[];
  session: string[];
  denied: string[];
  pending?: string[];
}

export type AppApprovalDecision = "always" | "session" | "deny" | "clear";

export interface AutomationConfig {
  computer_use: ComputerUseConfig;
  browser_use: BrowserUseConfig;
  onboarding: {
    dismissed: boolean;
    updated_at?: number | null;
  };
}

export interface AbortStatus {
  aborted: boolean;
  reason?: string | null;
  takeover_active?: boolean;
  escape_listener_active?: boolean;
}

export interface CuaHelperStatus {
  installed: boolean;
  app_path: string;
  bundle_id: string;
  bundle_version?: string | null;
  protocol_version?: number | null;
  required_protocol_version?: number;
  upgrade_required?: boolean;
  signed: boolean;
  running: boolean;
  pid?: number | null;
  accessibility_trusted: boolean;
  screen_recording_granted: boolean;
  automation_permission?: PermissionState;
  overlay_available: boolean;
}

export interface AutomationReplRequest {
  code?: string;
  session_id?: string;
  reset?: boolean;
  close?: boolean;
  timeout_ms?: number;
  endpoint?: string;
  include_docs?: boolean;
  docs_topic?: string;
}

export type AgentKind =
  | "codex"
  | "traex"
  | "trae"
  | "trae-cn"
  | "claude-code"
  | "cursor"
  | "opencode";

export interface AgentMcpStatus {
  id: AgentKind;
  name: string;
  config_path: string;
  config_format: "toml" | "json" | string;
  detected: boolean;
  config_exists: boolean;
  registered: boolean;
  command?: string;
  args?: string[];
  mode?: "repl" | "full" | "custom" | string;
  error?: string;
}

export interface AgentMcpStatusResponse {
  agents: AgentMcpStatus[];
  detected_count: number;
  registered_count: number;
}

export interface AgentMcpApplyItem {
  id: AgentKind;
  name: string;
  config_path: string;
  action: string;
  changed: boolean;
  detected: boolean;
  registered: boolean;
  error?: string;
}

export interface AgentMcpApplyReport {
  mode: string;
  command: string;
  args: string[];
  uninstall: boolean;
  dry_run: boolean;
  results: AgentMcpApplyItem[];
  agents: AgentMcpStatus[];
}

export interface AutomationStatusReport {
  permissions: PermissionsReport;
  browser: BrowserStatusReport;
  config: AutomationConfig;
  abort: AbortStatus;
  approvals?: AppApprovalsSnapshot;
  cua_helper?: CuaHelperStatus;
  local_agents?: AgentMcpStatus[];
  should_prompt_onboarding: boolean;
}

export interface DiscoverySession {
  session_id: string;
  pair_code: string;
  expires_at: number;
  created_at: number;
}

export interface CallerInfo {
  fingerprint: string;
  display_name?: string;
  user_agent?: string;
  source_ip?: string;
  platform?: string;
}

export interface CommandSummary {
  command_preview: string;
  masked_args_json?: string;
  payload_digest?: string;
  payload_size?: number;
}

export interface RemoteCommand {
  kind?: string;
  command: string;
  args_json?: string;
  query?: {
    type?: string;
    args?: unknown;
  } | null;
}

export interface PairingRequest {
  pairing_id: string;
  caller_info: CallerInfo;
  command_summary: CommandSummary;
  command: RemoteCommand;
  caller_pubkey: string;
}

export interface RemoteInvokeStatus {
  state: string;
  discovery_session: DiscoverySession | null;
  pending_pairings_count: number;
  active_call_ids: string[];
}

export interface ClientIdentity {
  instance_id: string;
  device_name: string;
  platform: string;
}

export interface DiscoveryEnterResponse {
  success: boolean;
  session: DiscoverySession;
}

export interface DiscoveryRefreshResponse {
  success: boolean;
  session: DiscoverySession;
}

export interface PendingPairingsResponse {
  pairings: PairingRequest[];
}

export interface ApproveResponse {
  success: boolean;
  data: unknown;
}

export async function getRemoteInvokeStatus(): Promise<RemoteInvokeStatus> {
  return get<RemoteInvokeStatus>("/remote-invoke/status");
}

export async function getClientIdentity(): Promise<ClientIdentity> {
  return get<ClientIdentity>("/remote-invoke/identity");
}

export async function enterDiscoveryMode(): Promise<DiscoveryEnterResponse> {
  return post<DiscoveryEnterResponse>("/remote-invoke/discovery/enter");
}

export async function exitDiscoveryMode(): Promise<{ success: boolean }> {
  return post<{ success: boolean }>("/remote-invoke/discovery/exit");
}

export async function refreshPairCode(): Promise<DiscoveryRefreshResponse> {
  return post<DiscoveryRefreshResponse>("/remote-invoke/discovery/refresh");
}

export async function getPendingPairings(): Promise<PendingPairingsResponse> {
  return get<PendingPairingsResponse>("/remote-invoke/pairings/pending");
}

export interface PairingApprovalInput {
  grant_mode: GrantMode;
  grant_scope?: GrantScope;
  policy_binding?: Record<string, unknown> | null;
  interactive_allowed?: boolean;
  stdin_allowed?: boolean;
  file_access?: FileAccessScope;
  computer_use?: AutomationScope;
  browser_use?: AutomationScope;
}

export async function approvePairing(
  pairingId: string,
  input: GrantMode | PairingApprovalInput,
): Promise<ApproveResponse> {
  const payload: PairingApprovalInput =
    typeof input === "string" ? { grant_mode: input } : input;
  return post<ApproveResponse>(`/remote-invoke/pairings/${pairingId}/approve`, payload);
}

export async function rejectPairing(
  pairingId: string,
): Promise<ApproveResponse> {
  return post<ApproveResponse>(`/remote-invoke/pairings/${pairingId}/reject`);
}

export interface Grant {
  grant_id: string;
  client_instance_id: string;
  caller_fingerprint: string;
  caller_display_name?: string;
  label?: string;
  os_version?: string;
  arch?: string;
  auth_method?: RemoteInvokeAuthMethod | string;
  ssh_key_id?: string | null;
  ssh_key_fingerprint?: string | null;
  grant_mode: GrantMode;
  grant_scope: string;
  status: string;
  created_at: number;
  first_connected_at?: number;
  first_authorized_at: number;
  expires_at: number | null;
  last_command_at?: number | null;
  last_used_at: number | null;
  max_calls: number;
  remaining_calls: number;
  use_count: number;
  policy_binding?: Record<string, unknown> | null;
  shell_policy_set_version_snapshot?: number | null;
  interactive_allowed?: boolean | null;
  stdin_allowed?: boolean | null;
  file_access?: FileAccessScope;
  computer_use?: AutomationScope;
  browser_use?: AutomationScope;
}

export interface GrantsListResponse {
  grants: Grant[];
}

export interface Call {
  call_id: string;
  grant_id: string;
  client_instance_id: string;
  caller_fingerprint: string;
  caller_display_name?: string;
  auth_method?: RemoteInvokeAuthMethod | string;
  ssh_key_id?: string | null;
  ssh_key_fingerprint?: string | null;
  caller_info_json?: Record<string, unknown> | string | null;
  command: RemoteCommand;
  command_summary: { command_preview: string; masked_args_json?: string | null };
  command_kind?: string;
  command_detail?: Record<string, unknown>;
  status: string;
  source_ip?: string;
  created_at: number;
  started_at: number;
  finished_at: number | null;
  ended_at: number | null;
  exit_code: number | null;
  duration_ms: number | null;
  bytes_in?: number | null;
  bytes_out?: number | null;
  policy_id?: string | null;
  exec_mode?: string | null;
}

export interface CallsListResponse {
  calls: Call[];
  next_cursor?: number | null;
  limit?: number;
}

export interface CallDetailResponse {
  call: Call;
}

export function getCallArgsPreviewSource(
  call: Pick<Call, "command_summary" | "command">,
): string | null {
  const summaryArgs = call.command_summary?.masked_args_json?.trim();
  if (summaryArgs) {
    return summaryArgs;
  }

  const commandArgs = call.command?.args_json?.trim();
  if (commandArgs) {
    return commandArgs;
  }

  const queryArgs = call.command?.query?.args;
  if (queryArgs == null) {
    return null;
  }

  try {
    return JSON.stringify(queryArgs);
  } catch {
    return null;
  }
}

export async function listGrants(): Promise<GrantsListResponse> {
  return get<GrantsListResponse>("/remote-invoke/grants");
}

export async function updateGrant(
  grantId: string,
  updates: Record<string, unknown>,
): Promise<{ success: boolean; data: unknown }> {
  return patch<{ success: boolean; data: unknown }>(`/remote-invoke/grants/${grantId}`, updates);
}

export async function revokeGrant(
  grantId: string,
): Promise<{ success: boolean }> {
  return del<{ success: boolean }>(`/remote-invoke/grants/${grantId}`);
}

export async function listCalls(params?: {
  limit?: number;
  before?: number | null;
}): Promise<CallsListResponse> {
  const search = new URLSearchParams();
  if (params?.limit != null) {
    search.set("limit", String(params.limit));
  }
  if (params?.before != null) {
    search.set("before", String(params.before));
  }
  const query = search.toString();
  return get<CallsListResponse>(`/remote-invoke/calls${query ? `?${query}` : ""}`);
}

export async function clearCalls(): Promise<{ success: boolean; removed: number }> {
  return del<{ success: boolean; removed: number }>("/remote-invoke/calls");
}

export async function getCall(
  callId: string,
): Promise<CallDetailResponse> {
  return get<CallDetailResponse>(`/remote-invoke/calls/${callId}`);
}

export async function getAutomationStatus(): Promise<AutomationStatusReport> {
  return get<AutomationStatusReport>("/remote-invoke/automation/status");
}

export async function getAutomationConfig(): Promise<AutomationConfig> {
  return get<AutomationConfig>("/remote-invoke/automation/config");
}

export async function updateAutomationConfig(
  config: AutomationConfig,
): Promise<AutomationConfig> {
  return put<AutomationConfig>("/remote-invoke/automation/config", config);
}

interface PermissionOpenResult {
  success: boolean;
  permission_id: string;
  target?: PermissionTarget;
  opened_url: string;
  error?: string;
}

type PermissionResponse =
  | PermissionOpenResult
  | { pending: true; request_id: string };

export async function openAutomationPermission(
  permissionId: string,
  target?: PermissionTarget,
  settingsOnly = false,
): Promise<PermissionOpenResult> {
  const path = "/remote-invoke/automation/permissions";
  let result = await post<PermissionResponse>(path + "/open", {
    permission_id: permissionId,
    ...(target ? { target } : {}),
    background: true,
    settings_only: settingsOnly,
  });
  const deadline = Date.now() + 60000;
  while ("pending" in result) {
    if (Date.now() >= deadline) {
      throw new Error(
        "Permission check timed out. Check the macOS dialog and refresh.",
      );
    }
    await new Promise((resolve) => window.setTimeout(resolve, 500));
    result = await get<PermissionResponse>(path + "/result", {
      params: { request_id: result.request_id },
      timeout: 5000,
    });
  }
  if (!result.success)
    throw new Error(result.error || "Permission request failed");
  return result;
}

export async function setAutomationAbort(payload: {
  reset?: boolean;
  reason?: string;
}): Promise<AbortStatus> {
  return post<AbortStatus>("/remote-invoke/automation/abort", payload);
}

export async function setAutomationAppApproval(
  app: string,
  decision: AppApprovalDecision,
): Promise<{ success: boolean; data: unknown }> {
  return post("/remote-invoke/automation/approvals", { app, decision });
}

export async function runLocalBrowserCommand(
  command: string,
  args: Record<string, unknown> = {},
): Promise<{ success: boolean; data: unknown }> {
  return post("/remote-invoke/automation/browser", { command, args });
}

export async function runLocalComputerCommand(
  command: string,
  args: Record<string, unknown> = {},
): Promise<{ success: boolean; data: unknown }> {
  return post("/remote-invoke/automation/computer", { command, args });
}

export async function installLocalBrowserExtension(): Promise<{
  success: boolean;
  data: {
    extension_id: string;
    extension_dir: string;
    registered_manifests: string[];
  };
}> {
  return post("/remote-invoke/automation/extension/install", {});
}

export async function setCodexCompatBridge(enable: boolean): Promise<{
  success: boolean;
  data: unknown;
}> {
  return post("/remote-invoke/automation/extension/codex-compat", { enable });
}

export async function openBrowserExtensionDir(): Promise<{
  success: boolean;
  opened_path: string;
}> {
  return post("/remote-invoke/automation/extension/open-dir", {});
}

export async function getCuaHelperStatus(): Promise<CuaHelperStatus> {
  return get<CuaHelperStatus>("/remote-invoke/automation/helper/status");
}

export async function installCuaHelperApp(): Promise<{
  success: boolean;
  data: CuaHelperStatus;
}> {
  return post("/remote-invoke/automation/helper/install", {});
}

export async function launchCuaHelperApp(): Promise<{
  success: boolean;
  data: CuaHelperStatus;
}> {
  return post("/remote-invoke/automation/helper/launch", {});
}

export async function runAutomationRepl(
  input: AutomationReplRequest,
): Promise<{ success: boolean; data: unknown }> {
  return post("/remote-invoke/automation/repl", input);
}

export async function getAutomationAgents(): Promise<AgentMcpStatusResponse> {
  return get<AgentMcpStatusResponse>("/remote-invoke/automation/agents");
}

export async function registerAutomationAgents(payload: {
  agents?: string[];
  mode?: "repl" | "full";
  dry_run?: boolean;
} = {}): Promise<{ success: boolean; data: AgentMcpApplyReport }> {
  return post("/remote-invoke/automation/agents/register", payload);
}

export async function uninstallAutomationAgents(payload: {
  agents?: string[];
  dry_run?: boolean;
} = {}): Promise<{ success: boolean; data: AgentMcpApplyReport }> {
  return post("/remote-invoke/automation/agents/uninstall", payload);
}

export interface RemoteShellPolicy {
  id: string;
  name: string;
  description?: string | null;
  enabled: boolean;
  profile_id?: string | null;
  metadata: Record<string, unknown>;
}

export interface RemoteShellProfile {
  id: string;
  name: string;
  description?: string | null;
  enabled: boolean;
  metadata: Record<string, unknown>;
}

export interface RemoteShellSet {
  schema_version: number;
  version: number;
  policies: RemoteShellPolicy[];
  profiles: RemoteShellProfile[];
}

export async function getRemoteShellConfig(): Promise<RemoteShellSet> {
  return get<RemoteShellSet>("/remote-invoke/shell-config");
}

export async function updateRemoteShellConfig(
  input: RemoteShellSet,
): Promise<RemoteShellSet> {
  return put<RemoteShellSet>("/remote-invoke/shell-config", input);
}

export interface ShellConfigMatchRequest {
  command: string;
  exec_mode: "argv_exec" | "shell_text";
  argv?: string[];
}

export interface ShellConfigMatchResponse {
  matched: boolean;
  matched_policy_id: string | null;
  reason: string;
}

export async function matchRemoteShellCommand(
  input: ShellConfigMatchRequest,
): Promise<ShellConfigMatchResponse> {
  return post<ShellConfigMatchResponse>(
    "/remote-invoke/shell-config/match",
    input,
  );
}

// --- File Access Config ---

export type FileOp =
  | "read"
  | "list"
  | "stat"
  | "glob"
  | "search"
  | "hash"
  | "write"
  | "edit"
  | "mkdir"
  | "move"
  | "delete"
  | "apply_patch";

export const FILE_READ_OPS: FileOp[] = ["read", "list", "stat", "glob", "search", "hash"];
export const FILE_WRITE_OPS: FileOp[] = ["write", "edit", "mkdir", "move", "delete", "apply_patch"];
export const ALL_FILE_OPS: FileOp[] = [...FILE_READ_OPS, ...FILE_WRITE_OPS];
export const FILE_ACCESS_ALL_ROOTS = ["/"];

export type FileAccessPolicyAccess = "read" | "read_write";
export type FileAccessPolicyRootScope = "selected" | "all";

export interface FileAccessGrantMatch {
  grant_id?: string;
  caller_fingerprint?: string;
  ssh_fingerprint?: string;
}

export interface FileAccessGrantPolicy {
  match?: FileAccessGrantMatch;
  grant_id?: string;
  name?: string;
  roots?: string[];
  denies?: string[];
  write_denies?: string[];
  ops?: FileOp[];
  max_read_bytes?: number;
  max_write_bytes?: number;
  respect_gitignore?: boolean;
  allow_overwrite?: boolean;
  allow_recursive_delete?: boolean;
}

export interface FileAccessConfig {
  grant: FileAccessGrantPolicy[];
}

export function findFileAccessPolicyForGrant(
  config: FileAccessConfig | null | undefined,
  grant: Pick<Grant, "grant_id" | "caller_fingerprint" | "ssh_key_fingerprint">,
): FileAccessGrantPolicy | undefined {
  const policies = config?.grant ?? [];
  return (
    policies.find(
      (policy) =>
        policy.grant_id === grant.grant_id ||
        policy.match?.grant_id === grant.grant_id,
    ) ??
    (grant.ssh_key_fingerprint
      ? policies.find(
          (policy) =>
            policy.match?.ssh_fingerprint === grant.ssh_key_fingerprint,
        )
      : undefined) ??
    policies.find(
      (policy) =>
        policy.match?.caller_fingerprint === grant.caller_fingerprint,
    )
  );
}

export function getFileAccessPolicyAccess(
  policy: Pick<FileAccessGrantPolicy, "ops">,
): FileAccessPolicyAccess {
  return (policy.ops ?? []).some((op) => FILE_WRITE_OPS.includes(op))
    ? "read_write"
    : "read";
}

export function getFileAccessPolicyRootScope(
  policy: Pick<FileAccessGrantPolicy, "roots">,
): FileAccessPolicyRootScope {
  const roots = policy.roots ?? [];
  return roots.length === 1 && roots[0] === FILE_ACCESS_ALL_ROOTS[0]
    ? "all"
    : "selected";
}

export function buildFileAccessPolicy(
  grant: Pick<Grant, "grant_id" | "caller_display_name" | "caller_fingerprint">,
  access: FileAccessPolicyAccess,
  rootScope: FileAccessPolicyRootScope,
  roots: string[],
): FileAccessGrantPolicy {
  return {
    grant_id: grant.grant_id,
    name: grant.caller_display_name || grant.grant_id,
    roots: rootScope === "all" ? [...FILE_ACCESS_ALL_ROOTS] : roots,
    denies: ["**/.git/**", "**/target/**", "**/*.key", "**/*.pem"],
    write_denies: [],
    ops: access === "read_write" ? [...ALL_FILE_OPS] : [...FILE_READ_OPS],
    respect_gitignore: true,
    allow_overwrite: true,
    allow_recursive_delete: false,
  };
}

export function buildSshFileAccessPolicy(
  sshFingerprint: string,
  label: string,
  access: FileAccessPolicyAccess,
  rootScope: FileAccessPolicyRootScope,
  roots: string[],
  allowOverwrite: boolean,
  allowRecursiveDelete: boolean,
): FileAccessGrantPolicy {
  return {
    match: { ssh_fingerprint: sshFingerprint },
    name: `ssh-key:${label || sshFingerprint}`,
    roots: rootScope === "all" ? [...FILE_ACCESS_ALL_ROOTS] : roots,
    denies: ["**/.git/**", "**/target/**", "**/*.key", "**/*.pem"],
    write_denies: [],
    ops: access === "read_write" ? [...ALL_FILE_OPS] : [...FILE_READ_OPS],
    respect_gitignore: true,
    allow_overwrite: allowOverwrite,
    allow_recursive_delete: allowRecursiveDelete,
  };
}

export async function getFileAccessConfig(): Promise<FileAccessConfig> {
  return get<FileAccessConfig>("/remote-invoke/file-access-config");
}

export async function updateFileAccessConfig(
  input: FileAccessConfig,
): Promise<FileAccessConfig> {
  return put<FileAccessConfig>("/remote-invoke/file-access-config", input);
}

export interface RemoteInvokeSshCallerInfo {
  hostname?: string;
  username?: string;
  platform?: string;
  user_agent?: string;
  source_ip?: string;
  ip?: string;
}

export interface RemoteInvokeSshKeyRecord {
  id: string;
  label: string;
  device_code: string;
  ssh_key_fingerprint: string;
  status: string;
  grant_mode: GrantMode;
  created_at?: string | number | null;
  last_used_at?: string | number | null;
  last_caller_info: RemoteInvokeSshCallerInfo | null;
}

export interface RemoteInvokeSshKeySecretPayload {
  id?: string;
  label?: string;
  device_code: string;
  ssh_key_fingerprint: string;
  bifrost_key_file: string;
  public_key_pem?: string | null;
  grant_mode?: GrantMode;
}

interface RemoteInvokeSshKeyRecordResponse {
  id?: string;
  label?: string;
  device_code?: string;
  ssh_key_fingerprint?: string;
  fingerprint?: string;
  status?: string;
  grant_mode?: GrantMode;
  created_at?: string | number | null;
  last_used_at?: string | number | null;
  last_caller_info_json?: unknown;
  last_caller_info?: unknown;
}

function isObjectRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function readString(
  source: Record<string, unknown>,
  key: string,
): string | undefined {
  const value = source[key];
  return typeof value === "string" && value.trim() ? value : undefined;
}

export function normalizeRemoteInvokeSshCallerInfo(
  value: unknown,
): RemoteInvokeSshCallerInfo | null {
  let parsed = value;
  if (typeof parsed === "string") {
    try {
      parsed = JSON.parse(parsed);
    } catch {
      return null;
    }
  }

  if (!isObjectRecord(parsed)) {
    return null;
  }

  const info: RemoteInvokeSshCallerInfo = {
    hostname: readString(parsed, "hostname"),
    username: readString(parsed, "username"),
    platform: readString(parsed, "platform"),
    user_agent: readString(parsed, "user_agent") ?? readString(parsed, "userAgent"),
    source_ip: readString(parsed, "source_ip") ?? readString(parsed, "sourceIp"),
    ip: readString(parsed, "ip"),
  };

  return Object.values(info).some(Boolean) ? info : null;
}

export function normalizeRemoteInvokeSshKeyRecord(
  value: RemoteInvokeSshKeyRecordResponse | null | undefined,
): RemoteInvokeSshKeyRecord | null {
  if (!value || !value.device_code) {
    return null;
  }

  return {
    id: value.id ?? value.device_code,
    label: value.label ?? "SSH key",
    device_code: value.device_code,
    ssh_key_fingerprint:
      value.ssh_key_fingerprint ?? value.fingerprint ?? "",
    status: value.status ?? "active",
    grant_mode: value.grant_mode ?? "once",
    created_at: value.created_at,
    last_used_at: value.last_used_at,
    last_caller_info: normalizeRemoteInvokeSshCallerInfo(
      value.last_caller_info_json ?? value.last_caller_info,
    ),
  };
}

/** Full list of file ops the backend understands. Keep in sync with
 *  `bifrost_core::file_access::FileOp`. */
export const REMOTE_INVOKE_FILE_OPS = [
  "read",
  "list",
  "stat",
  "glob",
  "search",
  "hash",
  "write",
  "edit",
  "mkdir",
  "move",
  "delete",
  "apply_patch",
] as const;
export type RemoteInvokeFileOp = (typeof REMOTE_INVOKE_FILE_OPS)[number];

export interface RemoteInvokeSshKeySeedPolicy {
  /** Absolute paths. Empty → backend defaults to $HOME. */
  roots?: string[];
  /** Subset of REMOTE_INVOKE_FILE_OPS. Empty → backend grants all 12. */
  ops?: RemoteInvokeFileOp[];
  allow_overwrite?: boolean;
  allow_recursive_delete?: boolean;
}

export interface CreateRemoteInvokeSshKeyInput {
  label: string;
  grant_mode: GrantMode;
  /** Optional: seed the file-access grant for this SSH key. When
   *  omitted, the backend writes a grant with $HOME + all 12 ops,
   *  matching the "full permissions by default" semantics of SSH
   *  Key authorization (no pair-code dialog to prompt the user). */
  seed_policy?: RemoteInvokeSshKeySeedPolicy;
}

export interface UpdateRemoteInvokeSshKeyInput {
  label?: string;
  grant_mode?: GrantMode;
}

export async function getRemoteInvokeSshKey(): Promise<RemoteInvokeSshKeyRecord | null> {
  const response = await get<RemoteInvokeSshKeyRecordResponse | null>("/remote-invoke/ssh-key");
  return normalizeRemoteInvokeSshKeyRecord(response);
}

export async function createRemoteInvokeSshKey(
  input: CreateRemoteInvokeSshKeyInput,
): Promise<RemoteInvokeSshKeySecretPayload> {
  return post<RemoteInvokeSshKeySecretPayload>("/remote-invoke/ssh-key", input);
}

export async function updateRemoteInvokeSshKey(
  input: UpdateRemoteInvokeSshKeyInput,
): Promise<RemoteInvokeSshKeyRecord> {
  const response = await patch<RemoteInvokeSshKeyRecordResponse>("/remote-invoke/ssh-key", input);
  return normalizeRemoteInvokeSshKeyRecord(response) as RemoteInvokeSshKeyRecord;
}

export async function resetRemoteInvokeSshKey(): Promise<RemoteInvokeSshKeySecretPayload> {
  return post<RemoteInvokeSshKeySecretPayload>("/remote-invoke/ssh-key/reset");
}

export async function revokeRemoteInvokeSshKey(): Promise<{ success: boolean }> {
  return del<{ success: boolean }>("/remote-invoke/ssh-key");
}

export async function getRemoteInvokeSshPrivateKey(): Promise<RemoteInvokeSshKeySecretPayload> {
  return get<RemoteInvokeSshKeySecretPayload>("/remote-invoke/ssh-key/private-key");
}
