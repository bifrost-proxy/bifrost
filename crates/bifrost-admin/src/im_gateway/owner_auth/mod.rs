pub mod classifier;
pub mod coordinator;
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
    TurnApprovalLease, DEFAULT_OWNER_APPROVAL_TIMEOUT_SECS, OWNER_APPROVAL_TOKEN_ENV,
    OWNER_APPROVAL_TURN_ID_ENV, OWNER_APPROVAL_URL_ENV,
};
pub use store::ImOwnerGrantStore;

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
    ThreadSession,
    Always,
}

impl OwnerGrantScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ThreadSession => "thread_session",
            Self::Always => "always",
        }
    }
}

/// Decision clicked by the Owner on an approval card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerApprovalDecision {
    AllowOnce,
    AllowThreadSession,
    AllowAlways,
    Deny,
    DenyAndStop,
}

impl OwnerApprovalDecision {
    pub fn parse_action_token(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "once" | "allow_once" => Some(Self::AllowOnce),
            "thread" | "thread_session" | "allow_thread_session" => Some(Self::AllowThreadSession),
            "always" | "allow_always" => Some(Self::AllowAlways),
            "deny" => Some(Self::Deny),
            "deny_stop" | "deny_and_stop" => Some(Self::DenyAndStop),
            _ => None,
        }
    }

    pub fn action_token(self) -> &'static str {
        match self {
            Self::AllowOnce => "once",
            Self::AllowThreadSession => "thread",
            Self::AllowAlways => "always",
            Self::Deny => "deny",
            Self::DenyAndStop => "deny_stop",
        }
    }

    pub fn is_allow(self) -> bool {
        matches!(
            self,
            Self::AllowOnce | Self::AllowThreadSession | Self::AllowAlways
        )
    }

    pub fn display_zh(self) -> &'static str {
        match self {
            Self::AllowOnce => "已允许本次",
            Self::AllowThreadSession => "已授予本话题始终允许",
            Self::AllowAlways => "已授予始终允许",
            Self::Deny => "已拒绝",
            Self::DenyAndStop => "已拒绝并停止任务",
        }
    }
}

/// Stored grant record returned via Admin API / CLI / WebUI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerGrant {
    pub grant_id: String,
    pub provider_id: String,
    pub requester_open_id: String,
    pub granted_by_open_id: String,
    pub scope: OwnerGrantScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_scope_key: Option<String>,
    pub risk_tier: RiskTier,
    pub action_pattern: String,
    pub summary: String,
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
