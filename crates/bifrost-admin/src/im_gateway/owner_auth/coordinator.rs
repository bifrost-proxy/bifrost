use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use dashmap::DashMap;
use ring::digest::{digest, SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tracing::{info, warn};

use super::{
    classify_action, ActionClassification, ActionClassificationInput, ImOwnerGrantStore,
    OwnerApprovalDecision, OwnerGrant, OwnerGrantScope, RiskTier,
};

pub const OWNER_APPROVAL_TIMEOUT_ENV: &str = "BIFROST_OWNER_APPROVAL_TIMEOUT_SECS";
pub const OWNER_APPROVAL_URL_ENV: &str = "BIFROST_OWNER_APPROVAL_URL";
pub const OWNER_APPROVAL_TOKEN_ENV: &str = "BIFROST_OWNER_APPROVAL_TOKEN";
pub const OWNER_APPROVAL_TURN_ID_ENV: &str = "BIFROST_OWNER_APPROVAL_TURN_ID";
pub const SKIP_ACTION_FEEDBACK_REASON: &str =
    "该风险操作已被跳过，请在不执行该动作的前提下继续完成剩余分析或回复。";
pub const OWNER_TAKEOVER_SETTLEMENT_LABEL: &str = "✅ 主人已在会话中发消息继续（自动切换为已授权）";

const MAX_SETTLED_APPROVAL_RECORDS: usize = 512;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type TurnStopCallback = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

/// Metadata carried when asking the IM layer to deliver an Owner approval card.
#[derive(Debug, Clone)]
pub struct OwnerApprovalPrompt {
    pub approval_id: String,
    pub provider_id: String,
    pub owner_open_id: String,
    pub requester_open_id: String,
    pub requester_name: Option<String>,
    pub source_chat_id: Option<String>,
    pub source_chat_type: Option<String>,
    pub source_thread_id: Option<String>,
    pub source_message_id: Option<String>,
    pub session_key: String,
    pub classification: ActionClassification,
}

#[derive(Debug, Clone, Default)]
pub struct ApprovalDeliveryOutcome {
    pub card_message_id: Option<String>,
    pub card_is_ephemeral: bool,
    pub delivered_via_dm: bool,
    pub summary_markdown: String,
}

/// Callback implemented by the IM handler layer to deliver and settle approval cards.
pub trait OwnerApprovalCardDeliverer: Send + Sync {
    fn deliver_approval_card(
        &self,
        prompt: OwnerApprovalPrompt,
    ) -> BoxFuture<'static, Result<ApprovalDeliveryOutcome, String>>;

    fn settle_approval_card(
        &self,
        settlement: OwnerApprovalCardSettlement,
    ) -> BoxFuture<'static, ()>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerApprovalCardSettlement {
    pub provider_id: String,
    pub owner_open_id: String,
    pub approval_id: String,
    pub source_chat_id: Option<String>,
    pub card_message_id: Option<String>,
    pub card_is_ephemeral: bool,
    pub summary_markdown: String,
    pub decision_label: String,
    pub resolved_at_ms: u64,
    pub grant_id: Option<String>,
    pub include_stop_button: bool,
}

/// Context registered for an active non-owner turn so internal approval checks
/// and `app_server` approval callbacks share identical authorization state.
#[derive(Clone)]
pub struct ActiveTurnApprovalContext {
    pub turn_id: String,
    pub provider_id: String,
    pub owner_open_id: Option<String>,
    pub requester_open_id: String,
    pub requester_name: Option<String>,
    pub source_chat_id: Option<String>,
    pub source_chat_type: Option<String>,
    pub source_thread_id: Option<String>,
    pub source_message_id: Option<String>,
    pub session_key: String,
    pub thread_scope_key: String,
    pub workspace_roots: Vec<String>,
    pub deliverer: Arc<dyn OwnerApprovalCardDeliverer>,
    pub stop_callback: TurnStopCallback,
    /// Shared atomic flag flipped to `true` when the Owner sends a normal
    /// continuation message in the same chat/thread while this turn is active.
    pub owner_takeover_authorized: Arc<AtomicBool>,
}

/// Summary returned when an Owner message promotes an active non-owner session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnerTakeoverPromoteOutcome {
    pub promoted_turns: usize,
    pub released_approvals: usize,
}

/// Result returned to `app_server` or the internal PreToolUse HTTP endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalCheckResponse {
    pub decision: String,
    pub allowed: bool,
    #[serde(default)]
    pub skipped: bool,
    pub stop_turn: bool,
    pub risk_tier: RiskTier,
    pub action_pattern: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerApprovalResolution {
    pub decision: OwnerApprovalDecision,
    pub grant_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnerApprovalResolveOutcome {
    Resolved {
        approval_id: String,
        decision: OwnerApprovalDecision,
        grant_id: Option<String>,
        session_key: String,
        settlement: Box<OwnerApprovalCardSettlement>,
    },
    UnauthorizedOperator,
    NotFoundOrExpired,
    CriticalAlwaysRejected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerApprovalTimeoutError;

struct PendingOwnerApproval {
    provider_id: String,
    owner_open_id: String,
    requester_open_id: String,
    source_chat_id: Option<String>,
    session_key: String,
    thread_scope_key: String,
    turn_id: String,
    classification: ActionClassification,
    card_message_id: Option<String>,
    card_is_ephemeral: bool,
    summary_markdown: String,
    deliverer: Arc<dyn OwnerApprovalCardDeliverer>,
    stop_callback: TurnStopCallback,
    tx: oneshot::Sender<OwnerApprovalResolution>,
}

#[derive(Clone)]
struct SettledApprovalStopInfo {
    provider_id: String,
    owner_open_id: String,
    session_key: String,
    stop_callback: TurnStopCallback,
}

/// RAII lease returned when registering a non-owner turn; drops token & cancels
/// any lingering pending approvals when the turn finishes.
pub struct TurnApprovalLease {
    coordinator: Arc<OwnerApprovalCoordinator>,
    token_hash: String,
    turn_id: String,
    bearer_token: String,
}

impl TurnApprovalLease {
    pub fn bearer_token(&self) -> &str {
        &self.bearer_token
    }

    pub fn turn_id(&self) -> &str {
        &self.turn_id
    }
}

impl Drop for TurnApprovalLease {
    fn drop(&mut self) {
        self.coordinator
            .unregister_turn(&self.token_hash, &self.turn_id);
    }
}

/// RAII guard removing a pending approval entry if `evaluate_and_wait` is
/// dropped/cancelled (e.g. client HTTP disconnect or task abort) before settlement.
struct PendingApprovalCleanupGuard<'a> {
    pending: &'a DashMap<String, PendingOwnerApproval>,
    approval_id: String,
}

impl Drop for PendingApprovalCleanupGuard<'_> {
    fn drop(&mut self) {
        self.pending.remove(&self.approval_id);
    }
}

/// Central coordinator bridging `app_server`, `PreToolUse` hooks, Feishu approval
/// cards, callback verification, optional timeouts, instant stop, and grant persistence.
pub struct OwnerApprovalCoordinator {
    grant_store: Arc<ImOwnerGrantStore>,
    active_turns_by_token_hash: DashMap<String, ActiveTurnApprovalContext>,
    pending_approvals: DashMap<String, PendingOwnerApproval>,
    settled_stop_info: DashMap<String, SettledApprovalStopInfo>,
    default_timeout: Option<Duration>,
}

impl OwnerApprovalCoordinator {
    pub fn new(grant_store: Arc<ImOwnerGrantStore>) -> Self {
        Self::with_optional_timeout(grant_store, resolved_approval_timeout())
    }

    pub fn with_timeout(grant_store: Arc<ImOwnerGrantStore>, default_timeout: Duration) -> Self {
        Self::with_optional_timeout(grant_store, Some(default_timeout))
    }

    pub fn with_optional_timeout(
        grant_store: Arc<ImOwnerGrantStore>,
        default_timeout: Option<Duration>,
    ) -> Self {
        Self {
            grant_store,
            active_turns_by_token_hash: DashMap::new(),
            pending_approvals: DashMap::new(),
            settled_stop_info: DashMap::new(),
            default_timeout,
        }
    }

    pub fn timeout(&self) -> Option<Duration> {
        self.default_timeout
    }

    pub fn pending_count(&self) -> usize {
        self.pending_approvals.len()
    }

    pub fn grant_store(&self) -> &Arc<ImOwnerGrantStore> {
        &self.grant_store
    }

    /// Register a non-owner turn and mint an ephemeral 256-bit bearer token.
    pub fn register_turn(
        self: &Arc<Self>,
        context: ActiveTurnApprovalContext,
    ) -> TurnApprovalLease {
        let bearer_token = generate_ephemeral_token();
        let token_hash = sha256_hex(&bearer_token);
        let turn_id = context.turn_id.clone();
        self.active_turns_by_token_hash
            .insert(token_hash.clone(), context);
        TurnApprovalLease {
            coordinator: Arc::clone(self),
            token_hash,
            turn_id,
            bearer_token,
        }
    }

    /// Verify a bearer token presented to the internal approval HTTP endpoint.
    pub fn authenticate_token(&self, bearer_token: &str) -> Option<ActiveTurnApprovalContext> {
        let trimmed = bearer_token.trim();
        if trimmed.is_empty() {
            return None;
        }
        let presented_hash = sha256_hex(trimmed);
        // Constant-time verification over matching hash entry.
        self.active_turns_by_token_hash
            .get(&presented_hash)
            .filter(|entry| constant_time_eq(entry.key().as_bytes(), presented_hash.as_bytes()))
            .map(|entry| entry.value().clone())
    }

    fn unregister_turn(&self, token_hash: &str, turn_id: &str) {
        self.active_turns_by_token_hash.remove(token_hash);
        self.cancel_turn_pending_approvals(turn_id);
    }

    /// Cancel all pending approvals belonging to `turn_id` (fail closed).
    pub fn cancel_turn_pending_approvals(&self, turn_id: &str) {
        let keys: Vec<String> = self
            .pending_approvals
            .iter()
            .filter(|entry| entry.value().turn_id == turn_id)
            .map(|entry| entry.key().clone())
            .collect();
        for key in keys {
            if let Some((_, pending)) = self.pending_approvals.remove(&key) {
                let _ = pending.tx.send(OwnerApprovalResolution {
                    decision: OwnerApprovalDecision::Deny,
                    grant_id: None,
                });
            }
        }
    }

    /// Promote all active non-owner turns and auto-release all pending approvals
    /// matching `(provider_id, session_key | thread_scope_key)` when the verified
    /// Owner sends a continuation message in the same chat/thread.
    pub async fn promote_session_by_owner_message(
        &self,
        provider_id: &str,
        session_key: &str,
        thread_scope_key: &str,
        owner_open_id: &str,
    ) -> OwnerTakeoverPromoteOutcome {
        let owner = owner_open_id.trim();
        if owner.is_empty() {
            return OwnerTakeoverPromoteOutcome::default();
        }
        let session_key = session_key.trim();
        let thread_scope_key = thread_scope_key.trim();

        let matches_scope = |entry_session: &str, entry_thread: &str| {
            (!session_key.is_empty() && entry_session == session_key)
                || (!thread_scope_key.is_empty() && entry_thread == thread_scope_key)
        };

        let mut promoted_turns = 0usize;
        for entry in self.active_turns_by_token_hash.iter() {
            let ctx = entry.value();
            if ctx.provider_id == provider_id
                && ctx.owner_open_id.as_deref().map(str::trim) == Some(owner)
                && matches_scope(&ctx.session_key, &ctx.thread_scope_key)
            {
                ctx.owner_takeover_authorized.store(true, Ordering::SeqCst);
                promoted_turns += 1;
            }
        }

        let matching_approval_ids: Vec<String> = self
            .pending_approvals
            .iter()
            .filter(|entry| {
                let p = entry.value();
                p.provider_id == provider_id
                    && p.owner_open_id.trim() == owner
                    && matches_scope(&p.session_key, &p.thread_scope_key)
            })
            .map(|entry| entry.key().clone())
            .collect();

        let mut released_approvals = 0usize;
        for approval_id in matching_approval_ids {
            if let Some((_, pending)) = self.pending_approvals.remove(&approval_id) {
                let settlement = OwnerApprovalCardSettlement {
                    provider_id: pending.provider_id,
                    owner_open_id: pending.owner_open_id,
                    approval_id: approval_id.clone(),
                    source_chat_id: pending.source_chat_id,
                    card_message_id: pending.card_message_id,
                    card_is_ephemeral: pending.card_is_ephemeral,
                    summary_markdown: pending.summary_markdown,
                    decision_label: OWNER_TAKEOVER_SETTLEMENT_LABEL.to_string(),
                    resolved_at_ms: now_ms(),
                    grant_id: None,
                    include_stop_button: false,
                };
                let _ = pending.tx.send(OwnerApprovalResolution {
                    decision: OwnerApprovalDecision::AllowOnce,
                    grant_id: None,
                });
                pending.deliverer.settle_approval_card(settlement).await;
                released_approvals += 1;
            }
        }

        if promoted_turns > 0 || released_approvals > 0 {
            info!(
                provider_id,
                session_key,
                promoted_turns,
                released_approvals,
                "Owner message in chat promoted active non-owner session to authorized"
            );
        }

        OwnerTakeoverPromoteOutcome {
            promoted_turns,
            released_approvals,
        }
    }

    /// Classify an action, check existing grants, and suspend waiting for Owner
    /// approval when required. Fails closed on missing owner, delivery failure,
    /// cancellation, or timeout.
    pub async fn evaluate_and_wait(
        &self,
        context: &ActiveTurnApprovalContext,
        mut input: ActionClassificationInput,
    ) -> ApprovalCheckResponse {
        if input.workspace_roots.is_empty() {
            input.workspace_roots = context.workspace_roots.clone();
        }
        let classification = classify_action(&input);

        if context.owner_takeover_authorized.load(Ordering::SeqCst) {
            info!(
                provider_id = %context.provider_id,
                session_key = %context.session_key,
                risk_tier = %classification.risk_tier.as_str(),
                pattern = %classification.action_pattern,
                "auto-allowed action because Owner promoted this active turn via chat message"
            );
            return ApprovalCheckResponse {
                decision: "allow".to_string(),
                allowed: true,
                skipped: false,
                stop_turn: false,
                risk_tier: classification.risk_tier,
                action_pattern: classification.action_pattern,
                reason: "Owner authorized this turn by continuing in chat.".to_string(),
                approval_id: None,
                grant_id: None,
            };
        }

        if !classification.risk_tier.requires_approval() {
            return ApprovalCheckResponse {
                decision: "allow".to_string(),
                allowed: true,
                skipped: false,
                stop_turn: false,
                risk_tier: classification.risk_tier,
                action_pattern: classification.action_pattern,
                reason: classification.reason,
                approval_id: None,
                grant_id: None,
            };
        }

        if let Some(grant) = self.grant_store.try_consume_matching_grant(
            &context.provider_id,
            context.source_chat_id.as_deref(),
            &context.requester_open_id,
            &context.session_key,
            &context.thread_scope_key,
            classification.risk_tier,
            &classification.action_pattern,
        ) {
            info!(
                provider_id = %context.provider_id,
                chat_id = ?context.source_chat_id,
                grant_id = %grant.grant_id,
                scope = %grant.scope.as_str(),
                use_count = grant.use_count,
                max_uses = ?grant.max_uses,
                risk_tier = %classification.risk_tier.as_str(),
                pattern = %classification.action_pattern,
                "auto-allowed non-owner action via matching Owner grant"
            );
            return ApprovalCheckResponse {
                decision: "allow".to_string(),
                allowed: true,
                skipped: false,
                stop_turn: false,
                risk_tier: classification.risk_tier,
                action_pattern: classification.action_pattern,
                reason: format!("Allowed by active Owner grant '{}'", grant.grant_id),
                approval_id: None,
                grant_id: Some(grant.grant_id),
            };
        }

        let Some(owner_open_id) = context
            .owner_open_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToString::to_string)
        else {
            warn!(
                provider_id = %context.provider_id,
                session_key = %context.session_key,
                risk_tier = %classification.risk_tier.as_str(),
                "failing closed on non-owner action because provider owner_open_id is not configured"
            );
            return ApprovalCheckResponse {
                decision: "deny".to_string(),
                allowed: false,
                skipped: false,
                stop_turn: false,
                risk_tier: classification.risk_tier,
                action_pattern: classification.action_pattern,
                reason: "Owner authorization is enabled, but provider owner_open_id is not configured. Configure owner_open_id in IM Gateway settings or disable owner_auth_enabled."
                    .to_string(),
                approval_id: None,
                grant_id: None,
            };
        };

        let approval_id = format!("oa_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        let prompt = OwnerApprovalPrompt {
            approval_id: approval_id.clone(),
            provider_id: context.provider_id.clone(),
            owner_open_id: owner_open_id.clone(),
            requester_open_id: context.requester_open_id.clone(),
            requester_name: context.requester_name.clone(),
            source_chat_id: context.source_chat_id.clone(),
            source_chat_type: context.source_chat_type.clone(),
            source_thread_id: context.source_thread_id.clone(),
            source_message_id: context.source_message_id.clone(),
            session_key: context.session_key.clone(),
            classification: classification.clone(),
        };

        let (tx, rx) = oneshot::channel::<OwnerApprovalResolution>();
        self.pending_approvals.insert(
            approval_id.clone(),
            PendingOwnerApproval {
                provider_id: context.provider_id.clone(),
                owner_open_id: owner_open_id.clone(),
                requester_open_id: context.requester_open_id.clone(),
                source_chat_id: context.source_chat_id.clone(),
                session_key: context.session_key.clone(),
                thread_scope_key: context.thread_scope_key.clone(),
                turn_id: context.turn_id.clone(),
                classification: classification.clone(),
                card_message_id: None,
                card_is_ephemeral: false,
                summary_markdown: String::new(),
                deliverer: Arc::clone(&context.deliverer),
                stop_callback: Arc::clone(&context.stop_callback),
                tx,
            },
        );

        let _cleanup_guard = PendingApprovalCleanupGuard {
            pending: &self.pending_approvals,
            approval_id: approval_id.clone(),
        };

        let delivery = match context.deliverer.deliver_approval_card(prompt).await {
            Ok(outcome) => outcome,
            Err(error) => {
                self.pending_approvals.remove(&approval_id);
                warn!(
                    provider_id = %context.provider_id,
                    approval_id = %approval_id,
                    error = %error,
                    "failed to deliver Owner approval card; failing closed"
                );
                return ApprovalCheckResponse {
                    decision: "deny".to_string(),
                    allowed: false,
                    skipped: false,
                    stop_turn: false,
                    risk_tier: classification.risk_tier,
                    action_pattern: classification.action_pattern,
                    reason: format!(
                        "Failed to deliver Owner approval card ({error}); action denied (fail-closed)."
                    ),
                    approval_id: Some(approval_id),
                    grant_id: None,
                };
            }
        };

        if let Some(mut entry) = self.pending_approvals.get_mut(&approval_id) {
            entry.card_message_id = delivery.card_message_id.clone();
            entry.card_is_ephemeral = delivery.card_is_ephemeral;
            entry.summary_markdown = delivery.summary_markdown.clone();
        }

        let wait_outcome = match self.default_timeout {
            None => Ok(rx.await),
            Some(limit) => tokio::time::timeout(limit, rx).await,
        };

        match wait_outcome {
            Ok(Ok(resolution)) => match resolution.decision {
                OwnerApprovalDecision::AllowOnce
                | OwnerApprovalDecision::AllowMultiUse(_)
                | OwnerApprovalDecision::AllowSessionAlways => ApprovalCheckResponse {
                    decision: "allow".to_string(),
                    allowed: true,
                    skipped: false,
                    stop_turn: false,
                    risk_tier: classification.risk_tier,
                    action_pattern: classification.action_pattern,
                    reason: resolution.decision.display_zh(),
                    approval_id: Some(approval_id),
                    grant_id: resolution.grant_id,
                },
                OwnerApprovalDecision::Skip => ApprovalCheckResponse {
                    decision: "skip".to_string(),
                    allowed: false,
                    skipped: true,
                    stop_turn: false,
                    risk_tier: classification.risk_tier,
                    action_pattern: classification.action_pattern,
                    reason: SKIP_ACTION_FEEDBACK_REASON.to_string(),
                    approval_id: Some(approval_id),
                    grant_id: None,
                },
                OwnerApprovalDecision::Deny => ApprovalCheckResponse {
                    decision: "deny".to_string(),
                    allowed: false,
                    skipped: false,
                    stop_turn: false,
                    risk_tier: classification.risk_tier,
                    action_pattern: classification.action_pattern,
                    reason: "Owner denied this action.".to_string(),
                    approval_id: Some(approval_id),
                    grant_id: None,
                },
                OwnerApprovalDecision::DenyAndStop => ApprovalCheckResponse {
                    decision: "deny_and_stop".to_string(),
                    allowed: false,
                    skipped: false,
                    stop_turn: true,
                    risk_tier: classification.risk_tier,
                    action_pattern: classification.action_pattern,
                    reason: "Owner denied this action and stopped the running turn.".to_string(),
                    approval_id: Some(approval_id),
                    grant_id: None,
                },
            },
            Ok(Err(_)) => {
                self.pending_approvals.remove(&approval_id);
                ApprovalCheckResponse {
                    decision: "deny".to_string(),
                    allowed: false,
                    skipped: false,
                    stop_turn: false,
                    risk_tier: classification.risk_tier,
                    action_pattern: classification.action_pattern,
                    reason: "Owner approval channel closed; action denied (fail-closed)."
                        .to_string(),
                    approval_id: Some(approval_id),
                    grant_id: None,
                }
            }
            Err(_) => {
                let timeout_secs = self.default_timeout.map(|d| d.as_secs()).unwrap_or(0);
                let removed = self.pending_approvals.remove(&approval_id);
                let (card_message_id, card_is_ephemeral, summary_markdown) = removed
                    .map(|(_, p)| (p.card_message_id, p.card_is_ephemeral, p.summary_markdown))
                    .unwrap_or((
                        delivery.card_message_id,
                        delivery.card_is_ephemeral,
                        delivery.summary_markdown,
                    ));
                context
                    .deliverer
                    .settle_approval_card(OwnerApprovalCardSettlement {
                        provider_id: context.provider_id.clone(),
                        owner_open_id,
                        approval_id: approval_id.clone(),
                        source_chat_id: context.source_chat_id.clone(),
                        card_message_id,
                        card_is_ephemeral,
                        summary_markdown,
                        decision_label: "⏱️ 审批已超时（默认拒绝）".to_string(),
                        resolved_at_ms: now_ms(),
                        grant_id: None,
                        include_stop_button: false,
                    })
                    .await;
                ApprovalCheckResponse {
                    decision: "deny".to_string(),
                    allowed: false,
                    skipped: false,
                    stop_turn: false,
                    risk_tier: classification.risk_tier,
                    action_pattern: classification.action_pattern,
                    reason: format!(
                        "Owner approval timed out after {timeout_secs}s; action denied (fail-closed)."
                    ),
                    approval_id: Some(approval_id),
                    grant_id: None,
                }
            }
        }
    }

    /// Resolve a pending approval after strictly verifying `operator_open_id == owner_open_id`.
    pub async fn resolve_approval(
        &self,
        provider_id: &str,
        expected_owner_open_id: &str,
        operator_open_id: &str,
        approval_id: &str,
        decision: OwnerApprovalDecision,
    ) -> OwnerApprovalResolveOutcome {
        let expected_owner = expected_owner_open_id.trim();
        let operator = operator_open_id.trim();
        if expected_owner.is_empty() || operator != expected_owner {
            return OwnerApprovalResolveOutcome::UnauthorizedOperator;
        }

        // Validate existence, provider match, owner match, and critical restriction BEFORE removing.
        {
            let Some(pending) = self.pending_approvals.get(approval_id) else {
                return OwnerApprovalResolveOutcome::NotFoundOrExpired;
            };
            if pending.provider_id != provider_id || pending.owner_open_id != operator {
                return OwnerApprovalResolveOutcome::UnauthorizedOperator;
            }
            if decision.is_persistent_grant()
                && !pending.classification.risk_tier.allows_persistent_grant()
            {
                return OwnerApprovalResolveOutcome::CriticalAlwaysRejected;
            }
        }

        let Some((_, pending)) = self.pending_approvals.remove(approval_id) else {
            return OwnerApprovalResolveOutcome::NotFoundOrExpired;
        };

        let mut created_grant_id = None;
        match decision {
            OwnerApprovalDecision::AllowMultiUse(max_uses) if max_uses > 1 => {
                let grant = OwnerGrant {
                    grant_id: format!("og_{}", &uuid::Uuid::new_v4().simple().to_string()[..10]),
                    provider_id: pending.provider_id.clone(),
                    chat_id: pending.source_chat_id.clone(),
                    requester_open_id: pending.requester_open_id.clone(),
                    granted_by_open_id: operator.to_string(),
                    scope: OwnerGrantScope::MultiUse,
                    thread_scope_key: None,
                    session_key: None,
                    risk_tier: pending.classification.risk_tier,
                    action_pattern: pending.classification.action_pattern.clone(),
                    summary: pending.classification.redacted_preview.clone(),
                    max_uses: Some(max_uses),
                    // Current triggering action consumes use #1 of `max_uses`.
                    use_count: 1,
                    created_at: now_ms(),
                };
                match self.grant_store.add_grant(grant) {
                    Ok(saved) => {
                        created_grant_id = Some(saved.grant_id);
                    }
                    Err(error) => {
                        warn!(
                            approval_id,
                            error = %error,
                            "failed to persist MultiUse Owner grant; continuing with one-time approval"
                        );
                    }
                }
            }
            OwnerApprovalDecision::AllowSessionAlways => {
                let grant = OwnerGrant {
                    grant_id: format!("og_{}", &uuid::Uuid::new_v4().simple().to_string()[..10]),
                    provider_id: pending.provider_id.clone(),
                    chat_id: pending.source_chat_id.clone(),
                    requester_open_id: pending.requester_open_id.clone(),
                    granted_by_open_id: operator.to_string(),
                    scope: OwnerGrantScope::SessionAlways,
                    thread_scope_key: Some(pending.thread_scope_key.clone()),
                    session_key: Some(pending.session_key.clone()),
                    risk_tier: pending.classification.risk_tier,
                    action_pattern: pending.classification.action_pattern.clone(),
                    summary: pending.classification.redacted_preview.clone(),
                    max_uses: None,
                    use_count: 0,
                    created_at: now_ms(),
                };
                match self.grant_store.add_grant(grant) {
                    Ok(saved) => {
                        created_grant_id = Some(saved.grant_id);
                    }
                    Err(error) => {
                        warn!(
                            approval_id,
                            error = %error,
                            "failed to persist SessionAlways Owner grant; continuing with one-time approval"
                        );
                    }
                }
            }
            _ => {}
        }

        self.remember_settled_stop_info(
            approval_id,
            SettledApprovalStopInfo {
                provider_id: pending.provider_id.clone(),
                owner_open_id: pending.owner_open_id.clone(),
                session_key: pending.session_key.clone(),
                stop_callback: Arc::clone(&pending.stop_callback),
            },
        );

        let should_stop = decision == OwnerApprovalDecision::DenyAndStop;
        let stop_cb = Arc::clone(&pending.stop_callback);
        let session_key = pending.session_key.clone();
        let settlement = OwnerApprovalCardSettlement {
            provider_id: pending.provider_id,
            owner_open_id: pending.owner_open_id,
            approval_id: approval_id.to_string(),
            source_chat_id: pending.source_chat_id,
            card_message_id: pending.card_message_id,
            card_is_ephemeral: pending.card_is_ephemeral,
            summary_markdown: pending.summary_markdown,
            decision_label: format!(
                "{} {}",
                match decision {
                    OwnerApprovalDecision::AllowOnce
                    | OwnerApprovalDecision::AllowMultiUse(_)
                    | OwnerApprovalDecision::AllowSessionAlways => "✅",
                    OwnerApprovalDecision::Skip => "⏭️",
                    OwnerApprovalDecision::Deny => "⛔",
                    OwnerApprovalDecision::DenyAndStop => "🛑",
                },
                decision.display_zh()
            ),
            resolved_at_ms: now_ms(),
            grant_id: created_grant_id.clone(),
            include_stop_button: created_grant_id.is_some(),
        };

        let _ = pending.tx.send(OwnerApprovalResolution {
            decision,
            grant_id: created_grant_id.clone(),
        });
        if should_stop {
            (stop_cb)().await;
        }

        OwnerApprovalResolveOutcome::Resolved {
            approval_id: approval_id.to_string(),
            decision,
            grant_id: created_grant_id,
            session_key,
            settlement: Box::new(settlement),
        }
    }

    /// Trigger immediate session stop from a settled approval card's `[立即停止任务]` button.
    pub async fn stop_session_for_approval(
        &self,
        provider_id: &str,
        expected_owner_open_id: &str,
        operator_open_id: &str,
        approval_id: &str,
    ) -> Result<String, &'static str> {
        let expected_owner = expected_owner_open_id.trim();
        let operator = operator_open_id.trim();
        if expected_owner.is_empty() || operator != expected_owner {
            return Err("unauthorized");
        }
        let info = self
            .settled_stop_info
            .get(approval_id)
            .map(|entry| entry.value().clone())
            .ok_or("not_found")?;
        if info.provider_id != provider_id || info.owner_open_id != operator {
            return Err("unauthorized");
        }
        (info.stop_callback)().await;
        Ok(info.session_key)
    }

    fn remember_settled_stop_info(&self, approval_id: &str, info: SettledApprovalStopInfo) {
        if self.settled_stop_info.len() >= MAX_SETTLED_APPROVAL_RECORDS {
            if let Some(first_key) = self
                .settled_stop_info
                .iter()
                .next()
                .map(|entry| entry.key().clone())
            {
                self.settled_stop_info.remove(&first_key);
            }
        }
        self.settled_stop_info.insert(approval_id.to_string(), info);
    }
}

pub(crate) fn parse_approval_timeout_env_value(raw: Option<&str>) -> Option<Duration> {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .map(Duration::from_secs)
}

fn resolved_approval_timeout() -> Option<Duration> {
    parse_approval_timeout_env_value(std::env::var(OWNER_APPROVAL_TIMEOUT_ENV).ok().as_deref())
}

fn generate_ephemeral_token() -> String {
    let rng = SystemRandom::new();
    let mut bytes = [0u8; 32];
    if rng.fill(&mut bytes).is_err() {
        // Fallback entropy via two UUIDv4 values if OS RNG ever reports an error.
        return format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
    }
    let mut hex = String::with_capacity(64);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn sha256_hex(input: &str) -> String {
    let hash = digest(&SHA256, input.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in hash.as_ref() {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis() as u64
}
