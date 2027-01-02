use std::collections::{BTreeMap, BTreeSet};

pub use bifrost_agent::{AgentRunnerMode, ImMessageChannelBinding, MessageTargetMode};
use bifrost_agent::{PlanStep, ToolCallLog};
use serde::{Deserialize, Serialize};

pub use super::external_cli::ExternalCliAdapterConfig;
use super::external_cli::ExternalCliDeliveryMode;

// ---------------------------------------------------------------------------
// Connection Handle (used by provider trait)
// ---------------------------------------------------------------------------

pub struct ConnectionHandle {
    pub shutdown_tx: tokio::sync::oneshot::Sender<()>,
    pub stopped_rx: Option<tokio::sync::oneshot::Receiver<()>>,
}

impl std::fmt::Debug for ConnectionHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionHandle").finish()
    }
}

// ---------------------------------------------------------------------------
// Provider
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImProviderType {
    Feishu,
    Weixin,
    WeChat,
    Webhook,
}

pub const FEISHU_BASE_URL: &str = "https://open.feishu.cn/open-apis";
pub const LARK_BASE_URL: &str = "https://open.larksuite.com/open-apis";
pub const WEIXIN_BASE_URL: &str = "https://ilinkai.weixin.qq.com";

pub fn fixed_provider_base_url(provider_type: ImProviderType) -> Option<&'static str> {
    match provider_type {
        ImProviderType::Feishu => Some(FEISHU_BASE_URL),
        ImProviderType::Weixin | ImProviderType::WeChat => Some(WEIXIN_BASE_URL),
        ImProviderType::Webhook => None,
    }
}

pub fn normalize_provider_base_url(provider: &mut ImProviderConfig) {
    match provider.provider_type {
        ImProviderType::Feishu => {
            provider.base_url = Some(normalize_feishu_base_url(provider.base_url.as_deref()));
        }
        ImProviderType::Weixin | ImProviderType::WeChat => {
            provider.base_url = Some(normalize_weixin_base_url_with_loopback(
                provider.base_url.as_deref(),
                cfg!(debug_assertions)
                    && std::env::var("BIFROST_E2E_ALLOW_WEIXIN_LOOPBACK_BASE_URL").as_deref()
                        == Ok("1"),
            ));
        }
        ImProviderType::Webhook => {}
    }
}

fn normalize_feishu_base_url(base_url: Option<&str>) -> String {
    normalize_feishu_base_url_with_loopback(
        base_url,
        cfg!(any(test, debug_assertions))
            && std::env::var("BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL").as_deref() == Ok("1"),
    )
}

fn normalize_feishu_base_url_with_loopback(base_url: Option<&str>, allow_loopback: bool) -> String {
    let Some(base_url) = base_url.map(str::trim).filter(|value| !value.is_empty()) else {
        return FEISHU_BASE_URL.to_string();
    };

    // Black-box E2E tests need to exercise the real Feishu HTTP client without
    // contacting Feishu. Keep the production allowlist closed unless the test
    // harness explicitly opts into a loopback-only endpoint in a debug build or unit test.
    if allow_loopback
        && url::Url::parse(base_url).is_ok_and(|url| {
            url.scheme() == "http"
                && url
                    .host_str()
                    .is_some_and(|host| host == "127.0.0.1" || host == "localhost")
        })
    {
        return base_url.trim_end_matches('/').to_string();
    }

    if is_feishu_base_url(base_url, "open.larksuite.com") {
        return LARK_BASE_URL.to_string();
    }
    FEISHU_BASE_URL.to_string()
}

fn is_feishu_base_url(base_url: &str, expected_host: &str) -> bool {
    let Ok(parsed) = url::Url::parse(base_url) else {
        return false;
    };
    parsed.host_str() == Some(expected_host)
}

fn normalize_weixin_base_url(_base_url: Option<&str>) -> String {
    WEIXIN_BASE_URL.to_string()
}

fn normalize_weixin_base_url_with_loopback(base_url: Option<&str>, allow_loopback: bool) -> String {
    if allow_loopback {
        if let Some(base_url) = base_url.map(str::trim).filter(|value| !value.is_empty()) {
            if url::Url::parse(base_url).is_ok_and(|url| {
                url.scheme() == "http"
                    && url
                        .host_str()
                        .is_some_and(|host| host == "127.0.0.1" || host == "localhost")
            }) {
                return base_url.trim_end_matches('/').to_string();
            }
        }
    }
    normalize_weixin_base_url(base_url)
}

pub const DEFAULT_MANAGER_MAX_CONCURRENCY: usize = 4;
pub const MIN_MANAGER_MAX_CONCURRENCY: usize = 1;
pub const MAX_MANAGER_MAX_CONCURRENCY: usize = 16;
pub const DEFAULT_CHAT_MAX_CONCURRENCY: usize = 4;
pub const MIN_CHAT_MAX_CONCURRENCY: usize = 1;
pub const MAX_CHAT_MAX_CONCURRENCY: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImProviderAgentMode {
    #[default]
    Manager,
    Direct,
}

impl ImProviderAgentMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manager => "manager",
            Self::Direct => "direct",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "manager" | "agent_manager" | "agent-manager" => Some(Self::Manager),
            "direct" | "bot" => Some(Self::Direct),
            _ => None,
        }
    }
}

/// Session scoping policy for Agent Manager mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImProviderManagerSessionScope {
    /// Converge all authorized Owner entry points onto the single primary Manager
    /// session (`{provider_id}:{owner_open_id}`). Optional fallback mode.
    Unified,
    /// Isolate each normalized `ConversationScope` (P2P main, P2P topic, group,
    /// group thread, doc comment, webhook event, web session) into its own concurrent
    /// Manager session sharing the same Manager workspace directory (default).
    #[default]
    PerConversation,
}

impl ImProviderManagerSessionScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unified => "unified",
            Self::PerConversation => "per_conversation",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "unified" => Some(Self::Unified),
            "per_conversation" | "per-conversation" => Some(Self::PerConversation),
            _ => None,
        }
    }
}

/// Security operating mode for a connected IM Agent Manager provider.
///
/// - `OwnerManager` (default): verified Owners keep their normal Agent Manager
///   workflow (free-form conversation, Worker dispatch, schedules, Mailbox), while
///   non-owner / untrusted P2P inbound stays isolated via `non_owner_dm_policy`
///   and declared plugin channels.
/// - `WorkspaceScoped`: verified Owners keep free read/write access inside the
///   Manager's own workspace directory, while external paths and cross-directory
///   Worker dispatch are bounded by `workspace-write` sandboxing and the explicit
///   `workspace_allowed_paths` allowlist.
/// - `StrictApplication`: locks down the connected Manager inbox to authorized
///   plugin commands and temporary local Console grants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImProviderSecurityMode {
    #[default]
    OwnerManager,
    WorkspaceScoped,
    StrictApplication,
}

impl ImProviderSecurityMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OwnerManager => "owner_manager",
            Self::WorkspaceScoped => "workspace_scoped",
            Self::StrictApplication => "strict_application",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "owner_manager" | "owner-manager" => Some(Self::OwnerManager),
            "workspace_scoped" | "workspace-scoped" => Some(Self::WorkspaceScoped),
            "strict_application" | "strict-application" => Some(Self::StrictApplication),
            _ => None,
        }
    }
}

/// Validates a single external directory path for `agent_config.workspace_allowed_paths`.
///
/// Requires a non-empty absolute path with no `..` parent-directory traversal segments.
pub fn validate_workspace_allowed_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("workspace_allowed_paths entries cannot be empty".to_string());
    }
    let path = std::path::Path::new(trimmed);
    if !path.is_absolute() {
        return Err(format!(
            "invalid workspace_allowed_paths entry '{trimmed}': must be an absolute path"
        ));
    }
    if path
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err(format!(
            "invalid workspace_allowed_paths entry '{trimmed}': must not contain '..' path traversal"
        ));
    }
    let normalized = if trimmed.len() > 1 {
        let stripped = trimmed.trim_end_matches(['/', '\\']);
        if stripped.is_empty() {
            trimmed.to_string()
        } else {
            stripped.to_string()
        }
    } else {
        trimmed.to_string()
    };
    Ok(normalized)
}

/// Trims, validates, and deduplicates `workspace_allowed_paths` while preserving order.
/// Whitespace-only entries are ignored; returns `Ok(None)` if no paths remain.
pub fn normalize_workspace_allowed_paths(paths: &[String]) -> Result<Option<Vec<String>>, String> {
    let mut seen = BTreeSet::new();
    let mut normalized = Vec::new();
    for raw in paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let clean = validate_workspace_allowed_path(trimmed)?;
        if seen.insert(clean.clone()) {
            normalized.push(clean);
        }
    }
    if normalized.is_empty() {
        Ok(None)
    } else {
        Ok(Some(normalized))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImProviderAgentConfig {
    /// Working mode for this provider: `manager` (default) or `direct`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<ImProviderAgentMode>,
    /// Security mode for connected Manager providers: `owner_manager` (default),
    /// `workspace_scoped`, or `strict_application`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security_mode: Option<ImProviderSecurityMode>,
    /// Explicit external absolute directory allowlist for `workspace_scoped` mode
    /// (merged into runner `add_dirs` and allowed for local Worker `cwd` dispatch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_allowed_paths: Option<Vec<String>>,
    /// Manager session scoping policy: `per_conversation` (default) or `unified`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager_session_scope: Option<ImProviderManagerSessionScope>,
    /// Optional custom isolated workspace directory for Agent Manager mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager_workspace: Option<String>,
    /// Maximum concurrent background workers allowed for this provider's Manager.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager_max_concurrency: Option<usize>,
    /// Maximum concurrent interactive/chat external runner turns (Owner P2P, group
    /// threads, callbacks, schedules) for this provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_max_concurrency: Option<usize>,
    /// Whether spawned workers post and update Feishu/IM progress cards (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager_show_worker_progress_card: Option<bool>,
    /// Whether Feishu group `@bot` triggers in the main chat automatically reply inside a newly
    /// created thread (`reply_in_thread = true`, default true). Set to `false` for pure group mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_reply_in_thread: Option<bool>,
    /// Provider-specific IM runner override. Empty inherits the global Agent runner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<AgentRunnerMode>,
    /// Provider-specific default working directory for agent sessions (or default worker repo dir in Manager mode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_dir: Option<String>,
    /// Provider-specific base/system instructions override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_instructions: Option<String>,
    /// Provider-specific developer instructions override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub developer_instructions: Option<String>,
    /// Provider-specific user instructions override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_instructions: Option<String>,
    /// Allow explicit `--allow-non-self` message recall override (default false).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_non_self_recall: Option<bool>,
}

pub fn default_owner_auth_enabled() -> bool {
    true
}

pub const DEFAULT_GROUP_THREAD_DEBOUNCE_MS: u64 = 2_000;
pub const MIN_GROUP_THREAD_DEBOUNCE_MS: u64 = 0;
pub const MAX_GROUP_THREAD_DEBOUNCE_MS: u64 = 30_000;
pub const DEFAULT_GROUP_THREAD_CONFIDENCE_THRESHOLD: f64 = 0.70;
pub const DEFAULT_GROUP_THREAD_IDLE_TTL_HOURS: u64 = 24;
pub const MIN_GROUP_THREAD_IDLE_TTL_HOURS: u64 = 1;
pub const MAX_GROUP_THREAD_IDLE_TTL_HOURS: u64 = 720;

pub fn default_group_thread_debounce_ms() -> u64 {
    DEFAULT_GROUP_THREAD_DEBOUNCE_MS
}

pub fn default_group_thread_confidence_threshold() -> f64 {
    DEFAULT_GROUP_THREAD_CONFIDENCE_THRESHOLD
}

pub fn default_group_thread_idle_ttl_hours() -> u64 {
    DEFAULT_GROUP_THREAD_IDLE_TTL_HOURS
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupThreadAutoFollowPolicy {
    /// Silent by default: only respond in group threads when explicitly @mentioned.
    #[default]
    MentionOnly,
    /// Proactively observe participating group threads and selectively reply or relay to Workers.
    AutoSelective,
}

impl GroupThreadAutoFollowPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MentionOnly => "mention_only",
            Self::AutoSelective => "auto_selective",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "mention_only" | "mention-only" | "silent" => Some(Self::MentionOnly),
            "auto_selective" | "auto-selective" | "auto" | "selective" => Some(Self::AutoSelective),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupThreadTriageMode {
    /// Two-stage: lightweight tool-free triage -> wake main Manager only when warranted.
    #[default]
    Lightweight,
    /// Single-stage passive observation in Manager with NO_ACTION silent interception.
    DirectNoAction,
}

impl GroupThreadTriageMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lightweight => "lightweight",
            Self::DirectNoAction => "direct_no_action",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "lightweight" | "two_stage" | "two-stage" => Some(Self::Lightweight),
            "direct_no_action" | "direct-no-action" | "direct" => Some(Self::DirectNoAction),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupThreadAutoFollowConfig {
    /// Policy mode: `mention_only` (default) or `auto_selective`.
    #[serde(default, alias = "mode")]
    pub policy: GroupThreadAutoFollowPolicy,
    /// Triage mode: `lightweight` (default) or `direct_no_action`.
    #[serde(default)]
    pub triage_mode: GroupThreadTriageMode,
    /// Short debounce window in milliseconds to coalesce consecutive unmentioned replies.
    #[serde(default = "default_group_thread_debounce_ms")]
    pub debounce_ms: u64,
    /// Minimum triage confidence `[0.0, 1.0]` required to intervene.
    #[serde(default = "default_group_thread_confidence_threshold")]
    pub confidence_threshold: f64,
    /// Idle TTL in hours after last bot activity before auto-follow enters dormancy.
    #[serde(default = "default_group_thread_idle_ttl_hours")]
    pub idle_ttl_hours: u64,
    /// Whether non-owner passive thread replies may relay to Workers without Owner Auth gate.
    #[serde(default)]
    pub allow_non_owner_worker_relay: bool,
}

impl Default for GroupThreadAutoFollowConfig {
    fn default() -> Self {
        Self {
            policy: GroupThreadAutoFollowPolicy::MentionOnly,
            triage_mode: GroupThreadTriageMode::Lightweight,
            debounce_ms: DEFAULT_GROUP_THREAD_DEBOUNCE_MS,
            confidence_threshold: DEFAULT_GROUP_THREAD_CONFIDENCE_THRESHOLD,
            idle_ttl_hours: DEFAULT_GROUP_THREAD_IDLE_TTL_HOURS,
            allow_non_owner_worker_relay: false,
        }
    }
}

impl GroupThreadAutoFollowConfig {
    pub fn normalize(&mut self) {
        self.debounce_ms = self
            .debounce_ms
            .clamp(MIN_GROUP_THREAD_DEBOUNCE_MS, MAX_GROUP_THREAD_DEBOUNCE_MS);
        if !self.confidence_threshold.is_finite() {
            self.confidence_threshold = DEFAULT_GROUP_THREAD_CONFIDENCE_THRESHOLD;
        } else {
            self.confidence_threshold = self.confidence_threshold.clamp(0.0, 1.0);
        }
        self.idle_ttl_hours = self.idle_ttl_hours.clamp(
            MIN_GROUP_THREAD_IDLE_TTL_HOURS,
            MAX_GROUP_THREAD_IDLE_TTL_HOURS,
        );
    }
}

/// Policy governing Feishu P2P direct messages initiated by non-owner users.
///
/// Defaults to `Deny` so non-owner direct messages are blocked unless explicitly
/// allowed or redirected to an isolated auto-created group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NonOwnerDmPolicy {
    /// Reject non-owner direct messages with a concise explanation (default).
    #[default]
    Deny,
    /// Allow non-owner users to chat directly with the bot in an isolated session.
    Allow,
    /// Automatically create an isolated private group containing the Owner, bot,
    /// and requester, then run the task inside that group.
    CreateGroup,
}

impl NonOwnerDmPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Deny => "deny",
            Self::Allow => "allow",
            Self::CreateGroup => "create_group",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "deny" => Some(Self::Deny),
            "allow" => Some(Self::Allow),
            "create_group" => Some(Self::CreateGroup),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImProviderConfig {
    pub id: String,
    pub provider_type: ImProviderType,
    pub display_name: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret_ref: Option<String>,
    /// The open_id of the bot owner. When set and `owner_auth_enabled` is true,
    /// P2P messages from non-owners are rejected and group/thread write or
    /// sensitive-read actions require Owner approval. Also used as the default
    /// send target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_open_id: Option<String>,
    /// Enable Owner authorization gating (P2P owner boundary + group/thread
    /// tiered sensitive-read/write approval). Defaults to `true` for both new
    /// and existing configs.
    #[serde(default = "default_owner_auth_enabled")]
    pub owner_auth_enabled: bool,
    /// Policy for Feishu P2P direct messages from non-owner users.
    /// Defaults to `deny` (block non-owner DMs with a polite reply).
    #[serde(default)]
    pub non_owner_dm_policy: NonOwnerDmPolicy,
    #[serde(default)]
    pub event_connection_enabled: bool,
    #[serde(default)]
    pub event_types: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_config: Option<ImProviderAgentConfig>,
    /// Feishu group thread selective auto-follow policy and tuning parameters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_thread_auto_follow: Option<GroupThreadAutoFollowConfig>,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
}

impl ImProviderConfig {
    /// Effective working mode for this provider; defaults to Agent Manager mode.
    pub fn effective_agent_mode(&self) -> ImProviderAgentMode {
        self.agent_config
            .as_ref()
            .and_then(|cfg| cfg.mode)
            .unwrap_or_default()
    }

    pub fn is_manager_mode(&self) -> bool {
        self.effective_agent_mode() == ImProviderAgentMode::Manager
    }

    /// Effective security operating mode for this provider; defaults to `owner_manager`.
    pub fn effective_security_mode(&self) -> ImProviderSecurityMode {
        self.agent_config
            .as_ref()
            .and_then(|cfg| cfg.security_mode)
            .unwrap_or_default()
    }

    /// Returns `true` when this provider runs in workspace-scoped controlled mode.
    pub fn is_workspace_scoped_mode(&self) -> bool {
        self.effective_security_mode() == ImProviderSecurityMode::WorkspaceScoped
    }

    /// Returns `true` when this provider explicitly runs in strict application lockdown mode.
    pub fn is_strict_application_mode(&self) -> bool {
        self.effective_security_mode() == ImProviderSecurityMode::StrictApplication
    }

    /// Validated external absolute directory allowlist configured for `workspace_scoped` mode.
    pub fn effective_workspace_allowed_paths(&self) -> Vec<String> {
        let Some(raw) = self
            .agent_config
            .as_ref()
            .and_then(|cfg| cfg.workspace_allowed_paths.as_ref())
        else {
            return Vec::new();
        };
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for entry in raw {
            if let Ok(clean) = validate_workspace_allowed_path(entry) {
                if seen.insert(clean.clone()) {
                    out.push(clean);
                }
            }
        }
        out
    }

    /// Effective Manager session scoping policy; defaults to `per_conversation`.
    pub fn effective_manager_session_scope(&self) -> ImProviderManagerSessionScope {
        self.agent_config
            .as_ref()
            .and_then(|cfg| cfg.manager_session_scope)
            .unwrap_or_default()
    }

    /// Returns `true` when this provider runs in Agent Manager mode with
    /// `per_conversation` session scoping enabled.
    pub fn is_per_conversation_manager_scope(&self) -> bool {
        self.is_manager_mode()
            && self.effective_manager_session_scope()
                == ImProviderManagerSessionScope::PerConversation
    }

    pub fn allows_non_self_recall(&self) -> bool {
        self.agent_config
            .as_ref()
            .and_then(|cfg| cfg.allow_non_self_recall)
            .unwrap_or(false)
    }

    pub fn effective_manager_max_concurrency(&self) -> usize {
        self.agent_config
            .as_ref()
            .and_then(|cfg| cfg.manager_max_concurrency)
            .unwrap_or(DEFAULT_MANAGER_MAX_CONCURRENCY)
            .clamp(MIN_MANAGER_MAX_CONCURRENCY, MAX_MANAGER_MAX_CONCURRENCY)
    }

    pub fn configured_chat_max_concurrency(&self) -> Option<usize> {
        self.agent_config
            .as_ref()
            .and_then(|cfg| cfg.chat_max_concurrency)
            .map(|value| value.clamp(MIN_CHAT_MAX_CONCURRENCY, MAX_CHAT_MAX_CONCURRENCY))
    }

    pub fn effective_chat_max_concurrency(&self) -> usize {
        self.configured_chat_max_concurrency()
            .unwrap_or(DEFAULT_CHAT_MAX_CONCURRENCY)
    }

    pub fn effective_show_worker_progress_card(&self) -> bool {
        self.agent_config
            .as_ref()
            .and_then(|cfg| cfg.manager_show_worker_progress_card)
            .unwrap_or(true)
    }

    /// Whether Feishu group main-chat `@bot` replies default to auto-creating a thread.
    /// Defaults to `true` when omitted (including legacy persisted configs).
    pub fn effective_group_reply_in_thread(&self) -> bool {
        self.agent_config
            .as_ref()
            .and_then(|cfg| cfg.group_reply_in_thread)
            .unwrap_or(true)
    }

    /// Effective Feishu group thread selective auto-follow configuration.
    /// Legacy configs without this field default safely to `mention_only`.
    pub fn effective_group_thread_auto_follow(&self) -> GroupThreadAutoFollowConfig {
        let mut cfg = self.group_thread_auto_follow.clone().unwrap_or_default();
        cfg.normalize();
        cfg
    }

    /// Effective Feishu non-owner P2P direct-message policy.
    /// Defaults to `deny` when omitted in legacy configs.
    pub fn effective_non_owner_dm_policy(&self) -> NonOwnerDmPolicy {
        self.non_owner_dm_policy
    }
}

// ---------------------------------------------------------------------------
// Target
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImTarget {
    pub id: String,
    pub provider_id: String,
    pub display_name: String,
    pub receive_id_type: String,
    pub receive_id: String,
    #[serde(default = "default_msg_type")]
    pub default_msg_type: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
}

// ---------------------------------------------------------------------------
// Outbound send capabilities
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImSendSupportLevel {
    Native,
    Degraded,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImSendPartCapability {
    pub support: ImSendSupportLevel,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivered_as: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImSendCapabilities {
    pub provider_id: String,
    pub provider_type: ImProviderType,
    pub destinations: Vec<String>,
    pub receive_id_types: Vec<String>,
    pub parts: BTreeMap<String, ImSendPartCapability>,
    #[serde(default)]
    pub requires_context: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImProgressPresentation {
    MutableCard,
    StructuredEvents,
    #[default]
    TextOnly,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImInteractionCapabilities {
    #[serde(default)]
    pub typing: bool,
    #[serde(default)]
    pub progress: ImProgressPresentation,
    #[serde(default)]
    pub mutable_message: bool,
    #[serde(default)]
    pub native_reply: bool,
    #[serde(default)]
    pub reactions: bool,
    #[serde(default)]
    pub recall: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImConversationCapabilities {
    #[serde(default)]
    pub direct: bool,
    #[serde(default)]
    pub group: bool,
    #[serde(default)]
    pub thread: bool,
    #[serde(default)]
    pub mention: bool,
    #[serde(default)]
    pub requires_context: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImChannelCapabilities {
    pub send: ImSendCapabilities,
    #[serde(default)]
    pub interaction: ImInteractionCapabilities,
    #[serde(default)]
    pub conversation: ImConversationCapabilities,
}

impl ImSendCapabilities {
    pub fn part(&self, kind: &str) -> Option<&ImSendPartCapability> {
        self.parts.get(kind)
    }
}

fn default_msg_type() -> String {
    "interactive".to_string()
}

// ---------------------------------------------------------------------------
// Provider Policy
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImProviderPolicyStatus {
    Active,
    Removed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImPermission {
    ReadStatus,
    SendMessage,
    ManageTarget,
    ManageRoute,
    ManageSchedule,
    ExecuteScript,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImScriptPolicyBinding {
    #[serde(default)]
    pub shell_policy_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_policy_id: Option<String>,
    #[serde(default)]
    pub allow_script_text: bool,
    #[serde(default)]
    pub allow_script_file: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImProviderPolicy {
    pub policy_id: String,
    pub provider_id: String,
    pub provider_type: ImProviderType,
    pub identity_key_type: String,
    pub identity_key_masked: String,
    pub status: ImProviderPolicyStatus,
    #[serde(default)]
    pub permissions: BTreeSet<ImPermission>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script_policy_binding: Option<ImScriptPolicyBinding>,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
}

// ---------------------------------------------------------------------------
// Route
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImEventType {
    MessageReceive,
    AppMention,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImEventMatcher {
    #[serde(default)]
    pub chat_ids: Vec<String>,
    #[serde(default)]
    pub user_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyword: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub regex: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyTarget {
    OriginalChat,
    SpecificTarget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyMode {
    TextSummary,
    CardTemplate(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ImRouteAction {
    RunScriptAndReply {
        #[serde(skip_serializing_if = "Option::is_none")]
        script_text: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        script_file: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        #[serde(default = "default_reply_target")]
        reply_target: ReplyTarget,
        #[serde(default = "default_reply_mode")]
        reply_mode: ReplyMode,
    },
    /// Forward the message to an LLM agent and reply with the model's response.
    /// The global agent config (base_url, api_key, model) is loaded from ImAgentConfigStore.
    /// Per-route overrides (system_prompt, model) are specified here.
    AgentChat {
        /// Override the default system prompt for this route
        #[serde(skip_serializing_if = "Option::is_none")]
        system_prompt: Option<String>,
        /// Override the default model for this route
        #[serde(skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// Where to send the reply
        #[serde(default = "default_reply_target")]
        reply_target: ReplyTarget,
    },
    /// Forward the message to an external CLI agent adapter such as Codex CLI.
    ExternalCliAgentChat {
        /// Optional adapter override for this route. Empty uses global/channel config.
        #[serde(skip_serializing_if = "Option::is_none")]
        adapter: Option<String>,
        /// Optional one-off instructions appended before the inbound message.
        #[serde(skip_serializing_if = "Option::is_none")]
        instructions: Option<String>,
        /// Where to send the reply
        #[serde(default = "default_reply_target")]
        reply_target: ReplyTarget,
        /// Optional route-level delivery override. Empty uses global/channel config.
        #[serde(skip_serializing_if = "Option::is_none")]
        delivery_mode: Option<ExternalCliDeliveryMode>,
    },
}

fn default_reply_target() -> ReplyTarget {
    ReplyTarget::OriginalChat
}

fn default_reply_mode() -> ReplyMode {
    ReplyMode::TextSummary
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImRoute {
    pub id: String,
    pub provider_id: String,
    pub name: String,
    #[serde(default)]
    pub enabled: bool,
    pub event_type: ImEventType,
    pub matcher: ImEventMatcher,
    pub action: ImRouteAction,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_max_output_bytes")]
    pub max_output_bytes: u64,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
}

fn default_timeout_ms() -> u64 {
    30_000
}

fn default_max_output_bytes() -> u64 {
    1_048_576 // 1 MB
}

// ---------------------------------------------------------------------------
// Schedule
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ScheduleTrigger {
    Cron {
        expr: String,
        #[serde(default = "default_schedule_timezone")]
        timezone: String,
    },
    Interval {
        every_ms: u64,
    },
    Once {
        run_at: u64,
    },
}

fn default_schedule_timezone() -> String {
    "UTC".to_string()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskScript {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Optional delivery mode for pure `script` schedules:
    /// `always` (default, backward compatible), `auto` (silent when stdout is empty or `NO_ACTION`,
    /// otherwise delivers script stdout directly), or `silent` (record run history only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_mode: Option<super::manager_schedule_types::ManagerScheduleDeliveryMode>,
}

impl TaskScript {
    pub fn is_empty(&self) -> bool {
        self.script_text
            .as_deref()
            .is_none_or(|value| value.trim().is_empty())
            && self
                .script_file
                .as_deref()
                .is_none_or(|value| value.trim().is_empty())
    }
}

pub fn script_task_input_preview(script: &TaskScript) -> String {
    let mut parts = Vec::new();
    if let Some(script_text) = script
        .script_text
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        parts.push(format!("Script Text:\n{script_text}"));
    }
    if let Some(script_file) = script
        .script_file
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        parts.push(format!("Script File:\n{script_file}"));
    }
    if let Some(cwd) = script
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        parts.push(format!("Working Directory:\n{cwd}"));
    }
    if !script.env.is_empty() {
        let env = script
            .env
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join("\n");
        parts.push(format!("Environment:\n{env}"));
    }
    parts.join("\n\n")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleTaskType {
    #[default]
    Script,
    Agent,
    Manager,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScheduleAgentTask {
    /// Preset prompt sent to the agent when the schedule fires.
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_config: Option<ExternalCliAdapterConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_ref: Option<ScheduleConversationRef>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleConversationRef {
    pub adapter: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub updated_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConcurrencyPolicy {
    Forbid,
    #[default]
    SkipIfRunning,
    QueueOne,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RetryPolicy {
    #[serde(default)]
    pub max_retries: u32,
    #[serde(default)]
    pub delay_ms: u64,
}

fn default_schedule_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImSchedule {
    #[serde(default)]
    pub id: String,
    pub name: String,
    #[serde(default = "default_schedule_enabled")]
    pub enabled: bool,
    /// Stable caller-provided key used to make create requests idempotent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// Channel used for schedule notifications and injected send_msg defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_channel: Option<ImMessageChannelBinding>,
    pub trigger: ScheduleTrigger,
    #[serde(default)]
    pub task_type: ScheduleTaskType,
    #[serde(default)]
    pub script: TaskScript,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<ScheduleAgentTask>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager: Option<super::manager_schedule_types::ScheduleManagerTask>,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_max_output_bytes")]
    pub max_output_bytes: u64,
    #[serde(default)]
    pub concurrency_policy: ConcurrencyPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub misfire_policy: Option<super::manager_schedule_types::ScheduleMisfirePolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub misfire_grace_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_consecutive_failures: Option<u32>,
    #[serde(default)]
    pub retry: RetryPolicy,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_run_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_status: Option<TaskRunStatus>,
    #[serde(default)]
    pub run_count: u64,
    #[serde(default)]
    pub consecutive_failures: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_paused_reason: Option<String>,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
}

#[cfg(test)]
mod schedule_validation_tests {
    use super::*;

    fn schedule() -> ImSchedule {
        serde_json::from_value(serde_json::json!({
            "name": "valid",
            "message_channel": {
                "provider_id": "provider",
                "target_id": "owner",
                "target_mode": "owner"
            },
            "trigger": {"type": "interval", "every_ms": 1000},
            "task_type": "script",
            "script": {"script_text": "echo ok"}
        }))
        .unwrap()
    }

    #[test]
    fn schedule_reliability_limits_are_validated() {
        let mut value = schedule();
        value.idempotency_key = Some(String::new());
        assert!(value
            .validate_for_save()
            .unwrap_err()
            .contains("idempotency_key"));
        value.idempotency_key = Some("x".repeat(257));
        assert!(value
            .validate_for_save()
            .unwrap_err()
            .contains("idempotency_key"));
        value.idempotency_key = Some("stable".to_string());
        value.retry.max_retries = 11;
        assert!(value
            .validate_for_save()
            .unwrap_err()
            .contains("max_retries"));
        value.retry.max_retries = 10;
        value.retry.delay_ms = 86_400_001;
        assert!(value.validate_for_save().unwrap_err().contains("delay_ms"));
    }
}

// ---------------------------------------------------------------------------
// Task Run
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerSource {
    InboundMessage,
    Schedule,
    ManualRun,
    RemoteManualRun,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskRunStatus {
    Running,
    Success,
    Failed,
    Timeout,
    Rejected,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImTaskRun {
    pub run_id: String,
    pub trigger_source: TriggerSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    pub status: TaskRunStatus,
    pub started_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdout_preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stderr_preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdout_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stderr_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_type: Option<ScheduleTaskType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runner_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_final_response: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agent_tool_calls: Vec<ToolCallLog>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_plan_steps: Option<Vec<PlanStep>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub misfired: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_for_at: Option<u64>,
}

// ---------------------------------------------------------------------------
// Event
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImEventSource {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ImMention {
    #[serde(default)]
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_key: Option<String>,
    /// Set by trusted adapters/tests when the mention is known to target the
    /// current application bot. Raw Feishu events are verified against the
    /// bot identity before this flag is relied upon.
    #[serde(default)]
    pub is_bot: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ImMentionRepr {
    Legacy(String),
    Structured(ImMentionFields),
}

#[derive(Default, Deserialize)]
struct ImMentionFields {
    #[serde(default)]
    key: String,
    #[serde(default)]
    open_id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    tenant_key: Option<String>,
    #[serde(default)]
    is_bot: bool,
}

impl<'de> Deserialize<'de> for ImMention {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Ok(match ImMentionRepr::deserialize(deserializer)? {
            ImMentionRepr::Legacy(key) => Self {
                key,
                ..Default::default()
            },
            ImMentionRepr::Structured(fields) => Self {
                key: fields.key,
                open_id: fields.open_id,
                name: fields.name,
                tenant_key: fields.tenant_key,
                is_bot: fields.is_bot,
            },
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImDocCommentContext {
    pub file_token: String,
    pub file_type: String,
    pub comment_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice_type: Option<String>,
    #[serde(default)]
    pub is_mentioned: bool,
    #[serde(default)]
    pub is_whole: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_open_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImEventMessage {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub mentions: Vec<ImMention>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImImageAttachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<ImFileAttachment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<ImMessageReference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_content: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_time: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_time: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_comment: Option<ImDocCommentContext>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImMessageReference {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImImageAttachment {
    pub file_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_message_id: Option<String>,
    #[serde(default)]
    pub source: ImImageSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_base64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encrypted_query_param: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aes_key: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImImageSource {
    #[default]
    MessageResource,
    UploadedImage,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImFileMediaKind {
    #[default]
    File,
    Video,
    Voice,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImFileAttachment {
    pub file_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_base64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_url: Option<String>,
    #[serde(default)]
    pub media_kind: ImFileMediaKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encrypted_query_param: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aes_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImEvent {
    pub event_id: String,
    pub provider_id: String,
    pub provider_type: ImProviderType,
    pub event_type: String,
    pub source: ImEventSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<ImEventMessage>,
    pub received_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_digest: Option<String>,
}

// ---------------------------------------------------------------------------
// Message Log (unified inbound/outbound message record)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageDirection {
    Inbound,
    Outbound,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageStatus {
    Deferred,
    Success,
    Failed,
    Rejected,
    Recalled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImMessageLog {
    pub id: String,
    pub provider_id: String,
    pub direction: MessageDirection,
    pub status: MessageStatus,
    pub timestamp: u64,
    /// For outbound: target_id; for inbound: sender open_id
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_name: Option<String>,
    /// Feishu message_id returned by API
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// "text" / "interactive" / etc.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub msg_type: Option<String>,
    /// Text preview (truncated for large messages)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_preview: Option<String>,
    /// Text content retained for resolving later message replies/quotes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// How the message was triggered
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<String>,
    /// Error message if failed
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Sender open_id (for inbound messages)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender_open_id: Option<String>,
    /// Event id (for inbound messages)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    /// Whether reaction was added successfully (for inbound)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reaction_added: Option<bool>,
}

// ---------------------------------------------------------------------------
// Send
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
    #[serde(default = "default_send_msg_type")]
    pub msg_type: String,
}

fn default_send_msg_type() -> String {
    "interactive".to_string()
}

impl Default for SendOptions {
    fn default() -> Self {
        Self {
            uuid: None,
            msg_type: default_send_msg_type(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadedImage {
    pub image_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderValidation {
    pub valid: bool,
    #[serde(default)]
    pub errors: Vec<String>,
}

// ---------------------------------------------------------------------------
// Connection
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    Disconnected,
    Connecting,
    Connected,
    Reconnecting,
    AuthenticationRequired,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionStatus {
    pub state: ConnectionState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_connected_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_event_at: Option<u64>,
    #[serde(default)]
    pub reconnect_count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl Default for ConnectionStatus {
    fn default() -> Self {
        Self {
            state: ConnectionState::Disconnected,
            last_connected_at: None,
            last_event_at: None,
            reconnect_count: 0,
            last_error: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Remote IM Gateway Command
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteImGatewayAction {
    ListProviders,
    GetProvider,
    ValidateProvider,
    GetConnectionStatus,
    ConnectProvider,
    DisconnectProvider,
    ListTargets,
    GetTarget,
    AddTarget,
    UpdateTarget,
    DeleteTarget,
    SendMessage,
    ListRoutes,
    AddRoute,
    UpdateRoute,
    DeleteRoute,
    ListSchedules,
    AddSchedule,
    UpdateSchedule,
    DeleteSchedule,
    ListRuns,
    ExecuteScript,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteImGatewayCommand {
    pub action: RemoteImGatewayAction,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    #[serde(default)]
    pub payload: serde_json::Value,
}

// ---------------------------------------------------------------------------
// Safe Summaries (for remote responses)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderSafeSummary {
    pub provider_id: String,
    pub provider_type: ImProviderType,
    pub enabled: bool,
    pub connection_state: ConnectionState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_id_masked: Option<String>,
    pub secret_configured: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_connected_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_event_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetSafeSummary {
    pub target_id: String,
    pub provider_id: String,
    pub display_name: String,
    pub receive_id_type: String,
    pub receive_id_masked: String,
    pub enabled: bool,
}

// ---------------------------------------------------------------------------
// Task Execution Request
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImTaskExecutionRequest {
    pub provider_id: String,
    pub trigger_source: TriggerSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script_policy_binding: Option<ImScriptPolicyBinding>,
    pub script: TaskScript,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_max_output_bytes")]
    pub max_output_bytes: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn localhost_weixin_base_url_requires_explicit_debug_test_opt_in() {
        let provider = ImProviderConfig {
            id: "weixin-local".to_string(),
            provider_type: ImProviderType::Weixin,
            display_name: "Weixin Local".to_string(),
            enabled: true,
            base_url: Some("http://127.0.0.1:12345".to_string()),
            app_id: None,
            secret_ref: None,
            owner_open_id: None,
            owner_auth_enabled: true,
            non_owner_dm_policy: Default::default(),
            event_connection_enabled: false,
            event_types: Vec::new(),
            agent_config: None,
            group_thread_auto_follow: None,
            created_at: 0,
            updated_at: 0,
        };

        assert_eq!(
            normalize_weixin_base_url_with_loopback(provider.base_url.as_deref(), false),
            WEIXIN_BASE_URL
        );
        assert_eq!(
            normalize_weixin_base_url_with_loopback(provider.base_url.as_deref(), true),
            "http://127.0.0.1:12345"
        );
        assert_eq!(
            normalize_weixin_base_url_with_loopback(Some("https://evil.example"), true),
            WEIXIN_BASE_URL
        );
    }

    #[test]
    fn feishu_loopback_base_url_requires_explicit_debug_test_opt_in() {
        let loopback = "http://127.0.0.1:12345/open-apis/";
        assert_eq!(
            normalize_feishu_base_url_with_loopback(Some(loopback), false),
            FEISHU_BASE_URL
        );
        assert_eq!(
            normalize_feishu_base_url_with_loopback(Some(loopback), true),
            "http://127.0.0.1:12345/open-apis"
        );
        assert_eq!(
            normalize_feishu_base_url_with_loopback(Some("http://example.com/open-apis"), true),
            FEISHU_BASE_URL
        );
    }

    #[test]
    fn external_cli_agent_chat_delivery_mode_is_optional_route_override() {
        let action: ImRouteAction = serde_json::from_value(serde_json::json!({
            "type": "external_cli_agent_chat"
        }))
        .expect("deserialize external cli action");
        match action {
            ImRouteAction::ExternalCliAgentChat { delivery_mode, .. } => {
                assert_eq!(delivery_mode, None);
            }
            other => panic!("unexpected action: {other:?}"),
        }

        let action: ImRouteAction = serde_json::from_value(serde_json::json!({
            "type": "external_cli_agent_chat",
            "delivery_mode": "no_im"
        }))
        .expect("deserialize external cli action with override");
        match action {
            ImRouteAction::ExternalCliAgentChat { delivery_mode, .. } => {
                assert_eq!(delivery_mode, Some(ExternalCliDeliveryMode::NoIm));
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }
}
