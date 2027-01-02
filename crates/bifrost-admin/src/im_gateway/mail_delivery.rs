//! Durable notification intent, stored alongside the inbox. A lease is never
//! evidence that a provider accepted a message.
use super::{manager_store::ImManagerStore, types::ImProviderConfig};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;
use std::path::Path;

pub(crate) fn init(db: &Connection) -> Result<(), String> {
    db.execute_batch("
 CREATE INDEX IF NOT EXISTS idx_mail_preview ON im_manager_mailbox(to_session_key,status,CASE WHEN kind='alert' AND status='unread' THEN 0 ELSE 1 END,created_at,mail_id);
 CREATE INDEX IF NOT EXISTS idx_mail_target_expiry ON im_manager_mailbox(to_session_key,expires_at);
 CREATE INDEX IF NOT EXISTS idx_mail_expiry ON im_manager_mailbox(expires_at);
 CREATE INDEX IF NOT EXISTS idx_mail_sender_scope ON im_manager_mailbox(to_session_key,dedupe_key,from_kind,from_id,provider_id,workspace_dir) WHERE dedupe_key IS NOT NULL;
 CREATE TABLE IF NOT EXISTS im_manager_mail_outbox(
 mail_id TEXT PRIMARY KEY, binding TEXT NOT NULL, sender TEXT NOT NULL, fingerprint TEXT NOT NULL,
 state TEXT NOT NULL, due INTEGER NOT NULL DEFAULT 0, attempts INTEGER NOT NULL DEFAULT 0,
 fence TEXT, lease INTEGER NOT NULL DEFAULT 0);
 CREATE INDEX IF NOT EXISTS idx_mail_due ON im_manager_mail_outbox(state,due);
 CREATE TRIGGER IF NOT EXISTS cleanup_mail_intent AFTER DELETE ON im_manager_mailbox BEGIN
 DELETE FROM im_manager_mail_outbox WHERE mail_id=OLD.mail_id; END;
 CREATE TRIGGER IF NOT EXISTS cancel_mail_intent AFTER UPDATE OF status ON im_manager_mailbox
 WHEN NEW.status!='unread' BEGIN
 UPDATE im_manager_mail_outbox SET state='user_handled',fence=NULL,lease=0
 WHERE mail_id=NEW.mail_id AND state IN ('queued','leased','best_effort'); END;
 CREATE TABLE IF NOT EXISTS im_mail_authority(digest TEXT PRIMARY KEY,role TEXT NOT NULL,subject TEXT NOT NULL,provider TEXT NOT NULL,session TEXT NOT NULL,binding TEXT NOT NULL,expires INTEGER NOT NULL);
 CREATE INDEX IF NOT EXISTS idx_mail_authority_expiry ON im_mail_authority(expires);
 CREATE TABLE IF NOT EXISTS im_mail_task_scope(task_id TEXT PRIMARY KEY,binding TEXT NOT NULL);
 CREATE TRIGGER IF NOT EXISTS cleanup_mail_scope AFTER DELETE ON im_manager_tasks BEGIN
 DELETE FROM im_mail_task_scope WHERE task_id=OLD.task_id; END;
 INSERT OR IGNORE INTO im_manager_mail_outbox(mail_id,binding,sender,fingerprint,state)
 SELECT mail_id,'legacy','','','legacy' FROM im_manager_mailbox;
 ").map_err(|e|e.to_string())
}

pub(crate) fn digest(v: serde_json::Value) -> String {
    blake3::hash(v.to_string().as_bytes()).to_hex().to_string()
}

pub(crate) fn binding(
    dir: &Path,
    cfg: &ImProviderConfig,
    session: &str,
    workspace: &str,
) -> Option<String> {
    if !cfg.enabled || !cfg.is_manager_mode() {
        return None;
    }
    let path = super::manager_workspace::resolve_manager_workspace_path(dir, cfg).0;
    let ws = super::peer_registry::normalize_workspace_dir(&path);
    if ws != workspace {
        return None;
    }
    let epoch = (
        super::session_state::mailbox_epoch(session, &cfg.id, &ws)?,
        super::ImProviderStore::mailbox_epochs(dir, &cfg.id)
            .map(|(_, ws)| ws)
            .unwrap_or_default(),
    );
    #[cfg(unix)]
    let entity = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(&path).ok().map(|m| (m.dev(), m.ino()))
    };
    #[cfg(not(unix))]
    let entity = std::fs::canonicalize(&path).ok();
    let account = super::weixin::WeixinProvider::binding(cfg, session);
    Some(digest(json!([
        cfg.id,
        cfg.provider_type,
        cfg.app_id,
        cfg.owner_open_id,
        cfg.created_at,
        account,
        ws,
        entity,
        session,
        epoch
    ])))
}

pub(crate) fn cleanup(db: &Connection, now: u64) -> rusqlite::Result<usize> {
    db.execute("DELETE FROM im_manager_mailbox WHERE mail_id IN (SELECT mail_id FROM im_manager_mailbox WHERE expires_at<=?1 ORDER BY expires_at LIMIT 128)",[now])
}

#[derive(Debug, Clone)]
pub(crate) struct Lease {
    pub id: String,
    pub token: String,
    pub attempts: u32,
    pub session: String,
    pub cancelled: std::sync::Arc<tokio::sync::Notify>,
}

impl ImManagerStore {
    pub(crate) fn mail_root(&self) -> &Path {
        self.db_path()
            .parent()
            .and_then(Path::parent)
            .expect("admin database root")
    }
    pub(crate) fn internal_mail(&self, id: &str) -> bool {
        self.connection
            .lock()
            .query_row(
                "SELECT binding='internal' FROM im_manager_mail_outbox WHERE mail_id=?1",
                [id],
                |r| r.get(0),
            )
            .unwrap_or(false)
    }
    pub(crate) fn mail_state(&self, id: &str) -> Option<String> {
        self.connection
            .lock()
            .query_row(
                "SELECT state FROM im_manager_mail_outbox WHERE mail_id=?1",
                [id],
                |r| r.get(0),
            )
            .ok()
    }
    pub(crate) fn expire_mail(&self, now: u64) -> rusqlite::Result<usize> {
        let db = self.connection.lock();
        db.execute("DELETE FROM im_mail_authority WHERE expires<=?1", [now])?;
        cleanup(&db, now)
    }
    #[cfg(test)]
    pub(crate) fn claim_mail(&self, now: u64) -> rusqlite::Result<Option<Lease>> {
        self.claim_available_mail(now, &[])
    }

    // The caller holds a local session slot through foreground draining, even
    // when user acknowledgement has already invalidated the database lease.
    pub(crate) fn claim_available_mail(
        &self,
        now: u64,
        busy: &[&str],
    ) -> rusqlite::Result<Option<Lease>> {
        let mut conn = self.connection.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // A crashed sender may already have reached the channel. Never silently
        // turn an ambiguous transmission into a fresh delivery.
        tx.execute("UPDATE im_manager_mail_outbox SET state=CASE WHEN state='sending' THEN 'unknown' ELSE 'failed' END,fence=NULL
 WHERE (state='sending' OR (state='leased' AND attempts>=4)) AND lease<=?1",[now])?;
        // Check other dispatchers in the same immediate transaction as the
        // claim. A busy session must not hide the next eligible session.
        let row = tx.query_row(
            "SELECT o.mail_id,o.attempts,m.to_session_key
             FROM im_manager_mail_outbox o JOIN im_manager_mailbox m USING(mail_id)
             WHERE ((o.state='queued' AND o.due<=?1) OR (o.state='leased' AND o.lease<=?1))
             AND m.status='unread' AND m.expires_at>?1 AND o.attempts<4
             AND m.to_session_key NOT IN (SELECT value FROM json_each(?2))
             AND NOT EXISTS (
                SELECT 1 FROM im_manager_mail_outbox a JOIN im_manager_mailbox b USING(mail_id)
                WHERE a.state IN ('leased','sending') AND a.lease>?1 AND b.to_session_key=m.to_session_key
             )
             ORDER BY o.due,m.created_at,o.mail_id LIMIT 1",
            params![now, json!(busy).to_string()],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?, r.get::<_, String>(2)?)),
        ).optional()?;
        let Some((id, attempts, session)) = row else {
            tx.commit()?;
            return Ok(None);
        };
        let token = uuid::Uuid::new_v4().to_string();
        tx.execute("UPDATE im_manager_mail_outbox SET state='leased',fence=?2,lease=?3,attempts=attempts+1 WHERE mail_id=?1",params![id,token,now+30_000])?;
        tx.commit()?;
        Ok(Some(Lease {
            id,
            token,
            attempts: attempts + 1,
            session,
            cancelled: Default::default(),
        }))
    }
    pub(crate) fn owns_mail(&self, lease: &Lease, now: u64) -> bool {
        self.connection.lock().query_row(
            "SELECT EXISTS(SELECT 1 FROM im_manager_mail_outbox WHERE mail_id=?1 AND fence=?2 AND lease>?3 AND state IN ('leased','sending'))",
            params![lease.id, lease.token, now], |r| r.get(0)
        ).unwrap_or(false)
    }

    pub(crate) fn renew_mail(&self, l: &Lease, now: u64, send: bool) -> bool {
        self.connection.lock().execute("UPDATE im_manager_mail_outbox SET lease=?3,state=CASE WHEN ?5 THEN 'sending' ELSE state END
 WHERE mail_id=?1 AND fence=?2 AND lease>?4 AND (state='leased' OR (NOT ?5 AND state='sending'))
 AND EXISTS(SELECT 1 FROM im_manager_mailbox WHERE mail_id=?1 AND status='unread' AND expires_at>?4)",
 params![l.id,l.token,now+30_000,now,send]).is_ok_and(|n|n==1)
    }
    pub(crate) fn finish_mail(&self, l: &Lease, result: &str, now: u64) -> rusqlite::Result<bool> {
        let mut conn = self.connection.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let state = match result {
            "retry" if l.attempts < 4 => "queued",
            "retry" => "failed",
            other => other,
        };
        let changed=tx.execute("UPDATE im_manager_mail_outbox SET state=?3,fence=NULL,lease=0,due=?4 WHERE mail_id=?1 AND fence=?2 AND lease>?5 AND state IN ('leased','sending')",
 params![l.id,l.token,state,now+1000*(1u64<<l.attempts),now])?;
        if changed == 1 && matches!(state, "model_handled" | "provider_accepted" | "delivered") {
            tx.execute("UPDATE im_manager_mailbox SET status='read',read_at=?2 WHERE mail_id=?1 AND status='unread'",params![l.id,now])?;
        }
        tx.commit()?;
        Ok(changed == 1)
    }
}
