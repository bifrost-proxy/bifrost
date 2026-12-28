use super::*;
use bifrost_storage::remote_dir::RemoteDir;

pub(super) fn controller_dir() -> bifrost_core::Result<PathBuf> {
    Ok(RemoteDir::from_env()?.map_or_else(bifrost_storage::data_dir, |dir| dir.path().to_owned()))
}

pub(super) fn connections_path() -> bifrost_core::Result<PathBuf> {
    Ok(controller_dir()?.join(CONNECTIONS_FILE))
}

pub(super) fn lock_controller() -> bifrost_core::Result<Option<std::fs::File>> {
    RemoteDir::from_env()?.map(|dir| dir.lock()).transpose()
}

pub(super) fn load_or_create_caller_identity() -> bifrost_core::Result<CallerPopIdentity> {
    let guard = lock_controller()?;
    let dir = controller_dir()?;
    let identity = dir.join(CALLER_IDENTITY_FILE);
    let key = dir.join("remote-device.key");
    if guard.is_some() && !key.try_exists()? && identity.try_exists()? {
        return Err(BifrostError::Config(
            "missing remote-device.key in BIFROST_REMOTE_DIR".into(),
        ));
    }
    load_or_create_caller_identity_at(&identity, &key)
}

// A refresh or revoke can finish after another host re-paired the same target.
// Only modify the exact version that was used for the network operation.
fn replace_if_current(
    latest: &mut [LocalConnection],
    old: &LocalConnection,
    new: &LocalConnection,
) -> bool {
    if let Some(row) = latest.iter_mut().find(|row| **row == *old) {
        *row = new.clone();
        return true;
    }
    false
}

pub(super) fn remove_saved_connections(removed: &[&LocalConnection]) -> bifrost_core::Result<bool> {
    let _guard = lock_controller()?;
    let mut latest = load_connections()?;
    let before = latest.len();
    latest.retain(|row| !removed.contains(&row));
    if before == latest.len() {
        return Ok(false);
    }
    save_connections(&latest)?;
    Ok(true)
}

pub(super) fn load_connections() -> bifrost_core::Result<Vec<LocalConnection>> {
    let path = connections_path()?;
    if !path.try_exists()? {
        return Ok(Vec::new());
    }
    let content = std::fs::read_to_string(&path).map_err(|e| {
        BifrostError::Io(std::io::Error::other(format!(
            "read {}: {e}",
            path.display()
        )))
    })?;
    let file: ConnectionsFile = serde_json::from_str(&content)
        .map_err(|e| BifrostError::Config(format!("parse {}: {e}", path.display())))?;
    Ok(file.connections)
}

pub(super) fn save_connections(connections: &[LocalConnection]) -> bifrost_core::Result<()> {
    let path = connections_path()?;
    let file = ConnectionsFile {
        version: 2,
        connections: connections.to_vec(),
    };
    let content = serde_json::to_string_pretty(&file)
        .map_err(|e| BifrostError::Config(format!("serialize connections: {e}")))?;
    write_private_file_atomic(&path, content.as_bytes())
}

pub(super) fn persist_connection_if_changed(
    connections: &mut [LocalConnection],
    conn: &LocalConnection,
) -> bifrost_core::Result<bool> {
    let Some(existing) = connections.iter_mut().find(|existing| {
        existing.client_instance_id == conn.client_instance_id
            && existing.relay_url == conn.relay_url
    }) else {
        return Ok(false);
    };
    if *existing == *conn {
        return Ok(false);
    }
    if let Some(dir) = RemoteDir::from_env()? {
        let _guard = dir.lock()?;
        let mut latest = load_connections()?;
        if !replace_if_current(&mut latest, existing, conn) {
            return Ok(false);
        }
        save_connections(&latest)?;
        *existing = conn.clone();
    } else {
        *existing = conn.clone();
        save_connections(connections)?;
    }
    Ok(true)
}
