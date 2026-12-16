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
    if let Err(error) = recovery {
        eprintln!("Failed to recover system proxy from previous crash: {error}");
        tracing::warn!(
            error = %error,
            data_dir = %bifrost_dir.display(),
            "[SYSTEM_PROXY] Failed to recover system proxy before startup"
        );
    }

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
