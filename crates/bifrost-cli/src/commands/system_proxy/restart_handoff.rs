//! Restart admission and abort share lifecycle cleanup's runtime/generation fence.
//! Neither a matching endpoint nor the persisted CLI boolean establishes ownership.
use super::*;
use bifrost_core::system_proxy_launchd::RestartHandoffReceipt;
use bifrost_core::{BifrostError, Result, SystemProxyManager};
use std::cell::OnceCell;
use std::path::{Path, PathBuf};

mod admission;
mod stop;
#[cfg(target_os = "macos")]
pub(in crate::commands) use admission::RestartAdmission;

pub(in crate::commands) struct RestartHandoff {
    directory: PathBuf,
    fence: RuntimeCleanupFence,
    reservation: OnceCell<RestartHandoffReceipt>,
}

fn generation(directory: &Path) -> Result<Option<String>> {
    Ok(SystemProxyManager::new(directory.into())
        .read_managed_ownership()?
        .map(|lease| lease.generation))
}

impl RestartHandoff {
    pub(in crate::commands) fn capture(
        directory: PathBuf,
        runtime: Option<&RuntimeInfo>,
    ) -> Result<Self> {
        let fence = RuntimeCleanupFence {
            runtime: runtime.cloned(),
            parent_pid: runtime.map(|r| r.pid),
            parent_started_at_ms: runtime.and_then(|r| r.started_at_ms),
            generation: generation(&directory)?,
        };
        Ok(Self {
            directory,
            fence,
            reservation: OnceCell::new(),
        })
    }

    fn same_owner(&self) -> Result<bool> {
        if let Some(current) = read_runtime_info_from_checked(&self.directory)? {
            if !self
                .fence
                .runtime
                .as_ref()
                .is_some_and(|old| same_runtime_identity(old, &current))
            {
                return Ok(false);
            }
        }
        match std::fs::read_to_string(self.directory.join("bifrost.pid")) {
            Ok(pid) => {
                let Ok(pid) = pid.trim().parse::<u32>() else {
                    return Ok(false);
                };
                if self.fence.parent_pid != Some(pid) {
                    return Ok(false);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        Ok(generation(&self.directory)? == self.fence.generation)
    }

    pub(in crate::commands) fn reserve(&self, directory: &Path, pid: u32) -> Result<()> {
        // Discovery without a runtime marker needs stronger evidence than
        // ordinary status: the same-directory Admin probe and the OS listener
        // must still name this process, with a stable kernel start timestamp.
        if let Some(old) = self
            .fence
            .runtime
            .as_ref()
            .filter(|r| r.start_mode == crate::process::RuntimeStartMode::Unknown)
        {
            if crate::process::find_process_on_port(old.port)
                .is_none_or(|listener| listener.pid != pid)
                || crate::process::discover_bifrost_runtime(old.port)
                    .is_none_or(|live| live.pid != pid || live.started_at_ms != old.started_at_ms)
            {
                return Err(BifrostError::Config(
                    "Restart could not verify discovered listener".into(),
                ));
            }
        }
        if directory != self.directory
            || self.fence.parent_pid != Some(pid)
            || !self.same_owner()?
            || self.fence.parent_started_at_ms.is_none()
            || bifrost_core::get_process_start_time_ms(pid) != self.fence.parent_started_at_ms
            || !matches!(
                parent_identity_status(Some(pid), self.fence.parent_started_at_ms),
                ProcessIdentityStatus::Alive
            )
        {
            return Err(BifrostError::Config(
                "Restart ownership changed before stop".into(),
            ));
        }
        self.reservation
            .set(RestartHandoffReceipt::reserve(directory)?)
            .map_err(|_| BifrostError::Config("Duplicate restart handoff".into()))
    }

    /// A confirmed crash still needs a receipt: an outstanding journal
    /// cannot be restored safely by an unreserved replacement.
    pub(in crate::commands) fn reserve_exited(&self, pid: u32) -> Result<()> {
        if self.fence.parent_pid != Some(pid)
            || self.fence.parent_started_at_ms.is_none()
            || self.reservation.get().is_some()
            || !self.can_launch()?
        {
            return Err(BifrostError::Config(
                "Unverified prior restart owner".into(),
            ));
        }
        self.reservation
            .set(RestartHandoffReceipt::reserve(&self.directory)?)
            .map_err(|_| BifrostError::Config("Duplicate restart handoff".into()))
    }

    pub(in crate::commands) fn can_launch(&self) -> Result<bool> {
        if !self.same_owner()? {
            return Ok(false);
        }
        if self.fence.parent_pid.is_some()
            && !matches!(
                parent_identity_status(self.fence.parent_pid, self.fence.parent_started_at_ms),
                ProcessIdentityStatus::Exited
            )
        {
            return Ok(false);
        }
        match self.reservation.get() {
            Some(receipt) => receipt.is_current(&self.directory),
            None => Ok(
                bifrost_core::read_system_proxy_shutdown_mode_checked(&self.directory)?.is_none(),
            ),
        }
    }

    pub(in crate::commands) fn abort(&self) -> Result<bool> {
        let Some(receipt) = self.reservation.get() else {
            return Ok(false);
        };
        if !self.same_owner()? || !receipt.is_current(&self.directory)? {
            return Ok(false);
        }
        let permitted = || {
            Ok(receipt.is_current(&self.directory)? && self.fence.dead_runtime(&self.directory)?)
        };
        if !permitted()? {
            // A failed stop must leave the still-live old process in control.
            if self.same_owner()? {
                receipt.consume(&self.directory)?;
            }
            return Ok(false);
        }
        if let Some(lease) =
            SystemProxyManager::new(self.directory.clone()).read_managed_ownership()?
        {
            if !self.fence.runtime.as_ref().is_some_and(|r| {
                lease
                    .target
                    .target_matches(runtime_system_proxy_host(r.host.as_deref()), r.port)
            }) {
                return Ok(false);
            }
        }
        // Recheck on every retry under the OS-proxy/CLI lock, with no
        // marker lock held while acquiring either. A later stop always wins.
        cleanup_after_exit_guarded(&self.directory, &self.fence, permitted)?;
        receipt.consume(&self.directory)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::RuntimeStartMode;

    fn current() -> RuntimeInfo {
        RuntimeInfo::new(
            std::process::id(),
            18285,
            None,
            Some("127.0.0.1".into()),
            RuntimeStartMode::Daemon,
        )
    }

    #[test]
    fn old_worker_cannot_consume_replacement_or_newer_marker() {
        let directory = tempfile::tempdir().unwrap();
        let dir = directory.path();
        let old = current();
        let handoff = RestartHandoff::capture(dir.into(), Some(&old)).unwrap();
        assert!(handoff.reserve(dir, old.pid + 1).is_err());
        handoff.reserve(dir, old.pid).unwrap();
        assert!(!handoff.can_launch().unwrap());
        let file = dir.join("runtime.json");
        std::fs::write(&file, serde_json::to_vec(&old).unwrap()).unwrap();
        assert!(handoff.same_owner().unwrap());
        let mut replacement = old.clone();
        replacement.started_at_ms = Some(old.started_at_ms.unwrap_or_default() + 1);
        std::fs::write(&file, serde_json::to_vec(&replacement).unwrap()).unwrap();
        assert!(!handoff.abort().unwrap());
        assert!(handoff.reservation.get().unwrap().is_current(dir).unwrap());
        std::fs::remove_file(file).unwrap();
        let pidfile = dir.join("bifrost.pid");
        for pid in ["corrupt".to_string(), (old.pid + 1).to_string()] {
            std::fs::write(&pidfile, pid).unwrap();
            assert!(!handoff.abort().unwrap());
        }
        std::fs::write(&pidfile, old.pid.to_string()).unwrap();
        assert!(handoff.same_owner().unwrap());
        bifrost_core::write_system_proxy_shutdown_mode(
            dir,
            bifrost_core::SystemProxyShutdownMode::PreserveForRestart,
        )
        .unwrap();
        assert!(!handoff.abort().unwrap());
        assert!(bifrost_core::read_system_proxy_shutdown_mode_checked(dir)
            .unwrap()
            .is_some());
    }

    #[test]
    fn changed_generation_never_consumes_the_pending_restart() {
        let directory = tempfile::tempdir().unwrap();
        let dir = directory.path();
        let old = current();
        let mut handoff = RestartHandoff::capture(dir.into(), Some(&old)).unwrap();
        handoff.reserve(dir, old.pid).unwrap();
        handoff.fence.generation = Some("retired".into());
        assert!(!handoff.can_launch().unwrap());
        assert!(!handoff.abort().unwrap());
        assert!(handoff.reservation.get().unwrap().is_current(dir).unwrap());
    }

    #[test]
    fn failed_stop_releases_only_its_own_marker_and_never_cleans_live_runtime() {
        let directory = tempfile::tempdir().unwrap();
        let dir = directory.path();
        let old = current();
        let handoff = RestartHandoff::capture(dir.into(), Some(&old)).unwrap();
        assert!(!handoff.abort().unwrap());
        handoff.reserve(dir, old.pid).unwrap();
        assert!(!handoff.abort().unwrap());
        assert!(bifrost_core::read_system_proxy_shutdown_mode_checked(dir)
            .unwrap()
            .is_none());
        let no_daemon = RestartHandoff::capture(dir.into(), None).unwrap();
        assert!(no_daemon.can_launch().unwrap());
        bifrost_core::write_system_proxy_shutdown_mode(
            dir,
            bifrost_core::SystemProxyShutdownMode::ForegroundCleanup,
        )
        .unwrap();
        assert!(!no_daemon.can_launch().unwrap());
        assert!(no_daemon.reserve(dir, old.pid).is_err());
    }

    #[test]
    fn marker_must_survive_stop_and_replacement_must_not_appear() {
        let directory = tempfile::tempdir().unwrap();
        let dir = directory.path();
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("20")
            .spawn()
            .unwrap();
        let mut old = current();
        old.pid = child.id();
        old.started_at_ms = bifrost_core::get_process_start_time_ms(old.pid);
        let handoff = RestartHandoff::capture(dir.into(), Some(&old)).unwrap();
        assert!(handoff.reserve_exited(old.pid).is_err());
        handoff.reserve(dir, old.pid).unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(handoff.can_launch().unwrap());
        assert!(handoff.reservation.get().unwrap().consume(dir).unwrap());
        let handoff = RestartHandoff::capture(dir.into(), Some(&old)).unwrap();
        assert!(handoff.reserve_exited(old.pid + 1).is_err());
        handoff.reserve_exited(old.pid).unwrap();
        assert!(handoff.can_launch().unwrap());
        assert!(handoff.reserve_exited(old.pid).is_err());
        std::fs::write(dir.join("bifrost.pid"), std::process::id().to_string()).unwrap();
        assert!(!handoff.can_launch().unwrap());
        assert!(!handoff.abort().unwrap());
        assert!(handoff.reservation.get().unwrap().is_current(dir).unwrap());
        std::fs::remove_file(dir.join("bifrost.pid")).unwrap();
        let mode = bifrost_core::SystemProxyShutdownMode::BackgroundCleanup;
        bifrost_core::write_system_proxy_shutdown_mode(dir, mode).unwrap();
        assert!(!handoff.abort().unwrap());
        assert_eq!(
            bifrost_core::read_system_proxy_shutdown_mode_checked(dir).unwrap(),
            Some(mode)
        );
    }
}
