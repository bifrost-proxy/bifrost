use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bifrost_core::{BifrostError, Result};
use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::{OwnerGrant, OwnerGrants, RiskTier};
use crate::im_gateway::owner_auth::OwnerGrantScope;

const OWNER_AUTH_DB_FILE_NAME: &str = "im_owner_auth.db";
const LEGACY_OWNER_GRANTS_JSON_NAME: &str = "im_gateway_owner_grants.json";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct LegacyPersistedOwnerGrantsFile {
    #[serde(default)]
    schema_version: u32,
    #[serde(default)]
    grants: Vec<OwnerGrant>,
}

/// SQLite WAL-backed Owner grant store (`<data_dir>/admin/im_owner_auth.db`).
///
/// Safe for cross-process concurrent access between the main Bifrost process
/// and the isolated `im_gateway` auxiliary worker. Supports:
/// - Chat-isolated (`chat_id`) grants so approvals in group A never leak to group B.
/// - Atomic `MultiUse` consumption via `UPDATE ... SET use_count = use_count + 1 WHERE use_count < max_uses`.
/// - Durable `SessionAlways` grants bound to `(chat_id, session_key / thread_scope_key)`
///   that survive process restarts and are invalidated on `/resume new`, `/reset`, `/clear`, or Owner revoke.
/// - Idempotent startup migration from legacy `im_gateway_owner_grants.json`.
pub(crate) struct Sqlite {
    db_path: PathBuf,
    legacy_json_path: PathBuf,
    conn: Mutex<Connection>,
}

impl Sqlite {
    pub fn new(data_dir: &Path) -> Self {
        let admin_dir = data_dir.join("admin");
        let _ = fs::create_dir_all(&admin_dir);
        let db_path = admin_dir.join(OWNER_AUTH_DB_FILE_NAME);
        let legacy_json_path = admin_dir.join(LEGACY_OWNER_GRANTS_JSON_NAME);

        let conn = open_and_init_connection(&db_path).unwrap_or_else(|error| {
            warn!(
                path = %db_path.display(),
                error = %error,
                "failed to open owner auth SQLite db; falling back to in-memory db"
            );
            let mem = Connection::open_in_memory().expect("open in-memory sqlite");
            let _ = init_schema(&mem);
            mem
        });

        let store = Self {
            db_path,
            legacy_json_path,
            conn: Mutex::new(conn),
        };
        store.migrate_legacy_json_if_present();
        store
    }
}
impl OwnerGrants for Sqlite {
    fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Legacy path accessor retained for diagnostics/tests.
    fn file_path(&self) -> &Path {
        &self.db_path
    }

    /// Add or replace an Owner grant.
    ///
    /// `CriticalSensitive` and `PublicRead` can NEVER be persisted as grants.
    fn insert(&self, grant: OwnerGrant) -> Result<OwnerGrant> {
        let chat_id_col = grant.chat_id.as_deref().unwrap_or("");
        let conn = self.conn.lock();

        // Deduplicate equivalent active grant in the same scope before inserting.
        conn.execute(
            "DELETE FROM im_owner_grants
             WHERE provider_id = ?1
               AND chat_id = ?2
               AND requester_open_id = ?3
               AND scope = ?4
               AND COALESCE(thread_scope_key, '') = COALESCE(?5, '')
               AND COALESCE(session_key, '') = COALESCE(?6, '')
               AND risk_tier = ?7
               AND action_pattern = ?8",
            params![
                grant.provider_id,
                chat_id_col,
                grant.requester_open_id,
                grant.scope.as_str(),
                grant.thread_scope_key,
                grant.session_key,
                grant.risk_tier.as_str(),
                grant.action_pattern,
            ],
        )
        .map_err(sqlite_err)?;

        conn.execute(
            "INSERT INTO im_owner_grants (
                grant_id, provider_id, chat_id, requester_open_id, granted_by_open_id,
                scope, thread_scope_key, session_key, risk_tier, action_pattern,
                summary, max_uses, use_count, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                grant.grant_id,
                grant.provider_id,
                chat_id_col,
                grant.requester_open_id,
                grant.granted_by_open_id,
                grant.scope.as_str(),
                grant.thread_scope_key,
                grant.session_key,
                grant.risk_tier.as_str(),
                grant.action_pattern,
                grant.summary,
                grant.max_uses.map(i64::from),
                i64::from(grant.use_count),
                grant.created_at as i64,
            ],
        )
        .map_err(sqlite_err)?;

        Ok(grant)
    }

    /// List all active grants for a provider (excluding exhausted `MultiUse` grants).
    fn list_for_provider(&self, provider_id: &str) -> Result<Vec<OwnerGrant>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT grant_id, provider_id, chat_id, requester_open_id, granted_by_open_id,
                        scope, thread_scope_key, session_key, risk_tier, action_pattern,
                        summary, max_uses, use_count, created_at
                 FROM im_owner_grants
                 WHERE provider_id = ?1
                   AND (scope != 'multi_use' OR (max_uses IS NOT NULL AND use_count < max_uses))
                 ORDER BY created_at DESC, grant_id ASC",
            )
            .map_err(sqlite_err)?;
        let rows = stmt
            .query_map(params![provider_id], parse_grant_row)
            .map_err(sqlite_err)?;
        let mut grants = Vec::new();
        for row in rows {
            if let Ok(Some(grant)) = row {
                if grant.risk_tier.allows_persistent_grant() {
                    grants.push(grant);
                }
            }
        }
        Ok(grants)
    }

    fn consume(&self, request: &super::GrantQuery<'_>) -> Option<OwnerGrant> {
        let conn = self.conn.lock();
        let candidates = match query_candidates_for_chat(
            &conn,
            request.provider_id,
            request.chat_id,
            request.requester,
            request.risk_tier,
        ) {
            Ok(list) => list,
            Err(error) => {
                warn!(
                    provider_id=request.provider_id,
                    chat_id=request.chat_id,
                    error = %error,
                    "failed to query owner grants from SQLite; failing closed"
                );
                return None;
            }
        };

        request.select(&candidates, |grant| {
            let updated_count: Option<(u32, u32)> = match conn
                .query_row(
                    "UPDATE im_owner_grants
                     SET use_count = use_count + 1
                     WHERE grant_id = ?1
                       AND provider_id = ?2
                       AND chat_id = ?3
                       AND scope = 'multi_use'
                       AND max_uses IS NOT NULL
                       AND use_count < max_uses
                     RETURNING use_count, max_uses",
                    params![grant.grant_id, request.provider_id, request.chat_id],
                    |row| {
                        let uc: i64 = row.get(0)?;
                        let mu: i64 = row.get(1)?;
                        Ok((uc.max(0) as u32, mu.max(0) as u32))
                    },
                )
                .optional()
            {
                Ok(v) => v,
                Err(error) => {
                    warn!(
                        grant_id = %grant.grant_id,
                        error = %error,
                        "atomic multi_use grant increment failed; failing closed"
                    );
                    return None;
                }
            };
            if let Some((uc, mu)) = updated_count {
                let mut consumed = grant.clone();
                consumed.use_count = uc;
                consumed.max_uses = Some(mu);
                if uc >= mu {
                    let _ = conn.execute(
                        "DELETE FROM im_owner_grants
                         WHERE grant_id = ?1
                           AND scope = 'multi_use'
                           AND max_uses IS NOT NULL
                           AND use_count >= max_uses",
                        params![grant.grant_id],
                    );
                }
                Some(consumed)
            } else {
                None
            }
        })
    }

    /// Revoke all `SessionAlways` / `ThreadSession` grants bound to a session/thread
    /// (invoked automatically on `/resume new`, `/reset`, and `/clear`).
    fn revoke_session_grants(
        &self,
        provider_id: &str,
        session_key: &str,
        thread_scope_key: Option<&str>,
    ) -> Result<usize> {
        let conn = self.conn.lock();
        let removed = if let Some(tsk) = thread_scope_key.map(str::trim).filter(|v| !v.is_empty()) {
            conn.execute(
                "DELETE FROM im_owner_grants
                 WHERE provider_id = ?1
                   AND scope IN ('session_always', 'thread_session')
                   AND (session_key = ?2 OR thread_scope_key = ?3)",
                params![provider_id, session_key, tsk],
            )
            .map_err(sqlite_err)?
        } else {
            conn.execute(
                "DELETE FROM im_owner_grants
                 WHERE provider_id = ?1
                   AND scope IN ('session_always', 'thread_session')
                   AND session_key = ?2",
                params![provider_id, session_key],
            )
            .map_err(sqlite_err)?
        };
        Ok(removed)
    }

    /// Revoke a single grant immediately by `grant_id`.
    fn revoke_grant(&self, provider_id: &str, grant_id: &str) -> Result<bool> {
        let conn = self.conn.lock();
        let affected = conn
            .execute(
                "DELETE FROM im_owner_grants WHERE provider_id = ?1 AND grant_id = ?2",
                params![provider_id, grant_id],
            )
            .map_err(sqlite_err)?;
        Ok(affected > 0)
    }

    /// Clear all grants for a provider.
    fn clear_provider_grants(&self, provider_id: &str) -> Result<usize> {
        let conn = self.conn.lock();
        let affected = conn
            .execute(
                "DELETE FROM im_owner_grants WHERE provider_id = ?1",
                params![provider_id],
            )
            .map_err(sqlite_err)?;
        Ok(affected)
    }
}
impl Sqlite {
    fn migrate_legacy_json_if_present(&self) {
        if !self.legacy_json_path.exists() {
            return;
        }
        let raw = match fs::read_to_string(&self.legacy_json_path) {
            Ok(content) => content,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(err) => {
                warn!(
                    path = %self.legacy_json_path.display(),
                    error = %err,
                    "failed to read legacy owner grants JSON for migration"
                );
                return;
            }
        };
        let parsed: LegacyPersistedOwnerGrantsFile = if raw.trim().is_empty() {
            LegacyPersistedOwnerGrantsFile::default()
        } else {
            match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(err) => {
                    warn!(
                        path = %self.legacy_json_path.display(),
                        error = %err,
                        "failed to parse legacy owner grants JSON; skipping migration"
                    );
                    return;
                }
            }
        };

        let mut migrated = 0usize;
        {
            let mut conn = self.conn.lock();
            let tx = match conn.transaction() {
                Ok(tx) => tx,
                Err(err) => {
                    warn!(error = %err, "failed to start SQLite migration transaction");
                    return;
                }
            };
            for grant in parsed.grants {
                if !grant.risk_tier.allows_persistent_grant() {
                    continue;
                }
                let chat_id_col = grant.chat_id.as_deref().unwrap_or("");
                let inserted = tx.execute(
                    "INSERT OR IGNORE INTO im_owner_grants (
                        grant_id, provider_id, chat_id, requester_open_id, granted_by_open_id,
                        scope, thread_scope_key, session_key, risk_tier, action_pattern,
                        summary, max_uses, use_count, created_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                    params![
                        grant.grant_id,
                        grant.provider_id,
                        chat_id_col,
                        grant.requester_open_id,
                        grant.granted_by_open_id,
                        grant.scope.as_str(),
                        grant.thread_scope_key,
                        grant.session_key,
                        grant.risk_tier.as_str(),
                        grant.action_pattern,
                        grant.summary,
                        grant.max_uses.map(i64::from),
                        i64::from(grant.use_count),
                        grant.created_at as i64,
                    ],
                );
                if let Ok(n) = inserted {
                    migrated += n;
                }
            }
            if let Err(err) = tx.commit() {
                warn!(error = %err, "failed to commit legacy owner grants migration");
                return;
            }
        }

        let ts = chrono::Utc::now().timestamp_millis();
        let archived_path = self
            .legacy_json_path
            .with_file_name(format!("{LEGACY_OWNER_GRANTS_JSON_NAME}.migrated.{ts}"));
        match fs::rename(&self.legacy_json_path, &archived_path) {
            Ok(()) => {
                info!(
                    migrated,
                    from = %self.legacy_json_path.display(),
                    to = %archived_path.display(),
                    "migrated legacy owner grants JSON into SQLite WAL store"
                );
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                warn!(
                    path = %self.legacy_json_path.display(),
                    error = %err,
                    "migrated legacy owner grants into SQLite but failed to rename legacy JSON file"
                );
            }
        }
    }
}

fn open_and_init_connection(db_path: &Path) -> Result<Connection> {
    if let Some(parent) = db_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let conn = Connection::open(db_path).map_err(sqlite_err)?;
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(sqlite_err)?;
    conn.pragma_update(None, "journal_mode", "WAL")
        .map_err(sqlite_err)?;
    conn.pragma_update(None, "synchronous", "NORMAL")
        .map_err(sqlite_err)?;
    init_schema(&conn)?;
    Ok(conn)
}

fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS im_owner_grants (
            grant_id TEXT PRIMARY KEY,
            provider_id TEXT NOT NULL,
            chat_id TEXT NOT NULL DEFAULT '',
            requester_open_id TEXT NOT NULL,
            granted_by_open_id TEXT NOT NULL,
            scope TEXT NOT NULL,
            thread_scope_key TEXT,
            session_key TEXT,
            risk_tier TEXT NOT NULL,
            action_pattern TEXT NOT NULL,
            summary TEXT NOT NULL DEFAULT '',
            max_uses INTEGER,
            use_count INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_im_owner_grants_lookup
            ON im_owner_grants (provider_id, chat_id, requester_open_id, risk_tier, scope);
        CREATE INDEX IF NOT EXISTS idx_im_owner_grants_session
            ON im_owner_grants (provider_id, session_key);",
    )
    .map_err(sqlite_err)?;
    Ok(())
}

fn query_candidates_for_chat(
    conn: &Connection,
    provider_id: &str,
    chat_id: &str,
    requester_open_id: &str,
    risk_tier: RiskTier,
) -> Result<Vec<OwnerGrant>> {
    let mut stmt = conn
        .prepare(
            "SELECT grant_id, provider_id, chat_id, requester_open_id, granted_by_open_id,
                    scope, thread_scope_key, session_key, risk_tier, action_pattern,
                    summary, max_uses, use_count, created_at
             FROM im_owner_grants
             WHERE provider_id = ?1
               AND chat_id = ?2
               AND requester_open_id = ?3
               AND risk_tier = ?4
               AND (scope != 'multi_use' OR (max_uses IS NOT NULL AND use_count < max_uses))
             ORDER BY created_at DESC, grant_id ASC",
        )
        .map_err(sqlite_err)?;
    let rows = stmt
        .query_map(
            params![provider_id, chat_id, requester_open_id, risk_tier.as_str()],
            parse_grant_row,
        )
        .map_err(sqlite_err)?;
    let mut out = Vec::new();
    for row in rows {
        if let Ok(Some(grant)) = row {
            out.push(grant);
        }
    }
    Ok(out)
}

fn parse_grant_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Option<OwnerGrant>> {
    let scope_raw: String = row.get(5)?;
    let risk_raw: String = row.get(8)?;
    let Some(scope) = OwnerGrantScope::parse(&scope_raw) else {
        return Ok(None);
    };
    let Some(risk_tier) = parse_risk_tier(&risk_raw) else {
        return Ok(None);
    };
    let chat_id_raw: String = row.get(2)?;
    let chat_id = (!chat_id_raw.trim().is_empty()).then_some(chat_id_raw);
    let max_uses: Option<i64> = row.get(11)?;
    let use_count: i64 = row.get(12)?;
    let created_at: i64 = row.get(13)?;

    Ok(Some(OwnerGrant {
        grant_id: row.get(0)?,
        provider_id: row.get(1)?,
        chat_id,
        requester_open_id: row.get(3)?,
        granted_by_open_id: row.get(4)?,
        scope,
        thread_scope_key: row.get(6)?,
        session_key: row.get(7)?,
        risk_tier,
        action_pattern: row.get(9)?,
        summary: row.get(10)?,
        max_uses: max_uses.map(|v| v.max(0) as u32),
        use_count: use_count.max(0) as u32,
        created_at: created_at.max(0) as u64,
    }))
}

fn parse_risk_tier(raw: &str) -> Option<RiskTier> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "public_read" => Some(RiskTier::PublicRead),
        "write" => Some(RiskTier::Write),
        "sensitive_read" => Some(RiskTier::SensitiveRead),
        "critical_sensitive" => Some(RiskTier::CriticalSensitive),
        _ => None,
    }
}

fn sqlite_err(error: rusqlite::Error) -> BifrostError {
    BifrostError::Config(format!("owner auth sqlite error: {error}"))
}
