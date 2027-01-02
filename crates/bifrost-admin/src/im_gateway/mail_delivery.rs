//! Durable notification intent, stored alongside the inbox. A lease is never
//! evidence that a provider accepted a message.
use super::types::ImProviderConfig;

use serde_json::json;
use std::path::Path;

pub(crate) fn digest(v: serde_json::Value) -> String {
    blake3::hash(v.to_string().as_bytes()).to_hex().to_string()
}

pub(crate) fn binding(
    dir: &Path,
    cfg: &ImProviderConfig,
    session: &str,
    workspace: &str,
) -> Option<String> {
    if !cfg.enabled || !cfg.is_manager_mode() {
        return None;
    }
    let path = super::manager_workspace::resolve_manager_workspace_path(dir, cfg).0;
    let ws = super::peer_registry::normalize_workspace_dir(&path);
    if ws != workspace {
        return None;
    }
    let epoch = (
        super::session_state::mailbox_epoch(session, &cfg.id, &ws)?,
        super::ImProviderStore::mailbox_epochs(dir, &cfg.id)
            .map(|(_, ws)| ws)
            .unwrap_or_default(),
    );
    #[cfg(unix)]
    let entity = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(&path).ok().map(|m| (m.dev(), m.ino()))
    };
    #[cfg(not(unix))]
    let entity = std::fs::canonicalize(&path).ok();
    let account = super::weixin::WeixinProvider::binding(cfg, session);
    Some(digest(json!([
        cfg.id,
        cfg.provider_type,
        cfg.app_id,
        cfg.owner_open_id,
        cfg.created_at,
        account,
        ws,
        entity,
        session,
        epoch
    ])))
}

#[derive(Debug, Clone)]
pub(crate) struct Lease {
    pub id: String,
    pub token: String,
    pub attempts: u32,
    pub session: String,
    pub cancelled: std::sync::Arc<tokio::sync::Notify>,
}

pub(in crate::im_gateway) mod sqlite;
#[cfg(test)]
pub(crate) use sqlite::init;
