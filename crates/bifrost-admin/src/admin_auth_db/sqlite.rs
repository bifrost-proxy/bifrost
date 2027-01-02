use super::AuthRepository;
use bifrost_core::{BifrostError, Result};
use parking_lot::Mutex;
use rusqlite::{params, Connection};
use std::{fs, path::PathBuf};
use tracing::{info, warn};

const AUTH_SCHEMA_VERSION: u32 = 1;

pub(crate) struct Sqlite {
    conn: Mutex<Connection>,
}
impl Sqlite {
    pub(crate) fn open(db_path: &std::path::Path) -> Result<Self> {
        let conn = open_conn(db_path)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }
}
impl AuthRepository for Sqlite {
    fn get(&self, key: &str) -> Option<String> {
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT value FROM auth_kv WHERE key = ?1",
            params![key],
            |row| row.get(0),
        )
        .ok()
    }

    fn set(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT OR REPLACE INTO auth_kv (key, value) VALUES (?1, ?2)",
            params![key, value],
        )
        .map_err(|e| BifrostError::Storage(format!("auth_db set({key}): {e}")))?;
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM auth_kv WHERE key = ?1", params![key])
            .map_err(|e| BifrostError::Storage(format!("auth_db delete({key}): {e}")))?;
        Ok(())
    }

    fn set_remote_access_enabled(&self, enabled: bool) -> Result<()> {
        // Boolean toggles from older clients must preserve HTTPS-only, including
        // across disable/enable. Make this one atomic update across processes.
        self.conn
            .lock()
            .execute(
                "INSERT INTO auth_kv (key, value) VALUES ('remote_access_enabled', ?1)
             ON CONFLICT(key) DO UPDATE SET value = CASE
               WHEN auth_kv.value IN ('https-only', 'https-only-disabled') THEN ?2
               ELSE excluded.value END",
                params![
                    if enabled { "true" } else { "false" },
                    if enabled {
                        "https-only"
                    } else {
                        "https-only-disabled"
                    }
                ],
            )
            .map_err(|e| BifrostError::Storage(format!("auth_db toggle remote access: {e}")))?;
        Ok(())
    }
}

enum SchemaError {
    Sqlite(rusqlite::Error),
    VersionMismatch { current: u32, expected: u32 },
}

impl std::fmt::Display for SchemaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SchemaError::Sqlite(e) => write!(f, "SQLite error: {e}"),
            SchemaError::VersionMismatch { current, expected } => {
                write!(
                    f,
                    "Schema version mismatch: current={current}, expected={expected}"
                )
            }
        }
    }
}

impl From<rusqlite::Error> for SchemaError {
    fn from(e: rusqlite::Error) -> Self {
        SchemaError::Sqlite(e)
    }
}

fn init_db(conn: &Connection) -> std::result::Result<(), SchemaError> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;\
         PRAGMA synchronous = NORMAL;\
         CREATE TABLE IF NOT EXISTS auth_metadata (\
           key TEXT PRIMARY KEY NOT NULL,\
           value TEXT NOT NULL\
         );\
         CREATE TABLE IF NOT EXISTS auth_kv (\
           key TEXT PRIMARY KEY NOT NULL,\
           value TEXT NOT NULL\
         );",
    )?;

    let current = get_schema_version(conn);
    if current != 0 && current != AUTH_SCHEMA_VERSION {
        return Err(SchemaError::VersionMismatch {
            current,
            expected: AUTH_SCHEMA_VERSION,
        });
    }

    conn.execute(
        "INSERT OR REPLACE INTO auth_metadata (key, value) VALUES ('schema_version', ?1)",
        params![AUTH_SCHEMA_VERSION.to_string()],
    )?;

    Ok(())
}

fn get_schema_version(conn: &Connection) -> u32 {
    conn.query_row(
        "SELECT value FROM auth_metadata WHERE key = 'schema_version'",
        [],
        |row| {
            let v: String = row.get(0)?;
            Ok(v.parse::<u32>().unwrap_or(0))
        },
    )
    .unwrap_or(0)
}

/// Move a schema-mismatched database file aside to a timestamped backup so it
/// is preserved (for recovery/forensics) instead of silently deleted. Also
/// moves the SQLite `-wal` / `-shm` sidecar files if present.
fn backup_mismatched_db(db_path: &std::path::Path) -> std::io::Result<()> {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let backup = db_path.with_extension(format!("bak.{ts}"));
    fs::rename(db_path, &backup)?;
    warn!(backup = %backup.display(), "[DB] mismatched database moved to backup");
    for sidecar in ["wal", "shm"] {
        let mut side = db_path.as_os_str().to_os_string();
        side.push(format!("-{sidecar}"));
        let side = PathBuf::from(side);
        if side.exists() {
            let mut side_bak = backup.as_os_str().to_os_string();
            side_bak.push(format!("-{sidecar}"));
            let _ = fs::rename(&side, PathBuf::from(side_bak));
        }
    }
    Ok(())
}

fn open_conn(db_path: &std::path::Path) -> Result<Connection> {
    let conn = Connection::open(db_path)
        .map_err(|e| BifrostError::Storage(format!("Failed to open auth db: {e}")))?;

    match init_db(&conn) {
        Ok(()) => Ok(conn),
        Err(SchemaError::VersionMismatch { current, expected }) => {
            warn!(
                current_version = current,
                expected_version = expected,
                "[AUTH_DB] Schema version mismatch, backing up and recreating database"
            );
            drop(conn);
            // Preserve the old database rather than deleting it: a silent
            // delete is irreversible data loss (sessions, credentials) and
            // destroys forensic evidence after an unexpected downgrade. Move it
            // aside to a timestamped backup so it can be inspected/recovered.
            if let Err(e) = backup_mismatched_db(db_path) {
                tracing::error!("[AUTH_DB] Failed to back up old database: {e}");
                return Err(BifrostError::Storage(format!(
                    "auth db schema mismatch and backup failed: {e}"
                )));
            }
            let new_conn = Connection::open(db_path)
                .map_err(|e| BifrostError::Storage(format!("Failed to open auth db: {e}")))?;
            init_db(&new_conn)
                .map_err(|e| BifrostError::Storage(format!("Failed to init auth db: {e}")))?;
            info!("[AUTH_DB] Database recreated after backing up the previous file");
            Ok(new_conn)
        }
        Err(e) => Err(BifrostError::Storage(format!(
            "Failed to init auth db: {e}"
        ))),
    }
}
