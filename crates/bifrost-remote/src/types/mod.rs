use std::collections::BTreeMap;
use std::io::Write;
use std::net::IpAddr;
use std::path::Path;

use base64::Engine;
pub use bifrost_automation::policy::AutomationScope;
use bifrost_command::CanonicalQueryCommand;
use bifrost_core::{BifrostError, Result};
use bifrost_storage::DEFAULT_REMOTE_BASE_URL;
use ring::hkdf::{Salt, HKDF_SHA256};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const E2EE_PROTOCOL_VERSION: u32 = 3;
pub const OPEN_CALL_MAX_AGE_MS: u64 = 5 * 60 * 1000;
pub const EPHEMERAL_SIG_MAX_AGE_MS: u64 = 5 * 60 * 1000;
pub const SSH_E2E_PROOF_MAX_AGE_MS: u64 = 60 * 1000;
pub const ALLOW_INSECURE_HTTP_RELAY_ENV: &str = "BIFROST_ALLOW_INSECURE_HTTP_RELAY";

pub fn is_loopback_host(host: &str) -> bool {
    let normalized = host.trim().trim_start_matches('[').trim_end_matches(']');
    if normalized.eq_ignore_ascii_case("localhost") || normalized.eq_ignore_ascii_case("localhost.")
    {
        return true;
    }
    normalized
        .parse::<IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

pub fn allow_insecure_http_relay_from_env() -> bool {
    std::env::var(ALLOW_INSECURE_HTTP_RELAY_ENV)
        .ok()
        .map(|v| {
            let trimmed = v.trim();
            trimmed == "1"
                || trimmed.eq_ignore_ascii_case("true")
                || trimmed.eq_ignore_ascii_case("yes")
        })
        .unwrap_or(false)
}

pub fn validate_relay_url(raw: &str, allow_insecure_http: bool) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BifrostError::Config(
            "relay URL cannot be empty".to_string(),
        ));
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|e| BifrostError::Config(format!("invalid relay URL '{trimmed}': {e}")))?;
    let host = parsed.host_str().ok_or_else(|| {
        BifrostError::Config(format!("relay URL '{trimmed}' must contain a host"))
    })?;
    match parsed.scheme() {
        "https" => {}
        "http" => {
            if !is_loopback_host(host)
                && !allow_insecure_http
                && !allow_insecure_http_relay_from_env()
            {
                return Err(BifrostError::Config(format!(
                    "refusing insecure non-loopback http:// relay URL '{trimmed}'; use https:// or pass --allow-insecure-http / set {ALLOW_INSECURE_HTTP_RELAY_ENV}=1 only for local testing"
                )));
            }
        }
        other => {
            return Err(BifrostError::Config(format!(
                "unsupported relay URL scheme '{other}' in '{trimmed}'; only https:// (or loopback http://) is allowed"
            )));
        }
    }
    Ok(trimmed.trim_end_matches('/').to_string())
}

fn prepare_private_temp_file(path: &Path, content: &[u8]) -> Result<tempfile::NamedTempFile> {
    let parent = path.parent().ok_or_else(|| {
        BifrostError::Config(format!("invalid private file path: {}", path.display()))
    })?;
    std::fs::create_dir_all(parent).map_err(|e| {
        BifrostError::Io(std::io::Error::other(format!(
            "mkdir {}: {e}",
            parent.display()
        )))
    })?;
    let mut temp = tempfile::Builder::new()
        .prefix(".bifrost-private-")
        .tempfile_in(parent)
        .map_err(|e| {
            BifrostError::Io(std::io::Error::other(format!(
                "create temp file in {}: {e}",
                parent.display()
            )))
        })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|e| {
                BifrostError::Io(std::io::Error::other(format!(
                    "chmod 0600 temp file for {}: {e}",
                    path.display()
                )))
            })?;
    }
    temp.write_all(content).map_err(|e| {
        BifrostError::Io(std::io::Error::other(format!(
            "write temp file for {}: {e}",
            path.display()
        )))
    })?;
    temp.as_file().sync_all().map_err(|e| {
        BifrostError::Io(std::io::Error::other(format!(
            "sync temp file for {}: {e}",
            path.display()
        )))
    })?;
    Ok(temp)
}

pub fn write_private_file_atomic(path: &Path, content: &[u8]) -> Result<()> {
    let temp = prepare_private_temp_file(path, content)?;
    temp.persist(path).map_err(|e| {
        BifrostError::Io(std::io::Error::other(format!(
            "persist {}: {}",
            path.display(),
            e.error
        )))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Atomically creates a private (`0o600`) file at `path` only if it does not
/// already exist. Returns `Ok(true)` if this call created the file, or
/// `Ok(false)` if another thread/process created it first (leaving the
/// existing file untouched).
pub fn create_private_file_if_absent(path: &Path, content: &[u8]) -> Result<bool> {
    let temp = prepare_private_temp_file(path, content)?;
    match temp.persist_noclobber(path) {
        Ok(_) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
            }
            Ok(true)
        }
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(BifrostError::Io(std::io::Error::other(format!(
            "persist {}: {}",
            path.display(),
            e.error
        )))),
    }
}

/// Atomically persists a newly generated 32-byte base64 key to `path` if absent;
/// if another thread/process created `path` concurrently, loads and returns the
/// existing 32-byte key instead of overwriting it.
pub fn persist_or_load_private_key_32(path: &Path, candidate: [u8; 32]) -> Result<[u8; 32]> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(candidate);
    if create_private_file_if_absent(path, format!("{encoded}\n").as_bytes())? {
        return Ok(candidate);
    }
    let existing = std::fs::read_to_string(path).map_err(|e| {
        BifrostError::Io(std::io::Error::other(format!(
            "read {}: {e}",
            path.display()
        )))
    })?;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(existing.trim())
        .map_err(|e| BifrostError::Config(format!("parse {}: {e}", path.display())))?;
    raw.try_into()
        .map_err(|_| BifrostError::Config(format!("{} must contain a 32-byte key", path.display())))
}

pub(crate) fn is_false(value: &bool) -> bool {
    !*value
}

// ---------------------------------------------------------------------------
// Enums
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantMode {
    Once,
    #[serde(rename = "30m")]
    ThirtyMinutes,
    #[serde(rename = "1h")]
    OneHour,
    #[serde(rename = "1d")]
    OneDay,
    Permanent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantStatus {
    Active,
    Expired,
    Revoked,
    Consumed,
    Removed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    PairCode,
    SshPublickey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum GrantScope {
    #[default]
    #[serde(rename = "remote_query")]
    RemoteQuery,
    #[serde(rename = "remote_shell_exec")]
    RemoteShellExec,
    #[serde(rename = "remote_shell_interactive")]
    RemoteShellInteractive,
    #[serde(rename = "remote_power_mgmt")]
    RemotePowerMgmt,
    #[serde(rename = "remote_im_gateway")]
    RemoteImGateway,
}

impl GrantScope {
    /// Check whether this shell-level scope allows the given command kind.
    /// File commands are handled by [`FileAccessScope`] via [`scope_allows_command`].
    pub fn allows_command(self, kind: CommandKind) -> bool {
        matches!(
            (self, kind),
            (_, CommandKind::QueryReadonly)
                | (Self::RemoteShellExec, CommandKind::ShellExec)
                | (Self::RemoteShellInteractive, CommandKind::ShellExec)
                | (Self::RemoteShellInteractive, CommandKind::PowerMgmt)
                | (Self::RemotePowerMgmt, CommandKind::PowerMgmt)
                | (Self::RemoteImGateway, CommandKind::ImGateway)
        )
    }
}

/// Independent file access level, orthogonal to [`GrantScope`].
/// This allows shell and file permissions to coexist on the same grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FileAccessScope {
    #[default]
    #[serde(rename = "none")]
    None,
    #[serde(rename = "read")]
    Read,
    #[serde(rename = "read_write")]
    ReadWrite,
}

impl FileAccessScope {
    /// Check whether this file access level allows the given command kind.
    pub fn allows_command(self, kind: CommandKind) -> bool {
        match kind {
            CommandKind::File => matches!(self, Self::Read | Self::ReadWrite),
            _ => false,
        }
    }

    /// Layered permission model default: shell-capable scopes implicitly grant
    /// file read/write, while query-only scopes grant no file access.
    ///
    /// Single source of truth for the "Shell* -> ReadWrite" migration rule;
    /// callers that materialize a `GrantInfo` from legacy/partial data should
    /// go through this helper instead of re-implementing the match.
    pub fn default_for(scope: GrantScope) -> Self {
        match scope {
            GrantScope::RemoteShellExec | GrantScope::RemoteShellInteractive => Self::ReadWrite,
            GrantScope::RemotePowerMgmt => Self::None,
            GrantScope::RemoteQuery => Self::None,
            GrantScope::RemoteImGateway => Self::None,
        }
    }
}

/// Combined permission check: grant_scope handles shell/query, file_access handles file.
pub fn scope_allows_command(
    grant_scope: GrantScope,
    file_access: FileAccessScope,
    kind: CommandKind,
) -> bool {
    scope_allows_command_with_automation(
        grant_scope,
        file_access,
        AutomationScope::None,
        AutomationScope::None,
        kind,
    )
}

/// Full orthogonal permission check including Computer Use and Browser Use scopes.
pub fn scope_allows_command_with_automation(
    grant_scope: GrantScope,
    file_access: FileAccessScope,
    computer_use: AutomationScope,
    browser_use: AutomationScope,
    kind: CommandKind,
) -> bool {
    match kind {
        CommandKind::File => file_access.allows_command(kind),
        CommandKind::ComputerUse => computer_use.allows_observe(),
        CommandKind::BrowserUse => browser_use.allows_observe(),
        _ => grant_scope.allows_command(kind),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CommandKind {
    #[default]
    #[serde(rename = "query.readonly")]
    QueryReadonly,
    #[serde(rename = "shell.exec")]
    ShellExec,
    #[serde(rename = "file")]
    File,
    #[serde(rename = "power.mgmt")]
    PowerMgmt,
    #[serde(rename = "im.gateway")]
    ImGateway,
    #[serde(rename = "computer.use")]
    ComputerUse,
    #[serde(rename = "browser.use")]
    BrowserUse,
}

impl CommandKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::QueryReadonly => "query.readonly",
            Self::ShellExec => "shell.exec",
            Self::File => "file",
            Self::PowerMgmt => "power.mgmt",
            Self::ImGateway => "im.gateway",
            Self::ComputerUse => "computer.use",
            Self::BrowserUse => "browser.use",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellExecMode {
    Template,
    ArgvExec,
    ShellText,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StdinMode {
    None,
    Inline,
    Stream,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputMode {
    SplitStreams,
    PtyMerged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameDeliveryMode {
    Dual,
    FrameOnly,
    StreamOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallStatus {
    Pending,
    Authorized,
    KeyExchanged,
    Streaming,
    Completed,
    Failed,
    Cancelled,
    Timeout,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingStatus {
    Created,
    CodeVerified,
    PendingApproval,
    Approved,
    Rejected,
    Expired,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameDirection {
    #[default]
    CallerToClient,
    ClientToCaller,
}

impl FrameDirection {
    /// P1-A counter nonce: 4-byte direction prefix.
    /// Both peers share ONE session key, so the direction MUST be encoded into
    /// the nonce to guarantee caller->client and client->caller never collide
    /// on the same (key, nonce) pair.
    pub fn nonce_prefix(self) -> [u8; 4] {
        match self {
            FrameDirection::CallerToClient => [0, 0, 0, 0],
            FrameDirection::ClientToCaller => [0, 0, 0, 1],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantDecision {
    Approve,
    Reject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientSseEventKind {
    ClientHelloAck,
    PairingRequest,
    GrantCreated,
    CallOpen,
    CallFrame,
    CallCancel,
    GrantRevoked,
    SshConnect,
    Ping,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallerSseEventKind {
    Status,
    Frame,
    Exit,
    Error,
    Heartbeat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerState {
    #[default]
    Disconnected,
    Registering,
    Connecting,
    Connected,
    Reconnecting,
}

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteInvokeConfig {
    #[serde(default)]
    pub enabled: bool,
    pub relay_url: String,
    #[serde(default = "default_sse_keepalive_ms")]
    pub sse_keepalive_ms: u64,
    #[serde(default = "default_pair_code_ttl_secs")]
    pub pair_code_ttl_secs: u64,
    #[serde(default = "default_max_active_calls")]
    pub max_active_calls: u32,
    #[serde(default = "default_retention_days")]
    pub retention_days: u32,
    #[serde(default = "default_max_records")]
    pub max_records: u32,
}

fn default_sse_keepalive_ms() -> u64 {
    30_000
}

fn default_pair_code_ttl_secs() -> u64 {
    600
}

fn default_max_active_calls() -> u32 {
    10
}

fn default_retention_days() -> u32 {
    90
}

fn default_max_records() -> u32 {
    1_000
}

impl Default for RemoteInvokeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            relay_url: DEFAULT_REMOTE_BASE_URL.to_string(),
            sse_keepalive_ms: default_sse_keepalive_ms(),
            pair_code_ttl_secs: default_pair_code_ttl_secs(),
            max_active_calls: default_max_active_calls(),
            retention_days: default_retention_days(),
            max_records: default_max_records(),
        }
    }
}

// ---------------------------------------------------------------------------
// Client Identity
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientIdentity {
    pub instance_id: String,
    pub device_name: String,
    pub platform: String,
    pub long_term_pubkey: String,
    pub long_term_pubkey_hash: String,
}

// ---------------------------------------------------------------------------
// Domain types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshAuthProof {
    pub challenge_id: String,
    pub challenge: String,
    pub timestamp: u64,
    pub signature: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CallerInfo {
    #[serde(default)]
    pub fingerprint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller_pubkey: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_ip: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_ephemeral_sig: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_auth_proof: Option<SshAuthProof>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RemoteCommand {
    #[serde(default)]
    pub kind: CommandKind,
    #[serde(default)]
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args_json: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<CanonicalQueryCommand>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exec_mode: Option<ShellExecMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub argv: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        alias = "shell_text",
        alias = "shell_command"
    )]
    pub command_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdin_mode: Option<StdinMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "crate::types::is_false")]
    pub login: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pty: Option<RemotePtyRequest>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_mode: Option<OutputMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_mode: Option<FrameDeliveryMode>,
    #[serde(skip)]
    pub grant_id: Option<String>,
    /// Caller fingerprint snapshotted from the grant; used for file-policy matching.
    #[serde(skip)]
    pub caller_fingerprint: Option<String>,
    /// SSH key fingerprint snapshotted from the grant (if SSH-authenticated).
    #[serde(skip)]
    pub ssh_fingerprint: Option<String>,
    /// The grant's file_access scope, injected by the worker before execution.
    /// Used by the executor to reject write ops when the grant only allows read.
    #[serde(skip)]
    pub file_access: FileAccessScope,
    /// Orthogonal Computer Use access scope injected by the worker before execution.
    #[serde(skip)]
    pub computer_use: AutomationScope,
    /// Orthogonal Browser Use access scope injected by the worker before execution.
    #[serde(skip)]
    pub browser_use: AutomationScope,
}

impl RemoteCommand {
    pub fn summary_label(&self) -> &str {
        if let Some(query) = &self.query {
            return query.command_id();
        }

        if !self.command.is_empty() {
            return self.command.as_str();
        }

        match self.kind {
            CommandKind::QueryReadonly => "query.readonly",
            CommandKind::ShellExec => "shell.exec",
            CommandKind::File => "file",
            CommandKind::PowerMgmt => "power.mgmt",
            CommandKind::ImGateway => "im.gateway",
            CommandKind::ComputerUse => "computer.use",
            CommandKind::BrowserUse => "browser.use",
        }
    }

    pub fn summary_args_json(&self) -> Option<String> {
        if let Some(args_json) = self
            .args_json
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            return Some(args_json.to_string());
        }

        match &self.query {
            Some(CanonicalQueryCommand::Search(args)) => serde_json::to_string(args).ok(),
            Some(CanonicalQueryCommand::TrafficList(args)) => serde_json::to_string(args).ok(),
            Some(CanonicalQueryCommand::TrafficGet(args)) => serde_json::to_string(args).ok(),
            Some(CanonicalQueryCommand::TrafficClear(args)) => serde_json::to_string(args).ok(),
            None => None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CommandSummary {
    #[serde(default)]
    pub command_preview: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub masked_args_json: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload_size: Option<u64>,
}

// ---------------------------------------------------------------------------
// Allowed commands
// ---------------------------------------------------------------------------

pub const ALLOWED_COMMANDS: &[&str] = &[
    "status",
    "search.stream",
    "traffic.list",
    "traffic.get",
    "admin.http",
];

pub fn is_allowed_command(command: &str) -> bool {
    ALLOWED_COMMANDS.contains(&command)
}

pub fn grant_mode_ttl_ms(mode: GrantMode) -> Option<u64> {
    match mode {
        GrantMode::Once => None,
        GrantMode::ThirtyMinutes => Some(30 * 60 * 1000),
        GrantMode::OneHour => Some(60 * 60 * 1000),
        GrantMode::OneDay => Some(24 * 60 * 60 * 1000),
        GrantMode::Permanent => None,
    }
}

fn default_auth_method() -> AuthMethod {
    AuthMethod::PairCode
}

mod crypto;
mod protocol;
pub use crypto::*;
pub use protocol::*;

#[cfg(test)]
mod stream_tests;
#[cfg(test)]
mod tests;
