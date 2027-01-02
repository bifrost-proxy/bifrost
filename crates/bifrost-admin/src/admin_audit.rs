use crate::database::registry::audit;
use bifrost_core::Result;
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};
pub(crate) mod sqlite;

pub(crate) trait LoginAudit {
    fn record(&self, username: &str, ip: &str, ua: &str, success: bool) -> Result<()>;
    fn list(&self, limit: usize, offset: usize) -> Result<Vec<AdminLoginAuditEntry>>;
    fn count(&self) -> Result<i64>;
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminLoginAuditEntry {
    pub id: i64,
    pub ts: i64,
    pub username: String,
    pub ip: String,
    pub ua: String,
    pub success: bool,
}

pub fn audit_db_path() -> Result<PathBuf> {
    let dir = bifrost_storage::data_dir().join("admin");
    fs::create_dir_all(&dir)?;
    Ok(dir.join("audit.db"))
}

pub fn record_login(username: &str, ip: &str, ua: &str) -> Result<()> {
    audit(audit_db_path()?).record(username, ip, ua, true)
}

pub fn record_failed_login_attempt(username: &str, ip: &str, ua: &str) -> Result<()> {
    audit(audit_db_path()?).record(username, ip, ua, false)
}

pub fn list_logins(limit: usize, offset: usize) -> Result<Vec<AdminLoginAuditEntry>> {
    audit(audit_db_path()?).list(limit, offset)
}
pub fn count_logins() -> Result<i64> {
    audit(audit_db_path()?).count()
}
