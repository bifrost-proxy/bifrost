//! Storage abstraction for Manager security grants, audit trail, and TTL-bounded
//! anti-replay ledger. Separating this trait from SQLite lets cloud deployments
//! plug in Postgres or an external store without touching the security controller.
pub(crate) mod sqlite;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PersistedSecurityGrant {
    pub provider_id: String,
    pub epoch_a: String,
    pub epoch_b: String,
    pub principal: Option<String>,
    pub subject: Option<String>,
    pub version: String,
    pub mode: String,
    pub project: Option<String>,
    pub since: u64,
    pub until: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SecurityAuditRecord {
    pub at: u64,
    pub subject: String,
    pub action: String,
    pub resource: String,
    pub outcome: String,
}
