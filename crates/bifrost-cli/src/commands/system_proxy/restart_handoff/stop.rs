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
    let mut sent_term = false;
    let mut escalated = false;
    loop {
        let identity = inspect()?;
        match identity {
            ProcessIdentityStatus::Exited => return Ok(()),
            ProcessIdentityStatus::Reused => return Err(invalid_owner()),
            ProcessIdentityStatus::Unknown if !sent_term => return Err(invalid_owner()),
            ProcessIdentityStatus::Alive | ProcessIdentityStatus::Unknown => {}
        }
        let time = elapsed();
        if time >= Duration::from_secs(30) {
            return Err(BifrostError::Config(
                "Timed out waiting for verified restart owner to exit".into(),
            ));
        }
        // macOS kill(pid, 0) may succeed on a zombie while the live-only
        // start-time read returns nothing. Once TERM has been sent, an
        // inconclusive observation can only wait for confirmation. Never
        // treat it as an exit or use it to send a signal.
        if identity == ProcessIdentityStatus::Alive {
            if !sent_term {
                send(Signal::SIGTERM)?;
                sent_term = true;
            } else if !escalated && time >= Duration::from_secs(25) {
                send(Signal::SIGKILL)?;
                escalated = true;
            }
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

    fn run_stop_timeline(
        samples: &[(u64, Option<ProcessIdentityStatus>)],
    ) -> (Result<()>, Vec<(u64, Signal)>, usize) {
        let time = Cell::new(0);
        let observed = Cell::new(0);
        let mut signals = Vec::new();
        let result = stop_until_exit(
            || {
                let (millis, status) = samples[observed.get()];
                observed.set(observed.get() + 1);
                time.set(millis);
                status.ok_or_else(invalid_owner)
            },
            |signal| {
                signals.push((time.get(), signal));
                Ok(())
            },
            || Duration::from_millis(time.get()),
            |_| {},
        );
        (result, signals, observed.get())
    }

    #[test]
    fn observed_exit_after_transient_unknown_can_complete_graceful_stop() {
        let (result, signals, checked) =
            run_stop_timeline(&[(0, Some(Alive)), (5, Some(Unknown)), (10, Some(Exited))]);
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(signals, [(0, Signal::SIGTERM)]);
        assert_eq!(checked, 3);
    }

    #[test]
    fn consecutive_unknown_after_term_cannot_escalate_or_prove_exit() {
        let (result, signals, checked) = run_stop_timeline(&[
            (0, Some(Alive)),
            (24_999, Some(Unknown)),
            (25_000, Some(Unknown)),
            (29_999, Some(Unknown)),
            (30_000, Some(Unknown)),
        ]);
        assert!(result.unwrap_err().to_string().contains("Timed out"));
        assert_eq!(signals, [(0, Signal::SIGTERM)]);
        assert_eq!(checked, 5);
    }

    #[test]
    fn only_a_fresh_exact_match_allows_escalation_after_unknown() {
        let (result, signals, checked) = run_stop_timeline(&[
            (0, Some(Alive)),
            (25_000, Some(Unknown)),
            (25_100, Some(Alive)),
            (25_200, Some(Unknown)),
            (25_300, Some(Exited)),
        ]);
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(signals, [(0, Signal::SIGTERM), (25_100, Signal::SIGKILL)]);
        assert_eq!(checked, 5);
    }

    #[test]
    fn no_signal_before_verified_term_or_after_reuse_or_supersession() {
        let (result, signals, checked) = run_stop_timeline(&[(0, Some(Unknown)), (5, Some(Alive))]);
        assert!(result.is_err());
        assert!(signals.is_empty());
        assert_eq!(checked, 1);

        for status in [Some(Reused), None] {
            let (result, signals, checked) = run_stop_timeline(&[
                (0, Some(Alive)),
                (25_000, Some(Unknown)),
                (25_100, status),
                (25_200, Some(Exited)),
            ]);
            assert!(result.is_err(), "{status:?}");
            assert_eq!(signals, [(0, Signal::SIGTERM)]);
            assert_eq!(checked, 3);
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
