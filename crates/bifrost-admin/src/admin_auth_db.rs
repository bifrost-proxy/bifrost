use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use bifrost_core::Result;
pub(crate) mod sqlite;
pub(crate) trait AuthRepository: Send + Sync {
    fn get(&self, key: &str) -> Option<String>;
    fn set(&self, key: &str, value: &str) -> Result<()>;
    fn delete(&self, key: &str) -> Result<()>;
    // The transport mode must be checked and changed atomically.
    fn set_remote_access_enabled(&self, enabled: bool) -> Result<()>;
}
pub type SharedAuthDb = Arc<AuthDb>;

/// A single persisted value selects which remote admin transport may be used.
/// Old versions see the new values as disabled, never as HTTP authorization.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum RemoteAccessMode {
    Disabled,
    Http,
    HttpsOnly,
}

pub struct AuthDb {
    repo: Box<dyn AuthRepository>,
}

pub fn auth_db_path() -> Result<PathBuf> {
    let dir = bifrost_storage::data_dir().join("admin");
    fs::create_dir_all(&dir)?;
    Ok(dir.join("auth.db"))
}

pub fn auth_db_path_in(data_dir: &std::path::Path) -> Result<PathBuf> {
    let dir = data_dir.join("admin");
    fs::create_dir_all(&dir)?;
    Ok(dir.join("auth.db"))
}

impl AuthDb {
    pub fn open_default() -> Result<Self> {
        let db_path = auth_db_path()?;
        Self::open(&db_path)
    }

    pub fn open(db_path: &std::path::Path) -> Result<Self> {
        Ok(Self {
            repo: crate::database::registry::auth(db_path)?,
        })
    }
    pub fn get(&self, key: &str) -> Option<String> {
        self.repo.get(key)
    }
    pub fn set(&self, key: &str, value: &str) -> Result<()> {
        self.repo.set(key, value)
    }
    pub fn delete(&self, key: &str) -> Result<()> {
        self.repo.delete(key)
    }
    pub fn get_username(&self) -> Option<String> {
        self.get("username")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    pub fn set_username(&self, username: &str) -> Result<()> {
        self.set("username", username)
    }

    pub fn get_password_hash(&self) -> Option<String> {
        self.get("password_hash").filter(|s| !s.trim().is_empty())
    }

    pub fn set_password_hash(&self, hash: &str) -> Result<()> {
        self.set("password_hash", hash)
    }

    pub fn clear_password_hash(&self) -> Result<()> {
        self.delete("password_hash")
    }

    pub fn has_password(&self) -> bool {
        self.get_password_hash().is_some()
    }

    pub fn get_jwt_secret(&self) -> Option<String> {
        self.get("jwt_secret").filter(|s| !s.trim().is_empty())
    }

    pub fn set_jwt_secret(&self, secret: &str) -> Result<()> {
        self.set("jwt_secret", secret)
    }

    pub fn get_revoke_before(&self) -> Option<i64> {
        self.get("revoke_before")
            .and_then(|s| s.trim().parse::<i64>().ok())
    }

    pub fn set_revoke_before(&self, ts: i64) -> Result<()> {
        self.set("revoke_before", &ts.to_string())
    }

    pub fn get_failed_count(&self) -> u32 {
        self.get("login_failed_count")
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0)
    }

    pub fn set_failed_count(&self, count: u32) -> Result<()> {
        self.set("login_failed_count", &count.to_string())
    }

    pub fn increment_failed_count(&self) -> Result<u32> {
        let current = self.get_failed_count();
        let new_count = current.saturating_add(1);
        self.set_failed_count(new_count)?;
        Ok(new_count)
    }

    pub fn reset_failed_count(&self) -> Result<()> {
        self.set_failed_count(0)
    }

    pub fn remote_access_mode(&self) -> RemoteAccessMode {
        match self
            .get("remote_access_enabled")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "1" | "true" | "yes" | "on" => RemoteAccessMode::Http,
            "https-only" => RemoteAccessMode::HttpsOnly,
            _ => RemoteAccessMode::Disabled,
        }
    }

    pub fn is_remote_access_enabled(&self) -> bool {
        self.remote_access_mode() != RemoteAccessMode::Disabled
    }

    /// Transport changes require an explicit local CLI choice.
    pub fn enable_remote_access(&self, https_only: bool) -> Result<()> {
        self.set(
            "remote_access_enabled",
            if https_only { "https-only" } else { "true" },
        )
    }

    pub fn set_remote_access_enabled(&self, enabled: bool) -> Result<()> {
        self.repo.set_remote_access_enabled(enabled)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db() -> (AuthDb, tempfile::TempDir) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("auth.db");
        let db = AuthDb::open(&db_path).expect("open auth db");
        (db, tmp)
    }

    #[test]
    fn admin_https_only_persists_without_http_fallback() {
        use RemoteAccessMode::{Disabled, Http, HttpsOnly};
        let (db, dir) = temp_db();
        assert_eq!(db.remote_access_mode(), Disabled);
        db.set_remote_access_enabled(true).unwrap();
        assert_eq!(db.remote_access_mode(), Http);
        db.enable_remote_access(true).unwrap();
        assert_eq!(db.remote_access_mode(), HttpsOnly);
        assert!(db.is_remote_access_enabled());
        db.set_remote_access_enabled(false).unwrap();
        assert_eq!(db.remote_access_mode(), Disabled);
        let reopened = AuthDb::open(&dir.path().join("auth.db")).unwrap();
        reopened.set_remote_access_enabled(true).unwrap();
        assert_eq!(db.remote_access_mode(), HttpsOnly);
        db.enable_remote_access(false).unwrap();
        assert_eq!(reopened.remote_access_mode(), Http);
        db.set("remote_access_enabled", "invalid").unwrap();
        assert_eq!(db.remote_access_mode(), Disabled);
    }

    #[test]
    fn test_get_set_delete() {
        let (db, _tmp) = temp_db();
        assert!(db.get("foo").is_none());
        db.set("foo", "bar").unwrap();
        assert_eq!(db.get("foo"), Some("bar".to_string()));
        db.delete("foo").unwrap();
        assert!(db.get("foo").is_none());
    }

    #[test]
    fn test_username() {
        let (db, _tmp) = temp_db();
        assert!(db.get_username().is_none());
        db.set_username("admin").unwrap();
        assert_eq!(db.get_username(), Some("admin".to_string()));
    }

    #[test]
    fn test_password_hash() {
        let (db, _tmp) = temp_db();
        assert!(!db.has_password());
        db.set_password_hash("$2b$12$hash").unwrap();
        assert!(db.has_password());
        assert_eq!(db.get_password_hash(), Some("$2b$12$hash".to_string()));
        db.clear_password_hash().unwrap();
        assert!(!db.has_password());
    }

    #[test]
    fn test_jwt_secret() {
        let (db, _tmp) = temp_db();
        assert!(db.get_jwt_secret().is_none());
        db.set_jwt_secret("mysecret").unwrap();
        assert_eq!(db.get_jwt_secret(), Some("mysecret".to_string()));
    }

    #[test]
    fn test_revoke_before() {
        let (db, _tmp) = temp_db();
        assert!(db.get_revoke_before().is_none());
        db.set_revoke_before(1234567890).unwrap();
        assert_eq!(db.get_revoke_before(), Some(1234567890));
    }

    #[test]
    fn test_failed_count() {
        let (db, _tmp) = temp_db();
        assert_eq!(db.get_failed_count(), 0);
        let c = db.increment_failed_count().unwrap();
        assert_eq!(c, 1);
        assert_eq!(db.get_failed_count(), 1);
        let c = db.increment_failed_count().unwrap();
        assert_eq!(c, 2);
        db.reset_failed_count().unwrap();
        assert_eq!(db.get_failed_count(), 0);
    }
}
