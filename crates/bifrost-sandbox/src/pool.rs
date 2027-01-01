//! Synchronous leases for blocking script tasks and session owner threads.
//! A separate supervisor owns each Child so a stuck pipe cannot block a kill.
use crate::wire;
pub use crate::wire::{serve, Host};
use parking_lot::{Condvar, Mutex};
use serde::{de::DeserializeOwned, Serialize};
use std::io::{self, BufReader};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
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
    budget: Arc<Budget>,
}

static SETTINGS: OnceLock<Settings> = OnceLock::new();

/// Embedders without a worker entry point retain the in-process API. Bifrost
/// registers its own executable once before any service or CLI dispatch.
pub fn configure(executable: PathBuf, mode: Mode, slots: usize) -> io::Result<()> {
    if !(1..=32).contains(&slots) {
        return Err(io::Error::other("BIFROST_SANDBOX_WORKERS must be 1..32"));
    }
    SETTINGS
        .set(Settings {
            executable,
            mode,
            slots,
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
    configure(std::env::current_exe()?, mode, slots)
}

pub fn isolated(workload: Workload) -> bool {
    SETTINGS.get().is_some_and(|s| s.mode.isolates(workload))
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

struct Supervised(Child, Reservation);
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
            for _ in 0..10 {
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
    input: Arc<Mutex<ChildStdin>>,
    id: u64,
}

impl Reply {
    pub fn send(self, data: &impl Serialize) -> io::Result<()> {
        wire::write(&mut *self.input.lock(), self.id, &wire::serialize(data)?)
    }
}

struct Worker {
    input: Arc<Mutex<ChildStdin>>,
    output: BufReader<ChildStdout>,
    watch: Arc<Mutex<Watch>>,
    child: Weak<Mutex<Supervised>>,
    pid: u32,
    uses: usize,
}

impl Worker {
    fn spawn(
        settings: &Settings,
        repl: bool,
        watch: Arc<Mutex<Watch>>,
        permit: Reservation,
    ) -> io::Result<Self> {
        let mut cmd = Command::new(&settings.executable);
        // Do not inherit credentials or application configuration from the proxy.
        cmd.env_clear();
        for name in [
            "SystemRoot",
            "WINDIR",
            "TEMP",
            "TMP",
            "TMPDIR",
            "TZ",
            "SSL_CERT_DIR",
            "SSL_CERT_FILE",
            "LLVM_PROFILE_FILE",
        ] {
            if let Some(value) = std::env::var_os(name) {
                cmd.env(name, value);
            }
        }
        cmd.arg(WORKER_ARG)
            .arg(if repl { "repl" } else { "script" })
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let mut child = Supervised(cmd.spawn()?, permit);
        let pid = child.0.id();
        watch.lock().state = State::Busy(Instant::now(), STARTUP);
        child.1.bind(pid);
        let input = child.0.stdin.take().unwrap();
        let output = child.0.stdout.take().unwrap();
        let child = Arc::new(Mutex::new(child));
        let mut worker = Self {
            child: Arc::downgrade(&child),
            input: Arc::new(Mutex::new(input)),
            output: BufReader::new(output),
            watch: watch.clone(),
            pid,
            uses: 0,
        };
        let weak = Arc::downgrade(&watch);
        std::thread::Builder::new()
            .name("sandbox-supervisor".into())
            .spawn(move || supervise(child, weak))?;
        let (id, hello) = wire::read(&mut worker.output)?;
        if id != 0 || hello != b"bifrost-sandbox-v1" {
            return Err(io::Error::other("sandbox protocol mismatch"));
        }
        {
            let mut w = watch.lock();
            if let State::Dead(reason) = w.state {
                return Err(io::Error::other(reason));
            }
            w.state = State::Pinned;
        }
        tracing::debug!(pid, repl, "sandbox worker ready");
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
        let (pool, slots, reusable) = match work {
            Workload::Stream => (&STREAMS, 32, false),
            Workload::Repl => (&SESSIONS, 16, false),
            _ => (&JOBS, settings.slots, true),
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
            lease.worker = Some(Worker::spawn(
                settings,
                work == Workload::Repl,
                watch,
                permit,
            )?);
        }
        lease.healthy = true;
        Ok(lease)
    }

    pub fn pid(&self) -> u32 {
        self.worker.as_ref().unwrap().pid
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
}
