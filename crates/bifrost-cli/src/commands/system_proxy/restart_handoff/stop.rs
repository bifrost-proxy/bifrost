//! A verified PID can be recycled during the graceful-shutdown budget.
//! Never feed the scheduled path through generic PID-only cleanup.
use super::*;
use nix::sys::signal::{kill, Signal};
use nix::unistd::Pid;
use std::time::{Duration, Instant};

impl RestartHandoff {
    fn stop_identity(&self, pid: u32) -> Result<ProcessIdentityStatus> {
        if self.fence.parent_pid != Some(pid)
            || !self
                .reservation
                .get()
                .ok_or_else(invalid_owner)?
                .is_current(&self.directory)?
            || !self.same_owner()?
        {
            return Err(invalid_owner());
        }
        let start = self.fence.parent_started_at_ms;
        let status = inspect_process_identity(pid, start);
        if status != ProcessIdentityStatus::Alive {
            return Ok(status);
        }
        // A normal liveness probe tolerates missing/approximate timestamps.
        // Only an exact, positive match is sufficient for sending a signal.
        match (start, bifrost_core::get_process_start_time_ms(pid)) {
            (Some(old), Some(live)) if old == live => Ok(status),
            (Some(_), Some(_)) => Ok(ProcessIdentityStatus::Reused),
            _ if inspect_process_identity(pid, start) == ProcessIdentityStatus::Exited => {
                Ok(ProcessIdentityStatus::Exited)
            }
            _ => Ok(ProcessIdentityStatus::Unknown),
        }
    }

    pub(in crate::commands) fn stop_reserved(&self, pid: u32) -> Result<()> {
        let started = Instant::now();
        stop_until_exit(
            || self.stop_identity(pid),
            |signal| match kill(Pid::from_raw(pid as i32), signal) {
                Ok(()) | Err(nix::errno::Errno::ESRCH) => Ok(()),
                Err(e) => Err(BifrostError::Config(format!("Restart signal refused: {e}"))),
            },
            || started.elapsed(),
            std::thread::sleep,
        )
    }
}

fn invalid_owner() -> BifrostError {
    BifrostError::Config("Unverified or superseded restart process; not signalling".into())
}

fn stop_until_exit(
    mut inspect: impl FnMut() -> Result<ProcessIdentityStatus>,
    mut send: impl FnMut(Signal) -> Result<()>,
    elapsed: impl Fn() -> Duration,
    wait: impl Fn(Duration),
) -> Result<()> {
    let mut signal = Some(Signal::SIGTERM);
    let mut escalated = false;
    loop {
        let time = elapsed();
        if signal.is_none() && time >= Duration::from_secs(25) && !escalated {
            signal = Some(Signal::SIGKILL);
            escalated = true;
        }
        match inspect()? {
            ProcessIdentityStatus::Exited => return Ok(()),
            ProcessIdentityStatus::Alive => {}
            ProcessIdentityStatus::Reused | ProcessIdentityStatus::Unknown => {
                return Err(invalid_owner())
            }
        }
        if time >= Duration::from_secs(30) {
            return Err(BifrostError::Config(
                "Timed out waiting for verified restart owner to exit".into(),
            ));
        }
        if let Some(signal) = signal.take() {
            send(signal)?;
        }
        wait(Duration::from_millis(
            if time < Duration::from_millis(200) {
                5
            } else {
                100
            },
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use ProcessIdentityStatus::*;

    #[test]
    fn escalation_requires_same_instance_and_positive_exit_receipt() {
        for status in [Exited, Unknown, Reused, Alive] {
            let time = Cell::new(Duration::ZERO);
            let mut signals = Vec::new();
            let result = stop_until_exit(
                || Ok(if time.get().is_zero() { Alive } else { status }),
                |signal| {
                    signals.push(signal);
                    Ok(())
                },
                || time.get(),
                |_| time.set(time.get() + Duration::from_secs(25)),
            );
            assert_eq!(result.is_ok(), status == Exited);
            if status == Alive {
                assert_eq!(signals, [Signal::SIGTERM, Signal::SIGKILL]);
                assert!(result.unwrap_err().to_string().contains("Timed out"));
            } else {
                assert_eq!(signals, [Signal::SIGTERM]);
            }
        }
    }

    #[test]
    fn signal_admission_requires_exact_not_approximate_start_and_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let pid = std::process::id();
        let runtime = RuntimeInfo::new(
            pid,
            19397,
            None,
            None,
            crate::process::RuntimeStartMode::Daemon,
        );
        let mut lease = RestartHandoff::capture(dir.path().into(), Some(&runtime)).unwrap();
        assert!(lease.stop_identity(pid).is_err());
        lease.reserve(dir.path(), pid).unwrap();
        assert_eq!(lease.stop_identity(pid).unwrap(), Alive);
        lease.fence.parent_started_at_ms = runtime.started_at_ms.map(|ms| ms + 1);
        assert_eq!(lease.stop_identity(pid).unwrap(), Reused);
        lease.fence.parent_started_at_ms = None;
        assert_eq!(lease.stop_identity(pid).unwrap(), Unknown);
        // Use only a mismatched PID to exercise the real stop entry point.
        assert!(lease.stop_reserved(0).is_err());
        lease
            .reservation
            .get()
            .unwrap()
            .consume(dir.path())
            .unwrap();
        assert!(lease.stop_identity(pid).is_err());
    }
}
