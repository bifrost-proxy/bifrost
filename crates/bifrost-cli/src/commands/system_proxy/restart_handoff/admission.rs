//! A second exec must prove it is continuing this exact handoff, not merely
//! any PreserveForRestart. argv[0] is not inherited by later launches. It is
//! a restriction, never authorization: the normal start checks still apply.
use super::*;
use std::ffi::OsStr;
use std::hash::{DefaultHasher, Hash, Hasher};

const CHILD: &str = "bifrost-restart-child:";

fn digest(value: impl Hash) -> u64 {
    // Same executable on both sides. This is an identity comparison, not a
    // secret; do not forward a host, bypass list or journal contents in argv.
    let mut state = DefaultHasher::new();
    value.hash(&mut state);
    state.finish()
}

fn runtime_identity(runtime: Option<&RuntimeInfo>) -> u64 {
    digest(runtime.map(|r| (r.pid, r.started_at_ms, &r.host, r.port)))
}

fn superseded() -> BifrostError {
    BifrostError::Config("Restart superseded before proxy adoption".into())
}

impl RestartHandoff {
    pub(in crate::commands) fn child_role(&self) -> String {
        let token = self
            .reservation
            .get()
            .map_or_else(|| "absent".into(), |r| r.token());
        format!(
            "{CHILD}{token}:{}:{}",
            runtime_identity(self.fence.runtime.as_ref()),
            digest(&self.fence.generation)
        )
    }
}

pub(in crate::commands) struct RestartAdmission {
    receipt: Option<RestartHandoffReceipt>,
    runtime: u64,
    generation: u64,
}

impl RestartAdmission {
    fn parse(name: &OsStr) -> Result<Option<Self>> {
        if !name.as_encoded_bytes().starts_with(CHILD.as_bytes()) {
            return Ok(None);
        }
        let mut fields = name.to_str().ok_or_else(superseded)?[CHILD.len()..].split(':');
        let receipt = match fields.next().ok_or_else(superseded)? {
            "absent" => None,
            token => Some(RestartHandoffReceipt::from_token(token)?),
        };
        let mut field = || {
            fields
                .next()
                .and_then(|v| v.parse::<u64>().ok())
                .ok_or_else(superseded)
        };
        let value = Self {
            receipt,
            runtime: field()?,
            generation: field()?,
        };
        if fields.next().is_some() {
            return Err(superseded());
        }
        Ok(Some(value))
    }

    #[cfg(target_os = "macos")]
    pub(in crate::commands) fn current() -> Result<Option<Self>> {
        Self::parse(&std::env::args_os().next().unwrap_or_default())
    }

    pub(in crate::commands) fn marker_matches(&self, dir: &Path) -> Result<bool> {
        match &self.receipt {
            Some(receipt) => receipt.is_current(dir),
            None => Ok(bifrost_core::read_system_proxy_shutdown_mode_checked(dir)?.is_none()),
        }
    }

    pub(in crate::commands) fn ensure(&self, dir: &Path, before_recovery: bool) -> Result<()> {
        if !self.marker_matches(dir)? {
            return Err(superseded());
        }
        self.ensure_owner(dir, before_recovery)
    }

    fn ensure_owner(&self, dir: &Path, before_recovery: bool) -> Result<()> {
        let runtime = read_runtime_info_from_checked(dir)?;
        let lease = generation(dir)?;
        if self.runtime != runtime_identity(runtime.as_ref())
            || ((before_recovery || lease.is_some()) && self.generation != digest(lease))
        {
            return Err(superseded());
        }
        match std::fs::read_to_string(dir.join("bifrost.pid")) {
            Ok(raw)
                if raw
                    .trim()
                    .parse::<u32>()
                    .ok()
                    .is_some_and(|pid| runtime.as_ref().is_some_and(|r| r.pid == pid)) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(superseded()),
        }
        if let Some(old) = runtime {
            if !matches!(
                inspect_process_identity(old.pid, old.started_at_ms),
                ProcessIdentityStatus::Exited
            ) {
                return Err(superseded());
            }
        }
        Ok(())
    }

    // Never infer ownership from an endpoint-only legacy record on a scheduled
    // start. Revalidate this exact receipt and runtime inside the proxy lock.
    pub(in crate::commands) fn recover_if_owned(&self, dir: &Path) -> Result<()> {
        self.ensure(dir, true)?;
        let Some(lease) = generation(dir)? else {
            return Ok(());
        };
        self.guarded_restore(dir, |held| {
            let mut manager = SystemProxyManager::new(dir.into());
            let result = manager.restore_managed_if_generation_guarded(&lease, || {
                self.ensure_owner(dir, true)?;
                held.is_current(dir)
            });
            manager.detach();
            result
        })
    }

    fn guarded_restore(
        &self,
        dir: &Path,
        restore: impl FnOnce(
            &RestartHandoffReceipt,
        ) -> Result<bifrost_core::GuardedSystemProxyTransition>,
    ) -> Result<()> {
        use bifrost_core::GuardedSystemProxyTransition::{AlreadyInState, Applied};
        self.receipt
            .as_ref()
            .ok_or_else(superseded)?
            .with_recovery_fence(dir, |held| {
                if !matches!(restore(held)?, Applied | AlreadyInState) || generation(dir)?.is_some()
                {
                    return Err(superseded());
                }
                Ok(())
            })
    }

    pub(in crate::commands) fn finish(&self, dir: &Path) -> Result<()> {
        let current = match &self.receipt {
            Some(receipt) => receipt.consume(dir)?,
            None => self.marker_matches(dir)?,
        };
        current.then_some(()).ok_or_else(superseded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_or_unconfirmed_restore_cannot_admit_child_or_dispatch_again() {
        use bifrost_core::GuardedSystemProxyTransition::*;
        for outcome in [
            Ok(Applied),
            Ok(AlreadyInState),
            Ok(NotManaged),
            Ok(OwnershipChanged),
            Err(BifrostError::Config("readback denied".into())),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path();
            let handoff = RestartHandoff::capture(dir.into(), None).unwrap();
            assert!(handoff
                .reservation
                .set(RestartHandoffReceipt::reserve(dir).unwrap())
                .is_ok());
            let child = RestartAdmission::parse(OsStr::new(&handoff.child_role()))
                .unwrap()
                .unwrap();
            let confirmed = matches!(outcome, Ok(Applied | AlreadyInState));
            let result = child.guarded_restore(dir, |held| {
                assert!(held.is_current(dir)?);
                assert!(!handoff.abort()?);
                child.ensure_owner(dir, true)?;
                outcome
            });
            assert_eq!(result.is_ok(), confirmed);
            assert_eq!(child.ensure(dir, false).is_ok(), confirmed);
            assert_eq!(child.finish(dir).is_ok(), confirmed);
            if !confirmed {
                assert!(!handoff.abort().unwrap());
                assert!(child
                    .guarded_restore(dir, |_| panic!("blind retry"))
                    .is_err());
                assert_eq!(
                    bifrost_core::read_system_proxy_shutdown_mode_checked(dir).unwrap(),
                    Some(bifrost_core::SystemProxyShutdownMode::PreserveForRestart)
                );
            }
        }
    }

    #[test]
    fn scheduled_absence_cannot_adopt_a_later_restart_or_new_lease() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let handoff = RestartHandoff::capture(dir.into(), None).unwrap();
        let mut child = RestartAdmission::parse(OsStr::new(&handoff.child_role()))
            .unwrap()
            .unwrap();
        child.ensure(dir, true).unwrap();
        child.recover_if_owned(dir).unwrap();
        std::fs::write(dir.join("bifrost.pid"), "1234").unwrap();
        assert!(child.recover_if_owned(dir).is_err());
        std::fs::remove_file(dir.join("bifrost.pid")).unwrap();
        child.finish(dir).unwrap();
        child.generation ^= 1;
        assert!(child.ensure(dir, true).is_err());
        child.ensure(dir, false).unwrap();
        let newer = RestartHandoffReceipt::reserve(dir).unwrap();
        assert!(child.finish(dir).is_err());
        assert!(child.ensure(dir, false).is_err());
        assert!(newer.is_current(dir).unwrap());
        assert!(RestartAdmission::parse(OsStr::new("bifrost"))
            .unwrap()
            .is_none());
        for suffix in ["no", "absent", "absent:bad:0", "absent:1:2:x"] {
            assert!(RestartAdmission::parse(OsStr::new(&format!("{CHILD}{suffix}"))).is_err());
        }
    }

    #[test]
    fn same_mode_lease_and_revision_are_not_sufficient_after_exec() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let handoff = RestartHandoff::capture(dir.into(), None).unwrap();
        assert!(handoff
            .reservation
            .set(RestartHandoffReceipt::reserve(dir).unwrap())
            .is_ok());
        let role = handoff.child_role();
        let child = RestartAdmission::parse(OsStr::new(&role)).unwrap().unwrap();
        child.ensure(dir, true).unwrap();
        let runtime = RuntimeInfo::new(
            std::process::id(),
            18701,
            None,
            None,
            crate::process::RuntimeStartMode::Daemon,
        );
        std::fs::write(
            dir.join("runtime.json"),
            serde_json::to_vec(&runtime).unwrap(),
        )
        .unwrap();
        assert!(child.ensure(dir, false).is_err());
        let other = RestartHandoff::capture(dir.into(), Some(&runtime)).unwrap();
        let role_with_live_pid = other
            .child_role()
            .replace("absent", &handoff.reservation.get().unwrap().token());
        assert!(RestartAdmission::parse(OsStr::new(&role_with_live_pid))
            .unwrap()
            .unwrap()
            .ensure(dir, true)
            .is_err());
        std::fs::remove_file(dir.join("runtime.json")).unwrap();
        child.finish(dir).unwrap();
        let newer = RestartHandoffReceipt::reserve(dir).unwrap();
        assert!(child.ensure(dir, true).is_err());
        assert!(child.finish(dir).is_err());
        assert!(newer.is_current(dir).unwrap());
    }
}
