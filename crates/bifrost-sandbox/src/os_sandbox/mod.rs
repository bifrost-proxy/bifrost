//! OS-kernel hard sandbox for QuickJS worker processes.
//!
//! - macOS: Seatbelt (`sandbox_init` with default-deny SBPL) + `setrlimit`
//! - Linux: `PR_SET_NO_NEW_PRIVS` + `PR_SET_DUMPABLE=0` + `setrlimit` + Landlock (ABI v1..v5,
//!   smooth downgrade on kernels without Landlock in `auto` mode) + seccomp-bpf syscall allowlist
//!   (`SECCOMP_FILTER_FLAG_TSYNC`, supporting both `x86_64` and `aarch64`)
//! - Windows: AppContainer (zero capabilities via `STARTUPINFOEXW` /
//!   `PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES`) + Job Object (hard memory limit,
//!   `ActiveProcessLimit=1`, `KILL_ON_JOB_CLOSE`, UI restrictions) + Process Mitigation Policies
//!   (`DisableWin32kSystemCalls`, `DisallowChildProcessCreation`, `StrictHandleCheck`, etc.), with
//!   explicit `auto`-mode degradation to Restricted Token (Untrusted/Low Integrity) + Job Object +
//!   Process Mitigation when binary directory ACL blocks AppContainer.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
pub mod probe;
#[cfg(windows)]
mod windows;

use serde::{Deserialize, Serialize};
use std::io;
use std::path::Path;
#[cfg(not(windows))]
use std::process::Child;
use std::process::ExitStatus;

pub const OS_ISOLATION_ENV: &str = "BIFROST_SANDBOX_OS_ISOLATION";
#[cfg(windows)]
pub(crate) const PARENT_ISOLATION_ENV: &str = "BIFROST_SANDBOX_PARENT_ISOLATION";
#[cfg(windows)]
pub(crate) const WORKER_MEMORY_LIMIT_BYTES: usize = 512 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OsIsolationMode {
    #[default]
    Auto,
    Strict,
    Off,
}

impl OsIsolationMode {
    pub fn parse(value: &str) -> io::Result<Self> {
        match value {
            "auto" => Ok(Self::Auto),
            "strict" => Ok(Self::Strict),
            "off" => Ok(Self::Off),
            _ => Err(io::Error::other(
                "BIFROST_SANDBOX_OS_ISOLATION must be auto, strict or off",
            )),
        }
    }

    pub fn from_env() -> io::Result<Self> {
        match std::env::var(OS_ISOLATION_ENV) {
            Ok(value) => Self::parse(&value),
            Err(std::env::VarError::NotPresent) => Ok(Self::Auto),
            Err(e) => Err(io::Error::other(e)),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Strict => "strict",
            Self::Off => "off",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OsIsolationReport {
    pub platform: String,
    pub requested_mode: OsIsolationMode,
    pub active: bool,
    pub degraded: bool,
    pub mechanisms: Vec<String>,
    pub degradation_reason: Option<String>,
}

impl OsIsolationReport {
    pub fn disabled(mode: OsIsolationMode) -> Self {
        Self {
            platform: current_platform().to_string(),
            requested_mode: mode,
            active: false,
            degraded: false,
            mechanisms: vec!["none".to_string()],
            degradation_reason: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ParentIsolationHint {
    pub mechanisms: Vec<String>,
    pub degraded: bool,
    pub degradation_reason: Option<String>,
}

pub fn current_platform() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "macos"
    }
    #[cfg(target_os = "linux")]
    {
        "linux"
    }
    #[cfg(windows)]
    {
        "windows"
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        "other"
    }
}

/// Token returned by [`apply_pre_runtime`] before worker helper threads (e.g.
/// Tokio runtime or stdin reader) are created.
#[derive(Debug, Default)]
pub struct PreRuntimeState {
    #[cfg(target_os = "linux")]
    pub(crate) no_new_privs_applied: bool,
    #[cfg(target_os = "linux")]
    pub(crate) rlimit_applied: bool,
    #[cfg(target_os = "linux")]
    pub(crate) landlock_status: Option<Result<String, String>>,
    #[cfg(not(target_os = "linux"))]
    pub(crate) _marker: (),
}

/// Apply OS hardening steps that must run before spawning runtime threads
/// (for example `PR_SET_NO_NEW_PRIVS`, `setrlimit`, and Landlock on Linux so
/// every subsequently created thread inherits them).
pub fn apply_pre_runtime(mode: OsIsolationMode) -> io::Result<PreRuntimeState> {
    if mode == OsIsolationMode::Off {
        return Ok(PreRuntimeState::default());
    }
    #[cfg(target_os = "linux")]
    {
        linux::apply_pre_runtime(mode)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(PreRuntimeState::default())
    }
}

/// Lock down the current worker process at the OS kernel level before sending
/// the readiness handshake or executing any JavaScript.
pub fn apply_worker_sandbox(
    mode: OsIsolationMode,
    pre: Option<PreRuntimeState>,
) -> io::Result<OsIsolationReport> {
    if mode == OsIsolationMode::Off {
        return Ok(OsIsolationReport::disabled(mode));
    }
    #[cfg(target_os = "macos")]
    {
        let _ = pre;
        macos::apply_worker_sandbox(mode)
    }
    #[cfg(target_os = "linux")]
    {
        linux::apply_worker_sandbox(mode, pre)
    }
    #[cfg(windows)]
    {
        let _ = pre;
        windows::apply_worker_sandbox(mode)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = pre;
        if mode == OsIsolationMode::Strict {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "OS sandbox is not implemented for this platform",
            ));
        }
        Ok(OsIsolationReport {
            platform: current_platform().to_string(),
            requested_mode: mode,
            active: false,
            degraded: true,
            mechanisms: vec!["none".to_string()],
            degradation_reason: Some("OS sandbox is not implemented for this platform".into()),
        })
    }
}

pub(crate) const FORWARDED_ENV_VARS: &[&str] = &[
    "SystemRoot",
    "WINDIR",
    "TEMP",
    "TMP",
    "TMPDIR",
    "TZ",
    "SSL_CERT_DIR",
    "SSL_CERT_FILE",
    "LLVM_PROFILE_FILE",
];

pub(crate) enum WorkerStdin {
    #[cfg(not(windows))]
    Child(std::process::ChildStdin),
    #[cfg(windows)]
    File(std::fs::File),
}

impl io::Write for WorkerStdin {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            #[cfg(not(windows))]
            Self::Child(c) => c.write(buf),
            #[cfg(windows)]
            Self::File(f) => f.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            #[cfg(not(windows))]
            Self::Child(c) => c.flush(),
            #[cfg(windows)]
            Self::File(f) => f.flush(),
        }
    }
}

pub(crate) enum WorkerStdout {
    #[cfg(not(windows))]
    Child(std::process::ChildStdout),
    #[cfg(windows)]
    File(std::fs::File),
}

impl io::Read for WorkerStdout {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            #[cfg(not(windows))]
            Self::Child(c) => c.read(buf),
            #[cfg(windows)]
            Self::File(f) => f.read(buf),
        }
    }
}

pub(crate) enum SpawnedChild {
    #[cfg(not(windows))]
    Std(Child),
    #[cfg(windows)]
    Win(windows::WinWorkerProcess),
}

impl SpawnedChild {
    pub(crate) fn id(&self) -> u32 {
        match self {
            #[cfg(not(windows))]
            Self::Std(c) => c.id(),
            #[cfg(windows)]
            Self::Win(w) => w.id(),
        }
    }

    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match self {
            #[cfg(not(windows))]
            Self::Std(c) => c.try_wait(),
            #[cfg(windows)]
            Self::Win(w) => w.try_wait(),
        }
    }

    pub(crate) fn kill(&mut self) -> io::Result<()> {
        match self {
            #[cfg(not(windows))]
            Self::Std(c) => c.kill(),
            #[cfg(windows)]
            Self::Win(w) => w.kill(),
        }
    }

    pub(crate) fn wait(&mut self) -> io::Result<ExitStatus> {
        match self {
            #[cfg(not(windows))]
            Self::Std(c) => c.wait(),
            #[cfg(windows)]
            Self::Win(w) => w.wait(),
        }
    }
}

pub(crate) struct SpawnedWorker {
    pub child: SpawnedChild,
    pub stdin: WorkerStdin,
    pub stdout: WorkerStdout,
    pub parent_hint: Option<ParentIsolationHint>,
}

pub(crate) fn spawn_worker_process(
    executable: &Path,
    worker_arg: &str,
    worker_kind: &str,
    mode: OsIsolationMode,
) -> io::Result<SpawnedWorker> {
    #[cfg(windows)]
    {
        windows::spawn_worker_process(executable, worker_arg, worker_kind, mode)
    }
    #[cfg(not(windows))]
    {
        use std::process::{Command, Stdio};
        let mut cmd = Command::new(executable);
        // Do not inherit credentials or application configuration from the proxy.
        cmd.env_clear();
        for name in FORWARDED_ENV_VARS {
            if let Some(value) = std::env::var_os(name) {
                cmd.env(name, value);
            }
        }
        cmd.env(OS_ISOLATION_ENV, mode.as_str());
        cmd.arg(worker_arg)
            .arg(worker_kind)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn()?;
        let stdin = WorkerStdin::Child(child.stdin.take().unwrap());
        let stdout = WorkerStdout::Child(child.stdout.take().unwrap());
        Ok(SpawnedWorker {
            child: SpawnedChild::Std(child),
            stdin,
            stdout,
            parent_hint: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_isolation_mode_parses_and_rejects_invalid() {
        assert_eq!(
            OsIsolationMode::parse("auto").unwrap(),
            OsIsolationMode::Auto
        );
        assert_eq!(
            OsIsolationMode::parse("strict").unwrap(),
            OsIsolationMode::Strict
        );
        assert_eq!(OsIsolationMode::parse("off").unwrap(), OsIsolationMode::Off);
        assert_eq!(OsIsolationMode::Auto.as_str(), "auto");
        assert_eq!(OsIsolationMode::Strict.as_str(), "strict");
        assert_eq!(OsIsolationMode::Off.as_str(), "off");
        assert!(OsIsolationMode::parse("relaxed").is_err());
        assert!(OsIsolationMode::parse("").is_err());
    }

    #[test]
    fn disabled_report_is_unambiguous() {
        let report = OsIsolationReport::disabled(OsIsolationMode::Off);
        assert!(!report.active);
        assert!(!report.degraded);
        assert_eq!(report.requested_mode, OsIsolationMode::Off);
        assert_eq!(report.mechanisms, vec!["none"]);
        assert!(report.degradation_reason.is_none());
        assert_eq!(report.platform, current_platform());
    }

    #[test]
    fn off_mode_pre_runtime_and_apply_are_noops() {
        let pre = apply_pre_runtime(OsIsolationMode::Off).unwrap();
        let report = apply_worker_sandbox(OsIsolationMode::Off, Some(pre)).unwrap();
        assert!(!report.active);
        assert!(!report.degraded);
        assert_eq!(report.requested_mode, OsIsolationMode::Off);
    }
}
