use std::collections::{BTreeMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::conversation_scope::ConversationScope;
use super::group_context::ImGroupContextStore;
use super::manager_store::WORKER_SESSION_KEY_PREFIX;
use super::owner_auth::{
    is_confirmed_feishu_non_owner_event, is_non_owner_group_event, redact_outbound_credentials,
    resolve_caller_role, CallerRole,
};
use super::provider_store::ImProviderStore;
use super::session_state::{
    list_session_states, upsert_session_state, ImAgentSessionMessage, ImAgentSessionState,
};
use super::types::{ImEvent, ImProviderConfig, ImProviderType};

pub const MAX_PEER_SUMMARY_ENTRIES: usize = 5;
pub const MAX_PEER_ACTIVITY_CHARS: usize = 80;
pub const DEFAULT_PEER_READ_TAIL: usize = 10;
pub const MAX_PEER_READ_TAIL: usize = 50;
pub const DEFAULT_PEER_MESSAGE_MAX_CHARS: usize = 500;
pub const MAX_PEER_MESSAGE_MAX_CHARS: usize = 2_000;
const RUNNING_STATUS_STALE_MS: u64 = 15 * 60 * 1_000;
const MAX_PERSISTED_PEER_MESSAGES: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerTrustLevel {
    Owner,
    Untrusted,
}

impl PeerTrustLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Untrusted => "untrusted",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacePeerSession {
    pub session_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    pub provider_type: String,
    pub scope: String,
    pub scope_kind: String,
    pub workspace_dir: String,
    pub status: String,
    pub trust_level: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity: Option<String>,
    pub updated_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerSessionTurn {
    pub role: String,
    pub content: String,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerSessionReadResult {
    pub session: WorkspacePeerSession,
    pub tail: usize,
    pub total_turns: usize,
    pub turns: Vec<PeerSessionTurn>,
}

#[derive(Debug, Clone, Default)]
pub struct LiveSessionPeerHint {
    pub session_key: String,
    pub work_dir: Option<String>,
    pub title: Option<String>,
    pub last_user_message: Option<String>,
    pub last_response: Option<String>,
    pub updated_at: u64,
    pub is_running: bool,
}

/// Normalize a workspace directory path for cross-provider aggregation.
///
/// Uses `fs::canonicalize` when the path exists (resolving symlinks such as
/// macOS `/var` -> `/private/var`), falling back to lexical normalization so
/// paths that are not yet created on disk still aggregate deterministically.
pub fn normalize_workspace_dir(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lexical = lexically_normalize(Path::new(trimmed));
    let resolved = std::fs::canonicalize(&lexical)
        .or_else(|_| canonicalize_existing_ancestor(&lexical))
        .unwrap_or(lexical);
    let display = resolved.to_string_lossy().to_string();
    let trimmed_sep = if display.len() > 1 {
        display.trim_end_matches(['/', '\\']).to_string()
    } else {
        display
    };
    #[cfg(windows)]
    {
        trimmed_sep
            .strip_prefix(r"\\?\")
            .unwrap_or(&trimmed_sep)
            .replace('\\', "/")
            .to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        trimmed_sep
    }
}

fn canonicalize_existing_ancestor(path: &Path) -> std::io::Result<PathBuf> {
    let mut suffix = Vec::new();
    let mut cur = path;
    while !cur.exists() {
        let Some(name) = cur.file_name() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "no existing ancestor",
            ));
        };
        suffix.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "no existing parent",
            ));
        };
        cur = parent;
    }
    let mut base = std::fs::canonicalize(cur)?;
    for part in suffix.into_iter().rev() {
        base.push(part);
    }
    Ok(base)
}

fn lexically_normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

pub fn is_excluded_peer_session_key(session_key: &str) -> bool {
    let trimmed = session_key.trim();
    trimmed.is_empty()
        || trimmed.starts_with(WORKER_SESSION_KEY_PREFIX)
        || trimmed.starts_with("im_runner_call:")
        || trimmed.starts_with("queued:")
}

/// Evaluate whether an inbound IM event belongs to a trusted Owner session or an
/// untrusted external/non-owner session for Workspace Peer Registry boundaries.
pub fn evaluate_event_peer_trust(
    provider: &ImProviderConfig,
    event: &ImEvent,
    group_store: Option<&ImGroupContextStore>,
) -> PeerTrustLevel {
    if provider.provider_type == ImProviderType::Webhook {
        return PeerTrustLevel::Untrusted;
    }
    if is_non_owner_group_event(provider, event)
        || is_confirmed_feishu_non_owner_event(provider, event)
    {
        return PeerTrustLevel::Untrusted;
    }
    if provider.provider_type == ImProviderType::Feishu
        && super::group_context::is_feishu_group_event(event)
    {
        if let (Some(store), Some(chat_id)) = (group_store, event.source.chat_id.as_deref()) {
            if store.is_non_owner_dm_group(&provider.id, chat_id) {
                return PeerTrustLevel::Untrusted;
            }
        }
    }
    if matches!(
        provider.provider_type,
        ImProviderType::Weixin | ImProviderType::WeChat
    ) {
        if event.source.chat_type.as_deref() == Some("group") {
            return PeerTrustLevel::Untrusted;
        }
        let owner_configured = provider
            .owner_open_id
            .as_deref()
            .map(str::trim)
            .is_some_and(|v| !v.is_empty());
        if owner_configured
            && resolve_caller_role(provider, event.source.user_id.as_deref()) != CallerRole::Owner
        {
            return PeerTrustLevel::Untrusted;
        }
    }
    PeerTrustLevel::Owner
}

/// Returns `true` when the given Manager session is allowed to receive the
/// Workspace Peer Sessions summary inside `[Context]`.
///
/// Security boundary: non-Owner, untrusted external group, and Webhook sessions
/// must never receive Owner private Peer summaries.
pub fn can_session_view_peers(
    provider: &ImProviderConfig,
    session_key: &str,
    is_group_route: bool,
) -> bool {
    if !provider.is_manager_mode() || is_excluded_peer_session_key(session_key) {
        return false;
    }
    match provider.provider_type {
        ImProviderType::Webhook => false,
        ImProviderType::Weixin | ImProviderType::WeChat => {
            if is_group_route || session_key.contains(":group:") {
                return false;
            }
            if let Some(owner) = provider
                .owner_open_id
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                let suffix = session_key.rsplit(':').next().unwrap_or("");
                if !suffix.is_empty() && suffix != owner {
                    return false;
                }
            }
            true
        }
        ImProviderType::Feishu => {
            if let Some(owner) = provider
                .owner_open_id
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                if provider.owner_auth_enabled
                    && (is_group_route || session_key.contains(":group:"))
                    && session_key != format!("{}:{owner}", provider.id)
                    && !session_key.contains(":owner:group:")
                {
                    return false;
                }
                if !session_key.contains(":group:")
                    && !session_key.contains(":doc:")
                    && !session_key.contains(":p2p:")
                {
                    if let Some((_, uid)) = session_key.split_once(':') {
                        if !uid.is_empty() && uid != owner {
                            return false;
                        }
                    }
                }
            }
            true
        }
    }
}

/// Verify whether a persisted/active `requester_session` holds Owner trust for
/// cross-session Peer listing and reading via the Admin API / CLI.
pub fn is_session_trusted_owner_for_peer_access(
    session_key: &str,
    state: Option<&ImAgentSessionState>,
    provider_store: &ImProviderStore,
    group_store: &ImGroupContextStore,
) -> bool {
    let trimmed = session_key.trim();
    if is_excluded_peer_session_key(trimmed) {
        return false;
    }
    if state
        .and_then(|s| s.trust_level.as_deref())
        .is_some_and(|level| level.eq_ignore_ascii_case(PeerTrustLevel::Untrusted.as_str()))
    {
        return false;
    }
    let provider_id = state
        .and_then(|s| s.provider_id.as_deref())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string)
        .or_else(|| infer_provider_id_from_key(trimmed));

    if let Some(pid) = provider_id {
        if let Some(provider) = provider_store.get(&pid) {
            if provider.provider_type == ImProviderType::Webhook {
                return false;
            }
            if provider.provider_type == ImProviderType::Feishu {
                if let Some(chat_id) = extract_group_chat_id_from_session_key(trimmed) {
                    if group_store.is_non_owner_dm_group(&provider.id, chat_id) {
                        return false;
                    }
                }
                if state.and_then(|s| s.trust_level.as_deref())
                    == Some(PeerTrustLevel::Owner.as_str())
                {
                    return true;
                }
                if let Some(owner) = provider
                    .owner_open_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                {
                    if trimmed == format!("{pid}:{owner}") {
                        return true;
                    }
                    if provider.owner_auth_enabled
                        && ((trimmed.contains(":group:") && !trimmed.contains(":owner:group:"))
                            || trimmed.contains(":doc:"))
                    {
                        return false;
                    }
                    if let Some((_, uid)) = trimmed.split_once(':') {
                        if !trimmed.starts_with("im:") && uid != owner {
                            return false;
                        }
                    }
                }
            }
            if matches!(
                provider.provider_type,
                ImProviderType::Weixin | ImProviderType::WeChat
            ) {
                if trimmed.contains(":group:") {
                    return false;
                }
                if let Some(owner) = provider
                    .owner_open_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                {
                    if let Some((_, uid)) = trimmed.split_once(':') {
                        if !uid.is_empty() && uid != owner {
                            return false;
                        }
                    }
                }
            }
        }
    }
    true
}

/// Persist Workspace Peer Registry metadata on turn start or completion.
#[allow(clippy::too_many_arguments)]
pub fn record_peer_session_activity(
    session_key: &str,
    adapter: &str,
    runner_id: Option<&str>,
    workspace_dir: &Path,
    provider: Option<&ImProviderConfig>,
    scope: &ConversationScope,
    trust_level: PeerTrustLevel,
    status: &str,
    user_message: Option<&str>,
    assistant_response: Option<&str>,
) {
    if is_excluded_peer_session_key(session_key) {
        return;
    }
    let normalized_ws = normalize_workspace_dir(workspace_dir);
    if normalized_ws.is_empty() {
        return;
    }
    let provider_id = provider.map(|p| p.id.clone());
    let provider_type = provider
        .map(|p| provider_type_label(p.provider_type).to_string())
        .unwrap_or_else(|| {
            if provider_id.is_some() {
                "im".to_string()
            } else {
                "web".to_string()
            }
        });
    let scope_label = scope.compact_label();
    let now = now_millis();

    let _ = upsert_session_state(session_key, adapter, runner_id, |state| {
        state.work_dir = Some(normalized_ws.clone());
        state.provider_id = provider_id.clone();
        state.provider_type = Some(provider_type.clone());
        state.conversation_scope = Some(scope_label.clone());
        state.trust_level = Some(trust_level.as_str().to_string());
        state.status = Some(status.to_string());
        if let Some(user_msg) = user_message.map(str::trim).filter(|s| !s.is_empty()) {
            let redacted = redact_peer_text(user_msg);
            state.last_user_message = Some(redacted.clone());
            if state.title.is_none() {
                state.title = Some(truncate_single_line(&redacted, MAX_PEER_ACTIVITY_CHARS));
            }
            push_bounded_message(&mut state.messages, "user", redacted, now);
        }
        if let Some(resp) = assistant_response.map(str::trim).filter(|s| !s.is_empty()) {
            let redacted = redact_peer_text(resp);
            state.last_response = Some(redacted.clone());
            push_bounded_message(&mut state.messages, "assistant", redacted, now);
        }
    });
}

fn push_bounded_message(
    messages: &mut Vec<ImAgentSessionMessage>,
    role: &str,
    content: String,
    timestamp: u64,
) {
    if content.is_empty() {
        return;
    }
    let already_last = messages
        .last()
        .is_some_and(|m| m.role == role && m.content == content);
    if !already_last {
        messages.push(ImAgentSessionMessage {
            role: role.to_string(),
            content,
            timestamp: Some(timestamp),
            content_parts: None,
        });
    }
    if messages.len() > MAX_PERSISTED_PEER_MESSAGES {
        let excess = messages.len() - MAX_PERSISTED_PEER_MESSAGES;
        messages.drain(0..excess);
    }
}

/// List peer sessions sharing the same normalized `workspace_dir`.
pub fn list_workspace_peers(
    workspace_dir: &Path,
    exclude_session_key: Option<&str>,
    provider_store: Option<&ImProviderStore>,
    active_turn_keys: &HashSet<String>,
    live_hints: &[LiveSessionPeerHint],
    limit: usize,
) -> Vec<WorkspacePeerSession> {
    let target_ws = normalize_workspace_dir(workspace_dir);
    if target_ws.is_empty() || limit == 0 {
        return Vec::new();
    }
    let exclude = exclude_session_key.map(str::trim).filter(|v| !v.is_empty());
    let states = list_session_states();
    list_workspace_peers_from_states(
        &target_ws,
        exclude,
        &states,
        provider_store,
        active_turn_keys,
        live_hints,
        limit,
        now_millis(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn list_workspace_peers_from_states(
    normalized_target_ws: &str,
    exclude_session_key: Option<&str>,
    states: &[ImAgentSessionState],
    provider_store: Option<&ImProviderStore>,
    active_turn_keys: &HashSet<String>,
    live_hints: &[LiveSessionPeerHint],
    limit: usize,
    now_ms: u64,
) -> Vec<WorkspacePeerSession> {
    let mut latest_by_key: BTreeMap<String, &ImAgentSessionState> = BTreeMap::new();
    for state in states {
        let key = state.session_key.trim();
        if is_excluded_peer_session_key(key) {
            continue;
        }
        if exclude_session_key.is_some_and(|ex| ex == key) {
            continue;
        }
        let Some(ws) = state.work_dir.as_deref().map(Path::new) else {
            continue;
        };
        if normalize_workspace_dir(ws) != normalized_target_ws {
            continue;
        }
        let replace = latest_by_key
            .get(key)
            .map(|existing| {
                (state.updated_at, state.updated_seq) > (existing.updated_at, existing.updated_seq)
            })
            .unwrap_or(true);
        if replace {
            latest_by_key.insert(key.to_string(), state);
        }
    }

    let mut peers: BTreeMap<String, WorkspacePeerSession> = BTreeMap::new();
    for (session_key, state) in latest_by_key {
        let peer = build_peer_entry_from_state(
            &session_key,
            state,
            normalized_target_ws,
            provider_store,
            active_turn_keys,
            now_ms,
        );
        peers.insert(session_key, peer);
    }

    for hint in live_hints {
        let key = hint.session_key.trim();
        if is_excluded_peer_session_key(key) || exclude_session_key.is_some_and(|ex| ex == key) {
            continue;
        }
        let Some(ws) = hint.work_dir.as_deref().map(Path::new) else {
            continue;
        };
        if normalize_workspace_dir(ws) != normalized_target_ws {
            continue;
        }
        if let Some(existing) = peers.get_mut(key) {
            if hint.is_running || active_turn_keys.contains(key) {
                existing.status = "running".to_string();
            }
            if hint.updated_at > existing.updated_at {
                existing.updated_at = hint.updated_at;
            }
            if existing.last_activity.is_none() {
                existing.last_activity = hint
                    .last_user_message
                    .as_deref()
                    .or(hint.last_response.as_deref())
                    .or(hint.title.as_deref())
                    .map(|raw| {
                        truncate_single_line(&redact_peer_text(raw), MAX_PEER_ACTIVITY_CHARS)
                    })
                    .filter(|s| !s.is_empty());
            }
        } else {
            let provider_id = infer_provider_id_from_key(key);
            let provider_cfg = provider_id
                .as_deref()
                .and_then(|pid| provider_store.and_then(|store| store.get(pid)));
            let provider_type = provider_cfg
                .as_ref()
                .map(|p| provider_type_label(p.provider_type).to_string())
                .unwrap_or_else(|| {
                    if provider_id.is_some() {
                        "im".to_string()
                    } else {
                        "web".to_string()
                    }
                });
            let scope = ConversationScope::infer_from_session_key(
                key,
                provider_cfg.as_ref().map(|p| p.provider_type),
            );
            let last_activity = hint
                .last_user_message
                .as_deref()
                .or(hint.last_response.as_deref())
                .or(hint.title.as_deref())
                .map(|raw| truncate_single_line(&redact_peer_text(raw), MAX_PEER_ACTIVITY_CHARS))
                .filter(|s| !s.is_empty());
            let trust = if provider_type == "webhook" {
                PeerTrustLevel::Untrusted
            } else {
                PeerTrustLevel::Owner
            };
            peers.insert(
                key.to_string(),
                WorkspacePeerSession {
                    session_key: key.to_string(),
                    provider_id,
                    provider_type,
                    scope: scope.compact_label(),
                    scope_kind: scope.kind_label().to_string(),
                    workspace_dir: normalized_target_ws.to_string(),
                    status: if hint.is_running || active_turn_keys.contains(key) {
                        "running".to_string()
                    } else {
                        "idle".to_string()
                    },
                    trust_level: trust.as_str().to_string(),
                    last_activity,
                    updated_at: hint.updated_at,
                    adapter: None,
                    title: hint
                        .title
                        .as_deref()
                        .map(|t| {
                            truncate_single_line(&redact_peer_text(t), MAX_PEER_ACTIVITY_CHARS)
                        })
                        .filter(|s| !s.is_empty()),
                },
            );
        }
    }

    let mut list: Vec<WorkspacePeerSession> = peers.into_values().collect();
    list.sort_by(|a, b| {
        let a_running = a.status == "running";
        let b_running = b.status == "running";
        b_running
            .cmp(&a_running)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.session_key.cmp(&b.session_key))
    });
    list.truncate(limit);
    list
}

fn build_peer_entry_from_state(
    session_key: &str,
    state: &ImAgentSessionState,
    normalized_ws: &str,
    provider_store: Option<&ImProviderStore>,
    active_turn_keys: &HashSet<String>,
    now_ms: u64,
) -> WorkspacePeerSession {
    let provider_id = state
        .provider_id
        .clone()
        .or_else(|| infer_provider_id_from_key(session_key));
    let provider_cfg = provider_id
        .as_deref()
        .and_then(|pid| provider_store.and_then(|store| store.get(pid)));
    let provider_type = state
        .provider_type
        .clone()
        .or_else(|| {
            provider_cfg
                .as_ref()
                .map(|p| provider_type_label(p.provider_type).to_string())
        })
        .unwrap_or_else(|| {
            if provider_id.is_some() {
                "im".to_string()
            } else {
                "web".to_string()
            }
        });
    let inferred_scope = ConversationScope::infer_from_session_key(
        session_key,
        provider_cfg.as_ref().map(|p| p.provider_type),
    );
    let scope = state
        .conversation_scope
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| inferred_scope.compact_label());
    let is_running = active_turn_keys.contains(session_key)
        || (state.status.as_deref() == Some("running")
            && now_ms.saturating_sub(state.updated_at) <= RUNNING_STATUS_STALE_MS);
    let status = if is_running { "running" } else { "idle" }.to_string();
    let last_activity_raw = state
        .last_user_message
        .as_deref()
        .or(state.last_response.as_deref())
        .or(state.title.as_deref())
        .or_else(|| state.messages.last().map(|m| m.content.as_str()));
    let last_activity = last_activity_raw
        .map(|raw| truncate_single_line(&redact_peer_text(raw), MAX_PEER_ACTIVITY_CHARS))
        .filter(|s| !s.is_empty());
    let title = state
        .title
        .as_deref()
        .map(|raw| truncate_single_line(&redact_peer_text(raw), MAX_PEER_ACTIVITY_CHARS))
        .filter(|s| !s.is_empty());
    let trust_level = state.trust_level.clone().unwrap_or_else(|| {
        if provider_type == "webhook" {
            PeerTrustLevel::Untrusted.as_str().to_string()
        } else {
            PeerTrustLevel::Owner.as_str().to_string()
        }
    });
    WorkspacePeerSession {
        session_key: session_key.to_string(),
        provider_id,
        provider_type,
        scope,
        scope_kind: inferred_scope.kind_label().to_string(),
        workspace_dir: normalized_ws.to_string(),
        status,
        trust_level,
        last_activity,
        updated_at: state.updated_at,
        adapter: (!state.adapter.trim().is_empty()).then(|| state.adapter.clone()),
        title,
    }
}

/// Render a compact bounded Workspace Peer Sessions summary block for Manager `[Context]`.
///
/// Returns `None` when there are no other peers so zero extra tokens are spent.
pub fn render_peer_sessions_summary_block(peers: &[WorkspacePeerSession]) -> Option<String> {
    if peers.is_empty() {
        return None;
    }
    let mut lines = Vec::with_capacity(peers.len().min(MAX_PEER_SUMMARY_ENTRIES) + 1);
    lines.push("Peers (same workspace):".to_string());
    for peer in peers.iter().take(MAX_PEER_SUMMARY_ENTRIES) {
        let provider_label = peer
            .provider_id
            .as_deref()
            .filter(|v| !v.trim().is_empty())
            .map(|pid| format!("{}({})", pid, peer.provider_type))
            .unwrap_or_else(|| peer.provider_type.clone());
        let activity = peer.last_activity.as_deref().unwrap_or("-");
        lines.push(format!(
            "- {} | {} | {} | {} | {}",
            peer.session_key, provider_label, peer.scope, peer.status, activity
        ));
    }
    Some(lines.join("\n"))
}

/// Read the latest bounded, redacted conversation turns for a peer session.
pub fn read_peer_session_turns(
    session_key: &str,
    state: Option<&ImAgentSessionState>,
    live_history: Option<&[bifrost_agent::ChatMessage]>,
    tail: usize,
    max_chars: usize,
) -> (usize, Vec<PeerSessionTurn>) {
    let tail = tail.clamp(1, MAX_PEER_READ_TAIL);
    let max_chars = max_chars.clamp(64, MAX_PEER_MESSAGE_MAX_CHARS);

    let mut raw_turns: Vec<(String, String, Option<u64>)> = Vec::new();

    // 1. Live in-memory session history if non-empty
    if let Some(history) = live_history {
        for msg in history {
            if matches!(msg.role.as_str(), "user" | "assistant") {
                if let Some(content) = msg
                    .content
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    raw_turns.push((msg.role.clone(), content.to_string(), None));
                }
            }
        }
    }

    // 2. Persisted JSONL conversation history file if still empty
    if raw_turns.is_empty() {
        let history_path = state
            .and_then(|s| s.history_path.as_deref())
            .map(PathBuf::from)
            .filter(|p| p.exists())
            .or_else(|| {
                let canonical = bifrost_agent::persistence::canonical_conversation_path(
                    &bifrost_agent::config::agent_home_dir(),
                    session_key,
                );
                canonical.exists().then_some(canonical)
            });
        if let Some(path) = history_path {
            if let Ok(report) = bifrost_agent::persistence::load_conversation_lossy(&path) {
                for msg in report.messages {
                    if matches!(msg.role.as_str(), "user" | "assistant") {
                        if let Some(content) = msg
                            .content
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            raw_turns.push((msg.role, content.to_string(), None));
                        }
                    }
                }
            }
        }
    }

    // 3. Persisted ImAgentSessionState.messages ring buffer
    if raw_turns.is_empty() {
        if let Some(state) = state {
            for msg in &state.messages {
                if matches!(msg.role.as_str(), "user" | "assistant")
                    && !msg.content.trim().is_empty()
                {
                    raw_turns.push((
                        msg.role.clone(),
                        msg.content.trim().to_string(),
                        msg.timestamp,
                    ));
                }
            }
        }
    }

    // 4. Fallback to last_user_message + last_response
    if raw_turns.is_empty() {
        if let Some(state) = state {
            if let Some(u) = state
                .last_user_message
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                raw_turns.push(("user".to_string(), u.to_string(), Some(state.updated_at)));
            }
            if let Some(a) = state
                .last_response
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                raw_turns.push((
                    "assistant".to_string(),
                    a.to_string(),
                    Some(state.updated_at),
                ));
            }
        }
    }

    let total_turns = raw_turns.len();
    let start = total_turns.saturating_sub(tail);
    let turns = raw_turns
        .into_iter()
        .skip(start)
        .map(|(role, content, timestamp)| {
            let redacted = redact_peer_text(&content);
            let (bounded, truncated) = truncate_with_flag(&redacted, max_chars);
            PeerSessionTurn {
                role,
                content: bounded,
                truncated,
                timestamp,
            }
        })
        .collect();
    (total_turns, turns)
}

/// Redact credentials, secrets, and Weixin `context_token` values from text before
/// exposing it in Peer summaries or cross-session reads.
pub fn redact_peer_text(raw: &str) -> String {
    let mut text = redact_outbound_credentials(raw, &[]).into_owned();
    for key in [
        "context_token",
        "contextToken",
        "bot_token",
        "botToken",
        "app_secret",
        "appSecret",
        "tenant_access_token",
    ] {
        text = scrub_key_value_token(&text, key);
    }
    text
}

fn scrub_key_value_token(input: &str, key: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let needle = key.to_ascii_lowercase();
    if !lower.contains(&needle) {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let lower_bytes = lower.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    while let Some(rel) = lower[cursor..].find(&needle) {
        let start = cursor + rel;
        let after_key = start + needle.len();
        out.push_str(&input[cursor..after_key]);
        let mut idx = after_key;
        while idx < bytes.len() && matches!(bytes[idx], b'"' | b'\'' | b' ' | b'\t') {
            out.push(bytes[idx] as char);
            idx += 1;
        }
        if idx < bytes.len() && matches!(bytes[idx], b'=' | b':') {
            out.push(bytes[idx] as char);
            idx += 1;
            while idx < bytes.len() && matches!(bytes[idx], b' ' | b'\t') {
                out.push(bytes[idx] as char);
                idx += 1;
            }
            let quote = if idx < bytes.len() && matches!(bytes[idx], b'"' | b'\'') {
                let q = bytes[idx];
                out.push(q as char);
                idx += 1;
                Some(q)
            } else {
                None
            };
            let val_start = idx;
            while idx < bytes.len() {
                let b = bytes[idx];
                let stop = match quote {
                    Some(q) => b == q,
                    None => {
                        b.is_ascii_whitespace()
                            || matches!(b, b',' | b';' | b'&' | b')' | b'}' | b']')
                    }
                };
                if stop {
                    break;
                }
                idx += 1;
            }
            if idx > val_start {
                out.push_str("[REDACTED]");
            }
            if let Some(q) = quote {
                if idx < bytes.len() && lower_bytes[idx] == q {
                    out.push(q as char);
                    idx += 1;
                }
            }
        }
        cursor = idx;
    }
    out.push_str(&input[cursor..]);
    out
}

pub fn provider_type_label(provider_type: ImProviderType) -> &'static str {
    match provider_type {
        ImProviderType::Feishu => "feishu",
        ImProviderType::Weixin => "weixin",
        ImProviderType::WeChat => "we_chat",
        ImProviderType::Webhook => "webhook",
    }
}

pub fn infer_provider_id_from_key(session_key: &str) -> Option<String> {
    let trimmed = session_key.trim();
    if let Some(rest) = trimmed.strip_prefix("im:") {
        let pid = rest.split(':').next()?.trim();
        return (!pid.is_empty()).then(|| pid.to_string());
    }
    if let Some(rest) = trimmed.strip_prefix("direct:") {
        let pid = rest.split(':').next()?.trim();
        return (!pid.is_empty()).then(|| pid.to_string());
    }
    if trimmed.starts_with("web:")
        || trimmed.starts_with("webui:")
        || trimmed.starts_with("cli:")
        || trimmed.starts_with(WORKER_SESSION_KEY_PREFIX)
    {
        return None;
    }
    let (pid, _) = trimmed.split_once(':')?;
    let pid = pid.trim();
    (!pid.is_empty()).then(|| pid.to_string())
}

fn extract_group_chat_id_from_session_key(session_key: &str) -> Option<&str> {
    let after_group = session_key.split_once(":group:")?.1;
    let chat_id = after_group
        .split(":thread:")
        .next()
        .unwrap_or(after_group)
        .trim();
    (!chat_id.is_empty()).then_some(chat_id)
}

fn truncate_single_line(raw: &str, max_chars: usize) -> String {
    let single: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    truncate_with_flag(&single, max_chars).0
}

fn truncate_with_flag(raw: &str, max_chars: usize) -> (String, bool) {
    let mut chars = raw.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        (format!("{prefix}…"), true)
    } else {
        (prefix, false)
    }
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
#[path = "peer_registry_tests.rs"]
mod tests;
