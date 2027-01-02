use super::{PersistedSecurityGrant, SecurityAuditRecord};
use crate::im_gateway::manager_store::{repository::SecurityStore, sqlite::SqliteManager};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

const MAX_AUDIT_ROWS_PER_PROVIDER: i64 = 200;

pub(crate) fn init(connection: &Connection) -> Result<(), String> {
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS im_manager_security_grants (
                provider_id TEXT PRIMARY KEY,
                epoch_a TEXT NOT NULL,
                epoch_b TEXT NOT NULL,
                principal TEXT,
                subject TEXT,
                version TEXT NOT NULL,
                mode TEXT NOT NULL,
                project TEXT,
                since INTEGER NOT NULL,
                until INTEGER
            );
            CREATE TABLE IF NOT EXISTS im_manager_security_audit (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                provider_id TEXT NOT NULL,
                at INTEGER NOT NULL,
                subject TEXT NOT NULL,
                action TEXT NOT NULL,
                resource TEXT NOT NULL,
                outcome TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_im_manager_security_audit_provider
                ON im_manager_security_audit(provider_id, id DESC);
            CREATE TABLE IF NOT EXISTS im_manager_security_replay (
                provider_id TEXT NOT NULL,
                message_hash TEXT NOT NULL,
                seen_at INTEGER NOT NULL,
                expires_at INTEGER NOT NULL,
                PRIMARY KEY(provider_id, message_hash)
            );
            CREATE INDEX IF NOT EXISTS idx_im_manager_security_replay_expiry
                ON im_manager_security_replay(provider_id, expires_at);",
        )
        .map_err(|error| format!("initialize im_manager security schema: {error}"))
}

impl SecurityStore for SqliteManager {
    fn load_security_grant(
        &self,
        provider_id: &str,
    ) -> Result<Option<PersistedSecurityGrant>, String> {
        let conn = self.connection.lock();
        conn.query_row(
            "SELECT provider_id, epoch_a, epoch_b, principal, subject, version, mode, project, since, until
             FROM im_manager_security_grants
             WHERE provider_id = ?1",
            params![provider_id],
            |row| {
                Ok(PersistedSecurityGrant {
                    provider_id: row.get(0)?,
                    epoch_a: row.get(1)?,
                    epoch_b: row.get(2)?,
                    principal: row.get(3)?,
                    subject: row.get(4)?,
                    version: row.get(5)?,
                    mode: row.get(6)?,
                    project: row.get(7)?,
                    since: row.get::<_, i64>(8)?.max(0) as u64,
                    until: row.get::<_, Option<i64>>(9)?.map(|v| v.max(0) as u64),
                })
            },
        )
        .optional()
        .map_err(|error| format!("load security grant '{provider_id}': {error}"))
    }

    fn save_security_grant(&self, grant: &PersistedSecurityGrant) -> Result<(), String> {
        let conn = self.connection.lock();
        conn.execute(
            "INSERT INTO im_manager_security_grants (
                provider_id, epoch_a, epoch_b, principal, subject, version, mode, project, since, until
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            ON CONFLICT(provider_id) DO UPDATE SET
                epoch_a = excluded.epoch_a,
                epoch_b = excluded.epoch_b,
                principal = excluded.principal,
                subject = excluded.subject,
                version = excluded.version,
                mode = excluded.mode,
                project = excluded.project,
                since = excluded.since,
                until = excluded.until",
            params![
                grant.provider_id,
                grant.epoch_a,
                grant.epoch_b,
                grant.principal,
                grant.subject,
                grant.version,
                grant.mode,
                grant.project,
                grant.since as i64,
                grant.until.map(|v| v as i64),
            ],
        )
        .map_err(|error| format!("save security grant '{}': {error}", grant.provider_id))?;
        Ok(())
    }

    fn append_security_audit(
        &self,
        provider_id: &str,
        entry: &SecurityAuditRecord,
    ) -> Result<(), String> {
        let mut conn = self.connection.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| format!("begin security audit tx: {error}"))?;
        tx.execute(
            "INSERT INTO im_manager_security_audit (provider_id, at, subject, action, resource, outcome)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                provider_id,
                entry.at as i64,
                entry.subject,
                entry.action,
                entry.resource,
                entry.outcome,
            ],
        )
        .map_err(|error| format!("insert security audit '{provider_id}': {error}"))?;
        tx.execute(
            "DELETE FROM im_manager_security_audit
             WHERE provider_id = ?1
               AND id NOT IN (
                   SELECT id FROM im_manager_security_audit
                   WHERE provider_id = ?1
                   ORDER BY id DESC
                   LIMIT ?2
               )",
            params![provider_id, MAX_AUDIT_ROWS_PER_PROVIDER],
        )
        .map_err(|error| format!("trim security audit '{provider_id}': {error}"))?;
        tx.commit()
            .map_err(|error| format!("commit security audit tx: {error}"))?;
        Ok(())
    }

    fn list_security_audit(
        &self,
        provider_id: &str,
        limit: usize,
    ) -> Result<Vec<SecurityAuditRecord>, String> {
        let conn = self.connection.lock();
        let mut stmt = conn
            .prepare(
                "SELECT at, subject, action, resource, outcome
                 FROM im_manager_security_audit
                 WHERE provider_id = ?1
                 ORDER BY id DESC
                 LIMIT ?2",
            )
            .map_err(|error| format!("prepare security audit query: {error}"))?;
        let rows = stmt
            .query_map(params![provider_id, limit as i64], |row| {
                Ok(SecurityAuditRecord {
                    at: row.get::<_, i64>(0)?.max(0) as u64,
                    subject: row.get(1)?,
                    action: row.get(2)?,
                    resource: row.get(3)?,
                    outcome: row.get(4)?,
                })
            })
            .map_err(|error| format!("query security audit '{provider_id}': {error}"))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|error| format!("collect security audit '{provider_id}': {error}"))?;
        Ok(rows)
    }

    fn claim_security_replay(
        &self,
        provider_id: &str,
        message_hash: &str,
        now_ms: u64,
        window_ms: u64,
        max_live: usize,
    ) -> Result<bool, String> {
        let mut conn = self.connection.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| format!("begin security replay tx: {error}"))?;
        // Always evict expired entries first so a long-lived session never self-locks.
        tx.execute(
            "DELETE FROM im_manager_security_replay
             WHERE provider_id = ?1 AND expires_at <= ?2",
            params![provider_id, now_ms as i64],
        )
        .map_err(|error| format!("evict expired replay entries: {error}"))?;

        let exists: bool = tx
            .query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM im_manager_security_replay
                    WHERE provider_id = ?1 AND message_hash = ?2
                 )",
                params![provider_id, message_hash],
                |row| row.get(0),
            )
            .map_err(|error| format!("check replay entry: {error}"))?;
        if exists {
            tx.commit()
                .map_err(|error| format!("commit replay check tx: {error}"))?;
            return Ok(false);
        }

        let live_count: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM im_manager_security_replay WHERE provider_id = ?1",
                params![provider_id],
                |row| row.get(0),
            )
            .map_err(|error| format!("count live replay entries: {error}"))?;
        if live_count as usize >= max_live {
            tx.commit()
                .map_err(|error| format!("commit replay cap tx: {error}"))?;
            return Ok(false);
        }

        let expires_at = now_ms.saturating_add(window_ms);
        tx.execute(
            "INSERT INTO im_manager_security_replay (provider_id, message_hash, seen_at, expires_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![provider_id, message_hash, now_ms as i64, expires_at as i64],
        )
        .map_err(|error| format!("insert replay entry: {error}"))?;
        tx.commit()
            .map_err(|error| format!("commit replay insert tx: {error}"))?;
        Ok(true)
    }
}
