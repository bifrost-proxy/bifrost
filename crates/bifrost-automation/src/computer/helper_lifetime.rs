//! Launch Services, not the Bifrost caller, parents the macOS app. Use kernel
//! locks so crashes release ownership and a reused PID cannot keep it alive.
use std::fs::{File, TryLockError};
use std::io;
use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

const HANDOFF: Duration = Duration::from_secs(3);
const STANDALONE_IDLE: Duration = Duration::from_secs(300);
// Longest ordinary RPC has a 100s budget including approval and input settling.
const DRAIN: Duration = Duration::from_secs(110);

fn open_lock(dir: &Path, name: &str) -> io::Result<File> {
    let run = dir.join("run");
    std::fs::create_dir_all(&run)?;
    File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(run.join(name))
}

pub(super) fn acquire(dir: &Path) -> io::Result<File> {
    let file = open_lock(dir, "cua-owners.lock")?;
    // The helper takes a nonblocking exclusive probe and releases it immediately.
    // Never wait on a file lock on a host thread.
    for _ in 0..3 {
        match file.try_lock_shared() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) => std::thread::yield_now(),
            Err(TryLockError::Error(err)) => return Err(err),
        }
    }
    file.try_lock_shared()?;
    Ok(file)
}

pub(super) struct Lifetime {
    _instance: File,
    owners: File,
    hosted: bool,
    unowned_since: Option<Instant>,
    last_work: Arc<Mutex<Instant>>,
}

impl Lifetime {
    pub(super) fn start(dir: &Path) -> io::Result<Self> {
        let instance = open_lock(dir, "cua-instance.lock")?;
        instance.try_lock()?;
        let mut lifetime = Self {
            _instance: instance,
            owners: open_lock(dir, "cua-owners.lock")?,
            hosted: false,
            unowned_since: None,
            last_work: Arc::new(Mutex::new(Instant::now())),
        };
        // Observe even a short-lived owner before publishing the endpoint.
        lifetime.expired(Instant::now())?;
        Ok(lifetime)
    }

    pub(super) fn activity(&self) -> Activity {
        Activity(Arc::downgrade(&self.last_work))
    }

    pub(super) fn expired(&mut self, now: Instant) -> io::Result<bool> {
        match self.owners.try_lock() {
            Err(TryLockError::WouldBlock) => {
                self.hosted = true;
                self.unowned_since = None;
                return Ok(false);
            }
            Err(TryLockError::Error(e)) => return Err(e),
            Ok(()) => self.owners.unlock()?,
        }
        let since = *self.unowned_since.get_or_insert(now);
        let deadline = if self.hosted {
            since + HANDOFF
        } else {
            // A standalone setup command exits before the user grants TCC.
            *self.last_work.lock() + STANDALONE_IDLE
        };
        Ok(now >= deadline && (Arc::strong_count(&self.last_work) == 1 || now >= deadline + DRAIN))
    }
}

// Only authenticated work holds a strong reference. Neither opening a socket
// nor polling status should prevent a disconnected helper from exiting.
pub(super) struct Activity(Weak<Mutex<Instant>>);
impl Activity {
    pub(super) fn begin(&self, method: &str) -> Option<Arc<Mutex<Instant>>> {
        if !matches!(
            method,
            "cua.execute" | "permissions.request" | "permissions.open" | "capture.screenshot"
        ) && !method.starts_with("overlay.")
        {
            return None;
        }
        let active = self.0.upgrade()?;
        *active.lock() = Instant::now();
        Some(active)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AutomationManager;

    #[test]
    fn last_owner_leaves_after_handoff_and_reconnect_resets_deadline() {
        let d = tempfile::tempdir().unwrap();
        let first = AutomationManager::new(d.path().into(), None);
        first.retain_cua_helper();
        first.retain_cua_helper();
        let second = acquire(d.path()).unwrap();
        let mut app = Lifetime::start(d.path()).unwrap();
        assert!(Lifetime::start(d.path()).is_err());
        let t = Instant::now() + STANDALONE_IDLE;
        assert!(!app.expired(t).unwrap());
        drop(first);
        assert!(!app.expired(t + HANDOFF).unwrap());
        drop(second);
        assert!(!app.expired(t + HANDOFF).unwrap());
        let replacement = acquire(d.path()).unwrap();
        assert!(!app.expired(t + 2 * HANDOFF).unwrap());
        drop(replacement);
        assert!(!app.expired(t + 3 * HANDOFF).unwrap());
        assert!(app.expired(t + 4 * HANDOFF).unwrap());
        drop(app);
        Lifetime::start(d.path()).unwrap();
    }

    #[test]
    fn standalone_activity_extends_setup_but_polling_and_other_dirs_do_not() {
        let d = tempfile::tempdir().unwrap();
        let _unrelated = acquire(&d.path().join("other")).unwrap();
        let mut app = Lifetime::start(d.path()).unwrap();
        let activity = app.activity();
        let before = Instant::now();
        *app.last_work.lock() = before - STANDALONE_IDLE;
        assert!(activity.begin("ping").is_none());
        assert!(activity.begin("abort.poll").is_none());
        assert!(app.expired(before).unwrap());
        for method in [
            "permissions.open",
            "permissions.request",
            "capture.screenshot",
            "overlay.show",
            "cua.execute",
        ] {
            drop(activity.begin(method).unwrap());
            assert!(!app.expired(Instant::now() + HANDOFF).unwrap());
        }
        assert!(app.expired(Instant::now() + STANDALONE_IDLE).unwrap());
        drop(app);
        assert!(activity.begin("cua.execute").is_none());
    }

    #[test]
    fn active_call_can_drain_but_cannot_keep_an_orphan_forever() {
        let d = tempfile::tempdir().unwrap();
        let owner = acquire(d.path()).unwrap();
        let mut app = Lifetime::start(d.path()).unwrap();
        let request = app.activity().begin("cua.execute").unwrap();
        drop(owner);
        let t = Instant::now();
        assert!(!app.expired(t).unwrap());
        assert!(!app.expired(t + HANDOFF).unwrap());
        assert!(app.expired(t + HANDOFF + DRAIN).unwrap());
        drop(request);
        assert!(app.expired(t + HANDOFF).unwrap());
    }

    #[test]
    fn unavailable_lease_never_blocks_or_aborts_a_host() {
        let d = tempfile::tempdir().unwrap();
        let locked = open_lock(d.path(), "cua-owners.lock").unwrap();
        locked.try_lock().unwrap();
        let host = AutomationManager::new(d.path().into(), None);
        host.retain_cua_helper();
        assert!(acquire(d.path()).is_err());
        drop(locked);
        host.retain_cua_helper();
        assert!(Lifetime::start(d.path()).unwrap().hosted);
        let invalid = tempfile::NamedTempFile::new().unwrap();
        assert!(acquire(invalid.path()).is_err());
        assert!(Lifetime::start(invalid.path()).is_err());
    }
}
