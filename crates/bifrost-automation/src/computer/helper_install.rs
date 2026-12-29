//! Only replace the managed copy. Never edit or re-sign the user's installed desktop app.
use std::path::Path;
use std::time::Duration;

use super::helper_protocol::{
    cua_helper_endpoint_path, install_cua_helper_app_in, launch_cua_helper_app_at,
    managed_cua_helper_app_path, open_cua_helper_permission_settings,
    probe_cua_helper_status_with_path, CuaHelperClient, CuaHelperStatus, CUA_HELPER_APP_NAME,
};
use crate::config::{AutomationError, Result};
use crate::permissions::{require_permission_settings_url, PermissionState};

pub(super) fn stop_previous(data_dir: &Path) -> Result<()> {
    let Some(client) = CuaHelperClient::connect(data_dir) else {
        return Ok(());
    };
    client.shutdown()?;
    wait_for_exit(data_dir, Duration::from_secs(5))
}

fn wait_for_exit(data_dir: &Path, timeout: Duration) -> Result<()> {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if !cua_helper_endpoint_path(data_dir).exists() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(AutomationError::ComputerUse(
        "Previous helper did not exit. Quit Bifrost Computer Use.app and retry.".into(),
    ))
}

pub(super) fn replace(data_dir: &Path, exe: &Path, launch: bool) -> Result<CuaHelperStatus> {
    let dest = managed_cua_helper_app_path(data_dir);
    replace_with(data_dir, exe, || {
        if launch {
            launch_cua_helper_app_at(data_dir, dest.clone())
        } else {
            Ok(probe_cua_helper_status_with_path(
                data_dir,
                Some(dest.clone()),
            ))
        }
    })
}

fn replace_with(
    data_dir: &Path,
    exe: &Path,
    finish: impl FnOnce() -> Result<CuaHelperStatus>,
) -> Result<CuaHelperStatus> {
    let dir = data_dir.join("helpers");
    std::fs::create_dir_all(&dir)?;
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(".install.lock"))?;
    lock.try_lock().map_err(|_| {
        AutomationError::ComputerUse("Helper installation already in progress".into())
    })?;

    let stage = tempfile::tempdir_in(&dir)?;
    install_cua_helper_app_in(data_dir, exe, Some(stage.path()), false)?;
    let dest = dir.join(CUA_HELPER_APP_NAME);
    let backup = stage.path().join("previous");
    stop_previous(data_dir)?;
    if dest.exists() {
        std::fs::rename(&dest, &backup)?;
    }
    let result = std::fs::rename(stage.path().join(CUA_HELPER_APP_NAME), &dest)
        .map_err(AutomationError::from)
        .and_then(|()| finish());
    if result.is_err() && backup.exists() {
        // Keep the backup even if recovery itself encounters a filesystem error.
        let restore = || -> std::io::Result<()> {
            if dest.exists() {
                std::fs::rename(&dest, stage.path().join("failed"))?;
            }
            std::fs::rename(&backup, &dest)
        };
        if let Err(err) = restore() {
            let saved = stage.keep();
            return Err(AutomationError::ComputerUse(format!(
                "Failed to restore helper: {err}. Backup in {}",
                saved.display()
            )));
        }
    }
    result
}

fn granted(status: &CuaHelperStatus, id: &str) -> bool {
    status.running
        && match id {
            "accessibility" => status.accessibility_trusted,
            "screen_recording" => status.screen_recording_granted,
            "automation" => status.automation_permission == PermissionState::Granted,
            _ => false,
        }
}

fn prepare_authorization(
    live: &CuaHelperStatus,
    id: &str,
    reinstall: impl FnOnce() -> Result<CuaHelperStatus>,
) -> Result<bool> {
    if !live.running {
        return Err(AutomationError::NotFound(
            "Launch Bifrost Computer Use.app first".into(),
        ));
    }
    if granted(live, id) {
        return Ok(false);
    }
    let protocol_compatible = live
        .protocol_version
        .is_some_and(|v| v >= live.required_protocol_version)
        && !live.upgrade_required;
    if protocol_compatible {
        // Never overwrite or re-sign a running protocol-compatible helper while authorizing a
        // missing permission, or macOS will invalidate all already-granted TCC entries for its CDHash.
        return Ok(true);
    }
    let fresh = reinstall()?;
    Ok(!granted(&fresh, id))
}

pub(crate) fn authorize(data_dir: &Path, id: &str) -> Result<String> {
    let url = require_permission_settings_url(id)?;
    if cfg!(target_os = "macos")
        && std::env::var("BIFROST_AUTOMATION_DRY_RUN_OPEN").as_deref() != Ok("1")
    {
        let live = super::helper_protocol::probe_cua_helper_status(data_dir);
        let needs_consent = prepare_authorization(&live, id, || {
            replace(data_dir, &std::env::current_exe()?, true)
        })?;
        if !needs_consent {
            #[cfg(target_os = "macos")]
            crate::permissions::open_macos_settings_url(url)?;
            return Ok(url.to_string());
        }
    }
    open_cua_helper_permission_settings(data_dir, id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer::helper_protocol::CUA_HELPER_EXECUTABLE_NAME;

    #[test]
    fn staged_reinstall_removes_old_resources_and_preserves_working_copy_on_error() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let exe = data.join("bifrost");
        #[cfg(target_os = "macos")]
        std::fs::copy("/usr/bin/true", &exe).unwrap();
        #[cfg(not(target_os = "macos"))]
        std::fs::write(&exe, b"test executable").unwrap();
        let first = replace(data, &exe, false).unwrap();
        let bundle = Path::new(&first.app_path);
        assert_eq!(bundle, data.join("helpers").join(CUA_HELPER_APP_NAME));
        let stale = bundle.join("Contents/Resources/obsolete");
        std::fs::write(&stale, "old").unwrap();
        assert!(replace(data, &data.join("missing"), false).is_err());
        assert!(stale.exists());
        let failed = replace_with(data, &exe, || {
            Err(AutomationError::ComputerUse("launch failed".into()))
        });
        assert!(failed.is_err());
        assert!(stale.exists(), "failed launch must roll back");
        let lock = std::fs::File::options()
            .write(true)
            .open(data.join("helpers/.install.lock"))
            .unwrap();
        lock.try_lock().unwrap();
        assert!(replace(data, &exe, true)
            .unwrap_err()
            .to_string()
            .contains("already in progress"));
        drop(lock);
        let second =
            super::super::helper_protocol::reinstall_and_launch_cua_helper(data, &exe).unwrap();
        assert_eq!(second.app_path, first.app_path);
        assert!(bundle
            .join("Contents/MacOS")
            .join(CUA_HELPER_EXECUTABLE_NAME)
            .is_file());
        assert!(!stale.exists());
        assert!(bundle.join("Contents/Resources/bifrost.icns").is_file());
    }

    #[test]
    fn failed_restore_preserves_the_backup_and_reports_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let exe = data.join("bifrost");
        #[cfg(target_os = "macos")]
        std::fs::copy("/usr/bin/true", &exe).unwrap();
        #[cfg(not(target_os = "macos"))]
        std::fs::write(&exe, b"test executable").unwrap();
        let helpers = data.join("helpers");
        let original = helpers.join(CUA_HELPER_APP_NAME);
        std::fs::create_dir_all(&original).unwrap();
        std::fs::write(original.join("old"), b"original").unwrap();
        let mut backup = None;
        let error = replace_with(data, &exe, || {
            let stage = std::fs::read_dir(&helpers)
                .unwrap()
                .map(|e| e.unwrap().path())
                .find(|p| p.join("previous/old").exists())
                .unwrap();
            // A non-empty directory blocks replacement on both Windows and Unix.
            let blocker = stage.join("failed");
            std::fs::create_dir(&blocker).unwrap();
            std::fs::write(blocker.join("occupied"), b"blocked").unwrap();
            backup = Some(stage);
            Err(AutomationError::ComputerUse("launch failed".into()))
        })
        .unwrap_err();
        let message = error.to_string();
        let (_, reported) = message
            .rsplit_once(". Backup in ")
            .unwrap_or_else(|| panic!("{message}"));
        let path = Path::new(reported);
        assert_eq!(
            path.canonicalize().unwrap(),
            backup.unwrap().canonicalize().unwrap()
        );
        assert_eq!(
            std::fs::read(path.join("previous/old")).unwrap(),
            b"original"
        );
    }

    #[test]
    fn stale_endpoint_cannot_be_used_as_a_new_launch() {
        let dir = tempfile::tempdir().unwrap();
        let path = cua_helper_endpoint_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"stale").unwrap();
        let error = wait_for_exit(dir.path(), Duration::from_millis(1)).unwrap_err();
        assert!(error.to_string().contains("did not exit"));
        assert!(path.exists());
    }

    #[test]
    fn authorization_reuses_compatible_running_helper_and_only_reinstalls_when_protocol_lags() {
        let dir = tempfile::tempdir().unwrap();
        let mut live = super::super::helper_protocol::probe_cua_helper_status(dir.path());
        live.accessibility_trusted = true;
        assert!(!granted(&live, "accessibility"));
        live.running = true;
        live.protocol_version = Some(live.required_protocol_version);
        live.upgrade_required = false;
        assert!(granted(&live, "accessibility"));
        assert!(!granted(&live, "screen_recording"));
        live.automation_permission = PermissionState::Granted;
        assert!(granted(&live, "automation"));
        // Already granted -> no reinstall, no consent prompt.
        assert!(!prepare_authorization(&live, "accessibility", || unreachable!()).unwrap());
        // Missing permission on a protocol-compatible running helper -> NEVER reinstall (must
        // preserve already-granted Accessibility/Automation TCC entries bound to CDHash).
        assert!(prepare_authorization(&live, "screen_recording", || unreachable!()).unwrap());

        // Legacy protocol-incompatible running helper -> reinstalls and rechecks permission.
        let mut legacy = live.clone();
        legacy.protocol_version = Some(live.required_protocol_version.saturating_sub(1));
        legacy.upgrade_required = true;
        let mut fresh = live.clone();
        fresh.screen_recording_granted = true;
        assert!(!prepare_authorization(&legacy, "screen_recording", || Ok(fresh)).unwrap());
        assert!(prepare_authorization(&legacy, "screen_recording", || Ok(legacy.clone())).unwrap());

        assert!(!granted(&live, "unknown"));
        live.running = false;
        assert!(prepare_authorization(&live, "accessibility", || unreachable!()).is_err());
    }
}
