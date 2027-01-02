//! Request-scoped, connection-owned attribution. A background job never owns
//! the accepted connection and never acquires a slot from the policy pool.
use super::*;
use crate::runtime::ProxyRuntime as AdminState;
use crate::server::RulesResolver;
use bifrost_traffic::TrafficRecord;
use std::sync::Weak;

const MAX_PENDING_RECORDS: usize = 128;

tokio::task_local! { static CURRENT: Arc<Capture>; }

pub(crate) struct Capture {
    connection: Arc<ConnectionProcessState>,
    admin: Weak<AdminState>,
    key: ConnKey,
    rules: Option<Arc<dyn RulesResolver>>,
}

impl Capture {
    pub(crate) fn new(
        connection: Arc<ConnectionProcessState>,
        peer: SocketAddr,
        local: SocketAddr,
        admin: Option<&Arc<AdminState>>,
        rules: Option<Arc<dyn RulesResolver>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            connection,
            key: ConnKey::from_connection(&peer, &local),
            admin: admin.map(Arc::downgrade).unwrap_or_default(),
            rules,
        })
    }

    pub(crate) fn current() -> Option<Arc<Self>> {
        CURRENT.try_with(Arc::clone).ok()
    }

    pub(crate) async fn scoped<F: Future>(scope: Option<Arc<Self>>, work: F) -> F::Output {
        let Some(scope) = scope else {
            return work.await;
        };
        let current = scope.clone();
        let handle = tokio::runtime::Handle::current();
        let once = OnceLock::<Option<String>>::new();
        let lookup: bifrost_script::ClientAppLookup = Arc::new(move || {
            once.get_or_init(|| {
                // This getter runs on the script worker, never on a Tokio I/O thread.
                let capture = current.clone();
                if let Some(owner) = capture.connection.cached() {
                    return Some(owner.name.clone());
                }
                if !capture.key.client_addr.ip().is_loopback() {
                    return None;
                }
                let (send, recv) = std::sync::mpsc::sync_channel(1);
                handle.spawn(async move {
                    let result = capture.required(true).await.map(|p| p.name.clone());
                    let _ = send.send(result);
                });
                recv.recv_timeout(PROCESS_RESOLUTION_WAIT_TIMEOUT)
                    .ok()
                    .flatten()
            })
            .clone()
        });
        CURRENT
            .scope(scope, bifrost_script::CLIENT_APP_LOOKUP.scope(lookup, work))
            .await
    }

    fn display(&self) -> bool {
        self.key.client_addr.ip().is_loopback()
            && !self
                .rules
                .as_deref()
                .map(RulesResolver::network_features)
                .unwrap_or_default()
                .policy_only()
            && self.admin.strong_count() != 0
    }

    pub(crate) fn start(&self) {
        self.start_with_limit(&BACKGROUND_PROCESS_RESOLUTION_SEMAPHORE);
    }

    fn start_with_limit(&self, limit: &'static Semaphore) {
        let connection = &self.connection;
        if !self.display()
            || connection.ambiguous_owner()
            || connection.cached().is_some()
            || !connection.try_start_background_resolution()
        {
            return;
        }
        let diag = PROCESS_RESOLVER.diagnostics();
        let Ok(permit) = limit.try_acquire() else {
            connection.finish_background_resolution();
            diag.background_skipped_total
                .fetch_add(1, Ordering::Relaxed);
            return;
        };
        diag.background_started_total
            .fetch_add(1, Ordering::Relaxed);
        let connection = connection.clone();
        let key = self.key;
        let admin = self.admin.clone();
        let deadline = Instant::now() + PROCESS_RESOLUTION_WAIT_TIMEOUT;
        // Submit directly to the pool before dialing upstream. Admission is
        // nonblocking and covers both queue time and the entire OS call.
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let finished = Finish(Arc::downgrade(&connection));
            if let Some(p) = lookup(&connection, key, deadline, true) {
                let p = connection.store(p);
                drop(finished);
                flush(&connection, &admin, &p);
                diag.background_resolved_total
                    .fetch_add(1, Ordering::Relaxed);
            } else {
                diag.background_unknown_total
                    .fetch_add(1, Ordering::Relaxed);
            }
        });
    }

    pub(crate) async fn required(&self, script: bool) -> Option<Arc<ClientProcess>> {
        if let Some(owner) = self.connection.cached() {
            return Some(owner);
        }
        if !self.key.client_addr.ip().is_loopback() || self.connection.ambiguous_owner() {
            return None;
        }
        let diag = PROCESS_RESOLVER.diagnostics();
        if script {
            &diag.script_waits_total
        } else {
            &diag.policy_waits_total
        }
        .fetch_add(1, Ordering::Relaxed);
        let started = Instant::now();
        let deadline = started + PROCESS_RESOLUTION_WAIT_TIMEOUT;
        let key = self.key;
        let work = self.connection.resolve(|| async {
            let (retries, delay) = app_policy_process_resolution_retry_config();
            for attempt in 0..=retries {
                if self.connection.ambiguous_owner() {
                    return None;
                }
                if self
                    .connection
                    .accepted
                    .get()
                    .is_none_or(|(_, socket)| socket.strong_count() == 0)
                {
                    return None;
                }
                if attempt > 0 {
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                }
                let connection = self.connection.clone();
                if let Some(p) = resolve_with_limited_blocking_task(key, move || {
                    lookup(&connection, key, deadline, attempt == 0)
                })
                .await
                .ok()
                .flatten()
                {
                    return Some(p);
                }
            }
            None
        });
        let result = tokio::time::timeout(PROCESS_RESOLUTION_WAIT_TIMEOUT, work)
            .await
            .ok()
            .flatten();
        diag.foreground_wait_us_total
            .fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        if let Some(p) = result.as_ref() {
            flush(&self.connection, &self.admin, p);
        }
        result
    }
}

struct Finish(Weak<ConnectionProcessState>);
impl Drop for Finish {
    fn drop(&mut self) {
        if let Some(c) = self.0.upgrade() {
            c.finish_background_resolution();
        }
    }
}

// The OS worker may retain pending record IDs, but never the token on
// the real transport. Recheck the token after sampling the complete tuple.
fn lookup(
    connection: &Arc<ConnectionProcessState>,
    key: ConnKey,
    deadline: Instant,
    try_recent: bool,
) -> Option<Arc<ClientProcess>> {
    lookup_with(&PROCESS_RESOLVER, connection, key, deadline, try_recent)
}

fn lookup_with(
    r: &ProcessResolver,
    connection: &Arc<ConnectionProcessState>,
    key: ConnKey,
    deadline: Instant,
    try_recent: bool,
) -> Option<Arc<ClientProcess>> {
    let (accepted, socket) = connection.accepted.get()?;
    if socket.strong_count() == 0 || Instant::now() >= deadline || connection.ambiguous_owner() {
        return None;
    }
    #[cfg(target_os = "macos")]
    match connection.peer_owner(key, deadline) {
        peer::Outcome::Verified(pid) => {
            let process = r.lookup_cached_process_by_pid(pid);
            r.diagnostics.record_lookup_result(process.is_some());
            return process;
        }
        peer::Outcome::Unknown => {
            r.diagnostics.record_lookup_result(false);
            return None;
        }
        // No PID-based fallback on permission failure or ambiguous ownership.
        peer::Outcome::Unsupported => {}
    }
    #[cfg(target_os = "macos")]
    let recent = if try_recent {
        r.recent_owners
            .find_for(&key, || connection.mark_ambiguous())
    } else {
        None
    };
    #[cfg(not(target_os = "macos"))]
    let recent: Option<u32> = {
        let _ = try_recent;
        None
    };
    if connection.ambiguous_owner() {
        r.diagnostics.record_lookup_result(false);
        return None;
    }
    #[cfg(any(target_os = "macos", test))]
    let _registration = if recent.is_none() {
        r.watches.register(key, connection, deadline)
    } else {
        None
    };
    let owner = recent.or_else(|| {
        let pid = r.lookup_pid(&key)?;
        // Never use a positive snapshot taken before this accept.
        let snapshot = r.socket_snapshot.read().ok()?;
        let scan = snapshot.as_ref()?;
        scan.owner_for_connection(*accepted, &key, pid)
    });
    if connection.ambiguous_owner() {
        r.diagnostics.record_lookup_result(false);
        return None;
    }
    // Preserve the live match on this connection only, even if the rest
    // of the shared snapshot finished after the transport closed.
    #[cfg(any(target_os = "macos", test))]
    if let Some(process) = connection.cached() {
        r.diagnostics.record_lookup_result(true);
        return Some(process);
    }
    let owner = owner.filter(|_| socket.strong_count() > 0 && Instant::now() < deadline);
    #[cfg(target_os = "macos")]
    if let Some(pid) = owner {
        r.recent_owners.remember(pid);
    } else {
        trace!(
            ?key,
            closed = socket.strong_count() == 0,
            expired = Instant::now() >= deadline,
            "No verified live socket owner"
        );
    }
    let process = owner.and_then(|pid| r.lookup_cached_process_by_pid(pid));
    r.diagnostics.record_lookup_result(process.is_some());
    process
}

impl SocketSnapshot {
    fn owner_for_connection(&self, accepted: Instant, key: &ConnKey, pid: u32) -> Option<u32> {
        (self.started_at >= accepted && self.connections_to_pids.get(key) == Some(&pid))
            .then_some(pid)
    }
}

fn update(admin: &AdminState, id: &str, p: &ClientProcess) {
    admin.update_client_process(id, p.name.clone(), p.pid, p.path.clone());
    admin
        .connection_registry
        .update_client_app(id, p.name.clone());
}

fn flush(connection: &ConnectionProcessState, admin: &Weak<AdminState>, owner: &ClientProcess) {
    let pending =
        std::mem::take(&mut *connection.pending.lock().unwrap_or_else(|e| e.into_inner()));
    if let Some(admin) = admin.upgrade() {
        for id in pending {
            update(&admin, &id, owner);
        }
    }
}

pub(crate) trait RecordAttribution {
    fn record_attributed(&self, record: TrafficRecord);
}

impl RecordAttribution for AdminState {
    fn record_attributed(&self, mut record: TrafficRecord) {
        let Some(capture) =
            Capture::current().filter(|c| record.client_pid.is_none() && c.display())
        else {
            return self.record_traffic(record);
        };
        let conn = &capture.connection;
        if let Some(owner) = conn.cached() {
            record.client_pid = Some(owner.pid);
            record.client_app = Some(owner.name.clone());
            record.client_path = owner.path.clone();
            self.connection_registry
                .update_client_app(&record.id, owner.name.clone());
            return self.record_traffic(record);
        }
        let id = record.id.clone();
        self.record_traffic(record);
        // Enqueue only *after* publishing the record. Recheck the immutable
        // owner under the same lock as flush, but never call the writer under it.
        conn.track(id, self);
    }
}

impl ConnectionProcessState {
    pub(crate) fn bind_socket(&self) -> Arc<()> {
        let token = Arc::new(());
        assert!(self
            .accepted
            .set((Instant::now(), Arc::downgrade(&token)))
            .is_ok());
        token
    }

    pub(crate) fn track(&self, id: String, admin: &AdminState) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if self.ambiguous_owner() {
            return;
        }
        if let Some(p) = self.cached() {
            drop(pending);
            update(admin, &id, &p);
        } else if pending.len() < MAX_PENDING_RECORDS {
            pending.push(id);
        } else {
            PROCESS_RESOLVER
                .diagnostics
                .background_skipped_total
                .fetch_add(1, Ordering::Relaxed);
        }
    }
}

// Keep the marker with the transport itself, including when Hyper transfers
// ownership on upgrade. Background jobs and script workers can't extend it.
pub(crate) struct TrackedIo<T> {
    _socket: Arc<()>,
    inner: T,
}

impl<T> TrackedIo<T> {
    pub(crate) fn new(inner: T, state: &ConnectionProcessState) -> Self {
        Self {
            _socket: state.bind_socket(),
            inner,
        }
    }
}

use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
impl<T: AsyncRead + Unpin> AsyncRead for TrackedIo<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for TrackedIo<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }
    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capture(admin: &Arc<AdminState>) -> Arc<Capture> {
        Capture::new(
            Arc::new(ConnectionProcessState::default()),
            "127.0.0.1:12345".parse().unwrap(),
            "127.0.0.1:23456".parse().unwrap(),
            Some(admin),
            None,
        )
    }

    fn owner() -> Arc<ClientProcess> {
        Arc::new(ClientProcess {
            pid: 42,
            name: "Browser".into(),
            path: Some("/test".into()),
        })
    }

    fn record(i: usize) -> TrafficRecord {
        TrafficRecord::new(
            format!("r-{i}"),
            "GET".into(),
            "http://test.invalid/".into(),
        )
    }

    #[tokio::test]
    async fn absent_remote_closed_and_ambiguous_captures_keep_owner_unknown() {
        let admin = Arc::new(AdminState::new(0));
        Capture::scoped(None, async { assert!(Capture::current().is_none()) }).await;
        let remote = Capture::new(
            Arc::new(ConnectionProcessState::default()),
            "192.0.2.5:12345".parse().unwrap(),
            "127.0.0.1:23456".parse().unwrap(),
            Some(&admin),
            None,
        );
        Capture::scoped(Some(remote.clone()), async {
            assert!(remote.required(false).await.is_none());
            assert!(bifrost_script::CLIENT_APP_LOOKUP
                .with(|lookup| lookup())
                .is_none());
        })
        .await;
        assert!(Capture::current().is_none());

        let closed = capture(&admin);
        drop(closed.connection.bind_socket());
        assert!(closed.required(false).await.is_none());

        let shared = capture(&admin);
        let _live = shared.connection.bind_socket();
        shared.connection.mark_ambiguous();
        shared.connection.track("later".into(), &admin);
        assert!(shared.connection.pending.lock().unwrap().is_empty());
        assert!(shared.required(true).await.is_none());
    }

    #[tokio::test]
    async fn attribution_before_and_after_insert_preserves_every_record() {
        let harness = crate::runtime::test_support::TestProxyRuntime::builder().build();
        let admin = harness.state();
        let capture = capture(&admin);
        let c = &capture.connection;
        Capture::scoped(Some(capture.clone()), async {
            for i in 0..=MAX_PENDING_RECORDS {
                admin.record_attributed(record(i));
            }
            assert_eq!(c.pending.lock().unwrap().len(), MAX_PENDING_RECORDS);
            let p = c.store(owner());
            flush(c, &capture.admin, &p);
            admin.record_attributed(record(MAX_PENDING_RECORDS + 1));
            admin.record_traffic(record(MAX_PENDING_RECORDS + 2));
            c.track(format!("r-{}", MAX_PENDING_RECORDS + 2), &admin);
            for i in 0..=MAX_PENDING_RECORDS + 2 {
                let row = harness.traffic_db.get_by_id(&format!("r-{i}")).unwrap();
                assert_eq!(row.client_pid, (i != MAX_PENDING_RECORDS).then_some(42));
            }
            assert_eq!(capture.required(true).await.unwrap().pid, 42);
            assert_eq!(
                bifrost_script::CLIENT_APP_LOOKUP.with(|f| f()).as_deref(),
                Some("Browser")
            );
            capture.start();
        })
        .await;
        assert!(Capture::current().is_none());
    }

    #[test]
    fn queued_and_saturated_background_work_never_follows_a_closed_socket() {
        static LIMIT: Semaphore = Semaphore::const_new(1);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let admin = Arc::new(AdminState::new(19920));
            let first = capture(&admin);
            let second = capture(&admin);
            let token = first.connection.bind_socket();
            let _other = second.connection.bind_socket();
            let (ready, started) = tokio::sync::oneshot::channel();
            let (release, gate) = std::sync::mpsc::channel();
            let worker = tokio::task::spawn_blocking(move || {
                ready.send(()).unwrap();
                gate.recv_timeout(Duration::from_secs(5)).unwrap();
            });
            started.await.unwrap();
            first.start_with_limit(&LIMIT);
            assert_eq!(LIMIT.available_permits(), 0);
            assert!(!first.connection.try_start_background_resolution());
            second.start_with_limit(&LIMIT);
            assert!(second.connection.try_start_background_resolution());
            second.connection.finish_background_resolution();
            drop(token);
            release.send(()).unwrap();
            worker.await.unwrap();
            tokio::task::spawn_blocking(|| ()).await.unwrap();
            assert!(first.connection.cached().is_none());
            assert_eq!(LIMIT.available_permits(), 1);
            assert!(first.connection.try_start_background_resolution());
            first.connection.finish_background_resolution();
        });
    }

    #[tokio::test(start_paused = true)]
    async fn policy_timeout_never_cancels_another_owner_or_waits_indefinitely() {
        let admin = Arc::new(AdminState::new(19920));
        let capture = capture(&admin);
        let c = &capture.connection;
        let _socket = c.bind_socket();
        assert!(c.try_start_background_resolution());
        let before = tokio::time::Instant::now();
        assert!(capture.required(false).await.is_none());
        assert_eq!(before.elapsed(), PROCESS_RESOLUTION_WAIT_TIMEOUT);
        assert!(!c.try_start_background_resolution());
        c.finish_background_resolution();
    }

    #[test]
    fn a_published_snapshot_miss_cannot_discover_a_second_client_during_cooldown() {
        let proxy = "127.0.0.1:19920".parse().unwrap();
        let first = ConnKey::from_connection(&"127.0.0.1:54001".parse().unwrap(), &proxy);
        let pid = std::process::id();
        let mut resolver = ProcessResolver::with_socket_pid_scanner(move |r| {
            // B had no socket when its FDs were visited. Only A was active.
            r.observe_socket(first, pid, Instant::now());
            SocketPidMapScan {
                connections_to_pids: HashMap::from([(first, pid)]),
                scanned_pids: 2,
                scanned_fds: 1,
                failed: false,
            }
        });
        // Keep the exact production miss path deterministic on busy builders.
        resolver.socket_snapshot_ttl = Duration::from_secs(30);
        resolver.socket_snapshot_miss_refresh_interval = Duration::from_secs(30);
        let a = Arc::new(ConnectionProcessState::default());
        let _live_a = a.bind_socket();
        let deadline = Instant::now() + Duration::from_secs(2);
        assert_eq!(
            lookup_with(&resolver, &a, first, deadline, false)
                .unwrap()
                .pid,
            pid
        );
        for port in 54002..54012 {
            let b = Arc::new(ConnectionProcessState::default());
            let _live_b = b.bind_socket();
            let key =
                ConnKey::from_connection(&SocketAddr::new(first.client_addr.ip(), port), &proxy);
            // No recent-owner hit: this used to be the only path for B.
            assert!(lookup_with(&resolver, &b, key, deadline, false).is_none());
        }
        let diag = resolver.diagnostics().snapshot();
        assert_eq!(diag.snapshot_refreshes_total, 1);
        assert_eq!(diag.resolved_total, 1);
        assert_eq!(diag.unresolved_total, 10);
        assert_eq!(diag.foreground_wait_us_total, 0);
    }

    #[test]
    fn a_shared_observation_cannot_later_backfill_a_different_sender() {
        let connection = Arc::new(ConnectionProcessState::default());
        let _socket = connection.bind_socket();
        let key = ConnKey::from_connection(
            &"127.0.0.1:54001".parse().unwrap(),
            &"127.0.0.1:19920".parse().unwrap(),
        );
        let r = ProcessResolver::new();
        let until = Instant::now() + Duration::from_secs(2);
        let _registration = r.watches.register(key, &connection, until).unwrap();
        connection.pending.lock().unwrap().push("early".to_string());
        r.observe_sample(key, None, Instant::now());
        r.observe_socket(key, std::process::id(), Instant::now());
        assert!(connection.ambiguous_owner());
        assert!(connection.pending.lock().unwrap().is_empty());
        assert!(connection.cached().is_none());
        assert!(lookup_with(&r, &connection, key, until, true).is_none());
    }

    #[test]
    fn verified_socket_sample_survives_close_before_snapshot_publication() {
        let connection = Arc::new(ConnectionProcessState::default());
        let socket = Mutex::new(Some(connection.bind_socket()));
        let key = ConnKey::from_connection(
            &"127.0.0.1:54001".parse().unwrap(),
            &"127.0.0.1:19920".parse().unwrap(),
        );
        let pid = std::process::id();
        let resolver = ProcessResolver::with_socket_pid_scanner(move |r| {
            r.observe_socket(key, pid, Instant::now());
            // The client goes away after its FD was sampled, while the rest
            // of the table is still being scanned. No post-close lookup.
            drop(socket.lock().unwrap().take());
            SocketPidMapScan {
                connections_to_pids: HashMap::from([(key, pid)]),
                scanned_pids: 1,
                scanned_fds: 1,
                failed: false,
            }
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        let owner = lookup_with(&resolver, &connection, key, deadline, false).unwrap();
        assert_eq!(connection.accepted.get().unwrap().1.strong_count(), 0);
        assert_eq!(owner.pid, pid);
        assert!(Arc::ptr_eq(&owner, &connection.cached().unwrap()));
        assert_eq!(resolver.diagnostics().snapshot().resolved_total, 1);
        let replacement = Arc::new(ConnectionProcessState::default());
        let _live = replacement.bind_socket();
        assert!(lookup_with(&resolver, &replacement, key, deadline, false).is_none());
        assert!(replacement.cached().is_none());
    }

    #[test]
    fn reused_tuple_needs_its_own_live_observation() {
        let resolver = ProcessResolver::new();
        let key = ConnKey::from_connection(
            &"[::1]:54001".parse().unwrap(),
            &"[::1]:19920".parse().unwrap(),
        );
        let old = Arc::new(ConnectionProcessState::default());
        let socket = old.bind_socket();
        let deadline = Instant::now() + Duration::from_secs(2);
        let old_guard = resolver.watches.register(key, &old, deadline).unwrap();
        let pid = std::process::id();
        let old_start = Instant::now();
        drop(socket);
        resolver.observe_socket(key, pid, old_start);
        assert!(old.cached().is_none());
        let current = Arc::new(ConnectionProcessState::default());
        let _live = current.bind_socket();
        assert!(resolver
            .watches
            .register(key, &current, Instant::now())
            .is_none());
        let guard = resolver.watches.register(key, &current, deadline).unwrap();
        drop(old_guard);
        assert!(resolver.watches.register(key, &old, deadline).is_none());
        resolver.observe_socket(key, pid, old_start - Duration::from_millis(1));
        resolver.observe_socket(
            ConnKey::from_peer_addr(&key.client_addr),
            pid,
            Instant::now(),
        );
        resolver.observe_socket(
            ConnKey::from_connection(&key.client_addr, &"[::1]:19921".parse().unwrap()),
            pid,
            Instant::now(),
        );
        assert!(current.cached().is_none());
        resolver.observe_socket(key, pid, Instant::now());
        assert_eq!(current.cached().unwrap().pid, pid);
        assert!(old.cached().is_none());
        drop(guard);
    }

    #[test]
    fn a_snapshot_before_accept_cannot_supply_the_next_owner() {
        let key = ConnKey::from_connection(
            &"[::1]:12345".parse().unwrap(),
            &"[::1]:23456".parse().unwrap(),
        );
        let now = Instant::now();
        let snapshot = SocketSnapshot {
            started_at: now,
            refreshed_at: now + Duration::from_millis(5),
            expires_at: now + Duration::from_secs(1),
            connections_to_pids: HashMap::from([(key, 42)]),
        };
        assert_eq!(snapshot.owner_for_connection(now, &key, 42), Some(42));
        assert_eq!(
            snapshot.owner_for_connection(now + Duration::from_millis(1), &key, 42),
            None
        );
        assert_eq!(snapshot.owner_for_connection(now, &key, 99), None);
        let other = ConnKey::from_connection(&key.client_addr, &"[::1]:23457".parse().unwrap());
        assert_eq!(snapshot.owner_for_connection(now, &other, 42), None);
    }

    #[tokio::test]
    async fn queued_work_cannot_follow_a_reused_port_after_upgrade_or_close() {
        let admin = Arc::new(AdminState::new(19920));
        let first = capture(&admin);
        let next = capture(&admin);
        assert_eq!(first.key, next.key);
        let (socket, _peer) = tokio::io::duplex(1024);
        let tracked = TrackedIo::new(socket, &first.connection);
        assert!(lookup(&first.connection, first.key, Instant::now(), true).is_none());
        let _live = next.connection.bind_socket();
        drop(tracked);
        next.connection.store(owner());
        assert!(lookup(
            &first.connection,
            first.key,
            Instant::now() + Duration::from_secs(1),
            true
        )
        .is_none());
        assert!(first.connection.cached().is_none());
        assert_eq!(next.connection.cached().unwrap().pid, 42);
    }
}
