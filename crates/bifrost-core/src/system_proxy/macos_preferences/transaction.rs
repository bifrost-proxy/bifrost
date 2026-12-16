//! Bound the caller's wait without resolving or launching a privileged binary.
//! A timed-out worker cannot mutate the journal, and retains its duplicate of
//! the ownership lock until even a blocked framework call returns.
use crate::system_proxy::macos_owned::{batch::Outcome, Inventory};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

#[derive(Debug, PartialEq, Eq)]
enum Receipt<T> {
    NotStarted,
    Received(T),
    Unknown,
}

impl Receipt<Outcome> {
    fn outcome(self) -> Outcome {
        match self {
            Self::NotStarted => Outcome::Rejected,
            Self::Received(status) => status,
            Self::Unknown => Outcome::Uncertain,
        }
    }
}

struct Slot(&'static AtomicUsize);
impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn run<T: Send + 'static>(
    active: &'static AtomicUsize,
    limit: usize,
    timeout: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Receipt<T> {
    // A slow or stalled framework cannot create an unbounded thread queue.
    if active
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < limit).then_some(n + 1)
        })
        .is_err()
    {
        return Receipt::NotStarted;
    }
    let slot = Slot(active);
    let (send, receive) = mpsc::sync_channel(1);
    let worker = std::thread::Builder::new()
        .name("proxy-preferences".into())
        .spawn(move || {
            let result = work();
            drop(slot);
            let _ = send.send(result);
        });
    if worker.is_err() {
        return Receipt::NotStarted;
    }
    match receive.recv_timeout(timeout) {
        Ok(value) => Receipt::Received(value),
        Err(_) => Receipt::Unknown,
    }
}

enum ReadFailure {
    Unavailable,
    Transient,
}

impl ReadFailure {
    fn membership(error: crate::BifrostError) -> Self {
        match error {
            crate::BifrostError::Io(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                Self::Transient
            }
            _ => Self::Unavailable,
        }
    }

    fn reject_membership(error: crate::BifrostError) -> Outcome {
        match Self::membership(error) {
            Self::Transient => Outcome::RosterTimeout,
            Self::Unavailable => Outcome::Rejected,
        }
    }
}

impl From<crate::BifrostError> for ReadFailure {
    fn from(_: crate::BifrostError) -> Self {
        // Never forward SC authorization descriptions from a status read.
        Self::Unavailable
    }
}

fn snapshot(receipt: Receipt<Result<Inventory, ReadFailure>>) -> crate::Result<Inventory> {
    match receipt {
        Receipt::Received(Ok(inventory)) => {
            inventory.validate_native()?;
            Ok(inventory)
        }
        Receipt::Received(Err(ReadFailure::Unavailable)) => Err(crate::BifrostError::Config(
            "SystemConfiguration snapshot unavailable".into(),
        )),
        // Keep boot recovery bounded unless both sides proved an empty set.
        Receipt::Received(Err(ReadFailure::Transient)) | Receipt::NotStarted | Receipt::Unknown => {
            Err(crate::BifrostError::Config(
                "networksetup membership unavailable or changed during observation".into(),
            ))
        }
    }
}

#[cfg(all(target_os = "macos", not(any(test, bifrost_proxy_test_io))))]
pub(in crate::system_proxy) fn read_inventory() -> crate::Result<Inventory> {
    read(None)
}

#[cfg(all(target_os = "macos", not(any(test, bifrost_proxy_test_io))))]
pub(in crate::system_proxy) fn read_guard(id: &str) -> crate::Result<Inventory> {
    read(Some(id.into()))
}

#[cfg(all(target_os = "macos", not(any(test, bifrost_proxy_test_io))))]
fn read(id: Option<String>) -> crate::Result<Inventory> {
    static READS: AtomicUsize = AtomicUsize::new(0);
    let deadline = super::monotonic_millis()?.saturating_add(8000);
    snapshot(run(&READS, 4, Duration::from_secs(10), move || {
        use crate::system_proxy::macos_owned::inventory::Selection;
        let selection = match id {
            Some(id) => Selection::Guard(id),
            None => Selection::Listed(
                crate::system_proxy::macos_command::membership()
                    .map_err(ReadFailure::membership)?,
            ),
        };
        let mut session = super::native::Session::new(deadline, super::originating_process()?)?;
        let observed = session.inventory(&selection);
        if super::monotonic_millis()? >= deadline {
            return Err(ReadFailure::Transient);
        }
        selection
            .finish(observed?)
            .map_err(|_| ReadFailure::Transient)
    }))
}

#[cfg(all(target_os = "macos", not(any(test, bifrost_proxy_test_io))))]
pub(in crate::system_proxy) fn commit_batch(
    batch: &crate::system_proxy::macos_owned::batch::Batch,
) -> Outcome {
    static WRITES: AtomicUsize = AtomicUsize::new(0);
    let (Ok(lock), Ok(now), Ok(owner)) = (
        crate::system_proxy::macos_operation_lock::clone_current(),
        super::monotonic_millis(),
        super::originating_process(),
    ) else {
        return Outcome::Rejected;
    };
    // No new authority: same address space, real/effective root checked by
    // the adapter, no elevated shell, executable path, or request parser.
    let batch = batch.clone();
    run(&WRITES, 1, Duration::from_secs(10), move || {
        let _ownership_lock = lock;
        // Re-establish eligibility after the journal fsync and before taking
        // the SC lock. Never run an external process inside that lock.
        let listed = match crate::system_proxy::macos_command::membership() {
            Ok(listed) => listed,
            Err(error) => return ReadFailure::reject_membership(error),
        };
        let Ok(mut session) = super::native::Session::new(now.saturating_add(8000), owner) else {
            return Outcome::Rejected;
        };
        session.execute_listed(&batch, listed)
    })
    .outcome()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_failure_does_not_request_elevation_or_fabricate_readiness() {
        let error = crate::BifrostError::Config(
            "RequiresAdmin: SystemConfiguration (1003) networksetup No enabled macOS network services".into(),
        );
        let denied = snapshot(Receipt::Received(Err(error.into()))).unwrap_err();
        assert!(!denied.to_string().contains("RequiresAdmin"));
        assert!(!crate::system_proxy_recovery::is_retryable_recovery_error(
            &denied
        ));
        for receipt in [
            Receipt::Received(Err(ReadFailure::Transient)),
            Receipt::NotStarted,
            Receipt::Unknown,
        ] {
            let failure = snapshot(receipt).unwrap_err();
            assert!(!failure.to_string().contains("RequiresAdmin"));
            assert!(crate::system_proxy_recovery::is_retryable_recovery_error(
                &failure
            ));
            assert!(!crate::system_proxy_recovery::is_network_services_not_ready_error(&failure));
        }
        let mut inventory = Inventory::from_names(vec![]).unwrap();
        let empty = snapshot(Receipt::Received(Ok(inventory.clone()))).unwrap_err();
        assert!(crate::system_proxy_recovery::is_network_services_not_ready_error(&empty));
        inventory.all_ids.push("id".into());
        inventory
            .services
            .push(crate::system_proxy::macos_owned::inventory::Observation {
                id: Some("id".into()),
                name: "RequiresAdmin: networksetup".into(),
                enabled: true,
                protected: true,
                competing: false,
                settings: None,
            });
        assert_eq!(
            snapshot(Receipt::Received(Ok(inventory)))
                .unwrap()
                .services
                .len(),
            1
        );
    }

    #[test]
    fn only_a_typed_roster_timeout_allows_bounded_recovery() {
        let timeout = || std::io::Error::from(std::io::ErrorKind::TimedOut).into();
        assert!(matches!(
            ReadFailure::membership(timeout()),
            ReadFailure::Transient
        ));
        assert_eq!(
            ReadFailure::reject_membership(timeout()),
            Outcome::RosterTimeout
        );
        let invalid = || crate::BifrostError::Config("networksetup timed out RequiresAdmin".into());
        assert!(matches!(
            ReadFailure::membership(invalid()),
            ReadFailure::Unavailable
        ));
        assert_eq!(ReadFailure::reject_membership(invalid()), Outcome::Rejected);
        assert_eq!(
            ReadFailure::reject_membership(
                std::io::Error::from(std::io::ErrorKind::PermissionDenied).into()
            ),
            Outcome::Rejected
        );
    }

    #[test]
    fn saturation_is_not_a_lost_receipt() {
        static RUNNING: AtomicUsize = AtomicUsize::new(0);
        let wait = Duration::from_secs(2);
        assert_eq!(
            run(&RUNNING, 0, wait, || panic!("ran")).outcome(),
            Outcome::Rejected
        );
        assert_eq!(
            run(&RUNNING, 1, wait, || Outcome::Confirmed).outcome(),
            Outcome::Confirmed
        );
        assert_eq!(
            run(&RUNNING, 1, wait, || Outcome::Rejected).outcome(),
            Outcome::Rejected
        );
        assert_eq!(
            run(&RUNNING, 1, wait, || panic!("lost")).outcome(),
            Outcome::Uncertain
        );
        assert_eq!(RUNNING.load(Ordering::Acquire), 0);
    }

    #[cfg(unix)]
    #[test]
    fn timed_out_worker_holds_same_flock_until_late_receipt_is_discarded() {
        use crate::system_proxy::macos_operation_lock::{clone_current, Scope};
        use fs2::FileExt;
        static RUNNING: AtomicUsize = AtomicUsize::new(0);
        let file = tempfile::NamedTempFile::new().unwrap();
        let owner = file.reopen().unwrap();
        let contender = file.reopen().unwrap();
        owner.lock_exclusive().unwrap();
        let scope = Scope::register(&owner).unwrap();
        let lock = clone_current().unwrap();
        let (release, wait) = mpsc::channel();
        let result = run(&RUNNING, 1, Duration::ZERO, move || {
            let _lock = lock;
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
            Outcome::Confirmed
        });
        drop(scope);
        drop(owner);
        assert_eq!(result.outcome(), Outcome::Uncertain);
        assert!(contender.try_lock_exclusive().is_err());
        assert_eq!(
            run(&RUNNING, 1, Duration::ZERO, || panic!("retry")).outcome(),
            Outcome::Rejected
        );
        release.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while RUNNING.load(Ordering::Acquire) != 0 || contender.try_lock_exclusive().is_err() {
            assert!(std::time::Instant::now() < deadline, "lock leaked");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
