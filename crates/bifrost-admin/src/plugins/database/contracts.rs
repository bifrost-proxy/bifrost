//! Domain-specific data exchanged with a repository. No statements or driver types.
use super::*;
pub(in crate::plugins) struct OfferInvite<'a> {
    pub id: &'a str,
    pub digest: &'a str,
    pub instance: &'a str,
    pub subject: &'a str,
    pub epoch: &'a str,
    pub witness: &'a str,
    pub generation: &'a str,
    pub expires: i64,
}
pub(in crate::plugins) type ConsumeInviteRow = (String, String, String, String, String);
pub(in crate::plugins) type AppSessionRow = (String, String, String, String, String);
pub(in crate::plugins) type DevicesRow = (String, String, i64, String, String);
pub(in crate::plugins) struct RegisterSession<'a> {
    pub id: &'a str,
    pub credential: &'a str,
    pub plugin: &'a str,
    pub generation: &'a str,
    pub instance: &'a str,
    pub subject: &'a str,
    pub binding: &'a str,
    pub issuer: &'a str,
    pub source: &'a str,
    pub expires: i64,
}
pub(in crate::plugins) struct OfferChoice<'a> {
    pub code: &'a str,
    pub binding: &'a str,
    pub instance: &'a str,
    pub stamp: &'a str,
    pub batch: &'a str,
    pub verb: &'a str,
    pub data: &'a str,
    pub expires: i64,
}
pub(in crate::plugins) type JobDetailsRow =
    (String, String, i64, Option<String>, Option<String>, i64);
pub(in crate::plugins) type LiveDelegationRow = (String, String, i64, String, String);
pub(in crate::plugins) struct Enqueue<'a> {
    pub job: &'a str,
    pub instance: &'a str,
    pub capability: &'a str,
    pub ticket: &'a str,
    pub created: i64,
    pub status: &'a str,
    pub due: i64,
}
pub(in crate::plugins) type NextJobRow = (String, String, String, i64, String);
pub(in crate::plugins) type InstallationRow = (
    String,
    Option<String>,
    bool,
    Option<String>,
    Option<String>,
    Option<String>,
);
pub(in crate::plugins) struct CreateBackup<'a> {
    pub id: &'a str,
    pub plugin: &'a str,
    pub version: &'a str,
    pub now: i64,
    pub reason: &'a str,
    pub package: Option<&'a str>,
    pub digest: &'a str,
    pub publisher: Option<&'a str>,
}
pub(in crate::plugins) type BackupHistoryRow =
    (String, String, i64, String, String, Option<String>, i64);
pub(in crate::plugins) struct Challenge<'a> {
    pub id: &'a str,
    pub space: &'a str,
    pub subject: &'a str,
    pub provider: &'a str,
    pub member: &'a str,
    pub epoch: &'a str,
    pub expires: i64,
}
pub(in crate::plugins) type MemberGrantRow =
    (String, String, String, String, String, String, String);

pub(in crate::plugins) trait Accounts {
    fn eligible_members(&self, instance: &str) -> Result<Vec<(String, String, String)>>;
    fn offer_invite(&self, entry: OfferInvite<'_>) -> Result<usize>;
    fn consume_invite(&self, digest: &str, now: i64) -> Result<Option<ConsumeInviteRow>>;
    fn bind_app(&self, binding: &str, subject: &str, member: &str, instance: &str)
        -> Result<usize>;
    fn plugin_instances(&self, plugin: &str) -> Result<Vec<String>>;
    fn devices(&self, instance: &str) -> Result<Vec<DevicesRow>>;
    fn invitations(&self, instance: &str) -> Result<Vec<(String, String, i64)>>;
    fn revoke_session(&self, credential: &str) -> Result<usize>;
    fn session_counts(&self, plugin: &str, instance: &str) -> Result<(usize, usize, usize, usize)>;
    fn issue_credential(&self, digest: &str, actor: &str, expiry: i64) -> Result<usize>;
    fn register_session(&self, entry: RegisterSession<'_>) -> Result<usize>;
    fn resume_session(&self, credential: &str, plugin: &str) -> Result<Option<Value>>;
    fn session_matches(&self, session: &str, credential: &str, plugin: &str) -> Result<bool>;
    fn close_session(&self, id: &str) -> Result<usize>;
    fn revoke_device(&self, instance: &str, id: &str) -> Result<usize>;
    fn cancel_invite(&self, instance: &str, id: &str) -> Result<usize>;
    fn expire_invites(&self, now: i64) -> Result<usize>;
    fn expire_sessions(&self, now: i64) -> Result<usize>;
    fn mark_delivered(&self, message: &str, batch: &str, now: i64) -> Result<usize>;
    fn prune_choices(&self, binding: &str, now: i64) -> Result<usize>;
    fn offer_choice(&self, entry: OfferChoice<'_>) -> Result<usize>;
    fn channel_choice(
        &self,
        code: &str,
        binding: &str,
        now: i64,
        card: Option<&str>,
        verb: &str,
    ) -> Result<(String, String, String, String)>;
    fn consume_choices(&self, batch: &str) -> Result<usize>;
    fn select_reply(&self, selection: &str, digest: &str) -> Result<usize>;
    fn reply_selection(&self, digest: &str) -> Result<String>;
    fn reply_reference(&self, digest: &str) -> Result<String>;
    fn initialized(&self) -> Result<bool>;
    fn expire_credentials(&self, now: i64) -> Result<usize>;
    fn catalog_instances(&self) -> Result<Vec<Value>>;
    fn catalog_plugins(&self) -> Result<Vec<Value>>;
    fn catalog_mounts(&self) -> Result<Vec<Value>>;
    fn revoke_credential(&self, digest: &str) -> Result<usize>;
    fn credential_expiry(&self, digest: &str) -> Result<i64>;
    fn list_roles(&self) -> Result<Vec<Value>>;
    fn list_members(&self) -> Result<Vec<Value>>;
    fn list_bindings(&self) -> Result<Vec<Value>>;
    fn list_overrides(&self) -> Result<Vec<Value>>;
    fn deny_role_overrides(&self, space: &str, role: &str, plugin: &str) -> Result<usize>;
    fn invalidate_role(&self, epoch: &str, space: &str, role: &str) -> Result<usize>;
    fn invalidate_plugin(&self, epoch: &str, plugin: &str) -> Result<usize>;
    fn deny_plugin_overrides(&self, plugin: &str) -> Result<usize>;
    fn drop_roles(&self, plugin: &str) -> Result<usize>;
    fn binding_conflicts(&self, instance: &str, provider: &str, member: &str) -> Result<bool>;
    fn identity_taken(&self, space: &str, provider: &str, member: &str) -> Result<bool>;
    fn expire_challenges(&self, now: i64) -> Result<usize>;
    fn space_contains(&self, space: &str, plugin: &str) -> Result<bool>;
    fn set_role(&self, space: &str, role: &str, plugin: &str, permissions: &str) -> Result<usize>;
    fn drop_role(&self, space: &str, role: &str, plugin: &str) -> Result<usize>;
    fn has_role(&self, space: &str, role: &str) -> Result<bool>;
    fn assign_role(
        &self,
        space: &str,
        subject: &str,
        role: &str,
        principal: &str,
        epoch: &str,
    ) -> Result<usize>;
    fn deny_overrides(&self, space: &str, subject: &str) -> Result<usize>;
    fn remove_member(&self, space: &str, subject: &str) -> Result<usize>;
    fn remove_bindings(&self, space: &str, subject: &str) -> Result<usize>;
    fn remove_challenges(&self, space: &str, subject: &str) -> Result<usize>;
    fn remove_overrides(&self, space: &str, subject: &str) -> Result<usize>;
    fn membership(&self, space: &str, subject: &str) -> Result<Option<(String, String)>>;
    fn challenge(&self, entry: Challenge<'_>) -> Result<usize>;
    fn pending_binding(
        &self,
        challenge: &str,
        now: i64,
    ) -> Result<Option<(String, String, String, String)>>;
    fn consume_challenge(&self, challenge: &str) -> Result<usize>;
    fn bind_member(
        &self,
        binding: &str,
        space: &str,
        subject: &str,
        provider: &str,
        member: &str,
    ) -> Result<usize>;
    fn unbind(&self, binding: &str) -> Result<usize>;
    fn subject_plugin(&self, space: &str, subject: &str, instance: &str) -> Result<Option<String>>;
    fn set_override(
        &self,
        space: &str,
        subject: &str,
        instance: &str,
        permissions: &str,
    ) -> Result<usize>;
    fn clear_override(&self, space: &str, subject: &str, instance: &str) -> Result<usize>;
    fn invalidate_member(&self, epoch: &str, space: &str, subject: &str) -> Result<usize>;
    fn space_capacity(&self) -> Result<bool>;
    fn purge_space_credentials(&self) -> Result<usize>;
    fn lease_bindings(&self, provider: &str, member: &str)
        -> Result<Vec<(String, String, String)>>;
    fn actor_space_bindings(
        &self,
        provider: &str,
        member: &str,
    ) -> Result<Vec<(String, String, String, String)>>;
    fn actor_plugin_role_grants(
        &self,
        provider: &str,
        member: &str,
        plugin: &str,
    ) -> Result<Vec<(String, String, String, String)>>;
    fn actor_direct_mounts(&self, provider: &str, member: &str) -> Result<Vec<String>>;
}
pub(in crate::plugins) trait Core {
    fn approval_by_key(&self, instance: &str, principal: &str, key: &str)
        -> Result<Option<String>>;

    fn app_session(&self, credential: &str) -> Result<Option<AppSessionRow>>;
    fn credential_live(&self, digest: &str, now: i64) -> Result<bool>;
    fn credential(&self, digest: &str, now: i64) -> Result<Option<String>>;
    fn instance(&self, id: &str) -> Result<Option<(String, String, i64)>>;
    fn generation(&self, plugin: &str) -> Result<String>;
    fn receipt(
        &self,
        instance: &str,
        principal: &str,
        key: &str,
    ) -> Result<Option<(String, String)>>;
    fn advance_instance(&self, state: &str, instance: &str, revision: i64) -> Result<usize>;
    fn save_receipt(
        &self,
        instance: &str,
        principal: &str,
        key: Option<&str>,
        fingerprint: &str,
        receipt: &str,
    ) -> Result<usize>;
    fn audit(
        &self,
        now: i64,
        actor: &str,
        verb: &str,
        target: &str,
        outcome: &str,
    ) -> Result<usize>;
    fn package(&self, plugin: &str) -> Result<Option<String>>;
    fn member_grant(
        &self,
        provider: &str,
        member: &str,
        instance: &str,
    ) -> Result<Option<MemberGrantRow>>;
    fn member_role(&self, provider: &str, member: &str, instance: &str) -> Result<Option<String>>;
}
pub(in crate::plugins) trait Approvals {
    fn begin_simulation(&self) -> Result<()>;
    fn discard_simulation(&self) -> Result<()>;
    fn staged_documents(&self) -> Result<Vec<(String, String, Option<String>)>>;
    fn modifies_history(&self, instance: &str) -> Result<bool>;
    fn create_approval(
        &self,
        id: &str,
        instance: &str,
        principal: &str,
        key: &str,
        doc: &str,
    ) -> Result<usize>;
    fn rotate_approver(&self, epoch: &str) -> Result<usize>;
    fn approver_epoch(&self) -> Result<Option<String>>;
    fn approval(&self, instance: &str, id: &str) -> Result<Option<String>>;
    fn save_approval(&self, doc: &str, id: &str) -> Result<usize>;
    fn approval_page(&self, instance: &str, before: Option<&str>) -> Result<Vec<(String, String)>>;
}
pub(in crate::plugins) trait Jobs {
    fn subscriptions(&self, instance: &str, epoch: &str) -> Result<Vec<Value>>;
    fn subscribe(
        &self,
        instance: &str,
        topic: &str,
        action: &str,
        epoch: &str,
        subscription: &str,
    ) -> Result<usize>;
    fn unsubscribe(&self, instance: &str, topic: &str) -> Result<usize>;
    fn expire_previews(&self, now: i64) -> Result<usize>;
    fn save_preview(
        &self,
        nonce: &str,
        instance: &str,
        subject: &str,
        expires: i64,
    ) -> Result<usize>;
    fn consume_preview(
        &self,
        instance: &str,
        subject: &str,
        nonce: &str,
        now: i64,
    ) -> Result<usize>;
    fn recent_jobs(&self, instance: &str) -> Result<Vec<Value>>;
    fn inbox(&self, instance: &str) -> Result<Vec<Value>>;
    fn grant_capability(
        &self,
        instance: &str,
        capability: &str,
        epoch: &str,
        grant: &str,
        target_epoch: &str,
    ) -> Result<usize>;
    fn drop_previews(&self, instance: &str, prefix: &str) -> Result<usize>;
    fn revoke_delegations(&self, instance: &str, capability: &str) -> Result<usize>;
    fn revoke_capability(&self, instance: &str, capability: &str) -> Result<usize>;
    fn clear_previews(&self, instance: &str) -> Result<usize>;
    fn cancel_grant_jobs(&self, instance: &str, capability: &str) -> Result<usize>;
    fn cancel_job(&self, instance: &str, job: &str) -> Result<usize>;
    fn job_details(&self, instance: &str, job: &str) -> Result<Option<JobDetailsRow>>;
    fn queue_job(&self, job: &str) -> Result<usize>;
    fn clear_limit(&self, instance: &str, capability: &str) -> Result<usize>;
    fn set_limit(
        &self,
        instance: &str,
        capability: &str,
        grant: &str,
        seconds: i64,
    ) -> Result<usize>;
    fn delegation_seconds(&self, grant: &str) -> Result<Option<i64>>;
    fn delegate(
        &self,
        job: &str,
        root: &str,
        member: &str,
        expires: i64,
        scope: &str,
        fingerprint: &str,
    ) -> Result<usize>;
    fn live_delegation(&self, job: &str, now: i64) -> Result<Option<LiveDelegationRow>>;
    fn delegation_info(&self, job: &str) -> Result<Option<Value>>;
    fn expired_job(&self, now: i64) -> Result<Option<String>>;
    fn fail_expired(&self, job: &str) -> Result<usize>;
    fn record_expiry(&self, now: i64, job: &str) -> Result<usize>;
    fn delegation_root(&self, instance: &str, job: &str) -> Result<Option<String>>;
    fn cancel_delegated(&self, root: &str) -> Result<usize>;
    fn revoke_root(&self, root: &str) -> Result<usize>;
    fn subscription(
        &self,
        instance: &str,
        epoch: &str,
        topic: &str,
    ) -> Result<Option<(String, String)>>;
    fn capability_grant(
        &self,
        instance: &str,
        capability: &str,
        epoch: &str,
    ) -> Result<Option<(String, String)>>;
    fn lease_valid(&self, id: &str, lease: &str, now: i64) -> Result<bool>;
    fn has_delegation(&self, job: &str) -> Result<bool>;
    fn complete_job(&self, result: &str, job: &str) -> Result<usize>;
    fn enqueue(&self, entry: Enqueue<'_>) -> Result<usize>;
    fn check_quota(&self, instance: &str, since: i64) -> Result<bool>;
    fn same_space(&self, source: &str, target: &str) -> Result<bool>;
    fn notify(&self, job: &str, instance: &str, message: &str, created: i64) -> Result<usize>;
    fn save_file(&self, instance: &str, path: &str, content: Option<&str>) -> Result<usize>;
    fn delete_file(&self, instance: &str, path: &str) -> Result<usize>;
    fn file_content(&self, instance: &str, path: &str) -> Result<Option<String>>;
    fn work_ready(&self, now: i64) -> Result<bool>;
    fn next_job(&self, now: i64) -> Result<Option<NextJobRow>>;
    fn take_lease(&self, ready: i64, lease: &str, attempts: i64, job: &str) -> Result<usize>;
    fn finish_attempt(&self, status: &str, reason: &str, ready: i64, job: &str) -> Result<usize>;
}
pub(in crate::plugins) trait Catalog {
    fn active_manifests(&self, installing: Option<&str>) -> Result<Vec<String>>;
    fn populated(&self, plugin: &str, collection: &str) -> Result<bool>;
    fn instance_states(&self, plugin: &str) -> Result<Vec<(String, String)>>;
    fn migrate_state(&self, state: &str, instance: &str) -> Result<usize>;
    fn plugin_mounts(&self, plugin: &str) -> Result<Vec<(String, String)>>;
    fn unmount(&self, id: &str) -> Result<usize>;
    fn set_recovery(&self, digest: &str) -> Result<usize>;
    fn consume_recovery(&self, digest: &str) -> Result<usize>;
    fn revoke_owners(&self) -> Result<usize>;
    fn installation(&self, plugin: &str) -> Result<Option<InstallationRow>>;
    fn pin_publisher(&self, plugin: &str, checksum: &str, publisher: Option<&str>)
        -> Result<usize>;
    fn backup_publisher(&self, backup: &str, plugin: &str) -> Result<Option<String>>;
    fn install_definition(
        &self,
        id: &str,
        manifest: &str,
        package: &str,
        generation: &str,
        enabled: bool,
        title: &str,
    ) -> Result<usize>;
    fn create_backup(&self, entry: CreateBackup<'_>) -> Result<usize>;
    fn backup_instances(&self, backup: &str, plugin: &str) -> Result<usize>;
    fn backup_records(&self, backup: &str, plugin: &str) -> Result<usize>;
    fn backup_indexes(&self, backup: &str, plugin: &str) -> Result<usize>;
    fn backup_history(&self, plugin: &str) -> Result<Vec<BackupHistoryRow>>;
    fn load_backup(
        &self,
        plugin: &str,
        backup: Option<&str>,
        version: Option<&str>,
    ) -> Result<Option<(String, String, String)>>;
    fn different_instances(&self, plugin: &str, backup: &str) -> Result<bool>;
    fn backup_states(&self, backup: &str) -> Result<Vec<(String, String)>>;
    fn restore_state(&self, state: &str, instance: &str, plugin: &str) -> Result<usize>;
    fn clear_indexes(&self, plugin: &str) -> Result<usize>;
    fn clear_records(&self, plugin: &str) -> Result<usize>;
    fn restore_records(&self, backup: &str, plugin: &str) -> Result<usize>;
    fn restore_indexes(&self, backup: &str, plugin: &str) -> Result<usize>;
    fn revoke_mounts(&self, plugin: &str) -> Result<usize>;
    fn update_status(
        &self,
        enabled: bool,
        generation: &str,
        remove: bool,
        plugin: &str,
    ) -> Result<usize>;
    fn create_instance(
        &self,
        instance: &str,
        plugin: &str,
        space: &str,
        state: &str,
    ) -> Result<usize>;
    fn mount(
        &self,
        id: &str,
        instance: &str,
        provider: &str,
        member: &str,
        permissions: &str,
    ) -> Result<usize>;
    fn audit_history(&self) -> Result<Vec<Value>>;
    fn catalog_capacity(&self) -> Result<bool>;
    fn purge_members(&self) -> Result<usize>;
    fn skill_sources(&self, instance: Option<&str>) -> Result<Vec<(String, String)>>;
    fn skill_bundle(&self, plugin: &str) -> Result<(String, String)>;
    fn scoped_skill_plugins(&self, plugin: Option<&str>) -> Result<Vec<(String, String, String)>>;
}

pub(in crate::plugins) struct CreateProposal<'a> {
    pub id: &'a str,
    pub token_hash: &'a str,
    pub code_hash: &'a str,
    pub instance: &'a str,
    pub plugin: &'a str,
    pub action: &'a str,
    pub input: &'a str,
    pub summary: &'a str,
    pub principal: &'a str,
    pub provider: &'a str,
    pub member: &'a str,
    pub created_by_role: &'a str,
    pub auth_fingerprint: &'a str,
    pub generation: &'a str,
    pub pinned_revision: Option<i64>,
    pub idempotency_key: &'a str,
    pub lease_hash: &'a str,
    pub created_at: i64,
    pub expires_at: i64,
}

#[derive(Debug, Clone)]
pub(in crate::plugins) struct ProposalRow {
    pub id: String,
    pub instance: String,
    pub plugin: String,
    pub action: String,
    pub input: String,
    pub summary: String,
    pub principal: String,
    pub provider: String,
    pub member: String,
    pub created_by_role: String,
    pub auth_fingerprint: String,
    pub generation: String,
    pub pinned_revision: Option<i64>,
    pub idempotency_key: String,
    pub lease_hash: String,
    pub status: String,
    pub message_id: Option<String>,
    pub result: Option<String>,
    pub created_at: i64,
    pub expires_at: i64,
}

pub(in crate::plugins) trait Proposals {
    fn create_proposal(&self, entry: CreateProposal<'_>) -> Result<usize>;
    fn proposal_by_id(&self, id: &str) -> Result<Option<ProposalRow>>;
    fn proposal_by_token_hash(&self, token_hash: &str) -> Result<Option<ProposalRow>>;
    fn proposal_by_code_hash(&self, code_hash: &str) -> Result<Option<ProposalRow>>;
    fn list_proposals(&self, principal: &str, instance: Option<&str>) -> Result<Vec<ProposalRow>>;
    fn pending_proposal_count(&self, principal: &str, now: i64) -> Result<usize>;
    fn rotate_proposal_code(&self, id: &str, code_hash: &str, now: i64) -> Result<usize>;
    fn mark_proposal_delivered(&self, id: &str, message_id: &str, now: i64) -> Result<usize>;
    fn begin_proposal_execution(&self, id: &str, now: i64) -> Result<usize>;
    fn finish_proposal(&self, id: &str, status: &str, result: Option<&str>) -> Result<usize>;
    fn cancel_proposal(&self, id: &str, now: i64) -> Result<usize>;
    fn expire_proposals(&self, now: i64) -> Result<usize>;
}
