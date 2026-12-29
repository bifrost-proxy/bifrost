pub mod classifier;
pub mod coordinator;
pub mod outbound_redact;
pub mod store;

#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};

use crate::im_gateway::types::{ImEvent, ImProviderConfig, ImProviderType};

pub use classifier::{
    classify_action, redact_sensitive_preview, ActionClassification, ActionClassificationInput,
};
pub use coordinator::{
    ActiveTurnApprovalContext, ApprovalCheckResponse, ApprovalDeliveryOutcome,
    OwnerApprovalCardDeliverer, OwnerApprovalCoordinator, OwnerApprovalPrompt,
    OwnerApprovalResolution, OwnerApprovalResolveOutcome, OwnerApprovalTimeoutError,
    OwnerTakeoverPromoteOutcome, TurnApprovalLease, OWNER_APPROVAL_TIMEOUT_ENV,
    OWNER_APPROVAL_TOKEN_ENV, OWNER_APPROVAL_TURN_ID_ENV, OWNER_APPROVAL_URL_ENV,
    OWNER_TAKEOVER_SETTLEMENT_LABEL, SKIP_ACTION_FEEDBACK_REASON,
};
pub use outbound_redact::{redact_outbound_credentials, redact_outbound_json_value};
pub use store::ImOwnerGrantStore;

pub const DEFAULT_MULTI_USE_GRANT_COUNT: u32 = 5;
pub const MAX_MULTI_USE_GRANT_COUNT: u32 = 100;

/// Authoritative caller role computed in Rust from platform-verified sender identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallerRole {
    Owner,
    NonOwner,
}

impl CallerRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::NonOwner => "non_owner",
        }
    }
}

/// Four-tier automatic sensitivity and mutation classification for non-owner turns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskTier {
    PublicRead,
    Write,
    SensitiveRead,
    CriticalSensitive,
}

impl RiskTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PublicRead => "public_read",
            Self::Write => "write",
            Self::SensitiveRead => "sensitive_read",
            Self::CriticalSensitive => "critical_sensitive",
        }
    }

    pub fn display_zh(self) -> &'static str {
        match self {
            Self::PublicRead => "公开只读",
            Self::Write => "写操作",
            Self::SensitiveRead => "敏感数据读",
            Self::CriticalSensitive => "高危敏感操作",
        }
    }

    pub fn requires_approval(self) -> bool {
        !matches!(self, Self::PublicRead)
    }

    pub fn allows_persistent_grant(self) -> bool {
        matches!(self, Self::Write | Self::SensitiveRead)
    }
}

/// Scope of an Owner authorization grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerGrantScope {
    MultiUse,
    SessionAlways,
    /// Legacy alias retained for backward-compatible API/migration reading.
    ThreadSession,
    /// Legacy alias retained for backward-compatible API/migration reading.
    Always,
}

impl OwnerGrantScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MultiUse => "multi_use",
            Self::SessionAlways => "session_always",
            Self::ThreadSession => "thread_session",
            Self::Always => "always",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "multi_use" | "multi" => Some(Self::MultiUse),
            "session_always" | "session" => Some(Self::SessionAlways),
            "thread_session" | "thread" => Some(Self::ThreadSession),
            "always" => Some(Self::Always),
            _ => None,
        }
    }
}

/// Decision clicked by the Owner on an approval card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerApprovalDecision {
    AllowOnce,
    AllowMultiUse(u32),
    AllowSessionAlways,
    Skip,
    Deny,
    DenyAndStop,
}

impl OwnerApprovalDecision {
    pub fn parse_action_token(token: &str) -> Option<Self> {
        let lower = token.trim().to_ascii_lowercase();
        if let Some(rest) = lower
            .strip_prefix("multi:")
            .or_else(|| lower.strip_prefix("multi_use:"))
            .or_else(|| lower.strip_prefix("allow_multi:"))
        {
            let count = rest.trim().parse::<u32>().ok()?;
            if (1..=MAX_MULTI_USE_GRANT_COUNT).contains(&count) {
                return Some(Self::AllowMultiUse(count));
            }
            return None;
        }
        match lower.as_str() {
            "once" | "allow_once" => Some(Self::AllowOnce),
            "multi" | "multi_use" | "allow_multi" => {
                Some(Self::AllowMultiUse(DEFAULT_MULTI_USE_GRANT_COUNT))
            }
            // Backward-compatible: legacy `thread` and `always` buttons resolve into
            // chat+session scoped `AllowSessionAlways` (never cross-group permanent grants).
            "session"
            | "session_always"
            | "allow_session"
            | "allow_session_always"
            | "thread"
            | "thread_session"
            | "allow_thread_session"
            | "always"
            | "allow_always" => Some(Self::AllowSessionAlways),
            "skip" | "skip_step" => Some(Self::Skip),
            "deny" => Some(Self::Deny),
            "deny_stop" | "deny_and_stop" => Some(Self::DenyAndStop),
            _ => None,
        }
    }

    pub fn action_token(self) -> String {
        match self {
            Self::AllowOnce => "once".to_string(),
            Self::AllowMultiUse(n) => format!("multi:{n}"),
            Self::AllowSessionAlways => "session".to_string(),
            Self::Skip => "skip".to_string(),
            Self::Deny => "deny".to_string(),
            Self::DenyAndStop => "deny_stop".to_string(),
        }
    }

    pub fn is_allow(self) -> bool {
        matches!(
            self,
            Self::AllowOnce | Self::AllowMultiUse(_) | Self::AllowSessionAlways
        )
    }

    pub fn is_persistent_grant(self) -> bool {
        matches!(self, Self::AllowMultiUse(_) | Self::AllowSessionAlways)
    }

    pub fn display_zh(self) -> String {
        match self {
            Self::AllowOnce => "已允许本次".to_string(),
            Self::AllowMultiUse(n) => format!("已授予允许 {n} 次（本群有效）"),
            Self::AllowSessionAlways => "已授予本会话始终有效".to_string(),
            Self::Skip => "已跳过此步（继续完成剩余分析）".to_string(),
            Self::Deny => "已拒绝".to_string(),
            Self::DenyAndStop => "已拒绝并停止任务".to_string(),
        }
    }
}

/// Stored grant record returned via Admin API / CLI / WebUI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerGrant {
    pub grant_id: String,
    pub provider_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    pub requester_open_id: String,
    pub granted_by_open_id: String,
    pub scope: OwnerGrantScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_scope_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_key: Option<String>,
    pub risk_tier: RiskTier,
    pub action_pattern: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_uses: Option<u32>,
    #[serde(default)]
    pub use_count: u32,
    pub created_at: u64,
}

/// Compute authoritative `CallerRole` for an inbound event on a provider.
///
/// Feishu `open_id` is 1:1 identical across P2P, group, thread, and card
/// callbacks under the same `app_id`.
pub fn resolve_caller_role(
    provider: &ImProviderConfig,
    sender_open_id: Option<&str>,
) -> CallerRole {
    let owner = provider
        .owner_open_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let sender = sender_open_id
        .map(str::trim)
        .filter(|value| !value.is_empty());
    match (owner, sender) {
        (Some(owner_id), Some(sender_id)) if owner_id == sender_id => CallerRole::Owner,
        _ => CallerRole::NonOwner,
    }
}

/// Returns true when hard Owner authorization gating applies to this turn.
pub fn requires_owner_authorization_gate(provider: &ImProviderConfig, event: &ImEvent) -> bool {
    if provider.provider_type != ImProviderType::Feishu || !provider.owner_auth_enabled {
        return false;
    }
    resolve_caller_role(provider, event.source.user_id.as_deref()) == CallerRole::NonOwner
}

/// Returns true when `provider` is a Feishu provider with an explicit
/// `owner_open_id` configured and the inbound event sender is not that Owner
/// (regardless of whether `owner_auth_enabled` is true or whether the message
/// arrived via P2P or group chat). Used to guarantee non-owner turns never
/// route into or read from the Owner's private primary Manager session.
pub fn is_confirmed_feishu_non_owner_event(provider: &ImProviderConfig, event: &ImEvent) -> bool {
    if provider.provider_type != ImProviderType::Feishu {
        return false;
    }
    let Some(owner_id) = provider
        .owner_open_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return false;
    };
    let sender_id = event.source.user_id.as_deref().map(str::trim).unwrap_or("");
    sender_id != owner_id
}

/// Returns true when this inbound event is a non-owner group (or shared doc comment)
/// turn under an owner-auth-enabled Feishu provider, where private Owner context,
/// local non-workspace image uploads, and raw credential echoes must be strictly isolated.
pub fn is_non_owner_group_event(provider: &ImProviderConfig, event: &ImEvent) -> bool {
    if !requires_owner_authorization_gate(provider, event) {
        return false;
    }
    let is_doc_comment = event
        .message
        .as_ref()
        .and_then(|msg| msg.doc_comment.as_ref())
        .is_some();
    if is_doc_comment {
        return true;
    }
    !matches!(event.source.chat_type.as_deref(), Some("p2p"))
}

/// Sanitize a host filesystem path before rendering it in `/status` or `/pwd`
/// replies for non-owner group callers so Owner's home directory, OS username,
/// and internal `~/.bifrost` paths are never disclosed.
pub fn sanitize_display_work_dir_for_non_owner(raw_path: &str) -> String {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed == "N/A" {
        return trimmed.to_string();
    }
    let normalized = trimmed.replace('\\', "/");
    let lower = normalized.to_ascii_lowercase();
    if lower.contains("/.bifrost") || lower == ".bifrost" || lower.ends_with("/.bifrost") {
        return "[workspace]".to_string();
    }

    let home_prefix = dirs::home_dir().map(|h| {
        h.display()
            .to_string()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_string()
    });
    let is_under_home = home_prefix.as_deref().is_some_and(|home| {
        !home.is_empty() && (normalized == home || normalized.starts_with(&format!("{home}/")))
    }) || lower.starts_with("/users/")
        || lower.starts_with("/home/")
        || (lower.len() >= 9 && lower[1..].starts_with(":/users/"));

    if is_under_home {
        let is_exact_home = home_prefix
            .as_deref()
            .is_some_and(|home| normalized.trim_end_matches('/') == home);
        if is_exact_home {
            return "[workspace]".to_string();
        }
        let segments: Vec<&str> = normalized
            .split('/')
            .filter(|seg| !seg.is_empty())
            .collect();
        // `/Users/<name>` or `/home/<name>` has only 2 segments — don't leak username!
        if segments.len() <= 2 {
            return "[workspace]".to_string();
        }
        let basename = segments.last().copied().unwrap_or("workspace");
        return format!("[workspace]/{basename}");
    }

    normalized
}

/// Build the stable thread scope key for `ThreadSession` grants.
pub fn build_thread_scope_key(provider_id: &str, event: &ImEvent, session_key: &str) -> String {
    let chat_id = event
        .source
        .chat_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or("unknown");
    if let Some(thread_id) = event
        .message
        .as_ref()
        .and_then(|msg| msg.thread_id.as_deref().or(msg.root_id.as_deref()))
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        return format!("feishu:{provider_id}:{chat_id}:thread:{thread_id}");
    }
    format!("feishu:{provider_id}:{chat_id}:session:{session_key}")
}

/// Render the authoritative `[Bifrost IM Trusted Caller Context]` prompt block.
pub fn render_trusted_caller_context(provider: &ImProviderConfig, event: &ImEvent) -> String {
    let mode = if provider.owner_auth_enabled {
        "enabled"
    } else {
        "disabled"
    };
    let owner_display = provider
        .owner_open_id
        .as_deref()
        .and_then(sanitize_identity_token)
        .unwrap_or_else(|| "unset".to_string());
    let sender_display = event
        .source
        .user_id
        .as_deref()
        .and_then(sanitize_identity_token)
        .unwrap_or_else(|| "unknown".to_string());
    let role = resolve_caller_role(provider, event.source.user_id.as_deref());
    let mut lines = vec![
        "[Bifrost IM Trusted Caller Context]".to_string(),
        format!("Owner Auth Mode: {mode}"),
        format!("Provider Owner OpenID: {owner_display}"),
        format!("Current Sender OpenID: {sender_display}"),
        format!("Caller Role: {}", role.as_str()),
    ];
    if provider.provider_type == ImProviderType::Feishu
        && provider.owner_auth_enabled
        && role == CallerRole::NonOwner
    {
        lines.push(
            "Security Policy: This turn was initiated by a non-owner caller. Public workspace reads are allowed; any write operation, sensitive data read, or critical secret access is strictly gated by Bifrost Owner approval at runtime."
                .to_string(),
        );
    }
    lines.push("[End Bifrost IM Trusted Caller Context]".to_string());
    lines.join("\n")
}

fn sanitize_identity_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clean: String = trimmed
        .chars()
        .filter(|ch| !ch.is_control())
        .take(128)
        .collect();
    (!clean.is_empty()).then_some(clean)
}

/// Strip Feishu `<at ...>...</at>` mentions and leading `@name` mentions from a
/// group message so we can accurately inspect the Owner's actual text intent.
fn strip_leading_mentions(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    loop {
        let trimmed = s.trim_start();
        if let Some(rest) = trimmed.strip_prefix("<at") {
            if let Some(close_idx) = rest.find("</at>") {
                s = rest[close_idx + "</at>".len()..].to_string();
                continue;
            }
        }
        if let Some(rest) = trimmed.strip_prefix('@') {
            if let Some(ws_idx) = rest.find(char::is_whitespace) {
                s = rest[ws_idx..].to_string();
                continue;
            } else {
                return String::new();
            }
        }
        return trimmed.trim().to_string();
    }
}

/// Returns true when an Owner message is a control/slash command (such as
/// `/stop`, `/cancel`, `/reset`, `/clear`, `/new`, `/resume new`, `/status`, etc.)
/// that must NOT trigger automatic Owner takeover authorization promotion.
pub fn is_owner_control_command_blocking_takeover(raw_text: &str) -> bool {
    let clean = strip_leading_mentions(raw_text);
    if clean.is_empty() {
        return true;
    }
    if clean.starts_with('/') {
        return true;
    }
    let lower = clean.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "stop" | "cancel" | "abort" | "停止" | "取消" | "中止"
    )
}

/// Returns true when an Owner message (after stripping `@mention` tags and
/// trailing punctuation) is purely a continue/approval confirmation (e.g.
/// `继续`, `继续吧`, `continue`, `go`, `ok`, `同意`, `允许`, `批准`, `放行`,
/// `可以`, `好`) with no extra substantive instructions.
pub fn is_pure_owner_continue_ack(raw_text: &str) -> bool {
    let clean = strip_leading_mentions(raw_text);
    let normalized = clean
        .trim_matches(|ch: char| {
            ch.is_whitespace()
                || matches!(
                    ch,
                    '!' | '！'
                        | '.'
                        | '。'
                        | '~'
                        | '～'
                        | ','
                        | '，'
                        | '?'
                        | '？'
                        | '、'
                        | ';'
                        | '；'
                )
        })
        .to_ascii_lowercase();
    if normalized.is_empty() {
        return false;
    }
    matches!(
        normalized.as_str(),
        "继续"
            | "继续吧"
            | "继续啊"
            | "继续呀"
            | "继续执行"
            | "继续跑"
            | "继续做"
            | "同意"
            | "同意继续"
            | "允许"
            | "允许继续"
            | "批准"
            | "放行"
            | "可以"
            | "可以继续"
            | "好"
            | "好的"
            | "行"
            | "行的"
            | "没问题"
            | "确认"
            | "通过"
            | "授权"
            | "准了"
            | "continue"
            | "go"
            | "go ahead"
            | "proceed"
            | "ok"
            | "okay"
            | "yes"
            | "yep"
            | "sure"
            | "approve"
            | "approved"
            | "allow"
            | "lgtm"
            | "resume"
    )
}
