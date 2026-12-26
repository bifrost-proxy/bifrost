use super::*;

impl UpgradeBehavior {
    pub(super) fn for_runtime_owner(mut self, runtime: Option<&RuntimeInfo>) -> Self {
        // Freeze ownership before installers or Desktop shutdown can replace the
        // shared runtime marker. A Desktop-owned core has exactly one restarter,
        // and when Desktop owns the live runtime, the desktop companion update
        // must succeed instead of silently leaving a split CLI/Desktop state.
        let cli_owned = cli_owns_runtime_restart(runtime);
        self.restart_proxy &= cli_owned;
        if !cli_owned && self.update_desktop_app {
            self.require_desktop_app_update = true;
        }
        self.expected_cli_port = self.expected_cli_port.or_else(|| {
            runtime
                .filter(|runtime| cli_owns_runtime_restart(Some(runtime)))
                .map(|runtime| runtime.port)
        });
        self
    }

    pub(super) fn background() -> Self {
        Self {
            restart_if_already_latest: true,
            update_desktop_app: true,
            require_desktop_app_update: true,
            restart_proxy: true,
            defer_restart_for_app_install: false,
            expected_cli_port: None,
        }
    }

    pub(super) fn interactive(skip_app: bool, skip_restart: bool) -> Self {
        Self {
            restart_if_already_latest: false,
            update_desktop_app: !skip_app,
            require_desktop_app_update: false,
            restart_proxy: !skip_restart,
            defer_restart_for_app_install: false,
            expected_cli_port: None,
        }
    }
}

pub(super) fn interactive_upgrade_behavior(skip_app: bool, skip_restart: bool) -> UpgradeBehavior {
    let mut behavior = UpgradeBehavior::interactive(skip_app, skip_restart);
    behavior.require_desktop_app_update = env_flag("BIFROST_WINDOWS_REQUIRE_DESKTOP_INTERNAL");
    env::remove_var("BIFROST_WINDOWS_REQUIRE_DESKTOP_INTERNAL");
    behavior.expected_cli_port = env::var("BIFROST_WINDOWS_EXPECTED_CLI_PORT_INTERNAL")
        .ok()
        .and_then(|port| port.parse::<u16>().ok())
        .filter(|port| *port != 0);
    env::remove_var("BIFROST_WINDOWS_EXPECTED_CLI_PORT_INTERNAL");
    behavior
}

pub(super) fn app_managed_upgrade_behavior() -> UpgradeBehavior {
    // `bifrost app upgrade` suppresses the recursive App companion only. It is
    // still the top-level CLI updater, so a CLI-owned running core must restart
    // onto the newly installed executable.
    let mut behavior = UpgradeBehavior::interactive(true, false);
    // The on-disk CLI can already be at the pinned target while a daemon still
    // serves the previous in-memory version. The App entrypoint must converge
    // that stale runtime just like the Admin background updater does.
    behavior.restart_if_already_latest = true;
    behavior
}

#[cfg(not(windows))]
pub(super) fn app_managed_deferred_upgrade_behavior() -> UpgradeBehavior {
    let mut behavior = app_managed_upgrade_behavior();
    behavior.defer_restart_for_app_install = true;
    behavior
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeferredAppManagedCliRestart {
    pub(super) restart_executable: PathBuf,
    pub(super) has_backup: bool,
    pub(super) should_restart_proxy: bool,
}

impl DeferredAppManagedCliRestart {
    #[cfg(all(test, unix))]
    pub(crate) fn new_for_test(
        restart_executable: PathBuf,
        has_backup: bool,
        should_restart_proxy: bool,
    ) -> Self {
        Self {
            restart_executable,
            has_backup,
            should_restart_proxy,
        }
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn has_backup_for_test(&self) -> bool {
        self.has_backup
    }

    pub(crate) fn commit_and_restart_proxy(self) -> Result<(), BifrostError> {
        self.commit_with(maybe_restart_running_proxy)
    }

    pub(crate) fn commit_with(
        self,
        restart_proxy: impl FnOnce(&Path) -> Result<(), BifrostError>,
    ) -> Result<(), BifrostError> {
        if self.has_backup {
            cleanup_binary_backup(&self.restart_executable);
        }
        if self.should_restart_proxy {
            restart_proxy(&self.restart_executable)?;
        }
        Ok(())
    }

    pub(crate) fn rollback_after_desktop_failure(self, desktop_reached_target: bool) {
        if !self.has_backup {
            return;
        }
        if desktop_reached_target {
            cleanup_binary_backup(&self.restart_executable);
        } else {
            restore_binary_backup_best_effort(&self.restart_executable);
        }
    }
}
