//! Owner grants are scoped by account, chat and session. Multi-use grants
//! must be consumed atomically, including across worker processes.
use super::{OwnerGrant, OwnerGrantScope, RiskTier};
use bifrost_core::{BifrostError, Result};
use std::path::Path;
pub(crate) mod sqlite;
pub(crate) trait OwnerGrants: Send + Sync {
    fn db_path(&self) -> &Path;
    fn file_path(&self) -> &Path;
    fn insert(&self, grant: OwnerGrant) -> Result<OwnerGrant>;
    fn list_for_provider(&self, provider_id: &str) -> Result<Vec<OwnerGrant>>;
    fn consume(&self, request: &GrantQuery<'_>) -> Option<OwnerGrant>;
    fn revoke_session_grants(
        &self,
        provider_id: &str,
        session_key: &str,
        thread_scope_key: Option<&str>,
    ) -> Result<usize>;
    fn revoke_grant(&self, provider_id: &str, grant_id: &str) -> Result<bool>;
    fn clear_provider_grants(&self, provider_id: &str) -> Result<usize>;
}
pub struct ImOwnerGrantStore(Box<dyn OwnerGrants>);
impl ImOwnerGrantStore {
    pub fn new(data_dir: &Path) -> Self {
        Self(crate::database::registry::owner_grants(data_dir))
    }
    pub fn db_path(&self) -> &Path {
        self.0.db_path()
    }
    pub fn file_path(&self) -> &Path {
        self.0.file_path()
    }
    pub fn list_for_provider(&self, provider_id: &str) -> Result<Vec<OwnerGrant>> {
        self.0.list_for_provider(provider_id)
    }
    pub fn revoke_session_grants(
        &self,
        provider_id: &str,
        session_key: &str,
        thread_scope_key: Option<&str>,
    ) -> Result<usize> {
        self.0
            .revoke_session_grants(provider_id, session_key, thread_scope_key)
    }
    pub fn revoke_grant(&self, provider_id: &str, grant_id: &str) -> Result<bool> {
        self.0.revoke_grant(provider_id, grant_id)
    }
    pub fn clear_provider_grants(&self, provider_id: &str) -> Result<usize> {
        self.0.clear_provider_grants(provider_id)
    }
    pub fn add_grant(&self, mut grant: OwnerGrant) -> Result<OwnerGrant> {
        if !grant.risk_tier.allows_persistent_grant() {
            return Err(BifrostError::Config(format!(
                "risk tier '{}' cannot be granted persistently",
                grant.risk_tier.as_str()
            )));
        }

        let chat_id = grant
            .chat_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToString::to_string);
        let thread_scope_key = grant
            .thread_scope_key
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToString::to_string);
        let session_key = grant
            .session_key
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToString::to_string);

        match grant.scope {
            OwnerGrantScope::MultiUse => {
                if chat_id.is_none() {
                    return Err(BifrostError::Config(
                        "multi_use grant requires a non-empty chat_id for group isolation"
                            .to_string(),
                    ));
                }
                let max_uses = grant.max_uses.unwrap_or(0);
                if max_uses == 0 {
                    return Err(BifrostError::Config(
                        "multi_use grant requires max_uses > 0".to_string(),
                    ));
                }
                if grant.use_count >= max_uses {
                    return Err(BifrostError::Config(
                        "multi_use grant is already exhausted (use_count >= max_uses)".to_string(),
                    ));
                }
                grant.max_uses = Some(max_uses);
            }
            OwnerGrantScope::SessionAlways | OwnerGrantScope::ThreadSession => {
                if thread_scope_key.is_none() && session_key.is_none() {
                    return Err(BifrostError::Config(
                        "session grant requires a non-empty session_key or thread_scope_key"
                            .to_string(),
                    ));
                }
                grant.max_uses = None;
                grant.use_count = 0;
            }
            OwnerGrantScope::Always => {
                grant.max_uses = None;
                grant.use_count = 0;
            }
        }

        grant.chat_id = chat_id;
        grant.thread_scope_key = thread_scope_key;
        grant.session_key = session_key;

        self.0.insert(grant)
    }
    #[allow(clippy::too_many_arguments)]
    pub fn try_consume_matching_grant(
        &self,
        provider_id: &str,
        chat_id: Option<&str>,
        requester_open_id: &str,
        session_key: &str,
        thread_scope_key: &str,
        risk_tier: RiskTier,
        action_pattern: &str,
    ) -> Option<OwnerGrant> {
        if !risk_tier.allows_persistent_grant() {
            return None;
        }
        let effective_chat_id = chat_id
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or("");
        if effective_chat_id.is_empty() {
            // Fail closed when chat_id is unknown — prevents cross-group reuse.
            return None;
        }

        self.0.consume(&GrantQuery {
            provider_id,
            chat_id: effective_chat_id,
            requester: requester_open_id,
            session_key,
            thread_scope_key,
            risk_tier,
            action_pattern,
        })
    }
}

pub(crate) struct GrantQuery<'a> {
    provider_id: &'a str,
    chat_id: &'a str,
    requester: &'a str,
    session_key: &'a str,
    thread_scope_key: &'a str,
    risk_tier: RiskTier,
    action_pattern: &'a str,
}
impl GrantQuery<'_> {
    // Resolve scope priority under the repository lock. A competing process
    // may consume the last use between the scan and the conditional update.
    fn select(
        &self,
        candidates: &[OwnerGrant],
        mut claim: impl FnMut(&OwnerGrant) -> Option<OwnerGrant>,
    ) -> Option<OwnerGrant> {
        let matches =
            |g: &&OwnerGrant| grant_pattern_matches(&g.action_pattern, self.action_pattern);
        let mut allowed = candidates.iter().filter(matches);
        if let Some(session) = allowed.clone().find(|g| {
            matches!(
                g.scope,
                OwnerGrantScope::SessionAlways | OwnerGrantScope::ThreadSession
            ) && session_grant_matches(g, self.session_key, self.thread_scope_key)
        }) {
            return Some(session.clone());
        }
        if let Some(consumed) = allowed
            .clone()
            .filter(|g| g.scope == OwnerGrantScope::MultiUse)
            .find_map(&mut claim)
        {
            return Some(consumed);
        }
        allowed
            .find(|g| g.scope == OwnerGrantScope::Always)
            .cloned()
    }
}
fn session_grant_matches(grant: &OwnerGrant, session_key: &str, thread_scope_key: &str) -> bool {
    let matches_session = !session_key.trim().is_empty()
        && grant
            .session_key
            .as_deref()
            .is_some_and(|s| s == session_key);
    let matches_thread = !thread_scope_key.trim().is_empty()
        && grant
            .thread_scope_key
            .as_deref()
            .is_some_and(|t| t == thread_scope_key);
    matches_session || matches_thread
}

fn grant_pattern_matches(grant_pattern: &str, action_pattern: &str) -> bool {
    if grant_pattern == "*" || grant_pattern == action_pattern {
        return true;
    }
    if let Some(prefix) = grant_pattern.strip_suffix('/') {
        return action_pattern == prefix || action_pattern.starts_with(grant_pattern);
    }
    false
}
