//! Startup and adoption checks. A scheduled restart must prove its exact
//! handoff; old manual start and lifecycle recovery retain their prior rules.

use std::path::Path;

pub(super) fn recover_proxy_state_before_start(bifrost_dir: &Path) -> bifrost_core::Result<()> {
    tracing::info!(
        target: "bifrost_cli::startup",
        data_dir = %bifrost_dir.display(),
        "checking for stale system proxy state before startup"
    );
    #[cfg(target_os = "macos")]
    let recovery = match crate::commands::system_proxy::RestartAdmission::current()? {
        Some(expected) => {
            expected.recover_if_owned(bifrost_dir)?;
            Ok(())
        }
        None => bifrost_core::SystemProxyManager::recover_from_crash(bifrost_dir),
    };
    #[cfg(not(target_os = "macos"))]
    let recovery = bifrost_core::SystemProxyManager::recover_from_crash(bifrost_dir);
    log_startup_system_proxy_recovery_result(bifrost_dir, recovery, || {
        bifrost_core::SystemProxyManager::new(bifrost_dir.to_path_buf()).read_managed_ownership()
    });

    verify_restart_admission(bifrost_dir, false)?;
    if let Err(error) = bifrost_core::ShellProxyManager::recover_from_crash(bifrost_dir) {
        eprintln!("Failed to recover CLI proxy from previous crash: {error}");
        tracing::warn!(
            error = %error,
            data_dir = %bifrost_dir.display(),
            "Failed to recover CLI proxy before startup"
        );
    }
    Ok(())
}

fn log_startup_system_proxy_recovery_result<F>(
    bifrost_dir: &Path,
    recovery: bifrost_core::Result<()>,
    read_ownership: F,
) -> bool
where
    F: FnOnce() -> bifrost_core::Result<Option<bifrost_core::ManagedSystemProxyOwnership>>,
{
    match recovery {
        Ok(()) => true,
        Err(error)
            if error.is_incomplete_system_proxy_restore()
                && matches!(read_ownership(), Ok(None)) =>
        {
            eprintln!(
                "Warning: System proxy routing disabled with incomplete dormant endpoint restoration before startup: {error}"
            );
            tracing::warn!(
                error = %error,
                data_dir = %bifrost_dir.display(),
                "[SYSTEM_PROXY] System proxy routing disabled and stale lease retired with incomplete dormant endpoint restoration before startup"
            );
            true
        }
        Err(error) => {
            eprintln!("Failed to recover system proxy from previous crash: {error}");
            tracing::warn!(
                error = %error,
                data_dir = %bifrost_dir.display(),
                "[SYSTEM_PROXY] Failed to recover system proxy before startup"
            );
            false
        }
    }
}

pub(super) fn finish_restart_handoff(dir: &Path) -> bifrost_core::Result<()> {
    #[cfg(target_os = "macos")]
    if let Some(expected) = crate::commands::system_proxy::RestartAdmission::current()? {
        return expected.finish(dir);
    }
    let _ = bifrost_core::system_proxy_launchd::consume_system_proxy_shutdown_mode_if(
        dir,
        bifrost_core::SystemProxyShutdownMode::PreserveForRestart,
    );
    Ok(())
}

pub(super) fn verify_restart_admission(
    dir: &Path,
    before_recovery: bool,
) -> bifrost_core::Result<bool> {
    #[cfg(target_os = "macos")]
    if let Some(expected) = crate::commands::system_proxy::RestartAdmission::current()? {
        expected.ensure(dir, before_recovery)?;
        return Ok(true);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (dir, before_recovery);
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_recovery_logging_treats_retired_incomplete_restore_as_warning() {
        let dir = Path::new("/tmp/bifrost-startup-recovery-test");
        assert!(log_startup_system_proxy_recovery_result(
            dir,
            Ok(()),
            || panic!("ownership must not be queried on Ok"),
        ));

        let incomplete = || {
            Err(bifrost_core::BifrostError::Config(
                "IncompleteRestore: owned empty/zero dormant proxy fields are disabled".into(),
            ))
        };
        assert!(log_startup_system_proxy_recovery_result(
            dir,
            incomplete(),
            || Ok(None),
        ));
        assert!(!log_startup_system_proxy_recovery_result(
            dir,
            incomplete(),
            || Err(bifrost_core::BifrostError::Config(
                "lease unreadable".into()
            )),
        ));
        assert!(!log_startup_system_proxy_recovery_result(
            dir,
            Err(bifrost_core::BifrostError::Config(
                "RequiresAdmin: denied".into()
            )),
            || Ok(None),
        ));
    }
}
