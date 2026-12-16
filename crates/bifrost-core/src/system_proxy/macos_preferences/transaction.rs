//! Bound the caller's wait without resolving or launching a privileged binary.
//! A timed-out worker cannot mutate the journal, and retains its duplicate of
//! the ownership lock until even a blocked framework call returns.
use crate::system_proxy::macos_owned::batch::Outcome;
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

#[cfg(all(target_os = "macos", not(any(test, bifrost_proxy_test_io))))]
pub(in crate::system_proxy) fn read_inventory(
) -> crate::Result<crate::system_proxy::macos_owned::Inventory> {
    static READS: AtomicUsize = AtomicUsize::new(0);
    let deadline = super::monotonic_millis()?.saturating_add(8000);
    match run(&READS, 4, Duration::from_secs(10), move || {
        let mut session = super::native::Session::new(deadline, super::originating_process()?)?;
        let inventory = session.inventory()?;
        inventory.validate_native()?;
        Ok(inventory)
    }) {
        Receipt::Received(result) => result,
        Receipt::NotStarted | Receipt::Unknown => Err(crate::BifrostError::Config(
            "SystemConfiguration snapshot unavailable or timed out".into(),
        )),
    }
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
        let Ok(mut session) = super::native::Session::new(now.saturating_add(8000), owner) else {
            return Outcome::Rejected;
        };
        batch.execute(&mut session)
    })
    .outcome()
}

#[cfg(test)]
mod tests {
    use super::*;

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
