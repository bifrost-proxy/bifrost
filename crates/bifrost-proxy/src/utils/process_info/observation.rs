//! A macOS scan visits individual sockets before it publishes its snapshot.
//! Verify a watched tuple at observation time. Only blocking workers register
//! here, so the map is bounded by the two resolver concurrency limits.
use super::*;
use std::sync::Weak;

#[derive(Default)]
pub(super) struct Watches(Mutex<HashMap<ConnKey, Arc<Watch>>>);

struct Watch {
    connection: Weak<ConnectionProcessState>,
    deadline: Instant,
}

pub(super) struct Registration<'a> {
    watches: &'a Watches,
    key: ConnKey,
    watch: Arc<Watch>,
}

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        let mut map = self.watches.0.lock().unwrap_or_else(|e| e.into_inner());
        if map
            .get(&self.key)
            .is_some_and(|current| Arc::ptr_eq(current, &self.watch))
        {
            map.remove(&self.key);
        }
    }
}

impl Watches {
    pub(super) fn register(
        &self,
        key: ConnKey,
        connection: &Arc<ConnectionProcessState>,
        deadline: Instant,
    ) -> Option<Registration<'_>> {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let (_, socket) = connection.accepted.get()?;
        if socket.strong_count() == 0 || Instant::now() >= deadline {
            return None;
        }
        let watch = Arc::new(Watch {
            connection: Arc::downgrade(connection),
            deadline,
        });
        map.insert(key, watch.clone());
        Some(Registration {
            watches: self,
            key,
            watch,
        })
    }
}

impl ProcessResolver {
    pub(super) fn observe_socket(&self, key: ConnKey, pid: u32, sample_started: Instant) {
        self.observe_sample(key, Some(pid), sample_started);
    }

    pub(super) fn observe_sample(&self, key: ConnKey, owner: Option<u32>, sample_started: Instant) {
        if !key.client_addr.ip().is_loopback() || key.proxy_addr.is_none() {
            return;
        }
        let Some(watch) = self
            .watches
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
        else {
            return;
        };
        let Some(connection) = watch.connection.upgrade() else {
            return;
        };
        let Some((accepted, socket)) = connection.accepted.get() else {
            return;
        };
        // The accepted transport must span the entire OS sample. In particular,
        // a queued sample of a previous socket cannot satisfy a new registration.
        let live = || socket.strong_count() > 0 && Instant::now() < watch.deadline;
        if *accepted > sample_started || !live() || connection.ambiguous_owner() {
            return;
        }
        let Some(pid) = owner else {
            connection.mark_ambiguous();
            return;
        };
        if connection.cached().is_some() {
            return;
        }
        // Never hold the watch table lock across process metadata queries.
        let Some(process) = self.lookup_cached_process_by_pid(pid) else {
            return;
        };
        if !live() {
            return;
        }
        let owner = connection.store(process);
        #[cfg(target_os = "macos")]
        self.recent_owners.remember(owner.pid);
        trace!(
            ?key,
            pid = owner.pid,
            "Verified process while the accepted socket was live"
        );
    }
}
