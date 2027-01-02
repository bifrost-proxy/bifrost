use super::*;
use crate::im_gateway::{
    mail_authority::Authority,
    mail_delivery::Lease,
    manager_mailbox::*,
    manager_security_store::{PersistedSecurityGrant, SecurityAuditRecord},
    types::ImProviderConfig,
};

// Declare each operation once while retaining the facade's original visibility.
// Internal mail capabilities must never become public via a blanket Deref.
macro_rules! operations {
    ($group:ident { $( $(#[$attr:meta])* $vis:vis fn $name:ident(&self $(,$arg:ident:$ty:ty)* $(,)?) -> $ret:ty; )* }) => {
        pub(crate) trait $group {
            $( $(#[$attr])* fn $name(&self, $($arg:$ty),*) -> $ret; )*
        }
        impl ImManagerStore {
            $( $(#[$attr])* $vis fn $name(&self, $($arg:$ty),*) -> $ret {
                self.repo.$name($($arg),*)
            } )*
        }
    }
}
pub(crate) trait ManagerRepository:
    Tasks + Mailbox + Authority + Delivery + SecurityStore + Send + Sync + std::any::Any
{
}
impl<T: Tasks + Mailbox + Authority + Delivery + SecurityStore + Send + Sync + std::any::Any>
    ManagerRepository for T
{
}

operations! { Tasks {
    pub fn db_path(&self) -> &Path;
    pub fn create_task(&self, task: &ManagerTask) -> Result<(), String>;
    pub(crate) fn stop_if_unchanged(&self, task: &ManagerTask, now: u64) -> bool;
    pub fn get_task(&self, task_id: &str) -> Result<Option<ManagerTask>, String>;
    pub fn get_task_by_worker_session(
        &self,
        worker_session_key: &str,
    ) -> Result<Option<ManagerTask>, String>;
    pub fn is_worker_session(&self, session_key: &str) -> bool;
    pub fn count_active_tasks(&self, provider_id: &str) -> Result<usize, String>;
    pub fn count_provider_tasks(&self, provider_id: &str) -> Result<(usize, usize), String>;
    pub fn list_tasks(&self, filter: &ManagerTaskFilter) -> Result<Vec<ManagerTask>, String>;
    pub fn list_tasks_page(&self, filter: &ManagerTaskFilter) -> Result<ManagerTaskPage, String>;
    #[allow(clippy::too_many_arguments)]
    pub fn update_task_state(
        &self,
        task_id: &str,
        status: ManagerTaskStatus,
        latest_run_id: Option<&str>,
        summary: Option<&str>,
        error_msg: Option<&str>,
        last_event_summary: Option<&str>,
        started_at: Option<u64>,
        finished_at: Option<u64>,
        updated_at: u64,
    ) -> Result<bool, String>;
    pub fn reconcile_interrupted_tasks(&self, now: u64) -> Result<usize, String>;
    pub fn set_progress_card_message_id(
        &self,
        task_id: &str,
        message_id: &str,
        updated_at: u64,
    ) -> Result<(), String>;
    pub fn set_im_thread_id(
        &self,
        task_id: &str,
        thread_id: &str,
        updated_at: u64,
    ) -> Result<(), String>;
    pub fn set_pending_question(
        &self,
        task_id: &str,
        question: Option<&PendingWorkerQuestion>,
        next_status: Option<ManagerTaskStatus>,
        updated_at: u64,
    ) -> Result<(), String>;
    pub fn set_remote_call_id(
        &self,
        task_id: &str,
        remote_call_id: &str,
        updated_at: u64,
    ) -> Result<(), String>;
    pub fn update_task_model_options(
        &self,
        task_id: &str,
        model: Option<&str>,
        reasoning_effort: Option<&str>,
        updated_at: u64,
    ) -> Result<(), String>;
    pub fn clear_worktree_metadata(&self, task_id: &str, updated_at: u64) -> Result<(), String>;
    pub fn list_finished_tasks(
        &self,
        provider_id: Option<&str>,
    ) -> Result<Vec<ManagerTask>, String>;
    pub(crate) fn save_worker_result(
        &self,
        task: &ManagerTask,
        result_id: &str,
        content: &str,
    ) -> Result<(), String>;
    pub(crate) fn worker_result(
        &self,
        task_id: &str,
        result_id: &str,
    ) -> Result<Option<String>, String>;
    pub fn delete_task(&self, task_id: &str) -> Result<bool, String>;
    pub fn upsert_worker_anchor(&self, anchor: &ManagerWorkerAnchor) -> Result<(), String>;
    pub fn resolve_worker_anchor(
        &self,
        provider_id: &str,
        candidate_message_ids: &[&str],
    ) -> Result<Option<(ManagerWorkerAnchor, ManagerTask)>, String>;
    pub fn list_tasks_for_thread(
        &self,
        provider_id: &str,
        chat_id: &str,
        thread_id: &str,
        root_message_id: Option<&str>,
        thread_session_key: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ManagerTask>, String>;
    pub fn append_task_event(
        &self,
        task_id: &str,
        event_type: &str,
        title: Option<&str>,
        content: &str,
        created_at: u64,
    ) -> Result<(), String>;
    pub fn list_task_events(
        &self,
        task_id: &str,
        limit: usize,
    ) -> Result<Vec<ManagerTaskEvent>, String>;
    pub fn set_pending_followups(
        &self,
        provider_id: &str,
        session_key: &str,
        suggestions: &[String],
        created_at: u64,
        expires_at: u64,
    ) -> Result<PendingManagerFollowUps, String>;
    pub fn clear_pending_followups(
        &self,
        provider_id: &str,
        session_key: &str,
    ) -> Result<bool, String>;
    pub fn take_pending_followups(
        &self,
        provider_id: &str,
        session_key: &str,
        now_ms: u64,
    ) -> Result<Option<PendingManagerFollowUps>, String>;
}}

operations! { Mailbox {
    pub(crate) fn worker_mail_allowed(
        &self,
        cfg: &ImProviderConfig,
        session: &str,
        task_id: &str,
        receiver: Option<&str>,
    ) -> bool;
    pub(crate) fn matches_mail(
        &self,
        cfg: &ImProviderConfig,
        mail: &MailboxMessage,
    ) -> bool;
    #[cfg(test)]
    pub(crate) fn send_mailbox_message(
        &self,
        input: NewMailboxMessage,
        now_ms: u64,
        worker_cooldown_ms: u64,
        worker_max_notifies: usize,
    ) -> Result<MailboxSendStoreOutcome, String>;
    pub(crate) fn send_bound_mail(
        &self,
        input: NewMailboxMessage,
        now_ms: u64,
        worker_cooldown_ms: u64,
        worker_max_notifies: usize,
        binding: &str,
        sender: &str,
    ) -> Result<MailboxSendStoreOutcome, String>;
    pub fn list_mailbox_messages(
        &self,
        session_key: &str,
        status_filter: Option<MailboxStatus>,
        limit: usize,
        now_ms: u64,
    ) -> Result<Vec<MailboxMessage>, String>;
    pub(crate) fn list_visible_mail(
        &self,
        session_key: &str,
        status_filter: Option<MailboxStatus>,
        limit: usize,
        now_ms: u64,
        accounts: Option<&[ImProviderConfig]>,
    ) -> Result<Vec<MailboxMessage>, String>;
    pub fn read_mailbox_message(
        &self,
        mail_id: &str,
        expected_session_key: Option<&str>,
        mark_read: bool,
        now_ms: u64,
    ) -> Result<MailboxReadOutcome, String>;
    pub(crate) fn read_mailbox_message_for(
        &self,
        mail_id: &str,
        expected_session_key: Option<&str>,
        mark_read: bool,
        now_ms: u64,
        providers: Option<&[ImProviderConfig]>,
    ) -> Result<MailboxReadOutcome, String>;
    pub fn ack_mailbox_messages(
        &self,
        mail_ids: &[String],
        expected_session_key: Option<&str>,
        now_ms: u64,
    ) -> Result<MailboxAckOutcome, String>;
    pub(crate) fn ack_mailbox_messages_for(
        &self,
        mail_ids: &[String],
        expected_session_key: Option<&str>,
        now_ms: u64,
        providers: Option<&[ImProviderConfig]>,
    ) -> Result<MailboxAckOutcome, String>;
    pub fn mark_mailbox_messages_read(
        &self,
        mail_ids: &[String],
        now_ms: u64,
    ) -> Result<usize, String>;
    pub(crate) fn record_mail_receipt(
        &self,
        mail_ids: &[String],
        now_ms: u64,
        receipt: &str,
    ) -> Result<usize, String>;
}}

operations! { SecurityStore {
    pub(crate) fn load_security_grant(
        &self,
        provider_id: &str,
    ) -> Result<Option<PersistedSecurityGrant>, String>;
    pub(crate) fn save_security_grant(
        &self,
        grant: &PersistedSecurityGrant,
    ) -> Result<(), String>;
    pub(crate) fn append_security_audit(
        &self,
        provider_id: &str,
        entry: &SecurityAuditRecord,
    ) -> Result<(), String>;
    pub(crate) fn list_security_audit(
        &self,
        provider_id: &str,
        limit: usize,
    ) -> Result<Vec<SecurityAuditRecord>, String>;
    pub(crate) fn claim_security_replay(
        &self,
        provider_id: &str,
        message_hash: &str,
        now_ms: u64,
        window_ms: u64,
        max_live: usize,
    ) -> Result<bool, String>;
}}

operations! { Delivery {
    pub(crate) fn mail_root(&self) -> &Path;
    pub(crate) fn internal_mail(&self, id: &str) -> bool;
    pub(crate) fn mail_state(&self, id: &str) -> Option<String>;
    pub(crate) fn expire_mail(&self, now: u64) -> Result<usize, String>;
    #[cfg(test)]
    pub(crate) fn claim_mail(&self, now: u64) -> Result<Option<Lease>, String>;
    pub(crate) fn claim_available_mail(
        &self,
        now: u64,
        busy: &[&str],
    ) -> Result<Option<Lease>, String>;
    pub(crate) fn owns_mail(&self, lease: &Lease, now: u64) -> bool;
    pub(crate) fn renew_mail(&self, l: &Lease, now: u64, send: bool) -> bool;
    pub(crate) fn finish_mail(&self, l: &Lease, result: &str, now: u64) -> Result<bool, String>;
}}

impl ImManagerStore {
    pub(in crate::im_gateway) fn authority(&self) -> &dyn Authority {
        self.repo.as_ref()
    }
}
