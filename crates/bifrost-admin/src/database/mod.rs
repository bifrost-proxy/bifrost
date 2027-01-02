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
