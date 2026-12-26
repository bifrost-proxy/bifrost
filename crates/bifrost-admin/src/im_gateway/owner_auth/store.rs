use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use bifrost_core::{BifrostError, Result};
use fs2::FileExt;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::{OwnerGrant, OwnerGrantScope, RiskTier};

const OWNER_GRANTS_FILE_NAME: &str = "im_gateway_owner_grants.json";
const OWNER_GRANTS_LOCK_FILE_NAME: &str = "im_gateway_owner_grants.lock";
const OWNER_GRANTS_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedOwnerGrantsFile {
    #[serde(default = "default_schema_version")]
    schema_version: u32,
    #[serde(default)]
    grants: Vec<OwnerGrant>,
}

fn default_schema_version() -> u32 {
    OWNER_GRANTS_SCHEMA_VERSION
}

impl Default for PersistedOwnerGrantsFile {
    fn default() -> Self {
        Self {
            schema_version: OWNER_GRANTS_SCHEMA_VERSION,
            grants: Vec::new(),
        }
    }
}

/// Manages persistent `Always` grants (`data_dir/admin/im_gateway_owner_grants.json`)
/// and in-memory `ThreadSession` grants with immediate revocation support.
pub struct ImOwnerGrantStore {
    file_path: PathBuf,
    lock_path: PathBuf,
    thread_grants: RwLock<Vec<OwnerGrant>>,
}

impl ImOwnerGrantStore {
    pub fn new(data_dir: &Path) -> Self {
        let admin_dir = data_dir.join("admin");
        let _ = fs::create_dir_all(&admin_dir);
        Self {
            file_path: admin_dir.join(OWNER_GRANTS_FILE_NAME),
            lock_path: admin_dir.join(OWNER_GRANTS_LOCK_FILE_NAME),
            thread_grants: RwLock::new(Vec::new()),
        }
    }

    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    /// Add a grant. `CriticalSensitive` actions can NEVER be persisted as `Always`
    /// (nor granted persistently via `ThreadSession`).
    pub fn add_grant(&self, grant: OwnerGrant) -> Result<OwnerGrant> {
        if !grant.risk_tier.allows_persistent_grant() {
            return Err(BifrostError::Config(format!(
                "risk tier '{}' cannot be granted persistently",
                grant.risk_tier.as_str()
            )));
        }
        match grant.scope {
            OwnerGrantScope::ThreadSession => {
                if grant
                    .thread_scope_key
                    .as_deref()
                    .map(str::trim)
                    .is_none_or(str::is_empty)
                {
                    return Err(BifrostError::Config(
                        "thread_session grant requires a non-empty thread_scope_key".to_string(),
                    ));
                }
                let mut guard = self.thread_grants.write();
                guard.retain(|existing| {
                    !(existing.provider_id == grant.provider_id
                        && existing.requester_open_id == grant.requester_open_id
                        && existing.thread_scope_key == grant.thread_scope_key
                        && existing.risk_tier == grant.risk_tier
                        && existing.action_pattern == grant.action_pattern)
                });
                guard.push(grant.clone());
                Ok(grant)
            }
            OwnerGrantScope::Always => {
                let mut stored = grant;
                stored.thread_scope_key = None;
                let _lock = self.acquire_lock()?;
                let mut file_data = self.read_persisted_unlocked()?;
                file_data.grants.retain(|existing| {
                    !(existing.provider_id == stored.provider_id
                        && existing.requester_open_id == stored.requester_open_id
                        && existing.risk_tier == stored.risk_tier
                        && existing.action_pattern == stored.action_pattern)
                });
                file_data.grants.push(stored.clone());
                self.write_persisted_unlocked(&file_data)?;
                Ok(stored)
            }
        }
    }

    /// List all active (`ThreadSession` + persisted `Always`) grants for a provider.
    pub fn list_for_provider(&self, provider_id: &str) -> Result<Vec<OwnerGrant>> {
        let mut grants = self
            .thread_grants
            .read()
            .iter()
            .filter(|g| g.provider_id == provider_id)
            .cloned()
            .collect::<Vec<_>>();
        let persisted = self.read_persisted()?;
        grants.extend(
            persisted
                .grants
                .into_iter()
                .filter(|g| g.provider_id == provider_id && g.risk_tier.allows_persistent_grant()),
        );
        grants.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| a.grant_id.cmp(&b.grant_id))
        });
        Ok(grants)
    }

    /// Check whether an active `ThreadSession` or `Always` grant authorizes this action.
    ///
    /// `CriticalSensitive` NEVER matches any persistent grant.
    pub fn find_matching_grant(
        &self,
        provider_id: &str,
        requester_open_id: &str,
        thread_scope_key: &str,
        risk_tier: RiskTier,
        action_pattern: &str,
    ) -> Option<OwnerGrant> {
        if !risk_tier.allows_persistent_grant() {
            return None;
        }
        {
            let guard = self.thread_grants.read();
            if let Some(found) = guard.iter().find(|grant| {
                grant.provider_id == provider_id
                    && grant.requester_open_id == requester_open_id
                    && grant.scope == OwnerGrantScope::ThreadSession
                    && grant.thread_scope_key.as_deref() == Some(thread_scope_key)
                    && grant.risk_tier == risk_tier
                    && grant_pattern_matches(&grant.action_pattern, action_pattern)
            }) {
                return Some(found.clone());
            }
        }
        match self.read_persisted() {
            Ok(file_data) => file_data.grants.into_iter().find(|grant| {
                grant.provider_id == provider_id
                    && grant.requester_open_id == requester_open_id
                    && grant.scope == OwnerGrantScope::Always
                    && grant.risk_tier == risk_tier
                    && grant.risk_tier.allows_persistent_grant()
                    && grant_pattern_matches(&grant.action_pattern, action_pattern)
            }),
            Err(error) => {
                warn!(
                    provider_id,
                    error = %error,
                    "failed to read persisted owner grants; failing closed"
                );
                None
            }
        }
    }

    /// Revoke a single grant immediately (either in-memory `ThreadSession` or persisted `Always`).
    pub fn revoke_grant(&self, provider_id: &str, grant_id: &str) -> Result<bool> {
        {
            let mut guard = self.thread_grants.write();
            let before = guard.len();
            guard.retain(|g| !(g.provider_id == provider_id && g.grant_id == grant_id));
            if guard.len() != before {
                return Ok(true);
            }
        }
        let _lock = self.acquire_lock()?;
        let mut file_data = self.read_persisted_unlocked()?;
        let before = file_data.grants.len();
        file_data
            .grants
            .retain(|g| !(g.provider_id == provider_id && g.grant_id == grant_id));
        if file_data.grants.len() != before {
            self.write_persisted_unlocked(&file_data)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Clear all `ThreadSession` and persisted `Always` grants for a provider.
    pub fn clear_provider_grants(&self, provider_id: &str) -> Result<usize> {
        let removed_thread = {
            let mut guard = self.thread_grants.write();
            let before = guard.len();
            guard.retain(|g| g.provider_id != provider_id);
            before.saturating_sub(guard.len())
        };
        let _lock = self.acquire_lock()?;
        let mut file_data = self.read_persisted_unlocked()?;
        let before = file_data.grants.len();
        file_data.grants.retain(|g| g.provider_id != provider_id);
        let removed_always = before.saturating_sub(file_data.grants.len());
        if removed_always > 0 {
            self.write_persisted_unlocked(&file_data)?;
        }
        Ok(removed_thread + removed_always)
    }

    fn acquire_lock(&self) -> Result<fs::File> {
        if let Some(parent) = self.lock_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&self.lock_path)?;
        file.lock_exclusive()?;
        Ok(file)
    }

    fn read_persisted(&self) -> Result<PersistedOwnerGrantsFile> {
        if !self.file_path.exists() {
            return Ok(PersistedOwnerGrantsFile::default());
        }
        let _lock = self.acquire_lock()?;
        self.read_persisted_unlocked()
    }

    fn read_persisted_unlocked(&self) -> Result<PersistedOwnerGrantsFile> {
        if !self.file_path.exists() {
            return Ok(PersistedOwnerGrantsFile::default());
        }
        let raw = fs::read_to_string(&self.file_path)?;
        if raw.trim().is_empty() {
            return Ok(PersistedOwnerGrantsFile::default());
        }
        serde_json::from_str(&raw).map_err(|error| {
            BifrostError::Config(format!("parse owner grants store failed: {error}"))
        })
    }

    fn write_persisted_unlocked(&self, data: &PersistedOwnerGrantsFile) -> Result<()> {
        if let Some(parent) = self.file_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp_path = self
            .file_path
            .with_extension(format!("json.tmp.{}", uuid::Uuid::new_v4().simple()));
        let serialized = serde_json::to_string_pretty(data).map_err(|error| {
            BifrostError::Config(format!("serialize owner grants store failed: {error}"))
        })?;
        let mut tmp = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp_path)?;
        tmp.write_all(serialized.as_bytes())?;
        tmp.sync_all()?;
        drop(tmp);
        fs::rename(&tmp_path, &self.file_path)?;
        Ok(())
    }
}

fn grant_pattern_matches(grant_pattern: &str, action_pattern: &str) -> bool {
    if grant_pattern == "*" || grant_pattern == action_pattern {
        return true;
    }
    if let Some(prefix) = grant_pattern.strip_suffix('/') {
        return action_pattern == prefix || action_pattern.starts_with(grant_pattern);
    }
    false
}
