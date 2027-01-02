//! Host selection is scoped to the data root. Neither requests nor plugins
//! provide connection parameters. Never create a ledger for an unknown driver.
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Failure {
    #[error("unsupported database backend")]
    Unsupported,
    #[error("unsupported database schema")]
    Schema,
    #[error("database unavailable")]
    Unavailable,
}

pub(crate) trait Factory {
    type Session;
    fn connect(&self) -> Result<Self::Session, Failure>;
    fn exists(&self) -> bool;
}

/// A missing marker means a default installation. A present but invalid,
/// unreadable or dangling marker must never mean "create a local database".
pub(crate) fn configured_driver(root: &Path) -> Result<Option<String>, Failure> {
    let marker = root.join("database.backend");
    match marker.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Ok(m) if m.is_file() && m.len() <= 64 => {
            let name = std::fs::read_to_string(marker).map_err(|_| Failure::Unavailable)?;
            Ok(Some(name.trim().to_owned()))
        }
        _ => Err(Failure::Unavailable),
    }
}

pub(crate) mod registry;

#[cfg(test)]
mod tests {
    use super::registry;

    #[test]
    fn admin_audit_reopens_the_selected_store_and_paginates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.db");
        let log = registry::audit(path.clone());
        assert!(log.list(10, 0).unwrap().is_empty());
        assert_eq!(log.count().unwrap(), 0);
        assert!(!path.exists());
        log.record("one", "127.0.0.1", "test", true).unwrap();
        log.record("two", "127.0.0.1", "test", false).unwrap();
        drop(log);
        let reopened = registry::audit(path);
        assert_eq!(reopened.count().unwrap(), 2);
        assert!(!reopened.list(1, 0).unwrap()[0].success);
        assert_eq!(reopened.list(1, 1).unwrap()[0].username, "one");
        assert_eq!(
            registry::audit(dir.path().join("other.db"))
                .count()
                .unwrap(),
            0
        );
    }

    #[test]
    fn admin_repository_interfaces_do_not_expose_drivers() {
        for source in [
            include_str!("../admin_auth_db.rs"),
            include_str!("../admin_audit.rs"),
            include_str!("../im_gateway/owner_auth/store.rs"),
            include_str!("../im_gateway/manager_store.rs"),
            include_str!("../im_gateway/manager_store/repository.rs"),
            include_str!("../im_gateway/mail_authority.rs"),
            include_str!("../im_gateway/mail_delivery.rs"),
            include_str!("../im_gateway/manager_mailbox.rs"),
        ] {
            for term in [
                "rusqlite",
                "sqlx::",
                "diesel::",
                ".execute_batch(",
                ".query_row(",
                ".prepare(",
                "SELECT ",
                "INSERT INTO ",
                "DELETE FROM ",
                "CREATE TABLE ",
            ] {
                assert!(
                    !source.contains(term),
                    "driver detail in repository interface: {term}"
                );
            }
        }
    }
}
