use std::path::PathBuf;
use std::sync::Arc;

use bifrost_automation::{AutomationManager, SharedAutomationManager};
use parking_lot::Mutex;

const MAX_CACHED_MANAGERS: usize = 16;

static SHARED_AUTOMATION: Mutex<Vec<(PathBuf, SharedAutomationManager)>> = Mutex::new(Vec::new());

/// Returns a process-shared [`AutomationManager`] synchronized with the active
/// `bifrost_storage::data_dir()`.
pub fn shared_automation_manager(proxy_port: Option<u16>) -> SharedAutomationManager {
    shared_automation_manager_for_dir(bifrost_storage::data_dir(), proxy_port)
}

pub fn shared_automation_manager_for_dir(
    dir: PathBuf,
    proxy_port: Option<u16>,
) -> SharedAutomationManager {
    let mut guard = SHARED_AUTOMATION.lock();
    if let Some((_, manager)) = guard.iter().find(|(cached_dir, _)| *cached_dir == dir) {
        return manager.clone();
    }
    let manager = Arc::new(AutomationManager::new(dir.clone(), proxy_port));
    manager.retain_cua_helper();
    if guard.len() >= MAX_CACHED_MANAGERS {
        guard.remove(0);
    }
    guard.push((dir, manager.clone()));
    manager
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_automation_manager_caches_per_dir_and_bounds_capacity() {
        let base = tempfile::tempdir().unwrap();
        let dir_a = base.path().join("a");
        let dir_b = base.path().join("b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();

        let m1 = shared_automation_manager_for_dir(dir_a.clone(), Some(18990));
        let m2 = shared_automation_manager_for_dir(dir_a.clone(), Some(18990));
        let m3 = shared_automation_manager_for_dir(dir_b, Some(18991));
        assert!(Arc::ptr_eq(&m1, &m2));
        assert!(!Arc::ptr_eq(&m1, &m3));

        for idx in 0..=MAX_CACHED_MANAGERS {
            let d = base.path().join(format!("evict-{idx}"));
            std::fs::create_dir_all(&d).unwrap();
            let _ = shared_automation_manager_for_dir(d, None);
        }
        assert!(SHARED_AUTOMATION.lock().len() <= MAX_CACHED_MANAGERS);

        let _global = shared_automation_manager(None);
    }
}
