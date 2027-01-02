pub mod agent;
pub mod connection;
pub mod conversation_scope;
pub(crate) mod delivery;
pub mod event_router;
pub mod event_store;
pub mod external_cli;
pub mod feishu;
pub mod feishu_group_permission;
pub mod group_context;
pub(crate) mod mail_authority;
pub(crate) mod mail_delivery;
pub mod manager_mailbox;
pub mod manager_schedule_types;
pub(crate) mod manager_security_store;
pub mod manager_store;
pub mod manager_workspace;
pub mod markdown_converter;
pub mod message_log_store;
pub mod outbox_store;
pub mod owner_auth;
pub mod peer_registry;
pub mod progress_card;
pub mod provider;
pub mod provider_store;
pub mod queue_manager;
pub mod route_store;
pub mod run_store;
pub mod schedule_store;
pub mod schedule_tools;
pub mod scheduler;
pub mod session_state;
pub mod target_store;
pub mod task_executor;
pub mod types;
pub(crate) mod view_preview;
pub mod weixin;
mod weixin_context_store;
pub mod weixin_progress;
mod weixin_sync_store;

pub use agent::{ImAgentConfig, ImAgentConfigStore, ImAgentSessionManager};
pub use connection::ImConnectionManager;
pub use conversation_scope::{resolve_per_conversation_session_key, ConversationScope};
pub use event_store::ImEventStore;
pub use feishu_group_permission::FeishuGroupPermissionStore;
pub use group_context::ImGroupContextStore;
pub use manager_mailbox::{
    render_unread_mailbox_summary_block, worker_notify_cooldown_ms, worker_notify_max_per_task,
    MailboxAckOutcome, MailboxDeliveryMode, MailboxMessage, MailboxMessageKind, MailboxReadOutcome,
    MailboxSendStoreOutcome, MailboxSenderKind, MailboxStatus, NewMailboxMessage,
    DEFAULT_MAILBOX_TTL_MS, DEFAULT_WORKER_NOTIFY_COOLDOWN_SECS,
    DEFAULT_WORKER_NOTIFY_MAX_PER_TASK, MAILBOX_HOP_ENV, MANAGER_PARENT_SESSION_ENV,
    MANAGER_PROVIDER_ENV, MANAGER_SESSION_ENV, MANAGER_TASK_ID_ENV, MAX_MAILBOX_BODY_BYTES,
    MAX_MAILBOX_NOTIFY_HOPS, MAX_UNREAD_MAILBOX_CONTEXT_ITEMS, WORKER_NOTIFY_COOLDOWN_SECS_ENV,
    WORKER_NOTIFY_MAX_PER_TASK_ENV,
};
pub use manager_schedule_types::{
    is_no_action_response, schedule_max_per_provider, schedule_min_interval_ms,
    scheduler_max_concurrent_runs, ManagerScheduleDeliveryMode, ManagerScheduleSessionMode,
    ScheduleManagerTask, ScheduleMisfirePolicy, SchedulePreflightCheck,
    DEFAULT_MANAGER_SCHEDULE_MAX_FAILURES, DEFAULT_MANAGER_SCHEDULE_MAX_PER_PROVIDER,
    DEFAULT_MANAGER_SCHEDULE_MIN_INTERVAL_MS, DEFAULT_MISFIRE_GRACE_MS,
    DEFAULT_ONCE_MISFIRE_GRACE_MS, DEFAULT_PREFLIGHT_CHECK_TIMEOUT_MS,
    DEFAULT_PREFLIGHT_MAX_OUTPUT_BYTES, DEFAULT_SCHEDULER_MAX_CONCURRENT_RUNS,
    DELIVERY_STATUS_PREFLIGHT_NO_CHANGE, DELIVERY_STATUS_SILENT_ON_SUCCESS,
    MAX_PREFLIGHT_CHECK_TIMEOUT_MS,
};
pub use manager_store::{
    ImManagerStore, ManagerTask, ManagerTaskEvent, ManagerTaskFilter, ManagerTaskPage,
    ManagerTaskRole, ManagerTaskStatus, ManagerWorkerAnchor, PendingManagerFollowUps,
    PendingWorkerQuestion, MAX_MANAGER_DISPATCH_DEPTH, WORKER_SESSION_KEY_PREFIX,
};
pub use manager_workspace::{
    ensure_manager_workspace, inspect_manager_workspace, manager_worktrees_root,
    resolve_manager_workspace_path, sanitize_provider_dir_name, validate_custom_manager_workspace,
    ManagerWorkspaceInfo, ManagerWorkspaceMetadata,
};
pub use message_log_store::ImMessageLogStore;
pub use outbox_store::{ImOutboxBegin, ImOutboxStore};
pub use owner_auth::{ImOwnerGrantStore, OwnerApprovalCoordinator};
pub use peer_registry::{
    can_session_view_peers, evaluate_event_peer_trust, list_workspace_peers,
    normalize_workspace_dir, read_peer_session_turns, record_peer_session_activity,
    redact_peer_text, render_peer_sessions_summary_block, LiveSessionPeerHint,
    PeerSessionReadResult, PeerSessionTurn, PeerTrustLevel, WorkspacePeerSession,
};
pub use progress_card::{ImAgentProgressRegistry, ImProgressCardCapability};
pub use provider::ImProvider;
pub use provider_store::ImProviderStore;
pub use queue_manager::SessionQueueManager;
pub use route_store::ImRouteStore;
pub use run_store::ImRunStore;
pub use schedule_store::ImScheduleStore;
pub use scheduler::ImScheduler;
pub use target_store::ImTargetStore;
pub use types::*;
pub use weixin_progress::WeixinProgressSession;

#[cfg(test)]
mod tests {
    use super::WeixinProgressSession;

    #[test]
    fn weixin_progress_session_remains_sendable_through_public_gateway_api() {
        fn assert_send<T: Send>() {}

        assert_send::<WeixinProgressSession>();
    }
}
