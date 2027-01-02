//! Synchronous leases for blocking script tasks and session owner threads.
//! A separate supervisor owns each Child so a stuck pipe cannot block a kill.
use crate::os_sandbox::{
    self, OsIsolationMode, OsIsolationReport, SpawnedChild, WorkerStdin, WorkerStdout,
};
use crate::wire::{self, Handshake, PROTOCOL_V2};
pub use crate::wire::{serve, serve_with_pre_state, serve_with_report, Host};
use parking_lot::{Condvar, Mutex};
use serde::{de::DeserializeOwned, Serialize};
use std::io::{self, BufReader};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};
mod memory;
use memory::{Budget, Reservation, LARGE_FRAME};

pub const WORKER_ARG: &str = "__sandbox-worker";
const STARTUP: Duration = Duration::from_secs(10);
const GRACE: Duration = Duration::from_millis(100);
const MAX_WAITERS: usize = 32;
const MAX_TASKS: usize = 512;
const IDLE: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Workload {
    Rule,
    Pac,
    Decode,
    Parser,
    Preview,
    Stream,
    Repl,
    Probe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Auto,
    Process,
    InProcess,
}

impl Mode {
    pub fn parse(value: &str) -> io::Result<Self> {
        match value {
            "auto" => Ok(Self::Auto),
            "process" => Ok(Self::Process),
            "in-process" => Ok(Self::InProcess),
            _ => Err(io::Error::other(
                "BIFROST_SANDBOX_MODE must be auto, process or in-process",
            )),
        }
    }

    fn isolates(self, workload: Workload) -> bool {
        match self {
            Self::Auto => workload != Workload::Rule,
            Self::Process => true,
            Self::InProcess => false,
        }
    }
}

struct Settings {
    executable: PathBuf,
    mode: Mode,
    slots: usize,
    os_isolation: OsIsolationMode,
    budget: Arc<Budget>,
}

static SETTINGS: OnceLock<Settings> = OnceLock::new();

/// Embedders without a worker entry point retain the in-process API. Bifrost
/// registers its own executable once before any service or CLI dispatch.
pub fn configure(executable: PathBuf, mode: Mode, slots: usize) -> io::Result<()> {
    configure_with_isolation(executable, mode, slots, OsIsolationMode::from_env()?)
}

pub fn configure_with_isolation(
    executable: PathBuf,
    mode: Mode,
    slots: usize,
    os_isolation: OsIsolationMode,
) -> io::Result<()> {
    if !(1..=32).contains(&slots) {
        return Err(io::Error::other("BIFROST_SANDBOX_WORKERS must be 1..32"));
    }
    SETTINGS
        .set(Settings {
            executable,
            mode,
            slots,
            os_isolation,
            budget: Budget::from_env()?,
        })
        .map_err(|_| io::Error::other("sandbox pool already configured"))
}

pub fn configure_current() -> io::Result<()> {
    let mode = match std::env::var("BIFROST_SANDBOX_MODE") {
        Ok(value) => Mode::parse(&value)?,
        Err(std::env::VarError::NotPresent) => Mode::Auto,
        Err(e) => return Err(io::Error::other(e)),
    };
    let slots = match std::env::var("BIFROST_SANDBOX_WORKERS") {
        Ok(n) => n.parse().map_err(io::Error::other)?,
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(io::Error::other("invalid worker count"))
        }
        Err(_) => std::thread::available_parallelism()
            .map_or(2, usize::from)
            .clamp(2, 8),
    };
    let os_isolation = OsIsolationMode::from_env()?;
    configure_with_isolation(std::env::current_exe()?, mode, slots, os_isolation)
}

pub fn isolated(workload: Workload) -> bool {
    SETTINGS.get().is_some_and(|s| s.mode.isolates(workload))
}

pub fn os_isolation_mode() -> Option<OsIsolationMode> {
    SETTINGS.get().map(|s| s.os_isolation)
}

#[derive(Clone, Copy)]
enum State {
    Idle(Instant),
    Pinned,
    Busy(Instant, Duration),
    Dead(&'static str),
}

struct Watch {
    recycle: bool,
    state: State,
    cancel: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

impl Watch {
    fn reason(&self, now: Instant) -> Option<&'static str> {
        match self.state {
            State::Idle(since) if now.duration_since(since) >= IDLE => Some("idle"),
            State::Busy(since, limit) if now.duration_since(since) >= limit => Some("timeout"),
            State::Busy(..) if self.cancel.as_ref().is_some_and(|check| check()) => Some("aborted"),
            State::Dead(reason) => Some(reason),
            _ => None,
        }
    }
}

struct Supervised(SpawnedChild, Reservation);
impl Drop for Supervised {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn supervise(child: Arc<Mutex<Supervised>>, watch: Weak<Mutex<Watch>>) {
    let pid = child.lock().0.id();
    loop {
        let Some(owner) = watch.upgrade() else {
            // Closing stdin asks an ordinary retiring worker to exit first.
            // Allow extra flush headroom when LLVM coverage instrumentation is active.
            let polls = if std::env::var_os("LLVM_PROFILE_FILE").is_some() {
                100
            } else {
                10
            };
            for _ in 0..polls {
                if matches!(child.lock().0.try_wait(), Ok(Some(_))) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            return;
        };
        let now = Instant::now();
        let mut reason = None;
        if !matches!(child.lock().0.try_wait(), Ok(None)) {
            reason = Some("exited");
        }
        // Decide and retire while holding the same lock used for checkout.
        let mut watch = owner.lock();
        if let Some(reason) = reason.or_else(|| watch.reason(now)) {
            watch.state = State::Dead(reason);
            drop(watch);
            // Release both pipe handles even if no new request ever checks out
            // the idle worker. Do not take the queue lock before killing busy
            // workers: their deadline is independent of the admission queue.
            drop(child);
            if let Some(pool) = JOBS.get() {
                pool.queue
                    .lock()
                    .idle
                    .retain(|w| !Arc::ptr_eq(&owner, &w.watch));
            }
            tracing::debug!(%pid, reason, "retiring sandbox worker");
            return;
        }
        drop(watch);
        drop(owner);
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[derive(Clone)]
pub struct Reply {
    input: Arc<Mutex<WorkerStdin>>,
    id: u64,
}

impl Reply {
    pub fn send(self, data: &impl Serialize) -> io::Result<()> {
        wire::write(&mut *self.input.lock(), self.id, &wire::serialize(data)?)
    }
}

fn log_worker_ready(pid: u32, worker_kind: &str, isolation: &OsIsolationReport) {
    if isolation.degraded {
        tracing::warn!(pid, kind = worker_kind, platform = %isolation.platform, mode = isolation.requested_mode.as_str(), active = isolation.active, mechanisms = ?isolation.mechanisms, degradation_reason = ?isolation.degradation_reason, "sandbox worker ready with degraded OS isolation");
    } else {
        tracing::info!(pid, kind = worker_kind, platform = %isolation.platform, mode = isolation.requested_mode.as_str(), active = isolation.active, mechanisms = ?isolation.mechanisms, "sandbox worker ready");
    }
}

fn finalize_handshake(
    requested_mode: OsIsolationMode,
    hello_bytes: &[u8],
    parent_hint: Option<os_sandbox::ParentIsolationHint>,
) -> io::Result<OsIsolationReport> {
    let mut handshake: Handshake = serde_json::from_slice(hello_bytes)
        .map_err(|_| io::Error::other("sandbox protocol mismatch"))?;
    if handshake.protocol != PROTOCOL_V2 {
        return Err(io::Error::other("sandbox protocol version mismatch"));
    }
    if let Some(hint) = parent_hint {
        if hint.degraded && !handshake.isolation.degraded {
            handshake.isolation.degraded = true;
        }
        if handshake.isolation.degradation_reason.is_none() {
            handshake.isolation.degradation_reason = hint.degradation_reason;
        }
    }
    if requested_mode == OsIsolationMode::Strict
        && (!handshake.isolation.active || handshake.isolation.degraded)
    {
        return Err(io::Error::other(format!(
            "strict OS sandbox isolation required but worker reported active={} degraded={} mechanisms={:?} reason={:?}",
            handshake.isolation.active,
            handshake.isolation.degraded,
            handshake.isolation.mechanisms,
            handshake.isolation.degradation_reason
        )));
    }
    Ok(handshake.isolation)
}

struct Worker {
    input: Arc<Mutex<WorkerStdin>>,
    output: BufReader<WorkerStdout>,
    watch: Arc<Mutex<Watch>>,
    child: Weak<Mutex<Supervised>>,
    pid: u32,
    uses: usize,
    isolation: OsIsolationReport,
}

impl Worker {
    fn spawn(
        settings: &Settings,
        worker_kind: &str,
        watch: Arc<Mutex<Watch>>,
        permit: Reservation,
    ) -> io::Result<Self> {
        let spawned = os_sandbox::spawn_worker_process(
            &settings.executable,
            WORKER_ARG,
            worker_kind,
            settings.os_isolation,
        )?;
        let parent_hint = spawned.parent_hint;
        let child = Supervised(spawned.child, permit);
        let pid = child.0.id();
        watch.lock().state = State::Busy(Instant::now(), STARTUP);
        child.1.bind(pid);
        let child = Arc::new(Mutex::new(child));
        let mut worker = Self {
            child: Arc::downgrade(&child),
            input: Arc::new(Mutex::new(spawned.stdin)),
            output: BufReader::new(spawned.stdout),
            watch: watch.clone(),
            pid,
            uses: 0,
            isolation: OsIsolationReport::disabled(settings.os_isolation),
        };
        let weak = Arc::downgrade(&watch);
        std::thread::Builder::new()
            .name("sandbox-supervisor".into())
            .spawn(move || supervise(child, weak))?;
        let (id, hello_bytes) = match wire::read(&mut worker.output) {
            Ok(frame) => frame,
            Err(err) => {
                let mut exit_status = None;
                if let Some(c) = worker.child.upgrade() {
                    for _ in 0..10 {
                        if let Ok(Some(st)) = c.lock().0.try_wait() {
                            exit_status = Some(st);
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                return Err(io::Error::new(
                    err.kind(),
                    format!("sandbox worker handshake failed ({err}; exit={exit_status:?})"),
                ));
            }
        };
        if id != 0 {
            return Err(io::Error::other("sandbox protocol mismatch"));
        }
        worker.isolation = finalize_handshake(settings.os_isolation, &hello_bytes, parent_hint)?;
        {
            let mut w = watch.lock();
            if let State::Dead(reason) = w.state {
                return Err(io::Error::other(reason));
            }
            w.state = State::Pinned;
        }
        log_worker_ready(pid, worker_kind, &worker.isolation);
        Ok(worker)
    }

    fn exchange(
        &mut self,
        data: &[u8],
        mut callback: impl FnMut(&[u8], Reply) -> io::Result<()>,
    ) -> io::Result<Vec<u8>> {
        wire::write(&mut *self.input.lock(), 0, data)?;
        loop {
            let (id, bytes) = wire::read(&mut self.output)?;
            if id == 0 {
                return Ok(bytes);
            }
            callback(
                &bytes,
                Reply {
                    input: self.input.clone(),
                    id,
                },
            )?;
        }
    }
}

#[derive(Default)]
struct Queue {
    idle: Vec<Worker>,
    active: usize,
    waiters: usize,
    failures: u32,
    retry: Option<Instant>,
}

#[derive(Default)]
struct Pool {
    queue: Mutex<Queue>,
    available: Condvar,
}

static JOBS: OnceLock<Pool> = OnceLock::new();
static STREAMS: OnceLock<Pool> = OnceLock::new();
static SESSIONS: OnceLock<Pool> = OnceLock::new();
static PROBES: OnceLock<Pool> = OnceLock::new();

/// A lease is exclusive. Stateful leases never enter the reusable idle list.
pub struct Lease {
    pool: &'static Pool,
    worker: Option<Worker>,
    reusable: bool,
    healthy: bool,
}

impl Lease {
    pub fn acquire(work: Workload, timeout: Duration) -> io::Result<Self> {
        let settings = SETTINGS
            .get()
            .ok_or_else(|| io::Error::other("sandbox worker not configured"))?;
        let (pool, slots, reusable, worker_kind) = match work {
            Workload::Stream => (&STREAMS, 32, false, "script"),
            Workload::Repl => (&SESSIONS, 16, false, "repl"),
            Workload::Probe => (&PROBES, 8, false, "probe"),
            _ => (&JOBS, settings.slots, true, "script"),
        };
        let pool = pool.get_or_init(Pool::default);
        let mut queue = pool.queue.lock();
        let start = Instant::now();
        // Acquire the pool slot and memory reservation together. A short job
        // waiting for memory can reuse the next returned worker without a spawn.
        let (worker, spawn) = loop {
            let blocked = if queue.active < slots {
                let mut worker = None;
                while let Some(candidate) = queue.idle.pop() {
                    let child = candidate.child.upgrade();
                    let mut watch = candidate.watch.lock();
                    if watch.reason(Instant::now()).is_none()
                        && child
                            .as_ref()
                            .is_some_and(|child| matches!(child.lock().0.try_wait(), Ok(None)))
                    {
                        watch.state = State::Pinned;
                        drop(watch);
                        worker = Some(candidate);
                        break;
                    }
                }
                if worker.is_some() {
                    break (worker, None);
                }
                if queue.retry.is_some_and(|until| until > Instant::now()) {
                    return Err(io::Error::other("sandbox worker restart backoff"));
                }
                let watch = Arc::new(Mutex::new(Watch {
                    recycle: false,
                    state: State::Pinned,
                    cancel: None,
                }));
                match settings.budget.reserve(&watch, !reusable) {
                    Ok(permit) => break (None, Some((watch, permit))),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => e,
                    Err(e) => return Err(e),
                }
            } else {
                io::Error::new(io::ErrorKind::WouldBlock, "sandbox pool saturated")
            };
            let mut wait = timeout
                .min(Duration::from_secs(1))
                .saturating_sub(start.elapsed());
            if queue.waiters >= MAX_WAITERS || wait.is_zero() {
                return Err(blocked);
            }
            if queue.active < slots {
                // Other pools and the reaper can free memory without waking this queue.
                wait = wait.min(Duration::from_millis(25));
            }
            queue.waiters += 1;
            pool.available.wait_for(&mut queue, wait);
            queue.waiters -= 1;
        };
        queue.active += 1;
        drop(queue);
        let mut lease = Self {
            pool,
            worker,
            reusable,
            healthy: false,
        };
        if let Some((watch, permit)) = spawn {
            lease.worker = Some(Worker::spawn(settings, worker_kind, watch, permit)?);
        }
        lease.healthy = true;
        Ok(lease)
    }

    pub fn pid(&self) -> u32 {
        self.worker.as_ref().unwrap().pid
    }

    pub fn isolation(&self) -> &OsIsolationReport {
        &self.worker.as_ref().unwrap().isolation
    }

    pub fn call<T: Serialize, U: DeserializeOwned>(
        &mut self,
        request: &T,
        timeout: Duration,
        cancel: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
        callback: impl FnMut(&[u8], Reply) -> io::Result<()>,
    ) -> io::Result<U> {
        if !self.healthy {
            return Err(io::Error::other("sandbox session lost"));
        }
        let data = wire::serialize(request)?;
        self.healthy = false;
        let worker = self.worker.as_mut().unwrap();
        {
            let mut watch = worker.watch.lock();
            if let State::Dead(reason) = watch.state {
                return Err(io::Error::other(reason));
            }
            watch.cancel = cancel;
            watch.state = State::Busy(Instant::now(), timeout.saturating_add(GRACE));
        }
        let result = worker.exchange(&data, callback);
        {
            let mut watch = worker.watch.lock();
            let reason = watch.reason(Instant::now());
            watch.cancel = None;
            if let Some(reason) = reason {
                watch.state = State::Dead(reason);
                let kind = if reason == "timeout" {
                    io::ErrorKind::TimedOut
                } else {
                    io::ErrorKind::Other
                };
                return Err(io::Error::new(kind, format!("sandbox worker {reason}")));
            }
            watch.state = State::Pinned;
            watch.recycle |=
                data.len() >= LARGE_FRAME || result.as_ref().is_ok_and(|r| r.len() >= LARGE_FRAME);
        }
        let result = result
            .map_err(|e| match e.kind() {
                io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe => {
                    io::Error::new(e.kind(), "sandbox worker disconnected")
                }
                _ => e,
            })
            .and_then(|bytes| serde_json::from_slice(&bytes).map_err(Into::into))
            .inspect_err(|_| worker.watch.lock().state = State::Dead("protocol error"))?;
        worker.uses += 1;
        self.healthy = true;
        Ok(result)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut queue = self.pool.queue.lock();
        queue.active -= 1;
        if self.healthy {
            queue.failures = 0;
            queue.retry = None;
            if self.reusable {
                let worker = self.worker.take().unwrap();
                if worker.uses < MAX_TASKS {
                    let mut watch = worker.watch.lock();
                    if !watch.recycle && !matches!(watch.state, State::Dead(_)) {
                        watch.state = State::Idle(Instant::now());
                        drop(watch);
                        queue.idle.push(worker);
                    }
                }
            }
        } else {
            queue.failures += 1;
            if queue.failures >= 3 {
                queue.retry =
                    Some(Instant::now() + Duration::from_millis(100 << queue.failures.min(5)));
            }
        }
        self.pool.available.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_pool_policy() {
        for w in [
            Workload::Rule,
            Workload::Stream,
            Workload::Pac,
            Workload::Decode,
            Workload::Preview,
            Workload::Parser,
            Workload::Repl,
            Workload::Probe,
        ] {
            assert_eq!(
                Mode::parse("auto").unwrap().isolates(w),
                w != Workload::Rule
            );
            assert!(Mode::parse("process").unwrap().isolates(w));
            assert!(!Mode::parse("in-process").unwrap().isolates(w));
        }
        assert!(Mode::parse("automatic").is_err());
    }

    #[test]
    fn sandbox_pool_retirement() {
        let now = Instant::now();
        let mut watch = Watch {
            recycle: false,
            state: State::Idle(now),
            cancel: None,
        };
        assert_eq!(watch.reason(now), None);
        assert_eq!(watch.reason(now + IDLE), Some("idle"));
        watch.state = State::Pinned;
        assert_eq!(watch.reason(now + IDLE), None);
        watch.state = State::Busy(now, GRACE);
        assert_eq!(watch.reason(now + GRACE), Some("timeout"));
        watch.cancel = Some(Arc::new(|| true));
        assert_eq!(watch.reason(now), Some("aborted"));
        watch.state = State::Dead("exited");
        assert_eq!(watch.reason(now), Some("exited"));
    }

    #[test]
    fn finalize_handshake_validates_protocol_merges_hint_and_enforces_strict() {
        assert!(finalize_handshake(OsIsolationMode::Auto, b"not-json", None).is_err());

        let bad_ver = serde_json::to_vec(&Handshake {
            protocol: "bifrost-sandbox-v1".into(),
            isolation: OsIsolationReport::disabled(OsIsolationMode::Off),
        })
        .unwrap();
        assert!(finalize_handshake(OsIsolationMode::Off, &bad_ver, None).is_err());

        let active = Handshake::new(OsIsolationReport {
            platform: "linux".into(),
            requested_mode: OsIsolationMode::Auto,
            active: true,
            degraded: false,
            mechanisms: vec!["seccomp_bpf".into()],
            degradation_reason: None,
        });
        let active_bytes = serde_json::to_vec(&active).unwrap();
        let hint = os_sandbox::ParentIsolationHint {
            mechanisms: vec!["restricted_token_low".into()],
            degraded: true,
            degradation_reason: Some("acl fallback".into()),
        };
        let merged =
            finalize_handshake(OsIsolationMode::Auto, &active_bytes, Some(hint.clone())).unwrap();
        assert!(merged.degraded);
        assert_eq!(merged.degradation_reason.as_deref(), Some("acl fallback"));

        // Strict mode rejects degraded or inactive reports.
        assert!(finalize_handshake(OsIsolationMode::Strict, &active_bytes, Some(hint)).is_err());
        let off_bytes = serde_json::to_vec(&Handshake::new(OsIsolationReport::disabled(
            OsIsolationMode::Off,
        )))
        .unwrap();
        assert!(finalize_handshake(OsIsolationMode::Strict, &off_bytes, None).is_err());
        assert!(finalize_handshake(OsIsolationMode::Strict, &active_bytes, None).is_ok());

        // Exercise both normal and degraded readiness logging paths.
        log_worker_ready(1234, "script", &active.isolation);
        log_worker_ready(1235, "script", &merged);
    }
}
