//! Host wiring for the independent, already shipped admin stores.
//! Path policy and the SQLite file formats stay independent of plugin settings.
use crate::{admin_audit, admin_auth_db, im_gateway::owner_auth::store};
use std::path::{Path, PathBuf};

pub(crate) fn auth(path: &Path) -> bifrost_core::Result<Box<dyn admin_auth_db::AuthRepository>> {
    Ok(Box::new(admin_auth_db::sqlite::Sqlite::open(path)?))
}
pub(crate) fn audit(path: PathBuf) -> Box<dyn admin_audit::LoginAudit> {
    Box::new(admin_audit::sqlite::Sqlite(path))
}
pub(crate) fn owner_grants(root: &Path) -> Box<dyn store::OwnerGrants> {
    Box::new(store::sqlite::Sqlite::new(root))
}

use crate::im_gateway::manager_store;
pub(crate) fn manager(root: &Path) -> Box<dyn manager_store::repository::ManagerRepository> {
    Box::new(manager_store::sqlite::SqliteManager::new(root))
}
