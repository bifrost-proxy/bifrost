import type { ServerResponse } from 'http';
import type {
  GrantMode,
  GrantStatus,
  CallStatus,
  PairingStatus,
  RemoteInvokeGrantScope,
  RemoteCommandKind,
  CallerInfo,
  CommandSummary,
  RemoteCommand,
  FileAccessScope,
  AutomationScope,
} from '../types';

export type {
  GrantMode,
  GrantStatus,
  CallStatus,
  PairingStatus,
  RemoteInvokeGrantScope,
  RemoteCommandKind,
  CallerInfo,
  CommandSummary,
  RemoteCommand,
  FileAccessScope,
};

export interface CommandEncryptedPayload {
  version?: number;
  nonce?: string;
  ciphertext?: string;
  tag?: string;
  aad?: Record<string, unknown>;
  [key: string]: unknown;
}

export interface ClientStreamState {
  clientInstanceId: string;
  userId: string;
  streamId: string;
  clientIp?: string;
  res: ServerResponse;
  lastHeartbeat: number;
  discoverable: boolean;
  discoverySessionId?: string;
  pairCode?: string;
  pairCodeExpiresAt?: number;
  connectedAt: number;
}

export interface PairingSessionRecord {
  id: string;
  userId: string;
  clientInstanceId: string;
  callerFingerprint: string;
  pairCode: string;
  status: PairingStatus;
  callerPubkey: string;
  callerEphemeralPub: string;
  clientEphemeralPub: string;
  callerInfo: CallerInfo;
  commandSummary: CommandSummary;
  command: RemoteCommand;
  relayToken: string;
  callId: string;
  grantId: string;
  expiresAt: number;
  createdAt: number;
}

export interface GrantRecord {
  id: string;
  userId: string;
  clientInstanceId: string;
  callerFingerprint: string;
  callerEphemeralPub: string;
  clientEphemeralPub: string;
  grantMode: GrantMode;
  grantScope: string;
  status: GrantStatus;
  firstAuthorizedAt: number;
  expiresAt: number;
  lastUsedAt: number;
  maxCalls: number;
  remainingCalls: number;
  createdBy: string;
}

export interface CallRecord {
  id: string;
  userId: string;
  grantId: string;
  pairingId: string;
  clientInstanceId: string;
  callerFingerprint: string;
  sourceIp: string;
  callerDisplayName: string;
  status: CallStatus;
  commandSummary: CommandSummary;
  command: RemoteCommand;
  payloadDigest: string;
  stdoutDigest: string;
  stderrDigest: string;
  exitCode: number;
  startedAt: number;
  endedAt: number;
  durationMs: number;
  bytesIn: number;
  bytesOut: number;
}

export interface EventCursor {
  callId: string;
  lastSeq: number;
}

export interface EncryptedEnvelope {
  version: number;
  call_id: string;
  seq: number;
  direction: 'caller_to_client' | 'client_to_caller';
  nonce: string;
  ciphertext: string;
  tag: string;
  aad?: {
    token_hash?: string;
    frame_type?: string;
  };
}

export interface StartPairingRequest {
  pair_code: string;
  caller_info: CallerInfo;
  caller_pubkey: string;
  caller_ephemeral_pub?: string;
  caller_ephemeral_sig?: string;
}

export interface GrantDecisionRequest {
  pairing_id: string;
  client_instance_id: string;
  decision: 'approve' | 'reject';
  grant_mode?: GrantMode;
  grant_scope?: RemoteInvokeGrantScope;
  file_access?: FileAccessScope;
  computer_use?: AutomationScope;
  browser_use?: AutomationScope;
  client_ephemeral_pub?: string;
  client_long_term_pubkey?: string;
  client_ephemeral_sig?: string;
}

export interface UpdateGrantRequest {
  client_instance_id?: string;
  grant_scope?: RemoteInvokeGrantScope;
  file_access?: FileAccessScope;
  computer_use?: AutomationScope;
  browser_use?: AutomationScope;
}

export interface PublishPairCodeRequest {
  client_instance_id: string;
  pair_code: string;
  expires_at: number;
  discovery_session_id?: string;
}

export interface ClientHeartbeatRequest {
  client_instance_id: string;
  stream_id: string;
  active_call_ids?: string[];
  ssh_device_route?: SshDeviceRoute | null;
}

export interface ClientCallFrameRequest {
  call_id: string;
  client_instance_id: string;
  envelope_json: string;
}

export interface ClientCallStreamFrameRequest {
  call_id: string;
  client_instance_id: string;
  /**
   * PR#6a: full StreamFrame JSON as emitted by the worker
   * (see `crates/bifrost-admin/src/remote_invoke/stream_emit.rs`).
   * Relay forwards verbatim to the caller SSE as `stream_frame` event.
   */
  frame_json: string;
}

export interface ClientCallExitRequest {
  call_id: string;
  client_instance_id: string;
  exit_code: number;
  duration_ms?: number;
  stderr?: string;
  stdout_digest?: string;
  stderr_digest?: string;
  bytes_in?: number;
  bytes_out?: number;
  exit_encrypted?: CommandEncryptedPayload;
}

export interface OpenCallRequest {
  call_id?: string;
  grant_id: string;
  client_instance_id: string;
  caller_fingerprint: string;
  caller_pubkey: string;
  command_summary: CommandSummary;
  command_kind: RemoteCommandKind;
  command_encrypted: CommandEncryptedPayload;
  pty_enabled?: boolean;
  timeout_hint_ms?: number;
}

export interface OpenCallRequestV5 {
  call_id?: string;
  client_instance_id: string;
  caller_pubkey?: string;
  command_summary: CommandSummary;
  command_kind: RemoteCommandKind;
  command_encrypted: CommandEncryptedPayload;
  pty_enabled?: boolean;
  timeout_hint_ms?: number;
}

export interface GrantClaimRequest {
  client_instance_id: string;
  pair_code: string;
  claim_token: string;
  caller_pubkey: string;
  caller_ephemeral_pub: string;
}

export interface GrantLookupRequest {
  client_instance_id: string;
  caller_ephemeral_pub: string;
}

export interface GrantSummary {
  scope: RemoteInvokeGrantScope;
  mode: GrantMode;
  file_access: FileAccessScope;
  computer_use?: AutomationScope;
  browser_use?: AutomationScope;
  client_ephemeral_pub?: string;
  client_long_term_pubkey?: string;
  client_ephemeral_sig?: string;
}

export interface GrantSessionResponse {
  grant_session_token: string;
  expires_at: string;
  grant_summary: GrantSummary;
}

export interface CallsQueryParams {
  client_instance_id?: string;
  caller_fingerprint?: string;
  status?: string;
  offset?: number;
  limit?: number;
}

export interface GrantsQueryParams {
  client_instance_id?: string;
  status?: string;
  offset?: number;
  limit?: number;
}

export interface ClientRegistrationRequest {
  challenge_id: string;
  client_instance_id: string;
  client_long_term_pubkey: string;
  device_name: string;
  platform: string;
  bifrost_version: string;
  signature: string;
  timestamp: number;
  ssh_device_route?: SshDeviceRoute | null;
}

export interface SshDeviceRoute {
  device_code: string;
  public_key_pem: string;
}

export interface SshChallengeRequest {
  device_code: string;
}

export interface SshChallengeResponse {
  challenge_id: string;
  challenge: string;
  expires_at: number;
}

export interface SshAuthProof {
  challenge_id: string;
  challenge: string;
  timestamp: number;
  signature: string;
}

export interface SshCallerInfo {
  fingerprint?: string;
  caller_pubkey?: string;
  hostname?: string;
  username?: string;
  platform?: string;
  user_agent?: string;
  caller_ephemeral_sig?: string;
  ssh_auth_proof?: SshAuthProof;
}

export interface SshConnectRequest {
  device_code: string;
  challenge_id: string;
  signature: string;
  timestamp: number;
  caller_pubkey?: string;
  caller_ephemeral_pub?: string;
  caller_ephemeral_sig?: string;
  ssh_auth_proof?: SshAuthProof;
  caller_info?: SshCallerInfo;
}

export interface SshConnectResponse {
  connect_id: string;
  relay_token: string;
  expires_at: number;
}

export interface SshConnectResultRequest {
  connect_id: string;
  status: 'approved' | 'rejected';
  grant_id?: string;
  expires_at?: number | string | null;
  reason?: string;
  caller_fingerprint?: string;
  ssh_key_fingerprint?: string;
  grant_mode?: GrantMode;
  grant_scope?: RemoteInvokeGrantScope;
  file_access?: FileAccessScope;
  caller_ephemeral_pub?: string;
  client_ephemeral_pub?: string;
  client_long_term_pubkey?: string;
  client_ephemeral_sig?: string;
}

export interface ClientRegistrationChallengeRequest {
  client_instance_id: string;
}

export interface ClientRegistrationChallengeResponse {
  challenge_id: string;
  challenge: string;
  expires_at: number;
  algorithm: string;
}

export function buildRegistrationSignaturePayload(
  challengeId: string,
  challenge: string,
  clientInstanceId: string,
  deviceName: string,
  platform: string,
  bifrostVersion: string,
  clientLongTermPubkey: string,
  timestamp: number,
): string {
  return JSON.stringify([
    'bifrost-remote-register-v1',
    challengeId,
    challenge,
    clientInstanceId,
    deviceName,
    platform,
    bifrostVersion,
    clientLongTermPubkey,
    timestamp,
  ]);
}

export function normalizeGrantScope(scope?: string | null): RemoteInvokeGrantScope {
  switch (scope) {
    case 'remote_shell_exec':
    case 'remote_shell_interactive':
    case 'remote_power_mgmt':
      return scope;
    case 'remote_query':
    case undefined:
    case null:
    case '':
      return 'remote_query';
    default:
      throw new Error('invalid_grant_scope');
  }
}

export function normalizeFileAccess(fileAccess?: string | null): FileAccessScope {
  switch (fileAccess) {
    case 'read':
    case 'read_write':
      return fileAccess;
    case 'none':
    case undefined:
    case null:
    case '':
      return 'none';
    default:
      throw Object.assign(new Error('invalid_file_access'), { status: 400, details: `"${fileAccess}" is not a valid file_access value` });
  }
}

export function normalizeAutomationScope(scope?: string | null): AutomationScope {
  switch (scope) {
    case 'observe':
    case 'control':
      return scope;
    case 'none':
    case undefined:
    case null:
    case '':
      return 'none';
    default:
      throw Object.assign(new Error('invalid_automation_scope'), {
        status: 400,
        details: `"${scope}" is not a valid automation scope value`,
      });
  }
}

export function isShellCommandKind(kind?: string | null): kind is 'shell.exec' {
  return kind === 'shell.exec';
}

export function resolveCommandKind(
  explicitKind?: string | null,
): RemoteCommandKind {
  if (
    explicitKind === 'shell.exec'
    || explicitKind === 'query.readonly'
    || explicitKind === 'file'
    || explicitKind === 'power.mgmt'
    || explicitKind === 'computer.use'
    || explicitKind === 'browser.use'
  ) {
    return explicitKind;
  }
  throw new Error('command_kind_required');
}

export function grantScopeAllowsCommand(
  scope: string | undefined,
  commandKind: RemoteCommandKind,
  fileAccess?: string | null,
  computerUse?: string | null,
  browserUse?: string | null,
): boolean {
  if (commandKind === 'file') {
    const normalized = normalizeFileAccess(fileAccess);
    return normalized === 'read' || normalized === 'read_write';
  }
  if (commandKind === 'computer.use') {
    const normalized = normalizeAutomationScope(computerUse);
    return normalized === 'observe' || normalized === 'control';
  }
  if (commandKind === 'browser.use') {
    const normalized = normalizeAutomationScope(browserUse);
    return normalized === 'observe' || normalized === 'control';
  }
  const normalizedScope = normalizeGrantScope(scope);
  if (commandKind === 'shell.exec') {
    return normalizedScope === 'remote_shell_exec' || normalizedScope === 'remote_shell_interactive';
  }
  if (commandKind === 'power.mgmt') {
    return normalizedScope === 'remote_power_mgmt' || normalizedScope === 'remote_shell_interactive';
  }
  // query.readonly is always allowed
  return true;
}

export function grantModeTtlMs(mode: GrantMode): number | null {
  switch (mode) {
    case 'once': return null;
    case '30m': return 30 * 60 * 1000;
    case '1h': return 60 * 60 * 1000;
    case '1d': return 24 * 60 * 60 * 1000;
    case 'permanent': return null;
  }
}
