use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct PersistedDownloadDirs {
    #[serde(default)]
    pub(crate) default_dir: Option<String>,
    #[serde(default)]
    pub(crate) tabs: HashMap<String, String>,
}

pub(crate) fn download_dir_state_path(data_dir: &Path) -> PathBuf {
    data_dir.join("run").join("browser-download-dir.json")
}

pub(crate) fn load_persisted_download_dirs(data_dir: &Path) -> PersistedDownloadDirs {
    let path = download_dir_state_path(data_dir);
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<PersistedDownloadDirs>(&raw).ok())
        .unwrap_or_default()
}

pub(crate) fn save_persisted_download_dir(data_dir: &Path, tab_id: &str, download_dir: &str) {
    let mut state = load_persisted_download_dirs(data_dir);
    state.default_dir = Some(download_dir.to_string());
    state
        .tabs
        .insert(tab_id.to_string(), download_dir.to_string());
    let path = download_dir_state_path(data_dir);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(raw) = serde_json::to_string_pretty(&state) {
        let _ = std::fs::write(&path, raw);
    }
}

pub(crate) fn remove_persisted_tab_download_dir(data_dir: &Path, tab_id: &str) {
    let path = download_dir_state_path(data_dir);
    if !path.exists() {
        return;
    }
    let mut state = load_persisted_download_dirs(data_dir);
    if state.tabs.remove(tab_id).is_some() {
        if let Ok(raw) = serde_json::to_string_pretty(&state) {
            let _ = std::fs::write(&path, raw);
        }
    }
}

impl crate::browser::BrowserService {
    pub(crate) fn resolve_persisted_download_dir(
        &self,
        data_dir: &Path,
        tab_id: &str,
    ) -> Option<String> {
        if let Some(dir) = self.configured_download_dirs.read().get(tab_id).cloned() {
            return Some(dir);
        }
        let persisted = load_persisted_download_dirs(data_dir);
        persisted
            .tabs
            .get(tab_id)
            .cloned()
            .or(persisted.default_dir)
    }
}
